//! The thread API (§15.5) against a fake agents sidecar that speaks
//! `api/openapi/agents.json`, on real Postgres (`just test`).

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use anastro_api::auth::AgentsSocket;
use anastro_api::cluster::threads::Agents;
use anastro_api::{AppState, ServeOptions, app};
use anastro_api_types::threads::ThreadAccess;
use anastro_db::{Db, PgPool};
use anastro_iroh_transport::{EndpointId, Peer, SecretKey};
use axum::body::Body;
use axum::extract::{Path, State};
use axum::http::{Method, Request, StatusCode};
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tower::ServiceExt;
use uuid::Uuid;

/// What the fake sidecar was asked, and the threads it knows.
#[derive(Default)]
struct Fake {
    calls: Vec<(String, Value)>,
    threads: HashMap<Uuid, Value>,
    pending: Vec<Value>,
    questions: Vec<Value>,
    queued: Vec<Value>,
    /// The task list every thread has.
    todos: Option<Value>,
    /// Threads a `/clear` waits on.
    cleared: std::collections::HashSet<Uuid>,
    /// Each thread's latest answer, in its entries.
    answers: HashMap<Uuid, String>,
    /// Threads whose work was stopped: their last run ended `aborted`.
    aborted: std::collections::HashSet<Uuid>,
}

type Shared = Arc<Mutex<Fake>>;

/// A DWFS snapshot row for `name`, as checkpoint links must name one
/// (migration 0010); its ID is `name` in hex, padded to 64 digits.
async fn snapshot(pool: &PgPool, name: &str) -> String {
    let hex: String = name.bytes().map(|b| format!("{b:02x}")).collect();
    let id = format!("{hex:0<64}");
    let org = Uuid::now_v7();
    sqlx::query(
        "with o as (insert into auth.orgs (id, name) values ($2, $3) returning id), \
              d as (insert into dwfs.orgs (org_id) select id from o returning org_id), \
              l as (insert into dwfs.lineages (id, org_id) select $2, org_id from d returning id, org_id), \
              w as (insert into dwfs.workspaces (id, org_id, lineage_id, name) \
                    select $2, org_id, id, 'ws' from l returning id, org_id, lineage_id) \
         insert into dwfs.snapshots (id, org_id, lineage_id, workspace_id, epoch, state, format_version, manifest_key) \
         select $1, org_id, lineage_id, id, 1, 'sealed', '1.0', 'k' from w",
    )
    .bind(&id)
    .bind(org)
    .bind(format!("org-{org}"))
    .execute(pool)
    .await
    .unwrap();
    id
}

fn state_of(thread: Uuid, conversation: i64, pending: &[Value]) -> Value {
    json!({
        "thread_id": thread,
        "session_id": "00000000-0000-7000-8000-00000000000a",
        "conversation_id": conversation,
        "status": if pending.is_empty() { "idle" } else { "waiting" },
        "pending_approvals": pending,
        "pending_questions": [],
        "branches": [],
        "queued": [],
        "clear_pending": false,
    })
}

fn record(fake: &Shared, op: &str, body: Value) {
    fake.lock().unwrap().calls.push((op.to_owned(), body));
}

async fn sidecar(fake: Shared) -> String {
    let app = Router::new()
        .route(
            "/threads",
            post(|State(f): State<Shared>, Json(b): Json<Value>| async move {
                record(&f, "create", b.clone());
                let id: Uuid = b["thread_id"].as_str().unwrap().parse().unwrap();
                let s = state_of(id, 1, &[]);
                f.lock().unwrap().threads.insert(id, s.clone());
                Json(s)
            }),
        )
        .route(
            "/threads/{id}",
            get(|State(f): State<Shared>, Path(id): Path<Uuid>| async move {
                let f = f.lock().unwrap();
                match f.threads.get(&id) {
                    Some(_) => {
                        let mut s = state_of(id, 1, &f.pending);
                        s["queued"] = json!(f.queued);
                        if !f.questions.is_empty() {
                            s["status"] = json!("waiting");
                            s["pending_questions"] = json!(f.questions);
                        }
                        if let Some(todos) = &f.todos {
                            s["todos"] = todos.clone();
                        }
                        s["clear_pending"] = json!(f.cleared.contains(&id));
                        if f.aborted.contains(&id) {
                            s["run_failure"] = json!("aborted");
                        }
                        Ok(Json(s))
                    }
                    None => Err((
                        StatusCode::NOT_FOUND,
                        Json(json!({"title": "Not Found", "status": 404, "detail": "no thread"})),
                    )),
                }
            })
            .delete(|State(f): State<Shared>, Path(id): Path<Uuid>| async move {
                record(&f, "delete", json!(id));
                f.lock().unwrap().threads.remove(&id);
                StatusCode::NO_CONTENT
            }),
        )
        .route(
            "/threads/{id}/submit",
            post(|State(f): State<Shared>, Json(b): Json<Value>| async move {
                record(&f, "submit", b);
                Json(json!({ "submission_id": 7 }))
            }),
        )
        .route(
            "/threads/{id}/retry",
            post(|State(f): State<Shared>, Json(b): Json<Value>| async move {
                record(&f, "retry", b);
                Json(json!({ "submission_id": 9 }))
            }),
        )
        .route(
            "/threads/{id}/compact",
            post(
                |State(f): State<Shared>, Path(id): Path<Uuid>, Json(b): Json<Value>| async move {
                    record(&f, "compact", b);
                    Json(state_of(id, 1, &[]))
                },
            ),
        )
        .route(
            "/threads/{id}/archive",
            post(|State(f): State<Shared>, Path(id): Path<Uuid>| async move {
                record(&f, "archive", Value::Null);
                let mut s = state_of(id, 1, &[]);
                s["status"] = json!("archived");
                Json(s)
            }),
        )
        .route(
            "/threads/{id}/unarchive",
            post(|State(f): State<Shared>, Path(id): Path<Uuid>| async move {
                record(&f, "unarchive", Value::Null);
                Json(state_of(id, 1, &[]))
            }),
        )
        .route(
            "/threads/{id}/approvals/{approval}",
            post(
                |State(f): State<Shared>,
                 Path((_, approval)): Path<(Uuid, String)>,
                 Json(b): Json<Value>| async move {
                    record(&f, "decide", b.clone());
                    let mut f = f.lock().unwrap();
                    let mut a = f
                        .pending
                        .iter()
                        .find(|a| a["id"] == approval)
                        .cloned()
                        .unwrap();
                    f.pending.clear();
                    a["status"] = b["decision"].clone();
                    a["decided_by"] = b["decided_by"].clone();
                    Json(a)
                },
            ),
        )
        .route(
            "/threads/{id}/questions/{question}",
            post(
                |State(f): State<Shared>,
                 Path((_, question)): Path<(Uuid, String)>,
                 Json(b): Json<Value>| async move {
                    record(&f, "answer", b.clone());
                    let mut f = f.lock().unwrap();
                    let Some(at) = f.questions.iter().position(|q| q["id"] == question) else {
                        return Err((
                            StatusCode::CONFLICT,
                            Json(json!({"title": "Conflict", "status": 409, "detail": "already answered"})),
                        ));
                    };
                    let mut q = f.questions.remove(at);
                    if b["dismiss"] == true {
                        q["status"] = json!("dismissed");
                    } else {
                        q["status"] = json!("answered");
                        q["answers"] = b["answers"].clone();
                    }
                    q["answered_by"] = b["answered_by"].clone();
                    Ok(Json(q))
                },
            ),
        )
        .route(
            "/threads/{id}/rollback",
            post(
                |State(f): State<Shared>, Path(id): Path<Uuid>, Json(b): Json<Value>| async move {
                    record(&f, "rollback", b);
                    let mut s = state_of(id, 30, &[]);
                    s["branches"] = json!([{ "conversation_id": 1, "left_at_entry": 20 }]);
                    s["previous_conversation_id"] = json!(1);
                    Json(s)
                },
            ),
        )
        .route(
            "/threads/{id}/fork",
            post(|State(f): State<Shared>, Json(b): Json<Value>| async move {
                record(&f, "fork", b.clone());
                let id: Uuid = b["thread_id"].as_str().unwrap().parse().unwrap();
                let mut s = state_of(id, 40, &[]);
                f.lock().unwrap().threads.insert(id, s.clone());
                s["at_entry"] = if b["at_entry"].is_null() { json!(25) } else { b["at_entry"].clone() };
                Json(s)
            }),
        )
        .route(
            "/threads/{id}/clear",
            post(|State(f): State<Shared>, Path(id): Path<Uuid>| async move {
                record(&f, "clear", json!(id));
                f.lock().unwrap().cleared.insert(id);
                let mut s = state_of(id, 1, &[]);
                s["clear_pending"] = json!(true);
                Json(s)
            }),
        )
        .route(
            "/threads/{id}/clear/undo",
            post(|State(f): State<Shared>, Path(id): Path<Uuid>| async move {
                record(&f, "undo_clear", json!(id));
                if !f.lock().unwrap().cleared.remove(&id) {
                    return Err((
                        StatusCode::CONFLICT,
                        Json(json!({"title": "Conflict", "status": 409, "detail": "no clear is pending"})),
                    ));
                }
                Ok(Json(state_of(id, 1, &[])))
            }),
        )
        .route(
            "/threads/{id}/queue/{queued}",
            delete(
                |State(f): State<Shared>, Path((id, queued)): Path<(Uuid, i64)>| async move {
                    record(&f, "withdraw", json!(queued));
                    let mut f = f.lock().unwrap();
                    let before = f.queued.len();
                    f.queued.retain(|q| q["id"] != queued);
                    if f.queued.len() == before {
                        return Err((
                            StatusCode::CONFLICT,
                            Json(json!({"title": "Conflict", "status": 409, "detail": "it has started"})),
                        ));
                    }
                    let mut s = state_of(id, 1, &[]);
                    s["queued"] = json!(f.queued);
                    Ok(Json(s))
                },
            )
            .patch(
                |State(f): State<Shared>,
                 Path((id, queued)): Path<(Uuid, i64)>,
                 Json(b): Json<Value>| async move {
                    record(&f, "edit_queued", json!({ "queued": queued, "body": b }));
                    let mut f = f.lock().unwrap();
                    let Some(at) = f.queued.iter().position(|q| q["id"] == queued) else {
                        return Err((
                            StatusCode::CONFLICT,
                            Json(json!({"title": "Conflict", "status": 409, "detail": "it has started"})),
                        ));
                    };
                    let mut q = f.queued.remove(at);
                    if let Some(m) = b["message"].as_str() {
                        q["message"] = json!(m);
                    }
                    let to = b["position"].as_u64().map_or(at, |p| p as usize);
                    let to = to.min(f.queued.len());
                    f.queued.insert(to, q);
                    let mut s = state_of(id, 1, &[]);
                    s["queued"] = json!(f.queued);
                    Ok(Json(s))
                },
            ),
        )
        .route(
            "/threads/{id}/access",
            post(
                |State(f): State<Shared>, Path(id): Path<Uuid>, Json(b): Json<Value>| async move {
                    record(&f, "set_access", b);
                    Json(state_of(id, 1, &[]))
                },
            ),
        )
        .route(
            "/threads/{id}/queue/{queued}/steer",
            post(
                |State(f): State<Shared>, Path((_, queued)): Path<(Uuid, i64)>| async move {
                    record(&f, "steer_queued", json!(queued));
                    Json(json!({ "submission_id": 8 }))
                },
            ),
        )
        .route(
            "/threads/{id}/entries",
            get(|State(f): State<Shared>, Path(id): Path<Uuid>| async move {
                let mut entries = vec![json!({ "conversation_id": 1, "entry": { "id": 3, "kind": "pi.user" } })];
                if let Some(text) = f.lock().unwrap().answers.get(&id) {
                    let answer = json!({ "id": 4, "kind": "pi.assistant",
                        "model": [{ "role": "assistant", "content": [{ "type": "text", "text": text }] }] });
                    entries.insert(0, json!({ "conversation_id": 1, "entry": answer }));
                }
                Json(json!({ "entries": entries }))
            }),
        )
        .route(
            "/threads/{id}/abort",
            post(|State(f): State<Shared>, Path(id): Path<Uuid>| async move {
                record(&f, "abort", json!(id));
                f.lock().unwrap().aborted.insert(id);
                let mut s = state_of(id, 1, &[]);
                s["run_failure"] = json!("aborted");
                Json(s)
            }),
        )
        .route(
            "/threads/{id}/events",
            get(|| async {
                let stream = futures::stream::pending::<
                    Result<axum::body::Bytes, std::convert::Infallible>,
                >();
                axum::response::Response::builder()
                    .header("content-type", "text/event-stream")
                    .body(Body::from_stream(stream))
                    .unwrap()
            }),
        )
        // As the sidecar takes any size.
        .layer(axum::extract::DefaultBodyLimit::disable())
        .with_state(fake);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await });
    format!("http://{addr}")
}

struct Api {
    app: Router,
    fake: Shared,
    state: AppState,
}

impl Api {
    async fn new(pool: PgPool) -> Self {
        let fake = Shared::default();
        let url = sidecar(fake.clone()).await;
        Self::with(pool, Some(url), fake)
    }

    fn with(pool: PgPool, url: Option<String>, fake: Shared) -> Self {
        // reqwest's TLS is built without a provider, as in anastrod (which installs aws-lc-rs).
        let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
        let state = AppState {
            db: Some(pool.into()),
            agents: url.map(|url| Agents {
                client: anastro_agents_client::Client::new(url, "0123456789abcdef0123456789abcdef"),
                default_access: ThreadAccess::Supervised,
            }),
            ..Default::default()
        };
        let app = app(state.clone(), ServeOptions { ui_dir: None });
        Self { app, fake, state }
    }

    async fn call(
        &self,
        method: Method,
        path: &str,
        who: Who,
        body: Option<Value>,
    ) -> (StatusCode, Value) {
        let mut req = Request::builder().method(method).uri(path);
        if body.is_some() {
            req = req.header("content-type", "application/json");
        }
        if let Who::Token(t) = &who {
            req = req.header("authorization", format!("Bearer {t}"));
        }
        let mut req = req
            .body(body.map_or(Body::empty(), |b| Body::from(b.to_string())))
            .unwrap();
        match who {
            Who::Peer(id) => {
                req.extensions_mut().insert(Peer(id));
            }
            Who::Agents => {
                req.extensions_mut().insert(AgentsSocket);
            }
            Who::Token(_) | Who::Nobody => {}
        }
        let res = self.app.clone().oneshot(req).await.unwrap();
        let status = res.status();
        let bytes = res.into_body().collect().await.unwrap().to_bytes();
        (status, serde_json::from_slice(&bytes).unwrap_or_default())
    }

    fn calls(&self, op: &str) -> Vec<Value> {
        let f = self.fake.lock().unwrap();
        f.calls
            .iter()
            .filter(|(o, _)| o == op)
            .map(|(_, b)| b.clone())
            .collect()
    }

    async fn open(&self, path: &str, who: EndpointId) -> axum::response::Response {
        let mut req = Request::builder()
            .method(Method::GET)
            .uri(path)
            .body(Body::empty())
            .unwrap();
        req.extensions_mut().insert(Peer(who));
        self.app.clone().oneshot(req).await.unwrap()
    }
}

#[derive(Clone)]
enum Who {
    Peer(EndpointId),
    Token(String),
    Agents,
    Nobody,
}

/// A user with one device; returns the device to call as, and the user's ID.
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

/// A project in a fresh org; members get these roles.
async fn project(pool: &PgPool, members: &[(Uuid, &str)]) -> Uuid {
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
        sqlx::query(
            "insert into auth.project_members (project_id, user_id, role) values ($1, $2, $3)",
        )
        .bind(project)
        .bind(user)
        .bind(role)
        .execute(pool)
        .await
        .unwrap();
    }
    project
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn people_create_and_steer_threads_by_their_project_role(pool: PgPool) {
    let api = Api::new(pool.clone()).await;
    let (alice, alice_id) = person(&pool, "alice").await;
    let (vic, vic_id) = person(&pool, "vic").await;
    let (stranger, _) = person(&pool, "stranger").await;
    let p = project(&pool, &[(alice_id, "editor"), (vic_id, "viewer")]).await;

    let create = json!({ "project": p, "title": "Fix flaky auth test", "message": "go" });
    let (status, body) = api
        .call(
            Method::POST,
            "/v1/threads",
            alice.clone(),
            Some(create.clone()),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert_eq!(body["thread"]["acting_as"], json!(alice_id));
    assert_eq!(body["thread"]["access"], "supervised");
    assert_eq!(body["thread"]["status"], "idle");
    let id = body["thread"]["id"].as_str().unwrap().to_owned();
    let sent = &api.calls("create")[0];
    assert_eq!(sent["access"], "supervised");
    assert_eq!(sent["message"], "go");
    assert_eq!(sent["project_id"], json!(p));

    assert_eq!(
        api.call(
            Method::POST,
            "/v1/threads",
            vic.clone(),
            Some(create.clone())
        )
        .await
        .0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        api.call(
            Method::POST,
            "/v1/threads",
            stranger.clone(),
            Some(create.clone())
        )
        .await
        .0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        api.call(Method::POST, "/v1/threads", Who::Nobody, Some(create))
            .await
            .0,
        StatusCode::UNAUTHORIZED
    );

    let (status, list) = api
        .call(
            Method::GET,
            &format!("/v1/threads?project={p}"),
            vic.clone(),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(list.as_array().unwrap().len(), 1);
    let (status, got) = api
        .call(Method::GET, &format!("/v1/threads/{id}"), vic.clone(), None)
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(got["conversation_id"], 1);
    assert_eq!(
        api.call(
            Method::GET,
            &format!("/v1/threads/{id}"),
            stranger.clone(),
            None
        )
        .await
        .0,
        StatusCode::FORBIDDEN
    );
    let (_, entries) = api
        .call(
            Method::GET,
            &format!("/v1/threads/{id}/entries"),
            vic.clone(),
            None,
        )
        .await;
    assert_eq!(entries["entries"][0]["entry"]["kind"], "pi.user");

    let steer = json!({ "message": "use pnpm", "mode": "interrupt" });
    assert_eq!(
        api.call(
            Method::POST,
            &format!("/v1/threads/{id}/steer"),
            vic.clone(),
            Some(steer.clone())
        )
        .await
        .0,
        StatusCode::FORBIDDEN
    );
    let (status, body) = api
        .call(
            Method::POST,
            &format!("/v1/threads/{id}/steer"),
            alice.clone(),
            Some(steer),
        )
        .await;
    assert_eq!(
        (status, body["submission_id"].clone()),
        (StatusCode::OK, json!(7))
    );
    api.call(
        Method::POST,
        &format!("/v1/threads/{id}/messages"),
        alice.clone(),
        Some(json!({ "message": "then this" })),
    )
    .await;
    let modes: Vec<Value> = api
        .calls("submit")
        .iter()
        .map(|b| b["mode"].clone())
        .collect();
    assert_eq!(modes, [json!("interrupt"), json!("queue")]);
    // A steer declines what waits on approval in its sender's name.
    assert_eq!(
        api.calls("submit")[0]["sent_by"],
        json!(format!("user:{alice_id}"))
    );

    let (status, archived) = api
        .call(
            Method::POST,
            &format!("/v1/threads/{id}/archive"),
            alice.clone(),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(archived["thread"]["status"], "archived");
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn idle_thread_event_stream_ends_when_its_device_is_revoked(pool: PgPool) {
    let api = Api::new(pool.clone()).await;
    let (alice, alice_id) = person(&pool, "alice-events").await;
    let Who::Peer(alice_key) = alice.clone() else {
        unreachable!()
    };
    let project = project(&pool, &[(alice_id, "editor")]).await;
    let (status, created) = api
        .call(
            Method::POST,
            "/v1/threads",
            alice,
            Some(json!({ "project": project, "title": "events", "message": "go" })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    let thread = created["thread"]["id"].as_str().unwrap();
    let response = api
        .open(&format!("/v1/threads/{thread}/events"), alice_key)
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    let mut body = response.into_body();

    sqlx::query("update auth.devices set revoked_at = now() where endpoint_id = $1")
        .bind(alice_key.to_string())
        .execute(&pool)
        .await
        .unwrap();
    let end = tokio::time::timeout(std::time::Duration::from_secs(2), body.frame())
        .await
        .expect("revoked idle thread SSE should end");
    assert!(end.is_none(), "revoked stream produced another frame");
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn a_thread_token_acts_for_the_thread_and_no_further(pool: PgPool) {
    let api = Api::new(pool.clone()).await;
    let (alice, alice_id) = person(&pool, "alice").await;
    let (bob, bob_id) = person(&pool, "bob").await;
    let p = project(&pool, &[(alice_id, "editor"), (bob_id, "owner")]).await;
    let (_, body) = api
        .call(
            Method::POST,
            "/v1/threads",
            alice.clone(),
            Some(json!({ "project": p })),
        )
        .await;
    let id = body["thread"]["id"].as_str().unwrap().to_owned();

    // Only the sidecar's socket mints tokens.
    let mint = format!("/v1/threads/{id}/token");
    assert_eq!(
        api.call(Method::POST, &mint, alice.clone(), None).await.0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        api.call(Method::POST, &mint, Who::Nobody, None).await.0,
        StatusCode::UNAUTHORIZED
    );
    let (status, minted) = api.call(Method::POST, &mint, Who::Agents, None).await;
    assert_eq!(status, StatusCode::OK);
    let token = Who::Token(minted["token"].as_str().unwrap().to_owned());

    let (_, me) = api
        .call(Method::GET, "/v1/auth/whoami", token.clone(), None)
        .await;
    assert_eq!(
        me,
        json!({ "kind": "thread", "id": id, "project": p, "acting_as": alice_id })
    );
    // A thread can't do what only people do: approve its own actions, list devices, steer.
    api.fake.lock().unwrap().pending.push(json!({
        "id": "a1", "call_id": "c1", "tool": "bash", "summary": "box$ ls src/*",
        "args": { "machine": "box", "command": "ls src/*" }, "status": "pending", "requested_at": 1,
    }));
    let decide = format!("/v1/threads/{id}/approvals/a1");
    let approve = json!({ "decision": "approve" });
    assert_eq!(
        api.call(Method::POST, &decide, token.clone(), Some(approve.clone()))
            .await
            .0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        api.call(
            Method::POST,
            &format!("/v1/threads/{id}/questions/q1"),
            token.clone(),
            Some(json!({ "dismiss": true }))
        )
        .await
        .0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        api.call(Method::GET, "/v1/auth/devices", token.clone(), None)
            .await
            .0,
        StatusCode::FORBIDDEN
    );
    // A token that isn't one is refused, as a service account's would be.
    assert_eq!(
        api.call(
            Method::GET,
            "/v1/auth/whoami",
            Who::Token("anth_forged".into()),
            None
        )
        .await
        .0,
        StatusCode::UNAUTHORIZED
    );

    // Remembering a command is an owner's call.
    let remember = json!({ "decision": "approve", "remember": true });
    assert_eq!(
        api.call(Method::POST, &decide, alice.clone(), Some(remember.clone()))
            .await
            .0,
        StatusCode::FORBIDDEN
    );
    let (status, decided) = api
        .call(Method::POST, &decide, bob.clone(), Some(remember))
        .await;
    assert_eq!(status, StatusCode::OK, "{decided}");
    assert_eq!(decided["status"], "approved");
    assert_eq!(decided["decided_by"], format!("user:{bob_id}"));
    let (rules,): (i64,) = sqlx::query_as(
        "select count(*) from threads.allow_rules \
         where project_id = $1 and tool = 'bash' and pattern = 'ls src/*' and kind = 'exact'",
    )
    .bind(p)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(rules, 1);
    // For an MCP tool, it allows the tool (§19.9).
    api.fake.lock().unwrap().pending.push(json!({
        "id": "a2", "call_id": "c2", "tool": "mcp__linear__create_issue", "summary": "linear: create_issue",
        "args": { "title": "x" }, "status": "pending", "requested_at": 2,
    }));
    let (status, decided) = api
        .call(
            Method::POST,
            &format!("/v1/threads/{id}/approvals/a2"),
            bob.clone(),
            Some(json!({ "decision": "approve", "remember": true })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{decided}");
    let (rules,): (i64,) = sqlx::query_as(
        "select count(*) from threads.allow_rules where project_id = $1 and tool = 'mcp__linear__create_issue' and pattern = '' and kind = 'tool'",
    )
    .bind(p)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(rules, 1);

    // A takeover: the old token stops, the thread acts as bob from now on.
    let (status, taken) = api
        .call(
            Method::POST,
            &format!("/v1/threads/{id}/takeover"),
            bob.clone(),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(taken["acting_as"], json!(bob_id));
    assert_eq!(
        api.call(Method::GET, "/v1/auth/whoami", token, None)
            .await
            .0,
        StatusCode::UNAUTHORIZED
    );
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn rollback_and_fork_report_each_machines_snapshot(pool: PgPool) {
    let api = Api::new(pool.clone()).await;
    let (alice, alice_id) = person(&pool, "alice").await;
    let p = project(&pool, &[(alice_id, "editor")]).await;
    let (_, body) = api
        .call(
            Method::POST,
            "/v1/threads",
            alice.clone(),
            Some(json!({ "project": p })),
        )
        .await;
    let id: Uuid = body["thread"]["id"].as_str().unwrap().parse().unwrap();

    // What the sidecar would have written: the session, its conversations and the thread's place in it.
    let session: Uuid = "00000000-0000-7000-8000-00000000000a".parse().unwrap();
    sqlx::query("insert into pi.sessions (id) values ($1)")
        .bind(session)
        .execute(&pool)
        .await
        .unwrap();
    for (conv, record) in [
        (1i64, r#"{"id":1}"#),
        (30, r#"{"id":30,"parent":{"conversationId":1,"at":20}}"#),
    ] {
        sqlx::query("insert into pi.conversations (session_id, id, record) values ($1, $2, $3)")
            .bind(session)
            .bind(conv)
            .bind(record)
            .execute(&pool)
            .await
            .unwrap();
    }
    sqlx::query("insert into pi.threads (thread_id, session_id, conversation_id, project_id, access) values ($1, $2, 1, $3, 'supervised')")
        .bind(id).bind(session).bind(p).execute(&pool).await.unwrap();
    let machine = Uuid::now_v7();
    let mut conn = pool.acquire().await.unwrap();
    let (s12, s25) = (snapshot(&pool, "s12").await, snapshot(&pool, "s25").await);
    for (entry, snapshot) in [(12, &s12), (25, &s25)] {
        anastro_db::threads::link_checkpoint(&mut conn, id, 1, entry, machine, snapshot)
            .await
            .unwrap();
    }

    let (status, rolled) = api
        .call(
            Method::POST,
            &format!("/v1/threads/{id}/rollback"),
            alice.clone(),
            Some(json!({ "to_entry": 20 })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{rolled}");
    assert_eq!(rolled["previous_conversation_id"], 1);
    assert_eq!(rolled["thread"]["branches"][0]["left_at_entry"], 20);
    assert_eq!(
        rolled["machines"],
        json!([{ "machine": machine, "snapshot": s12, "entry": 12, "action": "failed", "current": null, "error": "the machine is gone" }])
    );
    assert_eq!(api.calls("rollback")[0], json!({ "to_entry": 20 }));

    let (status, forked) = api
        .call(
            Method::POST,
            &format!("/v1/threads/{id}/fork"),
            alice.clone(),
            Some(json!({ "at_entry": 30 })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{forked}");
    assert_eq!(forked["thread"]["thread"]["forked_from"], json!(id));
    assert_eq!(forked["thread"]["thread"]["forked_at_entry"], 30);
    assert_eq!(
        forked["machines"],
        json!([{ "machine": machine, "snapshot": s25, "entry": 25, "action": "failed", "current": null, "error": "the machine is gone" }])
    );
    assert_eq!(
        api.calls("fork")[0]["thread_id"],
        forked["thread"]["thread"]["id"]
    );
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn without_the_sidecar_nothing_is_half_created(pool: PgPool) {
    let api = Api::with(
        pool.clone(),
        Some("http://127.0.0.1:1".into()),
        Shared::default(),
    );
    let (alice, alice_id) = person(&pool, "alice").await;
    let p = project(&pool, &[(alice_id, "editor")]).await;
    let (status, _) = api
        .call(
            Method::POST,
            "/v1/threads",
            alice.clone(),
            Some(json!({ "project": p })),
        )
        .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    let (n,): (i64,) = sqlx::query_as("select count(*) from threads.threads")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(n, 0);

    let disabled = Api::with(pool.clone(), None, Shared::default());
    assert_eq!(
        disabled
            .call(
                Method::POST,
                "/v1/threads",
                alice,
                Some(json!({ "project": p }))
            )
            .await
            .0,
        StatusCode::SERVICE_UNAVAILABLE
    );
    let _ = Db::from(pool);
}

fn b64(bytes: &[u8]) -> String {
    data_encoding::BASE64.encode(bytes)
}

/// A PNG's signature and then `size` bytes: enough for apid, which checks no more.
fn png(size: usize) -> String {
    let mut bytes = b"\x89PNG\r\n\x1a\n".to_vec();
    bytes.resize(8 + size, 0);
    b64(&bytes)
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn messages_carry_attachments_and_switch_the_model(pool: PgPool) {
    let api = Api::new(pool.clone()).await;
    let (alice, alice_id) = person(&pool, "alice").await;
    let p = project(&pool, &[(alice_id, "editor")]).await;

    // The first message's attachments pass the gate's read of the body for its project.
    let shot = png(3 << 20);
    let (status, body) = api
        .call(
            Method::POST,
            "/v1/threads",
            alice.clone(),
            Some(json!({ "project": p, "message": "what's wrong here?",
                "attachments": [{ "name": "shot.png", "media_type": "image/png", "data": shot }] })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert_eq!(body["queued"], json!([]));
    let id = body["thread"]["id"].as_str().unwrap().to_owned();
    assert_eq!(
        api.calls("create")[0]["attachments"],
        json!([{ "name": "shot.png", "media_type": "image/png", "data": shot }])
    );

    let notes = b64(b"a\nb\n");
    let (status, body) = api
        .call(
            Method::POST,
            &format!("/v1/threads/{id}/messages"),
            alice.clone(),
            Some(
                json!({ "message": "", "model": "big-model", "attachments": [
                { "name": "notes.md", "media_type": "text/markdown; charset=utf-8", "data": notes },
            ] }),
            ),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let sent = &api.calls("submit")[0];
    assert_eq!(sent["model"], "big-model");
    assert_eq!(
        sent["attachments"],
        json!([{ "name": "notes.md", "media_type": "text/markdown", "data": notes }])
    );
    let (_, got) = api
        .call(
            Method::GET,
            &format!("/v1/threads/{id}"),
            alice.clone(),
            None,
        )
        .await;
    assert_eq!(got["thread"]["model"], "big-model");

    let refused = |attachments: Value| {
        let api = &api;
        let (alice, id) = (alice.clone(), id.clone());
        async move {
            let (status, body) = api
                .call(
                    Method::POST,
                    &format!("/v1/threads/{id}/steer"),
                    alice,
                    Some(json!({ "message": "look", "attachments": attachments })),
                )
                .await;
            (
                status,
                body["detail"].as_str().unwrap_or_default().to_owned(),
            )
        }
    };
    let file = |name: &str, media_type: &str, data: String| json!({ "name": name, "media_type": media_type, "data": data });
    let (status, why) = refused(json!([file("a.zip", "application/zip", b64(b"PK"))])).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{why}");
    assert!(why.contains("neither an image"), "{why}");
    let (status, why) = refused(json!([file("a.png", "image/png", b64(b"GIF89a"))])).await;
    assert_eq!(
        (status, why.as_str()),
        (
            StatusCode::UNPROCESSABLE_ENTITY,
            "a.png isn't a image/png image"
        )
    );
    let (status, _) = refused(json!([file("a.txt", "text/plain", "not base64!".into())])).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    let (status, _) = refused(json!([file("a.txt", "text/plain", b64(b"\xff\xfe"))])).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    let many: Vec<Value> = (0..11)
        .map(|i| file(&format!("{i}.txt"), "text/plain", b64(b"x")))
        .collect();
    let (status, _) = refused(json!(many)).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    let (status, why) = refused(json!([file("big.png", "image/png", png(6 << 20))])).await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE, "{why}");
    let (status, why) = refused(json!([file(
        "big.txt",
        "text/plain",
        b64(&[b'x'; 600 << 10])
    )]))
    .await;
    assert_eq!(
        (status, why.as_str()),
        (
            StatusCode::PAYLOAD_TOO_LARGE,
            "big.txt is 600 KiB; a text file may be at most 512 KiB"
        )
    );
    let five: Vec<Value> = (0..5)
        .map(|i| file(&format!("{i}.png"), "image/png", png(4 << 20)))
        .collect();
    let (status, why) = refused(json!(five)).await;
    assert_eq!(
        (status, why.as_str()),
        (
            StatusCode::PAYLOAD_TOO_LARGE,
            "a message's attachments may come to at most 20.0 MiB"
        )
    );
    let (status, _) = api
        .call(
            Method::POST,
            &format!("/v1/threads/{id}/steer"),
            alice.clone(),
            Some(json!({ "message": "x", "model": "two words" })),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(
        api.calls("submit").len(),
        1,
        "nothing refused reached the sidecar"
    );
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn messages_carry_the_effort_and_fast_mode_and_the_models_window(pool: PgPool) {
    let api = Api::new(pool.clone()).await;
    let (alice, alice_id) = person(&pool, "alice").await;
    let p = project(&pool, &[(alice_id, "editor")]).await;
    let (status, body) = api
        .call(
            Method::POST,
            "/v1/threads",
            alice.clone(),
            Some(json!({ "project": p, "message": "hi", "model": "claude-opus-5-5", "effort": "high" })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let created = &api.calls("create")[0];
    assert_eq!(created["effort"], "high");
    assert_eq!(created["context_window"], 1_000_000);
    assert!(created.get("fast").is_none());
    let id = body["thread"]["id"].as_str().unwrap().to_owned();

    let (status, _) = api
        .call(
            Method::POST,
            &format!("/v1/threads/{id}/steer"),
            alice.clone(),
            Some(json!({ "message": "quicker", "effort": "low", "fast": true })),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let (status, _) = api
        .call(
            Method::POST,
            &format!("/v1/threads/{id}/messages"),
            alice.clone(),
            Some(json!({ "message": "on gpt", "model": "gpt-5.1-codex", "effort": "xhigh" })),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let sent = api.calls("submit");
    assert_eq!(
        (&sent[0]["effort"], &sent[0]["fast"]),
        (&json!("low"), &json!(true))
    );
    assert!(
        sent[0].get("context_window").is_none(),
        "no model, no window"
    );
    assert_eq!(sent[1]["effort"], "xhigh");
    assert_eq!(sent[1]["context_window"], 400_000);

    let (status, _) = api
        .call(
            Method::POST,
            &format!("/v1/threads/{id}/messages"),
            alice.clone(),
            Some(json!({ "message": "x", "effort": "ultra" })),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(api.calls("submit").len(), 2);
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn editors_compact_a_threads_context(pool: PgPool) {
    let api = Api::new(pool.clone()).await;
    let (alice, alice_id) = person(&pool, "alice").await;
    let (bob, bob_id) = person(&pool, "bob").await;
    let p = project(&pool, &[(alice_id, "editor"), (bob_id, "viewer")]).await;
    let (_, body) = api
        .call(
            Method::POST,
            "/v1/threads",
            alice.clone(),
            Some(json!({ "project": p })),
        )
        .await;
    let id = body["thread"]["id"].as_str().unwrap().to_owned();
    let compact = format!("/v1/threads/{id}/compact");
    let (status, _) = api.call(Method::POST, &compact, bob, Some(json!({}))).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "viewers don't");
    let (status, body) = api
        .call(
            Method::POST,
            &compact,
            alice.clone(),
            Some(json!({ "instructions": "keep the test names" })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        api.calls("compact"),
        [json!({ "instructions": "keep the test names" })]
    );

    // Compact and send: the sidecar compacts before it admits the message.
    let (status, _) = api
        .call(
            Method::POST,
            &format!("/v1/threads/{id}/messages"),
            alice,
            Some(json!({ "message": "go on", "compact": true })),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(api.calls("submit")[0]["compact"], true);
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn queued_messages_are_listed_withdrawn_and_sent_now(pool: PgPool) {
    let api = Api::new(pool.clone()).await;
    let (alice, alice_id) = person(&pool, "alice").await;
    let (vic, vic_id) = person(&pool, "vic").await;
    let p = project(&pool, &[(alice_id, "editor"), (vic_id, "viewer")]).await;
    let (_, body) = api
        .call(
            Method::POST,
            "/v1/threads",
            alice.clone(),
            Some(json!({ "project": p })),
        )
        .await;
    let id = body["thread"]["id"].as_str().unwrap().to_owned();
    api.fake.lock().unwrap().queued = vec![
        json!({ "id": 12, "message": "then lint", "attachments": [{ "name": "lint.json", "media_type": "application/json" }],
                "created_at": "2026-11-10T12:00:00.000Z" }),
        json!({ "id": 13, "message": "and test", "attachments": [], "created_at": "2026-11-10T12:00:01.000Z" }),
    ];

    let (status, got) = api
        .call(Method::GET, &format!("/v1/threads/{id}"), vic.clone(), None)
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        got["queued"],
        json!([
            { "id": 12, "message": "then lint", "attachments": [{ "name": "lint.json", "media_type": "application/json" }],
              "created_at": "2026-11-10T12:00:00Z" },
            { "id": 13, "message": "and test", "attachments": [], "created_at": "2026-11-10T12:00:01Z" },
        ])
    );

    let withdraw = format!("/v1/threads/{id}/queue/12");
    assert_eq!(
        api.call(Method::DELETE, &withdraw, vic.clone(), None)
            .await
            .0,
        StatusCode::FORBIDDEN
    );
    let (status, after) = api
        .call(Method::DELETE, &withdraw, alice.clone(), None)
        .await;
    assert_eq!(status, StatusCode::OK, "{after}");
    assert_eq!(after["queued"][0]["id"], 13);
    let (status, again) = api
        .call(Method::DELETE, &withdraw, alice.clone(), None)
        .await;
    assert_eq!(
        (status, again["detail"].clone()),
        (StatusCode::CONFLICT, json!("it has started"))
    );

    let steer = format!("/v1/threads/{id}/queue/13/steer");
    assert_eq!(
        api.call(Method::POST, &steer, vic, None).await.0,
        StatusCode::FORBIDDEN
    );
    let (status, sent) = api.call(Method::POST, &steer, alice, None).await;
    assert_eq!(
        (status, sent["submission_id"].clone()),
        (StatusCode::OK, json!(8))
    );
    assert_eq!(api.calls("withdraw"), [json!(12), json!(12)]);
    assert_eq!(api.calls("steer_queued"), [json!(13)]);
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn queued_messages_are_edited_and_moved_until_they_start(pool: PgPool) {
    let api = Api::new(pool.clone()).await;
    let (alice, alice_id) = person(&pool, "alice").await;
    let (vic, vic_id) = person(&pool, "vic").await;
    let p = project(&pool, &[(alice_id, "editor"), (vic_id, "viewer")]).await;
    let (_, body) = api
        .call(
            Method::POST,
            "/v1/threads",
            alice.clone(),
            Some(json!({ "project": p })),
        )
        .await;
    let id = body["thread"]["id"].as_str().unwrap().to_owned();
    api.fake.lock().unwrap().queued = vec![
        json!({ "id": 12, "message": "then lint", "attachments": [], "created_at": "2026-11-10T12:00:00.000Z" }),
        json!({ "id": 13, "message": "and test", "attachments": [], "created_at": "2026-11-10T12:00:01.000Z" }),
    ];
    let edit = format!("/v1/threads/{id}/queue/13");
    let body = json!({ "message": "and test it", "position": 0, "keep_attachments": [] });
    assert_eq!(
        api.call(Method::PATCH, &edit, vic, Some(body.clone()))
            .await
            .0,
        StatusCode::FORBIDDEN
    );
    let (status, got) = api
        .call(Method::PATCH, &edit, alice.clone(), Some(body))
        .await;
    assert_eq!(status, StatusCode::OK, "{got}");
    assert_eq!(got["queued"][0]["id"], 13);
    assert_eq!(got["queued"][0]["message"], "and test it");
    assert_eq!(
        api.calls("edit_queued"),
        [
            json!({ "queued": 13, "body": { "message": "and test it", "position": 0, "keep_attachments": [] } })
        ]
    );

    // A new attachment is checked as a message's are, before the sidecar hears of it.
    let bad = json!({ "attachments": [{ "name": "a.bin", "media_type": "application/octet-stream", "data": "AAAA" }] });
    let (status, _) = api
        .call(Method::PATCH, &edit, alice.clone(), Some(bad))
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(api.calls("edit_queued").len(), 1);

    let (status, gone) = api
        .call(
            Method::PATCH,
            &format!("/v1/threads/{id}/queue/99"),
            alice,
            Some(json!({ "message": "too late" })),
        )
        .await;
    assert_eq!(
        (status, gone["detail"].clone()),
        (StatusCode::CONFLICT, json!("it has started"))
    );
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn editors_rename_threads_and_it_is_recorded(pool: PgPool) {
    let api = Api::new(pool.clone()).await;
    let (alice, alice_id) = person(&pool, "alice").await;
    let (vic, vic_id) = person(&pool, "vic").await;
    let p = project(&pool, &[(alice_id, "editor"), (vic_id, "viewer")]).await;
    let (_, body) = api
        .call(
            Method::POST,
            "/v1/threads",
            alice.clone(),
            Some(json!({ "project": p, "title": "Untitled" })),
        )
        .await;
    let id = body["thread"]["id"].as_str().unwrap().to_owned();
    let path = format!("/v1/threads/{id}");

    let rename = json!({ "title": "  Fix the flaky auth test " });
    assert_eq!(
        api.call(Method::PATCH, &path, vic.clone(), Some(rename.clone()))
            .await
            .0,
        StatusCode::FORBIDDEN
    );
    let (status, got) = api
        .call(Method::PATCH, &path, alice.clone(), Some(rename))
        .await;
    assert_eq!(status, StatusCode::OK, "{got}");
    assert_eq!(got["thread"]["title"], "Fix the flaky auth test");
    assert_eq!(got["conversation_id"], 1);
    for bad in [
        json!(""),
        json!("   "),
        json!("two\nlines"),
        json!("x".repeat(201)),
    ] {
        let (status, _) = api
            .call(
                Method::PATCH,
                &path,
                alice.clone(),
                Some(json!({ "title": bad })),
            )
            .await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{bad}");
    }
    // Nothing to change is fine.
    let (status, got) = api
        .call(Method::PATCH, &path, alice.clone(), Some(json!({})))
        .await;
    assert_eq!(
        (status, got["thread"]["title"].clone()),
        (StatusCode::OK, json!("Fix the flaky auth test"))
    );

    let (event,): (Value,) = sqlx::query_as(
        "select payload from core.events where type = 'thread.renamed' and subject = $1",
    )
    .bind(format!("thread:{id}"))
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(event["by"], json!(alice_id));
    assert_eq!(event["project"], json!(p));
    assert_eq!(event["previous"], "Untitled");
    assert_eq!(event["title"], "Fix the flaky auth test");

    api.call(
        Method::POST,
        &format!("/v1/threads/{id}/archive"),
        alice.clone(),
        None,
    )
    .await;
    let (status, _) = api
        .call(
            Method::PATCH,
            &path,
            alice,
            Some(json!({ "title": "Too late" })),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT);
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn editors_delete_threads_detaching_or_destroying_their_machines(pool: PgPool) {
    let api = Api::new(pool.clone()).await;
    let (alice, alice_id) = person(&pool, "alice").await;
    let (vic, vic_id) = person(&pool, "vic").await;
    let p = project(&pool, &[(alice_id, "editor"), (vic_id, "viewer")]).await;
    let new_thread = |title: &'static str| {
        let (api, alice) = (&api, alice.clone());
        async move {
            let (_, body) = api
                .call(
                    Method::POST,
                    "/v1/threads",
                    alice,
                    Some(json!({ "project": p, "title": title })),
                )
                .await;
            body["thread"]["id"]
                .as_str()
                .unwrap()
                .parse::<Uuid>()
                .unwrap()
        }
    };
    let machine = |thread: Uuid, name: &'static str| {
        let (api, alice) = (&api, alice.clone());
        async move {
            let (status, m) = api
                .call(
                    Method::POST,
                    "/v1/machines",
                    alice,
                    Some(json!({ "project": p, "name": name, "thread": thread })),
                )
                .await;
            assert_eq!(status, StatusCode::CREATED, "{m}");
            m["id"].as_str().unwrap().parse::<Uuid>().unwrap()
        }
    };
    let parent = new_thread("Parent").await;
    let fork = new_thread("Fork").await;
    sqlx::query("update threads.threads set forked_from = $1, forked_at_entry = 5 where id = $2")
        .bind(parent)
        .bind(fork)
        .execute(&pool)
        .await
        .unwrap();
    let (a, b) = (machine(parent, "a").await, machine(parent, "b").await);
    let s = snapshot(&pool, "s1").await;
    let mut conn = pool.acquire().await.unwrap();
    anastro_db::threads::link_checkpoint(&mut conn, parent, 1, 3, a, &s)
        .await
        .unwrap();
    anastro_db::threads::mint_token(&Db::from(pool.clone()), parent)
        .await
        .unwrap();

    let path = format!("/v1/threads/{parent}");
    assert_eq!(
        api.call(Method::DELETE, &path, vic.clone(), None).await.0,
        StatusCode::FORBIDDEN
    );
    let (status, deleted) = api.call(Method::DELETE, &path, alice.clone(), None).await;
    assert_eq!(status, StatusCode::OK, "{deleted}");
    assert_eq!(deleted["id"], json!(parent));
    let mut detached: Vec<Uuid> = serde_json::from_value(deleted["detached"].clone()).unwrap();
    detached.sort();
    let mut both = vec![a, b];
    both.sort();
    assert_eq!(detached, both);
    assert_eq!(deleted["destroyed"], json!([]));
    assert_eq!(api.calls("delete"), [json!(parent)]);

    // Gone from every list, with its tokens and links; its machines stay in the project, free.
    assert_eq!(
        api.call(Method::GET, &path, alice.clone(), None).await.0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        api.call(Method::DELETE, &path, alice.clone(), None).await.0,
        StatusCode::NOT_FOUND
    );
    let (_, list) = api
        .call(
            Method::GET,
            &format!("/v1/threads?project={p}&archived=true"),
            alice.clone(),
            None,
        )
        .await;
    let ids: Vec<&Value> = list.as_array().unwrap().iter().map(|t| &t["id"]).collect();
    assert_eq!(ids, [&json!(fork)]);
    for (table, column) in [
        ("threads.tokens", "thread_id"),
        ("threads.checkpoint_links", "thread_id"),
        ("threads.activity_outbox", "thread_id"),
    ] {
        let (n,): (i64,) = sqlx::query_as(sqlx::AssertSqlSafe(format!(
            "select count(*) from {table} where {column} = $1"
        )))
        .bind(parent)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(n, 0, "{table}");
    }
    let (_, m) = api
        .call(
            Method::GET,
            &format!("/v1/machines/{a}"),
            alice.clone(),
            None,
        )
        .await;
    assert_eq!(
        (m["thread"].clone(), m["desired_state"].clone()),
        (Value::Null, json!("running"))
    );
    // The fork goes on, not knowing where it came from.
    let (status, got) = api
        .call(
            Method::GET,
            &format!("/v1/threads/{fork}"),
            alice.clone(),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(got["thread"]["forked_from"], Value::Null);
    let (event,): (Value,) = sqlx::query_as(
        "select payload from core.events where type = 'thread.deleted' and subject = $1",
    )
    .bind(format!("thread:{parent}"))
    .fetch_one(&pool)
    .await
    .unwrap();
    let (org,): (Uuid,) = sqlx::query_as("select org_id from auth.projects where id = $1")
        .bind(p)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(
        event,
        json!({ "org": org, "project": p, "title": "Parent", "by": alice_id })
    );

    // Or its machines go with it.
    let c = machine(fork, "c").await;
    let (status, deleted) = api
        .call(
            Method::DELETE,
            &format!("/v1/threads/{fork}?destroy_machines=true"),
            alice.clone(),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{deleted}");
    assert_eq!(
        (deleted["detached"].clone(), deleted["destroyed"].clone()),
        (json!([]), json!([c]))
    );
    let (_, m) = api
        .call(Method::GET, &format!("/v1/machines/{c}"), alice, None)
        .await;
    assert_eq!(m["desired_state"], "destroyed");
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn editors_switch_a_threads_access_mode(pool: PgPool) {
    let api = Api::new(pool.clone()).await;
    let (alice, alice_id) = person(&pool, "alice").await;
    let (vic, vic_id) = person(&pool, "vic").await;
    let p = project(&pool, &[(alice_id, "editor"), (vic_id, "viewer")]).await;

    let (status, defaults) = api
        .call(Method::GET, "/v1/threads/defaults", vic.clone(), None)
        .await;
    assert_eq!(
        (status, defaults),
        (StatusCode::OK, json!({ "access": "supervised" }))
    );
    assert_eq!(
        api.call(Method::GET, "/v1/threads/defaults", Who::Nobody, None)
            .await
            .0,
        StatusCode::UNAUTHORIZED
    );

    let (_, body) = api
        .call(
            Method::POST,
            "/v1/threads",
            alice.clone(),
            Some(json!({ "project": p })),
        )
        .await;
    let id = body["thread"]["id"].as_str().unwrap().to_owned();
    let path = format!("/v1/threads/{id}");
    let full = json!({ "access": "full" });
    assert_eq!(
        api.call(Method::PATCH, &path, vic, Some(full.clone()))
            .await
            .0,
        StatusCode::FORBIDDEN
    );
    let (status, got) = api
        .call(Method::PATCH, &path, alice.clone(), Some(full))
        .await;
    assert_eq!(status, StatusCode::OK, "{got}");
    assert_eq!(got["thread"]["access"], "full");
    assert_eq!(api.calls("set_access"), [json!({ "access": "full" })]);
    let (_, got) = api.call(Method::GET, &path, alice.clone(), None).await;
    assert_eq!(got["thread"]["access"], "full");

    // A bad title changes nothing, the mode included.
    let (status, _) = api
        .call(
            Method::PATCH,
            &path,
            alice.clone(),
            Some(json!({ "access": "supervised", "title": "" })),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(api.calls("set_access").len(), 1);

    let (event,): (Value,) = sqlx::query_as(
        "select payload from core.events where type = 'thread.access_changed' and subject = $1",
    )
    .bind(format!("thread:{id}"))
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(event["by"], json!(alice_id));
    assert_eq!(event["access"], "full");
    assert_eq!(event["previous"], "supervised");
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn editors_answer_the_agents_questions_or_dismiss_them(pool: PgPool) {
    let api = Api::new(pool.clone()).await;
    let (alice, alice_id) = person(&pool, "alice").await;
    let (vic, vic_id) = person(&pool, "vic").await;
    let p = project(&pool, &[(alice_id, "editor"), (vic_id, "viewer")]).await;
    let (_, body) = api
        .call(
            Method::POST,
            "/v1/threads",
            alice.clone(),
            Some(json!({ "project": p })),
        )
        .await;
    let id = body["thread"]["id"].as_str().unwrap().to_owned();
    let question = |qid: &str| {
        json!({
            "id": qid, "call_id": "c1", "status": "pending", "requested_at": 1,
            "questions": [
                {
                    "header": "Database", "question": "Which database?", "multi_select": false,
                    "options": [{ "label": "Postgres", "description": "What the cluster runs" }, { "label": "SQLite" }],
                },
                {
                    "header": "Features", "question": "Which features?", "multi_select": true,
                    "options": [{ "label": "Search" }, { "label": "Export" }],
                },
            ],
        })
    };
    api.fake.lock().unwrap().questions.push(question("q1"));

    let (status, got) = api
        .call(Method::GET, &format!("/v1/threads/{id}"), vic.clone(), None)
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(got["thread"]["status"], "waiting");
    assert_eq!(got["pending_questions"][0]["id"], "q1");
    assert_eq!(
        got["pending_questions"][0]["questions"][0]["options"][0]["description"],
        "What the cluster runs"
    );

    let path = format!("/v1/threads/{id}/questions/q1");
    let answers = json!({ "answers": [["Postgres"], ["Search", "Only for admins"]] });
    // Viewers watch; editors answer.
    assert_eq!(
        api.call(Method::POST, &path, vic.clone(), Some(answers.clone()))
            .await
            .0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        api.call(Method::POST, &path, alice.clone(), Some(json!({})))
            .await
            .0,
        StatusCode::BAD_REQUEST
    );
    let (status, got) = api
        .call(Method::POST, &path, alice.clone(), Some(answers.clone()))
        .await;
    assert_eq!(status, StatusCode::OK, "{got}");
    assert_eq!(got["status"], "answered");
    assert_eq!(got["answers"], answers["answers"]);
    assert_eq!(got["answered_by"], format!("user:{alice_id}"));
    assert_eq!(
        api.calls("answer")[0],
        json!({ "answers": answers["answers"], "answered_by": format!("user:{alice_id}") })
    );
    // Once answered, it's answered.
    assert_eq!(
        api.call(Method::POST, &path, alice.clone(), Some(answers))
            .await
            .0,
        StatusCode::CONFLICT
    );

    // Dismissing answers it with `dismissed`.
    api.fake.lock().unwrap().questions.push(question("q2"));
    let (status, got) = api
        .call(
            Method::POST,
            &format!("/v1/threads/{id}/questions/q2"),
            alice.clone(),
            Some(json!({ "dismiss": true })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{got}");
    assert_eq!(got["status"], "dismissed");
    assert_eq!(
        api.calls("answer")[2],
        json!({ "dismiss": true, "answered_by": format!("user:{alice_id}") })
    );

    let (answered,): (i64,) = sqlx::query_as(
        "select count(*) from core.events where type = 'audit.request' \
         and payload->>'action' = 'answer_question' and payload->>'decision' = 'allow' \
         and subject = $1",
    )
    .bind(format!("user:{alice_id}"))
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(answered, 4);
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn a_thread_shows_the_agents_task_list(pool: PgPool) {
    let api = Api::new(pool.clone()).await;
    let (alice, alice_id) = person(&pool, "alice").await;
    let (vic, vic_id) = person(&pool, "vic").await;
    let p = project(&pool, &[(alice_id, "editor"), (vic_id, "viewer")]).await;
    let (_, body) = api
        .call(
            Method::POST,
            "/v1/threads",
            alice,
            Some(json!({ "project": p })),
        )
        .await;
    let id = body["thread"]["id"].as_str().unwrap().to_owned();
    api.fake.lock().unwrap().todos = Some(
        json!({ "steps": [{ "step": "Pin the clock", "status": "in_progress" }], "updated_at": 6 }),
    );
    let (status, got) = api
        .call(Method::GET, &format!("/v1/threads/{id}"), vic, None)
        .await;
    assert_eq!(status, StatusCode::OK, "{got}");
    assert_eq!(got["todos"]["steps"][0]["status"], "in_progress");
    assert!(got.get("plan").is_none());
}

/// What the sidecar would have written of a thread: its place in a new
/// session, idle since an hour ago, and these entries on its one branch.
async fn placed(pool: &PgPool, thread: &str, project: Uuid, entries: &[(i64, Value)]) {
    let session = Uuid::now_v7();
    sqlx::query("insert into pi.sessions (id) values ($1)")
        .bind(session)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query(
        "insert into pi.threads (thread_id, session_id, conversation_id, project_id, access, updated_at) \
         values ($1::uuid, $2, 1, $3, 'supervised', now() - interval '1 hour')",
    )
    .bind(thread)
    .bind(session)
    .bind(project)
    .execute(pool)
    .await
    .unwrap();
    for (id, record) in entries {
        add_entry(pool, thread, *id, record.clone()).await;
    }
}

async fn add_entry(pool: &PgPool, thread: &str, id: i64, mut record: Value) {
    record["id"] = json!(id);
    sqlx::query(
        "insert into pi.entries (session_id, id, conversation_id, commit_seq, record) \
         select session_id, $2, conversation_id, $2, $3 from pi.threads where thread_id = $1::uuid",
    )
    .bind(thread)
    .bind(id)
    .bind(record.to_string())
    .execute(pool)
    .await
    .unwrap();
}

fn said(role: &str, text: &str) -> Value {
    let kind = if role == "user" {
        "pi.user"
    } else {
        "pi.assistant"
    };
    json!({ "kind": kind, "model": [{ "role": role, "content": [{ "type": "text", "text": text }] }] })
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn each_person_pins_settles_snoozes_and_reads_threads_for_themselves(pool: PgPool) {
    let api = Api::new(pool.clone()).await;
    let (alice, alice_id) = person(&pool, "alice").await;
    let (vic, vic_id) = person(&pool, "vic").await;
    let (stranger, _) = person(&pool, "stranger").await;
    let p = project(&pool, &[(alice_id, "editor"), (vic_id, "viewer")]).await;
    let mut ids = Vec::new();
    for title in ["one", "two"] {
        let (_, body) = api
            .call(
                Method::POST,
                "/v1/threads",
                alice.clone(),
                Some(json!({ "project": p, "title": title })),
            )
            .await;
        let id = body["thread"]["id"].as_str().unwrap().to_owned();
        placed(
            &pool,
            &id,
            p,
            &[(2, said("user", "hi")), (3, said("assistant", "hello"))],
        )
        .await;
        ids.push(id);
    }
    let state = |id: &str| format!("/v1/threads/{id}/state");
    let patch = async |who: &Who, id: &str, body: Value| {
        let (status, got) = api
            .call(Method::PATCH, &state(id), who.clone(), Some(body))
            .await;
        assert_eq!(status, StatusCode::OK, "{got}");
        got
    };
    let mine = async |who: &Who, id: &str| {
        let (status, list) = api
            .call(
                Method::GET,
                &format!("/v1/threads?project={p}"),
                who.clone(),
                None,
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{list}");
        list.as_array()
            .unwrap()
            .iter()
            .find(|t| t["id"] == id)
            .cloned()
            .unwrap()
    };

    // A viewer pins for themselves; pins go after their others.
    for (i, id) in ids.iter().enumerate() {
        let got = patch(&vic, id, json!({ "pinned": true })).await;
        assert_eq!(
            (got["pinned"].clone(), got["pin_order"].clone()),
            (json!(true), json!(i + 1))
        );
    }
    assert_eq!(mine(&vic, &ids[0]).await["pinned"], true);
    assert_eq!(mine(&alice, &ids[0]).await["pinned"], false);
    let got = patch(&vic, &ids[1], json!({ "pin_order": 0 })).await;
    assert_eq!(got["pin_order"], 0);
    let got = patch(&vic, &ids[1], json!({ "pinned": false })).await;
    assert_eq!(
        (got["pinned"].clone(), got["pin_order"].clone()),
        (json!(false), Value::Null)
    );

    // Each person orders their active threads; a change leaves the order alone.
    assert!(mine(&vic, &ids[1]).await["active_order"].is_null());
    assert_eq!(
        patch(&vic, &ids[1], json!({ "active_order": 2 })).await["active_order"],
        2
    );
    assert_eq!(
        patch(&vic, &ids[1], json!({ "settled": false })).await["active_order"],
        2
    );
    assert!(mine(&alice, &ids[1]).await["active_order"].is_null());
    assert_eq!(
        api.call(
            Method::PATCH,
            &state(&ids[0]),
            stranger,
            Some(json!({ "pinned": true }))
        )
        .await
        .0,
        StatusCode::FORBIDDEN
    );

    // Unread once there's an entry newer than the ones you saw; never opened isn't unread.
    let one = &ids[0];
    let t = mine(&vic, one).await;
    assert_eq!(
        (t["latest_entry"].clone(), t["unread"].clone()),
        (json!(3), json!(false))
    );
    patch(&vic, one, json!({ "seen": true })).await;
    add_entry(&pool, one, 4, said("assistant", "done")).await;
    assert_eq!(mine(&vic, one).await["unread"], true);
    assert_eq!(mine(&alice, one).await["unread"], false);
    assert_eq!(
        patch(&vic, one, json!({ "seen": true })).await["unread"],
        false
    );
    assert_eq!(
        patch(&vic, one, json!({ "seen": false })).await["unread"],
        true
    );

    // A settle holds until the thread's next activity; so does an un-settle.
    let got = patch(&vic, one, json!({ "settled": true })).await;
    assert!(got["settled_at"].is_string(), "{got}");
    assert!(mine(&alice, one).await["settled_at"].is_null());
    let got = patch(&vic, one, json!({ "settled": false, "auto_settle": false })).await;
    assert!(
        got["settled_at"].is_null() && got["unsettled_at"].is_string(),
        "{got}"
    );
    assert_eq!(got["auto_settle"], false);
    patch(&vic, one, json!({ "settled": true })).await;
    sqlx::query(
        "update pi.threads set status = 'waiting', waiting_on = 'question', \
         updated_at = now() + interval '1 minute' where thread_id = $1::uuid",
    )
    .bind(one)
    .execute(&pool)
    .await
    .unwrap();
    let t = mine(&vic, one).await;
    assert!(t["settled_at"].is_null(), "{t}");
    assert_eq!(
        (t["status"].clone(), t["waiting_on"].clone()),
        (json!("waiting"), json!("question"))
    );

    // Snoozing un-settles; null wakes; a passed snooze lasts until you look.
    patch(&vic, one, json!({ "settled": true })).await;
    let got = patch(
        &vic,
        one,
        json!({ "snoozed_until": "2031-01-02T09:00:00Z" }),
    )
    .await;
    assert_eq!(got["snoozed_until"], "2031-01-02T09:00:00Z");
    assert!(got["settled_at"].is_null());
    let got = patch(&vic, one, json!({ "snoozed_until": null })).await;
    assert!(got["snoozed_until"].is_null());
    patch(
        &vic,
        one,
        json!({ "snoozed_until": "2021-01-02T09:00:00Z" }),
    )
    .await;
    assert_eq!(
        mine(&vic, one).await["snoozed_until"],
        "2021-01-02T09:00:00Z"
    );
    let got = patch(&vic, one, json!({ "seen": true })).await;
    assert!(got["snoozed_until"].is_null());

    // The thread itself, as each person sees it.
    let (_, got) = api
        .call(Method::GET, &format!("/v1/threads/{one}"), vic, None)
        .await;
    assert_eq!(got["thread"]["pinned"], true);
    let (_, got) = api
        .call(Method::GET, &format!("/v1/threads/{one}"), alice, None)
        .await;
    assert_eq!(got["thread"]["pinned"], false);
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn a_search_finds_titles_and_messages_with_excerpts(pool: PgPool) {
    let api = Api::new(pool.clone()).await;
    let (alice, alice_id) = person(&pool, "alice").await;
    let (vic, vic_id) = person(&pool, "vic").await;
    let (stranger, _) = person(&pool, "stranger").await;
    let p = project(&pool, &[(alice_id, "editor"), (vic_id, "viewer")]).await;
    let mut ids = Vec::new();
    for title in ["Fix the flaky auth test", "Deploy"] {
        let (_, body) = api
            .call(
                Method::POST,
                "/v1/threads",
                alice.clone(),
                Some(json!({ "project": p, "title": title })),
            )
            .await;
        ids.push(body["thread"]["id"].as_str().unwrap().to_owned());
    }
    let long = format!(
        "{} the TOKEN expired 100% {}",
        "a ".repeat(40),
        "b ".repeat(80)
    );
    placed(&pool, &ids[0], p, &[(2, said("user", "why is it flaky?"))]).await;
    let tool = json!({ "kind": "pi.tool-result", "model": [{ "role": "toolResult", "content": [{ "type": "text", "text": "token" }] }] });
    placed(
        &pool,
        &ids[1],
        p,
        &[
            (2, said("user", "ship it; check the token")),
            (3, said("assistant", &long)),
            (4, tool),
        ],
    )
    .await;
    let search = async |who: &Who, q: &str| {
        api.call(
            Method::GET,
            &format!("/v1/threads/search?project={p}&q={q}"),
            who.clone(),
            None,
        )
        .await
    };

    // Newest message first; tool output isn't searched.
    let (status, got) = search(&vic, "token").await;
    assert_eq!(status, StatusCode::OK, "{got}");
    assert_eq!(got.as_array().unwrap().len(), 1, "{got}");
    assert_eq!(got[0]["thread"], json!(ids[1]));
    assert_eq!(
        (got[0]["entry"].clone(), got[0]["role"].clone()),
        (json!(3), json!("assistant"))
    );
    let excerpt = got[0]["excerpt"].as_str().unwrap();
    assert!(
        excerpt.starts_with('…') && excerpt.ends_with('…'),
        "{excerpt}"
    );
    assert!(excerpt.contains("the TOKEN expired 100%"), "{excerpt}");

    // A title first, with its newest message that has the words too.
    let (_, got) = search(&vic, "FLAKY").await;
    assert_eq!(got.as_array().unwrap().len(), 1, "{got}");
    assert_eq!(
        (got[0]["title"].clone(), got[0]["entry"].clone()),
        (json!(true), json!(2))
    );
    assert_eq!(got[0]["excerpt"], "why is it flaky?");
    // Wildcards are what they are.
    let (_, got) = search(&vic, "100%25").await;
    assert_eq!(got.as_array().unwrap().len(), 1, "{got}");
    let (_, got) = search(&vic, "0_").await;
    assert_eq!(got, json!([]));

    assert_eq!(search(&vic, "x").await.0, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(search(&stranger, "token").await.0, StatusCode::FORBIDDEN);
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn editors_take_threads_out_of_the_archive(pool: PgPool) {
    let api = Api::new(pool.clone()).await;
    let (alice, alice_id) = person(&pool, "alice").await;
    let (vic, vic_id) = person(&pool, "vic").await;
    let p = project(&pool, &[(alice_id, "editor"), (vic_id, "viewer")]).await;
    let (_, body) = api
        .call(
            Method::POST,
            "/v1/threads",
            alice.clone(),
            Some(json!({ "project": p })),
        )
        .await;
    let id = body["thread"]["id"].as_str().unwrap().to_owned();
    let unarchive = format!("/v1/threads/{id}/unarchive");
    let archived = format!("/v1/threads?project={p}&archived_only=true");
    assert_eq!(
        api.call(Method::POST, &unarchive, alice.clone(), None)
            .await
            .0,
        StatusCode::CONFLICT
    );
    api.call(
        Method::POST,
        &format!("/v1/threads/{id}/archive"),
        alice.clone(),
        None,
    )
    .await;
    let (_, list) = api.call(Method::GET, &archived, alice.clone(), None).await;
    assert_eq!(list.as_array().unwrap().len(), 1);
    assert_eq!(
        api.call(Method::POST, &unarchive, vic, None).await.0,
        StatusCode::FORBIDDEN
    );
    let (status, got) = api
        .call(Method::POST, &unarchive, alice.clone(), None)
        .await;
    assert_eq!(status, StatusCode::OK, "{got}");
    assert_eq!(got["thread"]["status"], "idle");
    assert!(got["thread"]["archived_at"].is_null());
    assert_eq!(api.calls("unarchive").len(), 1);
    let (_, list) = api.call(Method::GET, &archived, alice, None).await;
    assert_eq!(list, json!([]));
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn editors_clear_a_threads_context_and_undo_it(pool: PgPool) {
    let api = Api::new(pool.clone()).await;
    let (alice, alice_id) = person(&pool, "alice").await;
    let (vic, vic_id) = person(&pool, "vic").await;
    let p = project(&pool, &[(alice_id, "editor"), (vic_id, "viewer")]).await;
    let (_, body) = api
        .call(
            Method::POST,
            "/v1/threads",
            alice.clone(),
            Some(json!({ "project": p, "title": "Long one", "message": "go" })),
        )
        .await;
    let id = body["thread"]["id"].as_str().unwrap().to_owned();
    let clear = format!("/v1/threads/{id}/clear");
    let undo = format!("/v1/threads/{id}/clear/undo");

    assert_eq!(
        api.call(Method::POST, &clear, vic.clone(), None).await.0,
        StatusCode::FORBIDDEN
    );
    let (status, cleared) = api.call(Method::POST, &clear, alice.clone(), None).await;
    assert_eq!(status, StatusCode::OK, "{cleared}");
    assert_eq!(cleared["clear_pending"], true);
    assert_eq!(cleared["thread"]["title"], "Long one");
    let (_, shown) = api
        .call(Method::GET, &format!("/v1/threads/{id}"), vic.clone(), None)
        .await;
    assert_eq!(shown["clear_pending"], true);

    assert_eq!(
        api.call(Method::POST, &undo, vic.clone(), None).await.0,
        StatusCode::FORBIDDEN
    );
    let (status, undone) = api.call(Method::POST, &undo, alice.clone(), None).await;
    assert_eq!(status, StatusCode::OK, "{undone}");
    assert_eq!(undone["clear_pending"], false);
    let (status, again) = api.call(Method::POST, &undo, alice.clone(), None).await;
    assert_eq!(status, StatusCode::CONFLICT, "{again}");
    assert_eq!(api.calls("clear").len(), 1);
    assert_eq!(api.calls("undo_clear").len(), 2);

    let audited: Vec<(String, String)> = sqlx::query_as(
        "select payload->>'action', payload->>'decision' from core.events where type = 'audit.request' \
         and payload->>'action' in ('clear_thread', 'undo_clear') order by id",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    let denied = |a: &str| (a.to_owned(), "deny".to_owned());
    let allowed = |a: &str| (a.to_owned(), "allow".to_owned());
    assert_eq!(
        audited,
        [
            denied("clear_thread"),
            allowed("clear_thread"),
            denied("undo_clear"),
            allowed("undo_clear"),
            allowed("undo_clear"),
        ]
    );
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn side_chats_are_listed_under_their_thread_and_deleted_with_it(pool: PgPool) {
    let api = Api::new(pool.clone()).await;
    let (alice, alice_id) = person(&pool, "alice").await;
    let (vic, vic_id) = person(&pool, "vic").await;
    let p = project(&pool, &[(alice_id, "editor"), (vic_id, "viewer")]).await;
    let (_, body) = api
        .call(
            Method::POST,
            "/v1/threads",
            alice.clone(),
            Some(json!({ "project": p, "title": "Refactor auth", "access": "full", "message": "go" })),
        )
        .await;
    let parent = body["thread"]["id"].as_str().unwrap().to_owned();
    let fork = format!("/v1/threads/{parent}/fork");
    let ask = json!({ "side_chat": true, "message": "What does the token cache do?\nIn short." });

    assert_eq!(
        api.call(Method::POST, &fork, vic.clone(), Some(ask.clone()))
            .await
            .0,
        StatusCode::FORBIDDEN
    );
    let (status, side) = api
        .call(Method::POST, &fork, alice.clone(), Some(ask))
        .await;
    assert_eq!(status, StatusCode::CREATED, "{side}");
    let t = &side["thread"]["thread"];
    let side_id = t["id"].as_str().unwrap().to_owned();
    assert_eq!(t["side_of"], json!(parent));
    assert_eq!(t["forked_from"], json!(parent));
    assert_eq!(t["access"], "full");
    assert_eq!(t["title"], "What does the token cache do?");
    // The sidecar picked the entry: the parent's latest stable point.
    assert!(api.calls("fork")[0]["at_entry"].is_null());
    assert_eq!(t["forked_at_entry"], 25);
    let sent = api.calls("submit");
    let asked = sent.last().unwrap();
    assert_eq!(asked["message"], "What does the token cache do?\nIn short.");
    assert_eq!(asked["mode"], "queue");
    assert_eq!(asked["request_id"], format!("fork:{side_id}"));

    // Listed under the thread, not in the project's list.
    let (_, list) = api
        .call(
            Method::GET,
            &format!("/v1/threads?project={p}"),
            vic.clone(),
            None,
        )
        .await;
    let ids: Vec<&str> = list
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, [parent.as_str()]);
    let (status, sides) = api
        .call(
            Method::GET,
            &format!("/v1/threads/{parent}/side-chats"),
            vic.clone(),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{sides}");
    assert_eq!(sides.as_array().unwrap().len(), 1);
    assert_eq!(sides[0]["id"], json!(side_id));

    // A side chat doesn't start its own, but can be forked as any thread is.
    let (status, nested) = api
        .call(
            Method::POST,
            &format!("/v1/threads/{side_id}/fork"),
            alice.clone(),
            Some(json!({ "side_chat": true })),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{nested}");
    let (_, plain) = api
        .call(
            Method::POST,
            &fork,
            alice.clone(),
            Some(json!({ "side_chat": true })),
        )
        .await;
    assert_eq!(plain["thread"]["thread"]["title"], "Side chat");

    let (status, deleted) = api
        .call(
            Method::DELETE,
            &format!("/v1/threads/{parent}"),
            alice.clone(),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{deleted}");
    assert_eq!(deleted["side_chats"].as_array().unwrap().len(), 2);
    assert!(
        deleted["side_chats"]
            .as_array()
            .unwrap()
            .contains(&json!(side_id))
    );
    assert_eq!(api.calls("delete").len(), 3);
    assert_eq!(
        api.call(
            Method::GET,
            &format!("/v1/threads/{side_id}"),
            alice.clone(),
            None
        )
        .await
        .0,
        StatusCode::NOT_FOUND
    );
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn a_threads_agent_starts_sub_agents_on_other_models_and_reads_their_answers(pool: PgPool) {
    let api = Api::new(pool.clone()).await;
    let (alice, alice_id) = person(&pool, "alice").await;
    let p = project(&pool, &[(alice_id, "editor")]).await;
    let new_thread = |title: &'static str| {
        let (api, alice) = (&api, alice.clone());
        async move {
            let body = json!({ "project": p, "title": title, "model": "claude-opus-4-6" });
            let (_, t) = api
                .call(Method::POST, "/v1/threads", alice, Some(body))
                .await;
            let id = t["thread"]["id"].as_str().unwrap().to_owned();
            let (_, minted) = api
                .call(
                    Method::POST,
                    &format!("/v1/threads/{id}/token"),
                    Who::Agents,
                    None,
                )
                .await;
            (id, Who::Token(minted["token"].as_str().unwrap().to_owned()))
        }
    };
    let (parent, token) = new_thread("parent").await;
    let (other, other_token) = new_thread("other").await;
    let subagents = format!("/v1/threads/{parent}/subagents");

    // The parent's agent starts one on another provider's model, from its tool call.
    let spawn = |key: &'static str| {
        let (api, token, path) = (&api, token.clone(), subagents.clone());
        async move {
            let mut req = Request::builder()
                .method(Method::POST)
                .uri(&path)
                .header("content-type", "application/json")
                .header("idempotency-key", key);
            if let Who::Token(t) = &token {
                req = req.header("authorization", format!("Bearer {t}"));
            }
            let body = json!({ "task": "Port the parser to Go\nand run its tests", "model": "gpt-5-codex", "machines": "none" });
            let res = api
                .app
                .clone()
                .oneshot(req.body(Body::from(body.to_string())).unwrap())
                .await
                .unwrap();
            let status = res.status();
            let bytes = res.into_body().collect().await.unwrap().to_bytes();
            (status, serde_json::from_slice::<Value>(&bytes).unwrap())
        }
    };
    let (status, started) = spawn("parent/7").await;
    assert_eq!(status, StatusCode::CREATED, "{started}");
    let child = started["thread"]["id"].as_str().unwrap().to_owned();
    assert_eq!(started["thread"]["spawned_by"], parent.as_str());
    assert_eq!(started["thread"]["model"], "gpt-5-codex");
    assert_eq!(started["thread"]["title"], "Port the parser to Go");
    assert_eq!(started["thread"]["acting_as"], alice_id.to_string());
    assert_eq!(started["status"], "running");
    let sent: Vec<_> = api
        .calls("submit")
        .into_iter()
        .filter(|b| b["request_id"] == format!("spawn:{child}"))
        .collect();
    assert_eq!(sent.len(), 1, "its task, as its first message");
    assert_eq!(
        sent[0]["message"],
        "Port the parser to Go\nand run its tests"
    );

    // The same call again starts no second one.
    let creates = api.calls("create").len();
    let (status, again) = spawn("parent/7").await;
    assert_eq!(
        (status, &again["thread"]["id"]),
        (StatusCode::OK, &json!(child))
    );
    assert_eq!(api.calls("create").len(), creates);

    // Listed under its parent, not among the project's threads.
    let (_, listed) = api
        .call(
            Method::GET,
            &format!("/v1/threads?project={p}"),
            alice.clone(),
            None,
        )
        .await;
    let ids: Vec<_> = listed
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["id"].as_str().unwrap().to_owned())
        .collect();
    assert!(ids.contains(&parent) && !ids.contains(&child), "{ids:?}");
    let (status, mine) = api.call(Method::GET, &subagents, token.clone(), None).await;
    assert_eq!(status, StatusCode::OK, "{mine}");
    assert_eq!(mine.as_array().unwrap().len(), 1);
    let (_, seen) = api.call(Method::GET, &subagents, alice.clone(), None).await;
    assert_eq!(seen.as_array().unwrap().len(), 1, "people see them too");

    // Another thread's agent can't reach them.
    assert_eq!(
        api.call(Method::GET, &subagents, other_token.clone(), None)
            .await
            .0,
        StatusCode::FORBIDDEN
    );
    let spawn_other = json!({ "task": "x" });
    assert_eq!(
        api.call(Method::POST, &subagents, other_token, Some(spawn_other))
            .await
            .0,
        StatusCode::FORBIDDEN
    );

    // It answers: done, with its answer.
    api.fake
        .lock()
        .unwrap()
        .answers
        .insert(child.parse().unwrap(), "Ported: 41 tests pass.".into());
    let one = format!("{subagents}/{child}");
    let (_, done) = api
        .call(
            Method::GET,
            &format!("{one}?wait_secs=5"),
            token.clone(),
            None,
        )
        .await;
    assert_eq!(
        (&done["status"], &done["answer"]),
        (&json!("done"), &json!("Ported: 41 tests pass."))
    );

    // A follow-up from the parent, then a cancel.
    let (status, _) = api
        .call(
            Method::POST,
            &format!("{one}/messages"),
            token.clone(),
            Some(json!({ "message": "now the lexer" })),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        api.calls("submit")
            .iter()
            .any(|b| b["message"] == "now the lexer" && b["sent_by"] == format!("thread:{parent}"))
    );
    api.fake
        .lock()
        .unwrap()
        .answers
        .remove(&child.parse().unwrap());
    let (status, cancelled) = api
        .call(Method::POST, &format!("{one}/cancel"), token.clone(), None)
        .await;
    assert_eq!(status, StatusCode::OK, "{cancelled}");
    assert_eq!(cancelled["status"], "cancelled");
    assert_eq!(api.calls("abort"), [json!(child)]);

    // One of its sub-agents' sub-agents waits on an approval: the parent's row says so.
    let (_, grandchild) = api
        .call(
            Method::POST,
            &format!("/v1/threads/{child}/subagents"),
            alice.clone(),
            Some(json!({ "task": "check the port", "machines": "none" })),
        )
        .await;
    let grandchild: Uuid = grandchild["thread"]["id"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    let session = Uuid::now_v7();
    sqlx::query("insert into pi.sessions (id) values ($1)")
        .bind(session)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query(
        "insert into pi.threads (thread_id, session_id, conversation_id, project_id, access, status, waiting_on) \
         values ($1, $2, 1, $3, 'full', 'waiting', 'approval')",
    )
    .bind(grandchild)
    .bind(session)
    .bind(p)
    .execute(&pool)
    .await
    .unwrap();
    let (_, listed) = api
        .call(
            Method::GET,
            &format!("/v1/threads?project={p}"),
            alice.clone(),
            None,
        )
        .await;
    let row = |id: &str| {
        listed
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["id"] == id)
            .cloned()
            .unwrap()
    };
    assert_eq!(row(&parent)["subagent_waiting_on"], "approval");
    assert_eq!(row(&other)["subagent_waiting_on"], Value::Null);

    // The project's notes: off for its agents until a person turns them on.
    let notes = format!("/v1/projects/{p}/notes");
    assert_eq!(
        api.call(Method::GET, &notes, token.clone(), None).await.0,
        StatusCode::FORBIDDEN
    );
    let (status, _) = api
        .call(
            Method::PATCH,
            &notes,
            alice.clone(),
            Some(json!({ "agent_access": true })),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let (status, read) = api.call(Method::GET, &notes, token.clone(), None).await;
    assert_eq!(
        (status, &read["agent_access"]),
        (StatusCode::OK, &json!(true)),
        "{read}"
    );
    assert_eq!(
        api.call(
            Method::PATCH,
            &notes,
            token.clone(),
            Some(json!({ "agent_access": false }))
        )
        .await
        .0,
        StatusCode::FORBIDDEN,
        "only people decide"
    );

    // Nothing to do, or too deep: refused.
    let empty = json!({ "task": "  " });
    assert_eq!(
        api.call(Method::POST, &subagents, token.clone(), Some(empty))
            .await
            .0,
        StatusCode::BAD_REQUEST
    );
    let mut chain = parent.clone();
    // A sub-agent's sub-agent's sub-agent, and no deeper.
    for depth in 1..=4 {
        let (_, t) = api
            .call(
                Method::POST,
                &format!("/v1/threads/{chain}/subagents"),
                alice.clone(),
                Some(json!({ "task": "deeper", "machines": "none" })),
            )
            .await;
        if depth < 4 {
            chain = t["thread"]["id"].as_str().unwrap().to_owned();
        } else {
            assert!(
                t["detail"].as_str().unwrap().contains("at most 3 deep"),
                "{t}"
            );
        }
    }
}

async fn limited_thread(pool: &PgPool, api: &Api, who: Who, project: Uuid) -> (Uuid, String, Uuid) {
    let (_, created) = api
        .call(
            Method::POST,
            "/v1/threads",
            who,
            Some(json!({"project": project, "model": "test-model"})),
        )
        .await;
    let id = created["thread"]["id"].as_str().unwrap();
    placed(pool, id, project, &[(11, said("user", "fix login"))]).await;
    sqlx::query(
        "update pi.threads set model = 'test-model', status = 'failed' where thread_id = $1::uuid",
    )
    .bind(id)
    .execute(pool)
    .await
    .unwrap();
    let thread: Uuid = id.parse().unwrap();
    anastro_db::limit_recovery::record(
        api.state.db.as_ref().unwrap(),
        thread,
        Uuid::now_v7(),
        "test-model",
        time::OffsetDateTime::now_utc() + time::Duration::hours(1),
        anastro_db::limit_recovery::Context {
            conversation: 1,
            input: Some(11),
        },
    )
    .await
    .unwrap();
    let recovery: Uuid =
        sqlx::query_scalar("select id from threads.limit_recovery where thread_id = $1")
            .bind(thread)
            .fetch_one(pool)
            .await
            .unwrap();
    (thread, format!("/v1/threads/{id}/limit-recovery"), recovery)
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn usage_limit_recovery_is_authorized_bound_to_a_failure_and_persistent(pool: PgPool) {
    let api = Api::new(pool.clone()).await;
    let (alice, a) = person(&pool, "alice").await;
    let (viewer, v) = person(&pool, "viewer").await;
    let project = project(&pool, &[(a, "editor"), (v, "viewer")]).await;
    let (id, path, recovery) = limited_thread(&pool, &api, alice.clone(), project).await;
    let arm = json!({"id": recovery, "auto_resume": true, "snooze": true});
    assert_eq!(
        api.call(Method::PATCH, &path, viewer, Some(arm.clone()))
            .await
            .0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        api.call(
            Method::PATCH,
            &path,
            alice.clone(),
            Some(json!({"id": Uuid::now_v7(), "auto_resume": true}))
        )
        .await
        .0,
        StatusCode::CONFLICT
    );
    let (status, body) = api
        .call(Method::PATCH, &path, alice.clone(), Some(arm))
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["usage_limit"]["auto_resume"], true);
    assert_eq!(body["snoozed_until"], body["usage_limit"]["reset_at"]);
    // A new apid sees the saved timer. Nothing dispatches before reset.
    let restarted = Api::new(pool.clone()).await;
    anastro_api::cluster::limit_recovery::deliver_due(&restarted.state)
        .await
        .unwrap();
    assert!(restarted.calls("retry").is_empty());
    sqlx::query("update threads.limit_recovery set reset_at = now() - interval '1 second' where thread_id = $1")
        .bind(id).execute(&pool).await.unwrap();
    // A person's later snooze holds auto-resume past reset.
    anastro_api::cluster::limit_recovery::deliver_due(&restarted.state)
        .await
        .unwrap();
    assert!(restarted.calls("retry").is_empty());
    sqlx::query("update threads.thread_user_state set snoozed_until = null where thread_id = $1")
        .bind(id)
        .execute(&pool)
        .await
        .unwrap();
    anastro_api::cluster::limit_recovery::deliver_due(&restarted.state)
        .await
        .unwrap();
    let calls = restarted.calls("retry");
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0]["request_id"], format!("limit-resume:{recovery}"));
    assert_eq!(calls[0]["expected_entry"], 11);
    assert_eq!(calls[0]["expected_conversation"], 1);
    anastro_api::cluster::limit_recovery::deliver_due(&restarted.state)
        .await
        .unwrap();
    assert_eq!(restarted.calls("retry").len(), 1);
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn usage_limit_recovery_cancels_on_new_work_settle_and_clear(pool: PgPool) {
    let api = Api::new(pool.clone()).await;
    let (alice, a) = person(&pool, "alice").await;
    let project = project(&pool, &[(a, "editor")]).await;
    for action in [
        "new entry",
        "rollback",
        "settle",
        "clear",
        "archive",
        "model switch",
    ] {
        let (id, path, recovery) = limited_thread(&pool, &api, alice.clone(), project).await;
        let (status, body) = api
            .call(
                Method::PATCH,
                &path,
                alice.clone(),
                Some(json!({"id": recovery, "auto_resume": true})),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        match action {
            "new entry" => add_entry(&pool, &id.to_string(), 12, said("user", "new work")).await,
            "rollback" => {
                sqlx::query("update pi.threads set conversation_id = 2 where thread_id = $1")
                    .bind(id)
                    .execute(&pool)
                    .await
                    .unwrap();
            }
            "settle" => {
                sqlx::query("insert into threads.thread_user_state (user_id, thread_id, settled_at) values ($1, $2, now())").bind(a).bind(id).execute(&pool).await.unwrap();
            }
            "clear" => {
                sqlx::query("update pi.threads set clear_pending = true where thread_id = $1")
                    .bind(id)
                    .execute(&pool)
                    .await
                    .unwrap();
            }
            "archive" => {
                sqlx::query("update threads.threads set archived_at = now() where id = $1")
                    .bind(id)
                    .execute(&pool)
                    .await
                    .unwrap();
            }
            _ => {
                sqlx::query("update pi.threads set model = 'new-model' where thread_id = $1")
                    .bind(id)
                    .execute(&pool)
                    .await
                    .unwrap();
            }
        }
        sqlx::query("update threads.limit_recovery set reset_at = now() - interval '1 second' where thread_id = $1").bind(id).execute(&pool).await.unwrap();
        anastro_api::cluster::limit_recovery::deliver_due(&api.state)
            .await
            .unwrap();
        assert!(api.calls("retry").is_empty(), "{action} revived old work");
    }
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn control_plane_requests_handoffs_for_changes_and_queued_selections(pool: PgPool) {
    let api = Api::new(pool.clone()).await;
    let (alice, a) = person(&pool, "alice").await;
    let project = project(&pool, &[(a, "editor")]).await;
    let (id, _, _) = limited_thread(&pool, &api, alice.clone(), project).await;
    let path = format!("/v1/threads/{id}/messages");
    let (status, body) = api
        .call(
            Method::POST,
            &path,
            alice.clone(),
            Some(json!({"message": "continue", "model": "other-model"})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(api.calls("submit").last().unwrap()["handoff"], true);
    let (status, body) = api
        .call(Method::POST, &path, alice, Some(json!({"message": "next"})))
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(api.calls("submit").last().unwrap()["handoff"], true);
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn late_usage_limit_failures_cannot_pause_new_work_or_a_rollback(pool: PgPool) {
    let api = Api::new(pool.clone()).await;
    let (alice, a) = person(&pool, "alice").await;
    let project = project(&pool, &[(a, "editor")]).await;
    let db = api.state.db.as_ref().unwrap();
    for rollback in [false, true] {
        let (id, _, _) = limited_thread(&pool, &api, alice.clone(), project).await;
        let source = anastro_db::limit_recovery::context(db, id)
            .await
            .unwrap()
            .unwrap();
        anastro_db::limit_recovery::cancel(db, id).await.unwrap();
        if rollback {
            sqlx::query("update pi.threads set conversation_id = 2 where thread_id = $1")
                .bind(id)
                .execute(&pool)
                .await
                .unwrap();
        } else {
            add_entry(&pool, &id.to_string(), 12, said("user", "a new task")).await;
        }
        anastro_db::limit_recovery::record(
            db,
            id,
            Uuid::now_v7(),
            "test-model",
            time::OffsetDateTime::now_utc() + time::Duration::hours(1),
            source,
        )
        .await
        .unwrap();
        let exists: bool = sqlx::query_scalar(
            "select exists (select 1 from threads.limit_recovery where thread_id = $1)",
        )
        .bind(id)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert!(!exists, "a late failure created a pause for new work");
    }
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn a_queued_model_is_reported_only_after_its_turn_starts(pool: PgPool) {
    let api = Api::new(pool.clone()).await;
    let (alice, a) = person(&pool, "alice").await;
    let project = project(&pool, &[(a, "editor")]).await;
    let (id, _, _) = limited_thread(&pool, &api, alice.clone(), project).await;
    sqlx::query("update pi.threads set status = 'running' where thread_id = $1")
        .bind(id)
        .execute(&pool)
        .await
        .unwrap();
    let (status, body) = api
        .call(
            Method::POST,
            &format!("/v1/threads/{id}/messages"),
            alice,
            Some(json!({"message": "next task", "model": "queued-model"})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let db = api.state.db.as_ref().unwrap();
    assert_eq!(
        anastro_db::threads::get(db, id)
            .await
            .unwrap()
            .unwrap()
            .model
            .as_deref(),
        Some("test-model")
    );
    sqlx::query("update pi.threads set model = 'queued-model' where thread_id = $1")
        .bind(id)
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(
        anastro_db::threads::get(db, id)
            .await
            .unwrap()
            .unwrap()
            .model
            .as_deref(),
        Some("queued-model")
    );
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn workstation_conflict_preserves_the_thread_log_for_retry(pool: PgPool) {
    let api = Api::new(pool.clone()).await;
    let (alice, user) = person(&pool, "alice").await;
    let project = project(&pool, &[(user, "editor")]).await;
    let (_, thread) = api
        .call(
            Method::POST,
            "/v1/threads",
            alice.clone(),
            Some(json!({"project":project,"title":"Recovery"})),
        )
        .await;
    let thread: Uuid = thread["thread"]["id"].as_str().unwrap().parse().unwrap();
    let (_, machine) = api
        .call(
            Method::POST,
            "/v1/machines",
            alice.clone(),
            Some(json!({"project":project,"thread":thread,"name":"workstation"})),
        )
        .await;
    let machine: Uuid = machine["id"].as_str().unwrap().parse().unwrap();
    let org: Uuid = sqlx::query_scalar("select org_id from auth.projects where id=$1")
        .bind(project)
        .fetch_one(&pool)
        .await
        .unwrap();
    let mut conn = pool.acquire().await.unwrap();
    let workspace = dwfs_control::catalog::create_workspace(&mut conn, org, "reserved")
        .await
        .unwrap();
    sqlx::query("update machines.machines set workspace_id=$2,branch_id=$3,desired_state='stopped',state='stopped' where id=$1")
        .bind(machine).bind(workspace.workspace).bind(workspace.branch).execute(&mut *conn).await.unwrap();
    sqlx::query("insert into dwfs.workstation_mounts(machine_id,id,branch_id,user_id,runner,expires_at) values($1,$2,$3,$4,'workstation',now()+interval '90 seconds')")
        .bind(machine).bind(Uuid::new_v4()).bind(workspace.branch).bind(user).execute(&mut *conn).await.unwrap();
    let path = format!("/v1/threads/{thread}?destroy_machines=true");
    let (status, problem) = api.call(Method::DELETE, &path, alice.clone(), None).await;
    assert_eq!(status, StatusCode::CONFLICT, "{problem}");
    assert!(
        api.calls("delete").is_empty(),
        "a refused destroy must preserve the sidecar log"
    );
    assert_eq!(api.calls("abort"), [json!(thread)]);
    assert_eq!(
        api.call(
            Method::GET,
            &format!("/v1/threads/{thread}"),
            alice.clone(),
            None
        )
        .await
        .0,
        StatusCode::OK
    );
    sqlx::query(
        "update dwfs.workstation_mounts set expires_at=now(),closed_at=now() where machine_id=$1",
    )
    .bind(machine)
    .execute(&mut *conn)
    .await
    .unwrap();
    let (status, deleted) = api.call(Method::DELETE, &path, alice, None).await;
    assert_eq!(status, StatusCode::OK, "{deleted}");
    assert_eq!(deleted["destroyed"], json!([machine]));
    assert_eq!(api.calls("delete"), [json!(thread)]);
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn org_shredding_requires_its_owner_and_the_exact_confirmation(pool: PgPool) {
    let api = Api::new(pool.clone()).await;
    let (owner, user) = person(&pool, "owner").await;
    let project = project(&pool, &[(user, "owner")]).await;
    let org: Uuid = sqlx::query_scalar("select org_id from auth.projects where id=$1")
        .bind(project)
        .fetch_one(&pool)
        .await
        .unwrap();
    let path = format!("/v1/fs/orgs/{org}/shred");
    let confirmed = json!({"confirmation":format!("shred {org}")});
    // Project owners cannot destroy their org's other projects.
    assert_eq!(
        api.call(Method::POST, &path, owner.clone(), Some(confirmed.clone()))
            .await
            .0,
        StatusCode::FORBIDDEN
    );
    sqlx::query("insert into auth.org_members(org_id,user_id,role) values($1,$2,'admin')")
        .bind(org)
        .bind(user)
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(
        api.call(Method::POST, &path, owner.clone(), Some(confirmed))
            .await
            .0,
        StatusCode::FORBIDDEN
    );
    sqlx::query("update auth.org_members set role='owner' where org_id=$1 and user_id=$2")
        .bind(org)
        .bind(user)
        .execute(&pool)
        .await
        .unwrap();
    for confirmation in ["yes".to_owned(), format!("shred {}", Uuid::new_v4())] {
        assert_eq!(
            api.call(
                Method::POST,
                &path,
                owner.clone(),
                Some(json!({"confirmation":confirmation}))
            )
            .await
            .0,
            StatusCode::BAD_REQUEST
        );
    }
    // All refusals happen before calling keyd; no live org keys are touched.
    assert_eq!(
        sqlx::query_scalar::<_, i64>("select count(*) from keyd.org_keks where org_id=$1")
            .bind(org)
            .fetch_one(&pool)
            .await
            .unwrap(),
        0
    );
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn api_keys_cannot_manage_human_pins_or_workstation_mounts(pool: PgPool) {
    let api = Api::new(pool.clone()).await;
    let (owner, user) = person(&pool, "owner").await;
    let project = project(&pool, &[(user, "owner")]).await;
    let (status, machine) = api
        .call(
            Method::POST,
            "/v1/machines",
            owner.clone(),
            Some(json!({"project":project,"name":"human-storage"})),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{machine}");
    let machine = machine["id"].as_str().unwrap();
    let key = SecretKey::generate().public();
    let (status, made) = api
        .call(
            Method::POST,
            "/v1/auth/keys",
            owner,
            Some(json!({"name":"storage-test","ttl_seconds":3600,"endpoint_id":key.to_string()})),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{made}");
    let who = Who::Peer(key);
    for (method, suffix, body) in [
        (Method::GET, "pins".to_owned(), None),
        (Method::PUT, "pins/test".to_owned(), Some(json!({}))),
        (Method::DELETE, "pins/test".to_owned(), None),
        (
            Method::POST,
            "mount".to_owned(),
            Some(json!({"snapshot":"test"})),
        ),
        (
            Method::PUT,
            "mount/writable".to_owned(),
            Some(json!({"confirmation":format!("take over {machine}")})),
        ),
        (Method::DELETE, "mount/writable".to_owned(), None),
    ] {
        let (status, response) = api
            .call(
                method.clone(),
                &format!("/v1/machines/{machine}/{suffix}"),
                who.clone(),
                body,
            )
            .await;
        assert_eq!(
            status,
            StatusCode::FORBIDDEN,
            "{method} {suffix}: {response}"
        );
    }
}
