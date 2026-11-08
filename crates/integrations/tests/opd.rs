//! `opd` end to end against recorded 1Password backends (§16.3): the `op`
//! CLI as a script answering from recorded JSON, and a fake Connect server.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use anastro_integrations::fake::{CONNECT_TOKEN, FakeConnect};
use anastro_integrations::opd::backend::{Backend, ConnectApi, OpCli};
use anastro_integrations::opd::server::{Opd, PURPOSE, router};
use anastro_integrations::opd::{
    Connect, GetItem, ItemKind, ListItems, OpError, OpdClient, Resolve, Save, Token,
};
use anastro_integrations::seal::Kek;
use uuid::Uuid;

const OP_TOKEN: &str = "ops_eyJzaWduSW5BZGRyZXNzIjoibXkuMXBhc3N3b3JkLmNvbSJ9";
const STRIPE: &str = "op://Anastro – acme/Stripe test/credential";
const LIVE: &str = "op://Anastro – acme/Stripe test/Live/secret key";
const ENV: &str = "op://Anastro – acme/api .env/notesPlain";

fn fixtures() -> &'static Path {
    Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/op"))
}

/// The fake CLI and its fixtures in a directory of their own, and `opd`'s home.
fn cli(dir: &Path) -> Backend {
    let bin = dir.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    for f in std::fs::read_dir(fixtures()).unwrap() {
        let f = f.unwrap();
        std::fs::copy(f.path(), bin.join(f.file_name())).unwrap();
    }
    let home = dir.join("home");
    std::fs::create_dir_all(&home).unwrap();
    Backend::Cli(OpCli {
        program: bin.join("op"),
        home,
        timeout: Duration::from_secs(10),
    })
}

fn client(backend: Backend) -> OpdClient {
    OpdClient::InProcess(router(Arc::new(Opd {
        kek: Kek::generate(PURPOSE),
        backend,
    })))
}

async fn exercise(opd: &OpdClient, token: &str) -> Token {
    let connection = Uuid::now_v7();
    let bad = opd
        .connect(&Connect {
            connection,
            token: "ops_wrong".into(),
        })
        .await
        .unwrap_err();
    assert!(matches!(bad, OpError::Auth { .. }), "{bad:?}");

    let connected = opd
        .connect(&Connect {
            connection,
            token: token.into(),
        })
        .await
        .unwrap();
    assert!(!connected.sealed.contains(token));
    let names: Vec<_> = connected.vaults.iter().map(|v| v.name.as_str()).collect();
    assert_eq!(names, ["Anastro – acme", "Shared"]);
    let t = Token {
        connection,
        sealed: connected.sealed,
    };

    // Sealed for its connection only.
    let other = Token {
        connection: Uuid::now_v7(),
        sealed: t.sealed.clone(),
    };
    assert!(matches!(
        opd.vaults(&other).await,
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
async fn the_op_cli() {
    let dir = tempfile::tempdir().unwrap();
    let opd = client(cli(dir.path()));
    let t = exercise(&opd, OP_TOKEN).await;

    let calls = std::fs::read_to_string(dir.path().join("bin/calls.log")).unwrap();
    // One vault list and one get per item for the whole resolve.
    assert_eq!(
        calls.matches("args: item get Stripe test").count(),
        2,
        "{calls}"
    );
    // Nothing but the token and its own home reach the CLI.
    for line in calls.lines().filter(|l| l.starts_with("env:")) {
        let vars: Vec<&str> = line["env:".len()..].split_whitespace().collect();
        assert!(
            vars.iter().all(|v| [
                "HOME",
                "OP_CACHE",
                "OP_CONFIG_DIR",
                "OP_INTEGRATION_NAME",
                "OP_SERVICE_ACCOUNT_TOKEN",
                "PATH",
                "PWD",
                "SHLVL",
                "_",
            ]
            .contains(v)),
            "{line}"
        );
    }
    assert!(
        !calls.contains("rk_test_new"),
        "the value is never an argument"
    );
    let created = std::fs::read_to_string(dir.path().join("bin/created.json")).unwrap();
    assert!(created.contains("rk_test_new") && created.contains("api.stripe.com"));
    assert!(
        std::fs::read_dir(dir.path().join("home/templates"))
            .unwrap()
            .next()
            .is_none(),
        "templates are removed"
    );

    std::fs::write(dir.path().join("bin/rate-limited"), "").unwrap();
    assert!(matches!(
        opd.vaults(&t).await,
        Err(OpError::RateLimited { .. })
    ));
}

#[tokio::test]
async fn a_connect_server() {
    let _ = rustls::crypto::ring::default_provider().install_default();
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
    let app = router(Arc::new(Opd {
        kek: Kek::generate(PURPOSE),
        backend: cli(dir.path()),
    }));
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    exercise(&OpdClient::Socket(socket), OP_TOKEN).await;
}
