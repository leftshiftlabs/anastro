//! Board tools for agents (docs/board-automation.md §3, §4) on real Postgres
//! (`just test`), against a fake agents sidecar: a thread's agent reads and
//! changes its project's boards with its token, as its person, never
//! another project's; steers no thread of its own family; is held to an
//! hourly limit; and says when its step is done or blocked.

use std::sync::{Arc, Mutex};

use anastro_api::cluster::boards::advance_done;
use anastro_api::cluster::threads::Agents;
use anastro_api::{AppState, ServeOptions, app};
use anastro_api_types::threads::ThreadAccess;
use anastro_db::PgPool;
use anastro_iroh_transport::{Peer, SecretKey};
use axum::body::Body;
use axum::extract::{Path, State};
use axum::http::{Method, Request, StatusCode};
use axum::routing::{get, post};
use axum::{Json, Router};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tower::ServiceExt;
use uuid::Uuid;

type Calls = Arc<Mutex<Vec<(String, Value)>>>;

fn idle(id: Uuid) -> Value {
    json!({
        "thread_id": id,
        "session_id": "00000000-0000-7000-8000-00000000000a",
        "conversation_id": 1,
        "status": "idle",
        "pending_approvals": [],
        "pending_questions": [],
        "branches": [],
        "queued": [],
        "clear_pending": false,
    })
}

async fn sidecar(calls: Calls) -> String {
    let app = Router::new()
        .route(
            "/threads",
            post(|State(c): State<Calls>, Json(b): Json<Value>| async move {
                let id: Uuid = b["thread_id"].as_str().unwrap().parse().unwrap();
                c.lock().unwrap().push(("create".into(), b));
                Json(idle(id))
            }),
        )
        .route(
            "/threads/{id}",
            get(|Path(id): Path<Uuid>| async move { Json(idle(id)) }),
        )
        .route(
            "/threads/{id}/submit",
            post(
                |State(c): State<Calls>, Path(id): Path<Uuid>, Json(mut b): Json<Value>| async move {
                    b["thread"] = json!(id);
                    c.lock().unwrap().push(("submit".into(), b));
                    Json(json!({ "submission_id": 7 }))
                },
            ),
        )
        .route(
            "/threads/{id}/abort",
            post(|State(c): State<Calls>, Path(id): Path<Uuid>| async move {
                c.lock().unwrap().push(("abort".into(), json!(id)));
                Json(idle(id))
            }),
        )
        .route(
            "/threads/{id}/entries",
            get(|| async {
                let user = |t: &str| json!({"conversation_id": 1, "entry": {"kind": "pi.user", "model": [{"role": "user", "content": t}]}});
                let said = |t: &str| json!({"conversation_id": 1, "entry": {"kind": "pi.assistant", "model": [{"role": "assistant", "content": [
                    {"type": "text", "text": t}, {"type": "toolCall", "name": "bash", "arguments": {}}]}]}});
                let tool = json!({"conversation_id": 1, "entry": {"kind": "pi.tool-result", "model": [{"role": "toolResult", "toolName": "bash", "content": [{"type": "text", "text": "ok"}]}]}});
                Json(json!({ "entries": [user("Fix the test."), said("Looking."), tool, said("Fixed: the clock was wrong.")] }))
            }),
        )
        .with_state(calls);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await });
    format!("http://{addr}")
}

/// Who calls: a person's device, or a thread with its token.
enum Who<'a> {
    Person(&'a Peer),
    Thread(&'a str),
}

struct Api {
    app: Router,
    calls: Calls,
    state: AppState,
    pool: PgPool,
}

impl Api {
    async fn new(pool: PgPool) -> Self {
        let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
        let calls = Calls::default();
        let url = sidecar(calls.clone()).await;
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
            calls,
            state,
            pool,
        }
    }

    async fn call(
        &self,
        method: Method,
        path: &str,
        who: Who<'_>,
        body: Option<Value>,
    ) -> (StatusCode, Value) {
        let mut req = Request::builder().method(method).uri(path);
        if body.is_some() {
            req = req.header("content-type", "application/json");
        }
        if let Who::Thread(token) = who {
            req = req.header("authorization", format!("Bearer {token}"));
        }
        let mut req = req
            .body(body.map_or(Body::empty(), |b| Body::from(b.to_string())))
            .unwrap();
        if let Who::Person(p) = who {
            req.extensions_mut().insert(Peer(p.0));
        }
        let res = self.app.clone().oneshot(req).await.unwrap();
        let status = res.status();
        let bytes = res.into_body().collect().await.unwrap().to_bytes();
        (status, serde_json::from_slice(&bytes).unwrap_or_default())
    }

    async fn ok(&self, method: Method, path: &str, who: Who<'_>, body: Option<Value>) -> Value {
        let (status, body) = self.call(method, path, who, body).await;
        assert!(status.is_success(), "{status}: {body}");
        body
    }

    fn calls(&self, op: &str) -> Vec<Value> {
        self.calls
            .lock()
            .unwrap()
            .iter()
            .filter(|(o, _)| o == op)
            .map(|(_, b)| b.clone())
            .collect()
    }

    /// A thread in the project, as `by`, and its token.
    async fn thread(&self, project: Uuid, by: Uuid, spawned_by: Option<Uuid>) -> (Uuid, String) {
        let id = Uuid::now_v7();
        sqlx::query(
            "insert into threads.threads (id, project_id, title, acting_as, created_by, access, spawned_by) \
             values ($1, $2, 'Planner', $3, $3, 'supervised', $4)",
        )
        .bind(id)
        .bind(project)
        .bind(by)
        .bind(spawned_by)
        .execute(&self.pool)
        .await
        .unwrap();
        let db: anastro_db::Db = self.pool.clone().into();
        let (token, _) = anastro_db::threads::mint_token(&db, id)
            .await
            .unwrap()
            .unwrap();
        (id, token)
    }

    async fn run(&self, thread: &str, status: &str) {
        let known: Option<(Uuid,)> =
            sqlx::query_as("select thread_id from pi.threads where thread_id = $1::uuid")
                .bind(thread)
                .fetch_optional(&self.pool)
                .await
                .unwrap();
        if known.is_none() {
            let session = Uuid::now_v7();
            sqlx::query("insert into pi.sessions (id) values ($1)")
                .bind(session)
                .execute(&self.pool)
                .await
                .unwrap();
            sqlx::query(
                "insert into pi.threads (thread_id, session_id, conversation_id, project_id, access) \
                 select $1::uuid, $2, 1, project_id, 'supervised' from threads.threads where id = $1::uuid",
            )
            .bind(thread)
            .bind(session)
            .execute(&self.pool)
            .await
            .unwrap();
        }
        sqlx::query(
            "update pi.threads set status = $2, updated_at = now() where thread_id = $1::uuid",
        )
        .bind(thread)
        .bind(status)
        .execute(&self.pool)
        .await
        .unwrap();
    }
}

async fn person(pool: &PgPool, name: &str) -> (Peer, Uuid) {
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
    (Peer(key), id)
}

async fn project(pool: &PgPool, members: &[(Uuid, &str)], boards: bool) -> Uuid {
    let (org, project) = (Uuid::now_v7(), Uuid::now_v7());
    sqlx::query("insert into auth.orgs (id, name) values ($1, $2)")
        .bind(org)
        .bind(format!("org-{org}"))
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("insert into auth.projects (id, org_id, name, boards) values ($1, $2, 'api', $3)")
        .bind(project)
        .bind(org)
        .bind(boards)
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

fn card<'a>(board: &'a Value, title: &str) -> &'a Value {
    board["cards"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["title"] == title)
        .unwrap_or_else(|| panic!("no card {title}: {board}"))
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn an_agent_runs_its_projects_boards_as_its_person(pool: PgPool) {
    let api = Api::new(pool.clone()).await;
    let (alice, alice_id) = person(&pool, "alice").await;
    let p = project(&pool, &[(alice_id, "editor")], true).await;
    let other = project(&pool, &[(alice_id, "editor")], true).await;
    let board = api
        .ok(
            Method::POST,
            &format!("/v1/projects/{p}/boards"),
            Who::Person(&alice),
            Some(json!({"name": "Release"})),
        )
        .await;
    let board_id = board["board"]["id"].as_str().unwrap().to_owned();
    api.ok(
        Method::POST,
        &format!("/v1/projects/{other}/boards"),
        Who::Person(&alice),
        Some(json!({"name": "Secret"})),
    )
    .await;
    let (me, token) = api.thread(p, alice_id, None).await;
    let tools = format!("/v1/threads/{me}/board");

    // Its project's boards only.
    let list = api.ok(Method::GET, &tools, Who::Thread(&token), None).await;
    let names: Vec<&str> = list["boards"]
        .as_array()
        .unwrap()
        .iter()
        .map(|b| b["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["Release"]);
    assert_eq!(list["cards"], json!([]));
    assert_eq!(
        api.call(
            Method::GET,
            &format!("{tools}/boards/Secret"),
            Who::Thread(&token),
            None
        )
        .await
        .0,
        StatusCode::NOT_FOUND
    );
    // Another thread's tools aren't this token's.
    let (theirs, _) = api.thread(p, alice_id, None).await;
    assert_eq!(
        api.call(
            Method::GET,
            &format!("/v1/threads/{theirs}/board"),
            Who::Thread(&token),
            None
        )
        .await
        .0,
        StatusCode::FORBIDDEN
    );
    // Nor are they a person's.
    assert_eq!(
        api.call(Method::GET, &tools, Who::Person(&alice), None)
            .await
            .0,
        StatusCode::FORBIDDEN
    );

    // Files drafts, by board and column name, as its person.
    let added = api
        .ok(
            Method::POST,
            &format!("{tools}/cards"),
            Who::Thread(&token),
            Some(json!({"board": "release", "title": "Write the docs", "description": "For 1.4.", "column": "in progress"})),
        )
        .await;
    assert!(added["card"].get("thread").is_none());
    let key = added["card"]["id"].as_str().unwrap().to_owned();
    let (moved_by,): (Option<Uuid>,) =
        sqlx::query_as("select moved_by from boards.cards where id = $1::uuid")
            .bind(&key)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(moved_by, Some(alice_id));
    let shown = api
        .ok(
            Method::GET,
            &format!("{tools}/boards/{board_id}?column=In%20progress"),
            Who::Thread(&token),
            None,
        )
        .await;
    assert_eq!(shown["cards"].as_array().unwrap().len(), 1);

    // By the end of its ID, as `anastroctl board show` prints it; edits it.
    let tail = &key[key.len() - 8..];
    let edited = api
        .ok(
            Method::PATCH,
            &format!("{tools}/cards/{tail}"),
            Who::Thread(&token),
            Some(json!({"title": "Write the 1.4 docs"})),
        )
        .await;
    assert_eq!(edited["title"], "Write the 1.4 docs");
    assert_eq!(
        api.call(
            Method::PATCH,
            &format!("{tools}/cards/{tail}"),
            Who::Thread(&token),
            Some(json!({}))
        )
        .await
        .0,
        StatusCode::BAD_REQUEST
    );

    // Moves it, and starts it.
    let moved = api
        .ok(
            Method::POST,
            &format!("{tools}/cards/{key}/move"),
            Who::Thread(&token),
            Some(json!({"column": "Review"})),
        )
        .await;
    let review = board["board"]["columns"][2]["id"].clone();
    assert_eq!(moved["card"]["column"], review);
    let (status, body) = api
        .call(
            Method::POST,
            &format!("{tools}/cards/{key}/move"),
            Who::Thread(&token),
            Some(json!({"column": "Shipping"})),
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert!(
        body["detail"]
            .as_str()
            .unwrap()
            .contains("Backlog, In progress, Review, Done"),
        "{body}"
    );
    let started = api
        .ok(
            Method::POST,
            &format!("{tools}/cards/{key}/start"),
            Who::Thread(&token),
            None,
        )
        .await;
    let thread = started["card"]["thread"]["id"].as_str().unwrap().to_owned();
    assert_eq!(api.calls("create").len(), 1);
    let (created_by,): (Uuid,) =
        sqlx::query_as("select created_by from threads.threads where id = $1::uuid")
            .bind(&thread)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(created_by, alice_id);

    // Messages and stops it; reads what it said.
    api.ok(
        Method::POST,
        &format!("{tools}/cards/{key}/message"),
        Who::Thread(&token),
        Some(json!({"message": "Add the changelog too."})),
    )
    .await;
    let sent = api.calls("submit");
    assert_eq!(sent.last().unwrap()["thread"], json!(thread));
    assert_eq!(sent.last().unwrap()["message"], "Add the changelog too.");
    assert_eq!(sent.last().unwrap()["sent_by"], format!("thread:{me}"));
    assert_eq!(sent.last().unwrap()["mode"], "queue");
    api.ok(
        Method::POST,
        &format!("{tools}/cards/{key}/stop"),
        Who::Thread(&token),
        None,
    )
    .await;
    assert_eq!(api.calls("abort"), [json!(thread)]);
    let read = api
        .ok(
            Method::GET,
            &format!("{tools}/cards/{key}/read?last=2"),
            Who::Thread(&token),
            None,
        )
        .await;
    assert_eq!(read["answer"], "Fixed: the clock was wrong.");
    assert_eq!(
        read["messages"],
        json!([{"role": "assistant", "text": "Looking."}, {"role": "assistant", "text": "Fixed: the clock was wrong."}])
    );

    // A column with a step takes a card only to start it.
    let piped = api
        .ok(
            Method::POST,
            &format!("/v1/projects/{p}/boards"),
            Who::Person(&alice),
            Some(json!({"name": "Pipe", "template": "pipeline"})),
        )
        .await;
    assert!(piped["board"]["columns"][1]["step"].is_object());
    let (status, body) = api
        .call(
            Method::POST,
            &format!("{tools}/cards"),
            Who::Thread(&token),
            Some(json!({"board": "Pipe", "title": "Plan it", "column": "Plan"})),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    let planned = api
        .ok(
            Method::POST,
            &format!("{tools}/cards"),
            Who::Thread(&token),
            Some(json!({"board": "Pipe", "title": "Plan it", "column": "Plan", "start": true})),
        )
        .await;
    assert_eq!(planned["card"]["step"], "running");
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn agents_dont_steer_their_own_family(pool: PgPool) {
    let api = Api::new(pool.clone()).await;
    let (alice, alice_id) = person(&pool, "alice").await;
    let p = project(&pool, &[(alice_id, "editor")], true).await;
    api.ok(
        Method::POST,
        &format!("/v1/projects/{p}/boards"),
        Who::Person(&alice),
        Some(json!({"name": "Release"})),
    )
    .await;
    // A top-level thread on a card; its sub-agent, and theirs.
    let (parent, parents) = api.thread(p, alice_id, None).await;
    let (me, token) = api.thread(p, alice_id, Some(parent)).await;
    let (child, _) = api.thread(p, alice_id, Some(me)).await;
    let board = format!("/v1/projects/{p}/boards/Release/cards");
    let on = api
        .ok(
            Method::POST,
            &board,
            Who::Person(&alice),
            Some(json!({"thread": parent})),
        )
        .await;
    let parent_card = on["card"]["id"].as_str().unwrap().to_owned();
    // A sub-agent is never a card.
    for t in [me, child] {
        assert_eq!(
            api.call(
                Method::POST,
                &board,
                Who::Person(&alice),
                Some(json!({"thread": t}))
            )
            .await
            .0,
            StatusCode::NOT_FOUND
        );
    }
    // Neither the sub-agent nor the parent itself steers the parent's card.
    for (thread, token) in [(me, &token), (parent, &parents)] {
        for op in ["message", "stop"] {
            let (status, body) = api
                .call(
                    Method::POST,
                    &format!("/v1/threads/{thread}/board/cards/{parent_card}/{op}"),
                    Who::Thread(token),
                    Some(json!({"message": "Hi."})),
                )
                .await;
            assert_eq!(status, StatusCode::CONFLICT, "{op} from {thread}: {body}");
        }
    }
    assert!(api.calls("submit").is_empty() && api.calls("abort").is_empty());
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn writes_are_limited_per_thread_and_off_with_boards(pool: PgPool) {
    let api = Api::new(pool.clone()).await;
    let (alice, alice_id) = person(&pool, "alice").await;
    let p = project(&pool, &[(alice_id, "editor")], true).await;
    api.ok(
        Method::POST,
        &format!("/v1/projects/{p}/boards"),
        Who::Person(&alice),
        Some(json!({"name": "Release"})),
    )
    .await;
    let (me, token) = api.thread(p, alice_id, None).await;
    sqlx::query(
        "insert into boards.agent_writes (thread_id) select $1 from generate_series(1, 99)",
    )
    .bind(me)
    .execute(&pool)
    .await
    .unwrap();
    let add = format!("/v1/threads/{me}/board/cards");
    let body = json!({"board": "Release", "title": "One more"});
    assert_eq!(
        api.call(Method::POST, &add, Who::Thread(&token), Some(body.clone()))
            .await
            .0,
        StatusCode::CREATED
    );
    let (status, problem) = api
        .call(Method::POST, &add, Who::Thread(&token), Some(body.clone()))
        .await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS, "{problem}");
    // An hour on, it may again.
    sqlx::query("update boards.agent_writes set at = now() - interval '61 minutes'")
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(
        api.call(Method::POST, &add, Who::Thread(&token), Some(body))
            .await
            .0,
        StatusCode::CREATED
    );

    sqlx::query("update auth.projects set boards = false where id = $1")
        .bind(p)
        .execute(&pool)
        .await
        .unwrap();
    let (status, problem) = api
        .call(
            Method::GET,
            &format!("/v1/threads/{me}/board"),
            Who::Thread(&token),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(problem["type"], "urn:anastro:problem:boards-off");
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn step_done_moves_a_card_on_and_blocked_holds_it(pool: PgPool) {
    let api = Api::new(pool.clone()).await;
    let (alice, alice_id) = person(&pool, "alice").await;
    let p = project(&pool, &[(alice_id, "editor")], true).await;
    let made = api
        .ok(
            Method::POST,
            &format!("/v1/projects/{p}/boards"),
            Who::Person(&alice),
            Some(json!({"name": "Pipe", "template": "pipeline"})),
        )
        .await;
    let plan = made["board"]["columns"][1]["id"].clone();
    let build = made["board"]["columns"][2]["id"].clone();
    let cards = format!("/v1/projects/{p}/boards/Pipe/cards");
    let one = api
        .ok(
            Method::POST,
            &cards,
            Who::Person(&alice),
            Some(json!({"title": "Dark mode", "column": plan})),
        )
        .await;
    let two = api
        .ok(
            Method::POST,
            &cards,
            Who::Person(&alice),
            Some(json!({"title": "Flaky test", "column": plan})),
        )
        .await;
    let t1 = one["card"]["thread"]["id"].as_str().unwrap().to_owned();
    let t2 = two["card"]["thread"]["id"].as_str().unwrap().to_owned();
    api.run(&t1, "running").await;
    api.run(&t2, "running").await;
    let db: anastro_db::Db = pool.clone().into();
    let token = |t: &str| {
        let db = db.clone();
        let t: Uuid = t.parse().unwrap();
        async move {
            anastro_db::threads::mint_token(&db, t)
                .await
                .unwrap()
                .unwrap()
                .0
        }
    };
    let (k1, k2) = (token(&t1).await, token(&t2).await);

    // Its own card is in its board tools.
    let mine = api
        .ok(
            Method::GET,
            &format!("/v1/threads/{t1}/board"),
            Who::Thread(&k1),
            None,
        )
        .await;
    assert_eq!(mine["cards"][0]["column_name"], "Plan");
    assert_eq!(mine["cards"][0]["step"], "running");

    // Done, while the turn still runs: the card moves on at once, with the summary.
    let done = api
        .ok(
            Method::POST,
            &format!("/v1/threads/{t1}/board/step-done"),
            Who::Thread(&k1),
            Some(json!({"summary": "Planned: three steps."})),
        )
        .await;
    assert_eq!(done["cards"][0]["step"], "done");
    advance_done(&api.state).await.unwrap();
    let board = api
        .ok(
            Method::GET,
            &format!("/v1/projects/{p}/boards/Pipe"),
            Who::Person(&alice),
            None,
        )
        .await;
    let c1 = card(&board, "Dark mode");
    assert_eq!(c1["column"], build);
    assert_eq!(c1["step_summary"], "Planned: three steps.");
    // Build's step went to the same thread, queued after the turn that's still running.
    assert_eq!(api.calls("submit").last().unwrap()["thread"], json!(t1));
    assert_eq!(c1["step"], "running");
    // The turn ending doesn't count twice: Build's step is what finishes then.
    api.run(&t1, "idle").await;
    advance_done(&api.state).await.unwrap();
    let board = api
        .ok(
            Method::GET,
            &format!("/v1/projects/{p}/boards/Pipe"),
            Who::Person(&alice),
            None,
        )
        .await;
    let review = made["board"]["columns"][3]["id"].clone();
    assert_eq!(card(&board, "Dark mode")["column"], review);
    // Review's step waits for someone to move it on.
    api.ok(
        Method::POST,
        &format!("/v1/threads/{t1}/board/step-done"),
        Who::Thread(&k1),
        Some(json!({"summary": "Looks right."})),
    )
    .await;
    advance_done(&api.state).await.unwrap();
    let board = api
        .ok(
            Method::GET,
            &format!("/v1/projects/{p}/boards/Pipe"),
            Who::Person(&alice),
            None,
        )
        .await;
    assert_eq!(card(&board, "Dark mode")["column"], review);
    assert_eq!(card(&board, "Dark mode")["step_summary"], "Looks right.");
    // Once done, there's nothing to mark.
    assert_eq!(
        api.call(
            Method::POST,
            &format!("/v1/threads/{t1}/board/step-done"),
            Who::Thread(&k1),
            Some(json!({"summary": "Again."}))
        )
        .await
        .0,
        StatusCode::CONFLICT
    );

    // Blocked: the card stays, marked, and the turn ending doesn't move it.
    assert_eq!(
        api.call(
            Method::POST,
            &format!("/v1/threads/{t2}/board/step-done"),
            Who::Thread(&k2),
            Some(json!({"summary": "", "verdict": "blocked"}))
        )
        .await
        .0,
        StatusCode::BAD_REQUEST
    );
    api.ok(
        Method::POST,
        &format!("/v1/threads/{t2}/board/step-done"),
        Who::Thread(&k2),
        Some(json!({"summary": "The repo needs a token I don't have.", "verdict": "blocked"})),
    )
    .await;
    api.run(&t2, "idle").await;
    advance_done(&api.state).await.unwrap();
    let board = api
        .ok(
            Method::GET,
            &format!("/v1/projects/{p}/boards/Pipe"),
            Who::Person(&alice),
            None,
        )
        .await;
    let c2 = card(&board, "Flaky test");
    assert_eq!(c2["column"], plan);
    assert_eq!(c2["blocked"], "The repo needs a token I don't have.");
    assert!(c2.get("step").is_none());
    // Moving it clears the mark.
    let id = c2["id"].as_str().unwrap();
    let moved = api
        .ok(
            Method::PATCH,
            &format!("/v1/projects/{p}/boards/Pipe/cards/{id}"),
            Who::Person(&alice),
            Some(json!({"column": build})),
        )
        .await;
    assert!(moved["card"].get("blocked").is_none());

    // A reviewer's verdicts are for gates.
    assert_eq!(
        api.call(
            Method::POST,
            &format!("/v1/threads/{t2}/board/step-done"),
            Who::Thread(&k2),
            Some(json!({"summary": "ok", "verdict": "approve"}))
        )
        .await
        .0,
        StatusCode::CONFLICT
    );
}
