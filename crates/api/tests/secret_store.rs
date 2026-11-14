//! The cluster secret store through the cluster API (§8.3), on real Postgres
//! (`just test`): apid passes each request to a real `secretd` on a socket,
//! for cluster admins only; a reveal needs a fresh strong sign-in, and every
//! write, reveal and removal is audited.

use anastro_api::auth::web::WebAuth;
use anastro_api::{AppState, ServeOptions, app};
use anastro_db::sessions::{AuthMethod, Lifetimes};
use anastro_db::{Db, PgPool};
use anastro_iroh_transport::{EndpointId, Peer, SecretKey};
use anastro_secretd::{Key, Secretd};
use axum::Router;
use axum::body::Body;
use axum::http::{Method, Request, StatusCode, header};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tower::ServiceExt;
use uuid::Uuid;

const STEP_UP: &str = "urn:anastro:problem:step-up-required";
const HOST: &str = "ui.example.test";
const ORIGIN: &str = "https://ui.example.test";

#[derive(Clone)]
enum As {
    Device(EndpointId),
    Session { token: String, binding: String },
}

struct World {
    api: Router,
    pool: PgPool,
    _dir: tempfile::TempDir,
}

async fn world(pool: PgPool) -> World {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("secretd.sock");
    let secretd = Secretd::new(
        Db::from(pool.clone()),
        Key::from_hex(&"5a".repeat(32)).unwrap(),
        None,
    );
    tokio::spawn({
        let socket = socket.clone();
        async move { anastro_secretd::serve(&socket, secretd).await.unwrap() }
    });
    while !socket.exists() {
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    World {
        api: app(
            AppState {
                db: Some(pool.clone().into()),
                secrets: Some(anastro_secretd::client::Client::new(socket)),
                auth: std::sync::Arc::new(WebAuth {
                    ui_hostname: Some(HOST.to_owned()),
                    ..Default::default()
                }),
                ..Default::default()
            },
            ServeOptions { ui_dir: None },
        ),
        pool,
        _dir: dir,
    }
}

async fn call(
    api: &Router,
    who: &As,
    method: Method,
    path: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut req = Request::builder()
        .method(method)
        .uri(path)
        .header(header::HOST, HOST);
    if body.is_some() {
        req = req.header("content-type", "application/json");
    }
    if let As::Session { token, binding } = who {
        req = req
            .header(header::COOKIE, format!("anastro_session={token}"))
            .header(header::ORIGIN, ORIGIN)
            .header("x-anastro-account-binding", binding);
    }
    let mut req = req
        .body(body.map_or(Body::empty(), |b| Body::from(b.to_string())))
        .unwrap();
    if let As::Device(id) = who {
        req.extensions_mut().insert(Peer(*id));
    }
    let res = api.clone().oneshot(req).await.unwrap();
    let status = res.status();
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    (status, serde_json::from_slice(&bytes).unwrap_or_default())
}

/// A user with one device.
async fn user(pool: &PgPool, name: &str, role: Option<&str>) -> (Uuid, As) {
    let key = SecretKey::generate().public();
    let mut tx = pool.begin().await.unwrap();
    let id = anastro_db::auth::create_user(&mut tx, name, role)
        .await
        .unwrap();
    anastro_db::auth::add_device(&mut tx, id, &key.to_string(), "laptop", None)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    (id, As::Device(key))
}

async fn session(pool: &PgPool, user: Uuid, method: AuthMethod) -> As {
    let mut tx = pool.begin().await.unwrap();
    let s = anastro_db::sessions::create(
        &mut tx,
        user,
        "browser",
        "test",
        method,
        Lifetimes::default(),
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
    As::Session {
        token: s.token,
        binding: format!("session:{}", s.id),
    }
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn admins_set_rotate_reveal_and_remove(pool: PgPool) {
    let w = world(pool).await;
    let (admin_id, admin) = user(&w.pool, "root", Some("cluster:admin")).await;
    let (_, alice) = user(&w.pool, "alice", None).await;
    let (_, viewer) = user(&w.pool, "vera", Some("cluster:viewer")).await;
    let set = json!({ "path": "cloudflare/tunnel_token", "value": "tok-1", "consumers": ["cloudflared"] });

    // Only cluster admins.
    for who in [&alice, &viewer] {
        assert_eq!(
            call(&w.api, who, Method::GET, "/v1/cluster/secrets", None)
                .await
                .0,
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            call(
                &w.api,
                who,
                Method::PUT,
                "/v1/cluster/secrets",
                Some(set.clone())
            )
            .await
            .0,
            StatusCode::FORBIDDEN
        );
    }

    let (status, s) = call(
        &w.api,
        &admin,
        Method::PUT,
        "/v1/cluster/secrets",
        Some(set),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{s}");
    assert_eq!(s["version"], 1);
    assert_eq!(s["consumers"], json!(["cloudflared"]));
    assert!(s.get("value").is_none());
    let (status, r) = call(
        &w.api,
        &admin,
        Method::POST,
        "/v1/cluster/secrets/rotate",
        Some(json!({ "path": "cloudflare/tunnel_token" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{r}");
    assert_eq!(r["version"], 2);

    let (status, list) = call(&w.api, &admin, Method::GET, "/v1/cluster/secrets", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(list.as_array().unwrap().len(), 1);
    assert_eq!(list[0]["path"], "cloudflare/tunnel_token");
    assert!(!list.to_string().contains("tok-1"), "never values");

    // A device key proves itself on every request: it reveals.
    let reveal = |version: Option<i32>| {
        Some(json!({ "path": "cloudflare/tunnel_token", "version": version }))
    };
    let (status, v) = call(
        &w.api,
        &admin,
        Method::POST,
        "/v1/cluster/secrets/reveal",
        reveal(None),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{v}");
    assert_eq!(v["version"], 2);
    assert_eq!(v["value"].as_str().unwrap().len(), 64, "generated");
    let (_, old) = call(
        &w.api,
        &admin,
        Method::POST,
        "/v1/cluster/secrets/reveal",
        reveal(Some(1)),
    )
    .await;
    assert_eq!(old["value"], "tok-1");

    // A browser needs a passkey or OIDC sign-in within [auth] step_up.
    let fresh = session(&w.pool, admin_id, AuthMethod::Passkey).await;
    let (status, v) = call(
        &w.api,
        &fresh,
        Method::POST,
        "/v1/cluster/secrets/reveal",
        reveal(Some(1)),
    )
    .await;
    assert_eq!(
        (status, v["value"].as_str()),
        (StatusCode::OK, Some("tok-1"))
    );
    // Listing and setting don't.
    let code = session(&w.pool, admin_id, AuthMethod::DeviceCode).await;
    assert_eq!(
        call(&w.api, &code, Method::GET, "/v1/cluster/secrets", None)
            .await
            .0,
        StatusCode::OK
    );
    let (status, problem) = call(
        &w.api,
        &code,
        Method::POST,
        "/v1/cluster/secrets/reveal",
        reveal(None),
    )
    .await;
    assert_eq!(
        (status, &problem["type"]),
        (StatusCode::FORBIDDEN, &json!(STEP_UP)),
        "{problem}"
    );
    sqlx::query("update auth.web_sessions set auth_at = now() - interval '10 minutes'")
        .execute(&w.pool)
        .await
        .unwrap();
    let (status, problem) = call(
        &w.api,
        &fresh,
        Method::POST,
        "/v1/cluster/secrets/reveal",
        reveal(None),
    )
    .await;
    assert_eq!(
        (status, &problem["type"]),
        (StatusCode::FORBIDDEN, &json!(STEP_UP))
    );

    // What secretd refuses comes back as it said.
    let (status, _) = call(
        &w.api,
        &admin,
        Method::PUT,
        "/v1/cluster/secrets",
        Some(json!({ "path": "Bad/Path", "value": "x" })),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    let (status, _) = call(
        &w.api,
        &admin,
        Method::POST,
        "/v1/cluster/secrets/reveal",
        Some(json!({ "path": "no/such" })),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    let (status, _) = call(
        &w.api,
        &admin,
        Method::DELETE,
        "/v1/cluster/secrets?path=cloudflare/tunnel_token",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, _) = call(
        &w.api,
        &admin,
        Method::DELETE,
        "/v1/cluster/secrets?path=cloudflare/tunnel_token",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // Every write, reveal and removal is an event naming who, in the
    // cluster's audit log; the denied reveals are audited requests.
    let (status, audit) = call(
        &w.api,
        &admin,
        Method::GET,
        "/v1/cluster/audit?limit=100",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{audit}");
    let events = audit.as_array().unwrap();
    let of = |t: &str| events.iter().filter(|e| e["type"] == t).collect::<Vec<_>>();
    assert_eq!(of("secret.set").len(), 1);
    assert_eq!(of("secret.rotated").len(), 1);
    assert_eq!(of("secret.revealed").len(), 3);
    assert_eq!(of("secret.removed").len(), 1);
    assert_eq!(
        of("secret.set")[0]["payload"]["by"],
        format!("user:{admin_id}")
    );
    let denied = events
        .iter()
        .filter(|e| {
            e["payload"]["action"] == "reveal_cluster_secret" && e["payload"]["decision"] == "deny"
        })
        .count();
    assert_eq!(denied, 2);
    assert!(!audit.to_string().contains("tok-1"));
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn without_secretd_the_store_is_unavailable(pool: PgPool) {
    let api = app(
        AppState {
            db: Some(pool.clone().into()),
            ..Default::default()
        },
        ServeOptions { ui_dir: None },
    );
    let (_, admin) = user(&pool, "root", Some("cluster:admin")).await;
    let (status, problem) = call(&api, &admin, Method::GET, "/v1/cluster/secrets", None).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert!(problem["detail"].as_str().unwrap().contains("secrets/kek"));
}
