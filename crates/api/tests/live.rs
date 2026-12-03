//! Live updates (docs/board-automation.md §2) on real Postgres (`just test`):
//! changes to boards, threads, pins and pull requests reach org streams on
//! any apid, only for people who can view the project, and a person's pins
//! only them.

use std::time::Duration;

use anastro_api::{AppState, ServeOptions, app};
use anastro_db::PgPool;
use anastro_iroh_transport::{Peer, SecretKey};
use axum::Router;
use axum::body::{Body, BodyDataStream};
use axum::http::{Method, Request, StatusCode};
use futures::StreamExt;
use serde_json::{Value, json};
use tower::ServiceExt;
use uuid::Uuid;

fn node(pool: &PgPool) -> Router {
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
    app(
        AppState {
            db: Some(pool.clone().into()),
            ..Default::default()
        },
        ServeOptions { ui_dir: None },
    )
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

async fn project(pool: &PgPool, org: Uuid, name: &str, members: &[(Uuid, &str)]) -> Uuid {
    let project = Uuid::now_v7();
    sqlx::query("insert into auth.projects (id, org_id, name, boards) values ($1, $2, $3, true)")
        .bind(project)
        .bind(org)
        .bind(name)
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

async fn thread(pool: &PgPool, project: Uuid, by: Uuid) -> Uuid {
    let id = Uuid::now_v7();
    sqlx::query(
        "insert into threads.threads (id, project_id, title, acting_as, created_by, access) \
         values ($1, $2, 'Fix it', $3, $3, 'supervised')",
    )
    .bind(id)
    .bind(project)
    .bind(by)
    .execute(pool)
    .await
    .unwrap();
    id
}

/// An open `GET /v1/orgs/{org}/events`, read event by event.
struct Stream {
    body: BodyDataStream,
    buf: String,
}

impl Stream {
    async fn open(app: &Router, org: Uuid, who: &Peer) -> Self {
        let mut req = Request::builder()
            .method(Method::GET)
            .uri(format!("/v1/orgs/{org}/events"))
            .body(Body::empty())
            .unwrap();
        req.extensions_mut().insert(Peer(who.0));
        let res = app.clone().oneshot(req).await.unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        let mut s = Self {
            body: res.into_body().into_data_stream(),
            buf: String::new(),
        };
        assert_eq!(s.next().await.unwrap().0, "ready");
        s
    }

    /// The next event (name and data), or none within two seconds.
    async fn next(&mut self) -> Option<(String, Value)> {
        loop {
            if let Some(end) = self.buf.find("\n\n") {
                let frame: String = self.buf.drain(..end + 2).collect();
                let (mut name, mut data) = (String::new(), String::new());
                for line in frame.lines() {
                    if let Some(v) = line.strip_prefix("event: ") {
                        name = v.into();
                    } else if let Some(v) = line.strip_prefix("data: ") {
                        data = v.into();
                    }
                }
                if name.is_empty() {
                    continue;
                }
                return Some((name, serde_json::from_str(&data).unwrap_or_default()));
            }
            let chunk = tokio::time::timeout(Duration::from_secs(2), self.body.next())
                .await
                .ok()??
                .ok()?;
            self.buf.push_str(&String::from_utf8_lossy(&chunk));
        }
    }

    /// The next event of `kind` naming `project`, skipping others.
    async fn expect(&mut self, kind: &str, project: Uuid) -> Value {
        loop {
            let (name, data) = self
                .next()
                .await
                .unwrap_or_else(|| panic!("no {kind} hint for {project}"));
            if name == kind && data["project"] == json!(project) {
                return data;
            }
        }
    }
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn hints_reach_people_who_can_view_the_project_on_any_node(pool: PgPool) {
    let (one, two) = (node(&pool), node(&pool));
    let (alice, alice_id) = person(&pool, "alice").await;
    let (bob, bob_id) = person(&pool, "bob").await;
    let (vic, vic_id) = person(&pool, "vic").await;
    let (_, stranger_id) = person(&pool, "stranger").await;
    let org = Uuid::now_v7();
    sqlx::query("insert into auth.orgs (id, name) values ($1, 'acme')")
        .bind(org)
        .execute(&pool)
        .await
        .unwrap();
    for u in [alice_id, bob_id, vic_id, stranger_id] {
        sqlx::query(
            "insert into auth.org_members (org_id, user_id, role) values ($1, $2, 'member')",
        )
        .bind(org)
        .bind(u)
        .execute(&pool)
        .await
        .unwrap();
    }
    let api = project(
        &pool,
        org,
        "api",
        &[(alice_id, "editor"), (bob_id, "viewer")],
    )
    .await;
    let web = project(&pool, org, "web", &[(vic_id, "editor")]).await;

    let mut a = Stream::open(&one, org, &alice).await;
    let mut b = Stream::open(&two, org, &bob).await;
    let mut v = Stream::open(&two, org, &vic).await;

    // A board made through node one reaches alice there and bob on node two.
    let mut req = Request::builder()
        .method(Method::POST)
        .uri(format!("/v1/projects/{api}/boards"))
        .header("content-type", "application/json")
        .body(Body::from(json!({"name": "Release"}).to_string()))
        .unwrap();
    req.extensions_mut().insert(Peer(alice.0));
    let res = one.clone().oneshot(req).await.unwrap();
    assert_eq!(res.status(), StatusCode::CREATED);
    let board = a.expect("board", api).await["ids"][0].clone();
    assert!(board.is_string());
    assert_eq!(b.expect("board", api).await["ids"][0], board);

    // A thread, its run, a pin and a pull request.
    let t = thread(&pool, api, alice_id).await;
    assert_eq!(a.expect("threads", api).await["ids"], json!([t]));
    let session = Uuid::now_v7();
    sqlx::query("insert into pi.sessions (id) values ($1)")
        .bind(session)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query(
        "insert into pi.threads (thread_id, session_id, conversation_id, project_id, access) \
         values ($1, $2, 1, $3, 'supervised')",
    )
    .bind(t)
    .bind(session)
    .bind(api)
    .execute(&pool)
    .await
    .unwrap();
    assert_eq!(b.expect("threads", api).await["ids"], json!([t]));
    sqlx::query("update pi.threads set status = 'running' where thread_id = $1")
        .bind(t)
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(b.expect("threads", api).await["ids"], json!([t]));

    // Bob's pin is bob's alone.
    sqlx::query("insert into threads.thread_user_state (user_id, thread_id, pinned_at) values ($1, $2, now())")
        .bind(bob_id)
        .bind(t)
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(b.expect("thread-state", api).await["ids"], json!([t]));
    sqlx::query(
        "insert into threads.pull_requests (thread_id, repo, number, source) values ($1, 'acme/api', 7, 'manual')",
    )
    .bind(t)
    .execute(&pool)
    .await
    .unwrap();
    // Alice's next hint after the thread's is the pull request: no pin of bob's between.
    loop {
        let (name, data) = a.next().await.expect("alice's hints");
        assert_ne!(name, "thread-state", "{data}");
        if name == "pull-requests" {
            assert_eq!(data["ids"], json!([t]));
            break;
        }
    }

    // Vic can't view api: the first hint he gets is web's.
    let w = thread(&pool, web, vic_id).await;
    let (name, data) = v.next().await.expect("vic's hint");
    assert_eq!(
        (name.as_str(), &data["project"], &data["ids"]),
        ("threads", &json!(web), &json!([w]))
    );

    // A board notice is its person's alone, even about a project they can't view.
    let n = Uuid::now_v7();
    sqlx::query(
        "insert into boards.notices (id, user_id, project_id, kind, title, link, dedupe) \
         values ($1, $2, $3, 'trigger_failed', 'Trigger nightly failed', '/x', 'd1')",
    )
    .bind(n)
    .bind(vic_id)
    .bind(api)
    .execute(&pool)
    .await
    .unwrap();
    let (name, data) = v.next().await.expect("vic's notice");
    assert_eq!((name.as_str(), &data["ids"]), ("notices", &json!([n])));
    let t2 = thread(&pool, api, alice_id).await;
    loop {
        let (name, data) = a.next().await.expect("alice's hints");
        assert_ne!(name, "notices", "{data}");
        if name == "threads" && data["ids"] == json!([t2]) {
            break;
        }
    }
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn only_org_members_open_a_stream(pool: PgPool) {
    let app = node(&pool);
    let (stranger, _) = person(&pool, "stranger").await;
    let org = Uuid::now_v7();
    sqlx::query("insert into auth.orgs (id, name) values ($1, 'acme')")
        .bind(org)
        .execute(&pool)
        .await
        .unwrap();
    let mut req = Request::builder()
        .uri(format!("/v1/orgs/{org}/events"))
        .body(Body::empty())
        .unwrap();
    req.extensions_mut().insert(Peer(stranger.0));
    let res = app.oneshot(req).await.unwrap();
    assert!(
        matches!(res.status(), StatusCode::FORBIDDEN | StatusCode::NOT_FOUND),
        "{}",
        res.status()
    );
}
