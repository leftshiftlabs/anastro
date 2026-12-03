//! The cluster's users through the API, on real Postgres (`just test`):
//! cluster admins list them, disable and enable them and set their cluster
//! roles, the cluster keeps an enabled admin, and a disabled user's devices,
//! keys and live connections stop at once (§18.1, §18.9).

use std::time::Duration;

use anastro_api::{AppState, ServeOptions, app};
use anastro_db::{Db, PgPool};
use anastro_iroh_transport::{EndpointId, Peer, SecretKey};
use axum::Router;
use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use futures::StreamExt;
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tower::ServiceExt;
use uuid::Uuid;

struct Api(Router);

impl Api {
    fn new(pool: PgPool) -> Self {
        let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
        Self(app(
            AppState {
                db: Some(pool.into()),
                ..Default::default()
            },
            ServeOptions { ui_dir: None },
        ))
    }

    fn request(who: EndpointId, method: Method, path: &str, body: Option<Value>) -> Request<Body> {
        let mut req = Request::builder().method(method).uri(path);
        if body.is_some() {
            req = req.header("content-type", "application/json");
        }
        let mut req = req
            .body(body.map_or(Body::empty(), |b| Body::from(b.to_string())))
            .unwrap();
        req.extensions_mut().insert(Peer(who));
        req
    }

    async fn call(
        &self,
        who: EndpointId,
        method: Method,
        path: &str,
        body: Option<Value>,
    ) -> (StatusCode, Value) {
        let res = self
            .0
            .clone()
            .oneshot(Self::request(who, method, path, body))
            .await
            .unwrap();
        let status = res.status();
        let bytes = res.into_body().collect().await.unwrap().to_bytes();
        (status, serde_json::from_slice(&bytes).unwrap_or_default())
    }

    async fn get(&self, who: EndpointId, path: &str) -> (StatusCode, Value) {
        self.call(who, Method::GET, path, None).await
    }

    async fn post(&self, who: EndpointId, path: &str) -> (StatusCode, Value) {
        self.call(who, Method::POST, path, None).await
    }

    async fn set_role(&self, who: EndpointId, user: &str, role: Value) -> (StatusCode, Value) {
        self.call(
            who,
            Method::PUT,
            &format!("/v1/cluster/users/{user}/cluster-role"),
            Some(json!({ "cluster_role": role })),
        )
        .await
    }

    async fn name(&self, who: EndpointId) -> Option<String> {
        let (_, me) = self.get(who, "/v1/auth/whoami").await;
        me["name"].as_str().map(str::to_owned)
    }

    /// An API key for `who`.
    async fn key(&self, who: EndpointId) -> EndpointId {
        let key = SecretKey::generate().public();
        let (status, made) = self
            .call(
                who,
                Method::POST,
                "/v1/auth/keys",
                Some(json!({ "name": "ci", "ttl_seconds": 3600, "endpoint_id": key.to_string() })),
            )
            .await;
        assert_eq!(status, StatusCode::CREATED, "{made}");
        key
    }

    /// The cluster's audit records of type `type_`.
    async fn events(&self, admin: EndpointId, type_: &str) -> Vec<Value> {
        let (status, v) = self
            .get(admin, &format!("/v1/cluster/audit?action={type_}"))
            .await;
        assert_eq!(status, StatusCode::OK, "{v}");
        v.as_array().unwrap().clone()
    }
}

async fn user(pool: &PgPool, name: &str, cluster_role: Option<&str>) -> (Uuid, EndpointId) {
    let key = SecretKey::generate().public();
    let mut tx = pool.begin().await.unwrap();
    let id = anastro_db::auth::create_user(&mut tx, name, cluster_role)
        .await
        .unwrap();
    anastro_db::auth::add_device(&mut tx, id, &key.to_string(), "laptop", None)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    (id, key)
}

async fn enrolled(db: &Db, endpoint: EndpointId) -> bool {
    anastro_db::auth::identities(db)
        .await
        .unwrap()
        .contains_key(&endpoint.to_string())
}

fn names(v: &Value) -> Vec<&str> {
    v.as_array()
        .unwrap()
        .iter()
        .map(|u| u["name"].as_str().unwrap())
        .collect()
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn disabled_users_stop_authenticating_at_once(pool: PgPool) {
    let api = Api::new(pool.clone());
    let db = Db::from(pool.clone());
    let (alice_id, alice) = user(&pool, "alice", Some("cluster:admin")).await;
    let (bob_id, bob) = user(&pool, "bob", None).await;
    let (_, carol) = user(&pool, "carol", Some("cluster:viewer")).await;

    // Only cluster admins see the cluster's users.
    for who in [bob, carol] {
        assert_eq!(
            api.get(who, "/v1/cluster/users").await.0,
            StatusCode::FORBIDDEN
        );
    }
    let (status, all) = api.get(alice, "/v1/cluster/users").await;
    assert_eq!(status, StatusCode::OK, "{all}");
    assert_eq!(names(&all), ["alice", "bob", "carol"]);
    assert_eq!(all[0]["id"], json!(alice_id));
    assert_eq!(all[0]["cluster_role"], "cluster:admin");
    assert_eq!(all[1]["cluster_role"], Value::Null);
    assert_eq!(all[1]["disabled_at"], Value::Null);

    // Bob has a key, and a live stream of his personal org.
    let bob_key = api.key(bob).await;
    assert_eq!(api.name(bob_key).await.as_deref(), Some("bob"));
    let (personal, _) = anastro_db::orgs::user_orgs(&db, bob_id)
        .await
        .unwrap()
        .remove(0);
    let res = api
        .0
        .clone()
        .oneshot(Api::request(
            bob,
            Method::GET,
            &format!("/v1/orgs/{}/events", personal.id),
            None,
        ))
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    let mut stream = res.into_body().into_data_stream();
    assert!(stream.next().await.is_some(), "the stream opens");

    let (status, disabled) = api.post(alice, "/v1/cluster/users/bob/disable").await;
    assert_eq!(status, StatusCode::OK, "{disabled}");
    assert!(disabled["disabled_at"].is_string());

    // Neither his device nor his key is anyone now, nor in the enrolled set,
    // and his stream ends.
    assert_eq!(api.name(bob).await, None);
    assert_eq!(api.name(bob_key).await, None);
    assert!(!enrolled(&db, bob).await);
    assert!(!enrolled(&db, bob_key).await);
    let ended = tokio::time::timeout(Duration::from_secs(5), async {
        while stream.next().await.is_some() {}
    })
    .await;
    assert!(ended.is_ok(), "a disabled user's live stream ends");

    let (_, only) = api.get(alice, "/v1/cluster/users?disabled=true").await;
    assert_eq!(names(&only), ["bob"]);
    let (_, others) = api.get(alice, "/v1/cluster/users?disabled=false").await;
    assert_eq!(names(&others), ["alice", "carol"]);

    // Disabling him again changes nothing, and records nothing.
    let by_id = format!("/v1/cluster/users/{bob_id}/disable");
    assert_eq!(api.post(alice, &by_id).await.0, StatusCode::OK);
    let events = api.events(alice, "user.disabled").await;
    assert_eq!(events.len(), 1);
    assert_eq!(events[0]["subject"], format!("user:{bob_id}"));
    assert_eq!(events[0]["payload"]["by"], format!("user:{alice_id}"));
    assert_eq!(
        api.post(alice, "/v1/cluster/users/nobody/disable").await.0,
        StatusCode::NOT_FOUND
    );

    // Enabled again, his devices are back, but not the key he had before
    // (§18.4): he makes new ones.
    let (status, enabled) = api.post(alice, "/v1/cluster/users/bob/enable").await;
    assert_eq!(status, StatusCode::OK, "{enabled}");
    assert_eq!(enabled["disabled_at"], Value::Null);
    assert_eq!(api.name(bob).await.as_deref(), Some("bob"));
    assert!(enrolled(&db, bob).await);
    assert_eq!(api.name(bob_key).await, None);
    assert!(!enrolled(&db, bob_key).await);
    let new_key = api.key(bob).await;
    assert_eq!(api.name(new_key).await.as_deref(), Some("bob"));
    assert_eq!(api.events(alice, "user.enabled").await.len(), 1);
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn the_cluster_keeps_an_enabled_admin(pool: PgPool) {
    let api = Api::new(pool.clone());
    let (alice_id, alice) = user(&pool, "alice", Some("cluster:admin")).await;
    let (carol_id, carol) = user(&pool, "carol", Some("cluster:viewer")).await;

    // Not yourself, and not the last admin.
    assert_eq!(
        api.post(alice, "/v1/cluster/users/alice/disable").await.0,
        StatusCode::CONFLICT
    );
    assert_eq!(
        api.set_role(alice, "alice", Value::Null).await.0,
        StatusCode::CONFLICT
    );
    assert_eq!(
        api.set_role(alice, "alice", json!("cluster:viewer"))
            .await
            .0,
        StatusCode::CONFLICT
    );
    assert_eq!(
        api.set_role(alice, "carol", json!("cluster:owner")).await.0,
        StatusCode::UNPROCESSABLE_ENTITY
    );
    // Only admins make admins.
    assert_eq!(
        api.set_role(carol, "carol", json!("cluster:admin")).await.0,
        StatusCode::FORBIDDEN
    );

    let (status, carol_now) = api.set_role(alice, "carol", json!("cluster:admin")).await;
    assert_eq!(status, StatusCode::OK, "{carol_now}");
    assert_eq!(carol_now["cluster_role"], "cluster:admin");
    let changed = api.events(alice, "user.cluster_role_changed").await;
    assert_eq!(changed.len(), 1);
    assert_eq!(
        (
            &changed[0]["subject"],
            &changed[0]["payload"]["role"],
            &changed[0]["payload"]["from"],
            &changed[0]["payload"]["by"],
        ),
        (
            &json!(format!("user:{carol_id}")),
            &json!("cluster:admin"),
            &json!("cluster:viewer"),
            &json!(format!("user:{alice_id}")),
        )
    );

    // With another admin, Alice may step down, and is no admin at once.
    let (status, alice_now) = api.set_role(alice, "alice", Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{alice_now}");
    assert_eq!(alice_now["cluster_role"], Value::Null);
    assert_eq!(
        api.get(alice, "/v1/cluster/users").await.0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        api.set_role(carol, "carol", Value::Null).await.0,
        StatusCode::CONFLICT
    );

    // A disabled admin doesn't count.
    assert_eq!(
        api.set_role(carol, "alice", json!("cluster:admin")).await.0,
        StatusCode::OK
    );
    assert_eq!(
        api.post(carol, "/v1/cluster/users/alice/disable").await.0,
        StatusCode::OK
    );
    assert_eq!(
        api.set_role(carol, "carol", json!("cluster:operator"))
            .await
            .0,
        StatusCode::CONFLICT
    );
    // Setting the role someone has records nothing.
    assert_eq!(
        api.set_role(carol, "carol", json!("cluster:admin")).await.0,
        StatusCode::OK
    );
    assert_eq!(
        api.events(carol, "user.cluster_role_changed").await.len(),
        3
    );
}

/// Two admins disabling each other at once leave one.
#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn admins_disabling_each_other_leave_one(pool: PgPool) {
    let db = Db::from(pool.clone());
    let (alice, _) = user(&pool, "alice", Some("cluster:admin")).await;
    let (bob, _) = user(&pool, "bob", Some("cluster:admin")).await;
    let (a, b) = tokio::join!(
        anastro_db::auth::set_user_disabled(&db, bob, true, alice),
        anastro_db::auth::set_user_disabled(&db, alice, true, bob),
    );
    let changed = [a.unwrap(), b.unwrap()]
        .into_iter()
        .filter(|o| matches!(o, anastro_db::auth::UserChange::Changed(_)))
        .count();
    assert_eq!(changed, 1);
    let enabled = anastro_db::auth::list_users(&db, Some(false))
        .await
        .unwrap();
    assert_eq!(enabled.len(), 1);
    assert_eq!(enabled[0].cluster_role.as_deref(), Some("cluster:admin"));
}

/// Disabling a user and changing a cluster role are sensitive (§18.2): an
/// admin's API key lists users but changes none.
#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn user_changes_need_a_device(pool: PgPool) {
    let api = Api::new(pool.clone());
    let (_, alice) = user(&pool, "alice", Some("cluster:admin")).await;
    user(&pool, "bob", None).await;
    let key = api.key(alice).await;
    assert_eq!(api.get(key, "/v1/cluster/users").await.0, StatusCode::OK);
    for path in [
        "/v1/cluster/users/bob/disable",
        "/v1/cluster/users/bob/enable",
    ] {
        assert_eq!(api.post(key, path).await.0, StatusCode::FORBIDDEN, "{path}");
    }
    assert_eq!(
        api.set_role(key, "bob", json!("cluster:admin")).await.0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        api.post(alice, "/v1/cluster/users/bob/disable").await.0,
        StatusCode::OK
    );
}

/// Users are found by ID or name, so no name is an ID (§18.1).
#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn no_user_is_named_like_an_id(pool: PgPool) {
    let id = Uuid::now_v7();
    for name in [
        id.to_string(),
        id.simple().to_string(),
        id.braced().to_string(),
        id.urn().to_string(),
        id.to_string().to_uppercase(),
    ] {
        let mut tx = pool.begin().await.unwrap();
        assert!(
            anastro_db::auth::create_user(&mut tx, &name, None)
                .await
                .is_err(),
            "{name}"
        );
    }
    let mut tx = pool.begin().await.unwrap();
    anastro_db::auth::create_user(&mut tx, "0123-abc", None)
        .await
        .unwrap();
}
