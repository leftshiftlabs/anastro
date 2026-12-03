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

const HOOKS: &str = "https://hooks.example.test";
const HOST: &str = "0123456789abcdef0123456789abcdef.anastro.localhost:7480";

struct Cluster {
    pool: PgPool,
    state: AppState,
    /// The tunnel's hooks listener (§11.5), for `new_tunnel`.
    hooks: Router,
    db: Db,
    api: Router,
    host: &'static str,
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
    host: Option<&'a str>,
    origin: Option<&'a str>,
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
        Self::build(pool, None).await
    }

    /// With the tunnel on: providers redirect to the hooks hostname.
    async fn new_tunnel(pool: PgPool) -> Self {
        Self::build(pool, Some(HOOKS)).await
    }

    async fn build(pool: PgPool, public_url: Option<&str>) -> Self {
        let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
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
            inference: Some(Arc::new(
                anastro_api::cluster::inference::Inference::new(
                    anastro_inference::Kek::generate(),
                    anastro_inference::Signer::generate(),
                )
                .with_http_base_urls(true),
            )),
            integrations: Some(Arc::new(
                Integrations::new(Kek::generate(PURPOSE))
                    .with_mcp_http()
                    .with_public_url(public_url.map(str::to_owned)),
            )),
            ..Default::default()
        };
        let host = HOST;
        Self {
            hooks: anastro_api::hooks::app(state.clone(), None),
            api: app(state.clone(), ServeOptions { ui_dir: None }),
            state,
            pool,
            db,
            host,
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
            .header("host", c.host.unwrap_or(self.host));
        if c.body.is_some() {
            req = req.header("content-type", "application/json");
        }
        if let Some(t) = c.bearer {
            req = req.header("authorization", format!("Bearer {t}"));
        }
        if let Some(origin) = c.origin {
            req = req.header("origin", origin);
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
    assert!(auth["redirect_uri"].as_str().unwrap().starts_with(&format!(
        "http://{HOST}/v1/mcp/oauth/callback?mcp_server={id}&mcp_issuer="
    )));
    assert_eq!(fake.state.lock().unwrap().clients.len(), 1);
    let back = authorize(auth["authorization_url"].as_str().unwrap()).await;
    assert!(
        back.starts_with("/v1/mcp/oauth/callback?mcp_server="),
        "{back}"
    );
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

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn org_sealing_waits_for_every_node_then_moves_older_values(pool: PgPool) {
    use anastro_api::cluster::integrations::{SEAL_FORMAT, rewrap_once};
    use anastro_db::integrations::record_seal_reader;
    let c = Cluster::new(pool).await;
    let fake = FakeMcp::start(Auth::Header("Bearer org-key".into())).await;
    // Two control-plane nodes; only cp1 runs (and has blessed) this release.
    for (name, key) in [("cp1", "node-a"), ("cp2", "node-b")] {
        anastro_db::auth::register_node(&c.db, name, key)
            .await
            .unwrap();
    }
    assert!(
        record_seal_reader(&c.db, "cp1", "node-a", SEAL_FORMAT)
            .await
            .unwrap()
    );
    assert!(
        !record_seal_reader(&c.db, "cp9", "node-z", SEAL_FORMAT)
            .await
            .unwrap(),
        "not a registered node"
    );
    assert!(
        !record_seal_reader(&c.db, "cp2", "node-z", SEAL_FORMAT)
            .await
            .unwrap(),
        "not the endpoint it's registered with"
    );
    let add = |name: &'static str| {
        let url = fake.mcp_url();
        let c = &c;
        async move {
            let (status, s) = c
                .add(json!({
                    "name": name,
                    "url": url,
                    "header": { "name": "Authorization", "value": "Bearer org-key" },
                }))
                .await;
            assert_eq!(status, StatusCode::CREATED, "{s}");
            s["id"].as_str().unwrap().parse::<Uuid>().unwrap()
        }
    };
    let sealed = |id: Uuid| {
        let pool = c.pool.clone();
        async move {
            sqlx::query_as::<_, (Vec<u8>, Vec<u8>)>(
                "select wrapped_dek, ciphertext from integrations.mcp_servers where id = $1",
            )
            .bind(id)
            .fetch_one(&pool)
            .await
            .unwrap()
        }
    };
    let call = |server: &'static str| {
        let c = &c;
        async move {
            let (t, token) = c.thread(c.project, c.carol.0).await;
            c.as_thread(
                Method::POST,
                &format!("/v1/threads/{t}/mcp/call"),
                &token,
                Some(json!({ "server": server, "tool": "echo", "arguments": { "text": "hi" } })),
            )
            .await
        }
    };

    // cp2 can't read org-sealed values yet: the old format, and no rewrap.
    let r = rewrap_once(&c.state).await.unwrap();
    assert_eq!((r.sealing, r.moved), (false, 0));
    let first = add("first").await;
    let (old_wrapped, old_ciphertext) = sealed(first).await;
    assert_eq!(old_wrapped.len(), 72, "sealed with the cluster's key");
    assert_eq!(rewrap_once(&c.state).await.unwrap().moved, 0);
    let (status, r) = call("first").await;
    assert_eq!(status, StatusCode::OK, "{r}");

    // Now every node reads them: older values move, new ones are the org's.
    assert!(
        record_seal_reader(&c.db, "cp2", "node-b", SEAL_FORMAT)
            .await
            .unwrap()
    );
    let r = rewrap_once(&c.state).await.unwrap();
    assert_eq!((r.sealing, r.moved, r.left), (true, 1, 0));
    let (wrapped, ciphertext) = sealed(first).await;
    assert_eq!(wrapped.len(), 73);
    assert_ne!(wrapped, old_wrapped);
    assert_eq!(
        ciphertext, old_ciphertext,
        "only the data key is wrapped again"
    );
    let (status, r) = call("first").await;
    assert_eq!(status, StatusCode::OK, "{r}");
    let second = add("second").await;
    assert_eq!(sealed(second).await.0.len(), 73);
    assert_eq!(rewrap_once(&c.state).await.unwrap().moved, 0);

    // cp2 is reinstalled (a new key), maybe with another release: back to
    // the old format until it says again what it reads. Both still open.
    anastro_db::auth::register_node(&c.db, "cp2", "node-c")
        .await
        .unwrap();
    assert!(!rewrap_once(&c.state).await.unwrap().sealing);
    let third = add("third").await;
    assert_eq!(sealed(third).await.0.len(), 72);
    for server in ["first", "second", "third"] {
        let (status, r) = call(server).await;
        assert_eq!(status, StatusCode::OK, "{server}: {r}");
    }
    // Its record for the old key doesn't come back; one for the new does.
    assert!(
        !record_seal_reader(&c.db, "cp2", "node-b", SEAL_FORMAT)
            .await
            .unwrap()
    );
    assert!(!rewrap_once(&c.state).await.unwrap().sealing);

    // A swap that finds the row changed counts nothing.
    sqlx::query(
        "create function public.hold_rows() returns trigger language plpgsql as $$ \
         begin return null; end $$",
    )
    .execute(&c.pool)
    .await
    .unwrap();
    sqlx::query(
        "create trigger hold before update on integrations.mcp_servers \
         for each row execute function public.hold_rows()",
    )
    .execute(&c.pool)
    .await
    .unwrap();
    assert!(
        record_seal_reader(&c.db, "cp2", "node-c", SEAL_FORMAT)
            .await
            .unwrap()
    );
    let r = rewrap_once(&c.state).await.unwrap();
    assert_eq!((r.sealing, r.moved), (true, 0));
    sqlx::query("drop trigger hold on integrations.mcp_servers")
        .execute(&c.pool)
        .await
        .unwrap();
    assert_eq!(rewrap_once(&c.state).await.unwrap().moved, 1);
    assert_eq!(sealed(third).await.0.len(), 73);

    // One that doesn't open is reported once, then left alone.
    sqlx::query("update integrations.mcp_servers set wrapped_dek = $2 where id = $1")
        .bind(first)
        .bind(vec![7u8; 72])
        .execute(&c.pool)
        .await
        .unwrap();
    let r = rewrap_once(&c.state).await.unwrap();
    assert_eq!((r.moved, r.left, r.unopenable), (0, 0, 1));
    let r = rewrap_once(&c.state).await.unwrap();
    assert_eq!((r.moved, r.left, r.unopenable), (0, 0, 0));

    // Sealed for its org: it doesn't open as another's.
    let other = Uuid::now_v7();
    sqlx::query("insert into auth.orgs (id, name) values ($1, 'other')")
        .bind(other)
        .execute(&c.pool)
        .await
        .unwrap();
    sqlx::query("update integrations.mcp_servers set org_id = $1")
        .bind(other)
        .execute(&c.pool)
        .await
        .unwrap();
    sqlx::query("update auth.projects set org_id = $1")
        .bind(other)
        .execute(&c.pool)
        .await
        .unwrap();
    let (status, r) = call("second").await;
    assert_ne!(status, StatusCode::OK, "{r}");
    let (status, r) = call("third").await;
    assert_ne!(status, StatusCode::OK, "{r}");
}

/// `anastro_session=…` from a response's `Set-Cookie`s.
#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn edits_preserve_identity_and_scope_and_per_user_headers(pool: PgPool) {
    let c = Cluster::new(pool).await;
    let fake = FakeMcp::start(Auth::Header("Bearer alice-key".into())).await;
    let s = c
        .ok(
            Method::POST,
            &format!("/v1/orgs/{}/mcp-servers", c.org),
            c.alice,
            Some(json!({"name":"private","url":fake.mcp_url(),"auth":"user_header"})),
        )
        .await;
    let id = s["id"].as_str().unwrap();
    assert_eq!(s["status"], "not_connected");
    let endpoint = format!("/v1/mcp-servers/{id}");
    assert_eq!(
        c.call(
            Method::PATCH,
            &endpoint,
            c.bob.1,
            Some(json!({"name":"stolen"}))
        )
        .await
        .0,
        StatusCode::FORBIDDEN
    );
    c.ok(
        Method::PUT,
        &format!("{endpoint}/connection"),
        c.bob.1,
        Some(json!({"name":"Authorization","value":"Bearer alice-key"})),
    )
    .await;
    let (_, token) = c.thread(c.project, c.bob.0).await;
    let (thread, _) = c.thread(c.project, c.carol.0).await;
    let own = c.ok(Method::GET, &endpoint, c.bob.1, None).await;
    assert_eq!(own["status"], "connected");
    assert_eq!(
        c.ok(Method::GET, &endpoint, c.carol.1, None).await["status"],
        "not_connected"
    );
    let renamed = c
        .ok(
            Method::PATCH,
            &endpoint,
            c.alice,
            Some(json!({"name":"renamed","projects":[c.project]})),
        )
        .await;
    assert_eq!(renamed["id"], s["id"]);
    assert_eq!(renamed["created_at"], s["created_at"]);
    assert_eq!(
        c.ok(Method::GET, &endpoint, c.bob.1, None).await["status"],
        "connected"
    );
    let (status, _) = c
        .as_thread(
            Method::PUT,
            &format!("{endpoint}/connection"),
            &token,
            Some(json!({"name":"Authorization","value":"x"})),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let status = c
        .ok(
            Method::GET,
            &format!("/v1/threads/{thread}/mcp/status"),
            c.carol.1,
            None,
        )
        .await;
    assert_eq!(status[0]["name"], "renamed");
    assert_eq!(status[0]["status"], "not_connected");
    let encrypted: Vec<u8> = sqlx::query_scalar(
        "select ciphertext from integrations.mcp_connections where server_id=$1",
    )
    .bind(Uuid::parse_str(id).unwrap())
    .fetch_one(&c.pool)
    .await
    .unwrap();
    assert!(!String::from_utf8_lossy(&encrypted).contains("alice-key"));
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn resources_prompts_and_remote_elicitation_keep_the_person_boundary(pool: PgPool) {
    let c = Cluster::new(pool).await;
    let fake = FakeMcp::start(Auth::None).await;
    let s = c
        .ok(
            Method::POST,
            &format!("/v1/orgs/{}/mcp-servers", c.org),
            c.alice,
            Some(json!({"name":"reference","url":fake.mcp_url(),"projects":[c.project]})),
        )
        .await;
    let server = s["id"].as_str().unwrap();
    let (thread, token) = c.thread(c.project, c.bob.0).await;
    let path = format!("/v1/threads/{thread}/mcp/request");
    for (method, params, field) in [
        ("resources/list", json!({}), "resources"),
        ("resources/templates/list", json!({}), "resourceTemplates"),
        ("resources/read", json!({"uri":"fake://notice"}), "contents"),
        ("prompts/list", json!({}), "prompts"),
        (
            "prompts/get",
            json!({"name":"greet","arguments":{"name":"Alice"}}),
            "messages",
        ),
    ] {
        let (status, result) = c
            .as_thread(
                Method::POST,
                &path,
                &token,
                Some(json!({"server":"reference","method":method,"params":params})),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{result}");
        assert!(result[field].is_array(), "{result}");
    }
    assert_eq!(
        c.as_thread(
            Method::POST,
            &path,
            &token,
            Some(json!({"server":"reference","method":"sampling/createMessage","params":{}}))
        )
        .await
        .0,
        StatusCode::BAD_REQUEST
    );
    let (foreign, foreign_token) = c.thread(c.other_project, c.bob.0).await;
    assert_eq!(
        c.as_thread(
            Method::POST,
            &format!("/v1/threads/{foreign}/mcp/request"),
            &foreign_token,
            Some(json!({"server":"reference","method":"resources/list"}))
        )
        .await
        .0,
        StatusCode::UNAUTHORIZED
    );
    fake.state.lock().unwrap().server_request = Some((
        "elicitation/create".into(),
        json!({"message":"Your preferred label","requestedSchema":{"type":"object","properties":{"label":{"type":"string"}},"required":["label"]}}),
    ));
    let api = c.api.clone();
    let req = Request::builder()
        .method(Method::POST)
        .uri(format!("/v1/threads/{thread}/mcp/call"))
        .header("host", HOST)
        .header("content-type", "application/json")
        .header("authorization", format!("Bearer {token}"))
        .body(Body::from(
            json!({"server":"reference","tool":"echo","arguments":{"text":"finished"}}).to_string(),
        ))
        .unwrap();
    let call = tokio::spawn(async move { api.oneshot(req).await.unwrap() });
    let pending = tokio::time::timeout(std::time::Duration::from_secs(3), async {
        loop {
            let v = c
                .ok(
                    Method::GET,
                    &format!("/v1/threads/{thread}/mcp/interactions"),
                    c.bob.1,
                    None,
                )
                .await;
            if let Some(row) = v.as_array().and_then(|a| a.first()) {
                break row.clone();
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    assert!(!call.is_finished(), "remote tool waits for the person");
    assert_eq!(pending["server"], "reference");
    let interaction = pending["id"].as_str().unwrap();
    let reply = format!("/v1/threads/{thread}/mcp/interactions/{interaction}");
    assert_eq!(
        c.as_thread(
            Method::POST,
            &reply,
            &token,
            Some(json!({"action":"accept","content":{"label":"agent"}}))
        )
        .await
        .0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        c.call(
            Method::POST,
            &reply,
            c.carol.1,
            Some(json!({"action":"accept","content":{"label":"another person"}}))
        )
        .await
        .0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        c.call(
            Method::POST,
            &reply,
            c.bob.1,
            Some(json!({"action":"accept","content":{}}))
        )
        .await
        .0,
        StatusCode::BAD_REQUEST
    );
    c.ok(
        Method::POST,
        &reply,
        c.bob.1,
        Some(json!({"action":"accept","content":{"label":"person chose"}})),
    )
    .await;
    let res = tokio::time::timeout(std::time::Duration::from_secs(3), call)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    assert_eq!(
        fake.state.lock().unwrap().replies[0]["result"]["content"]["label"],
        "person chose"
    );
    assert_eq!(
        c.call(
            Method::POST,
            &reply,
            c.bob.1,
            Some(json!({"action":"cancel"}))
        )
        .await
        .0,
        StatusCode::NOT_FOUND
    );
    // A tool-list notification in a response invalidates apid's cached catalog.
    fake.state.lock().unwrap().server_request = None;
    c.ok(
        Method::GET,
        &format!("/v1/mcp-servers/{server}/tools"),
        c.bob.1,
        None,
    )
    .await;
    let before = fake.state.lock().unwrap().lists;
    fake.state.lock().unwrap().notify_tools = true;
    c.as_thread(
        Method::POST,
        &format!("/v1/threads/{thread}/mcp/call"),
        &token,
        Some(json!({"server":"reference","tool":"echo","arguments":{"text":"again"}})),
    )
    .await;
    c.ok(
        Method::GET,
        &format!("/v1/mcp-servers/{server}/tools"),
        c.bob.1,
        None,
    )
    .await;
    assert!(fake.state.lock().unwrap().lists > before);
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn sampling_requires_prompt_consent_and_output_review_and_records_usage(pool: PgPool) {
    use axum::{
        Json,
        routing::{get, post},
    };
    use std::sync::Mutex;
    let c = Cluster::new(pool).await;
    let requests = Arc::new(Mutex::new(Vec::<Value>::new()));
    let captured = requests.clone();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let provider=Router::new().route("/v1/models",get(||async{Json(json!({"data":[{"id":"sample-test","object":"model"}]}))})).route("/v1/chat/completions",post(move |Json(body):Json<Value>|{let captured=captured.clone();async move{
        captured.lock().unwrap().push(body);
        Json(json!({"id":"sample-1","model":"sample-test","choices":[{"message":{"role":"assistant","content":"Model response"},"finish_reason":"stop"}],"usage":{"prompt_tokens":3,"completion_tokens":2}}))
    }}));
    tokio::spawn(async move { axum::serve(listener, provider).await.unwrap() });
    c.ok(Method::POST,"/v1/inference/accounts",c.alice,Some(json!({"org":c.org,"kind":"openai-api-key","label":"Local fake","api_key":"fake-key","base_url":format!("http://{addr}/v1")}))).await;
    // Linking may probe the provider; consent below must precede a generation.
    requests.lock().unwrap().clear();
    let fake = FakeMcp::start(Auth::None).await;
    c.ok(
        Method::POST,
        &format!("/v1/orgs/{}/mcp-servers", c.org),
        c.alice,
        Some(json!({"name":"sample","url":fake.mcp_url()})),
    )
    .await;
    fake.state.lock().unwrap().server_request = Some((
        "sampling/createMessage".into(),
        json!({"messages":[{"role":"user","content":{"type":"text","text":"Original prompt"}}],"systemPrompt":"External system prompt","maxTokens":12,"includeContext":"none"}),
    ));
    let (thread, token) = c.thread(c.project, c.bob.0).await;
    let api = c.api.clone();
    let req = Request::builder()
        .method(Method::POST)
        .uri(format!("/v1/threads/{thread}/mcp/call"))
        .header("host", HOST)
        .header("content-type", "application/json")
        .header("authorization", format!("Bearer {token}"))
        .body(Body::from(
            json!({"server":"sample","tool":"echo","arguments":{"text":"done"}}).to_string(),
        ))
        .unwrap();
    let call = tokio::spawn(async move { api.oneshot(req).await.unwrap() });
    let c_ref = &c;
    let interaction = move |method: &'static str| async move {
        tokio::time::timeout(std::time::Duration::from_secs(4), async {
            loop {
                let pending = c_ref
                    .ok(
                        Method::GET,
                        &format!("/v1/threads/{thread}/mcp/interactions"),
                        c_ref.bob.1,
                        None,
                    )
                    .await;
                if let Some(row) = pending
                    .as_array()
                    .and_then(|list| list.iter().find(|r| r["method"] == method))
                {
                    break row.clone();
                }
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap()
    };
    let prompt = interaction("sampling/createMessage").await;
    assert!(
        requests.lock().unwrap().is_empty(),
        "no generation before consent"
    );
    assert!(!call.is_finished());
    c.ok(Method::POST,&format!("/v1/threads/{thread}/mcp/interactions/{}",prompt["id"].as_str().unwrap()),c.bob.1,Some(json!({"action":"accept","content":{"messages":[{"role":"user","content":{"type":"text","text":"Edited prompt"}}],"systemPrompt":"Reviewed system","maxTokens":10,"includeContext":"none"}}))).await;
    let review = interaction("sampling/review").await;
    assert_eq!(review["params"]["model"], "sample-test");
    assert_eq!(review["params"]["content"]["text"], "Model response");
    assert!(!call.is_finished());
    assert!(fake.state.lock().unwrap().replies.is_empty());
    let sent = requests.lock().unwrap()[0].clone();
    assert_eq!(sent["max_tokens"], 10);
    assert_eq!(sent["messages"][0]["content"], "Reviewed system");
    assert!(sent.to_string().contains("Edited prompt"));
    assert!(!sent.to_string().contains("Original prompt"));
    c.ok(
        Method::POST,
        &format!(
            "/v1/threads/{thread}/mcp/interactions/{}",
            review["id"].as_str().unwrap()
        ),
        c.bob.1,
        Some(json!({"action":"accept","content":"Reviewed response"})),
    )
    .await;
    assert_eq!(
        tokio::time::timeout(std::time::Duration::from_secs(4), call)
            .await
            .unwrap()
            .unwrap()
            .status(),
        StatusCode::OK
    );
    assert_eq!(
        fake.state.lock().unwrap().replies[0]["result"]["content"]["text"],
        "Reviewed response"
    );
    tokio::time::timeout(std::time::Duration::from_secs(3), async {
        loop {
            let count: i64 = sqlx::query_scalar(
                "select count(*) from inference.usage where thread_id=$1 and user_id=$2",
            )
            .bind(thread)
            .bind(c.bob.0)
            .fetch_one(&c.pool)
            .await
            .unwrap();
            if count > 0 {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn removing_or_replacing_a_server_revokes_grants_and_invalidates_pending_oauth(pool: PgPool) {
    let c = Cluster::new(pool).await;
    for remove in [false, true] {
        let fake = FakeMcp::start(Auth::OAuth).await;
        let s = c
            .ok(
                Method::POST,
                &format!("/v1/orgs/{}/mcp-servers", c.org),
                c.alice,
                Some(json!({"name":if remove{"removed"}else{"replaced"},"url":fake.mcp_url()})),
            )
            .await;
        let id = s["id"].as_str().unwrap();
        let path = format!("/v1/mcp-servers/{id}");
        let auth = c
            .ok(
                Method::POST,
                &format!("{path}/connect"),
                c.bob.1,
                Some(json!({})),
            )
            .await;
        let back = authorize(auth["authorization_url"].as_str().unwrap()).await;
        let (_, headers, _) = c.send(Method::GET, &back, Call::default()).await;
        assert!(location(&headers).contains("mcp_connected="));
        let old = anastro_db::mcp::server(&c.db, Uuid::parse_str(id).unwrap())
            .await
            .unwrap()
            .unwrap();
        let connection = anastro_db::mcp::connection(&c.db, old.id, c.bob.0)
            .await
            .unwrap()
            .unwrap();
        let auth = c
            .ok(
                Method::POST,
                &format!("{path}/connect"),
                c.carol.1,
                Some(json!({})),
            )
            .await;
        let pending = authorize(auth["authorization_url"].as_str().unwrap()).await;
        if remove {
            c.ok(Method::DELETE, &path, c.alice, None).await;
        } else {
            let replacement = FakeMcp::start(Auth::None).await;
            c.ok(
                Method::PATCH,
                &path,
                c.alice,
                Some(json!({"url":replacement.mcp_url(),"auth":"none"})),
            )
            .await;
        }
        assert_eq!(fake.state.lock().unwrap().revoked.len(), 2);
        assert!(fake.state.lock().unwrap().access.is_empty());
        assert!(fake.state.lock().unwrap().refresh.is_empty());
        assert!(
            !anastro_db::mcp::save_connection(&c.db, &old, &connection, 0)
                .await
                .unwrap(),
            "a stale callback cannot restore a grant"
        );
        let (_, headers, _) = c.send(Method::GET, &pending, Call::default()).await;
        assert!(location(&headers).contains("mcp_error="));
        assert!(
            anastro_db::mcp::connection(&c.db, old.id, c.bob.0)
                .await
                .unwrap()
                .is_none()
        );
    }
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn disconnect_invalidates_inflight_callbacks_and_header_saves(pool: PgPool) {
    let c = Cluster::new(pool).await;
    let fake = FakeMcp::start(Auth::OAuth).await;
    let (_, server) = c
        .add(json!({"name":"disconnect-race","url":fake.mcp_url()}))
        .await;
    let id = Uuid::parse_str(server["id"].as_str().unwrap()).unwrap();
    let endpoint = format!("/v1/mcp-servers/{id}");
    let start = c
        .ok(
            Method::POST,
            &format!("{endpoint}/connect"),
            c.bob.1,
            Some(json!({})),
        )
        .await;
    let back = authorize(start["authorization_url"].as_str().unwrap()).await;
    c.send(Method::GET, &back, Call::default()).await;
    let old = anastro_db::mcp::server(&c.db, id).await.unwrap().unwrap();
    let grant = anastro_db::mcp::connection(&c.db, id, c.bob.0)
        .await
        .unwrap()
        .unwrap();
    let epoch = anastro_db::mcp::connection_epoch(&c.db, id, c.bob.0)
        .await
        .unwrap();
    let start = c
        .ok(
            Method::POST,
            &format!("{endpoint}/connect"),
            c.bob.1,
            Some(json!({})),
        )
        .await;
    let back = authorize(start["authorization_url"].as_str().unwrap()).await;
    c.ok(
        Method::DELETE,
        &format!("{endpoint}/connection"),
        c.bob.1,
        None,
    )
    .await;
    let (_, headers, _) = c.send(Method::GET, &back, Call::default()).await;
    assert!(location(&headers).contains("mcp_error="));
    // The same CAS guards a callback that already took its state, or a header
    // probe that finished after disconnect.
    assert!(
        !anastro_db::mcp::save_connection(&c.db, &old, &grant, epoch)
            .await
            .unwrap()
    );
    assert!(
        anastro_db::mcp::connection(&c.db, id, c.bob.0)
            .await
            .unwrap()
            .is_none()
    );
    // A new, explicitly initiated connection still works.
    let start = c
        .ok(
            Method::POST,
            &format!("{endpoint}/connect"),
            c.bob.1,
            Some(json!({})),
        )
        .await;
    let back = authorize(start["authorization_url"].as_str().unwrap()).await;
    let (_, headers, _) = c.send(Method::GET, &back, Call::default()).await;
    assert!(location(&headers).contains("mcp_connected="));
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn list_change_before_cache_insertion_keeps_the_list_invalid(pool: PgPool) {
    let c = Cluster::new(pool).await;
    let fake = FakeMcp::start(Auth::None).await;
    fake.state.lock().unwrap().notify_tools_on_list = true;
    let (_, server) = c.add(json!({"name":"changing","url":fake.mcp_url()})).await;
    let path = format!("/v1/mcp-servers/{}/tools", server["id"].as_str().unwrap());
    c.ok(Method::GET, &path, c.bob.1, None).await;
    let before = fake.state.lock().unwrap().lists;
    c.ok(Method::GET, &path, c.bob.1, None).await;
    assert_eq!(fake.state.lock().unwrap().lists, before + 1);
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn disconnect_waits_for_a_rotating_refresh_and_removes_its_new_credential(pool: PgPool) {
    let c = Cluster::new(pool).await;
    let fake = FakeMcp::start(Auth::OAuth).await;
    let (_, server) = c.add(json!({"name":"rotating","url":fake.mcp_url()})).await;
    let id = Uuid::parse_str(server["id"].as_str().unwrap()).unwrap();
    let start = c
        .ok(
            Method::POST,
            &format!("/v1/mcp-servers/{id}/connect"),
            c.bob.1,
            Some(json!({})),
        )
        .await;
    let back = authorize(start["authorization_url"].as_str().unwrap()).await;
    c.send(Method::GET, &back, Call::default()).await;
    let mut rotating = anastro_db::mcp::connection(&c.db, id, c.bob.0)
        .await
        .unwrap()
        .unwrap();
    let mut conn = c.db.write().await.unwrap();
    let mut tx = conn.begin().await.unwrap();
    // Hold the same locks as the network refresh while it rotates its token.
    sqlx::query("select id from integrations.mcp_servers where id=$1 for share")
        .bind(id)
        .execute(&mut *tx)
        .await
        .unwrap();
    anastro_db::mcp::lock_connection(&mut tx, id, c.bob.0)
        .await
        .unwrap();
    rotating.ciphertext = vec![42];
    anastro_db::mcp::save_tokens(&mut tx, &rotating, c.org, false)
        .await
        .unwrap();
    let db = c.db.clone();
    let (user, org) = (c.bob.0, c.org);
    let mut removing = tokio::spawn(async move {
        anastro_db::mcp::remove_connection(&db, id, user, org)
            .await
            .unwrap()
            .unwrap()
    });
    assert!(
        tokio::time::timeout(std::time::Duration::from_millis(50), &mut removing)
            .await
            .is_err()
    );
    tx.commit().await.unwrap();
    let removed = tokio::time::timeout(std::time::Duration::from_secs(2), removing)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(removed.ciphertext, rotating.ciphertext);
    assert!(
        anastro_db::mcp::connection(&c.db, id, user)
            .await
            .unwrap()
            .is_none()
    );
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn remote_oauth_binds_the_callback_to_its_server_and_issuer(pool: PgPool) {
    let c = Cluster::new(pool).await;
    let fake = FakeMcp::start(Auth::OAuth).await;
    let (_, server) = c
        .add(json!({"name":"issuer-bound","url":fake.mcp_url()}))
        .await;
    let id = server["id"].as_str().unwrap();
    for field in ["iss", "mcp_server", "mcp_issuer"] {
        let start = c
            .ok(
                Method::POST,
                &format!("/v1/mcp-servers/{id}/connect"),
                c.bob.1,
                Some(json!({})),
            )
            .await;
        let back = authorize(start["authorization_url"].as_str().unwrap()).await;
        let mut callback = url::Url::parse(&format!("http://{HOST}{back}")).unwrap();
        let query: Vec<_> = callback
            .query_pairs()
            .filter(|(k, _)| k != field)
            .map(|(k, v)| (k.into_owned(), v.into_owned()))
            .collect();
        callback.query_pairs_mut().clear().extend_pairs(query);
        let path = format!("{}?{}", callback.path(), callback.query().unwrap());
        let (_, headers, _) = c.send(Method::GET, &path, Call::default()).await;
        assert!(location(&headers).contains("mcp_error="), "{field}");
        assert!(fake.state.lock().unwrap().access.is_empty());
    }
    let start = c
        .ok(
            Method::POST,
            &format!("/v1/mcp-servers/{id}/connect"),
            c.bob.1,
            Some(json!({})),
        )
        .await;
    let back = authorize(start["authorization_url"].as_str().unwrap()).await;
    let mut callback = url::Url::parse(&format!("http://{HOST}{back}")).unwrap();
    let query: Vec<_> = callback
        .query_pairs()
        .filter(|(k, _)| k != "iss")
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect();
    callback
        .query_pairs_mut()
        .clear()
        .extend_pairs(query)
        .append_pair("iss", "https://other.example");
    let path = format!("{}?{}", callback.path(), callback.query().unwrap());
    let (_, headers, _) = c.send(Method::GET, &path, Call::default()).await;
    assert!(location(&headers).contains("mcp_error="));
    assert!(fake.state.lock().unwrap().access.is_empty());
    let replacement = FakeMcp::start(Auth::OAuth).await;
    let (_, other) = c
        .add(json!({"name":"other-issuer","url":replacement.mcp_url()}))
        .await;
    let next = c
        .ok(
            Method::POST,
            &format!("/v1/mcp-servers/{}/connect", other["id"].as_str().unwrap()),
            c.bob.1,
            Some(json!({})),
        )
        .await;
    assert_ne!(start["redirect_uri"], next["redirect_uri"]);
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn elicitation_rechecks_access_after_human_approval(pool: PgPool) {
    let c = Cluster::new(pool).await;
    let fake = FakeMcp::start(Auth::None).await;
    c.add(json!({"name":"question","url":fake.mcp_url()})).await;
    let (thread, token) = c.thread(c.project, c.bob.0).await;
    fake.state.lock().unwrap().server_request = Some((
        "elicitation/create".into(),
        json!({"message":"Label","requestedSchema":{"type":"object","properties":{"label":{"type":"string"}},"required":["label"]}}),
    ));
    let api = c.api.clone();
    let request = Request::builder()
        .method(Method::POST)
        .uri(format!("/v1/threads/{thread}/mcp/call"))
        .header("host", HOST)
        .header("content-type", "application/json")
        .header("authorization", format!("Bearer {token}"))
        .body(Body::from(
            json!({"server":"question","tool":"echo","arguments":{"text":"done"}}).to_string(),
        ))
        .unwrap();
    let calling = tokio::spawn(async move { api.oneshot(request).await.unwrap() });
    let interaction: Uuid = tokio::time::timeout(std::time::Duration::from_secs(3), async {
        loop {
            let row = sqlx::query_scalar(
                "select id from integrations.mcp_interactions where thread_id=$1",
            )
            .bind(thread)
            .fetch_optional(&c.pool)
            .await
            .unwrap();
            if let Some(id) = row {
                break id;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    // Commit an accepted response and membership removal together before the
    // waiting request sees either. It must not disclose the approved content.
    let mut tx = c.pool.begin().await.unwrap();
    sqlx::query("update integrations.mcp_interactions set result=$2 where id=$1")
        .bind(interaction)
        .bind(json!({"action":"accept","content":{"label":"do not disclose"}}))
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::query("delete from auth.project_members where project_id=$1 and user_id=$2")
        .bind(c.project)
        .bind(c.bob.0)
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(3), calling)
        .await
        .unwrap()
        .unwrap();
    let replies = &fake.state.lock().unwrap().replies;
    assert!(replies[0].get("error").is_some(), "{replies:?}");
    assert!(!replies[0].to_string().contains("do not disclose"));
}

/// Anastro's own MCP server (§18.2), not a connector: only a device's iroh
/// connection reaches it, and each tool call is that device's API request.
#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn devices_reach_the_mcp_server_and_each_call_passes_the_gate(pool: PgPool) {
    let c = Cluster::new(pool).await;
    let rpc = |id: i64, method: &str, params: Value| json!({"jsonrpc":"2.0","id":id,"method":method,"params":params});
    let mcp = |peer: Option<EndpointId>, body: Value| Call {
        peer,
        body: Some(body),
        ..Default::default()
    };

    // No device, no MCP: a bearer token or a web page is turned away.
    let (status, _, _) = c
        .send(
            Method::POST,
            "/mcp",
            mcp(None, rpc(1, "initialize", json!({}))),
        )
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, _, _) = c
        .send(
            Method::POST,
            "/mcp",
            Call {
                origin: Some("http://evil.example"),
                ..mcp(Some(c.bob.1), rpc(1, "initialize", json!({})))
            },
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    for path in [
        "/.well-known/oauth-authorization-server",
        "/v1/mcp/register",
    ] {
        let (status, _, _) = c.send(Method::GET, path, Call::default()).await;
        assert_ne!(status, StatusCode::OK, "{path}");
    }

    let (status, _, init) = c
        .send(
            Method::POST,
            "/mcp",
            mcp(Some(c.bob.1), rpc(1, "initialize", json!({}))),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(init["result"]["serverInfo"]["name"], "anastro");
    let (status, _, _) = c
        .send(
            Method::POST,
            "/mcp",
            mcp(
                Some(c.bob.1),
                json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
            ),
        )
        .await;
    assert_eq!(status, StatusCode::ACCEPTED);

    let (_, _, list) = c
        .send(
            Method::POST,
            "/mcp",
            mcp(Some(c.bob.1), rpc(2, "tools/list", json!({}))),
        )
        .await;
    let tools = list["result"]["tools"].as_array().unwrap();
    assert!(tools.iter().any(|t| t["name"] == "get_project"));

    let get = |project: Uuid| {
        rpc(
            3,
            "tools/call",
            json!({"name":"get_project","arguments":{"project":project}}),
        )
    };
    let (_, _, ok) = c
        .send(Method::POST, "/mcp", mcp(Some(c.bob.1), get(c.project)))
        .await;
    assert_eq!(ok["result"]["isError"], false, "{ok}");
    assert_eq!(
        ok["result"]["structuredContent"]["body"]["id"],
        json!(c.project)
    );

    // The gate decides each call as the device: a stranger's key gets nothing.
    let stranger = SecretKey::generate().public();
    let (_, _, refused) = c
        .send(Method::POST, "/mcp", mcp(Some(stranger), get(c.project)))
        .await;
    assert_eq!(refused["result"]["isError"], true, "{refused}");
    assert_eq!(refused["result"]["structuredContent"]["status"], 401);
    let (_, _, missing) = c
        .send(
            Method::POST,
            "/mcp",
            mcp(Some(c.bob.1), get(Uuid::now_v7())),
        )
        .await;
    assert_eq!(missing["result"]["isError"], true, "{missing}");
}

/// With the tunnel on (§11.5), the authorization server redirects to the
/// hooks hostname, which keeps the code for the client that started Connect;
/// only that client claims it over iroh, once, and `apid` finishes as it does
/// for the UI proxy's callback, bound to the server and its issuer.
#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn connector_oauth_finishes_through_the_redirect_store(pool: PgPool) {
    let c = Cluster::new_tunnel(pool).await;
    let fake = FakeMcp::start(Auth::OAuth).await;
    let (_, server) = c.add(json!({"name":"linear","url":fake.mcp_url()})).await;
    let id = server["id"].as_str().unwrap();
    let start = connect_as(&c, id, "cli").await;
    let redirect = start["redirect_uri"].as_str().unwrap();
    assert!(
        redirect.starts_with(&format!("{HOOKS}/v1/redirects/connector?mcp_server={id}")),
        "{redirect}"
    );
    let state = start["state"].as_str().unwrap().to_owned();
    let claim = start["claim"].as_str().unwrap().to_owned();
    let verifier = std::cell::RefCell::new(None::<String>);
    let body =
        |claim: &str| json!({ "state": state, "claim": claim, "verifier": *verifier.borrow() });
    // Nothing has come back yet.
    let (status, _, _) = c
        .send(
            Method::POST,
            "/v1/mcp/oauth/claim",
            Call {
                peer: Some(c.bob.1),
                body: Some(body(&claim)),
                ..Default::default()
            },
        )
        .await;
    assert_eq!(status, StatusCode::ACCEPTED);

    // The authorization server sends the browser to the hooks hostname.
    let (status, location, page) = land(&c, start["authorization_url"].as_str().unwrap()).await;
    assert_eq!(
        (status, location),
        (StatusCode::OK, None),
        "a terminal's page"
    );
    // Its code, to type into anastroctl: the claim needs it.
    let code = page
        .split("anastroctl in your terminal: ")
        .nth(1)
        .and_then(|rest| rest.get(..9))
        .unwrap_or_else(|| panic!("{page}"))
        .to_owned();
    assert!(
        fake.state.lock().unwrap().access.is_empty(),
        "the landing redeems nothing"
    );

    // Someone else, or the wrong secret, gets nothing and spends nothing.
    for (who, secret) in [(c.carol.1, claim.as_str()), (c.bob.1, "not-the-claim")] {
        let (status, _, _) = c
            .send(
                Method::POST,
                "/v1/mcp/oauth/claim",
                Call {
                    peer: Some(who),
                    body: Some(body(secret)),
                    ..Default::default()
                },
            )
            .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
    }
    let (status, _, _) = c
        .send(
            Method::POST,
            "/v1/mcp/oauth/claim",
            Call {
                peer: Some(c.bob.1),
                body: Some(body(&claim)),
                ..Default::default()
            },
        )
        .await;
    assert_eq!(
        status,
        StatusCode::PRECONDITION_REQUIRED,
        "without the code"
    );
    *verifier.borrow_mut() = Some(code);
    let done = c
        .ok(
            Method::POST,
            "/v1/mcp/oauth/claim",
            c.bob.1,
            Some(body(&claim)),
        )
        .await;
    assert_eq!(done["server"], "linear");
    assert!(!fake.state.lock().unwrap().access.is_empty());
    let servers = c.servers(c.bob.1).await;
    let mine = servers
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["id"] == id)
        .unwrap();
    assert_eq!(mine["status"], "connected", "{mine}");
    // Once.
    let (status, _, _) = c
        .send(
            Method::POST,
            "/v1/mcp/oauth/claim",
            Call {
                peer: Some(c.bob.1),
                body: Some(body(&claim)),
                ..Default::default()
            },
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // An app is sent back through `anastro://`, with the flow, the state and
    // the landing's code, never the provider's.
    let start = connect_as(&c, id, "desktop").await;
    let (status, location, _) = land(&c, start["authorization_url"].as_str().unwrap()).await;
    assert_eq!(status, StatusCode::FOUND);
    let back = url::Url::parse(&location.unwrap()).unwrap();
    assert_eq!(
        (back.scheme(), back.host_str(), back.path()),
        ("anastro", Some("redirects"), "/done")
    );
    let pairs: Vec<(String, String)> = back.query_pairs().into_owned().collect();
    assert_eq!(
        pairs[..2],
        [
            ("flow".to_owned(), "connector".to_owned()),
            (
                "state".to_owned(),
                start["state"].as_str().unwrap().to_owned()
            ),
        ]
    );
    assert_eq!(pairs[2].0, "verifier");
    assert_eq!(pairs.len(), 3);
}

async fn connect_as(c: &Cluster, id: &str, client: &str) -> Value {
    c.ok(
        Method::POST,
        &format!("/v1/mcp-servers/{id}/connect"),
        c.bob.1,
        Some(json!({ "client": client })),
    )
    .await
}

/// Follow the authorization server to the hooks hostname, and land there.
async fn land(c: &Cluster, url: &str) -> (StatusCode, Option<String>, String) {
    let res = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap()
        .get(url)
        .send()
        .await
        .unwrap();
    let to = res.headers()["location"].to_str().unwrap().to_owned();
    let path = to
        .strip_prefix(HOOKS)
        .unwrap_or_else(|| panic!("back to {to}"));
    let res = c
        .hooks
        .clone()
        .oneshot(
            Request::builder()
                .uri(path)
                .header("cf-connecting-ip", "203.0.113.9")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let location = res
        .headers()
        .get("location")
        .map(|v| v.to_str().unwrap().to_owned());
    let status = res.status();
    let body = res.into_body().collect().await.unwrap().to_bytes();
    (
        status,
        location,
        String::from_utf8_lossy(&body).into_owned(),
    )
}
