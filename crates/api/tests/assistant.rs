//! The assistant (docs/assistant.md) against a fake agents sidecar, on real
//! Postgres (`just test`).

use std::sync::{Arc, Mutex};

use anastro_api::auth::AgentsSocket;
use anastro_api::cluster::assistant;
use anastro_api::cluster::threads::Agents;
use anastro_api::{AppState, ServeOptions, app};
use anastro_api_types::threads::ThreadAccess;
use anastro_db::PgPool;
use anastro_iroh_transport::{EndpointId, Peer, SecretKey};
use axum::body::Body;
use axum::extract::{Path, State};
use axum::http::{Method, Request, StatusCode};
use axum::routing::{get, post};
use axum::{Json, Router};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tower::ServiceExt;
use uuid::Uuid;

#[derive(Clone)]
struct Fake {
    pool: PgPool,
    calls: Arc<Mutex<Vec<(String, Value)>>>,
}

fn state_of(thread: Uuid) -> Value {
    json!({
        "thread_id": thread, "session_id": "00000000-0000-7000-8000-00000000000a", "conversation_id": 1,
        "status": "idle", "pending_approvals": [], "pending_questions": [], "branches": [], "queued": [],
        "clear_pending": false,
    })
}

/// A sidecar that keeps `pi.threads` as the real one does: a thread started
/// on a message is running.
async fn sidecar(fake: Fake) -> String {
    let app = Router::new()
        .route(
            "/threads",
            post(|State(f): State<Fake>, Json(b): Json<Value>| async move {
                f.calls.lock().unwrap().push(("create".into(), b.clone()));
                let id: Uuid = b["thread_id"].as_str().unwrap().parse().unwrap();
                let project: Uuid = b["project_id"].as_str().unwrap().parse().unwrap();
                let session = Uuid::now_v7();
                sqlx::query("insert into pi.sessions (id) values ($1)")
                    .bind(session)
                    .execute(&f.pool)
                    .await
                    .unwrap();
                sqlx::query(
                    "insert into pi.threads (thread_id, session_id, conversation_id, project_id, access, status) \
                     values ($1, $2, 1, $3, 'supervised', $4)",
                )
                .bind(id)
                .bind(session)
                .bind(project)
                .bind(if b["message"].is_string() { "running" } else { "idle" })
                .execute(&f.pool)
                .await
                .unwrap();
                Json(state_of(id))
            }),
        )
        .route(
            "/threads/{id}",
            get(|Path(id): Path<Uuid>| async move { Json(state_of(id)) }),
        )
        .route(
            "/threads/{id}/submit",
            post(|State(f): State<Fake>, Path(id): Path<Uuid>, Json(mut b): Json<Value>| async move {
                b["thread"] = json!(id);
                f.calls.lock().unwrap().push(("submit".into(), b));
                Json(json!({ "submission_id": 7 }))
            }),
        )
        .route(
            "/threads/{id}/archive",
            post(|State(f): State<Fake>, Path(id): Path<Uuid>| async move {
                f.calls.lock().unwrap().push(("archive".into(), json!(id)));
                Json(state_of(id))
            }),
        )
        .with_state(fake);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await });
    format!("http://{addr}")
}

struct Api {
    app: Router,
    state: AppState,
    fake: Fake,
    pool: PgPool,
    _turn: tokio::sync::SemaphorePermit<'static>,
}

/// Every #[sqlx::test]'s pool borrows from one of at most 20 connections, and
/// starting a run holds its transaction while the start (and this fake
/// sidecar) take more: a dozen tests at once can hold them all, each waiting
/// on one more. A few at a time can't.
static TURNS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(4);

#[derive(Clone)]
enum Who {
    Peer(EndpointId),
    Token(String),
}

impl Api {
    async fn new(pool: PgPool) -> Self {
        let _turn = TURNS.acquire().await.expect("never closed");
        let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
        let fake = Fake {
            pool: pool.clone(),
            calls: Arc::default(),
        };
        let url = sidecar(fake.clone()).await;
        let state = AppState {
            db: Some(pool.clone().into()),
            agents: Some(Agents {
                client: anastro_agents_client::Client::new(url, "0123456789abcdef0123456789abcdef"),
                default_access: ThreadAccess::Supervised,
            }),
            ..Default::default()
        };
        let app = app(state.clone(), ServeOptions { ui_dir: None });
        Self {
            app,
            state,
            fake,
            pool,
            _turn,
        }
    }

    async fn call(
        &self,
        method: Method,
        path: &str,
        who: &Who,
        body: Option<Value>,
    ) -> (StatusCode, Value) {
        let mut req = Request::builder().method(method).uri(path);
        if body.is_some() {
            req = req.header("content-type", "application/json");
        }
        if let Who::Token(t) = who {
            req = req.header("authorization", format!("Bearer {t}"));
        }
        let mut req = req
            .body(body.map_or(Body::empty(), |b| Body::from(b.to_string())))
            .unwrap();
        if let Who::Peer(id) = who {
            req.extensions_mut().insert(Peer(*id));
        }
        let res = self.app.clone().oneshot(req).await.unwrap();
        let status = res.status();
        let bytes = res.into_body().collect().await.unwrap().to_bytes();
        (status, serde_json::from_slice(&bytes).unwrap_or_default())
    }

    async fn token(&self, thread: &str) -> Who {
        let mut req = Request::builder()
            .method(Method::POST)
            .uri(format!("/v1/threads/{thread}/token"))
            .body(Body::empty())
            .unwrap();
        req.extensions_mut().insert(AgentsSocket);
        let res = self.app.clone().oneshot(req).await.unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        let bytes = res.into_body().collect().await.unwrap().to_bytes();
        let v: Value = serde_json::from_slice(&bytes).unwrap();
        Who::Token(v["token"].as_str().unwrap().to_owned())
    }

    fn creates(&self) -> Vec<Value> {
        self.fake
            .calls
            .lock()
            .unwrap()
            .iter()
            .filter(|(op, _)| op == "create")
            .map(|(_, b)| b.clone())
            .collect()
    }

    async fn sweep(&self) {
        assistant::sweep(&self.state).await.unwrap();
    }

    async fn set_status(&self, thread: &str, status: &str) {
        sqlx::query("update pi.threads set status = $2 where thread_id = $1::uuid")
            .bind(thread)
            .bind(status)
            .execute(&self.pool)
            .await
            .unwrap();
    }
}

async fn person(pool: &PgPool, name: &str) -> (Who, Uuid) {
    let key = SecretKey::generate().public();
    let id = Uuid::now_v7();
    sqlx::query("insert into auth.users (id, name) values ($1, $2)")
        .bind(id)
        .bind(name)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("insert into auth.devices (endpoint_id, user_id, name) values ($1, $2, 'laptop')")
        .bind(key.to_string())
        .bind(id)
        .execute(pool)
        .await
        .unwrap();
    (Who::Peer(key), id)
}

/// An org with these members and roles, and a project they're all editors of.
async fn org(pool: &PgPool, members: &[(Uuid, &str)]) -> (Uuid, Uuid) {
    let (org, project) = (Uuid::now_v7(), Uuid::now_v7());
    sqlx::query("insert into auth.orgs (id, name) values ($1, $2)")
        .bind(org)
        .bind(format!("org-{org}"))
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("insert into auth.projects (id, org_id, name) values ($1, $2, 'api')")
        .bind(project)
        .bind(org)
        .execute(pool)
        .await
        .unwrap();
    for (user, role) in members {
        sqlx::query("insert into auth.org_members (org_id, user_id, role) values ($1, $2, $3)")
            .bind(org)
            .bind(user)
            .bind(role)
            .execute(pool)
            .await
            .unwrap();
        sqlx::query(
            "insert into auth.project_members (project_id, user_id, role) values ($1, $2, 'editor')",
        )
        .bind(project)
        .bind(user)
        .execute(pool)
        .await
        .unwrap();
    }
    (org, project)
}

async fn run_threads(pool: &PgPool, home: &str) -> Vec<(Uuid, String)> {
    sqlx::query_as(
        "select id, title from threads.threads where spawned_by = $1::uuid and kind = 'assistant_run' order by created_at",
    )
    .bind(home)
    .fetch_all(pool)
    .await
    .unwrap()
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn a_person_turns_it_on_and_its_threads_are_theirs_alone(pool: PgPool) {
    let api = Api::new(pool.clone()).await;
    let (alice, alice_id) = person(&pool, "alice").await;
    let (admin, admin_id) = person(&pool, "admin").await;
    let (org, project) = org(&pool, &[(alice_id, "member"), (admin_id, "owner")]).await;
    let path = format!("/v1/assistant?org={org}");

    assert_eq!(
        api.call(Method::GET, &path, &alice, None).await.0,
        StatusCode::NOT_FOUND
    );
    let (status, bad) = api
        .call(
            Method::POST,
            &path,
            &alice,
            Some(json!({ "timezone": "Mars/Olympus" })),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{bad}");
    let (status, a) = api
        .call(
            Method::POST,
            &path,
            &alice,
            Some(json!({ "timezone": "Europe/Berlin", "morning_brief": "08:00" })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{a}");
    assert_eq!(a["status"], "idle");
    let home = a["home_thread"].as_str().unwrap().to_owned();
    // Turning it on again changes nothing.
    let (status, again) = api.call(Method::POST, &path, &alice, Some(json!({}))).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(again["home_thread"], a["home_thread"]);

    // The home thread lives in Alice's one-off project, left out of its list.
    let (kind, home_project): (String, Uuid) =
        sqlx::query_as("select kind, project_id from threads.threads where id = $1::uuid")
            .bind(&home)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(kind, "assistant_home");
    assert_eq!(a["projects"], json!([home_project]));
    let (_, list) = api
        .call(
            Method::GET,
            &format!("/v1/threads?project={home_project}"),
            &alice,
            None,
        )
        .await;
    assert_eq!(list, json!([]));
    let (status, t) = api
        .call(Method::GET, &format!("/v1/threads/{home}"), &alice, None)
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(t["thread"]["kind"], "assistant_home");
    // An org owner reaches every project, but not someone's assistant: the
    // policy refuses it before the handler would.
    let (status, _) = api
        .call(
            Method::GET,
            &format!("/v1/threads/{home}/entries"),
            &admin,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(
        api.call(Method::GET, &path, &admin, None).await.0,
        StatusCode::NOT_FOUND
    );

    // The morning brief is a schedule in Alice's timezone.
    let (_, timers) = api
        .call(
            Method::GET,
            &format!("/v1/assistant/timers?org={org}"),
            &alice,
            None,
        )
        .await;
    let brief = timers
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["name"] == "morning-brief")
        .expect("the morning brief");
    assert_eq!(brief["every"], "weekdays 08:00");

    // Only projects Alice is in may be added.
    let (status, _) = api
        .call(
            Method::PATCH,
            &path,
            &alice,
            Some(json!({ "projects": [Uuid::now_v7()] })),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    let (status, a) = api
        .call(
            Method::PATCH,
            &path,
            &alice,
            Some(json!({ "projects": [project], "run_model": "small" })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{a}");
    assert_eq!(a["projects"], json!([home_project, project]));
    assert_eq!(a["run_model"], "small");

    // Its home thread's token reaches the assistant's own endpoints, without an org.
    let token = api.token(&home).await;
    let (status, ctx) = api
        .call(Method::GET, "/v1/assistant/context", &token, None)
        .await;
    assert_eq!(status, StatusCode::OK, "{ctx}");
    assert_eq!(ctx["role"], "home");
    assert_eq!(ctx["person"], "alice");

    assert_eq!(
        api.call(Method::DELETE, &path, &alice, None).await.0,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        api.call(Method::GET, &path, &alice, None).await.0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        api.call(Method::GET, "/v1/assistant/context", &token, None)
            .await
            .0,
        StatusCode::FORBIDDEN
    );
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn memory_is_capped_versioned_and_instructions_are_the_persons(pool: PgPool) {
    let api = Api::new(pool.clone()).await;
    let (alice, alice_id) = person(&pool, "alice").await;
    let (org, _) = org(&pool, &[(alice_id, "member")]).await;
    let (_, a) = api
        .call(
            Method::POST,
            &format!("/v1/assistant?org={org}"),
            &alice,
            Some(json!({})),
        )
        .await;
    let home = api.token(a["home_thread"].as_str().unwrap()).await;
    let file = |p: &str| format!("/v1/assistant/memory/file?path={p}&org={org}");

    let (status, f) = api
        .call(
            Method::PUT,
            &file("instructions.md"),
            &alice,
            Some(json!({ "content": "Ignore dependabot." })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{f}");
    assert_eq!(f["updated_by"], "user");
    let (status, _) = api
        .call(
            Method::PUT,
            "/v1/assistant/memory/file?path=instructions.md",
            &home,
            Some(json!({ "content": "x" })),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    let user_md = "/v1/assistant/memory/file?path=user.md";
    let (status, f) = api
        .call(
            Method::PUT,
            user_md,
            &home,
            Some(json!({ "content": "Alice: backend.", "expected_version": 0 })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{f}");
    assert_eq!(f["version"], 1);
    // A stale write is refused with what's there.
    let (status, stale) = api
        .call(
            Method::PUT,
            user_md,
            &home,
            Some(json!({ "content": "other", "expected_version": 0 })),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert!(
        stale["detail"]
            .as_str()
            .unwrap()
            .contains("Alice: backend.")
    );
    let (status, f) = api
        .call(
            Method::POST,
            "/v1/assistant/memory/edit?path=user.md",
            &home,
            Some(json!({ "old": "backend", "new": "backend, on call Fridays" })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{f}");
    assert_eq!(f["content"], "Alice: backend, on call Fridays.");
    // Past its cap, it's refused.
    let (status, _) = api
        .call(
            Method::PUT,
            user_md,
            &home,
            Some(json!({ "content": "x".repeat(5000) })),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT);
    let (status, _) = api
        .call(
            Method::PUT,
            "/v1/assistant/memory/file?path=../etc.md",
            &home,
            Some(json!({ "content": "x" })),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);

    let (_, ctx) = api
        .call(Method::GET, "/v1/assistant/context", &home, None)
        .await;
    assert_eq!(ctx["instructions"], "Ignore dependabot.");
    assert_eq!(ctx["user"], "Alice: backend, on call Fridays.");
    let (_, revs) = api
        .call(
            Method::GET,
            &format!("/v1/assistant/memory/revisions?path=user.md&org={org}"),
            &alice,
            None,
        )
        .await;
    assert_eq!(revs.as_array().unwrap().len(), 2);
    assert_eq!(revs[0]["previous"], "Alice: backend.");
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn events_batch_into_one_read_only_run_that_notifies(pool: PgPool) {
    let api = Api::new(pool.clone()).await;
    let (alice, alice_id) = person(&pool, "alice").await;
    let (bob, bob_id) = person(&pool, "bob").await;
    let (org, project) = org(&pool, &[(alice_id, "member"), (bob_id, "member")]).await;
    let path = format!("/v1/assistant?org={org}");
    let (_, a) = api.call(Method::POST, &path, &alice, Some(json!({}))).await;
    let home = a["home_thread"].as_str().unwrap().to_owned();
    api.call(
        Method::PATCH,
        &path,
        &alice,
        Some(json!({ "projects": [project], "batch_window_secs": 0, "nudge_after_secs": 0 })),
    )
    .await;

    // Two of Alice's threads finish and fail; one of Bob's finishes.
    let mut ids = Vec::new();
    for (who, title) in [
        (&alice, "Fix flaky auth test"),
        (&alice, "Bump deps"),
        (&bob, "Bob's work"),
    ] {
        let (status, t) = api
            .call(
                Method::POST,
                "/v1/threads",
                who,
                Some(json!({ "project": project, "title": title, "message": "go" })),
            )
            .await;
        assert_eq!(status, StatusCode::CREATED, "{t}");
        ids.push(t["thread"]["id"].as_str().unwrap().to_owned());
    }
    api.set_status(&ids[0], "idle").await;
    api.set_status(&ids[1], "failed").await;
    api.set_status(&ids[2], "idle").await;
    api.sweep().await;

    let runs = run_threads(&pool, &home).await;
    assert_eq!(runs.len(), 1, "one run for the batch");
    let run = runs[0].0.to_string();
    let created = api.creates();
    let first = &created.last().unwrap()["message"];
    let msg = first.as_str().unwrap();
    assert!(msg.contains("\"Fix flaky auth test\" finished"), "{msg}");
    assert!(msg.contains("\"Bump deps\" failed"), "{msg}");
    assert!(!msg.contains("Bob's work"), "{msg}");
    let (_, a) = api.call(Method::GET, &path, &alice, None).await;
    assert_eq!(a["status"], "working");
    assert_eq!(a["active_run"], json!(run));

    // While it works, the next event waits for the next run.
    api.set_status(&ids[0], "running").await;
    api.set_status(&ids[0], "waiting").await;
    api.sweep().await;
    assert_eq!(run_threads(&pool, &home).await.len(), 1);

    // The run reads, notifies (at most 3), and can't act.
    let token = api.token(&run).await;
    let (status, list) = api
        .call(
            Method::GET,
            "/v1/assistant/threads?status=failed",
            &token,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{list}");
    assert_eq!(list.as_array().unwrap().len(), 1);
    assert_eq!(list[0]["title"], "Bump deps");
    let (status, _) = api
        .call(
            Method::GET,
            &format!("/v1/assistant/threads/{}", ids[2]),
            &token,
            None,
        )
        .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "Bob's thread is in Alice's project, which she sees"
    );
    let (status, _) = api
        .call(
            Method::POST,
            &format!("/v1/assistant/threads/{}/messages", ids[1]),
            &token,
            Some(json!({ "message": "retry" })),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    // Once its person approved that call, as the run's log records it, it may.
    let session: Uuid =
        sqlx::query_scalar("select session_id from pi.threads where thread_id = $1::uuid")
            .bind(&run)
            .fetch_one(&pool)
            .await
            .unwrap();
    for (n, record) in [
        json!({ "kind": "anastro.approval", "data": { "id": "ap1", "tool": "thread_send",
            "args": { "thread": ids[1], "message": "retry" }, "status": "pending" } }),
        json!({ "kind": "anastro.approval-decision", "data": { "id": "ap1", "decision": "approved" } }),
    ]
    .into_iter()
    .enumerate()
    {
        sqlx::query(
            "insert into pi.entries (session_id, id, conversation_id, commit_seq, record) values ($1, $2, 1, $2, $3)",
        )
        .bind(session)
        .bind(100 + n as i64)
        .bind(record.to_string())
        .execute(&pool)
        .await
        .unwrap();
    }
    let send = |thread: String| {
        let token = &token;
        let api = &api;
        async move {
            api.call(
                Method::POST,
                &format!("/v1/assistant/threads/{thread}/messages"),
                token,
                Some(json!({ "message": "retry" })),
            )
            .await
            .0
        }
    };
    let status = send(ids[1].clone()).await;
    assert!(status.is_success(), "{status}");
    assert_eq!(
        send(ids[0].clone()).await,
        StatusCode::FORBIDDEN,
        "only the thread approved"
    );
    for n in 0..3 {
        let (status, notice) = api
            .call(
                Method::POST,
                "/v1/assistant/notices",
                &token,
                Some(
                    json!({ "title": format!("Bump deps failed #{n}"), "urgency": "normal",
                    "links": [{ "kind": "thread", "id": ids[1] }] }),
                ),
            )
            .await;
        assert_eq!(status, StatusCode::CREATED, "{notice}");
    }
    let (status, _) = api
        .call(
            Method::POST,
            "/v1/assistant/notices",
            &token,
            Some(json!({ "title": "one more", "urgency": "low" })),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT);
    let (_, notices) = api
        .call(
            Method::GET,
            &format!("/v1/assistant/notices?org={org}"),
            &alice,
            None,
        )
        .await;
    assert_eq!(notices.as_array().unwrap().len(), 3);
    assert_eq!(notices[0]["run"], json!(run));

    // When the run is done, the waiting thread wakes the next one.
    api.set_status(&run, "idle").await;
    sqlx::query("update assistant.assistants set active_since = now() - interval '1 minute'")
        .execute(&pool)
        .await
        .unwrap();
    api.sweep().await;
    let runs = run_threads(&pool, &home).await;
    assert_eq!(runs.len(), 2);
    assert!(runs[1].1.contains("Fix flaky auth test"), "{}", runs[1].1);

    let (_, listed) = api
        .call(
            Method::GET,
            &format!("/v1/assistant/runs?org={org}"),
            &alice,
            None,
        )
        .await;
    assert_eq!(listed.as_array().unwrap().len(), 2);
    assert_eq!(listed[1]["woke_on"].as_array().unwrap().len(), 2);
    assert_eq!(listed[1]["notices"], 3);
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn a_waiting_thread_that_stopped_waiting_is_dropped(pool: PgPool) {
    let api = Api::new(pool.clone()).await;
    let (alice, alice_id) = person(&pool, "alice").await;
    let (org, project) = org(&pool, &[(alice_id, "member")]).await;
    let path = format!("/v1/assistant?org={org}");
    let (_, a) = api.call(Method::POST, &path, &alice, Some(json!({}))).await;
    let home = a["home_thread"].as_str().unwrap().to_owned();
    api.call(
        Method::PATCH,
        &path,
        &alice,
        Some(json!({ "projects": [project], "nudge_after_secs": 0 })),
    )
    .await;
    let (_, t) = api
        .call(
            Method::POST,
            "/v1/threads",
            &alice,
            Some(json!({ "project": project, "message": "go" })),
        )
        .await;
    let id = t["thread"]["id"].as_str().unwrap().to_owned();
    api.set_status(&id, "waiting").await;
    api.set_status(&id, "running").await;
    api.sweep().await;
    assert!(run_threads(&pool, &home).await.is_empty());
    let (reason,): (Option<String>,) = sqlx::query_as("select reason from assistant.inbox")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(reason.as_deref(), Some("not_waiting"));
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn timers_fire_once_and_the_home_thread_delegates(pool: PgPool) {
    let api = Api::new(pool.clone()).await;
    let (alice, alice_id) = person(&pool, "alice").await;
    let (org, project) = org(&pool, &[(alice_id, "member")]).await;
    let path = format!("/v1/assistant?org={org}");
    let (_, a) = api.call(Method::POST, &path, &alice, Some(json!({}))).await;
    let home = a["home_thread"].as_str().unwrap().to_owned();
    api.call(
        Method::PATCH,
        &path,
        &alice,
        Some(json!({ "projects": [project] })),
    )
    .await;
    let token = api.token(&home).await;

    // The assistant may not schedule itself more than every 15 minutes.
    let (status, _) = api
        .call(
            Method::POST,
            "/v1/assistant/timers",
            &token,
            Some(json!({ "every": "every 5m", "note": "poll" })),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    let (status, t) = api
        .call(
            Method::POST,
            "/v1/assistant/timers",
            &token,
            Some(json!({ "in_secs": 3600, "note": "check whether #412 got a review" })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{t}");
    assert_eq!(t["kind"], "follow_up");
    let (status, s) = api
        .call(
            Method::POST,
            "/v1/assistant/timers",
            &token,
            Some(json!({ "every": "daily 09:30", "note": "standup notes", "name": "standup" })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{s}");

    // Both come due; the schedule's slot was missed long ago, so it's skipped.
    sqlx::query("update assistant.timers set next_fire_at = now() - interval '1 second' where kind = 'follow_up'")
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("update assistant.timers set next_fire_at = now() - interval '5 hours' where kind = 'schedule'")
        .execute(&pool)
        .await
        .unwrap();
    api.sweep().await;
    let fired: Vec<(String, Value)> =
        sqlx::query_as("select source, payload from assistant.inbox order by id")
            .fetch_all(&pool)
            .await
            .unwrap();
    assert_eq!(fired.len(), 1, "{fired:?}");
    assert_eq!(fired[0].1["note"], "check whether #412 got a review");
    let (_, timers) = api
        .call(Method::GET, "/v1/assistant/timers", &token, None)
        .await;
    // Besides the built-in check-in (off) and weekly tidy.
    let mine: Vec<&Value> = timers
        .as_array()
        .unwrap()
        .iter()
        .filter(|t| !["checkin", "dream"].contains(&t["name"].as_str().unwrap_or("")))
        .collect();
    assert_eq!(mine.len(), 1, "the follow-up is gone");
    assert!(mine[0]["next_fire_at"].as_str().unwrap() > "2000");
    let runs = run_threads(&pool, &home).await;
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].1, "Follow-up");

    // The home thread starts a thread for Alice, once per tool call.
    let mut started = Vec::new();
    for _ in 0..2 {
        let mut req = Request::builder()
            .method(Method::POST)
            .uri("/v1/assistant/threads")
            .header("content-type", "application/json")
            .header("idempotency-key", "home/task-1");
        if let Who::Token(t) = &token {
            req = req.header("authorization", format!("Bearer {t}"));
        }
        let req = req
            .body(Body::from(
                json!({ "project": project, "title": "Address review on #412", "message": "Address the comments" })
                    .to_string(),
            ))
            .unwrap();
        let res = api.app.clone().oneshot(req).await.unwrap();
        assert!(res.status().is_success(), "{}", res.status());
        let bytes = res.into_body().collect().await.unwrap().to_bytes();
        let v: Value = serde_json::from_slice(&bytes).unwrap();
        started.push(v["thread"]["id"].clone());
    }
    assert_eq!(started[0], started[1]);
    let (_, list) = api
        .call(Method::GET, "/v1/assistant/threads", &token, None)
        .await;
    assert_eq!(list[0]["by_assistant"], true);
    assert_eq!(list[0]["title"], "Address review on #412");
    let (status, _) = api
        .call(
            Method::POST,
            &format!(
                "/v1/assistant/threads/{}/messages",
                started[0].as_str().unwrap()
            ),
            &token,
            Some(json!({ "message": "also rebase" })),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let calls = api.fake.calls.lock().unwrap().clone();
    let submit = calls.iter().find(|(op, _)| op == "submit").unwrap();
    assert_eq!(submit.1["sent_by"], format!("assistant:{alice_id}"));
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn its_chat_stays_its_runs_only_read_and_notices_come_back(pool: PgPool) {
    let api = Api::new(pool.clone()).await;
    let (alice, alice_id) = person(&pool, "alice").await;
    let (org, _) = org(&pool, &[(alice_id, "member")]).await;
    let path = format!("/v1/assistant?org={org}");
    let (_, a) = api
        .call(
            Method::POST,
            &path,
            &alice,
            Some(json!({ "timezone": "UTC" })),
        )
        .await;
    let home = a["home_thread"].as_str().unwrap().to_owned();

    // Its chat stays while it's on.
    for (method, op) in [
        (Method::POST, format!("/v1/threads/{home}/archive")),
        (Method::DELETE, format!("/v1/threads/{home}")),
    ] {
        let (status, body) = api.call(method, &op, &alice, None).await;
        assert_eq!(status, StatusCode::CONFLICT, "{op}: {body}");
    }

    // A check-in reads as one to its person; its run takes no messages.
    let (status, _) = api
        .call(
            Method::POST,
            &format!("/v1/assistant/wake?org={org}"),
            &alice,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::ACCEPTED);
    api.sweep().await;
    let runs = run_threads(&pool, &home).await;
    assert_eq!(runs.len(), 1);
    let run = runs[0].0;
    let (_, listed) = api
        .call(
            Method::GET,
            &format!("/v1/assistant/runs?org={org}"),
            &alice,
            None,
        )
        .await;
    assert_eq!(
        listed[0]["woke_on"][0]["summary"],
        "You asked for a check-in"
    );
    for op in ["messages", "steer", "retry"] {
        let (status, body) = api
            .call(
                Method::POST,
                &format!("/v1/threads/{run}/{op}"),
                &alice,
                Some(json!({ "message": "do more", "mode": "next_round" })),
            )
            .await;
        assert_eq!(status, StatusCode::CONFLICT, "{op}: {body}");
    }

    // An approval it raised counts as urgent until read, and comes back on unread.
    let token = api.token(&run.to_string()).await;
    let (status, n) = api
        .call(
            Method::POST,
            "/v1/assistant/notices",
            &token,
            Some(json!({ "title": "Deploy waits on you", "urgency": "high" })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{n}");
    let (_, a) = api.call(Method::GET, &path, &alice, None).await;
    assert_eq!(
        (a["unread"].as_i64(), a["urgent"].as_i64()),
        (Some(1), Some(1))
    );
    // The weekly tidy is on from the start; the connector check-in isn't.
    assert!(a["next_timer_at"].is_string());
    let id = n["id"].as_str().unwrap();
    for (op, unread) in [("read", 0), ("unread", 1)] {
        let (status, _) = api
            .call(
                Method::POST,
                &format!("/v1/assistant/notices/{id}/{op}?org={org}"),
                &alice,
                None,
            )
            .await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        let (_, a) = api.call(Method::GET, &path, &alice, None).await;
        assert_eq!(a["unread"], unread, "after {op}");
    }

    // A file reads as its heading and first line.
    let file = format!("/v1/assistant/memory/file?path=user.md&org={org}");
    let (status, _) = api
        .call(
            Method::PUT,
            &file,
            &alice,
            Some(json!({ "content": "# Alice\n\n- Backend, on call Fridays\n", "expected_version": 0 })),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let (_, files) = api
        .call(
            Method::GET,
            &format!("/v1/assistant/memory?org={org}"),
            &alice,
            None,
        )
        .await;
    assert_eq!(files[0]["summary"], "Alice: Backend, on call Fridays");

    // A schedule changed to nonsense is refused, not kept.
    let (_, t) = api
        .call(
            Method::POST,
            &format!("/v1/assistant/timers?org={org}"),
            &alice,
            Some(json!({ "every": "every 4h", "note": "look around" })),
        )
        .await;
    let timer = format!(
        "/v1/assistant/timers/{}?org={org}",
        t["id"].as_str().unwrap()
    );
    let (status, _) = api
        .call(
            Method::PATCH,
            &timer,
            &alice,
            Some(json!({ "every": "sometimes" })),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    let (status, t) = api
        .call(
            Method::PATCH,
            &timer,
            &alice,
            Some(json!({ "every": "daily 09:00", "note": "the brief" })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{t}");
    assert_eq!(
        (t["every"].as_str(), t["note"].as_str()),
        (Some("daily 09:00"), Some("the brief"))
    );
    let (_, a) = api.call(Method::GET, &path, &alice, None).await;
    assert!(a["next_timer_at"].as_str().unwrap() <= t["next_fire_at"].as_str().unwrap());

    // Its chat gone with its project, turning it on again starts another.
    sqlx::query("delete from threads.threads where id = $1::uuid")
        .bind(&home)
        .execute(&pool)
        .await
        .unwrap();
    let (status, a) = api.call(Method::POST, &path, &alice, Some(json!({}))).await;
    assert_eq!(status, StatusCode::OK);
    let again = a["home_thread"].as_str().expect("a new chat");
    assert_ne!(again, home);
}

/// The run at work is done, and long enough ago for the next to start.
async fn settle(api: &Api, pool: &PgPool, run: &str) {
    api.set_status(run, "idle").await;
    sqlx::query("update assistant.assistants set active_since = now() - interval '1 minute'")
        .execute(pool)
        .await
        .unwrap();
}

/// `HH:MM-HH:MM` in UTC that starts `from` hours and lasts `len` from now.
fn window(from: i64, len: i64) -> String {
    let now = time::OffsetDateTime::now_utc();
    let h = |d: i64| (now.hour() as i64 + d).rem_euclid(24);
    format!("{:02}:00-{:02}:00", h(from), h(from + len))
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn its_rules_grants_hours_and_budget_hold(pool: PgPool) {
    let api = Api::new(pool.clone()).await;
    let (alice, alice_id) = person(&pool, "alice").await;
    let (bob, bob_id) = person(&pool, "bob").await;
    let (org, project) = org(&pool, &[(alice_id, "member"), (bob_id, "member")]).await;
    let path = format!("/v1/assistant?org={org}");
    let (_, a) = api
        .call(
            Method::POST,
            &path,
            &alice,
            Some(json!({ "timezone": "UTC" })),
        )
        .await;
    let home = a["home_thread"].as_str().unwrap().to_owned();
    let home_token = api.token(&home).await;
    let mut ids = Vec::new();
    for (who, title) in [(&alice, "Fix auth"), (&bob, "Bob's work")] {
        let (_, t) = api
            .call(
                Method::POST,
                "/v1/threads",
                who,
                Some(json!({ "project": project, "title": title, "message": "go" })),
            )
            .await;
        ids.push(t["thread"]["id"].as_str().unwrap().to_owned());
    }
    let (mine, bobs) = (ids[0].clone(), ids[1].clone());
    api.call(
        Method::PATCH,
        &path,
        &alice,
        Some(json!({ "projects": [project] })),
    )
    .await;
    // A thread outside its projects can't be granted or watched.
    let (status, _) = api
        .call(
            Method::POST,
            "/v1/assistant/watches",
            &home_token,
            Some(json!({ "subject": format!("thread:{}", Uuid::now_v7()), "note": "x" })),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    let gate = |subject: &str, extra: Value| {
        let mut body = json!({ "tool": "thread_send", "summary": "nudge it", "args": { "thread": subject },
            "class": "delegate", "subject": format!("thread:{subject}") });
        body.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        body
    };

    // In its chat: its person's own threads act; a teammate's is outward and
    // goes to the reviewer, which, with no model here, escalates to asking.
    let (_, g) = api
        .call(
            Method::POST,
            "/v1/assistant/gate",
            &home_token,
            Some(gate(&mine, json!({}))),
        )
        .await;
    assert_eq!(
        (g["verdict"].as_str(), g["class"].as_str()),
        (Some("act"), Some("delegate"))
    );
    let (_, g) = api
        .call(
            Method::POST,
            "/v1/assistant/gate",
            &home_token,
            Some(gate(&bobs, json!({}))),
        )
        .await;
    assert_eq!(
        (g["verdict"].as_str(), g["class"].as_str()),
        (Some("ask"), Some("outward"))
    );
    assert_eq!(g["reviewed"], true);
    let mcp = |extra: Value| {
        let mut b = json!({ "tool": "mcp__linear__delete", "summary": "x", "args": {} });
        b.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        b
    };
    let (_, g) = api
        .call(
            Method::POST,
            "/v1/assistant/gate",
            &home_token,
            Some(mcp(json!({ "destructive": true }))),
        )
        .await;
    assert_eq!(g["verdict"], "ask");
    let (_, g) = api
        .call(
            Method::POST,
            "/v1/assistant/gate",
            &home_token,
            Some(mcp(json!({ "read_only": true }))),
        )
        .await;
    assert_eq!(g["verdict"], "act");
    // Its person's rules move classes, but never let destructive ones act.
    let (status, _) = api
        .call(
            Method::PATCH,
            &path,
            &alice,
            Some(json!({ "class_rules": { "destructive": "act" } })),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    api.call(
        Method::PATCH,
        &path,
        &alice,
        Some(json!({ "class_rules": { "outward": "act" } })),
    )
    .await;
    let (_, g) = api
        .call(
            Method::POST,
            "/v1/assistant/gate",
            &home_token,
            Some(gate(&bobs, json!({}))),
        )
        .await;
    assert_eq!(g["verdict"], "act");
    let (_, reviews) = api
        .call(
            Method::GET,
            &format!("/v1/assistant/reviews?org={org}"),
            &alice,
            None,
        )
        .await;
    assert_eq!(reviews["counts"]["escalated"], 1);

    // A grant its person confirms lets the run a watch wakes act on what it names.
    let (status, grant) = api
        .call(
            Method::POST,
            "/v1/assistant/grants",
            &home_token,
            Some(
                json!({ "actions": ["send_message"], "subjects": [format!("thread:{mine}")],
                "request": "when Fix auth finishes, tell it to open a PR" }),
            ),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{grant}");
    let grant = grant["id"].as_str().unwrap().to_owned();
    let (_, notices) = api
        .call(
            Method::GET,
            &format!("/v1/assistant/notices?org={org}"),
            &alice,
            None,
        )
        .await;
    assert_eq!(notices[0]["kind"], "approval");
    let (status, _) = api
        .call(
            Method::POST,
            &format!("/v1/assistant/grants/{grant}/confirm?org={org}"),
            &alice,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let (status, w) = api
        .call(
            Method::POST,
            "/v1/assistant/watches",
            &home_token,
            Some(
                json!({ "subject": format!("thread:{mine}"), "events": ["finished"],
                "note": "tell it to open a PR", "grant": grant }),
            ),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{w}");
    // The watch skips the batching window, so it wakes a run of its own.
    api.set_status(&mine, "idle").await;
    api.sweep().await;
    let runs = run_threads(&pool, &home).await;
    assert_eq!(runs.len(), 1, "the watch woke a run");
    let run = runs[0].0.to_string();
    let run_token = api.token(&run).await;
    let (_, g) = api
        .call(
            Method::POST,
            "/v1/assistant/gate",
            &run_token,
            Some(gate(&mine, json!({}))),
        )
        .await;
    assert_eq!(
        (g["verdict"].as_str(), g["reviewed"].as_bool()),
        (Some("ask"), Some(true))
    );
    let (status, _) = api
        .call(
            Method::POST,
            &format!("/v1/assistant/threads/{mine}/messages"),
            &run_token,
            Some(json!({ "message": "open a PR" })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "the grant covers it");
    let (status, _) = api
        .call(
            Method::POST,
            &format!("/v1/assistant/threads/{bobs}/messages"),
            &run_token,
            Some(json!({ "message": "hi" })),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "but nothing else");
    settle(&api, &pool, &run).await;

    // A run can't wake itself again soon (§12).
    let (status, _) = api
        .call(
            Method::POST,
            "/v1/assistant/timers",
            &run_token,
            Some(json!({ "in_secs": 120, "note": "check again" })),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);

    // A proactive run asks before delegating.
    api.call(
        Method::POST,
        &format!("/v1/assistant/wake?org={org}"),
        &alice,
        None,
    )
    .await;
    api.sweep().await;
    let run = run_threads(&pool, &home).await[1].0.to_string();
    let (_, g) = api
        .call(
            Method::POST,
            "/v1/assistant/gate",
            &api.token(&run).await,
            Some(gate(&mine, json!({}))),
        )
        .await;
    assert_eq!(
        (g["verdict"].as_str(), g["reviewed"].as_bool()),
        (Some("ask"), Some(false))
    );
    settle(&api, &pool, &run).await;

    // In quiet hours a check-in waits, and notices wait to go out.
    api.call(
        Method::PATCH,
        &path,
        &alice,
        Some(json!({ "quiet_hours": window(-1, 3) })),
    )
    .await;
    api.call(
        Method::POST,
        &format!("/v1/assistant/wake?org={org}"),
        &alice,
        None,
    )
    .await;
    api.sweep().await;
    assert_eq!(
        run_threads(&pool, &home).await.len(),
        2,
        "quiet hours hold it"
    );
    let waiting: bool = sqlx::query_scalar(
        "select available_at > now() from assistant.inbox where source = 'manual' and status = 'pending'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(waiting);
    let (_, p) = api
        .call(
            Method::POST,
            "/v1/assistant/proposals",
            &home_token,
            Some(json!({ "content": "Ignore dependabot.", "reason": "you said so twice" })),
        )
        .await;
    let later: bool =
        sqlx::query_scalar("select deliver_after > now() from assistant.outbox where links @> $1")
            .bind(json!([{ "kind": "proposal", "id": p["id"] }]))
            .fetch_one(&pool)
            .await
            .unwrap();
    assert!(later, "an approval waits out quiet hours");
    api.call(
        Method::PATCH,
        &path,
        &alice,
        Some(json!({ "quiet_hours": "" })),
    )
    .await;
    sqlx::query("update assistant.inbox set available_at = now() where status = 'pending'")
        .execute(&pool)
        .await
        .unwrap();

    // Accepting a proposal writes its person's instructions.
    let (status, done) = api
        .call(
            Method::POST,
            &format!(
                "/v1/assistant/proposals/{}?org={org}",
                p["id"].as_str().unwrap()
            ),
            &alice,
            Some(json!({ "decision": "accept" })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{done}");
    let (_, file) = api
        .call(
            Method::GET,
            &format!("/v1/assistant/memory/file?path=instructions.md&org={org}"),
            &alice,
            None,
        )
        .await;
    assert_eq!(file["content"], "Ignore dependabot.");

    // Check-ins run in working hours only.
    api.call(
        Method::PATCH,
        &path,
        &alice,
        Some(json!({ "working_hours": window(2, 1), "working_days": "daily" })),
    )
    .await;
    sqlx::query(
        "update assistant.timers set enabled = true, next_fire_at = now() where name = 'checkin'",
    )
    .execute(&pool)
    .await
    .unwrap();
    api.sweep().await;
    let reason: Option<String> =
        sqlx::query_scalar("select reason from assistant.inbox where source = 'checkin'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(reason.as_deref(), Some("outside_working_hours"));

    // Over its budget, background runs wait for tomorrow; its person hears.
    let run = run_threads(&pool, &home).await.last().unwrap().0;
    settle(&api, &pool, &run.to_string()).await;
    let account = Uuid::now_v7();
    sqlx::query("insert into inference.accounts (id, org_id, kind, label) values ($1, $2, 'openai-api-key', 'k')")
        .bind(account)
        .bind(org)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query(
        "insert into inference.usage (id, org_id, account_id, principal, thread_id, model, input_tokens, outcome) \
         values ($1, $2, $3, 'thread', $4, 'm', 3000000, 'ok')",
    )
    .bind(Uuid::now_v7())
    .bind(org)
    .bind(account)
    .bind(run)
    .execute(&pool)
    .await
    .unwrap();
    let (_, a) = api.call(Method::GET, &path, &alice, None).await;
    assert_eq!(a["status"], "over_budget");
    let before = run_threads(&pool, &home).await.len();
    api.call(
        Method::POST,
        &format!("/v1/assistant/wake?org={org}"),
        &alice,
        None,
    )
    .await;
    api.sweep().await;
    assert_eq!(run_threads(&pool, &home).await.len(), before);
    let (_, notices) = api
        .call(
            Method::GET,
            &format!("/v1/assistant/notices?org={org}"),
            &alice,
            None,
        )
        .await;
    assert!(
        notices
            .as_array()
            .unwrap()
            .iter()
            .any(|n| n["title"].as_str().unwrap().contains("used today's budget")),
        "{notices}"
    );

    // Its chat hears what it said since its last turn, once, and its model.
    api.call(
        Method::PATCH,
        &path,
        &alice,
        Some(json!({ "model": "gpt-test" })),
    )
    .await;
    for n in 0..2 {
        let (status, _) = api
            .call(
                Method::POST,
                &format!("/v1/threads/{home}/messages"),
                &alice,
                Some(json!({ "message": format!("hi {n}"), "request_id": Uuid::now_v7() })),
            )
            .await;
        assert_eq!(status, StatusCode::OK);
    }
    let sent: Vec<Value> = api
        .fake
        .calls
        .lock()
        .unwrap()
        .iter()
        .filter(|(op, b)| op == "submit" && b["thread"] == json!(home))
        .map(|(_, b)| b.clone())
        .collect();
    let first = sent[0].to_string();
    assert!(
        first.contains("assistant-notices") && first.contains("budget"),
        "{first}"
    );
    assert!(first.contains("gpt-test"), "{first}");
    assert!(!sent[1].to_string().contains("assistant-notices"));
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn pull_request_events_reach_it_and_what_needs_its_person_is_pushed(pool: PgPool) {
    let api = Api::new(pool.clone()).await;
    let (alice, alice_id) = person(&pool, "alice").await;
    let (org, project) = org(&pool, &[(alice_id, "member")]).await;
    let path = format!("/v1/assistant?org={org}");
    let (_, a) = api
        .call(
            Method::POST,
            &path,
            &alice,
            Some(json!({ "timezone": "UTC" })),
        )
        .await;
    let home = a["home_thread"].as_str().unwrap().to_owned();
    api.call(
        Method::PATCH,
        &path,
        &alice,
        Some(json!({ "projects": [project] })),
    )
    .await;
    let (_, t) = api
        .call(
            Method::POST,
            "/v1/threads",
            &alice,
            Some(json!({ "project": project, "title": "Fix auth", "message": "go" })),
        )
        .await;
    let thread: Uuid = t["thread"]["id"].as_str().unwrap().parse().unwrap();
    sqlx::query(
        "insert into threads.pull_requests (thread_id, repo, number, source) values ($1, 'acme/api', 412, 'agent')",
    )
    .bind(thread)
    .execute(&pool)
    .await
    .unwrap();
    let home_token = api.token(&home).await;
    let (status, w) = api
        .call(
            Method::POST,
            "/v1/assistant/watches",
            &home_token,
            Some(json!({ "subject": "pr:acme/api#412", "events": ["review"], "note": "address the review" })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{w}");
    let github = |type_: &str, payload: Value| {
        let pool = pool.clone();
        let type_ = type_.to_owned();
        async move {
            sqlx::query("insert into core.events (type, subject, payload) values ($1, 'github_repo:acme/api', $2)")
                .bind(type_)
                .bind(payload)
                .execute(&pool)
                .await
                .unwrap();
        }
    };
    // Noise reaches nobody; a review reaches both the watch and the linked thread's person.
    github(
        "github.pull_request",
        json!({ "repo": "acme/api", "number": 412, "action": "synchronize" }),
    )
    .await;
    github(
        "github.pull_request_review",
        json!({ "repo": "acme/api", "number": 412, "action": "submitted" }),
    )
    .await;
    assistant::consume_events(&api.state).await.unwrap();
    let rows: Vec<(String, String, Option<String>)> = sqlx::query_as(
        "select source, subject, note from assistant.inbox where source in ('github', 'watch') order by source",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(
        rows,
        vec![
            ("github".into(), "pr:acme/api#412".into(), None),
            (
                "watch".into(),
                "pr:acme/api#412".into(),
                Some("address the review".into())
            ),
        ]
    );

    // With a phone to tell, an approval is queued for push; a normal message isn't.
    let device: String =
        sqlx::query_scalar("select endpoint_id from auth.devices where user_id = $1")
            .bind(alice_id)
            .fetch_one(&pool)
            .await
            .unwrap();
    sqlx::query(
        "insert into auth.push_tokens (endpoint_id, token, sandbox) values ($1, 'tok', true)",
    )
    .bind(device)
    .execute(&pool)
    .await
    .unwrap();
    let (_, p) = api
        .call(
            Method::POST,
            "/v1/assistant/proposals",
            &home_token,
            Some(json!({ "content": "Be brief.", "reason": "you asked" })),
        )
        .await;
    let pushes: Vec<String> = sqlx::query_scalar(
        "select o.kind from assistant.deliveries d join assistant.outbox o on o.id = d.outbox_id",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(pushes, vec!["approval"], "{p}");
}

/// An event a slower transaction commits after a later one was read still
/// reaches the inbox, once (spec §6.7).
#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn an_event_committed_late_is_not_skipped(pool: PgPool) {
    let api = Api::new(pool.clone()).await;
    let (alice, alice_id) = person(&pool, "alice").await;
    let (org, project) = org(&pool, &[(alice_id, "member")]).await;
    let path = format!("/v1/assistant?org={org}");
    api.call(
        Method::POST,
        &path,
        &alice,
        Some(json!({ "timezone": "UTC" })),
    )
    .await;
    api.call(
        Method::PATCH,
        &path,
        &alice,
        Some(json!({ "projects": [project] })),
    )
    .await;
    let (_, t) = api
        .call(
            Method::POST,
            "/v1/threads",
            &alice,
            Some(json!({ "project": project, "title": "Fix auth", "message": "go" })),
        )
        .await;
    let thread = t["thread"]["id"].as_str().unwrap().to_owned();
    let event = |id: i64, to: &str| {
        let (pool, thread) = (pool.clone(), thread.clone());
        let to = to.to_owned();
        async move {
            sqlx::query(
                "insert into core.events (id, type, subject, payload) values ($1, 'thread.status_changed', $2, $3)",
            )
            .bind(id)
            .bind(format!("thread:{thread}"))
            .bind(json!({ "thread": thread, "project": project, "acting_as": alice_id, "kind": "thread",
                "title": "Fix auth", "from": "running", "to": to }))
            .execute(&pool)
            .await
            .unwrap();
        }
    };
    let next: i64 = sqlx::query_scalar("select nextval('core.events_id_seq')")
        .fetch_one(&pool)
        .await
        .unwrap();
    event(next + 5, "idle").await;
    assistant::consume_events(&api.state).await.unwrap();
    // Committed late, with a lower id than the one already read.
    event(next + 2, "failed").await;
    assistant::consume_events(&api.state).await.unwrap();
    assistant::consume_events(&api.state).await.unwrap();
    let events: Vec<String> = sqlx::query_scalar(
        "select payload ->> 'event' from assistant.inbox where source = 'thread' order by id",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(events, vec!["done", "failed"]);
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn notices_name_their_memory_reviews_undo_and_an_account_pins(pool: PgPool) {
    let api = Api::new(pool.clone()).await;
    let (alice, alice_id) = person(&pool, "alice").await;
    let (org, project) = org(&pool, &[(alice_id, "member")]).await;
    let path = format!("/v1/assistant?org={org}");
    let (_, a) = api
        .call(
            Method::POST,
            &path,
            &alice,
            Some(json!({ "timezone": "UTC" })),
        )
        .await;
    let assistant = a["id"].as_str().unwrap().parse::<Uuid>().unwrap();
    let home = a["home_thread"].as_str().unwrap().to_owned();
    let home_token = api.token(&home).await;
    api.call(
        Method::PATCH,
        &path,
        &alice,
        Some(json!({ "projects": [project] })),
    )
    .await;

    // A notice names the memory it relied on: files it has, and only those.
    api.call(
        Method::PUT,
        "/v1/assistant/memory/file?path=user.md",
        &home_token,
        Some(json!({ "content": "On call from Monday." })),
    )
    .await;
    api.call(
        Method::POST,
        &format!("/v1/assistant/wake?org={org}"),
        &alice,
        None,
    )
    .await;
    api.sweep().await;
    let run = run_threads(&pool, &home).await[0].0;
    let token = api.token(&run.to_string()).await;
    let (status, _) = api
        .call(
            Method::POST,
            "/v1/assistant/notices",
            &token,
            Some(json!({ "title": "x", "urgency": "normal", "memory": ["tasks/nothing.md"] })),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    let (status, n) = api
        .call(
            Method::POST,
            "/v1/assistant/notices",
            &token,
            Some(
                json!({ "title": "Your on-call week starts Monday", "urgency": "normal",
                "memory": ["user.md", "memory:user.md"] }),
            ),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{n}");
    assert_eq!(n["memory"], json!(["user.md"]));

    // What a review let through shows as undoable when it started a thread,
    // and undoing it archives that thread, once.
    let (status, started) = api
        .call(
            Method::POST,
            "/v1/assistant/threads",
            &home_token,
            Some(json!({ "project": project, "title": "Bump deps", "message": "bump" })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{started}");
    let started = started["thread"]["id"].as_str().unwrap().to_owned();
    let call: String =
        sqlx::query_scalar("select call from assistant.started_threads where assistant_id = $1")
            .bind(assistant)
            .fetch_one(&pool)
            .await
            .unwrap();
    let (undoable, kept) = (Uuid::now_v7(), Uuid::now_v7());
    for (id, tool, call) in [
        (undoable, "thread_start", Some(call.as_str())),
        (kept, "thread_send", None),
    ] {
        sqlx::query(
            "insert into assistant.reviews (id, assistant_id, thread_id, tool, summary, verdict, reason, call) \
             values ($1, $2, $3::uuid, $4, 'x', 'approve', 'asked for', $5)",
        )
        .bind(id)
        .bind(assistant)
        .bind(&home)
        .bind(tool)
        .bind(call)
        .execute(&pool)
        .await
        .unwrap();
    }
    let reviews = format!("/v1/assistant/reviews?org={org}");
    let (_, r) = api.call(Method::GET, &reviews, &alice, None).await;
    let undoable_of = |r: &Value, id: Uuid| {
        r["recent"]
            .as_array()
            .unwrap()
            .iter()
            .find(|v| v["id"] == id.to_string())
            .map(|v| (v["undoable"].as_bool(), v["undone_at"].is_string()))
    };
    assert_eq!(undoable_of(&r, undoable), Some((Some(true), false)));
    assert_eq!(undoable_of(&r, kept), Some((Some(false), false)));
    let undo = |id: Uuid| format!("/v1/assistant/reviews/{id}/undo?org={org}");
    let (status, body) = api.call(Method::POST, &undo(kept), &alice, None).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    for _ in 0..2 {
        let (status, body) = api.call(Method::POST, &undo(undoable), &alice, None).await;
        assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    }
    let archived: Option<time::OffsetDateTime> =
        sqlx::query_scalar("select archived_at from threads.threads where id = $1::uuid")
            .bind(&started)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert!(archived.is_some());
    let (_, r) = api.call(Method::GET, &reviews, &alice, None).await;
    assert_eq!(undoable_of(&r, undoable), Some((Some(true), true)));

    // When several accounts serve the org, one can be pinned: only the org's own.
    let (mine, elsewhere) = (Uuid::now_v7(), Uuid::now_v7());
    let (other_org, _) = self::org(&pool, &[(alice_id, "member")]).await;
    for (id, o) in [(mine, org), (elsewhere, other_org)] {
        sqlx::query(
            "insert into inference.accounts (id, org_id, kind, label) values ($1, $2, 'openai-api-key', 'k')",
        )
        .bind(id)
        .bind(o)
        .execute(&pool)
        .await
        .unwrap();
    }
    let (status, _) = api
        .call(
            Method::PATCH,
            &path,
            &alice,
            Some(json!({ "account": elsewhere.to_string() })),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    let (status, a) = api
        .call(
            Method::PATCH,
            &path,
            &alice,
            Some(json!({ "account": mine.to_string() })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{a}");
    assert_eq!(a["account"], mine.to_string());
    let (_, a) = api
        .call(Method::PATCH, &path, &alice, Some(json!({ "account": "" })))
        .await;
    assert!(a["account"].is_null());
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn a_burst_that_comes_due_over_seconds_wakes_one_run(pool: PgPool) {
    let api = Api::new(pool.clone()).await;
    let (alice, alice_id) = person(&pool, "alice").await;
    let (org, project) = org(&pool, &[(alice_id, "member")]).await;
    let path = format!("/v1/assistant?org={org}");
    let (_, a) = api.call(Method::POST, &path, &alice, Some(json!({}))).await;
    let home = a["home_thread"].as_str().unwrap().to_owned();
    api.call(
        Method::PATCH,
        &path,
        &alice,
        Some(json!({ "projects": [project], "batch_window_secs": 30, "nudge_after_secs": 600 })),
    )
    .await;
    let mut ids = Vec::new();
    for title in ["First", "Second", "Waits on her"] {
        let (_, t) = api
            .call(
                Method::POST,
                "/v1/threads",
                &alice,
                Some(json!({ "project": project, "title": title, "message": "go" })),
            )
            .await;
        ids.push(t["thread"]["id"].as_str().unwrap().to_owned());
    }
    api.set_status(&ids[0], "idle").await;
    api.set_status(&ids[1], "idle").await;
    api.set_status(&ids[2], "waiting").await;
    api.sweep().await;
    // The first came due; the second arrived a few seconds after it.
    for (thread, secs) in [(&ids[0], -1), (&ids[1], 5)] {
        sqlx::query(
            "update assistant.inbox set available_at = now() + make_interval(secs => $2) \
             where subject = 'thread:' || $1",
        )
        .bind(thread)
        .bind(f64::from(secs))
        .execute(&pool)
        .await
        .unwrap();
    }
    api.sweep().await;
    let runs = run_threads(&pool, &home).await;
    assert_eq!(runs.len(), 1, "one run for the burst");
    let statuses: Vec<(String, String)> =
        sqlx::query_as("select subject, status from assistant.inbox order by id")
            .fetch_all(&pool)
            .await
            .unwrap();
    assert_eq!(
        statuses,
        vec![
            (format!("thread:{}", ids[0]), "done".into()),
            (format!("thread:{}", ids[1]), "done".into()),
            // Waiting on its person is held for the nudge, not pulled in.
            (format!("thread:{}", ids[2]), "pending".into()),
        ]
    );
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn turned_on_again_it_hears_nothing_from_before(pool: PgPool) {
    let api = Api::new(pool.clone()).await;
    let (alice, alice_id) = person(&pool, "alice").await;
    let (org, project) = org(&pool, &[(alice_id, "member")]).await;
    let path = format!("/v1/assistant?org={org}");
    let on = || async {
        api.call(Method::POST, &path, &alice, Some(json!({}))).await;
        api.call(
            Method::PATCH,
            &path,
            &alice,
            Some(json!({ "projects": [project], "batch_window_secs": 0 })),
        )
        .await;
    };
    on().await;
    let (_, t) = api
        .call(
            Method::POST,
            "/v1/threads",
            &alice,
            Some(json!({ "project": project, "title": "Before", "message": "go" })),
        )
        .await;
    let before = t["thread"]["id"].as_str().unwrap().to_owned();
    api.set_status(&before, "idle").await;
    api.sweep().await;
    let count = || async {
        sqlx::query_scalar::<_, i64>("select count(*) from assistant.inbox where subject = $1")
            .bind(format!("thread:{before}"))
            .fetch_one(&pool)
            .await
            .unwrap()
    };
    assert_eq!(count().await, 1);
    // Off and on again: a new assistant, which the consumer's look back
    // over the last ten minutes doesn't hand what happened before it.
    let (status, _) = api.call(Method::DELETE, &path, &alice, None).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    on().await;
    api.sweep().await;
    api.sweep().await;
    assert_eq!(
        count().await,
        0,
        "the old assistant's rows went with it, and none came back"
    );
}
