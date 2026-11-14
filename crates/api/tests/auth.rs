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
    let (status, body) = api.get("/v1/cluster/nodes", Some(admin)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body[0]["name"], "cp1");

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
async fn new_device_login_approval_and_revocation(pool: PgPool) {
    let db = Db::from(pool.clone());
    let laptop = key();
    let phone = key();
    anastro_db::auth::bootstrap_admin(&db, "admin", &laptop.to_string())
        .await
        .unwrap();
    let api = Api::new(pool.clone());

    let start =
        |endpoint_id: String, name: &str| json!({ "endpoint_id": endpoint_id, "name": name });
    let (status, _) = api
        .call(
            Method::POST,
            "/v1/auth/device-logins",
            None,
            Some(start("nope".into(), "x")),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _) = api
        .call(
            Method::POST,
            "/v1/auth/device-logins",
            None,
            Some(start(phone.to_string(), " ")),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _) = api
        .call(
            Method::POST,
            "/v1/auth/device-logins",
            None,
            Some(start(laptop.to_string(), "again")),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT);

    let (status, login) = api
        .call(
            Method::POST,
            "/v1/auth/device-logins",
            None,
            Some(start(phone.to_string(), "phone")),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED);
    let poll = format!("/v1/auth/device-logins/{}", login["id"].as_str().unwrap());
    assert_eq!(api.get(&poll, None).await.1["status"], "pending");

    let approve = json!({ "code": login["code"] });
    let (status, _) = api
        .call(
            Method::POST,
            "/v1/auth/device-logins/approve",
            None,
            Some(approve.clone()),
        )
        .await;
    assert_eq!(
        status,
        StatusCode::UNAUTHORIZED,
        "approving needs a signed-in user"
    );
    let (status, device) = api
        .call(
            Method::POST,
            "/v1/auth/device-logins/approve",
            Some(laptop),
            Some(approve.clone()),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(device["name"], "phone");
    assert_eq!(api.get(&poll, None).await.1["status"], "approved");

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
        3,
        "approve + two revokes"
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

    let login =
        |info: Value| json!({ "endpoint_id": phone.to_string(), "name": "phone", "info": info });
    let (status, _) = api
        .call(
            Method::POST,
            "/v1/auth/device-logins",
            None,
            Some(login(json!({ "hostname": "x".repeat(129) }))),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _) = api
        .call(
            Method::POST,
            "/v1/auth/device-logins",
            None,
            Some(login(json!({ "kind": "toaster" }))),
        )
        .await;
    assert!(status.is_client_error(), "{status}");
    let (status, started) = api
        .call(
            Method::POST,
            "/v1/auth/device-logins",
            None,
            Some(login(json!({
                "kind": "phone",
                "os": "ios",
                "os_version": " 26.1 ",
                "model": "iPhone17,1",
                "hostname": "",
            }))),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED);
    let (status, device) = api
        .call(
            Method::POST,
            "/v1/auth/device-logins/approve",
            Some(laptop),
            Some(json!({ "code": started["code"] })),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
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

/// The operator keys in the node's config drain hosts for a rollout, and do
/// nothing else on the cluster API (§9.6).
#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn operator_keys_only_drain_nodes(pool: PgPool) {
    let operator = key();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.json");
    let signed = anastro_api_types::SignedConfig {
        config: format!(
            "[cluster]\nname = \"c\"\nid = \"c_test\"\ncontrol_plane = [\"cp1\"]\noperator_keys = [\"{operator}\"]\n"
        ),
        issued_at: 0,
        signer: operator.to_string(),
        signature: String::new(),
        endpoints: Default::default(),
    };
    std::fs::write(&path, serde_json::to_vec(&signed).unwrap()).unwrap();
    let api = Api(app(
        AppState {
            db: Some(pool.into()),
            operators: Some(anastro_api::follow_operator_keys(path)),
            ..Default::default()
        },
        ServeOptions { ui_dir: None },
    ));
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
