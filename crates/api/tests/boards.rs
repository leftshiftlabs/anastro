//! Boards (docs/boards.md) against a fake agents sidecar, on real Postgres
//! (`just test`): roles, templates, ordering, and steps that follow their
//! threads' runs through `pi.threads`' trigger and the step worker.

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
                    let refuse = b["message"] == "Refuse.";
                    c.lock().unwrap().push(("submit".into(), b));
                    if refuse {
                        return Err((
                            StatusCode::CONFLICT,
                            Json(json!({"title": "Conflict", "status": 409, "detail": "the thread is archived"})),
                        ));
                    }
                    Ok(Json(json!({ "submission_id": 7 })))
                },
            ),
        )
        .route(
            "/threads/{id}/abort",
            post(|State(c): State<Calls>, Path(id): Path<Uuid>| async move {
                c.lock().unwrap().push(("abort".into(), json!(id)));
                let mut s = idle(id);
                s["run_failure"] = json!("aborted");
                Json(s)
            }),
        )
        .with_state(calls);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await });
    format!("http://{addr}")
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
        who: &Peer,
        body: Option<Value>,
    ) -> (StatusCode, Value) {
        let mut req = Request::builder().method(method).uri(path);
        if body.is_some() {
            req = req.header("content-type", "application/json");
        }
        let mut req = req
            .body(body.map_or(Body::empty(), |b| Body::from(b.to_string())))
            .unwrap();
        req.extensions_mut().insert(Peer(who.0));
        let res = self.app.clone().oneshot(req).await.unwrap();
        let status = res.status();
        let bytes = res.into_body().collect().await.unwrap().to_bytes();
        (status, serde_json::from_slice(&bytes).unwrap_or_default())
    }

    async fn ok(&self, method: Method, path: &str, who: &Peer, body: Option<Value>) -> Value {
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

    /// The sidecar's run state for a thread, as the real one keeps it.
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

/// A project with its boards on, as most of these tests want.
async fn project(pool: &PgPool, members: &[(Uuid, &str)]) -> Uuid {
    let p = project_off(pool, members).await;
    sqlx::query("update auth.projects set boards = true where id = $1")
        .bind(p)
        .execute(pool)
        .await
        .unwrap();
    p
}

/// A project as one is made: boards off.
async fn project_off(pool: &PgPool, members: &[(Uuid, &str)]) -> Uuid {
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

fn column<'a>(board: &'a Value, name: &str) -> &'a str {
    board["board"]["columns"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["name"] == name)
        .unwrap_or_else(|| panic!("no column {name}"))["id"]
        .as_str()
        .unwrap()
}

/// Each card's title, column by column, as `get_board` orders them.
fn layout(board: &Value) -> Vec<(String, Vec<String>)> {
    board["board"]["columns"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| {
            let cards = board["cards"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|k| k["column"] == c["id"])
                .map(|k| k["title"].as_str().unwrap().to_owned())
                .collect();
            (c["name"].as_str().unwrap().to_owned(), cards)
        })
        .collect()
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn editors_make_boards_viewers_read_them_and_others_cannot(pool: PgPool) {
    let api = Api::new(pool.clone()).await;
    let (alice, alice_id) = person(&pool, "alice").await;
    let (vic, vic_id) = person(&pool, "vic").await;
    let (stranger, _) = person(&pool, "stranger").await;
    let p = project(&pool, &[(alice_id, "editor"), (vic_id, "viewer")]).await;
    let boards = format!("/v1/projects/{p}/boards");

    let (status, made) = api
        .call(
            Method::POST,
            &boards,
            &alice,
            Some(json!({ "name": "Release" })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{made}");
    let names: Vec<&str> = made["board"]["columns"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["Backlog", "In progress", "Review", "Done"]);
    assert!(made["board"]["columns"][1].get("step").is_none());

    let (status, piped) = api
        .call(
            Method::POST,
            &boards,
            &alice,
            Some(json!({ "name": "Pipeline", "template": "pipeline" })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{piped}");
    let plan = &piped["board"]["columns"][1];
    assert_eq!(plan["name"], "Plan");
    assert_eq!(plan["step"]["advance"], "when_done");
    assert_eq!(piped["board"]["columns"][3]["step"]["advance"], "manual");

    assert_eq!(
        api.call(
            Method::POST,
            &boards,
            &alice,
            Some(json!({ "name": "Release" }))
        )
        .await
        .0,
        StatusCode::CONFLICT
    );
    assert_eq!(
        api.call(Method::POST, &boards, &alice, Some(json!({ "name": " " })))
            .await
            .0,
        StatusCode::BAD_REQUEST
    );

    let list = api.ok(Method::GET, &boards, &vic, None).await;
    assert_eq!(list.as_array().unwrap().len(), 2);
    assert_eq!(list[0]["name"], "Pipeline");
    // By name or ID.
    let by_name = api
        .ok(Method::GET, &format!("{boards}/Release"), &vic, None)
        .await;
    assert_eq!(by_name["board"]["id"], made["board"]["id"]);

    assert_eq!(
        api.call(Method::POST, &boards, &vic, Some(json!({ "name": "Mine" })))
            .await
            .0,
        StatusCode::FORBIDDEN
    );
    let release = format!("{boards}/{}", made["board"]["id"].as_str().unwrap());
    assert_eq!(
        api.call(Method::GET, &release, &stranger, None).await.0,
        StatusCode::FORBIDDEN
    );
    // Another project's board isn't reached through this one.
    let other = project(&pool, &[(alice_id, "editor")]).await;
    assert_eq!(
        api.call(
            Method::GET,
            &format!(
                "/v1/projects/{other}/boards/{}",
                made["board"]["id"].as_str().unwrap()
            ),
            &alice,
            None
        )
        .await
        .0,
        StatusCode::NOT_FOUND
    );

    let renamed = api
        .ok(
            Method::PATCH,
            &release,
            &alice,
            Some(json!({ "name": "Release 2" })),
        )
        .await;
    assert_eq!(renamed["board"]["name"], "Release 2");
    assert_eq!(
        api.call(Method::DELETE, &release, &vic, None).await.0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        api.call(Method::DELETE, &release, &alice, None).await.0,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        api.call(Method::GET, &release, &alice, None).await.0,
        StatusCode::NOT_FOUND
    );
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn cards_and_columns_keep_their_order_through_moves(pool: PgPool) {
    let api = Api::new(pool.clone()).await;
    let (alice, alice_id) = person(&pool, "alice").await;
    let p = project(&pool, &[(alice_id, "editor")]).await;
    let b = api
        .ok(
            Method::POST,
            &format!("/v1/projects/{p}/boards"),
            &alice,
            Some(json!({ "name": "Work" })),
        )
        .await;
    let base = format!(
        "/v1/projects/{p}/boards/{}",
        b["board"]["id"].as_str().unwrap()
    );
    let mut ids = vec![];
    for title in ["one", "two", "three"] {
        let c = api
            .ok(
                Method::POST,
                &format!("{base}/cards"),
                &alice,
                Some(json!({ "title": title, "description": "details" })),
            )
            .await;
        assert!(c["card"].get("thread").is_none());
        ids.push(c["card"]["id"].as_str().unwrap().to_owned());
    }
    assert_eq!(
        api.call(
            Method::POST,
            &format!("{base}/cards"),
            &alice,
            Some(json!({}))
        )
        .await
        .0,
        StatusCode::BAD_REQUEST
    );
    // Drafts never reach the sidecar in a column without a step.
    assert!(api.calls("create").is_empty());

    let in_progress = column(&b, "In progress").to_owned();
    api.ok(
        Method::PATCH,
        &format!("{base}/cards/{}", ids[2]),
        &alice,
        Some(json!({ "position": 0 })),
    )
    .await;
    api.ok(
        Method::PATCH,
        &format!("{base}/cards/{}", ids[0]),
        &alice,
        Some(json!({ "column": in_progress, "title": "first" })),
    )
    .await;
    let now = api.ok(Method::GET, &base, &alice, None).await;
    assert_eq!(
        layout(&now),
        [
            ("Backlog".into(), vec!["three".into(), "two".into()]),
            ("In progress".into(), vec!["first".into()]),
            ("Review".into(), vec![]),
            ("Done".into(), vec![]),
        ]
    );
    let positions: Vec<i64> = now["cards"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["position"].as_i64().unwrap())
        .collect();
    assert_eq!(positions, [0, 1, 0]);

    // Columns: added, moved, refused while they hold cards.
    let added = api
        .ok(
            Method::POST,
            &format!("{base}/columns"),
            &alice,
            Some(json!({ "name": "QA", "position": 2 })),
        )
        .await;
    let names: Vec<&str> = added["board"]["columns"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["Backlog", "In progress", "QA", "Review", "Done"]);
    assert_eq!(
        api.call(
            Method::POST,
            &format!("{base}/columns"),
            &alice,
            Some(json!({ "name": "QA" }))
        )
        .await
        .0,
        StatusCode::CONFLICT
    );
    assert_eq!(
        api.call(
            Method::DELETE,
            &format!("{base}/columns/{in_progress}"),
            &alice,
            None
        )
        .await
        .0,
        StatusCode::CONFLICT
    );
    let qa = column(&added, "QA").to_owned();
    let stepped = api
        .ok(
            Method::PATCH,
            &format!("{base}/columns/{qa}"),
            &alice,
            Some(json!({ "position": 0, "step": { "prompt": "Test it." } })),
        )
        .await;
    assert_eq!(stepped["board"]["columns"][0]["name"], "QA");
    assert_eq!(stepped["board"]["columns"][0]["step"]["prompt"], "Test it.");
    let unstepped = api
        .ok(
            Method::PATCH,
            &format!("{base}/columns/{qa}"),
            &alice,
            Some(json!({ "step": null })),
        )
        .await;
    assert!(unstepped["board"]["columns"][0].get("step").is_none());
    assert_eq!(
        api.call(
            Method::DELETE,
            &format!("{base}/columns/{qa}"),
            &alice,
            None
        )
        .await
        .0,
        StatusCode::NO_CONTENT
    );

    // A thread goes on a board once, and its card goes with it.
    let t = api
        .ok(
            Method::POST,
            "/v1/threads",
            &alice,
            Some(json!({ "project": p, "title": "Fix the flaky test", "message": "go" })),
        )
        .await;
    let thread = t["thread"]["id"].as_str().unwrap().to_owned();
    let card = api
        .ok(
            Method::POST,
            &format!("{base}/cards"),
            &alice,
            Some(json!({ "thread": thread })),
        )
        .await;
    assert_eq!(card["card"]["title"], "Fix the flaky test");
    assert_eq!(card["card"]["thread"]["id"], json!(thread));
    assert_eq!(
        api.call(
            Method::POST,
            &format!("{base}/cards"),
            &alice,
            Some(json!({ "thread": thread }))
        )
        .await
        .0,
        StatusCode::CONFLICT
    );
    sqlx::query("delete from threads.threads where id = $1::uuid")
        .bind(&thread)
        .execute(&pool)
        .await
        .unwrap();
    let now = api.ok(Method::GET, &base, &alice, None).await;
    assert_eq!(now["cards"].as_array().unwrap().len(), 3);

    assert_eq!(
        api.call(
            Method::DELETE,
            &format!("{base}/cards/{}", ids[1]),
            &alice,
            None
        )
        .await
        .0,
        StatusCode::NO_CONTENT
    );
    let now = api.ok(Method::GET, &base, &alice, None).await;
    assert_eq!(layout(&now)[0].1, ["three"]);
    assert_eq!(now["cards"][0]["position"], 0);
}

async fn card(api: &Api, base: &str, who: &Peer, id: &str) -> Value {
    let b = api.ok(Method::GET, base, who, None).await;
    b["cards"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["id"] == id)
        .cloned()
        .unwrap()
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn steps_hand_cards_to_agents_and_move_them_on_when_done(pool: PgPool) {
    let api = Api::new(pool.clone()).await;
    let (alice, alice_id) = person(&pool, "alice").await;
    let p = project(&pool, &[(alice_id, "editor")]).await;
    let b = api
        .ok(
            Method::POST,
            &format!("/v1/projects/{p}/boards"),
            &alice,
            Some(json!({ "name": "Pipeline", "template": "pipeline" })),
        )
        .await;
    let base = format!(
        "/v1/projects/{p}/boards/{}",
        b["board"]["id"].as_str().unwrap()
    );
    let plan = column(&b, "Plan").to_owned();
    let build = column(&b, "Build").to_owned();
    let review = column(&b, "Review").to_owned();

    let draft = api
        .ok(
            Method::POST,
            &format!("{base}/cards"),
            &alice,
            Some(json!({ "title": "Dark mode", "description": "Add a dark theme." })),
        )
        .await;
    let id = draft["card"]["id"].as_str().unwrap().to_owned();
    assert!(api.calls("create").is_empty());

    // Into Plan: the draft starts, its first message its title, description and the step.
    let moved = api
        .ok(
            Method::PATCH,
            &format!("{base}/cards/{id}"),
            &alice,
            Some(json!({ "column": plan })),
        )
        .await;
    assert!(moved.get("step_error").is_none(), "{moved}");
    let created = &api.calls("create")[0];
    let message = created["message"].as_str().unwrap();
    assert!(message.starts_with("# Dark mode\n\nAdd a dark theme.\n\n---\n\nPlan this work."));
    assert_eq!(created["project_id"], json!(p));
    let thread = moved["card"]["thread"]["id"].as_str().unwrap().to_owned();
    assert_eq!(moved["card"]["step"], "running");

    // It works, then finishes: the worker moves it to Build and sends Build's prompt.
    api.run(&thread, "running").await;
    assert_eq!(card(&api, &base, &alice, &id).await["step"], "running");
    api.run(&thread, "idle").await;
    assert_eq!(card(&api, &base, &alice, &id).await["step"], "done");
    advance_done(&api.state).await.unwrap();
    let now = card(&api, &base, &alice, &id).await;
    assert_eq!(now["column"], json!(build));
    assert_eq!(now["step"], "sent");
    let submit = &api.calls("submit")[0];
    assert_eq!(submit["thread"], json!(thread));
    assert!(
        submit["message"]
            .as_str()
            .unwrap()
            .starts_with("Carry out the plan")
    );
    assert_eq!(submit["mode"], "queue");

    // Two workers at once move it once.
    api.run(&thread, "running").await;
    api.run(&thread, "idle").await;
    let (a, b2) = tokio::join!(advance_done(&api.state), advance_done(&api.state));
    a.unwrap();
    b2.unwrap();
    assert_eq!(
        card(&api, &base, &alice, &id).await["column"],
        json!(review)
    );
    assert_eq!(api.calls("submit").len(), 2);

    // Review's step is manual: once done the card stays, its step cleared.
    api.run(&thread, "running").await;
    api.run(&thread, "idle").await;
    advance_done(&api.state).await.unwrap();
    let now = card(&api, &base, &alice, &id).await;
    assert_eq!(now["column"], json!(review));
    assert!(now.get("step").is_none());
    assert_eq!(api.calls("submit").len(), 2);

    // Back to Build by hand: a failed run leaves it there.
    api.ok(
        Method::PATCH,
        &format!("{base}/cards/{id}"),
        &alice,
        Some(json!({ "column": build })),
    )
    .await;
    api.run(&thread, "running").await;
    api.run(&thread, "failed").await;
    advance_done(&api.state).await.unwrap();
    let now = card(&api, &base, &alice, &id).await;
    assert_eq!(now["column"], json!(build));
    assert!(now.get("step").is_none());

    // And stopping it doesn't move it either.
    api.ok(
        Method::PATCH,
        &format!("{base}/cards/{id}"),
        &alice,
        Some(json!({ "column": plan })),
    )
    .await;
    api.run(&thread, "running").await;
    api.ok(
        Method::POST,
        &format!("/v1/threads/{thread}/abort"),
        &alice,
        None,
    )
    .await;
    api.run(&thread, "idle").await;
    advance_done(&api.state).await.unwrap();
    let now = card(&api, &base, &alice, &id).await;
    assert_eq!(now["column"], json!(plan));
    assert!(now.get("step").is_none());
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn drafts_start_by_hand_and_a_failed_step_still_moves_the_card(pool: PgPool) {
    let api = Api::new(pool.clone()).await;
    let (alice, alice_id) = person(&pool, "alice").await;
    let (vic, vic_id) = person(&pool, "vic").await;
    let p = project(&pool, &[(alice_id, "editor"), (vic_id, "viewer")]).await;
    let b = api
        .ok(
            Method::POST,
            &format!("/v1/projects/{p}/boards"),
            &alice,
            Some(json!({ "name": "Work" })),
        )
        .await;
    let base = format!(
        "/v1/projects/{p}/boards/{}",
        b["board"]["id"].as_str().unwrap()
    );
    let draft = api
        .ok(
            Method::POST,
            &format!("{base}/cards"),
            &alice,
            Some(json!({ "title": "Write docs" })),
        )
        .await;
    let id = draft["card"]["id"].as_str().unwrap().to_owned();
    assert_eq!(
        api.call(
            Method::POST,
            &format!("{base}/cards/{id}/start"),
            &vic,
            None
        )
        .await
        .0,
        StatusCode::FORBIDDEN
    );
    let started = api
        .ok(
            Method::POST,
            &format!("{base}/cards/{id}/start"),
            &alice,
            None,
        )
        .await;
    assert_eq!(api.calls("create")[0]["message"], "# Write docs");
    assert!(started["card"]["thread"]["id"].is_string());
    assert!(started["card"].get("step").is_none());
    assert_eq!(
        api.call(
            Method::POST,
            &format!("{base}/cards/{id}/start"),
            &alice,
            None
        )
        .await
        .0,
        StatusCode::CONFLICT
    );

    // A step whose message can't be sent: the card moves, and says why.
    let review = column(&b, "Review").to_owned();
    let (status, _) = api
        .call(
            Method::PATCH,
            &format!("{base}/columns/{review}"),
            &alice,
            Some(json!({ "step": { "prompt": "Review it.", "model": "bad model" } })),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    api.ok(
        Method::PATCH,
        &format!("{base}/columns/{review}"),
        &alice,
        Some(json!({ "step": { "prompt": "Refuse.", "effort": "high" } })),
    )
    .await;
    let moved = api
        .ok(
            Method::PATCH,
            &format!("{base}/cards/{id}"),
            &alice,
            Some(json!({ "column": review })),
        )
        .await;
    assert_eq!(moved["card"]["column"], json!(review));
    assert!(moved["card"].get("step").is_none());
    assert!(moved["step_error"].as_str().is_some(), "{moved}");
    assert_eq!(api.calls("submit")[0]["effort"], "high");
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn boards_are_off_until_an_owner_turns_them_on(pool: PgPool) {
    let api = Api::new(pool.clone()).await;
    let (olive, olive_id) = person(&pool, "olive").await;
    let (alice, alice_id) = person(&pool, "alice").await;
    let p = project_off(&pool, &[(olive_id, "owner"), (alice_id, "editor")]).await;
    let boards = format!("/v1/projects/{p}/boards");

    let project = api
        .ok(Method::GET, &format!("/v1/projects/{p}"), &alice, None)
        .await;
    assert_eq!(project["boards"], false);
    let (status, body) = api
        .call(
            Method::POST,
            &boards,
            &alice,
            Some(json!({ "name": "Work" })),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["type"], "urn:anastro:problem:boards-off");
    assert_eq!(
        api.call(Method::GET, &boards, &alice, None).await.0,
        StatusCode::CONFLICT
    );

    // Editors can't turn them on; owners can.
    let settings = format!("/v1/projects/{p}/settings");
    assert_eq!(
        api.call(
            Method::PATCH,
            &settings,
            &alice,
            Some(json!({ "boards": true }))
        )
        .await
        .0,
        StatusCode::FORBIDDEN
    );
    let on = api
        .ok(
            Method::PATCH,
            &settings,
            &olive,
            Some(json!({ "boards": true })),
        )
        .await;
    assert_eq!(on["boards"], true);
    let made = api
        .ok(
            Method::POST,
            &boards,
            &alice,
            Some(json!({ "name": "Work" })),
        )
        .await;
    let board = format!("{boards}/{}", made["board"]["id"].as_str().unwrap());

    // Off again: hidden and still, and back as they were when turned on.
    let card = api
        .ok(
            Method::POST,
            &format!("{board}/cards"),
            &alice,
            Some(json!({ "title": "Keep me" })),
        )
        .await;
    api.ok(
        Method::PATCH,
        &settings,
        &olive,
        Some(json!({ "boards": false })),
    )
    .await;
    assert_eq!(
        api.call(Method::GET, &board, &alice, None).await.0,
        StatusCode::CONFLICT
    );
    assert_eq!(
        api.call(
            Method::DELETE,
            &format!("{board}/cards/{}", card["card"]["id"].as_str().unwrap()),
            &alice,
            None
        )
        .await
        .0,
        StatusCode::CONFLICT
    );
    api.ok(
        Method::PATCH,
        &settings,
        &olive,
        Some(json!({ "boards": true })),
    )
    .await;
    let back = api.ok(Method::GET, &board, &alice, None).await;
    assert_eq!(back["cards"][0]["title"], "Keep me");
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn finished_steps_wait_while_boards_are_off(pool: PgPool) {
    let api = Api::new(pool.clone()).await;
    let (alice, alice_id) = person(&pool, "alice").await;
    let p = project(&pool, &[(alice_id, "editor")]).await;
    let b = api
        .ok(
            Method::POST,
            &format!("/v1/projects/{p}/boards"),
            &alice,
            Some(json!({ "name": "Pipeline", "template": "pipeline" })),
        )
        .await;
    let base = format!(
        "/v1/projects/{p}/boards/{}",
        b["board"]["id"].as_str().unwrap()
    );
    let plan = column(&b, "Plan").to_owned();
    let build = column(&b, "Build").to_owned();
    let moved = api
        .ok(
            Method::POST,
            &format!("{base}/cards"),
            &alice,
            Some(json!({ "title": "Dark mode", "column": plan })),
        )
        .await;
    let id = moved["card"]["id"].as_str().unwrap().to_owned();
    let thread = moved["card"]["thread"]["id"].as_str().unwrap().to_owned();
    api.run(&thread, "running").await;
    api.run(&thread, "idle").await;

    let set = |on: bool| {
        sqlx::query("update auth.projects set boards = $2 where id = $1")
            .bind(p)
            .bind(on)
            .execute(&pool)
    };
    set(false).await.unwrap();
    advance_done(&api.state).await.unwrap();
    set(true).await.unwrap();
    let now = card(&api, &base, &alice, &id).await;
    assert_eq!(now["column"], json!(plan));
    assert_eq!(now["step"], "done");
    advance_done(&api.state).await.unwrap();
    assert_eq!(card(&api, &base, &alice, &id).await["column"], json!(build));
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn workflow_events_start_reopen_reset_and_advance_cards(pool: PgPool) {
    let api = Api::new(pool.clone()).await;
    let (alice, alice_id) = person(&pool, "alice").await;
    let p = project(&pool, &[(alice_id, "editor")]).await;
    let b = api
        .ok(
            Method::POST,
            &format!("/v1/projects/{p}/boards"),
            &alice,
            Some(json!({"name":"Workflow"})),
        )
        .await;
    let base = format!(
        "/v1/projects/{p}/boards/{}",
        b["board"]["id"].as_str().unwrap()
    );
    let work = column(&b, "In progress");
    let review = column(&b, "Review");
    let done = column(&b, "Done");
    api.ok(Method::PATCH, &format!("{base}/columns/{work}"), &alice, Some(json!({
        "step":{"prompt":"Investigate the task."},
        "events":{
            "on_enter":[{"type":"enable_plan_mode"},{"type":"reset_agent_context"},{"type":"set_session_mode","mode":"supervised"},{"type":"auto_start_agent"}],
            "on_exit":[{"type":"disable_plan_mode"}],
            "on_turn_complete":[{"type":"move_to_step","column":review}]
        }
    }))).await;
    api.ok(
        Method::PATCH,
        &format!("{base}/columns/{review}"),
        &alice,
        Some(json!({"events":{"on_turn_start":[{"type":"move_to_previous"}]}})),
    )
    .await;
    let created = api
        .ok(
            Method::POST,
            &format!("{base}/cards"),
            &alice,
            Some(json!({"title":"Investigate", "column":work})),
        )
        .await;
    assert!(created.get("step_error").is_none(), "{created}");
    let id = created["card"]["id"].as_str().unwrap();
    let thread = created["card"]["thread"]["id"].as_str().unwrap();
    let first = &api.calls("submit")[0];
    assert!(api.calls("create")[0].get("message").is_none());
    assert_eq!(first["workflow"]["plan_mode"], true);
    assert_eq!(first["workflow"]["reset_context"], true);
    assert_eq!(first["workflow"]["access"], "supervised");
    // The real sidecar acknowledges controls when the queued turn starts.
    sqlx::query("update boards.cards set workflow='{}' where id=$1::uuid")
        .bind(id)
        .execute(&pool)
        .await
        .unwrap();
    assert!(
        first["message"]
            .as_str()
            .unwrap()
            .contains("Investigate the task.")
    );
    api.run(thread, "running").await;
    api.run(thread, "idle").await;
    let (a, b) = tokio::join!(advance_done(&api.state), advance_done(&api.state));
    a.unwrap();
    b.unwrap();
    assert_eq!(card(&api, &base, &alice, id).await["column"], review);
    assert_eq!(api.calls("submit").len(), 1);

    // A user message supplies the turn after the move, without an extra auto-start.
    let message = json!({"message":"Consider caching too.","request_id":"reopen-1"});
    api.ok(
        Method::POST,
        &format!("/v1/threads/{thread}/messages"),
        &alice,
        Some(message.clone()),
    )
    .await;
    assert_eq!(card(&api, &base, &alice, id).await["column"], work);
    assert_eq!(api.calls("submit").len(), 2);
    assert_eq!(
        api.calls("submit")[1]["message"],
        "Investigate the task.\n\nConsider caching too."
    );
    assert_eq!(api.calls("submit")[1]["workflow"]["plan_mode"], true);
    api.ok(
        Method::POST,
        &format!("/v1/threads/{thread}/messages"),
        &alice,
        Some(message),
    )
    .await;
    assert_eq!(card(&api, &base, &alice, id).await["column"], work);
    assert_eq!(
        api.calls("submit")[2]["message"],
        api.calls("submit")[1]["message"]
    );

    api.ok(
        Method::PATCH,
        &format!("{base}/cards/{id}"),
        &alice,
        Some(json!({"column":done})),
    )
    .await;
    api.ok(
        Method::POST,
        &format!("/v1/threads/{thread}/messages"),
        &alice,
        Some(json!({"message":"Thanks","request_id":"done-1"})),
    )
    .await;
    assert_eq!(
        api.calls("submit").last().unwrap()["workflow"]["plan_mode"],
        false
    );
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn workflow_configuration_is_validated_and_empty_events_disable_automatic_steps(
    pool: PgPool,
) {
    let api = Api::new(pool.clone()).await;
    let (alice, alice_id) = person(&pool, "alice").await;
    let p = project(&pool, &[(alice_id, "editor")]).await;
    let b = api
        .ok(
            Method::POST,
            &format!("/v1/projects/{p}/boards"),
            &alice,
            Some(json!({"name":"Workflow"})),
        )
        .await;
    let base = format!(
        "/v1/projects/{p}/boards/{}",
        b["board"]["id"].as_str().unwrap()
    );
    let work = column(&b, "In progress");
    let review = column(&b, "Review");
    for events in [
        json!({"on_exit":[{"type":"auto_start_agent"}]}),
        json!({"on_turn_start":[{"type":"move_to_next"},{"type":"move_to_previous"}]}),
        json!({"on_enter":[{"type":"auto_start_agent"},{"type":"queue_run"}]}),
    ] {
        assert_eq!(
            api.call(
                Method::PATCH,
                &format!("{base}/columns/{work}"),
                &alice,
                Some(json!({"events":events}))
            )
            .await
            .0,
            StatusCode::BAD_REQUEST
        );
    }
    assert_eq!(api.call(Method::PATCH, &format!("{base}/columns/{work}"), &alice,
        Some(json!({"events":{"on_turn_complete":[{"type":"move_to_step","column":Uuid::now_v7()}]}}))).await.0, StatusCode::NOT_FOUND);
    api.ok(
        Method::PATCH,
        &format!("{base}/columns/{work}"),
        &alice,
        Some(json!({"events":{"on_turn_complete":[{"type":"move_to_step","column":review}]}})),
    )
    .await;
    assert_eq!(
        api.call(
            Method::DELETE,
            &format!("{base}/columns/{review}"),
            &alice,
            None
        )
        .await
        .0,
        StatusCode::CONFLICT
    );
    api.ok(
        Method::PATCH,
        &format!("{base}/columns/{work}"),
        &alice,
        Some(json!({"step":{"prompt":"Work"},"events":{}})),
    )
    .await;
    let draft = api
        .ok(
            Method::POST,
            &format!("{base}/cards"),
            &alice,
            Some(json!({"title":"Wait", "column":work})),
        )
        .await;
    assert!(draft["card"].get("thread").is_none());
    assert!(api.calls("create").is_empty());
    // Null restores the existing step behavior.
    api.ok(
        Method::PATCH,
        &format!("{base}/columns/{work}"),
        &alice,
        Some(json!({"events":null})),
    )
    .await;
    api.ok(
        Method::POST,
        &format!("{base}/cards"),
        &alice,
        Some(json!({"title":"Run", "column":work})),
    )
    .await;
    assert_eq!(api.calls("create").len(), 1);
    api.ok(Method::PATCH, &format!("{base}/columns/{work}"), &alice,
        Some(json!({"events":{"on_enter":[{"type":"queue_run","prompt":"Use this queued prompt."}]}}))).await;
    api.ok(
        Method::POST,
        &format!("{base}/cards"),
        &alice,
        Some(json!({"title":"Queued", "column":work})),
    )
    .await;
    assert!(
        api.calls("submit").last().unwrap()["message"]
            .as_str()
            .unwrap()
            .contains("Use this queued prompt.")
    );
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn workflow_moves_respect_review_gates_and_completion_without_a_prompt(pool: PgPool) {
    let api = Api::new(pool.clone()).await;
    let (alice, alice_id) = person(&pool, "alice").await;
    let (bob, bob_id) = person(&pool, "bob").await;
    let p = project(&pool, &[(alice_id, "editor"), (bob_id, "editor")]).await;
    let b = api
        .ok(
            Method::POST,
            &format!("/v1/projects/{p}/boards"),
            &alice,
            Some(json!({"name":"Workflow"})),
        )
        .await;
    let base = format!(
        "/v1/projects/{p}/boards/{}",
        b["board"]["id"].as_str().unwrap()
    );
    let review = column(&b, "Review");
    let done = column(&b, "Done");
    api.ok(Method::PATCH, &format!("{base}/columns/{review}"), &alice, Some(json!({
        "gate":{"required":1},
        "events":{"on_turn_start":[{"type":"move_to_previous"}],"on_turn_complete":[{"type":"move_to_step","column":done}]}
    }))).await;
    let draft = api
        .ok(
            Method::POST,
            &format!("{base}/cards"),
            &alice,
            Some(json!({"title":"Review"})),
        )
        .await;
    let id = draft["card"]["id"].as_str().unwrap();
    let started = api
        .ok(
            Method::POST,
            &format!("{base}/cards/{id}/start"),
            &alice,
            None,
        )
        .await;
    let thread = started["card"]["thread"]["id"].as_str().unwrap();
    api.ok(
        Method::PATCH,
        &format!("{base}/cards/{id}"),
        &alice,
        Some(json!({"column":review})),
    )
    .await;
    assert_eq!(
        api.call(
            Method::POST,
            &format!("/v1/threads/{thread}/messages"),
            &alice,
            Some(json!({"message":"More work","request_id":"gate-held"}))
        )
        .await
        .0,
        StatusCode::CONFLICT
    );
    assert!(api.calls("submit").is_empty());
    api.ok(
        Method::POST,
        &format!("{base}/cards/{id}/review"),
        &bob,
        Some(json!({"decision":"approve"})),
    )
    .await;
    assert_eq!(card(&api, &base, &alice, id).await["column"], done);
    // Any turn can trigger an explicit completion action, even without a step prompt.
    api.ok(Method::PATCH, &format!("{base}/columns/{done}"), &alice,
        Some(json!({"events":{"on_turn_complete":[{"type":"move_to_previous"},{"type":"disable_plan_mode"}]}}))).await;
    api.run(thread, "running").await;
    api.run(thread, "idle").await;
    advance_done(&api.state).await.unwrap();
    assert_eq!(card(&api, &base, &alice, id).await["column"], review);
}
