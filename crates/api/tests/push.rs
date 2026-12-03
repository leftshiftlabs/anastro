//! Push notifications through APNs (§15.7), against a fake APNs, on real
//! Postgres (`just test`).

use std::sync::{Arc, Mutex};

use anastro_api::push::Apns;
use anastro_api::{AppState, ServeOptions, app};
use anastro_db::{Db, PgPool};
use anastro_iroh_transport::{EndpointId, Peer, SecretKey};
use axum::Router;
use axum::body::Body;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, Method, Request, StatusCode};
use data_encoding::BASE64URL_NOPAD;
use http_body_util::BodyExt;
use p256::ecdsa::signature::Verifier as _;
use p256::ecdsa::{Signature, SigningKey, VerifyingKey};
use p256::elliptic_curve::Generate;
use p256::pkcs8::{EncodePrivateKey, LineEnding};
use serde_json::{Value, json};
use tower::ServiceExt;
use uuid::Uuid;

const GONE: &str = "dead00000000000000000000000000000000000000000000000000000000beef";
const SANDBOX_ONLY: &str = "5a5a00000000000000000000000000000000000000000000000000000000cafe";

/// What the fake APNs was sent: the environment, token, headers and body.
#[derive(Debug, Clone)]
struct Seen {
    sandbox: bool,
    token: String,
    headers: HeaderMap,
    body: Value,
}

type Log = Arc<Mutex<Vec<Seen>>>;

async fn fake_apns(key: VerifyingKey) -> (String, Log) {
    async fn take(
        State((log, key, sandbox)): State<(Log, VerifyingKey, bool)>,
        Path(token): Path<String>,
        headers: HeaderMap,
        axum::Json(body): axum::Json<Value>,
    ) -> (StatusCode, axum::Json<Value>) {
        let jwt = headers["authorization"]
            .to_str()
            .unwrap()
            .strip_prefix("bearer ")
            .or_else(|| {
                headers["authorization"]
                    .to_str()
                    .unwrap()
                    .strip_prefix("Bearer ")
            })
            .unwrap()
            .to_owned();
        let (input, sig) = jwt.rsplit_once('.').unwrap();
        let sig = Signature::from_slice(&BASE64URL_NOPAD.decode(sig.as_bytes()).unwrap()).unwrap();
        if key.verify(input.as_bytes(), &sig).is_err() {
            return (
                StatusCode::FORBIDDEN,
                axum::Json(json!({ "reason": "InvalidProviderToken" })),
            );
        }
        log.lock().unwrap().push(Seen {
            sandbox,
            token: token.clone(),
            headers,
            body,
        });
        match token.as_str() {
            GONE => (
                StatusCode::GONE,
                axum::Json(json!({ "reason": "Unregistered" })),
            ),
            SANDBOX_ONLY if !sandbox => (
                StatusCode::BAD_REQUEST,
                axum::Json(json!({ "reason": "BadDeviceToken" })),
            ),
            _ => (StatusCode::OK, axum::Json(json!({}))),
        }
    }
    let log = Log::default();
    let app = Router::new()
        .route(
            "/3/device/{token}",
            axum::routing::post(take).with_state((log.clone(), key, false)),
        )
        .route(
            "/sandbox/3/device/{token}",
            axum::routing::post(take).with_state((log.clone(), key, true)),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (url, log)
}

async fn apns() -> (Arc<Apns>, Log, VerifyingKey) {
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
    let key = SigningKey::generate();
    let pem = key.to_pkcs8_pem(LineEnding::LF).unwrap();
    let verifying = *key.verifying_key();
    let (url, log) = fake_apns(verifying).await;
    let apns = Apns::new("KNBPD99JQM", "ABC123DEFG", "com.example.anastro", &pem)
        .unwrap()
        .with_urls(&url, &format!("{url}/sandbox"));
    (Arc::new(apns), log, verifying)
}

struct Api(Router);

impl Api {
    fn new(pool: PgPool, push: Option<Arc<Apns>>) -> Self {
        Self(app(
            AppState {
                db: Some(pool.into()),
                cluster_id: Some("c_test".into()),
                push,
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
}

/// The phone's user, as the cluster's first admin, and their org's project.
async fn setup(pool: &PgPool) -> (EndpointId, Uuid, Uuid) {
    let db = Db::from(pool.clone());
    let phone = SecretKey::generate().public();
    anastro_db::auth::bootstrap_admin(&db, "admin", &phone.to_string())
        .await
        .unwrap();
    let (user,): (Uuid,) = sqlx::query_as("select id from auth.users where name = 'admin'")
        .fetch_one(pool)
        .await
        .unwrap();
    let (org, project) = (Uuid::now_v7(), Uuid::now_v7());
    sqlx::query("insert into auth.orgs (id, name) values ($1, 'acme')")
        .bind(org)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("insert into auth.org_members (org_id, user_id, role) values ($1, $2, 'owner')")
        .bind(org)
        .bind(user)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("insert into auth.projects (id, org_id, name) values ($1, $2, 'api')")
        .bind(project)
        .bind(org)
        .execute(pool)
        .await
        .unwrap();
    (phone, user, project)
}

async fn running_thread(pool: &PgPool, project: Uuid, user: Uuid) -> Uuid {
    let db = Db::from(pool.clone());
    let t = anastro_db::threads::create(
        &db,
        anastro_db::threads::NewThread {
            project_id: project,
            title: "Fix the build",
            user,
            access: "supervised",
            model: None,
            forked_from: None,
            side_of: None,
        },
    )
    .await
    .unwrap();
    let session = Uuid::now_v7();
    sqlx::query("insert into pi.sessions (id) values ($1)")
        .bind(session)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query(
        "insert into pi.threads (thread_id, session_id, conversation_id, project_id, access, status) \
         values ($1, $2, 1, $3, 'supervised', 'running')",
    )
    .bind(t.id)
    .bind(session)
    .bind(project)
    .execute(pool)
    .await
    .unwrap();
    t.id
}

async fn set_status(pool: &PgPool, thread: Uuid, status: &str, waiting_on: Option<&str>) {
    sqlx::query("update pi.threads set status = $2, waiting_on = $3 where thread_id = $1")
        .bind(thread)
        .bind(status)
        .bind(waiting_on)
        .execute(pool)
        .await
        .unwrap();
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn phones_register_tokens_and_take_a_test(pool: PgPool) {
    let (phone, _, _) = setup(&pool).await;
    let (apns, log, verifying) = apns().await;
    let api = Api::new(pool.clone(), Some(apns));
    let token = "AB".repeat(32);
    let put = |body: Value| {
        api.call(
            Method::PUT,
            "/v1/auth/devices/push",
            Some(phone),
            Some(body),
        )
    };

    assert_eq!(
        put(json!({ "token": "not hex" })).await.0,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        api.call(
            Method::PUT,
            "/v1/auth/devices/push",
            None,
            Some(json!({ "token": token }))
        )
        .await
        .0,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        put(json!({ "token": token, "sandbox": true })).await.0,
        StatusCode::NO_CONTENT
    );

    let (status, results) = api
        .call(
            Method::POST,
            "/v1/auth/devices/push/test",
            Some(phone),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{results}");
    assert_eq!(results[0]["delivered"], true, "{results}");
    assert_eq!(results[0]["endpoint_id"], phone.to_string());
    let seen = log.lock().unwrap().clone();
    assert_eq!(seen.len(), 1);
    let s = &seen[0];
    assert!(s.sandbox);
    assert_eq!(s.token, "ab".repeat(32), "kept lowercase");
    assert_eq!(s.headers["apns-topic"], "com.example.anastro");
    assert_eq!(s.headers["apns-push-type"], "alert");
    assert_eq!(s.body["aps"]["alert"]["title"], "Test notification");
    assert_eq!(s.body["aps"]["badge"], 0);
    // The provider token: ES256 by the key, with its ID, from the team.
    let jwt = s.headers["authorization"]
        .to_str()
        .unwrap()
        .split(' ')
        .nth(1)
        .unwrap();
    let mut parts = jwt.split('.');
    let header: Value = serde_json::from_slice(
        &BASE64URL_NOPAD
            .decode(parts.next().unwrap().as_bytes())
            .unwrap(),
    )
    .unwrap();
    let claims: Value = serde_json::from_slice(
        &BASE64URL_NOPAD
            .decode(parts.next().unwrap().as_bytes())
            .unwrap(),
    )
    .unwrap();
    assert_eq!(header, json!({ "alg": "ES256", "kid": "ABC123DEFG" }));
    assert_eq!(claims["iss"], "KNBPD99JQM");
    let _ = verifying;

    // Without the key, there's nothing to test.
    let without = Api::new(pool.clone(), None);
    assert_eq!(
        without
            .call(
                Method::POST,
                "/v1/auth/devices/push/test",
                Some(phone),
                None
            )
            .await
            .0,
        StatusCode::SERVICE_UNAVAILABLE
    );

    assert_eq!(
        api.call(Method::DELETE, "/v1/auth/devices/push", Some(phone), None)
            .await
            .0,
        StatusCode::NO_CONTENT
    );
    let (_, results) = api
        .call(
            Method::POST,
            "/v1/auth/devices/push/test",
            Some(phone),
            None,
        )
        .await;
    assert_eq!(results, json!([]));
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn threads_tell_their_people_what_they_need(pool: PgPool) {
    let db = Db::from(pool.clone());
    let (phone, user, project) = setup(&pool).await;
    let (apns, log, _) = apns().await;
    let api = Api::new(pool.clone(), Some(apns.clone()));
    let token = "ab".repeat(32);
    let (status, _) = api
        .call(
            Method::PUT,
            "/v1/auth/devices/push",
            Some(phone),
            Some(json!({ "token": token })),
        )
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let t = running_thread(&pool, project, user).await;

    // It asks a question: "Input needed", counted on the badge, opening it.
    set_status(&pool, t, "waiting", Some("question")).await;
    anastro_api::push::deliver_due(&db, &apns).await.unwrap();
    let seen = log.lock().unwrap().drain(..).collect::<Vec<_>>();
    assert_eq!(seen.len(), 1);
    let s = &seen[0];
    assert!(!s.sandbox);
    assert_eq!(s.body["aps"]["alert"]["title"], "Input needed");
    assert_eq!(s.body["aps"]["alert"]["body"], "Fix the build");
    assert_eq!(s.body["aps"]["badge"], 1);
    assert_eq!(s.body["aps"]["thread-id"], t.to_string());
    assert_eq!(
        s.body["link"],
        format!("anastro://projects/{project}/threads/{t}")
    );
    assert_eq!(s.headers["apns-collapse-id"], t.to_string());
    assert_eq!(s.headers["apns-priority"], "10");

    // Answered, it runs again: only the badge changes.
    set_status(&pool, t, "running", None).await;
    anastro_api::push::deliver_due(&db, &apns).await.unwrap();
    let seen = log.lock().unwrap().drain(..).collect::<Vec<_>>();
    assert_eq!(seen[0].body, json!({ "aps": { "badge": 0 } }));
    assert_eq!(seen[0].headers["apns-priority"], "5");

    // Done.
    set_status(&pool, t, "idle", None).await;
    anastro_api::push::deliver_due(&db, &apns).await.unwrap();
    let seen = log.lock().unwrap().drain(..).collect::<Vec<_>>();
    assert_eq!(seen[0].body["aps"]["alert"]["title"], "Thread completed");

    // Waiting, then running again before it's sent: no stale notice.
    set_status(&pool, t, "running", None).await;
    set_status(&pool, t, "waiting", Some("approval")).await;
    set_status(&pool, t, "running", None).await;
    anastro_api::push::deliver_due(&db, &apns).await.unwrap();
    let seen = log.lock().unwrap().drain(..).collect::<Vec<_>>();
    assert!(
        seen.iter().all(|s| s.body["aps"].get("alert").is_none()),
        "{seen:?}"
    );

    // A token the phone said was production but is the sandbox's: moved.
    anastro_db::push::set_token(&db, user, &phone.to_string(), SANDBOX_ONLY, false)
        .await
        .unwrap();
    set_status(&pool, t, "failed", None).await;
    anastro_api::push::deliver_due(&db, &apns).await.unwrap();
    let seen = log.lock().unwrap().drain(..).collect::<Vec<_>>();
    assert_eq!(
        seen.iter().map(|s| s.sandbox).collect::<Vec<_>>(),
        [false, true]
    );
    assert_eq!(seen[1].body["aps"]["alert"]["title"], "Thread failed");
    let mine = anastro_db::push::devices(&db, user).await.unwrap();
    assert!(mine[0].sandbox);

    // APNs says the app is gone: so is the token.
    anastro_db::push::set_token(&db, user, &phone.to_string(), GONE, false)
        .await
        .unwrap();
    set_status(&pool, t, "running", None).await;
    set_status(&pool, t, "waiting", Some("approval")).await;
    anastro_api::push::deliver_due(&db, &apns).await.unwrap();
    assert!(
        anastro_db::push::devices(&db, user)
            .await
            .unwrap()
            .is_empty()
    );
    let (n,): (i64,) = sqlx::query_as("select count(*) from threads.push_outbox")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(n, 0);
}
