//! Org integrations end to end on real Postgres (§19): the GitHub App flows,
//! git credentials minted for a machine's host agent, 1Password through
//! `opd`, bindings, approvals, delivery and saves, against recorded GitHub
//! and 1Password Connect APIs (§16.3).

use std::sync::Arc;

use anastro_api::cluster::integrations::{self, Integrations, PURPOSE};
use anastro_api::{AppState, ServeOptions, agent, app};
use anastro_db::{Db, PgPool};
use anastro_integrations::fake::{CONNECT_TOKEN, FakeConnect, FakeGithub, WEBHOOK_SECRET};
use anastro_integrations::github::{Github, sign_webhook};
use anastro_integrations::opd::backend::{Backend, ConnectApi};
use anastro_integrations::opd::{OpdClient, server};
use anastro_integrations::seal::Kek;
use anastro_iroh_transport::{EndpointId, Peer, SecretKey};
use axum::Router;
use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tower::ServiceExt;
use uuid::Uuid;

const STRIPE: &str = "op://Anastro – acme/Stripe test/credential";
const ENV: &str = "op://Anastro – acme/api .env/notesPlain";

struct Cluster {
    pool: PgPool,
    state: AppState,
    api: Router,
    agent: Router,
    github: FakeGithub,
    connect: FakeConnect,
    org: Uuid,
    project: Uuid,
    /// Org owner and cluster admin.
    alice: EndpointId,
    /// Project editor; owns the machine.
    bob: (Uuid, EndpointId),
    /// Project viewer.
    carol: EndpointId,
    host: EndpointId,
    machine: Uuid,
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

async fn exec(pool: &PgPool, sql: &'static str, binds: &[Uuid]) {
    let mut q = sqlx::query(sql);
    for b in binds {
        q = q.bind(*b);
    }
    q.execute(pool).await.unwrap();
}

impl Cluster {
    async fn new(pool: PgPool) -> Self {
        let _ = rustls::crypto::ring::default_provider().install_default();
        let db = Db::from(pool.clone());
        let alice = SecretKey::generate().public();
        anastro_db::auth::bootstrap_admin(&db, "alice", &alice.to_string())
            .await
            .unwrap();
        let (alice_id,): (Uuid,) = sqlx::query_as("select id from auth.users where name = 'alice'")
            .fetch_one(&pool)
            .await
            .unwrap();
        let bob = user(&pool, "bob").await;
        let carol = user(&pool, "carol").await;
        let (org, project) = (Uuid::now_v7(), Uuid::now_v7());
        exec(
            &pool,
            "insert into auth.orgs (id, name) values ($1, 'acme')",
            &[org],
        )
        .await;
        exec(
            &pool,
            "insert into auth.projects (id, org_id, name) values ($1, $2, 'api')",
            &[project, org],
        )
        .await;
        for (u, role) in [(alice_id, "owner"), (bob.0, "member"), (carol.0, "member")] {
            sqlx::query("insert into auth.org_members (org_id, user_id, role) values ($1, $2, $3)")
                .bind(org)
                .bind(u)
                .bind(role)
                .execute(&pool)
                .await
                .unwrap();
        }
        for (u, role) in [(bob.0, "editor"), (carol.0, "viewer")] {
            sqlx::query(
                "insert into auth.project_members (project_id, user_id, role) values ($1, $2, $3)",
            )
            .bind(project)
            .bind(u)
            .bind(role)
            .execute(&pool)
            .await
            .unwrap();
        }
        let host = SecretKey::generate().public();
        let (host_id, machine) = (Uuid::now_v7(), Uuid::now_v7());
        sqlx::query(
            "insert into machines.hosts (id, node, endpoint_id, inventory) values ($1, 'cp1', $2, '{}')",
        )
        .bind(host_id)
        .bind(host.to_string())
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "insert into machines.machines (id, project_id, name, owner_id, creator_kind, creator_id, \
             environment, cpus, memory_bytes, disk_bytes, host_id, state) \
             values ($1, $2, 'scratch', $3, 'user', $3, '{\"kind\":\"base\"}', 2, 1073741824, 1073741824, $4, 'running')",
        )
        .bind(machine)
        .bind(project)
        .bind(bob.0)
        .bind(host_id)
        .execute(&pool)
        .await
        .unwrap();

        let github = FakeGithub::start().await;
        let connect = FakeConnect::start().await;
        let opd = server::router(Arc::new(server::Opd {
            kek: Kek::generate(server::PURPOSE),
            backend: Backend::Connect(ConnectApi::new(&connect.url)),
        }));
        let state = AppState {
            db: Some(db),
            integrations: Some(Arc::new(
                Integrations::new(Kek::generate(PURPOSE))
                    .with_github(Github::new(&github.url, &github.url), false)
                    .with_opd(OpdClient::InProcess(opd))
                    .with_public_url(Some("https://anastro.example.com".into())),
            )),
            ..Default::default()
        };
        Self {
            api: app(state.clone(), ServeOptions { ui_dir: None }),
            agent: agent::app(state.clone()),
            state,
            pool,
            github,
            connect,
            org,
            project,
            alice,
            bob,
            carol: carol.1,
            host,
            machine,
        }
    }

    async fn send(
        &self,
        router: &Router,
        method: Method,
        path: &str,
        peer: Option<EndpointId>,
        body: Option<Value>,
    ) -> (StatusCode, Value) {
        let mut req = Request::builder().method(method).uri(path);
        if body.is_some() {
            req = req.header("content-type", "application/json");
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

    async fn call(
        &self,
        method: Method,
        path: &str,
        who: EndpointId,
        body: Option<Value>,
    ) -> (StatusCode, Value) {
        self.send(&self.api, method, path, Some(who), body).await
    }

    async fn ok(&self, method: Method, path: &str, who: EndpointId, body: Option<Value>) -> Value {
        let (status, v) = self.call(method, path, who, body).await;
        assert!(status.is_success(), "{path}: {status} {v}");
        v
    }

    /// The host agent of the machine's host, on `anastro/agent/1`.
    async fn host(&self, path: &str, body: Value) -> (StatusCode, Value) {
        self.send(
            &self.agent,
            Method::POST,
            &format!("/v1/agent/machines/{}{path}", self.machine),
            Some(self.host),
            Some(body),
        )
        .await
    }

    async fn credential(&self, path: &str) -> (StatusCode, Value) {
        self.host(
            "/git-credential",
            json!({ "protocol": "https", "host": "github.com", "path": path }),
        )
        .await
    }

    async fn secrets(&self, boot: Uuid, declared: Value, have: Option<&str>) -> Value {
        let (status, v) = self
            .host(
                "/secrets",
                json!({ "boot": boot, "declared": declared, "have": have }),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{v}");
        v
    }

    async fn events(&self, type_: &str) -> i64 {
        sqlx::query_scalar("select count(*) from core.events where type = $1")
            .bind(type_)
            .fetch_one(&self.pool)
            .await
            .unwrap()
    }

    /// Register the app through the manifest flow and install it for the org.
    async fn app_installed(&self) {
        let m = self
            .ok(
                Method::POST,
                "/v1/integrations/github/app/manifest",
                self.alice,
                Some(json!({ "redirect_url": "http://127.0.0.1:9/callback" })),
            )
            .await;
        self.ok(
            Method::POST,
            "/v1/integrations/github/app/conversions",
            self.alice,
            Some(json!({ "code": "manifest-code", "state": m["state"] })),
        )
        .await;
        self.github.install(77, "acme", &["acme/api", "acme/web"]);
        let i = self
            .ok(
                Method::POST,
                &format!("/v1/orgs/{}/github/install", self.org),
                self.alice,
                None,
            )
            .await;
        let state = i["state"].as_str().unwrap();
        let (status, _) = self
            .send(
                &self.api,
                Method::GET,
                &format!(
                    "/v1/integrations/github/setup?installation_id=77&setup_action=install&state={state}"
                ),
                None,
                None,
            )
            .await;
        assert_eq!(status, StatusCode::OK);
    }
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn the_github_app_and_git_credentials(pool: PgPool) {
    let c = Cluster::new(pool).await;
    let (status, _) = c
        .call(Method::GET, "/v1/integrations/github/app", c.alice, None)
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "no app yet");

    // The manifest flow, for cluster admins only.
    let (status, _) = c
        .call(
            Method::POST,
            "/v1/integrations/github/app/manifest",
            c.bob.1,
            Some(json!({ "redirect_url": "http://127.0.0.1:9/cb" })),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let m = c
        .ok(
            Method::POST,
            "/v1/integrations/github/app/manifest",
            c.alice,
            Some(json!({ "redirect_url": "http://127.0.0.1:9/cb", "github_org": "acme" })),
        )
        .await;
    assert!(
        m["post_url"]
            .as_str()
            .unwrap()
            .contains("/organizations/acme/settings/apps/new?state=")
    );
    assert_eq!(
        m["manifest"]["hook_attributes"]["url"],
        "https://anastro.example.com/v1/integrations/github/webhook"
    );
    assert_eq!(m["manifest"]["default_permissions"]["contents"], "write");
    let (status, _) = c
        .call(
            Method::POST,
            "/v1/integrations/github/app/conversions",
            c.alice,
            Some(json!({ "code": "manifest-code", "state": "forged" })),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let app = c
        .ok(
            Method::POST,
            "/v1/integrations/github/app/conversions",
            c.alice,
            Some(json!({ "code": "manifest-code", "state": m["state"] })),
        )
        .await;
    assert_eq!(app["slug"], "anastro-test");
    assert_eq!(
        app["bot_email"],
        "190000001+anastro-test[bot]@users.noreply.github.com"
    );
    assert_eq!(app["webhooks"], true);
    let (_, again) = c
        .call(Method::GET, "/v1/integrations/github/app", c.carol, None)
        .await;
    assert_eq!(again["app_id"], 4242);

    // An installation links to the org by the state its install began with.
    c.github.install(77, "acme", &["acme/api", "acme/web"]);
    let (status, _) = c
        .call(
            Method::POST,
            &format!("/v1/orgs/{}/github/installations", c.org),
            c.bob.1,
            Some(json!({ "installation_id": 77 })),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "org admins only");
    let i = c
        .ok(
            Method::POST,
            &format!("/v1/orgs/{}/github/install", c.org),
            c.alice,
            None,
        )
        .await;
    assert!(
        i["url"]
            .as_str()
            .unwrap()
            .contains("/apps/anastro-test/installations/new?state=")
    );
    let (status, body) = c
        .send(
            &c.api,
            Method::GET,
            &format!(
                "/v1/integrations/github/setup?installation_id=77&state={}",
                i["state"].as_str().unwrap()
            ),
            None,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let list = c
        .ok(
            Method::GET,
            &format!("/v1/orgs/acme/github/installations"),
            c.carol,
            None,
        )
        .await;
    assert_eq!(list[0]["id"], 77);
    assert_eq!(list[0]["org"], json!(c.org));

    // Projects pick repositories from their org's installations.
    let repos = format!("/v1/projects/{}/repos", c.project);
    let (status, _) = c
        .call(
            Method::POST,
            &repos,
            c.bob.1,
            Some(json!({ "repo": "acme/api", "write": true })),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "project owners only");
    c.ok(
        Method::POST,
        &repos,
        c.alice,
        Some(json!({ "repo": "Acme/API", "write": true })),
    )
    .await;
    let (status, _) = c
        .call(
            Method::POST,
            &repos,
            c.alice,
            Some(json!({ "repo": "other/thing" })),
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(
        c.ok(Method::GET, &repos, c.carol, None).await[0]["repo"],
        "acme/api"
    );

    // Only the machine's own host agent gets credentials, for its project's
    // repositories, scoped to one repository.
    let (status, _) = c
        .send(
            &c.agent,
            Method::POST,
            &format!("/v1/agent/machines/{}/git-credential", c.machine),
            Some(SecretKey::generate().public()),
            Some(json!({ "protocol": "https", "host": "github.com", "path": "acme/api.git" })),
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, cred) = c.credential("acme/api.git").await;
    assert_eq!(status, StatusCode::OK, "{cred}");
    assert_eq!(cred["username"], "x-access-token");
    assert_eq!(cred["password"], "ghs_fake0001");
    let minted = c.github.minted();
    assert_eq!(minted[0].repositories, ["api"]);
    assert_eq!(minted[0].permissions["contents"], "write");
    assert_eq!(c.events("git.credential_minted").await, 1);
    let (status, e) = c.credential("acme/web.git").await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{e}");
    let (status, _) = c.credential("").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    // A viewer acting-as user gets read-only tokens.
    sqlx::query("update auth.project_members set role = 'viewer' where user_id = $1")
        .bind(c.bob.0)
        .execute(&c.pool)
        .await
        .unwrap();
    assert_eq!(c.credential("acme/api").await.0, StatusCode::OK);
    assert_eq!(c.github.minted()[1].permissions["contents"], "read");

    // Git identity: the bot, until the acting-as user links GitHub.
    let boot = Uuid::now_v7();
    let s = c.secrets(boot, json!([]), None).await;
    assert_eq!(s["env"]["GIT_AUTHOR_NAME"], "anastro-test[bot]");
    assert_eq!(s["env"]["ANASTRO_GIT_BRANCH_PREFIX"], "anastro/");
    let a = c
        .ok(
            Method::POST,
            "/v1/integrations/github/user/authorize",
            c.bob.1,
            Some(json!({})),
        )
        .await;
    assert!(
        a["url"]
            .as_str()
            .unwrap()
            .contains("client_id=Iv23liTestClient")
    );
    let (status, _) = c
        .call(
            Method::POST,
            "/v1/integrations/github/user",
            c.alice,
            Some(json!({ "code": "user-code", "state": a["state"] })),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "bob's state, not alice's");
    let a = c
        .ok(
            Method::POST,
            "/v1/integrations/github/user/authorize",
            c.bob.1,
            Some(json!({})),
        )
        .await;
    let link = c
        .ok(
            Method::POST,
            "/v1/integrations/github/user",
            c.bob.1,
            Some(json!({ "code": "user-code", "state": a["state"] })),
        )
        .await;
    assert_eq!(link["email"], "583231+alice-gh@users.noreply.github.com");
    c.ok(
        Method::PUT,
        &format!("/v1/orgs/{}/git", c.org),
        c.alice,
        Some(
            json!({ "author": "user", "committer": "bot", "branch_prefix": "agents/",
                     "trailers": ["Co-authored-by: {user.name} <{user.github_email}>"],
                     "signing": "verified" }),
        ),
    )
    .await;
    let s = c.secrets(boot, json!([]), None).await;
    assert_eq!(s["env"]["GIT_AUTHOR_NAME"], "Alice Liddell");
    assert_eq!(s["env"]["GIT_COMMITTER_NAME"], "anastro-test[bot]");
    assert_eq!(s["env"]["ANASTRO_GIT_BRANCH_PREFIX"], "agents/");
    assert_eq!(
        s["env"]["ANASTRO_GIT_TRAILERS"],
        "Co-authored-by: Alice Liddell <583231+alice-gh@users.noreply.github.com>"
    );
    let (status, _) = c
        .call(
            Method::PUT,
            &format!("/v1/orgs/{}/git", c.org),
            c.alice,
            Some(
                json!({ "author": "fixed", "committer": "bot", "branch_prefix": "x/",
                         "trailers": [], "signing": "verified" }),
            ),
        )
        .await;
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "fixed needs a name and email"
    );

    // Removing the repository revokes what was minted for it.
    let (status, _) = c
        .call(Method::DELETE, &format!("{repos}/acme/api"), c.alice, None)
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert_eq!(c.github.revoked(), ["ghs_fake0001", "ghs_fake0002"]);
    assert_eq!(c.credential("acme/api").await.0, StatusCode::FORBIDDEN);

    // Uninstalling, by webhook: a forged one is refused.
    c.ok(
        Method::POST,
        &repos,
        c.alice,
        Some(json!({ "repo": "acme/api" })),
    )
    .await;
    let hook = json!({ "action": "deleted", "installation": c.github.state.lock().unwrap().installations[&77] });
    let body = hook.to_string();
    let webhook = |sig: String| {
        Request::post("/v1/integrations/github/webhook")
            .header("x-github-event", "installation")
            .header("x-hub-signature-256", sig)
            .header("content-type", "application/json")
            .body(Body::from(body.clone()))
            .unwrap()
    };
    let res = c
        .api
        .clone()
        .oneshot(webhook(sign_webhook("wrong", body.as_bytes())))
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::UNAUTHORIZED);
    let res = c
        .api
        .clone()
        .oneshot(webhook(sign_webhook(WEBHOOK_SECRET, body.as_bytes())))
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::NO_CONTENT);
    assert_eq!(c.credential("acme/api").await.0, StatusCode::FORBIDDEN);
    assert_eq!(c.events("github.installation_removed").await, 1);
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn require_user_access_checks_github(pool: PgPool) {
    let mut c = Cluster::new(pool).await;
    let state = AppState {
        integrations: Some(Arc::new(
            Integrations::new(Kek::generate(PURPOSE))
                .with_github(Github::new(&c.github.url, &c.github.url), true),
        )),
        ..c.state.clone()
    };
    c.api = app(state.clone(), ServeOptions { ui_dir: None });
    c.agent = agent::app(state);
    c.app_installed().await;
    c.ok(
        Method::POST,
        &format!("/v1/projects/{}/repos", c.project),
        c.alice,
        Some(json!({ "repo": "acme/api", "write": true })),
    )
    .await;
    let (status, e) = c.credential("acme/api").await;
    assert_eq!(status, StatusCode::FORBIDDEN, "not linked: {e}");
    let a = c
        .ok(
            Method::POST,
            "/v1/integrations/github/user/authorize",
            c.bob.1,
            Some(json!({})),
        )
        .await;
    c.ok(
        Method::POST,
        "/v1/integrations/github/user",
        c.bob.1,
        Some(json!({ "code": "user-code", "state": a["state"] })),
    )
    .await;
    assert_eq!(
        c.credential("acme/api").await.0,
        StatusCode::FORBIDDEN,
        "no access on GitHub"
    );
    c.github
        .state
        .lock()
        .unwrap()
        .user_access
        .insert("acme/api".into(), (true, false));
    assert_eq!(c.credential("acme/api").await.0, StatusCode::OK);
    assert_eq!(
        c.github.minted()[0].permissions["contents"],
        "read",
        "never more than the user has on GitHub"
    );
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn secrets_from_1password(pool: PgPool) {
    let c = Cluster::new(pool).await;
    let conns = format!("/v1/orgs/{}/secrets/connections", c.org);
    let (status, _) = c
        .call(
            Method::POST,
            &conns,
            c.alice,
            Some(json!({ "token": "wrong" })),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _) = c
        .call(
            Method::POST,
            &conns,
            c.bob.1,
            Some(json!({ "token": CONNECT_TOKEN })),
        )
        .await;
    assert_eq!(
        status,
        StatusCode::FORBIDDEN,
        "org admins connect the org's"
    );
    let conn = c
        .ok(
            Method::POST,
            &conns,
            c.alice,
            Some(
                json!({ "token": CONNECT_TOKEN, "label": "acme", "vaults": ["Anastro – acme"],
                         "write_vault": "Anastro – acme" }),
            ),
        )
        .await;
    assert!(!conn.to_string().contains(CONNECT_TOKEN));
    assert_eq!(conn["vaults"][0]["enabled"], true);
    assert_eq!(conn["vaults"][1]["enabled"], false);
    let vault = conn["vaults"][0]["id"].as_str().unwrap();
    let conn_id = conn["id"].as_str().unwrap();
    assert_eq!(
        c.ok(Method::GET, &conns, c.carol, None)
            .await
            .as_array()
            .unwrap()
            .len(),
        1
    );

    // The picker: names and references, never values.
    let items = c
        .ok(
            Method::GET,
            &format!("{conns}/{conn_id}/vaults/{vault}/items"),
            c.bob.1,
            None,
        )
        .await;
    assert_eq!(items.as_array().unwrap().len(), 2);
    let item = c
        .ok(
            Method::GET,
            &format!("{conns}/{conn_id}/vaults/{vault}/items/u3i5vgv6xugmyvv4ufw2ccqv2e"),
            c.bob.1,
            None,
        )
        .await;
    assert!(!item.to_string().contains("sk_"));
    assert!(
        item["fields"]
            .as_array()
            .unwrap()
            .iter()
            .any(|f| f["reference"] == STRIPE)
    );
    let (status, _) = c
        .call(
            Method::GET,
            &format!("{conns}/{conn_id}/vaults/Shared/items"),
            c.bob.1,
            None,
        )
        .await;
    assert_eq!(
        status,
        StatusCode::NOT_FOUND,
        "a vault the org didn't enable"
    );

    // Bindings: project owners.
    let secrets = format!("/v1/projects/{}/secrets", c.project);
    let (status, _) = c
        .call(
            Method::PUT,
            &format!("{secrets}/STRIPE_KEY"),
            c.bob.1,
            Some(json!({ "reference": STRIPE })),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    c.ok(
        Method::PUT,
        &format!("{secrets}/STRIPE_KEY"),
        c.alice,
        Some(json!({ "reference": STRIPE })),
    )
    .await;
    c.ok(
        Method::PUT,
        &format!("{secrets}/app-env"),
        c.alice,
        Some(json!({ "reference": ENV, "approval": "first-use" })),
    )
    .await;
    let (status, _) = c
        .call(
            Method::PUT,
            &format!("{secrets}/NOPE"),
            c.alice,
            Some(json!({ "reference": "op://Anastro – acme/Stripe test/nope" })),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    // A machine starts: what's bound and approved, by env or file.
    let declared = json!([
        { "name": "STRIPE_KEY", "env": "STRIPE_KEY" },
        { "name": "app-env", "path": ".env", "mode": "0600" },
        { "name": "MISSING", "env": "MISSING" },
    ]);
    let boot = Uuid::now_v7();
    let s = c.secrets(boot, declared.clone(), None).await;
    assert_eq!(s["secrets"].as_array().unwrap().len(), 1, "{s}");
    assert_eq!(s["secrets"][0]["value"], "sk_test_51Hx0123456789abcdef");
    assert_eq!(
        s["secrets"][0]["target"],
        json!({ "kind": "env", "var": "STRIPE_KEY" })
    );
    let reasons: Vec<(&str, &str)> = s["withheld"]
        .as_array()
        .unwrap()
        .iter()
        .map(|w| (w["name"].as_str().unwrap(), w["reason"].as_str().unwrap()))
        .collect();
    assert_eq!(reasons, [("MISSING", "unbound"), ("app-env", "approval")]);
    let listed = c.ok(Method::GET, &secrets, c.carol, None).await;
    assert_eq!(listed["needed"][0]["name"], "MISSING");
    assert!(!listed.to_string().contains("sk_test"));

    // A project editor approves; viewers and the machine's host can't.
    let approvals = format!("/v1/projects/{}/secret-approvals", c.project);
    let pending = c.ok(Method::GET, &approvals, c.bob.1, None).await;
    let id = pending[0]["id"].as_str().unwrap();
    let (status, _) = c
        .call(
            Method::POST,
            &format!("{approvals}/{id}"),
            c.carol,
            Some(json!({ "approve": true })),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    c.ok(
        Method::POST,
        &format!("{approvals}/{id}"),
        c.bob.1,
        Some(json!({ "approve": true })),
    )
    .await;
    let s = c
        .secrets(boot, declared.clone(), s["version"].as_str())
        .await;
    assert_eq!(s["unchanged"], false);
    let file = s["secrets"]
        .as_array()
        .unwrap()
        .iter()
        .find(|v| v["name"] == "app-env")
        .unwrap();
    assert_eq!(
        file["target"],
        json!({ "kind": "file", "path": ".env", "mode": 0o600 })
    );

    // Nothing changed: no 1Password reads.
    let reads = c.connect.state.lock().unwrap().reads;
    let again = c
        .secrets(boot, declared.clone(), s["version"].as_str())
        .await;
    assert_eq!(again["unchanged"], true);
    assert!(again["secrets"].as_array().unwrap().is_empty());
    assert_eq!(c.connect.state.lock().unwrap().reads, reads);

    // 1Password rate-limits: running machines keep theirs; a resume waits.
    c.connect.state.lock().unwrap().rate_limited = true;
    let limited = c.secrets(Uuid::now_v7(), declared.clone(), None).await;
    assert!(
        limited["withheld"]
            .as_array()
            .unwrap()
            .iter()
            .any(|w| w["reason"] == "unavailable")
    );
    assert!(
        limited["version"]
            .as_str()
            .unwrap()
            .starts_with("incomplete:")
    );
    c.connect.state.lock().unwrap().rate_limited = false;

    // The acting-as user leaves the project: nothing more, at the next check.
    sqlx::query("delete from auth.project_members where user_id = $1")
        .bind(c.bob.0)
        .execute(&c.pool)
        .await
        .unwrap();
    let revoked = c
        .secrets(boot, declared.clone(), s["version"].as_str())
        .await;
    assert_eq!(revoked["version"], "revoked");
    assert_eq!(revoked["unchanged"], false);
    assert!(revoked["secrets"].as_array().unwrap().is_empty());
    sqlx::query(
        "insert into auth.project_members (project_id, user_id, role) values ($1, $2, 'editor')",
    )
    .bind(c.project)
    .bind(c.bob.0)
    .execute(&c.pool)
    .await
    .unwrap();

    // An agent saves a secret it made: pending approval, then written.
    let save = json!({ "name": "STRIPE_RESTRICTED_KEY", "value": "rk_test_51Hnew", "kind": "api-credential",
                       "host": "api.stripe.com", "bind": true,
                       "command": "stripe api_keys create --restricted | anastro-secret save ..." });
    let (status, saved) = c.host("/secrets/save", save.clone()).await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    assert_eq!(
        saved["message"],
        "saved STRIPE_RESTRICTED_KEY → op://Anastro – acme/api · STRIPE_RESTRICTED_KEY/credential (pending approval)"
    );
    integrations::run_once(&c.state).await.unwrap();
    assert_eq!(
        c.connect.state.lock().unwrap().writes,
        0,
        "waits for approval"
    );
    let saves = format!("/v1/projects/{}/secret-saves", c.project);
    let card = &c.ok(Method::GET, &saves, c.bob.1, None).await[0];
    assert_eq!(card["status"], "pending_approval");
    assert!(!card.to_string().contains("rk_test"));
    let id = card["id"].as_str().unwrap();
    c.ok(
        Method::POST,
        &format!("{saves}/{id}"),
        c.bob.1,
        Some(json!({ "approve": true })),
    )
    .await;
    integrations::run_once(&c.state).await.unwrap();
    assert_eq!(c.connect.state.lock().unwrap().writes, 1);
    let card = &c.ok(Method::GET, &saves, c.bob.1, None).await[0];
    assert_eq!(card["status"], "saved", "{card}");
    let value_left: Option<Vec<u8>> =
        sqlx::query_scalar("select ciphertext from integrations.secret_saves where id = $1")
            .bind(Uuid::parse_str(id).unwrap())
            .fetch_one(&c.pool)
            .await
            .unwrap();
    assert!(value_left.is_none(), "the value goes once written");
    // --bind: this machine's next processes and every later machine get it.
    let s = c.secrets(Uuid::now_v7(), declared.clone(), None).await;
    let new = s["secrets"]
        .as_array()
        .unwrap()
        .iter()
        .find(|v| v["name"] == "STRIPE_RESTRICTED_KEY")
        .unwrap_or_else(|| panic!("{s}"));
    assert_eq!(new["value"], "rk_test_51Hnew");

    // Replacing only items Anastro made; saving can be turned off.
    let mut other = save.clone();
    other["name"] = json!("OTHER");
    other["replace"] = json!(true);
    assert_eq!(c.host("/secrets/save", other).await.0, StatusCode::CONFLICT);
    c.ok(
        Method::PUT,
        &format!("/v1/projects/{}/secret-settings", c.project),
        c.alice,
        Some(json!({ "allow_save": false, "save_approval": "always" })),
    )
    .await;
    assert_eq!(c.host("/secrets/save", save).await.0, StatusCode::FORBIDDEN);

    // Disconnecting drops the bindings with it.
    let (status, _) = c
        .call(Method::DELETE, &format!("{conns}/{conn_id}"), c.alice, None)
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let s = c.secrets(boot, declared, None).await;
    assert!(s["secrets"].as_array().unwrap().is_empty());
    assert_eq!(c.events("secrets.connection_removed").await, 1);
}
