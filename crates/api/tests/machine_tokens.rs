//! Machine tokens end to end on real Postgres (§17.4): the project's opt-in,
//! minting for the host agent of the machine's host, the gateway's requests
//! forwarded on `anastro/agent/1` (and nothing else of `apid`'s), and
//! revocation when the machine spins down, is attached, its thread is taken
//! over, or its user loses access. Against a fake OpenAI-compatible model.

use std::sync::Arc;

use anastro_api::{AppState, Inference, ServeOptions, agent, app};
use anastro_db::PgPool;
use anastro_inference::{Kek, Signer};
use anastro_iroh_transport::{EndpointId, Peer, SecretKey};
use axum::Json;
use axum::Router;
use axum::body::{Body, Bytes};
use axum::http::{HeaderMap, Method, Request, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tower::ServiceExt;
use uuid::Uuid;

const OPENAI_KEY: &str = "sk-openai-test-0123456789";

async fn fake_model() -> String {
    async fn models(headers: HeaderMap) -> Response {
        if headers.get("authorization").and_then(|v| v.to_str().ok())
            != Some(&format!("Bearer {OPENAI_KEY}"))
        {
            return StatusCode::UNAUTHORIZED.into_response();
        }
        Json(json!({ "object": "list", "data": [{ "id": "gpt-test", "object": "model" }] }))
            .into_response()
    }
    async fn chat(body: Bytes) -> Response {
        let v: Value = serde_json::from_slice(&body).unwrap();
        let mut out = String::from("data: {\"choices\":[{\"delta\":{\"content\":\"pong\"}}]}\n\n");
        if v["stream_options"]["include_usage"] == true {
            out += "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":9,\"completion_tokens\":2}}\n\n";
        }
        out += "data: [DONE]\n\n";
        ([("content-type", "text/event-stream")], out).into_response()
    }
    let router = Router::new()
        .route("/v1/models", get(models))
        .route("/v1/chat/completions", post(chat));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    base
}

struct User {
    id: Uuid,
    key: EndpointId,
}

async fn user(pool: &PgPool, name: &str) -> User {
    let id = Uuid::now_v7();
    let key = SecretKey::generate().public();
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
    User { id, key }
}

async fn sql(pool: &PgPool, q: &'static str, binds: &[Uuid]) {
    let mut q = sqlx::query(q);
    for b in binds {
        q = q.bind(*b);
    }
    q.execute(pool).await.unwrap();
}

struct Cluster {
    api: Router,
    agent: Router,
    /// Org owner.
    alice: User,
    /// Project editor; owns the machines.
    bob: User,
    project: Uuid,
    host: EndpointId,
    machine: Uuid,
    /// Another of bob's machines, on the same host.
    other: Uuid,
}

impl Cluster {
    async fn new(pool: PgPool, allow: bool) -> Self {
        let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
        let alice = user(&pool, "alice").await;
        let bob = user(&pool, "bob").await;
        let (org, project) = (Uuid::now_v7(), Uuid::now_v7());
        sql(
            &pool,
            "insert into auth.orgs (id, name) values ($1, 'acme')",
            &[org],
        )
        .await;
        sql(
            &pool,
            "insert into auth.projects (id, org_id, name) values ($1, $2, 'api')",
            &[project, org],
        )
        .await;
        sql(
            &pool,
            "insert into auth.org_members (org_id, user_id, role) values ($1, $2, 'owner'), ($1, $3, 'member')",
            &[org, alice.id, bob.id],
        )
        .await;
        sql(
            &pool,
            "insert into auth.project_members (project_id, user_id, role) values ($1, $2, 'editor')",
            &[project, bob.id],
        )
        .await;
        let host = SecretKey::generate().public();
        let host_id = Uuid::now_v7();
        sqlx::query(
            "insert into machines.hosts (id, node, endpoint_id, inventory) values ($1, 'cp1', $2, '{}')",
        )
        .bind(host_id)
        .bind(host.to_string())
        .execute(&pool)
        .await
        .unwrap();
        let (machine, other) = (Uuid::now_v7(), Uuid::now_v7());
        for (id, name) in [(machine, "scratch"), (other, "other")] {
            sqlx::query(
                "insert into machines.machines (id, project_id, name, owner_id, creator_kind, creator_id, \
                 environment, cpus, memory_bytes, disk_bytes, host_id, state) \
                 values ($1, $2, $3, $4, 'user', $4, '{\"kind\":\"base\"}', 2, 1073741824, 1073741824, $5, 'running')",
            )
            .bind(id)
            .bind(project)
            .bind(name)
            .bind(bob.id)
            .bind(host_id)
            .execute(&pool)
            .await
            .unwrap();
        }
        let state = AppState {
            db: Some(pool.clone().into()),
            inference: Some(Arc::new(
                Inference::new(Kek::generate(), Signer::generate())
                    .with_machine_tokens(allow)
                    .with_http_base_urls(true),
            )),
            ..Default::default()
        };
        let c = Self {
            api: app(state.clone(), ServeOptions { ui_dir: None }),
            agent: agent::app(state),
            alice,
            bob,
            project,
            host,
            machine,
            other,
        };
        let base = fake_model().await;
        let (status, body) = c
            .send(
                &c.api,
                Method::POST,
                "/v1/inference/accounts",
                Some(c.alice.key),
                &[],
                Some(
                    json!({ "org": "acme", "kind": "openai-api-key", "label": "Team",
                             "api_key": OPENAI_KEY, "base_url": format!("{base}/v1") }),
                ),
            )
            .await;
        assert_eq!(status, StatusCode::CREATED, "{body}");
        c
    }

    async fn send(
        &self,
        router: &Router,
        method: Method,
        path: &str,
        peer: Option<EndpointId>,
        headers: &[(&str, &str)],
        body: Option<Value>,
    ) -> (StatusCode, Value) {
        let mut req = Request::builder().method(method).uri(path);
        if body.is_some() {
            req = req.header("content-type", "application/json");
        }
        for (k, v) in headers {
            req = req.header(*k, *v);
        }
        let mut req = req
            .body(body.map_or(Body::empty(), |b| Body::from(b.to_string())))
            .unwrap();
        if let Some(id) = peer {
            req.extensions_mut().insert(Peer(id));
        }
        let res = router.clone().oneshot(req).await.unwrap();
        let status = res.status();
        let bytes = res.into_body().collect().await.unwrap().to_bytes();
        (
            status,
            serde_json::from_slice(&bytes)
                .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&bytes).into())),
        )
    }

    /// The host agent asking for a machine's token.
    async fn token_for(&self, machine: Uuid, host: EndpointId) -> (StatusCode, Value) {
        self.send(
            &self.agent,
            Method::POST,
            &format!("/v1/agent/machines/{machine}/inference-token"),
            Some(host),
            &[],
            Some(json!({ "boot": Uuid::now_v7() })),
        )
        .await
    }

    async fn token(&self) -> Option<String> {
        let (status, v) = self.token_for(self.machine, self.host).await;
        assert_eq!(status, StatusCode::OK, "{v}");
        v["token"].as_str().map(str::to_owned)
    }

    /// A gateway request from inside `machine`, as its host agent forwards it.
    async fn inside(
        &self,
        machine: Uuid,
        method: Method,
        rest: &str,
        token: &str,
        body: Option<Value>,
    ) -> (StatusCode, Value) {
        let auth = format!("Bearer {token}");
        self.send(
            &self.agent,
            method,
            &format!("/v1/agent/machines/{machine}/inference/{rest}"),
            Some(self.host),
            &[("authorization", &auth)],
            body,
        )
        .await
    }

    async fn models(&self, token: &str) -> (StatusCode, Value) {
        self.inside(self.machine, Method::GET, "models", token, None)
            .await
    }

    async fn opt_in(&self, on: bool) -> (StatusCode, Value) {
        self.send(
            &self.api,
            Method::PATCH,
            &format!("/v1/projects/{}/inference", self.project),
            Some(self.alice.key),
            &[],
            Some(json!({ "machine_tokens": on })),
        )
        .await
    }
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn machine_tokens_reach_only_the_gateway_from_their_machine(pool: PgPool) {
    let c = Cluster::new(pool.clone(), true).await;

    // Off until a project owner turns it on.
    let (status, v) = c.token_for(c.machine, c.host).await;
    assert_eq!(status, StatusCode::OK);
    assert!(v["token"].is_null());
    assert!(v["reason"].as_str().unwrap().contains("project"), "{v}");
    let (status, v) = c
        .send(
            &c.api,
            Method::GET,
            &format!("/v1/projects/{}/inference", c.project),
            Some(c.bob.key),
            &[],
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        v,
        json!({ "machine_tokens": false, "cluster_allows": true, "can_edit": false })
    );
    let (status, _) = c
        .send(
            &c.api,
            Method::PATCH,
            &format!("/v1/projects/{}/inference", c.project),
            Some(c.bob.key),
            &[],
            Some(json!({ "machine_tokens": true })),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "editors don't decide it");
    let (status, v) = c.opt_in(true).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    assert_eq!(v["machine_tokens"], true);

    // Only the host agent of the machine's host gets one.
    let (status, _) = c.token_for(c.machine, SecretKey::generate().public()).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let token = c.token().await.expect("a token");

    // Through the host agent: the gateway's endpoints, as the machine.
    let (status, v) = c.models(&token).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    assert_eq!(v["data"][0]["id"], "gpt-test");
    let (status, v) = c
        .inside(
            c.machine,
            Method::POST,
            "chat/completions",
            &token,
            Some(json!({ "model": "gpt-test", "stream": true,
                         "messages": [{ "role": "user", "content": "ping" }] })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{v}");
    assert!(v.as_str().unwrap().contains("pong"));
    let mut recorded = None;
    for _ in 0..100 {
        recorded = sqlx::query_as::<_, (String, Option<Uuid>, Option<Uuid>)>(
            "select principal, machine_id, user_id from inference.usage",
        )
        .fetch_optional(&pool)
        .await
        .unwrap();
        if recorded.is_some() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert_eq!(
        recorded,
        Some((
            format!("machine:{}", c.machine),
            Some(c.machine),
            Some(c.bob.id)
        ))
    );
    // The usage record is the model call's; minting the token is an event in
    // the machine's org, each call it forwards isn't one (§18.7).
    let audited = |action: &'static str| {
        let pool = pool.clone();
        async move {
            sqlx::query_scalar::<_, i64>(
                "select count(*) from core.events \
                 where type = 'audit.request' and payload->>'action' = $1",
            )
            .bind(action)
            .fetch_one(&pool)
            .await
            .unwrap()
        }
    };
    assert_eq!(audited("agent_inference_token").await, 0);
    assert_eq!(audited("agent_inference_post").await, 0);
    let (status, minted) = c
        .send(
            &c.api,
            Method::GET,
            "/v1/orgs/acme/audit?action=machine.token_minted",
            Some(c.alice.key),
            &[],
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{minted}");
    let minted = minted.as_array().unwrap();
    assert!(!minted.is_empty());
    assert_eq!(minted[0]["payload"]["machine"], json!(c.machine));
    assert_eq!(minted[0]["payload"]["project"], json!(c.project));
    assert!(
        minted[0]["payload"]["by"]
            .as_str()
            .unwrap()
            .starts_with("host:")
    );

    // Revoking the project's tokens refuses this one; the host agent's next
    // one, even in the same second, works.
    let (status, v) = c
        .send(
            &c.api,
            Method::POST,
            &format!("/v1/projects/{}/revoke-tokens", c.project),
            Some(c.alice.key),
            &[],
            None,
        )
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{v}");
    assert_eq!(c.models(&token).await.0, StatusCode::UNAUTHORIZED);
    let token = c.token().await.unwrap();
    assert_eq!(c.models(&token).await.0, StatusCode::OK);

    // Nothing else of apid's, whatever the token.
    for (method, rest, refused) in [
        (Method::GET, "accounts", StatusCode::NOT_FOUND),
        (Method::POST, "tokens", StatusCode::NOT_FOUND),
        (Method::GET, "../../projects", StatusCode::NOT_FOUND),
        (Method::DELETE, "responses", StatusCode::FORBIDDEN),
    ] {
        let (status, _) = c.inside(c.machine, method, rest, &token, None).await;
        assert_eq!(status, refused, "{rest}");
    }
    // Not from outside the machine, nor through another machine's host port.
    let auth = format!("Bearer {token}");
    let (status, _) = c
        .send(
            &c.api,
            Method::GET,
            "/v1/inference/models",
            None,
            &[("authorization", &auth)],
            None,
        )
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "only from inside");
    let (status, _) = c.inside(c.other, Method::GET, "models", &token, None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "another machine's");
    // Nor another host, nor without a machine token.
    let (status, _) = c
        .send(
            &c.agent,
            Method::GET,
            &format!("/v1/agent/machines/{}/inference/models", c.machine),
            Some(SecretKey::generate().public()),
            &[("authorization", &auth)],
            None,
        )
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, _) = c.models("").await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, v) = c
        .send(
            &c.api,
            Method::POST,
            "/v1/inference/tokens",
            Some(c.bob.key),
            &[],
            Some(json!({ "org": "acme" })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{v}");
    let personal = v["token"].as_str().unwrap().to_owned();
    let (status, _) = c.models(&personal).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "a person's token");

    // Spinning down revokes it; after the resume, a new one works at once,
    // even in the same second.
    let spin = |action: &'static str| {
        let c = &c;
        async move {
            let (status, v) = c
                .send(
                    &c.api,
                    Method::POST,
                    &format!("/v1/machines/{}/{action}", c.machine),
                    Some(c.bob.key),
                    &[],
                    None,
                )
                .await;
            assert_eq!(status, StatusCode::OK, "{action}: {v}");
        }
    };
    spin("spin-down").await;
    let (status, _) = c.models(&token).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "revoked at spin-down");
    assert!(c.token().await.is_none(), "none while it's stopping");
    spin("resume").await;
    let token = c.token().await.unwrap();
    let (status, v) = c.models(&token).await;
    assert_eq!(status, StatusCode::OK, "{v}");

    // Attaching it to a thread: the old token goes, the new one acts as the
    // thread's user; a takeover revokes that one too.
    let thread = Uuid::now_v7();
    sql(
        &pool,
        "insert into threads.threads (id, project_id, acting_as, created_by, access) \
         values ($1, $2, $3, $3, 'full')",
        &[thread, c.project, c.bob.id],
    )
    .await;
    let (status, v) = c
        .send(
            &c.api,
            Method::POST,
            &format!("/v1/machines/{}/attach", c.machine),
            Some(c.bob.key),
            &[],
            Some(json!({ "thread": thread })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{v}");
    let (status, _) = c.models(&token).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "revoked when attached");
    let token = c.token().await.unwrap();
    assert_eq!(c.models(&token).await.0, StatusCode::OK);
    sql(
        &pool,
        "update threads.threads set acting_as = $2 where id = $1",
        &[thread, c.alice.id],
    )
    .await;
    assert_eq!(
        c.models(&token).await.0,
        StatusCode::UNAUTHORIZED,
        "taken over"
    );
    let token = c.token().await.unwrap();
    assert_eq!(c.models(&token).await.0, StatusCode::OK, "as alice now");
    let (status, _) = c
        .send(
            &c.api,
            Method::POST,
            &format!("/v1/machines/{}/detach", c.machine),
            Some(c.bob.key),
            &[],
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        c.models(&token).await.0,
        StatusCode::UNAUTHORIZED,
        "detached"
    );

    // Back to bob, who loses edit access: refused at the next request.
    let token = c.token().await.unwrap();
    assert_eq!(c.models(&token).await.0, StatusCode::OK);
    sql(
        &pool,
        "update auth.project_members set role = 'viewer' where project_id = $1 and user_id = $2",
        &[c.project, c.bob.id],
    )
    .await;
    let (status, v) = c.models(&token).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{v}");
    assert!(c.token().await.is_none(), "and gets no new one");
    sql(
        &pool,
        "update auth.project_members set role = 'editor' where project_id = $1 and user_id = $2",
        &[c.project, c.bob.id],
    )
    .await;
    assert_eq!(c.models(&token).await.0, StatusCode::OK);

    // The project turning them off stops them on the next request.
    c.opt_in(false).await;
    let (status, _) = c.models(&token).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert!(c.token().await.is_none());

    // A machine owned by a service account gets none.
    c.opt_in(true).await;
    sql(
        &pool,
        "insert into auth.service_accounts (id, org_id, project_id, name, role) \
         values ($1, (select org_id from auth.projects where id = $2), $2, 'ci', 'editor')",
        &[Uuid::nil(), c.project],
    )
    .await;
    sql(
        &pool,
        "update machines.machines set owner_id = $2 where id = $1",
        &[c.machine, Uuid::nil()],
    )
    .await;
    assert_eq!(
        c.models(&token).await.0,
        StatusCode::UNAUTHORIZED,
        "owner changed"
    );
    let (_, v) = c.token_for(c.machine, c.host).await;
    assert!(
        v["reason"].as_str().unwrap().contains("service account"),
        "{v}"
    );

    // Destroying it: gone for good (and revoked, though its host agent
    // can't ask for anything for it any more).
    sql(
        &pool,
        "update machines.machines set owner_id = $2 where id = $1",
        &[c.machine, c.bob.id],
    )
    .await;
    let token = c.token().await.unwrap();
    let (status, _) = c
        .send(
            &c.api,
            Method::DELETE,
            &format!("/v1/machines/{}", c.machine),
            Some(c.bob.key),
            &[],
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(c.models(&token).await.0, StatusCode::GONE);
    let (status, _) = c.token_for(c.machine, c.host).await;
    assert_eq!(status, StatusCode::GONE);
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn the_cluster_policy_comes_first(pool: PgPool) {
    let c = Cluster::new(pool, false).await;
    let (status, v) = c.opt_in(true).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(v["cluster_allows"], false);
    let (status, v) = c.token_for(c.machine, c.host).await;
    assert_eq!(status, StatusCode::OK);
    assert!(v["token"].is_null());
    assert!(
        v["reason"]
            .as_str()
            .unwrap()
            .contains("allow_machine_tokens"),
        "{v}"
    );
}
