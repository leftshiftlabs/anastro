//! Review gates (docs/board-automation.md §5) on real Postgres (`just
//! test`), against a fake agents sidecar: who may approve, moves held from
//! every path until approved, changes requested running the step again,
//! owners forcing a card past, and agent reviewers' verdicts.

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

fn column_id(board: &Value, name: &str) -> Value {
    board["board"]["columns"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["name"] == name)
        .unwrap_or_else(|| panic!("no column {name}"))["id"]
        .clone()
}

/// A project with boards on and these people, and a simple board whose
/// Review column has `gate`.
async fn gated(
    api: &Api,
    pool: &PgPool,
    people: &[(&str, &str)],
    gate: Value,
) -> (Uuid, Vec<(Peer, Uuid)>, Value) {
    let mut out = Vec::new();
    for (name, _) in people {
        out.push(person(pool, name).await);
    }
    let members: Vec<(Uuid, &str)> = out
        .iter()
        .zip(people)
        .map(|((_, id), (_, role))| (*id, *role))
        .collect();
    let p = project(pool, &members, true).await;
    let owner = &out[0].0;
    let board = api
        .ok(
            Method::POST,
            &format!("/v1/projects/{p}/boards"),
            Who::Person(owner),
            Some(json!({"name": "Release"})),
        )
        .await;
    let review = column_id(&board, "Review");
    let board = api
        .ok(
            Method::PATCH,
            &format!(
                "/v1/projects/{p}/boards/Release/columns/{}",
                review.as_str().unwrap()
            ),
            Who::Person(owner),
            Some(json!({ "gate": gate })),
        )
        .await;
    (p, out, board)
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn a_gate_holds_a_card_until_the_right_people_approve(pool: PgPool) {
    let api = Api::new(pool.clone()).await;
    let (p, people, board) = gated(
        &api,
        &pool,
        &[
            ("olga", "owner"),
            ("alice", "editor"),
            ("bob", "editor"),
            ("cy", "editor"),
            ("vic", "viewer"),
        ],
        json!({ "required": 2 }),
    )
    .await;
    let [(olga, _), (alice, _), (bob, bob_id), (cy, _), (vic, _)] = &people[..] else {
        unreachable!()
    };
    assert_eq!(board["board"]["columns"][2]["gate"], json!({"required": 2}));
    let (review, done) = (column_id(&board, "Review"), column_id(&board, "Done"));
    let cards = format!("/v1/projects/{p}/boards/Release/cards");

    // Alice files it; Bob moves it into Review, where the gate asks at once (no step).
    let made = api
        .ok(
            Method::POST,
            &cards,
            Who::Person(alice),
            Some(json!({"title": "Dark mode"})),
        )
        .await;
    let id = made["card"]["id"].as_str().unwrap().to_owned();
    let card_path = format!("{cards}/{id}");
    let moved = api
        .ok(
            Method::PATCH,
            &card_path,
            Who::Person(bob),
            Some(json!({"column": review})),
        )
        .await;
    assert_eq!(moved["card"]["review"]["state"], "pending");
    assert_eq!(moved["card"]["review"]["waiting_on"], json!(["any editor"]));
    // Bob moved it in: he can't decide, and nor can Alice, who made it.
    assert_eq!(moved["card"]["review"]["can_decide"], false);

    // Held from leaving: a person, and an agent.
    let (status, problem) = api
        .call(
            Method::PATCH,
            &card_path,
            Who::Person(bob),
            Some(json!({"column": done})),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(problem["type"], "urn:anastro:problem:gate-pending");
    assert!(
        problem["detail"]
            .as_str()
            .unwrap()
            .contains("Review holds its cards"),
        "{problem}"
    );
    let (agent_thread, token) = api.thread(p, *bob_id, None).await;
    let (status, problem) = api
        .call(
            Method::POST,
            &format!("/v1/threads/{agent_thread}/board/cards/{id}/move"),
            Who::Thread(&token),
            Some(json!({"column": "Done"})),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{problem}");
    // Reordering within the column is fine.
    api.ok(
        Method::PATCH,
        &card_path,
        Who::Person(bob),
        Some(json!({"position": 0})),
    )
    .await;

    // Who may approve.
    let review_path = format!("{card_path}/review");
    let approve = json!({"decision": "approve"});
    for (who, why) in [(alice, "made"), (bob, "moved")] {
        let (status, body) = api
            .call(
                Method::POST,
                &review_path,
                Who::Person(who),
                Some(approve.clone()),
            )
            .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{why}: {body}");
    }
    assert_eq!(
        api.call(
            Method::POST,
            &review_path,
            Who::Person(vic),
            Some(approve.clone())
        )
        .await
        .0,
        StatusCode::FORBIDDEN
    );
    let one = api
        .ok(
            Method::POST,
            &review_path,
            Who::Person(cy),
            Some(approve.clone()),
        )
        .await;
    assert_eq!(one["card"]["review"]["state"], "pending");
    assert_eq!(one["card"]["review"]["approvals"], 1);
    // Distinct people.
    assert_eq!(
        api.call(
            Method::POST,
            &review_path,
            Who::Person(cy),
            Some(approve.clone())
        )
        .await
        .0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        api.call(
            Method::PATCH,
            &card_path,
            Who::Person(cy),
            Some(json!({"column": done}))
        )
        .await
        .0,
        StatusCode::CONFLICT
    );
    let two = api
        .ok(Method::POST, &review_path, Who::Person(olga), Some(approve))
        .await;
    assert_eq!(two["card"]["review"]["state"], "approved");
    assert_eq!(
        two["card"]["review"]["decisions"].as_array().unwrap().len(),
        2
    );
    // Approved, anyone may move it on; leaving clears the review.
    let gone = api
        .ok(
            Method::PATCH,
            &card_path,
            Who::Person(bob),
            Some(json!({"column": done})),
        )
        .await;
    assert!(gone["card"].get("review").is_none());
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn named_approvers_changes_requested_and_owners_forcing(pool: PgPool) {
    let api = Api::new(pool.clone()).await;
    let (sam, sam_id) = person(&pool, "sam").await;
    let (p, people, _) = {
        // Sam is the gate's one approver: made first so the gate can name him.
        let (olga, olga_id) = person(&pool, "olga").await;
        let (alice, alice_id) = person(&pool, "alice").await;
        let (bob, bob_id) = person(&pool, "bob").await;
        let p = project(
            &pool,
            &[
                (olga_id, "owner"),
                (alice_id, "editor"),
                (bob_id, "editor"),
                (sam_id, "editor"),
            ],
            true,
        )
        .await;
        let board = api
            .ok(
                Method::POST,
                &format!("/v1/projects/{p}/boards"),
                Who::Person(&olga),
                Some(json!({"name": "Release"})),
            )
            .await;
        // An approver must be an editor; more approvals than approvers is refused.
        let col = format!(
            "/v1/projects/{p}/boards/Release/columns/{}",
            column_id(&board, "Review").as_str().unwrap()
        );
        let (_, stranger) = person(&pool, "stranger").await;
        assert_eq!(
            api.call(
                Method::PATCH,
                &col,
                Who::Person(&olga),
                Some(json!({"gate": {"approvers": [stranger]}}))
            )
            .await
            .0,
            StatusCode::BAD_REQUEST
        );
        assert_eq!(
            api.call(
                Method::PATCH,
                &col,
                Who::Person(&olga),
                Some(json!({"gate": {"approvers": [sam_id], "required": 2}}))
            )
            .await
            .0,
            StatusCode::BAD_REQUEST
        );
        let board = api
            .ok(
                Method::PATCH,
                &col,
                Who::Person(&olga),
                Some(json!({"gate": {"approvers": [sam_id]}})),
            )
            .await;
        (
            p,
            vec![(olga, olga_id), (alice, alice_id), (bob, bob_id)],
            board,
        )
    };
    let [(olga, _), (alice, _), (bob, _)] = &people[..] else {
        unreachable!()
    };
    let cards = format!("/v1/projects/{p}/boards/Release/cards");
    let board = api
        .ok(
            Method::GET,
            &format!("/v1/projects/{p}/boards/Release"),
            Who::Person(alice),
            None,
        )
        .await;
    let (review, done) = (column_id(&board, "Review"), column_id(&board, "Done"));

    // A started card: its thread gets the comment when changes are asked for.
    let made = api
        .ok(
            Method::POST,
            &cards,
            Who::Person(alice),
            Some(json!({"title": "Dark mode"})),
        )
        .await;
    let id = made["card"]["id"].as_str().unwrap().to_owned();
    let started = api
        .ok(
            Method::POST,
            &format!("{cards}/{id}/start"),
            Who::Person(alice),
            None,
        )
        .await;
    let thread = started["card"]["thread"]["id"].clone();
    let card_path = format!("{cards}/{id}");
    let moved = api
        .ok(
            Method::PATCH,
            &card_path,
            Who::Person(bob),
            Some(json!({"column": review})),
        )
        .await;
    assert_eq!(moved["card"]["review"]["waiting_on"], json!(["sam"]));
    let review_path = format!("{card_path}/review");
    // Not Olga, though she owns the project: only Sam.
    assert_eq!(
        api.call(
            Method::POST,
            &review_path,
            Who::Person(olga),
            Some(json!({"decision": "approve"}))
        )
        .await
        .0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        api.call(
            Method::POST,
            &review_path,
            Who::Person(&sam),
            Some(json!({"decision": "request_changes"}))
        )
        .await
        .0,
        StatusCode::BAD_REQUEST
    );
    let asked = api
        .ok(
            Method::POST,
            &review_path,
            Who::Person(&sam),
            Some(json!({"decision": "request_changes", "comment": "Respect the system theme."})),
        )
        .await;
    assert_eq!(asked["card"]["review"]["state"], "changes_requested");
    let sent = api.calls("submit");
    let last = sent.last().unwrap();
    assert_eq!(last["thread"], thread);
    assert_eq!(
        last["message"],
        "Changes requested at Review by sam:\n\nRespect the system theme."
    );
    // No step here: it waits for the next review, and Sam approves it.
    let ok = api
        .ok(
            Method::POST,
            &review_path,
            Who::Person(&sam),
            Some(json!({"decision": "approve"})),
        )
        .await;
    assert_eq!(ok["card"]["review"]["state"], "approved");

    // Another, forced past by the owner; an editor can't force.
    let other = api
        .ok(
            Method::POST,
            &cards,
            Who::Person(alice),
            Some(json!({"title": "Flaky test", "column": review})),
        )
        .await;
    let other_path = format!("{cards}/{}", other["card"]["id"].as_str().unwrap());
    assert_eq!(other["card"]["review"]["can_force"], false);
    assert_eq!(
        api.call(
            Method::PATCH,
            &other_path,
            Who::Person(bob),
            Some(json!({"column": done, "force": true}))
        )
        .await
        .0,
        StatusCode::FORBIDDEN
    );
    let forced = api
        .ok(
            Method::PATCH,
            &other_path,
            Who::Person(olga),
            Some(json!({"column": done, "force": true})),
        )
        .await;
    assert_eq!(forced["card"]["column"], done);
    let (n,): (i64,) =
        sqlx::query_as("select count(*) from core.events where type = 'board.card_forced'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(n, 1);
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn a_gated_step_asks_when_done_and_changes_run_it_again(pool: PgPool) {
    let api = Api::new(pool.clone()).await;
    let (olga, olga_id) = person(&pool, "olga").await;
    let (bob, bob_id) = person(&pool, "bob").await;
    let p = project(&pool, &[(olga_id, "owner"), (bob_id, "editor")], true).await;
    let board = api
        .ok(
            Method::POST,
            &format!("/v1/projects/{p}/boards"),
            Who::Person(&olga),
            Some(json!({"name": "Pipe", "template": "pipeline"})),
        )
        .await;
    let (build, review) = (column_id(&board, "Build"), column_id(&board, "Review"));
    api.ok(
        Method::PATCH,
        &format!(
            "/v1/projects/{p}/boards/Pipe/columns/{}",
            build.as_str().unwrap()
        ),
        Who::Person(&olga),
        Some(json!({"gate": {}})),
    )
    .await;
    let cards = format!("/v1/projects/{p}/boards/Pipe/cards");
    let made = api
        .ok(
            Method::POST,
            &cards,
            Who::Person(&olga),
            Some(json!({"title": "Dark mode", "column": build})),
        )
        .await;
    let id = made["card"]["id"].as_str().unwrap().to_owned();
    let thread = made["card"]["thread"]["id"].as_str().unwrap().to_owned();
    // Its step is under way: held, with the review not started.
    let (status, problem) = api
        .call(
            Method::PATCH,
            &format!("{cards}/{id}"),
            Who::Person(&olga),
            Some(json!({"column": review})),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert!(
        problem["detail"]
            .as_str()
            .unwrap()
            .contains("hasn't started"),
        "{problem}"
    );

    // Its step done, the worker doesn't move it on: the gate asks.
    api.run(&thread, "running").await;
    api.run(&thread, "idle").await;
    advance_done(&api.state).await.unwrap();
    let now = api
        .ok(
            Method::GET,
            &format!("/v1/projects/{p}/boards/Pipe"),
            Who::Person(&bob),
            None,
        )
        .await;
    assert_eq!(card(&now, "Dark mode")["column"], build);
    assert_eq!(card(&now, "Dark mode")["review"]["state"], "pending");
    assert_eq!(card(&now, "Dark mode")["review"]["can_decide"], true);

    // Changes: the comment and Build's prompt again, and its step runs.
    let review_path = format!("{cards}/{id}/review");
    api.ok(
        Method::POST,
        &review_path,
        Who::Person(&bob),
        Some(json!({"decision": "request_changes", "comment": "Add tests."})),
    )
    .await;
    let last = api.calls("submit").last().unwrap().clone();
    let text = last["message"].as_str().unwrap();
    assert!(
        text.starts_with(
            "Changes requested at Build by bob:\n\nAdd tests.\n\n---\n\nCarry out the plan"
        ),
        "{text}"
    );
    let now = api
        .ok(
            Method::GET,
            &format!("/v1/projects/{p}/boards/Pipe"),
            Who::Person(&bob),
            None,
        )
        .await;
    assert_eq!(card(&now, "Dark mode")["step"], "sent");
    // Not while it runs again.
    assert_eq!(
        api.call(
            Method::POST,
            &review_path,
            Who::Person(&bob),
            Some(json!({"decision": "approve"}))
        )
        .await
        .0,
        StatusCode::CONFLICT
    );
    api.run(&thread, "running").await;
    api.run(&thread, "idle").await;
    advance_done(&api.state).await.unwrap();
    let now = api
        .ok(
            Method::GET,
            &format!("/v1/projects/{p}/boards/Pipe"),
            Who::Person(&bob),
            None,
        )
        .await;
    let c = card(&now, "Dark mode");
    assert_eq!(c["review"]["state"], "pending");
    // A new round: Bob's request is history.
    assert_eq!(c["review"]["decisions"], json!([]));

    // Approved, Build (when done) moves it on at once, running Review's step.
    let ok = api
        .ok(
            Method::POST,
            &review_path,
            Who::Person(&bob),
            Some(json!({"decision": "approve"})),
        )
        .await;
    assert_eq!(ok["card"]["column"], review);
    assert_eq!(ok["card"]["step"], "sent");
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn concurrent_review_workers_record_one_decision(pool: PgPool) {
    use anastro_db::boards;

    let api = Api::new(pool.clone()).await;
    let (owner, user) = person(&pool, "owner").await;
    let project = project(&pool, &[(user, "owner")], true).await;
    let board = api
        .ok(
            Method::POST,
            &format!("/v1/projects/{project}/boards"),
            Who::Person(&owner),
            Some(json!({"name":"Concurrent review"})),
        )
        .await;
    let board_id = board["board"]["id"].as_str().unwrap().parse().unwrap();
    let made = api
        .ok(
            Method::POST,
            &format!("/v1/projects/{project}/boards/{board_id}/cards"),
            Who::Person(&owner),
            Some(json!({"title":"Failed reviewer"})),
        )
        .await;
    let card_id = made["card"]["id"].as_str().unwrap().parse().unwrap();
    let (reviewer, _) = api.thread(project, user, None).await;
    let db = api.state.db.as_ref().unwrap();
    let snapshot = boards::gate_ask(db, card_id, "agent", Some(reviewer))
        .await
        .unwrap()
        .unwrap();
    // All control planes can read the same stopped reviewer before any one
    // of them records its decision. Only the winning write may have effects.
    let decide = || {
        boards::decide(
            db,
            &snapshot,
            None,
            Some(reviewer),
            "request_changes",
            "The reviewer gave no verdict.",
            "changes_requested",
        )
    };
    let (a, b, c) = tokio::join!(decide(), decide(), decide());
    assert_eq!(
        [a.unwrap(), b.unwrap(), c.unwrap()]
            .iter()
            .filter(|c| c.is_some())
            .count(),
        1
    );
    assert_eq!(boards::reviews(db, &[card_id]).await.unwrap().len(), 1);
    assert_eq!(
        boards::card(db, board_id, card_id)
            .await
            .unwrap()
            .unwrap()
            .review
            .as_deref(),
        Some("changes_requested")
    );
    // A delayed decision from this round cannot overwrite a new review round.
    let next = boards::gate_ask(db, card_id, "agent", Some(reviewer))
        .await
        .unwrap()
        .unwrap();
    assert!(decide().await.unwrap().is_none());
    assert!(boards::reviews(db, &[card_id]).await.unwrap().is_empty());
    let current = boards::card(db, board_id, card_id).await.unwrap().unwrap();
    assert_eq!(current.review_round, next.review_round);
    assert_eq!(current.review.as_deref(), Some("agent"));
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn an_agent_reviewer_goes_first_and_its_verdict_counts(pool: PgPool) {
    let api = Api::new(pool.clone()).await;
    let (olga, olga_id) = person(&pool, "olga").await;
    let (bob, bob_id) = person(&pool, "bob").await;
    let p = project(&pool, &[(olga_id, "owner"), (bob_id, "editor")], true).await;
    let board = api
        .ok(
            Method::POST,
            &format!("/v1/projects/{p}/boards"),
            Who::Person(&olga),
            Some(json!({"name": "Release"})),
        )
        .await;
    let review = column_id(&board, "Review");
    api.ok(
        Method::PATCH,
        &format!("/v1/projects/{p}/boards/Release/columns/{}", review.as_str().unwrap()),
        Who::Person(&olga),
        Some(json!({"gate": {"required": 2, "agent": {"prompt": "Check it builds and has tests.", "model": "gpt-5"}}})),
    )
    .await;
    let cards = format!("/v1/projects/{p}/boards/Release/cards");
    let review_of = |title: &'static str| {
        let (api, cards, olga, review) = (&api, cards.clone(), &olga, review.clone());
        async move {
            let made = api
                .ok(
                    Method::POST,
                    &cards,
                    Who::Person(olga),
                    Some(json!({"title": title})),
                )
                .await;
            let id = made["card"]["id"].as_str().unwrap().to_owned();
            let started = api
                .ok(
                    Method::POST,
                    &format!("{cards}/{id}/start"),
                    Who::Person(olga),
                    None,
                )
                .await;
            let thread = started["card"]["thread"]["id"].as_str().unwrap().to_owned();
            let moved = api
                .ok(
                    Method::PATCH,
                    &format!("{cards}/{id}"),
                    Who::Person(olga),
                    Some(json!({"column": review})),
                )
                .await;
            (id, thread, moved)
        }
    };

    // Entering, the gate starts its reviewer: a sub-agent of the card's thread.
    let (id, thread, moved) = review_of("Dark mode").await;
    assert_eq!(moved["card"]["review"]["state"], "agent");
    assert_eq!(
        moved["card"]["review"]["waiting_on"],
        json!(["agent reviewer"])
    );
    let reviewer = moved["card"]["review"]["reviewer_thread"]
        .as_str()
        .unwrap()
        .to_owned();
    let (spawned_by,): (Option<Uuid>,) =
        sqlx::query_as("select spawned_by from threads.threads where id = $1::uuid")
            .bind(&reviewer)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(spawned_by, Some(thread.parse().unwrap()));
    let task = api
        .calls("submit")
        .into_iter()
        .find(|s| s["thread"] == json!(reviewer))
        .unwrap();
    assert!(
        task["message"]
            .as_str()
            .unwrap()
            .contains("Check it builds and has tests."),
        "{task}"
    );
    // People wait for it.
    assert_eq!(
        api.call(
            Method::POST,
            &format!("{cards}/{id}/review"),
            Who::Person(&bob),
            Some(json!({"decision": "approve"}))
        )
        .await
        .0,
        StatusCode::CONFLICT
    );
    // Its approval counts as one, then people are asked.
    let db: anastro_db::Db = pool.clone().into();
    let (token, _) = anastro_db::threads::mint_token(&db, reviewer.parse().unwrap())
        .await
        .unwrap()
        .unwrap();
    api.ok(
        Method::POST,
        &format!("/v1/threads/{reviewer}/board/step-done"),
        Who::Thread(&token),
        Some(json!({"summary": "Builds; tests cover it.", "verdict": "approve"})),
    )
    .await;
    let now = api
        .ok(
            Method::GET,
            &format!("/v1/projects/{p}/boards/Release"),
            Who::Person(&bob),
            None,
        )
        .await;
    let c = card(&now, "Dark mode");
    assert_eq!(c["review"]["state"], "pending");
    assert_eq!(c["review"]["approvals"], 1);
    assert_eq!(c["review"]["decisions"][0]["by"], "agent reviewer");
    let ok = api
        .ok(
            Method::POST,
            &format!("{cards}/{id}/review"),
            Who::Person(&bob),
            Some(json!({"decision": "approve"})),
        )
        .await;
    assert_eq!(ok["card"]["review"]["state"], "approved");

    // Its request for changes goes to the card's thread as a person's would.
    let (_, thread2, moved) = review_of("Flaky test").await;
    let reviewer2 = moved["card"]["review"]["reviewer_thread"]
        .as_str()
        .unwrap()
        .to_owned();
    let (token2, _) = anastro_db::threads::mint_token(&db, reviewer2.parse().unwrap())
        .await
        .unwrap()
        .unwrap();
    api.ok(
        Method::POST,
        &format!("/v1/threads/{reviewer2}/board/step-done"),
        Who::Thread(&token2),
        Some(json!({"summary": "No test for the retry.", "verdict": "request_changes"})),
    )
    .await;
    let last = api.calls("submit").last().unwrap().clone();
    assert_eq!(last["thread"], json!(thread2));
    assert_eq!(
        last["message"],
        "Changes requested at Review by the agent reviewer:\n\nNo test for the retry."
    );

    // One that stops without a verdict asks for changes.
    let (_, _, moved) = review_of("Docs").await;
    let reviewer3 = moved["card"]["review"]["reviewer_thread"]
        .as_str()
        .unwrap()
        .to_owned();
    api.run(&reviewer3, "running").await;
    api.run(&reviewer3, "idle").await;
    let (a, b, c) = tokio::join!(
        advance_done(&api.state),
        advance_done(&api.state),
        advance_done(&api.state)
    );
    a.unwrap();
    b.unwrap();
    c.unwrap();
    let now = api
        .ok(
            Method::GET,
            &format!("/v1/projects/{p}/boards/Release"),
            Who::Person(&bob),
            None,
        )
        .await;
    let c = card(&now, "Docs");
    assert_eq!(c["review"]["state"], "changes_requested");
    assert_eq!(c["review"]["decisions"].as_array().unwrap().len(), 1);
    assert_eq!(
        c["review"]["decisions"][0]["comment"],
        "The reviewer gave no verdict."
    );
    assert_eq!(api.calls("submit").iter().filter(|s| s["message"] ==
        "Changes requested at Review by the agent reviewer:\n\nThe reviewer gave no verdict.").count(), 1);
}
