//! The authorization layer end to end, on real Postgres (`just test`).
//! Requests carry a `Peer` extension the way the iroh transport sets it.

use anastro_api::{AppState, ServeOptions, app};
use anastro_db::{Db, PgPool};
use anastro_iroh_transport::{EndpointId, Peer, SecretKey};
use axum::Router;
use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tower::ServiceExt;

struct Api(Router);

impl Api {
    fn new(pool: PgPool) -> Self {
        Self(app(
            AppState {
                db: Some(pool.into()),
                cluster_id: Some("c_test".into()),
                ..Default::default()
            },
            ServeOptions { ui_dir: None },
        ))
    }

    async fn call(
        &self,
        method: Method,
        path: &str,
        peer: Option<EndpointId>,
        body: Option<Value>,
    ) -> (StatusCode, Value) {
        let mut req = Request::builder().method(method).uri(path);
        if body.is_some() {
            req = req.header("content-type", "application/json");
        }
        let mut req = req
            .body(body.map_or(Body::empty(), |b| Body::from(b.to_string())))
            .unwrap();
        if let Some(id) = peer {
            req.extensions_mut().insert(Peer(id));
        }
        let res = self.0.clone().oneshot(req).await.unwrap();
        let status = res.status();
        let bytes = res.into_body().collect().await.unwrap().to_bytes();
        (status, serde_json::from_slice(&bytes).unwrap_or_default())
    }

    async fn get(&self, path: &str, peer: Option<EndpointId>) -> (StatusCode, Value) {
        self.call(Method::GET, path, peer, None).await
    }
}

fn key() -> EndpointId {
    SecretKey::generate().public()
}

async fn count_events(pool: &PgPool, type_: &str) -> i64 {
    let (n,): (i64,) = sqlx::query_as("select count(*) from core.events where type = $1")
        .bind(type_)
        .fetch_one(pool)
        .await
        .unwrap();
    n
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn callers_get_what_their_roles_allow(pool: PgPool) {
    let db = Db::from(pool.clone());
    let admin = key();
    let node = key();
    let stranger = key();
    anastro_db::auth::bootstrap_admin(&db, "admin", &admin.to_string())
        .await
        .unwrap();
    anastro_db::auth::register_node(&db, "cp1", &node.to_string())
        .await
        .unwrap();
    let api = Api::new(pool.clone());

    for peer in [None, Some(stranger)] {
        let (status, body) = api.get("/v1/auth/whoami", peer).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["kind"], "anonymous");
        assert_eq!(
            api.get("/v1/cluster/nodes", peer).await.0,
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            api.get("/v1/auth/devices", peer).await.0,
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(api.get("/healthz", peer).await.0, StatusCode::OK);
    }
    assert_eq!(
        count_events(&pool, "audit.request").await,
        0,
        "anonymous denials aren't stored"
    );

    let (_, body) = api.get("/v1/auth/whoami", Some(admin)).await;
    assert_eq!(body["kind"], "user");
    assert_eq!(body["cluster_id"], "c_test");
    assert_eq!(body["cluster_role"], "cluster:admin");
    assert_eq!(body["onepassword"], false, "1Password is off without opd");
    let (status, body) = api.get("/v1/cluster/nodes", Some(admin)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body[0]["name"], "cp1");
    assert_eq!(body[0]["image_version"], Value::Null, "no report yet");
    // A node's release comes from its hardware report.
    let mut report = anastro_hardware::report(
        "cp1",
        Default::default(),
        Default::default(),
        None,
        Default::default(),
    );
    report.image_version = Some("27".into());
    report.git_sha = Some("efb90e2c".into());
    anastro_db::hardware::publish(&db, "cp1", &serde_json::to_value(&report).unwrap())
        .await
        .unwrap();
    let (_, body) = api.get("/v1/cluster/nodes", Some(admin)).await;
    assert_eq!(body[0]["image_version"], "27");
    assert_eq!(body[0]["git_sha"], "efb90e2c");

    let (_, body) = api.get("/v1/auth/whoami", Some(node)).await;
    assert_eq!(body, json!({ "kind": "node", "name": "cp1" }));
    assert_eq!(
        api.get("/v1/cluster/nodes", Some(node)).await.0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        api.get("/v1/auth/devices", Some(node)).await.0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        count_events(&pool, "audit.request").await,
        2,
        "authenticated denials are"
    );
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn approving_a_device_by_its_key_and_revoking_it(pool: PgPool) {
    let db = Db::from(pool.clone());
    let laptop = key();
    let phone = key();
    anastro_db::auth::bootstrap_admin(&db, "admin", &laptop.to_string())
        .await
        .unwrap();
    let api = Api::new(pool.clone());

    // Nothing takes a login from a device nobody knows: no codes, no HTTPS.
    for path in ["/v1/auth/device-logins", "/v1/auth/device-logins/approve"] {
        let (status, _) = api
            .call(
                Method::POST,
                path,
                None,
                Some(json!({ "endpoint_id": phone.to_string(), "name": "phone" })),
            )
            .await;
        assert!(!status.is_success(), "{path}: {status}");
    }
    assert_eq!(
        api.get("/v1/auth/whoami", Some(phone)).await.1["kind"],
        "anonymous"
    );

    let approve = |endpoint_id: String, name: &str| json!({ "endpoint_id": endpoint_id, "name": name, "pairing": false });
    let (status, _) = api
        .call(
            Method::POST,
            "/v1/auth/devices",
            None,
            Some(approve(phone.to_string(), "phone")),
        )
        .await;
    assert_eq!(
        status,
        StatusCode::UNAUTHORIZED,
        "approving needs a signed-in user"
    );
    for (body, expected) in [
        (approve("nope".into(), "x"), StatusCode::BAD_REQUEST),
        (approve(phone.to_string(), " "), StatusCode::BAD_REQUEST),
        (approve(laptop.to_string(), "again"), StatusCode::CONFLICT),
    ] {
        let (status, _) = api
            .call(Method::POST, "/v1/auth/devices", Some(laptop), Some(body))
            .await;
        assert_eq!(status, expected);
    }
    let (status, enrolled) = api
        .call(
            Method::POST,
            "/v1/auth/devices",
            Some(laptop),
            Some(approve(phone.to_string(), "phone")),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{enrolled}");
    assert_eq!(enrolled["device"]["name"], "phone");

    let (_, me) = api.get("/v1/auth/whoami", Some(phone)).await;
    assert_eq!(me["kind"], "user");
    assert_eq!(me["name"], "admin");
    let (_, devices) = api.get("/v1/auth/devices", Some(phone)).await;
    let current: Vec<_> = devices
        .as_array()
        .unwrap()
        .iter()
        .filter(|d| d["current"] == true)
        .map(|d| d["name"].clone())
        .collect();
    assert_eq!(current, [json!("phone")]);

    let revoke = format!("/v1/auth/devices/{phone}");
    assert_eq!(
        api.call(Method::DELETE, &revoke, Some(laptop), None)
            .await
            .0,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        api.call(Method::DELETE, &revoke, Some(laptop), None)
            .await
            .0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        api.get("/v1/auth/whoami", Some(phone)).await.1["kind"],
        "anonymous"
    );

    assert_eq!(count_events(&pool, "device.approved").await, 1);
    assert_eq!(count_events(&pool, "device.revoked").await, 1);
    assert_eq!(
        count_events(&pool, "audit.request").await,
        6,
        "four approvals tried + two revokes"
    );
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn devices_say_what_they_are(pool: PgPool) {
    let db = Db::from(pool.clone());
    let laptop = key();
    let phone = key();
    anastro_db::auth::bootstrap_admin(&db, "admin", &laptop.to_string())
        .await
        .unwrap();
    let api = Api::new(pool.clone());
    let info_of = |devices: &Value, id: EndpointId| {
        devices
            .as_array()
            .unwrap()
            .iter()
            .find(|d| d["endpoint_id"] == id.to_string())
            .unwrap()["info"]
            .clone()
    };

    let approve =
        |info: Value| json!({ "endpoint_id": phone.to_string(), "name": "phone", "info": info });
    let post = |body: Value| api.call(Method::POST, "/v1/auth/devices", Some(laptop), Some(body));
    let (status, _) = post(approve(json!({ "hostname": "x".repeat(129) }))).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _) = post(approve(json!({ "kind": "toaster" }))).await;
    assert!(status.is_client_error(), "{status}");
    let (status, enrolled) = post(approve(json!({
        "kind": "phone",
        "os": "ios",
        "os_version": " 26.1 ",
        "model": "iPhone17,1",
        "hostname": "",
    })))
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let device = &enrolled["device"];
    assert_eq!(device["info"]["kind"], "phone", "the approver sees it");
    assert_eq!(device["info"]["os_version"], "26.1");
    assert_eq!(device["info"]["hostname"], Value::Null);

    let (_, devices) = api.get("/v1/auth/devices", Some(laptop)).await;
    assert_eq!(info_of(&devices, phone)["model"], "iPhone17,1");
    assert_eq!(info_of(&devices, laptop)["kind"], Value::Null);

    // A device says what it is now; only of itself, and only as a device key.
    let now = json!({ "kind": "phone", "os": "ios", "os_version": "26.2" });
    let put = |who: Option<EndpointId>| {
        api.call(Method::PUT, "/v1/auth/devices/info", who, Some(now.clone()))
    };
    assert_eq!(put(None).await.0, StatusCode::UNAUTHORIZED);
    assert_eq!(put(Some(phone)).await.0, StatusCode::NO_CONTENT);
    let (_, devices) = api.get("/v1/auth/devices", Some(laptop)).await;
    assert_eq!(info_of(&devices, phone)["os_version"], "26.2");
    assert_eq!(info_of(&devices, phone)["model"], Value::Null);
    assert_eq!(info_of(&devices, laptop)["kind"], Value::Null);

    // A pairing key has no info of its own; the phone's key brings it.
    let pairing = key();
    let (status, _) = api
        .call(
            Method::POST,
            "/v1/auth/devices",
            Some(laptop),
            Some(json!({ "endpoint_id": pairing.to_string(), "name": "Anastro app", "pairing": true })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(
        api.call(
            Method::PUT,
            "/v1/auth/devices/info",
            Some(pairing),
            Some(now.clone())
        )
        .await
        .0,
        StatusCode::FORBIDDEN,
        "a pairing key only replaces itself"
    );
    let tablet = key();
    let (status, device) = api
        .call(
            Method::POST,
            "/v1/auth/devices/replace",
            Some(pairing),
            Some(json!({
                "endpoint_id": tablet.to_string(),
                "info": { "kind": "tablet", "model": "iPad14,3" },
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(device["info"]["kind"], "tablet");
    // Rotated without info, a key keeps its old one's.
    let rotated = key();
    let (status, device) = api
        .call(
            Method::POST,
            "/v1/auth/devices/replace",
            Some(tablet),
            Some(json!({ "endpoint_id": rotated.to_string() })),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(device["info"]["model"], "iPad14,3");
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn a_signed_in_device_enrolls_a_phone_with_the_nodes_to_reach(pool: PgPool) {
    let db = Db::from(pool.clone());
    let laptop = key();
    let phone = key();
    let node = key();
    anastro_db::auth::bootstrap_admin(&db, "admin", &laptop.to_string())
        .await
        .unwrap();
    anastro_db::auth::register_node(&db, "cp1", &node.to_string())
        .await
        .unwrap();
    // machined's signed config, whose rendered `iroh` names each node's relay.
    let dir = tempfile::tempdir().unwrap();
    let node_config = dir.path().join("config.json");
    std::fs::write(
        &node_config,
        json!({
            "config": "[iroh.control_plane_relays]\ncp1 = \"https://relay.example.com\"\n",
            "issued_at": 0,
            "signer": "",
            "signature": "",
        })
        .to_string(),
    )
    .unwrap();
    let api = Api(app(
        AppState {
            db: Some(pool.clone().into()),
            node_config: Some(node_config),
            ..Default::default()
        },
        ServeOptions { ui_dir: None },
    ));

    let enroll = |id: String| json!({ "endpoint_id": id, "name": "phone" });
    let (status, _) = api
        .call(
            Method::POST,
            "/v1/auth/devices",
            None,
            Some(enroll(phone.to_string())),
        )
        .await;
    assert_eq!(
        status,
        StatusCode::UNAUTHORIZED,
        "only a signed-in user enrolls"
    );
    let (status, _) = api
        .call(
            Method::POST,
            "/v1/auth/devices",
            Some(laptop),
            Some(enroll("nope".into())),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    let (status, enrolled) = api
        .call(
            Method::POST,
            "/v1/auth/devices",
            Some(laptop),
            Some(enroll(phone.to_string())),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(enrolled["device"]["name"], "phone");
    assert_eq!(
        enrolled["nodes"],
        json!([{ "name": "cp1", "node_id": node.to_string(), "relay": "https://relay.example.com" }])
    );
    let (_, me) = api.get("/v1/auth/whoami", Some(phone)).await;
    assert_eq!(
        (me["kind"].as_str(), me["name"].as_str()),
        (Some("user"), Some("admin"))
    );

    for taken in [phone, laptop, node] {
        let (status, _) = api
            .call(
                Method::POST,
                "/v1/auth/devices",
                Some(laptop),
                Some(enroll(taken.to_string())),
            )
            .await;
        assert_eq!(status, StatusCode::CONFLICT, "{taken} is enrolled already");
    }
    assert_eq!(count_events(&pool, "device.approved").await, 1);
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn a_pairing_key_only_swaps_in_the_phones_own_key(pool: PgPool) {
    let db = Db::from(pool.clone());
    let laptop = key();
    let pairing = key();
    let phone = key();
    anastro_db::auth::bootstrap_admin(&db, "admin", &laptop.to_string())
        .await
        .unwrap();
    let api = Api::new(pool.clone());

    let (status, enrolled) = api
        .call(
            Method::POST,
            "/v1/auth/devices",
            Some(laptop),
            Some(json!({ "endpoint_id": pairing.to_string(), "name": "Phone", "pairing": true })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED);
    let expires: time::OffsetDateTime = time::OffsetDateTime::parse(
        enrolled["device"]["expires_at"].as_str().unwrap(),
        &time::format_description::well_known::Rfc3339,
    )
    .unwrap();
    let left = expires - time::OffsetDateTime::now_utc();
    assert!(
        left > time::Duration::minutes(9) && left <= time::Duration::minutes(10),
        "{left}"
    );

    // Who it is, and nothing else.
    assert_eq!(
        api.get("/v1/auth/whoami", Some(pairing)).await.1["name"],
        "admin"
    );
    assert_eq!(
        api.get("/v1/auth/devices", Some(pairing)).await.0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        api.get("/v1/projects", Some(pairing)).await.0,
        StatusCode::FORBIDDEN
    );
    let (status, _) = api
        .call(
            Method::POST,
            "/v1/auth/devices",
            Some(pairing),
            Some(json!({ "endpoint_id": key().to_string(), "name": "more" })),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    let replace = |id: EndpointId| json!({ "endpoint_id": id.to_string() });
    let (status, device) = api
        .call(
            Method::POST,
            "/v1/auth/devices/replace",
            Some(pairing),
            Some(replace(phone)),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(device["name"], "Phone");
    assert_eq!(
        device["expires_at"],
        Value::Null,
        "the phone's own key doesn't expire"
    );
    assert_eq!(
        api.get("/v1/auth/whoami", Some(pairing)).await.1["kind"],
        "anonymous"
    );
    let (status, devices) = api.get("/v1/auth/devices", Some(phone)).await;
    assert_eq!(status, StatusCode::OK, "the phone's key is a whole device");
    let active: Vec<_> = devices
        .as_array()
        .unwrap()
        .iter()
        .filter(|d| d["revoked_at"].is_null())
        .map(|d| d["name"].clone())
        .collect();
    assert_eq!(active.len(), 2, "{devices}");

    // Once only, and never onto a key that's taken.
    let (status, _) = api
        .call(
            Method::POST,
            "/v1/auth/devices/replace",
            Some(pairing),
            Some(replace(key())),
        )
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, _) = api
        .call(
            Method::POST,
            "/v1/auth/devices/replace",
            Some(phone),
            Some(replace(laptop)),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(count_events(&pool, "device.revoked").await, 1);
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn users_cannot_revoke_each_others_devices(pool: PgPool) {
    let db = Db::from(pool.clone());
    let admin = key();
    let other = key();
    anastro_db::auth::bootstrap_admin(&db, "admin", &admin.to_string())
        .await
        .unwrap();
    let mut tx = pool.begin().await.unwrap();
    let bob = anastro_db::auth::create_user(&mut tx, "bob", None)
        .await
        .unwrap();
    anastro_db::auth::add_device(&mut tx, bob, &other.to_string(), "bob's", None)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let api = Api::new(pool);

    let (status, _) = api
        .call(
            Method::DELETE,
            &format!("/v1/auth/devices/{admin}"),
            Some(other),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(
        api.get("/v1/auth/whoami", Some(admin)).await.1["kind"],
        "user"
    );
    assert_eq!(
        api.get("/v1/cluster/nodes", Some(other)).await.0,
        StatusCode::FORBIDDEN
    );
}

/// The operator keys in the node's config check the API's health and drain
/// hosts for a rollout, and do nothing else on the cluster API (§9.6).
#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn operator_keys_only_drain_nodes(pool: PgPool) {
    let operator = key();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.json");
    let signed = anastro_api_types::SignedConfig {
        pq: None,
        config: format!(
            "[cluster]\nname = \"c\"\nid = \"c_test\"\ncontrol_plane = [\"cp1\"]\noperator_keys = [\"{operator}\"]\n"
        ),
        issued_at: 0,
        signer: operator.to_string(),
        signature: String::new(),
        endpoints: Default::default(),
        wellknown: None,
    };
    std::fs::write(&path, serde_json::to_vec(&signed).unwrap()).unwrap();
    let api = Api(app(
        AppState {
            db: Some(pool.into()),
            operators: Some(anastro_api::follow_operator_keys(path.clone())),
            // No ML-DSA pins: the Ed25519 key alone is enough.
            ml_dsa: Some(anastro_api::follow_ml_dsa(path)),
            ..Default::default()
        },
        ServeOptions { ui_dir: None },
    ));
    assert_eq!(api.get("/healthz", Some(operator)).await.0, StatusCode::OK);
    assert_eq!(api.get("/v1/hosts", Some(operator)).await.0, StatusCode::OK);
    assert_eq!(
        api.get("/v1/cluster/nodes", Some(operator)).await.0,
        StatusCode::OK
    );
    assert_eq!(
        api.call(Method::POST, "/v1/hosts/cp1/drain", Some(operator), None)
            .await
            .0,
        StatusCode::NOT_FOUND,
        "allowed, to a host that isn't there"
    );
    assert_eq!(
        api.get("/v1/orgs", Some(operator)).await.0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        api.get("/v1/hosts", Some(key())).await.0,
        StatusCode::UNAUTHORIZED
    );
}

/// An operator key with a pinned ML-DSA key must prove its session with it
/// too: a proof of this connection's binding, by the pinned key (§4.4).
#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn pinned_operator_keys_prove_their_sessions_with_ml_dsa(pool: PgPool) {
    use anastro_iroh_transport::{Binding, PROOF_HEADER, prove};
    let secret = SecretKey::generate();
    let operator = secret.public();
    let pin = anastro_pqsig::PqKey::from_ed25519_seed(&secret.to_bytes())
        .public()
        .fingerprint();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.json");
    let signed = anastro_api_types::SignedConfig {
        pq: None,
        config: format!(
            "[cluster]\nname = \"c\"\nid = \"c_test\"\ncontrol_plane = [\"cp1\"]\noperator_keys = [\"{operator}\"]\nml_dsa_keys = {{ \"{operator}\" = \"{pin}\" }}\nsignatures = \"hybrid\"\n"
        ),
        issued_at: 0,
        signer: operator.to_string(),
        signature: String::new(),
        endpoints: Default::default(),
        wellknown: None,
    };
    std::fs::write(&path, serde_json::to_vec(&signed).unwrap()).unwrap();
    let api = app(
        AppState {
            db: Some(pool.into()),
            operators: Some(anastro_api::follow_operator_keys(path.clone())),
            ml_dsa: Some(anastro_api::follow_ml_dsa(path)),
            ..Default::default()
        },
        ServeOptions { ui_dir: None },
    );
    let binding = Binding([1; 32]);
    let hosts = |binding: Option<Binding>, proof: Option<String>| {
        let api = api.clone();
        async move {
            let mut req = Request::get("/v1/hosts").body(Body::empty()).unwrap();
            req.extensions_mut().insert(Peer(operator));
            if let Some(b) = binding {
                req.extensions_mut().insert(b);
            }
            if let Some(p) = proof {
                req.headers_mut().insert(PROOF_HEADER, p.parse().unwrap());
            }
            api.oneshot(req).await.unwrap().status()
        }
    };
    assert_eq!(hosts(None, None).await, StatusCode::UNAUTHORIZED);
    assert_eq!(
        hosts(Some(binding), None).await,
        StatusCode::UNAUTHORIZED,
        "the Ed25519 key alone"
    );
    assert_eq!(
        hosts(Some(binding), Some(prove(&secret, &binding))).await,
        StatusCode::OK
    );
    assert_eq!(
        hosts(Some(binding), Some(prove(&secret, &Binding([2; 32])))).await,
        StatusCode::UNAUTHORIZED,
        "another connection's proof"
    );
    assert_eq!(
        hosts(Some(binding), Some(prove(&SecretKey::generate(), &binding))).await,
        StatusCode::UNAUTHORIZED,
        "another key's ML-DSA"
    );
    assert_eq!(
        hosts(None, Some(prove(&secret, &binding))).await,
        StatusCode::UNAUTHORIZED,
        "a request with no connection to bind to"
    );
}

/// A deploy key (§4.4) gets no more of the cluster API than an operator key's
/// rollout operations, and an operator key in the same config no less.
#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn deploy_keys_only_drain_nodes(pool: PgPool) {
    let (operator, deploy) = (key(), key());
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.json");
    let signed = anastro_api_types::SignedConfig {
        pq: None,
        config: format!(
            "[cluster]\nname = \"c\"\nid = \"c_test\"\ncontrol_plane = [\"cp1\"]\noperator_keys = [\"{operator}\"]\ndeploy_keys = [\"{deploy}\"]\n"
        ),
        issued_at: 0,
        signer: operator.to_string(),
        signature: String::new(),
        endpoints: Default::default(),
        wellknown: None,
    };
    std::fs::write(&path, serde_json::to_vec(&signed).unwrap()).unwrap();
    let api = Api(app(
        AppState {
            db: Some(pool.into()),
            operators: Some(anastro_api::follow_operator_keys(path.clone())),
            deployers: Some(anastro_api::follow_deploy_keys(path)),
            ..Default::default()
        },
        ServeOptions { ui_dir: None },
    ));
    assert_eq!(api.get("/healthz", Some(deploy)).await.0, StatusCode::OK);
    assert_eq!(api.get("/v1/hosts", Some(deploy)).await.0, StatusCode::OK);
    assert_eq!(
        api.get("/v1/cluster/nodes", Some(deploy)).await.0,
        StatusCode::OK
    );
    assert_eq!(
        api.call(Method::POST, "/v1/hosts/cp1/drain", Some(deploy), None)
            .await
            .0,
        StatusCode::NOT_FOUND,
        "allowed, to a host that isn't there"
    );
    for path in ["/v1/orgs", "/v1/cluster/audit", "/v1/projects"] {
        assert_eq!(
            api.get(path, Some(deploy)).await.0,
            StatusCode::FORBIDDEN,
            "{path}"
        );
    }
    assert_eq!(api.get("/v1/hosts", Some(operator)).await.0, StatusCode::OK);
}

/// Invites and recovery links (§18.3) carry a key the issuer's client made;
/// the cluster admits that key only to say what it's for and to redeem itself,
/// once, enrolling the holder's own device key.
#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn invites_and_recovery_links_redeem_their_own_key(pool: PgPool) {
    let db = Db::from(pool.clone());
    let laptop = key();
    anastro_db::auth::bootstrap_admin(&db, "admin", &laptop.to_string())
        .await
        .unwrap();
    let api = Api::new(pool.clone());
    let (_, me) = api.get("/v1/auth/whoami", Some(laptop)).await;
    let admin: uuid::Uuid = me["id"].as_str().unwrap().parse().unwrap();
    let anastro_db::orgs::Created::Created(acme) = anastro_db::orgs::create_org(&db, "acme", admin)
        .await
        .unwrap()
    else {
        panic!()
    };
    anastro_db::orgs::create_project(&db, acme.id, "api", None, Some(admin), "test")
        .await
        .unwrap();
    let post = |who: EndpointId, path: &str, body: Value| {
        let path = path.to_owned();
        let api = &api;
        async move { api.call(Method::POST, &path, Some(who), Some(body)).await }
    };
    let invite = |endpoint_id: String| json!({ "email": "Dana@Example.com", "project": "api", "endpoint_id": endpoint_id });

    // The link's key: an endpoint ID nobody has.
    assert_eq!(
        post(laptop, "/v1/orgs/acme/invites", invite("nope".into()))
            .await
            .0,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        post(laptop, "/v1/orgs/acme/invites", invite(laptop.to_string()))
            .await
            .0,
        StatusCode::CONFLICT
    );
    let ticket = key();
    let (status, created) = post(laptop, "/v1/orgs/acme/invites", invite(ticket.to_string())).await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    assert_eq!(created["email"], "dana@example.com");
    assert!(created["nodes"].is_array() || created["nodes"].is_null());
    assert_eq!(
        anastro_db::auth::identities(&db).await.unwrap()[&ticket.to_string()],
        anastro_db::auth::Identity::Enrollment {
            id: created["id"].as_str().unwrap().parse().unwrap()
        },
        "relays and nodes admit the link's key"
    );

    // It says what it's for, and does nothing else.
    let (_, what) = api.get("/v1/auth/whoami", Some(ticket)).await;
    assert_eq!(
        (
            &what["kind"],
            &what["purpose"],
            &what["email"],
            &what["org"]
        ),
        (
            &json!("enrollment"),
            &json!("invite"),
            &json!("dana@example.com"),
            &json!("acme")
        )
    );
    assert_eq!(
        api.get("/v1/orgs", Some(ticket)).await.0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        api.get("/v1/projects", Some(ticket)).await.0,
        StatusCode::FORBIDDEN
    );

    // Redeemed for the invitee's own key, which can't be someone's already.
    let redeem = |endpoint_id: String| json!({ "endpoint_id": endpoint_id, "name": "dana's laptop", "user_name": "dana" });
    assert_eq!(
        post(
            ticket,
            "/v1/auth/enrollments/redeem",
            redeem(laptop.to_string())
        )
        .await
        .0,
        StatusCode::CONFLICT
    );
    let dana = key();
    let (status, device) = post(
        ticket,
        "/v1/auth/enrollments/redeem",
        redeem(dana.to_string()),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{device}");
    let (_, me) = api.get("/v1/auth/whoami", Some(dana)).await;
    assert_eq!((&me["kind"], &me["name"]), (&json!("user"), &json!("dana")));
    let (_, orgs) = api.get("/v1/orgs", Some(dana)).await;
    assert!(orgs.to_string().contains("acme"), "{orgs}");

    // Once: the spent key is nobody, and it's gone from the enrolled set.
    assert_eq!(
        api.get("/v1/auth/whoami", Some(ticket)).await.1["kind"],
        "anonymous"
    );
    assert_eq!(
        post(
            ticket,
            "/v1/auth/enrollments/redeem",
            redeem(key().to_string())
        )
        .await
        .0,
        StatusCode::FORBIDDEN
    );
    assert!(
        !anastro_db::auth::identities(&db)
            .await
            .unwrap()
            .contains_key(&ticket.to_string())
    );

    // An expired link's key is nobody either.
    let late = key();
    let (status, _) = post(
        laptop,
        "/v1/orgs/acme/invites",
        json!({ "email": "eve@example.com", "endpoint_id": late.to_string() }),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    sqlx::query("update auth.enrollments set expires_at = now() - interval '1 second' where endpoint_id = $1")
        .bind(late.to_string())
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(
        api.get("/v1/auth/whoami", Some(late)).await.1["kind"],
        "anonymous"
    );
    assert_eq!(
        post(
            late,
            "/v1/auth/enrollments/redeem",
            redeem(key().to_string())
        )
        .await
        .0,
        StatusCode::FORBIDDEN
    );

    // A recovery link, only from a cluster admin, adds a device to its user.
    let link = key();
    let body = json!({ "endpoint_id": link.to_string() });
    assert_eq!(
        post(dana, "/v1/users/admin/recovery-links", body.clone())
            .await
            .0,
        StatusCode::FORBIDDEN
    );
    let (status, issued) = post(laptop, "/v1/users/dana/recovery-links", body).await;
    assert_eq!(status, StatusCode::CREATED, "{issued}");
    let (_, what) = api.get("/v1/auth/whoami", Some(link)).await;
    assert_eq!(
        (&what["purpose"], &what["user_name"]),
        (&json!("recovery"), &json!("dana"))
    );
    let phone = key();
    let (status, _) = post(
        link,
        "/v1/auth/enrollments/redeem",
        json!({ "endpoint_id": phone.to_string(), "name": "phone" }),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(
        api.get("/v1/auth/whoami", Some(phone)).await.1["name"],
        "dana"
    );
    assert_eq!(
        api.get("/v1/auth/whoami", Some(dana)).await.1["name"],
        "dana"
    );

    assert_eq!(count_events(&pool, "org.invite.accepted").await, 1);
    assert_eq!(count_events(&pool, "user.recovered").await, 1);

    // An invite is still its issuer's to give when it's used: once they're
    // no longer an admin, the invites they kept let nobody in.
    let kept = key();
    let (status, _) = post(
        laptop,
        "/v1/orgs/acme/invites",
        json!({ "email": "mallory@example.com", "role": "admin", "endpoint_id": kept.to_string() }),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    sqlx::query("update auth.users set cluster_role = null where id = $1")
        .bind(admin)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("update auth.org_members set role = 'member' where user_id = $1")
        .bind(admin)
        .execute(&pool)
        .await
        .unwrap();
    let (status, _) = post(
        kept,
        "/v1/auth/enrollments/redeem",
        json!({ "endpoint_id": key().to_string(), "name": "mallory" }),
    )
    .await;
    assert_ne!(status, StatusCode::CREATED);
    let mallory: Option<uuid::Uuid> =
        sqlx::query_scalar("select id from auth.users where name = 'mallory'")
            .fetch_optional(&pool)
            .await
            .unwrap();
    assert_eq!(mallory, None);
}
