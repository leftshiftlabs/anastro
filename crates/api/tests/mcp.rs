//! Remote MCP servers end to end on real Postgres (§19.9): adding servers,
//! users connecting with OAuth through `apid`'s callback, refreshes, and
//! threads listing and calling tools as their acting-as user, against the
//! fake MCP and authorization servers.

use std::sync::Arc;

use anastro_api::cluster::integrations::{Integrations, PURPOSE};
use anastro_api::{AppState, ServeOptions, app};
use anastro_db::{Db, PgPool};
use anastro_integrations::mcp::fake::{Auth, FakeMcp};
use anastro_integrations::seal::Kek;
use anastro_iroh_transport::{EndpointId, Peer, SecretKey};
use axum::Router;
use axum::body::Body;
use axum::http::{HeaderMap, Method, Request, StatusCode};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tower::ServiceExt;
use uuid::Uuid;

const HOST: &str = "localhost:7480";

struct Cluster {
    pool: PgPool,
    db: Db,
    api: Router,
    org: Uuid,
    project: Uuid,
    other_project: Uuid,
    /// Org owner.
    alice: EndpointId,
    /// Org member, project editor.
    bob: (Uuid, EndpointId),
    /// Org member, project editor, never connects.
    carol: (Uuid, EndpointId),
}

#[derive(Default)]
struct Call<'a> {
    peer: Option<EndpointId>,
    body: Option<Value>,
    bearer: Option<&'a str>,
    cookie: Option<&'a str>,
}

async fn user(pool: &PgPool, name: &str) -> (Uuid, EndpointId) {
    let key = SecretKey::generate().public();
    let mut tx = pool.begin().await.unwrap();
    let id = anastro_db::auth::create_user(&mut tx, name, None)
        .await
        .unwrap();
    anastro_db::auth::add_device(&mut tx, id, &key.to_string(), name, None)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    (id, key)
}

impl Cluster {
    async fn new(pool: PgPool) -> Self {
        let _ = rustls::crypto::ring::default_provider().install_default();
        let db = Db::from(pool.clone());
        let alice = user(&pool, "alice").await;
        let bob = user(&pool, "bob").await;
        let carol = user(&pool, "carol").await;
        let (org, project, other_project) = (Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7());
        sqlx::query("insert into auth.orgs (id, name) values ($1, 'acme')")
            .bind(org)
            .execute(&pool)
            .await
            .unwrap();
        for (p, name) in [(project, "api"), (other_project, "web")] {
            sqlx::query("insert into auth.projects (id, org_id, name) values ($1, $2, $3)")
                .bind(p)
                .bind(org)
                .bind(name)
                .execute(&pool)
                .await
                .unwrap();
        }
        for (u, role) in [(alice.0, "owner"), (bob.0, "member"), (carol.0, "member")] {
            sqlx::query("insert into auth.org_members (org_id, user_id, role) values ($1, $2, $3)")
                .bind(org)
                .bind(u)
                .bind(role)
                .execute(&pool)
                .await
                .unwrap();
        }
        for u in [bob.0, carol.0] {
            sqlx::query(
                "insert into auth.project_members (project_id, user_id, role) values ($1, $2, 'editor')",
            )
            .bind(project)
            .bind(u)
            .execute(&pool)
            .await
            .unwrap();
        }
        let state = AppState {
            db: Some(db.clone()),
            integrations: Some(Arc::new(
                Integrations::new(Kek::generate(PURPOSE)).with_mcp_http(),
            )),
            ..Default::default()
        };
        Self {
            api: app(state, ServeOptions { ui_dir: None }),
            pool,
            db,
            org,
            project,
            other_project,
            alice: alice.1,
            bob,
            carol,
        }
    }

    async fn send(
        &self,
        method: Method,
        path: &str,
        c: Call<'_>,
    ) -> (StatusCode, HeaderMap, Value) {
        let mut req = Request::builder()
            .method(method)
            .uri(path)
            .header("host", HOST);
        if c.body.is_some() {
            req = req.header("content-type", "application/json");
        }
        if let Some(t) = c.bearer {
            req = req.header("authorization", format!("Bearer {t}"));
        }
        if let Some(cookie) = c.cookie {
            req = req.header("cookie", cookie);
        }
        let mut req = req
            .body(c.body.map_or(Body::empty(), |b| Body::from(b.to_string())))
            .unwrap();
        if let Some(id) = c.peer {
            req.extensions_mut().insert(Peer(id));
        }
        let res = self.api.clone().oneshot(req).await.unwrap();
        let status = res.status();
        let headers = res.headers().clone();
        let bytes = res.into_body().collect().await.unwrap().to_bytes();
        (
            status,
            headers,
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        )
    }

    async fn call(
        &self,
        method: Method,
        path: &str,
        who: EndpointId,
        body: Option<Value>,
    ) -> (StatusCode, Value) {
        let (s, _, v) = self
            .send(
                method,
                path,
                Call {
                    peer: Some(who),
                    body,
                    ..Default::default()
                },
            )
            .await;
        (s, v)
    }

    async fn ok(&self, method: Method, path: &str, who: EndpointId, body: Option<Value>) -> Value {
        let (status, v) = self.call(method, path, who, body).await;
        assert!(status.is_success(), "{path}: {status} {v}");
        v
    }

    async fn add(&self, body: Value) -> (StatusCode, Value) {
        self.call(
            Method::POST,
            &format!("/v1/orgs/{}/mcp-servers", self.org),
            self.alice,
            Some(body),
        )
        .await
    }

    async fn servers(&self, who: EndpointId) -> Value {
        self.ok(Method::GET, "/v1/orgs/acme/mcp-servers", who, None)
            .await
    }

    /// A thread in `project` acting as `user`, and its token.
    async fn thread(&self, project: Uuid, user: Uuid) -> (Uuid, String) {
        let t = anastro_db::threads::create(
            &self.db,
            anastro_db::threads::NewThread {
                project_id: project,
                title: "t",
                user,
                access: "supervised",
                model: None,
                forked_from: None,
                side_of: None,
            },
        )
        .await
        .unwrap()
        .id;
        let (token, _) = anastro_db::threads::mint_token(&self.db, t)
            .await
            .unwrap()
            .unwrap();
        (t, token)
    }

    async fn as_thread(
        &self,
        method: Method,
        path: &str,
        token: &str,
        body: Option<Value>,
    ) -> (StatusCode, Value) {
        let (s, _, v) = self
            .send(
                method,
                path,
                Call {
                    bearer: Some(token),
                    body,
                    ..Default::default()
                },
            )
            .await;
        (s, v)
    }

    async fn events(&self, type_: &str) -> i64 {
        sqlx::query_scalar("select count(*) from core.events where type = $1")
            .bind(type_)
            .fetch_one(&self.pool)
            .await
            .unwrap()
    }
}

/// Follow an authorization URL at the fake, which approves at once: the
/// callback path and query it sends the browser back to.
async fn authorize(url: &str) -> String {
    let res = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap()
        .get(url)
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 303, "{url}");
    let to = res.headers()["location"].to_str().unwrap();
    let to = to
        .strip_prefix(&format!("http://{HOST}"))
        .unwrap_or_else(|| panic!("back to {to}"));
    to.to_owned()
}

fn location(h: &HeaderMap) -> String {
    h["location"].to_str().unwrap().to_owned()
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn admins_add_servers_and_users_connect_with_oauth(pool: PgPool) {
    let c = Cluster::new(pool).await;
    let fake = FakeMcp::start(Auth::OAuth).await;

    let probe = c
        .ok(
            Method::POST,
            "/v1/orgs/acme/mcp-servers/probe",
            c.alice,
            Some(json!({ "url": fake.mcp_url() })),
        )
        .await;
    assert_eq!(
        (
            &probe["auth_required"],
            &probe["oauth"],
            &probe["registration"],
            &probe["suggested_auth"]
        ),
        (&json!(true), &json!(true), &json!(true), &json!("oauth")),
        "{probe}"
    );
    assert_eq!(probe["issuer"], format!("{}/as", fake.url));

    // Members don't add servers, nor probe them.
    let (status, _) = c
        .call(
            Method::POST,
            &format!("/v1/orgs/{}/mcp-servers", c.org),
            c.bob.1,
            Some(json!({ "name": "fake", "url": fake.mcp_url() })),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(
        c.add(json!({ "name": "Fake!", "url": fake.mcp_url() }))
            .await
            .0,
        StatusCode::BAD_REQUEST
    );
    let (status, server) = c
        .add(json!({ "name": "fake", "url": fake.mcp_url() }))
        .await;
    assert_eq!(status, StatusCode::CREATED, "{server}");
    assert_eq!(server["auth"], "oauth");
    assert_eq!(server["status"], "not_connected");
    assert_eq!(
        c.add(json!({ "name": "fake", "url": fake.mcp_url() }))
            .await
            .0,
        StatusCode::CONFLICT
    );
    assert_eq!(c.events("mcp.server_added").await, 1);
    let id = server["id"].as_str().unwrap().to_owned();

    // Bob connects: apid registers itself, and the fake approves at once.
    fake.state.lock().unwrap().next_subject = "bob".into();
    let auth = c
        .ok(
            Method::POST,
            &format!("/v1/mcp-servers/{id}/connect"),
            c.bob.1,
            Some(json!({})),
        )
        .await;
    assert_eq!(
        auth["redirect_uri"],
        format!("http://{HOST}/v1/mcp/oauth/callback")
    );
    assert_eq!(fake.state.lock().unwrap().clients.len(), 1);
    let back = authorize(auth["authorization_url"].as_str().unwrap()).await;
    assert!(back.starts_with("/v1/mcp/oauth/callback?code="), "{back}");
    let (status, headers, _) = c.send(Method::GET, &back, Call::default()).await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    assert_eq!(location(&headers), "/settings/mcp?mcp_connected=fake");
    assert_eq!(
        fake.state.lock().unwrap().resources,
        vec![fake.mcp_url()],
        "the resource indicator is the server"
    );
    // A state is single-use.
    let (_, headers, _) = c.send(Method::GET, &back, Call::default()).await;
    assert!(location(&headers).contains("mcp_error=that+authorization+expired"));
    assert_eq!(c.events("mcp.connected").await, 1);

    let bob_view = c.servers(c.bob.1).await;
    assert_eq!(bob_view[0]["status"], "connected", "{bob_view}");
    assert_eq!(c.servers(c.carol.1).await[0]["status"], "not_connected");
    let tools = c
        .ok(
            Method::GET,
            &format!("/v1/mcp-servers/{id}/tools"),
            c.bob.1,
            None,
        )
        .await;
    assert_eq!(tools[0]["name"], "mcp__fake__echo");
    assert_eq!(tools[1]["annotations"]["readOnlyHint"], true);
    let (status, problem) = c
        .call(
            Method::GET,
            &format!("/v1/mcp-servers/{id}/tools"),
            c.carol.1,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{problem}");

    // No token is stored in the clear.
    let tokens: Vec<String> = fake.state.lock().unwrap().access.keys().cloned().collect();
    let rows: Vec<Vec<u8>> =
        sqlx::query_scalar("select ciphertext from integrations.mcp_connections")
            .fetch_all(&c.pool)
            .await
            .unwrap();
    for t in &tokens {
        assert!(
            !rows
                .iter()
                .any(|r| r.windows(t.len()).any(|w| w == t.as_bytes()))
        );
    }

    // A thread acting as bob uses bob's connection; one acting as carol can't.
    let (t, token) = c.thread(c.project, c.bob.0).await;
    let (status, list) = c
        .as_thread(
            Method::GET,
            &format!("/v1/threads/{t}/mcp/tools"),
            &token,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{list}");
    assert_eq!(list["tools"].as_array().unwrap().len(), 2);
    assert_eq!(list["tools"][0]["server"], "fake");
    assert_eq!(list["tools"][0]["tool"], "echo");
    let call = |tool: &'static str, args: Value| {
        let (c, token) = (&c, token.clone());
        async move {
            c.as_thread(
                Method::POST,
                &format!("/v1/threads/{t}/mcp/call"),
                &token,
                Some(json!({ "server": "fake", "tool": tool, "arguments": args })),
            )
            .await
        }
    };
    let (status, r) = call("whoami", json!({})).await;
    assert_eq!(status, StatusCode::OK, "{r}");
    assert_eq!(r["content"][0]["text"], "bob");
    assert_eq!(r["structured_content"]["subject"], "bob");
    assert_eq!(r["is_error"], false);
    let (_, r) = call("nope", json!({})).await;
    assert_eq!(r["is_error"], true);
    assert_eq!(c.events("mcp.tool_called").await, 2);
    // People don't call a thread's tools.
    let (status, _) = c
        .call(
            Method::POST,
            &format!("/v1/threads/{t}/mcp/call"),
            c.bob.1,
            Some(json!({ "server": "fake", "tool": "echo" })),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    let (ct, carol_token) = c.thread(c.project, c.carol.0).await;
    let (_, list) = c
        .as_thread(
            Method::GET,
            &format!("/v1/threads/{ct}/mcp/tools"),
            &carol_token,
            None,
        )
        .await;
    assert_eq!(list["tools"], json!([]));
    assert_eq!(list["unavailable"][0]["server"], "fake");
    assert!(
        list["unavailable"][0]["reason"]
            .as_str()
            .unwrap()
            .contains("connect it in Settings")
    );

    // A token the server stops taking is refreshed once, and the call goes on.
    fake.expire_access();
    let (status, r) = call("echo", json!({ "text": "again" })).await;
    assert_eq!(status, StatusCode::OK, "{r}");
    assert_eq!(r["content"][0]["text"], "again");
    assert_eq!(fake.state.lock().unwrap().refreshes, 1);

    // A refused refresh leaves the connection needing authorization.
    fake.expire_access();
    fake.state.lock().unwrap().refuse_refresh = true;
    let (status, problem) = call("echo", json!({ "text": "x" })).await;
    assert_eq!(status, StatusCode::CONFLICT, "{problem}");
    assert!(problem["detail"].as_str().unwrap().contains("reconnect"));
    assert_eq!(c.servers(c.bob.1).await[0]["status"], "needs_auth");
    assert_eq!(c.events("mcp.needs_auth").await, 1);

    // Reconnecting reuses the registered client.
    fake.state.lock().unwrap().refuse_refresh = false;
    let auth = c
        .ok(
            Method::POST,
            &format!("/v1/mcp-servers/{id}/connect"),
            c.bob.1,
            Some(json!({ "return_to": "/settings/mcp?x=1" })),
        )
        .await;
    let back = authorize(auth["authorization_url"].as_str().unwrap()).await;
    let (_, headers, _) = c.send(Method::GET, &back, Call::default()).await;
    assert_eq!(location(&headers), "/settings/mcp?x=1&mcp_connected=fake");
    assert_eq!(fake.state.lock().unwrap().clients.len(), 1);
    assert_eq!(
        call("echo", json!({ "text": "ok" })).await.0,
        StatusCode::OK
    );

    c.ok(
        Method::DELETE,
        &format!("/v1/mcp-servers/{id}/connection"),
        c.bob.1,
        None,
    )
    .await;
    assert_eq!(c.servers(c.bob.1).await[0]["status"], "not_connected");
    assert_eq!(
        call("echo", json!({ "text": "x" })).await.0,
        StatusCode::CONFLICT
    );
    // Its tokens are revoked at the authorization server too.
    {
        let st = fake.state.lock().unwrap();
        let hints: Vec<&str> = st.revoked.iter().map(|(_, h)| h.as_str()).collect();
        assert_eq!(hints, ["refresh_token", "access_token"]);
        assert!(
            st.revoked
                .iter()
                .all(|(t, _)| !st.access.contains_key(t) && !st.refresh.contains_key(t))
        );
    }

    assert_eq!(
        c.call(
            Method::DELETE,
            &format!("/v1/mcp-servers/{id}"),
            c.bob.1,
            None
        )
        .await
        .0,
        StatusCode::FORBIDDEN
    );
    c.ok(
        Method::DELETE,
        &format!("/v1/mcp-servers/{id}"),
        c.alice,
        None,
    )
    .await;
    assert_eq!(c.servers(c.alice).await, json!([]));
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn header_servers_and_project_restrictions(pool: PgPool) {
    let c = Cluster::new(pool).await;
    let fake = FakeMcp::start(Auth::Header("Bearer org-key".into())).await;
    let open = FakeMcp::start(Auth::None).await;

    let (status, problem) = c
        .add(json!({ "name": "keyed", "url": fake.mcp_url() }))
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{problem}");
    let (status, problem) = c
        .add(json!({
            "name": "keyed",
            "url": fake.mcp_url(),
            "header": { "name": "Authorization", "value": "Bearer wrong" },
        }))
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{problem}");
    let (status, s) = c
        .add(json!({
            "name": "keyed",
            "url": fake.mcp_url(),
            "header": { "name": "Authorization", "value": "Bearer org-key" },
        }))
        .await;
    assert_eq!(status, StatusCode::CREATED, "{s}");
    assert_eq!(
        (&s["auth"], &s["status"]),
        (&json!("header"), &json!("ready"))
    );
    let (status, s) = c
        .add(json!({ "name": "web-only", "url": open.mcp_url(), "projects": ["web"] }))
        .await;
    assert_eq!(status, StatusCode::CREATED, "{s}");
    assert_eq!(s["auth"], "none");
    assert_eq!(s["projects"], json!([c.other_project]));
    assert_eq!(
        c.add(json!({ "name": "x", "url": open.mcp_url(), "projects": ["nope"] }))
            .await
            .0,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        c.add(json!({ "name": "x", "url": "ftp://example.com" }))
            .await
            .0,
        StatusCode::BAD_REQUEST
    );

    // The header is the org's: every thread of the project uses it, and
    // `web-only` isn't this project's.
    let (t, token) = c.thread(c.project, c.carol.0).await;
    let (_, list) = c
        .as_thread(
            Method::GET,
            &format!("/v1/threads/{t}/mcp/tools"),
            &token,
            None,
        )
        .await;
    let names: Vec<&str> = list["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["mcp__keyed__echo", "mcp__keyed__whoami"], "{list}");
    let (status, r) = c
        .as_thread(
            Method::POST,
            &format!("/v1/threads/{t}/mcp/call"),
            &token,
            Some(json!({ "server": "keyed", "tool": "echo", "arguments": { "text": "hi" } })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{r}");
    assert_eq!(r["content"][0]["text"], "hi");
    let (status, _) = c
        .as_thread(
            Method::POST,
            &format!("/v1/threads/{t}/mcp/call"),
            &token,
            Some(json!({ "server": "web-only", "tool": "echo", "arguments": { "text": "hi" } })),
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    // Tool lists are kept a minute.
    let lists = fake.state.lock().unwrap().lists;
    c.as_thread(
        Method::GET,
        &format!("/v1/threads/{t}/mcp/tools"),
        &token,
        None,
    )
    .await;
    assert_eq!(fake.state.lock().unwrap().lists, lists);
    // Header and none servers need no connection.
    let (status, _) = c
        .call(
            Method::POST,
            &format!("/v1/mcp-servers/{}/connect", s["id"].as_str().unwrap()),
            c.bob.1,
            Some(json!({})),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

/// `anastro_session=…` from a response's `Set-Cookie`s.
fn cookie(headers: &HeaderMap, name: &str) -> Option<String> {
    headers
        .get_all("set-cookie")
        .iter()
        .filter_map(|v| v.to_str().ok())
        .filter_map(|v| v.split(';').next())
        .find(|kv| kv.starts_with(&format!("{name}=")))
        .map(str::to_owned)
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn a_browser_finishes_the_authorization_it_started(pool: PgPool) {
    let c = Cluster::new(pool).await;
    let fake = FakeMcp::start(Auth::OAuth).await;
    let (_, s) = c
        .add(json!({ "name": "fake", "url": fake.mcp_url() }))
        .await;
    let id = s["id"].as_str().unwrap().to_owned();

    // Bob signs a browser in with a code his device approves.
    let (_, _, login) = c
        .send(
            Method::POST,
            "/v1/auth/web-logins",
            Call {
                body: Some(json!({ "name": "Chrome" })),
                ..Default::default()
            },
        )
        .await;
    c.ok(
        Method::POST,
        "/v1/auth/web-logins/approve",
        c.bob.1,
        Some(json!({ "code": login["code"] })),
    )
    .await;
    let (_, headers, _) = c
        .send(
            Method::POST,
            "/v1/auth/web-logins/complete",
            Call {
                body: Some(json!({ "secret": login["secret"] })),
                ..Default::default()
            },
        )
        .await;
    let session = cookie(&headers, "anastro_session").unwrap();

    let (status, headers, auth) = c
        .send(
            Method::POST,
            &format!("/v1/mcp-servers/{id}/connect"),
            Call {
                cookie: Some(&session),
                body: Some(json!({})),
                ..Default::default()
            },
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{auth}");
    let binding = cookie(&headers, "anastro_mcp_oauth").unwrap();
    let set = headers["set-cookie"].to_str().unwrap();
    assert!(
        set.contains("Path=/v1/mcp/oauth/callback") && set.contains("SameSite=Lax"),
        "{set}"
    );
    let back = authorize(auth["authorization_url"].as_str().unwrap()).await;

    // Another browser can't finish it, and it's used up.
    let (_, headers, _) = c.send(Method::GET, &back, Call::default()).await;
    assert!(
        location(&headers).contains("another+browser"),
        "{}",
        location(&headers)
    );
    let auth = c
        .send(
            Method::POST,
            &format!("/v1/mcp-servers/{id}/connect"),
            Call {
                cookie: Some(&session),
                body: Some(json!({})),
                ..Default::default()
            },
        )
        .await;
    let binding2 = cookie(&auth.1, "anastro_mcp_oauth").unwrap();
    assert_ne!(binding, binding2);
    let back = authorize(auth.2["authorization_url"].as_str().unwrap()).await;
    let (_, headers, _) = c
        .send(
            Method::GET,
            &back,
            Call {
                cookie: Some(&binding2),
                ..Default::default()
            },
        )
        .await;
    assert_eq!(location(&headers), "/settings/mcp?mcp_connected=fake");
    assert!(
        cookie(&headers, "anastro_mcp_oauth").is_some_and(|c| c == "anastro_mcp_oauth="),
        "the binding is dropped"
    );
}
