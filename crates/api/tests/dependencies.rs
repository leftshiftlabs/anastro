//! Dependencies (docs/board-automation.md §6.1) on real Postgres (`just
//! test`), against a fake agents sidecar: cycles refused, blocked cards held
//! from starting and leaving, and a waiting step run once they're done.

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
        let (status, body) = self.call(method.clone(), path, who, body).await;
        assert!(status.is_success(), "{method} {path}: {status}: {body}");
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

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn a_card_waits_for_its_dependencies_across_boards(pool: PgPool) {
    let api = Api::new(pool.clone()).await;
    let (alice, alice_id) = person(&pool, "alice").await;
    let p = project(&pool, &[(alice_id, "editor")], true).await;
    let release = api
        .ok(
            Method::POST,
            &format!("/v1/projects/{p}/boards"),
            Who::Person(&alice),
            Some(json!({"name": "Release"})),
        )
        .await;
    let pipe = api
        .ok(
            Method::POST,
            &format!("/v1/projects/{p}/boards"),
            Who::Person(&alice),
            Some(json!({"name": "Pipe", "template": "pipeline"})),
        )
        .await;
    let rcards = format!("/v1/projects/{p}/boards/Release/cards");
    let pcards = format!("/v1/projects/{p}/boards/Pipe/cards");
    let api_card = api
        .ok(
            Method::POST,
            &rcards,
            Who::Person(&alice),
            Some(json!({"title": "The API"})),
        )
        .await;
    let a = api_card["card"]["id"].as_str().unwrap().to_owned();

    // The UI waits for the API, on another board, filed into a step column: its step waits.
    let ui = api
        .ok(
            Method::POST,
            &pcards,
            Who::Person(&alice),
            Some(json!({"title": "The UI", "column": column_id(&pipe, "Plan"), "depends_on": [a]})),
        )
        .await;
    let u = ui["card"]["id"].as_str().unwrap().to_owned();
    assert!(ui["card"].get("thread").is_none(), "{ui}");
    assert_eq!(
        ui["card"]["depends_on"],
        json!([{"card": a, "board": release["board"]["id"], "title": "The API", "done": false}])
    );
    assert!(api.calls("create").is_empty());

    // Held: it doesn't start or leave its column, for people or agents.
    let (status, problem) = api
        .call(
            Method::POST,
            &format!("{pcards}/{u}/start"),
            Who::Person(&alice),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(problem["type"], "urn:anastro:problem:blocked");
    assert!(
        problem["detail"].as_str().unwrap().contains("\"The API\""),
        "{problem}"
    );
    assert_eq!(
        api.call(
            Method::PATCH,
            &format!("{pcards}/{u}"),
            Who::Person(&alice),
            Some(json!({"column": column_id(&pipe, "Build")}))
        )
        .await
        .0,
        StatusCode::CONFLICT
    );
    let (me, token) = api.thread(p, alice_id, None).await;
    assert_eq!(
        api.call(
            Method::POST,
            &format!("/v1/threads/{me}/board/cards/{u}/start"),
            Who::Thread(&token),
            None
        )
        .await
        .0,
        StatusCode::CONFLICT
    );

    // No cycles, directly or through another.
    let (status, _) = api
        .call(
            Method::POST,
            &format!("{rcards}/{a}/dependencies"),
            Who::Person(&alice),
            Some(json!({"on": u})),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT);
    let docs = api
        .ok(
            Method::POST,
            &rcards,
            Who::Person(&alice),
            Some(json!({"title": "Docs"})),
        )
        .await;
    let d = docs["card"]["id"].as_str().unwrap().to_owned();
    // Docs waits for the UI (by an agent, by the end of its ID); the API can't wait for Docs.
    api.ok(
        Method::POST,
        &format!("/v1/threads/{me}/board/cards/{d}/depend"),
        Who::Thread(&token),
        Some(json!({"on": &u[u.len() - 8..]})),
    )
    .await;
    assert_eq!(
        api.call(
            Method::POST,
            &format!("{rcards}/{a}/dependencies"),
            Who::Person(&alice),
            Some(json!({"on": d}))
        )
        .await
        .0,
        StatusCode::CONFLICT
    );

    // The API done (its board's last column): the UI's waiting step runs, which starts it.
    api.ok(
        Method::PATCH,
        &format!("{rcards}/{a}"),
        Who::Person(&alice),
        Some(json!({"column": column_id(&release, "Done")})),
    )
    .await;
    advance_done(&api.state).await.unwrap();
    let now = api
        .ok(
            Method::GET,
            &format!("/v1/projects/{p}/boards/Pipe"),
            Who::Person(&alice),
            None,
        )
        .await;
    let c = card(&now, "The UI");
    assert!(c["thread"]["id"].is_string(), "{c}");
    assert_eq!(c["step"], "running");
    assert_eq!(c["depends_on"][0]["done"], true);
    assert_eq!(api.calls("create").len(), 1);
    // Once is enough.
    advance_done(&api.state).await.unwrap();
    assert_eq!(api.calls("create").len(), 1);

    // Removing a dependency clears it; deleting the card it waits for does too.
    let removed = api
        .ok(
            Method::DELETE,
            &format!("{rcards}/{d}/dependencies/{u}"),
            Who::Person(&alice),
            None,
        )
        .await;
    assert!(removed.get("depends_on").is_none(), "{removed}");
    api.ok(
        Method::POST,
        &format!("{rcards}/{d}/dependencies"),
        Who::Person(&alice),
        Some(json!({"on": a})),
    )
    .await;
    api.ok(
        Method::DELETE,
        &format!("{rcards}/{a}"),
        Who::Person(&alice),
        None,
    )
    .await;
    let now = api
        .ok(
            Method::GET,
            &format!("/v1/projects/{p}/boards/Release"),
            Who::Person(&alice),
            None,
        )
        .await;
    assert!(card(&now, "Docs").get("depends_on").is_none());
}
