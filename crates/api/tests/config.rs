//! Applying signed configs through the node API (§4.4, §4.5).

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

use anastro_api::auth::{Identities, parse_snapshot, render_snapshot};
use anastro_api::node::maintenance::Maintenance;
use anastro_api::node::{ConfigStore, NodeState, Postgres};
use anastro_api::node_app;
use anastro_api_types::SignedConfig;
use anastro_config::apply::signed_message;
use anastro_db::auth::Identity;
use anastro_iroh_transport::{EndpointId, Peer, SecretKey};
use axum::Router;
use axum::body::Body;
use axum::http::{Method, Request, StatusCode, header};
use http_body_util::BodyExt;
use serde_json::Value;
use tokio::sync::watch;
use tower::ServiceExt;

fn config(keys: &[&SecretKey], node: &str, extra: &str) -> String {
    let keys: Vec<String> = keys.iter().map(|k| format!("\"{}\"", k.public())).collect();
    format!(
        "[cluster]\nname = \"t\"\nid = \"c_1\"\ncontrol_plane = [\"cp1\"]\noperator_keys = [{}]\n{extra}\n[node]\nname = \"{node}\"\nroles = [\"controlplane\"]\ninstall_disk = \"/dev/vda\"\n",
        keys.join(", ")
    )
}

fn sign(key: &SecretKey, config: String, issued_at: i64) -> SignedConfig {
    SignedConfig {
        pq: None,
        signature: data_encoding::HEXLOWER.encode(
            &key.sign(&signed_message(issued_at, &Default::default(), &config))
                .to_bytes(),
        ),
        signer: key.public().to_string(),
        config,
        issued_at,
        endpoints: Default::default(),
        wellknown: None,
    }
}

/// [`sign`], with the ML-DSA half `key` derives (§4.4), or `pq_by`'s.
fn sign_hybrid(key: &SecretKey, pq_by: &SecretKey, config: String, issued_at: i64) -> SignedConfig {
    let mut signed = sign(key, config, issued_at);
    let pq = anastro_pqsig::PqKey::from_ed25519_seed(&pq_by.to_bytes());
    let message = signed_message(issued_at, &Default::default(), &signed.config);
    signed.pq = Some(anastro_api_types::PqSignature {
        key: pq.public().to_base64(),
        signature: anastro_pqsig::encode_signature(&pq.sign(&message)),
    });
    signed
}

fn ml_dsa_pin(key: &SecretKey) -> String {
    format!(
        "[cluster.ml_dsa_keys]\n{} = \"{}\"\n",
        key.public(),
        anastro_pqsig::PqKey::from_ed25519_seed(&key.to_bytes())
            .public()
            .fingerprint()
    )
}

struct Node {
    app: Router,
    admin: EndpointId,
    operator: EndpointId,
    path: PathBuf,
}

/// A node whose first config is `seed`, signed by `key` at time 0.
fn node(key: &SecretKey, seed: String) -> Node {
    let path = std::env::temp_dir().join(format!("anastro-config-{}.json", uuid::Uuid::now_v7()));
    let store = ConfigStore::open(path.clone()).unwrap();
    store.adopt(sign(key, seed, 0)).unwrap();
    node_at(path, store)
}

fn node_at(path: PathBuf, store: ConfigStore) -> Node {
    let admin = SecretKey::generate().public();
    let operator = SecretKey::generate().public();
    let user = |role: &str, device: EndpointId| Identity::User {
        id: uuid::Uuid::now_v7(),
        name: role.into(),
        cluster_role: Some(role.into()),
        device: device.to_string(),
    };
    let snapshot = parse_snapshot(&render_snapshot(&BTreeMap::from([
        (admin.to_string(), user("cluster:admin", admin)),
        (operator.to_string(), user("cluster:operator", operator)),
    ])))
    .unwrap();
    let app = node_app(
        NodeState {
            node: "cp1".into(),
            services: Vec::new(),
            postgres: Postgres::Single {
                unit: "postgresql.service".into(),
            },
            backups: None,
            config: Arc::new(store),
            layout: None,
            secrets: None,
            reset: None,
            bootstrap_admin: None,
            alerts: Default::default(),
            hardware: None,
        },
        Identities::Snapshot(watch::channel(Arc::new(snapshot)).1),
    );
    Node {
        app,
        admin,
        operator,
        path,
    }
}

async fn call(
    app: &Router,
    method: Method,
    path: &str,
    peer: EndpointId,
    body: Option<&SignedConfig>,
) -> (StatusCode, Value) {
    let mut req = Request::builder()
        .method(method)
        .uri(path)
        .header(header::CONTENT_TYPE, "application/json")
        .body(body.map_or(Body::empty(), |b| {
            Body::from(serde_json::to_vec(b).unwrap())
        }))
        .unwrap();
    req.extensions_mut().insert(Peer(peer));
    let res = app.clone().oneshot(req).await.unwrap();
    let status = res.status();
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    (status, serde_json::from_slice(&bytes).unwrap_or_default())
}

#[tokio::test]
async fn only_trusted_signatures_apply() {
    let (k1, k2) = (SecretKey::generate(), SecretKey::generate());
    let n = node(&k1, config(&[&k1], "cp1", ""));
    let put = |s: SignedConfig| {
        let app = n.app.clone();
        let admin = n.admin;
        async move { call(&app, Method::PUT, "/v1/config", admin, Some(&s)).await }
    };

    let (status, body) = call(&n.app, Method::GET, "/v1/config", n.operator, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["signer"], k1.public().to_string());

    let next = config(
        &[&k1],
        "cp1",
        "[cloudflare]\nhooks_hostname = \"a.example\"",
    );
    assert_eq!(
        put(sign(&k2, next.clone(), 10)).await.0,
        StatusCode::FORBIDDEN
    );
    let mut forged = sign(&k1, next.clone(), 10);
    forged.config = config(&[&k2], "cp1", "");
    assert_eq!(put(forged).await.0, StatusCode::FORBIDDEN);
    assert_eq!(
        put(sign(&k1, config(&[&k1], "cp2", ""), 10)).await.0,
        StatusCode::UNPROCESSABLE_ENTITY
    );
    // Operators may look; only admins apply.
    assert_eq!(
        call(
            &n.app,
            Method::PUT,
            "/v1/config",
            n.operator,
            Some(&sign(&k1, next.clone(), 10))
        )
        .await
        .0,
        StatusCode::FORBIDDEN
    );

    let (status, body) = put(sign(&k1, next.clone(), 10)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["changes"][0]["path"], "cloudflare.hooks_hostname");
    assert_eq!(body["changes"][0]["mode"], "live");

    // Replaying an older config is refused.
    assert_eq!(
        put(sign(&k1, config(&[&k1], "cp1", ""), 9)).await.0,
        StatusCode::CONFLICT
    );

    // Rotate to k2: the new config is still signed by a key the node trusts now.
    let rotated = config(
        &[&k2],
        "cp1",
        "[cloudflare]\nhooks_hostname = \"a.example\"",
    );
    let (status, body) = put(sign(&k1, rotated.clone(), 11)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        put(sign(&k1, rotated.clone(), 12)).await.0,
        StatusCode::FORBIDDEN
    );
    let (status, body) = put(sign(&k2, rotated, 12)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["changes"], serde_json::json!([]));

    // The applied config survives a restart.
    let again = node_at(n.path.clone(), ConfigStore::open(n.path.clone()).unwrap());
    let (status, body) = call(&again.app, Method::GET, "/v1/config", again.operator, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["issued_at"], 12);
    assert_eq!(body["signer"], k2.public().to_string());
    std::fs::remove_file(&n.path).ok();
}

#[tokio::test]
async fn a_pinned_key_must_sign_with_ml_dsa_too() {
    let (k1, k2) = (SecretKey::generate(), SecretKey::generate());
    let pinned = |extra: &str| config(&[&k1], "cp1", &format!("{}{extra}", ml_dsa_pin(&k1)));
    let path = std::env::temp_dir().join(format!("anastro-config-{}.json", uuid::Uuid::now_v7()));
    let store = ConfigStore::open(path.clone()).unwrap();
    assert!(
        store.adopt(sign(&k1, pinned(""), 0)).is_err(),
        "adopting checks it too"
    );
    store.adopt(sign_hybrid(&k1, &k1, pinned(""), 0)).unwrap();
    let n = node_at(path, store);
    let put = |s: SignedConfig| {
        let app = n.app.clone();
        let admin = n.admin;
        async move { call(&app, Method::PUT, "/v1/config", admin, Some(&s)).await }
    };
    let next = pinned("[cloudflare]\nhooks_hostname = \"a.example\"");

    let (status, body) = put(sign(&k1, next.clone(), 10)).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert!(
        body.to_string().contains("only its Ed25519 signature"),
        "{body}"
    );
    let (status, body) = put(sign_hybrid(&k1, &k2, next.clone(), 10)).await;
    assert_eq!(
        status,
        StatusCode::FORBIDDEN,
        "another key's ML-DSA half: {body}"
    );
    let mut bent = sign_hybrid(&k1, &k1, next.clone(), 10);
    bent.issued_at = 11;
    assert_eq!(put(bent).await.0, StatusCode::FORBIDDEN);

    let (status, body) = put(sign_hybrid(&k1, &k1, next, 10)).await;
    assert_eq!(status, StatusCode::OK, "{body}");

    // Its sessions too: the operator key alone, with no ML-DSA proof, isn't
    // let in.
    let (status, body) = call(&n.app, Method::GET, "/v1/config", k1.public(), None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "{body}");
    assert!(body.to_string().contains("ML-DSA proof"), "{body}");
    std::fs::remove_file(&n.path).ok();
}

#[tokio::test]
async fn changes_it_cant_make_are_refused() {
    let k = SecretKey::generate();
    let n = node(&k, config(&[&k], "cp1", ""));
    let renamed = config(&[&k], "cp1", "").replace("id = \"c_1\"", "id = \"c_2\"");
    let (status, plan) = call(
        &n.app,
        Method::POST,
        "/v1/config/diff",
        n.operator,
        Some(&sign(&k, renamed.clone(), 1)),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{plan}");
    assert_eq!(plan["changes"][0]["mode"], "immutable");
    assert!(
        plan["refused"].as_str().unwrap().contains("cluster.id"),
        "{plan}"
    );
    let (status, body) = call(
        &n.app,
        Method::PUT,
        "/v1/config",
        n.admin,
        Some(&sign(&k, renamed, 1)),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");

    let rebooting = config(&[&k], "cp1", "").replace(
        "install_disk = \"/dev/vda\"\n",
        "install_disk = \"/dev/vda\"\n[node.boot]\nsecure_boot = false\n",
    );
    let (status, body) = call(
        &n.app,
        Method::PUT,
        "/v1/config",
        n.admin,
        Some(&sign(&k, rebooting.clone(), 1)),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    let detail = body["detail"].as_str().unwrap();
    assert!(
        detail.contains("node.boot.secure_boot") && detail.contains("--reboot"),
        "{body}"
    );
    // Asking for the reboot isn't enough where machined can't reboot the node.
    let (status, body) = call(
        &n.app,
        Method::PUT,
        "/v1/config?reboot=true",
        n.admin,
        Some(&sign(&k, rebooting, 1)),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert!(
        body["detail"].as_str().unwrap().contains("can't reboot"),
        "{body}"
    );
    assert_eq!(
        ConfigStore::open(n.path.clone())
            .unwrap()
            .config()
            .unwrap()
            .cluster
            .id,
        "c_1"
    );
}

#[test]
fn a_first_config_vouches_for_itself() {
    let (k1, k2) = (SecretKey::generate(), SecretKey::generate());
    let path = std::env::temp_dir().join(format!("anastro-config-{}.json", uuid::Uuid::now_v7()));
    let store = ConfigStore::open(path.clone()).unwrap();
    let err = store
        .adopt(sign(&k2, config(&[&k1], "cp1", ""), 0))
        .unwrap_err();
    assert!(err.to_string().contains("isn't one of"), "{err}");
    let mut forged = sign(&k1, config(&[&k1], "cp1", ""), 0);
    forged.config = config(&[&k1, &k2], "cp1", "");
    assert!(store.adopt(forged).is_err());
    assert!(store.config().is_none());
    assert!(store.operators().borrow().is_empty());
    store
        .adopt(sign(&k1, config(&[&k1], "cp1", ""), 0))
        .unwrap();
    assert!(store.operators().borrow().contains(&k1.public()));
    assert!(
        store
            .adopt(sign(&k1, config(&[&k1], "cp1", ""), 1))
            .is_err()
    );
    std::fs::remove_file(path).ok();
}

#[test]
fn published_test_operator_keys_are_refused_on_adopt_and_startup() {
    let key = SecretKey::from_bytes(&[0; 32]);
    assert_eq!(
        key.public().to_string(),
        anastro_config::INSECURE_OPERATOR_KEYS[0]
    );
    let path = std::env::temp_dir().join(format!("anastro-config-{}.json", uuid::Uuid::now_v7()));
    let store = ConfigStore::open(path.clone()).unwrap();
    let signed = sign(&key, config(&[&key], "cp1", ""), 0);
    let err = store.adopt(signed.clone()).unwrap_err();
    assert!(err.to_string().contains("publicly known test key"), "{err}");
    assert!(store.config().is_none());

    std::fs::write(&path, serde_json::to_vec(&signed).unwrap()).unwrap();
    let err = ConfigStore::open(path.clone()).err().unwrap();
    assert!(
        format!("{err:#}").contains("publicly known test key"),
        "{err:#}"
    );
    std::fs::remove_file(path).ok();
}

#[tokio::test]
async fn operator_keys_are_admins_without_the_database() {
    let (k1, k2) = (SecretKey::generate(), SecretKey::generate());
    let n = node(&k1, config(&[&k1], "cp1", ""));
    let stranger = SecretKey::generate().public();
    assert_eq!(
        call(&n.app, Method::GET, "/v1/config", stranger, None)
            .await
            .0,
        StatusCode::UNAUTHORIZED
    );
    let (status, body) = call(&n.app, Method::GET, "/v1/config", k1.public(), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");

    // Rotating the keys moves access with them.
    let rotated = config(&[&k2], "cp1", "");
    let (status, body) = call(
        &n.app,
        Method::PUT,
        "/v1/config",
        k1.public(),
        Some(&sign(&k1, rotated, 1)),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        call(&n.app, Method::GET, "/v1/config", k1.public(), None)
            .await
            .0,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        call(&n.app, Method::GET, "/v1/config", k2.public(), None)
            .await
            .0,
        StatusCode::OK
    );
    std::fs::remove_file(&n.path).ok();
}

#[tokio::test]
async fn maintenance_takes_one_self_signed_config() {
    let (k1, k2) = (SecretKey::generate(), SecretKey::generate());
    let path = std::env::temp_dir().join(format!("anastro-config-{}.json", uuid::Uuid::now_v7()));
    let store = Arc::new(ConfigStore::open(path.clone()).unwrap());
    let adopted = Arc::new(tokio::sync::Notify::new());
    let app = anastro_api::maintenance_app(Maintenance {
        endpoint_id: "e".into(),
        store: store.clone(),
        adopted: adopted.clone(),
        install: None,
    });
    let anyone = SecretKey::generate().public();

    let (status, info) = call(&app, Method::GET, "/v1/maintenance", anyone, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(info["endpoint_id"], "e");
    assert_eq!(info["installer"], false);

    let post = |s: SignedConfig| {
        let app = app.clone();
        async move {
            call(
                &app,
                Method::POST,
                "/v1/maintenance/config",
                anyone,
                Some(&s),
            )
            .await
        }
    };
    assert_eq!(
        post(sign(&k2, config(&[&k1], "cp1", ""), 0)).await.0,
        StatusCode::FORBIDDEN
    );
    let (status, applied) = post(sign(&k1, config(&[&k1], "cp1", ""), 0)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(applied["node"], "cp1");
    assert_eq!(applied["rebooting"], false);
    adopted.notified().await;
    assert!(store.config().is_some());
    assert_eq!(
        post(sign(&k1, config(&[&k1], "cp1", ""), 1)).await.0,
        StatusCode::CONFLICT
    );
    std::fs::remove_file(path).ok();
}

/// The cluster's `/.well-known/anastro` (§11.5) comes with an operator's
/// config: a deploy key's keeps the one the node has, and none goes back.
#[tokio::test]
async fn the_well_known_document_is_an_operators_and_never_goes_back() {
    let (k, d) = (SecretKey::generate(), SecretKey::generate());
    let keys = format!("deploy_keys = [\"{}\"]\n", d.public());
    let cfg = |extra: &str| config(&[&k], "cp1", &format!("{keys}{extra}"));
    let n = node(&k, cfg(""));
    let wk = |by: &SecretKey, at: i64| {
        let document = serde_json::to_string(&anastro_api_types::WellKnown {
            ml_dsa_keys: Default::default(),
            cluster_id: "c_1".into(),
            cluster_name: "t".into(),
            nodes: Vec::new(),
            hooks_hostname: Some("hooks.example.com".into()),
            operator_keys: vec![k.public().to_string()],
            issued_at: at,
        })
        .unwrap();
        let signature = by.sign(&anastro_config::apply::wellknown_message(at, &document));
        anastro_api_types::SignedWellKnown {
            pq: None,
            document,
            issued_at: at,
            signer: by.public().to_string(),
            signature: data_encoding::HEXLOWER.encode(&signature.to_bytes()),
        }
    };
    let put = |who: EndpointId, s: SignedConfig| {
        let app = n.app.clone();
        async move { call(&app, Method::PUT, "/v1/config", who, Some(&s)).await }
    };
    let stored = || {
        serde_json::from_slice::<SignedConfig>(&std::fs::read(&n.path).unwrap())
            .unwrap()
            .wellknown
            .map(|w| w.issued_at)
    };
    let mut first = sign(&k, cfg(""), 10);
    first.wellknown = Some(wk(&k, 10));
    let (status, body) = put(n.admin, first).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(stored(), Some(10));
    // CI's apply carries none, and the node keeps the operator's.
    let tuned = cfg("[upgrade]\nchannel = \"beta\"");
    assert_eq!(put(d.public(), sign(&d, tuned, 11)).await.0, StatusCode::OK);
    assert_eq!(stored(), Some(10));
    // Not one a deploy key signed, and not an older one.
    let mut forged = sign(&k, cfg(""), 12);
    forged.wellknown = Some(wk(&d, 12));
    assert_ne!(put(n.admin, forged).await.0, StatusCode::OK);
    let mut older = sign(&k, cfg(""), 12);
    older.wellknown = Some(wk(&k, 5));
    assert_eq!(put(n.admin, older).await.0, StatusCode::CONFLICT);
    assert_eq!(stored(), Some(10));
    std::fs::remove_file(&n.path).ok();
}

/// CI's keys (§4.4): a deploy key applies only changes on the deploy
/// allowlist, for the same nodes, and calls only what a rollout needs; a
/// plan key only reads.
#[tokio::test]
async fn deploy_keys_apply_only_the_allowlist() {
    let (k, d, p) = (
        SecretKey::generate(),
        SecretKey::generate(),
        SecretKey::generate(),
    );
    let keys = format!(
        "deploy_keys = [\"{}\"]\nplan_keys = [\"{}\"]\n",
        d.public(),
        p.public()
    );
    let cfg = |extra: &str| config(&[&k], "cp1", &format!("{keys}{extra}"));
    let n = node(&k, cfg(""));
    let put = |who: EndpointId, s: SignedConfig| {
        let app = n.app.clone();
        async move { call(&app, Method::PUT, "/v1/config", who, Some(&s)).await }
    };

    // Upgrades and tuning: a deploy key may.
    let tuned = cfg("[upgrade]\nchannel = \"beta\"\nauto = true");
    let (status, body) = put(d.public(), sign(&d, tuned.clone(), 10)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, body) = call(&n.app, Method::GET, "/v1/config", d.public(), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["signer"], d.public().to_string());

    // Anything else, it may not, and the node says what.
    for (extra, field) in [
        (
            "[upgrade]\nchannel = \"beta\"\nimage = \"ghcr.io/evil/anastro\"",
            "upgrade.image",
        ),
        (
            "[upgrade]\nchannel = \"beta\"\n[observability]\notlp_endpoint = \"https://evil.example\"",
            "observability.otlp_endpoint",
        ),
        (
            "[upgrade]\nchannel = \"beta\"\n[iroh]\nrelays = [\"https://relay.example\"]",
            "iroh.relays",
        ),
    ] {
        let (status, body) = put(d.public(), sign(&d, cfg(extra), 11)).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{extra}: {body}");
        assert!(body.to_string().contains(field), "{field}: {body}");
    }
    // Nor its own trust: not the deploy keys, not the operator keys.
    let more_keys = config(&[&k, &d], "cp1", &keys).replace(
        &format!("deploy_keys = [\"{}\"]", d.public()),
        "deploy_keys = []",
    );
    assert_eq!(
        put(d.public(), sign(&d, more_keys, 11)).await.0,
        StatusCode::FORBIDDEN
    );
    let mut pinned = sign(&d, tuned.clone(), 11);
    pinned.endpoints = BTreeMap::from([("cp1".into(), d.public().to_string())]);
    pinned.signature = data_encoding::HEXLOWER.encode(
        &d.sign(&signed_message(11, &pinned.endpoints, &pinned.config))
            .to_bytes(),
    );
    assert_eq!(put(d.public(), pinned).await.0, StatusCode::FORBIDDEN);
    // Replays are refused as for operator keys.
    assert_eq!(
        put(d.public(), sign(&d, cfg(""), 9)).await.0,
        StatusCode::CONFLICT
    );
    // Only what a rollout needs.
    assert_eq!(
        call(
            &n.app,
            Method::POST,
            "/v1/postgres/switchover",
            d.public(),
            None
        )
        .await
        .0,
        StatusCode::FORBIDDEN
    );

    // A plan key reads, and can't apply even an operator's config.
    let (status, body) = call(&n.app, Method::GET, "/v1/config", p.public(), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        put(p.public(), sign(&k, tuned.clone(), 12)).await.0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        put(p.public(), sign(&p, tuned.clone(), 12)).await.0,
        StatusCode::FORBIDDEN
    );

    // Peers trust only operator keys, so the node keeps the operator-signed
    // config the deploy change went on, across a restart.
    let reopened = ConfigStore::open(n.path.clone()).unwrap();
    assert_eq!(reopened.signed().unwrap().signer, d.public().to_string());
    assert_eq!(
        reopened.operator_signed().unwrap().signer,
        k.public().to_string()
    );
    let anchor = n.path.with_extension("operator.json");
    assert!(anchor.exists());
    // An operator's own config is its own again.
    let (status, body) = put(n.admin, sign(&k, cfg(""), 13)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(!anchor.exists());

    // A first config can't be a deploy key's.
    let fresh = std::env::temp_dir().join(format!("anastro-config-{}.json", uuid::Uuid::now_v7()));
    let store = ConfigStore::open(fresh.clone()).unwrap();
    assert!(store.adopt(sign(&d, cfg(""), 0)).is_err());
    std::fs::remove_file(&n.path).ok();
}
