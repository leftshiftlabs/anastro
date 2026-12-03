//! `opd` end to end against recorded 1Password backends (§16.3):
//! `anastro-op-sdk` (1Password's SDK) faked on its socket, and a fake Connect
//! server.

use std::path::Path;
use std::sync::Arc;

use anastro_integrations::fake::{CONNECT_TOKEN, FakeConnect, FakeOpSdk, SDK_TOKEN};
use anastro_integrations::opd::backend::{Backend, ConnectApi, OpSdk};
use anastro_integrations::opd::server::{Opd, PURPOSE, router};
use anastro_integrations::opd::{
    Connect, GetItem, ItemKind, ListItems, OpError, OpdClient, Resolve, Save, Token,
};
use anastro_integrations::seal::Kek;
use uuid::Uuid;

const STRIPE: &str = "op://Anastro – acme/Stripe test/credential";
const LIVE: &str = "op://Anastro – acme/Stripe test/Live/secret key";
const ENV: &str = "op://Anastro – acme/api .env/notesPlain";

/// The fake SDK helper on a socket in `dir`, and `opd`'s backend for it.
async fn sdk(dir: &Path) -> (FakeOpSdk, Backend) {
    let socket = dir.join("op-sdk.sock");
    let fake = FakeOpSdk::start(&socket).await;
    (fake, Backend::Sdk(OpSdk::new(socket)))
}

fn client(backend: Backend) -> OpdClient {
    OpdClient::InProcess(router(Arc::new(Opd {
        kek: Kek::generate(PURPOSE),
        backend,
    })))
}

async fn exercise(opd: &OpdClient, token: &str) -> Token {
    let connection = Uuid::now_v7();
    let org = Uuid::now_v7();
    let bad = opd
        .connect(&Connect {
            connection,
            org: Some(org),
            token: "ops_wrong".into(),
        })
        .await
        .unwrap_err();
    assert!(matches!(bad, OpError::Auth { .. }), "{bad:?}");

    let connected = opd
        .connect(&Connect {
            connection,
            org: Some(org),
            token: token.into(),
        })
        .await
        .unwrap();
    assert!(!connected.sealed.contains(token));
    let names: Vec<_> = connected.vaults.iter().map(|v| v.name.as_str()).collect();
    assert_eq!(names, ["Anastro – acme", "Shared"]);
    let t = Token {
        connection,
        org: Some(org),
        sealed: connected.sealed,
    };

    // Sealed for its connection only, and its org.
    for other in [
        Token {
            connection: Uuid::now_v7(),
            ..t.clone()
        },
        Token {
            org: Some(Uuid::now_v7()),
            ..t.clone()
        },
        Token {
            org: None,
            ..t.clone()
        },
    ] {
        assert!(matches!(
            opd.vaults(&other).await,
            Err(OpError::Invalid { .. })
        ));
    }
    let same = opd.rewrap(&t).await.unwrap();
    assert!(!same.changed);
    assert_eq!(same.sealed, t.sealed);

    // One sealed before org keys opens, until it's rewrapped with its org's.
    let old = opd
        .connect(&Connect {
            connection,
            org: None,
            token: token.into(),
        })
        .await
        .unwrap();
    let old = Token {
        connection,
        org: Some(org),
        sealed: old.sealed,
    };
    assert!(opd.vaults(&old).await.is_ok());
    let new = opd.rewrap(&old).await.unwrap();
    assert!(new.changed);
    let new = Token {
        sealed: new.sealed,
        ..old.clone()
    };
    assert!(opd.vaults(&new).await.is_ok());
    assert!(matches!(
        opd.vaults(&Token {
            org: Some(Uuid::now_v7()),
            ..new.clone()
        })
        .await,
        Err(OpError::Invalid { .. })
    ));

    let items = opd
        .items(&ListItems {
            token: t.clone(),
            vault: "Anastro – acme".into(),
        })
        .await
        .unwrap();
    assert_eq!(items.len(), 2);
    let fields = opd
        .item(&GetItem {
            token: t.clone(),
            vault: "Anastro – acme".into(),
            item: "Stripe test".into(),
        })
        .await
        .unwrap();
    let json = serde_json::to_string(&fields).unwrap();
    assert!(
        json.contains("secret key") && !json.contains("sk_"),
        "{json}"
    );

    let resolved = opd
        .resolve(&Resolve {
            token: t.clone(),
            references: vec![
                STRIPE.into(),
                LIVE.into(),
                ENV.into(),
                "op://Anastro – acme/Stripe test/nope".into(),
                "op://Nowhere/x/y".into(),
                "op://Anastro – acme/missing/credential".into(),
            ],
        })
        .await
        .unwrap();
    assert_eq!(resolved.values[STRIPE], "sk_test_51Hx0123456789abcdef");
    assert_eq!(resolved.values[LIVE], "sk_live_51Hx9876543210fedcba");
    assert!(resolved.values[ENV].starts_with("DATABASE_URL="));
    assert_eq!(resolved.errors.len(), 3, "{:?}", resolved.errors);

    let saved = opd
        .save(&Save {
            token: t.clone(),
            vault: connected.vaults[0].id.clone(),
            title: "api · STRIPE_RESTRICTED_KEY".into(),
            kind: ItemKind::ApiCredential,
            value: "rk_test_new".into(),
            host: Some("api.stripe.com".into()),
            tags: vec!["anastro".into(), "project:api".into()],
            notes: Some("Saved by thread t1".into()),
            replace: None,
        })
        .await
        .unwrap();
    assert_eq!(
        saved.reference,
        "op://Anastro – acme/api · STRIPE_RESTRICTED_KEY/credential"
    );
    t
}

#[tokio::test]
async fn the_sdk() {
    let dir = tempfile::tempdir().unwrap();
    let (fake, backend) = sdk(dir.path()).await;
    let opd = client(backend);
    let t = exercise(&opd, SDK_TOKEN).await;

    let requests = fake.state.lock().unwrap().requests.clone();
    let resolves: Vec<_> = requests.iter().filter(|(op, _)| op == "resolve").collect();
    assert_eq!(resolves.len(), 1, "one batch for the whole resolve");
    assert_eq!(
        resolves[0].1["references"].as_array().unwrap().len(),
        6,
        "every reference opd could parse"
    );
    let (_, save) = requests.iter().find(|(op, _)| op == "save").unwrap();
    assert_eq!(save["kind"], "api-credential");
    assert_eq!(save["host"], "api.stripe.com");
    assert_eq!(save["vault"]["name"], "Anastro – acme");

    let unparsed = opd
        .resolve(&Resolve {
            token: t.clone(),
            references: vec!["op://only/two".into()],
        })
        .await
        .unwrap();
    assert_eq!(unparsed.errors.len(), 1);
    assert_eq!(
        fake.state
            .lock()
            .unwrap()
            .requests
            .iter()
            .filter(|(op, _)| op == "resolve")
            .count(),
        1,
        "a reference opd can't parse doesn't reach the SDK"
    );

    fake.state.lock().unwrap().rate_limited = true;
    assert_eq!(
        opd.vaults(&t).await.unwrap_err(),
        OpError::RateLimited { retry_after: 60 }
    );
}

#[tokio::test]
async fn without_the_helper() {
    let dir = tempfile::tempdir().unwrap();
    let opd = client(Backend::Sdk(OpSdk::new(dir.path().join("missing.sock"))));
    let err = opd
        .connect(&Connect {
            connection: Uuid::now_v7(),
            org: None,
            token: SDK_TOKEN.into(),
        })
        .await
        .unwrap_err();
    assert!(
        matches!(&err, OpError::Failed { detail } if detail.contains("anastro-op-sdk")),
        "{err:?}"
    );
}

#[tokio::test]
async fn a_connect_server() {
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
    let fake = FakeConnect::start().await;
    let opd = client(Backend::Connect(ConnectApi::new(&fake.url)));
    let t = exercise(&opd, CONNECT_TOKEN).await;
    assert_eq!(fake.state.lock().unwrap().writes, 1);

    fake.state.lock().unwrap().rate_limited = true;
    assert_eq!(
        opd.vaults(&t).await.unwrap_err(),
        OpError::RateLimited { retry_after: 30 }
    );
}

#[tokio::test]
async fn over_its_socket() {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("opd.sock");
    let listener = tokio::net::UnixListener::bind(&socket).unwrap();
    let (_fake, backend) = sdk(dir.path()).await;
    let app = router(Arc::new(Opd {
        kek: Kek::generate(PURPOSE),
        backend,
    }));
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    exercise(&OpdClient::Socket(socket), SDK_TOKEN).await;
}
