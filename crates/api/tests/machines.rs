//! The machine control plane end to end on real Postgres (`just test`):
//! `apid`'s cluster API and `anastro/agent/1`, `schedd`'s passes, and fake
//! host agents in process (§16.3), every step driven by the test.

use std::sync::Arc;
use std::time::Duration;

use anastro_api::{AppState, ServeOptions, agent, app};
use anastro_db::{Db, PgPool};
use anastro_fakehost::{FakeGuests, FakeHost, FakeLink, Script};
use anastro_iroh_transport::{EndpointId, Peer, SecretKey};
use anastro_scheduler::Options;
use axum::Router;
use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tower::ServiceExt;
use uuid::Uuid;

struct Cluster {
    state: AppState,
    pool: PgPool,
    db: Db,
    api: Router,
    agent: Router,
    link: FakeLink,
    /// A project member with `editor`.
    alice: EndpointId,
    alice_id: Uuid,
    project: Uuid,
}

impl Drop for Cluster {
    fn drop(&mut self) {
        self.link.clear();
    }
}

impl Cluster {
    async fn new(pool: PgPool, node_config: Option<std::path::PathBuf>) -> Self {
        Self::with(pool, node_config, false).await
    }

    /// With the filesystem on: machines get workspaces (§13.11).
    async fn with_workspaces(pool: PgPool) -> Self {
        Self::with(pool, None, true).await
    }

    async fn with(pool: PgPool, node_config: Option<std::path::PathBuf>, workspaces: bool) -> Self {
        Self::with_agents(pool, node_config, workspaces, None).await
    }

    async fn with_agents(
        pool: PgPool,
        node_config: Option<std::path::PathBuf>,
        workspaces: bool,
        agents: Option<String>,
    ) -> Self {
        let db = Db::from(pool.clone());
        let alice = SecretKey::generate().public();
        anastro_db::auth::bootstrap_admin(&db, "alice", &alice.to_string())
            .await
            .unwrap();
        let project = project(&pool, "alice", "editor").await;
        let (alice_id,): (Uuid,) = sqlx::query_as("select id from auth.users where name = 'alice'")
            .fetch_one(&pool)
            .await
            .unwrap();
        let link = FakeLink::default();
        let state = AppState {
            db: Some(db.clone()),
            hosts: Some(Arc::new(link.clone())),
            node_config,
            workspaces,
            steer_grace: Some(Duration::from_millis(200)),
            terminal_quiet: Some(Duration::from_millis(300)),
            agents: agents.map(|url| anastro_api::cluster::threads::Agents {
                client: anastro_agents_client::Client::new(url, "0123456789abcdef0123456789abcdef"),
                default_access: anastro_api_types::threads::ThreadAccess::Full,
            }),
            ..Default::default()
        };
        Self {
            api: app(state.clone(), ServeOptions { ui_dir: None }),
            agent: agent::app(state.clone()),
            state,
            pool,
            db,
            link,
            alice,
            alice_id,
            project,
        }
    }

    /// A thread in the project, acting as alice.
    async fn thread(&self) -> Uuid {
        thread_in(&self.db, self.project, self.alice_id).await
    }

    /// A host agent on `node`, vouched for by `node_key`.
    async fn host(&self, node: &str, node_key: &SecretKey) -> FakeHost {
        self.host_with(FakeHost::new(node, node_key.clone(), self.agent.clone()))
            .await
    }

    async fn host_with(&self, host: FakeHost) -> FakeHost {
        host.register().await.unwrap();
        self.link.add(&host);
        host
    }

    async fn call(
        &self,
        method: Method,
        path: &str,
        peer: Option<EndpointId>,
        body: Option<Value>,
    ) -> (StatusCode, Value) {
        let (status, _, bytes) = self.raw(method, path, peer, body, None).await;
        (status, serde_json::from_slice(&bytes).unwrap_or_default())
    }

    async fn raw(
        &self,
        method: Method,
        path: &str,
        peer: Option<EndpointId>,
        body: Option<Value>,
        accept: Option<&str>,
    ) -> (StatusCode, String, Vec<u8>) {
        self.send(
            method,
            path,
            peer,
            body,
            &[("accept", accept.unwrap_or(""))],
        )
        .await
    }

    /// A request with headers (an empty value is left out).
    async fn send(
        &self,
        method: Method,
        path: &str,
        peer: Option<EndpointId>,
        body: Option<Value>,
        headers: &[(&str, &str)],
    ) -> (StatusCode, String, Vec<u8>) {
        let mut req = Request::builder().method(method).uri(path);
        for (k, v) in headers.iter().filter(|(_, v)| !v.is_empty()) {
            req = req.header(*k, *v);
        }
        if body.is_some() {
            req = req.header("content-type", "application/json");
        }
        let mut req = req
            .body(body.map_or(Body::empty(), |b| Body::from(b.to_string())))
            .unwrap();
        if let Some(id) = peer {
            req.extensions_mut().insert(Peer(id));
        }
        let res = self.api.clone().oneshot(req).await.unwrap();
        let status = res.status();
        let ct = res
            .headers()
            .get("content-type")
            .map(|v| v.to_str().unwrap().to_owned())
            .unwrap_or_default();
        let bytes = res.into_body().collect().await.unwrap().to_bytes().to_vec();
        (status, ct, bytes)
    }

    async fn post(&self, path: &str, body: Value) -> (StatusCode, Value) {
        self.call(Method::POST, path, Some(self.alice), Some(body))
            .await
    }

    async fn get(&self, path: &str) -> Value {
        let (status, body) = self.call(Method::GET, path, Some(self.alice), None).await;
        assert_eq!(status, StatusCode::OK, "{path}: {body}");
        body
    }

    async fn create(&self, extra: Value) -> Value {
        let mut body = json!({ "project": self.project });
        body.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        let (status, m) = self.post("/v1/machines", body).await;
        assert_eq!(status, StatusCode::CREATED, "{m}");
        m
    }

    async fn machine(&self, id: &Value) -> Value {
        self.get(&format!("/v1/machines/{}", id.as_str().unwrap()))
            .await
    }

    async fn pass(&self) -> anastro_scheduler::Pass {
        anastro_scheduler::pass(&self.db, &Options::default())
            .await
            .unwrap()
    }

    async fn events(&self, type_: &str) -> i64 {
        let (n,): (i64,) = sqlx::query_as("select count(*) from core.events where type = $1")
            .bind(type_)
            .fetch_one(&self.pool)
            .await
            .unwrap();
        n
    }
}

/// An org and project with `user` as a member in `role`.
async fn project(pool: &PgPool, user: &str, role: &str) -> Uuid {
    let (user,): (Uuid,) = sqlx::query_as("select id from auth.users where name = $1")
        .bind(user)
        .fetch_one(pool)
        .await
        .unwrap();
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
    sqlx::query("insert into auth.project_members (project_id, user_id, role) values ($1, $2, $3)")
        .bind(project)
        .bind(user)
        .bind(role)
        .execute(pool)
        .await
        .unwrap();
    project
}

async fn thread_in(db: &Db, project: Uuid, user: Uuid) -> Uuid {
    anastro_db::threads::create(
        db,
        anastro_db::threads::NewThread {
            project_id: project,
            title: "t",
            user,
            access: "full",
            model: None,
            forked_from: None,
            side_of: None,
        },
    )
    .await
    .unwrap()
    .id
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

async fn cp_node(db: &Db, name: &str) -> SecretKey {
    let key = SecretKey::generate();
    anastro_db::auth::register_node(db, name, &key.public().to_string())
        .await
        .unwrap();
    key
}

/// Keep schedd and the host agents going while a call waits on them.
fn drive(db: Db, hosts: Vec<FakeHost>) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        loop {
            anastro_scheduler::pass(&db, &Options::default())
                .await
                .unwrap();
            for h in &hosts {
                if !h.is_down() {
                    h.heartbeat().await.unwrap();
                }
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn a_machine_from_create_to_destroy(pool: PgPool) {
    let c = Cluster::new(pool, None).await;
    let cp1 = cp_node(&c.db, "cp1").await;
    let host = c.host("cp1", &cp1).await;

    let m = c
        .create(json!({ "name": "scratch", "environment": { "kind": "nix", "flake": "github:acme/envs#node" } }))
        .await;
    let id = m["id"].clone();
    assert_eq!(m["state"], "pending");
    assert_eq!(m["created_by"]["kind"], "user");
    let (status, _) = c
        .post(
            "/v1/machines",
            json!({ "project": c.project, "name": "scratch" }),
        )
        .await;
    assert_eq!(
        status,
        StatusCode::CONFLICT,
        "names are unique in a project"
    );

    // A single-node cluster: the converged node carries no taint.
    let pass = c.pass().await;
    assert_eq!(pass.placed.len(), 1, "{pass:?}");
    let m = c.machine(&id).await;
    assert_eq!(
        (m["state"].as_str(), m["node"].as_str()),
        (Some("starting"), Some("cp1"))
    );

    let hb = host.heartbeat().await.unwrap();
    assert_eq!(hb.desired.len(), 1);
    assert_eq!(hb.trusted, [cp1.public().to_string()]);
    assert_eq!(
        hb.desired[0].spec.environment,
        anastro_agent_proto::Environment::Nix {
            flake: "github:acme/envs#node".into()
        }
    );
    host.heartbeat().await.unwrap();
    let m = c.machine(&id).await;
    assert_eq!(m["state"], "running");
    assert_eq!(m["ip"], "10.200.0.2");

    let hosts = c.get("/v1/hosts").await;
    assert_eq!(hosts[0]["node"], "cp1");
    assert_eq!(hosts[0]["converged"], true);
    assert_eq!(hosts[0]["taints"], json!([]));
    assert_eq!(hosts[0]["allocated"]["cpus"], 2);

    // bash, with and without streaming, and a retry that replays.
    let bash = format!("/v1/machines/{}/bash", id.as_str().unwrap());
    let (status, r) = c
        .post(
            &bash,
            json!({ "cmd": "echo hi", "idempotency_key": "t1:e1" }),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{r}");
    assert_eq!(r["output"], "ran: echo hi\n");
    assert_eq!(
        (r["exit_code"].clone(), r["replayed"].clone()),
        (json!(0), json!(false))
    );
    let (_, again) = c
        .post(
            &bash,
            json!({ "cmd": "echo hi", "idempotency_key": "t1:e1" }),
        )
        .await;
    assert_eq!(again["replayed"], true);
    assert_eq!(again["run"], r["run"]);
    assert_eq!(host.ran().len(), 1, "a retry never runs the command again");

    let (status, ct, body) = c
        .raw(
            Method::POST,
            &bash,
            Some(c.alice),
            Some(json!({ "cmd": "ls" })),
            Some("text/event-stream"),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert!(ct.starts_with("text/event-stream"), "{ct}");
    let body = String::from_utf8(body).unwrap();
    assert!(
        body.contains("event: output") && body.contains("ran: ls"),
        "{body}"
    );
    assert!(
        body.contains("event: result") && body.contains("\"exit_code\":0"),
        "{body}"
    );
    assert_eq!(host.ran().len(), 2);

    // Spin down, then a command resumes it on its own.
    let (status, m) = c
        .post(
            &format!("/v1/machines/{}/spin-down", id.as_str().unwrap()),
            json!({}),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(m["desired_state"], "stopped");
    host.heartbeat().await.unwrap();
    host.heartbeat().await.unwrap();
    assert_eq!(c.machine(&id).await["state"], "stopped");
    let driver = drive(c.db.clone(), vec![host.clone()]);
    let (status, r) = c.post(&bash, json!({ "cmd": "uptime" })).await;
    assert_eq!(status, StatusCode::OK, "{r}");
    assert_eq!(r["output"], "ran: uptime\n");
    driver.abort();
    assert_eq!(c.machine(&id).await["state"], "running");

    // Attach and detach.
    let thread = c.thread().await;
    let attach = format!("/v1/machines/{}/attach", id.as_str().unwrap());
    let (status, m) = c.post(&attach, json!({ "thread": thread })).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(m["thread"], json!(thread));
    let (status, _) = c.post(&attach, json!({ "thread": c.thread().await })).await;
    assert_eq!(status, StatusCode::CONFLICT, "held by another thread");
    let (status, _) = c.post(&attach, json!({ "thread": Uuid::now_v7() })).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "no such thread");
    let attached = c
        .get(&format!("/v1/machines?project={}&attached=true", c.project))
        .await;
    assert_eq!(attached.as_array().unwrap().len(), 1);
    let (status, m) = c
        .post(
            &format!("/v1/machines/{}/detach", id.as_str().unwrap()),
            json!({}),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(m["thread"], Value::Null);

    // Destroy: the host tears it down, then it's gone.
    let (status, m) = c
        .call(
            Method::DELETE,
            &format!("/v1/machines/{}", id.as_str().unwrap()),
            Some(c.alice),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(m["state"], "destroying");
    assert!(host.heartbeat().await.unwrap().desired.is_empty());
    host.heartbeat().await.unwrap();
    assert!(host.machines().is_empty());
    assert_eq!(c.machine(&id).await["state"], "destroyed");
    assert!(c.get("/v1/machines").await.as_array().unwrap().is_empty());

    for (event, n) in [
        ("machine.created", 1),
        ("machine.scheduled", 2),
        ("machine.running", 2),
        ("machine.spin_down", 1),
        ("machine.stopped", 1),
        ("machine.resume", 1),
        ("machine.attached", 1),
        ("machine.detached", 1),
        ("machine.destroy", 1),
        ("machine.destroyed", 1),
        ("machine.bash", 3),
        ("host.registered", 1),
    ] {
        assert_eq!(c.events(event).await, n, "{event}");
    }
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn a_hosts_upload_lag_is_kept_as_unportable_since(pool: PgPool) {
    let c = Cluster::new(pool.clone(), None).await;
    let cp1 = cp_node(&c.db, "cp1").await;
    let host = c.host("cp1", &cp1).await;
    let m = c.create(json!({ "name": "lagging" })).await;
    let id: Uuid = m["id"].as_str().unwrap().parse().unwrap();
    c.pass().await;
    host.heartbeat().await.unwrap();
    host.heartbeat().await.unwrap();
    let behind = || async {
        sqlx::query_scalar::<_, Option<f64>>(
            "select extract(epoch from now() - unportable_since)::float8 \
             from machines.machines where id = $1",
        )
        .bind(id)
        .fetch_one(&pool)
        .await
        .unwrap()
    };
    assert_eq!(behind().await, None);

    host.lag(id, Some(1200));
    host.heartbeat().await.unwrap();
    let first = behind().await.unwrap();
    assert!((1199.0..1215.0).contains(&first), "{first}");
    // A lag that stays within its slack isn't written again.
    host.lag(id, Some(1210));
    host.heartbeat().await.unwrap();
    let kept: Option<time::OffsetDateTime> =
        sqlx::query_scalar("select unportable_since from machines.machines where id = $1")
            .bind(id)
            .fetch_one(&pool)
            .await
            .unwrap();
    host.lag(id, Some(1205));
    host.heartbeat().await.unwrap();
    let again: Option<time::OffsetDateTime> =
        sqlx::query_scalar("select unportable_since from machines.machines where id = $1")
            .bind(id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(kept, again);

    host.lag(id, None);
    host.heartbeat().await.unwrap();
    assert_eq!(behind().await, None, "all Portable again");
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn project_roles_decide(pool: PgPool) {
    let c = Cluster::new(pool.clone(), None).await;
    let m = c.create(json!({})).await;
    let path = format!("/v1/machines/{}", m["id"].as_str().unwrap());
    let (_, stranger) = user(&pool, "mallory").await;
    let (_, viewer) = user(&pool, "victor").await;
    sqlx::query(
        "insert into auth.project_members (project_id, user_id, role) \
         select $1, id, 'viewer' from auth.users where name = 'victor'",
    )
    .bind(c.project)
    .execute(&pool)
    .await
    .unwrap();

    assert_eq!(
        c.call(Method::GET, &path, None, None).await.0,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        c.call(Method::GET, &path, Some(stranger), None).await.0,
        StatusCode::FORBIDDEN,
        "the machine resolves, and the stranger holds nothing in its project"
    );
    assert_eq!(
        c.call(
            Method::GET,
            &format!("/v1/machines/{}", Uuid::now_v7()),
            Some(stranger),
            None
        )
        .await
        .0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        c.call(
            Method::GET,
            &format!("/v1/machines?project={}", c.project),
            Some(stranger),
            None
        )
        .await
        .0,
        StatusCode::FORBIDDEN
    );
    assert!(
        c.call(Method::GET, "/v1/machines", Some(stranger), None)
            .await
            .1
            .as_array()
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        c.call(Method::GET, &path, Some(viewer), None).await.0,
        StatusCode::OK
    );
    let create = json!({ "project": c.project });
    assert_eq!(
        c.call(Method::POST, "/v1/machines", Some(viewer), Some(create))
            .await
            .0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        c.call(Method::DELETE, &path, Some(viewer), None).await.0,
        StatusCode::FORBIDDEN
    );
    // Taking a machine from another thread is for project owners.
    let (status, _) = c
        .post(
            &format!("{path}/attach"),
            json!({ "thread": c.thread().await }),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let (status, _) = c
        .post(
            &format!("{path}/attach"),
            json!({ "thread": c.thread().await, "force": true }),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    // A thread of another project isn't one to attach to.
    let elsewhere = project(&pool, "alice", "editor").await;
    let (status, _) = c
        .post(
            &format!("{path}/attach"),
            json!({ "thread": thread_in(&c.db, elsewhere, c.alice_id).await }),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    // Hosts are cluster resources: cluster roles.
    assert_eq!(
        c.call(Method::GET, "/v1/hosts", Some(viewer), None).await.0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        c.call(Method::GET, "/v1/hosts", Some(c.alice), None)
            .await
            .0,
        StatusCode::OK
    );
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn host_agents_prove_their_node(pool: PgPool) {
    let worker_key = SecretKey::generate();
    let config = std::env::temp_dir().join(format!("anastro-node-config-{}.json", Uuid::new_v4()));
    std::fs::write(
        &config,
        json!({
            "config": "", "issued_at": 0, "signer": "", "signature": "",
            "endpoints": { "w1": worker_key.public().to_string() },
        })
        .to_string(),
    )
    .unwrap();
    let c = Cluster::new(pool, Some(config.clone())).await;
    let cp1 = cp_node(&c.db, "cp1").await;

    // A control-plane node's key is in auth.nodes; a worker's in the signed config.
    c.host("cp1", &cp1).await;
    let w1 = c.host("w1", &worker_key).await;
    let w2 = FakeHost::new("w2", SecretKey::generate(), c.agent.clone());
    assert!(
        w2.register()
            .await
            .unwrap_err()
            .to_string()
            .contains("no endpoint")
    );
    let forged = FakeHost::new("w1", SecretKey::generate(), c.agent.clone());
    assert!(
        forged
            .register()
            .await
            .unwrap_err()
            .to_string()
            .contains("403")
    );
    let stolen = FakeHost::new("w1", worker_key.clone(), c.agent.clone());
    assert!(
        stolen.register_with(w1.proof()).await.is_err(),
        "a proof is for one endpoint"
    );
    assert!(forged.heartbeat().await.is_err(), "unregistered");

    // Registered host agents are enrolled endpoints (§11.4).
    let enrolled = anastro_db::auth::identities(&c.db).await.unwrap();
    assert!(matches!(
        enrolled.get(&w1.endpoint_id().to_string()),
        Some(anastro_db::auth::Identity::Host { node, .. }) if node == "w1"
    ));
    std::fs::remove_file(config).ok();
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn a_lost_host_interrupts_its_commands_and_its_machines_move(pool: PgPool) {
    let worker_key = SecretKey::generate();
    let config = std::env::temp_dir().join(format!("anastro-node-config-{}.json", Uuid::new_v4()));
    std::fs::write(
        &config,
        json!({ "config": "", "issued_at": 0, "signer": "", "signature": "",
                "endpoints": { "w1": worker_key.public().to_string() } })
        .to_string(),
    )
    .unwrap();
    let c = Cluster::new(pool, Some(config.clone())).await;
    let cp1 = cp_node(&c.db, "cp1").await;
    let converged = c.host("cp1", &cp1).await;
    let worker = c
        .host_with(
            FakeHost::new("w1", worker_key, c.agent.clone()).with_scripts(|cmd| match cmd {
                "sleep 600" => Script::Hang {
                    stdout: "sleeping\n".into(),
                },
                cmd => Script::Exit {
                    stdout: format!("ran: {cmd}\n"),
                    stderr: String::new(),
                    code: 0,
                },
            }),
        )
        .await;

    // Two nodes now: the converged one carries controlplane:trusted-only.
    let hosts = c.get("/v1/hosts").await;
    assert_eq!(hosts[0]["taints"], json!(["controlplane:trusted-only"]));
    let plain = c.create(json!({ "name": "plain" })).await;
    let trusted = c
        .create(json!({ "name": "trusted", "tolerations": ["controlplane:trusted-only"] }))
        .await;
    c.pass().await;
    for m in [&plain, &trusted] {
        assert_eq!(c.machine(&m["id"]).await["node"], "w1", "workers first");
    }
    worker.heartbeat().await.unwrap();
    worker.heartbeat().await.unwrap();

    // A command under way when the host dies.
    let bash = format!("/v1/machines/{}/bash", trusted["id"].as_str().unwrap());
    let call = tokio::spawn({
        let (api, alice, bash) = (c.api.clone(), c.alice, bash.clone());
        async move {
            let mut req = Request::post(&bash)
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({ "cmd": "sleep 600", "idempotency_key": "t:7" }).to_string(),
                ))
                .unwrap();
            req.extensions_mut().insert(Peer(alice));
            let res = api.oneshot(req).await.unwrap();
            let bytes = res.into_body().collect().await.unwrap().to_bytes();
            serde_json::from_slice::<Value>(&bytes).unwrap()
        }
    });
    while worker.ran().is_empty() {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    worker.kill();
    let r = call.await.unwrap();
    assert_eq!(r["interrupted"], true, "{r}");
    assert_eq!(r["output"], "sleeping\n");

    // Silent past lost_after: its machines go back to the scheduler.
    sqlx::query(
        "update machines.hosts set last_heartbeat = now() - interval '2 minutes' where node = 'w1'",
    )
    .execute(&c.pool)
    .await
    .unwrap();
    let pass = c.pass().await;
    assert_eq!(pass.hosts.len(), 1);
    assert_eq!(pass.hosts[0].state, "lost");
    assert_eq!(
        pass.placed.len(),
        1,
        "only the trusted one may go to cp1: {pass:?}"
    );
    assert_eq!(c.machine(&trusted["id"]).await["node"], "cp1");
    let plain = c.machine(&plain["id"]).await;
    assert_eq!(plain["state"], "pending");
    assert!(
        plain["error"].as_str().unwrap().contains("taint"),
        "{plain}"
    );
    assert_eq!(c.events("host.lost").await, 1);
    assert_eq!(c.events("machine.host_lost").await, 2);

    // A retry gets the interrupted record; nothing runs again.
    converged.heartbeat().await.unwrap();
    converged.heartbeat().await.unwrap();
    let (_, again) = c
        .post(
            &bash,
            json!({ "cmd": "sleep 600", "idempotency_key": "t:7" }),
        )
        .await;
    assert_eq!(
        (again["interrupted"].clone(), again["replayed"].clone()),
        (json!(true), json!(true))
    );
    assert!(converged.ran().is_empty());
    assert_eq!(worker.ran().len(), 1);

    // The worker comes back: what moved isn't its any more.
    worker.revive();
    let hb = worker.heartbeat().await.unwrap();
    assert_eq!(c.events("host.recovered").await, 1);
    assert!(
        hb.desired
            .iter()
            .all(|d| d.machine_id.to_string() != trusted["id"].as_str().unwrap()),
        "never on two hosts"
    );
    std::fs::remove_file(config).ok();
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn hosts_are_judged_only_on_silence_the_scheduler_watched(pool: PgPool) {
    let c = Cluster::with_workspaces(pool).await;
    let (h1, _h2) = two_hosts(&c).await;
    let m = c.create(json!({ "tolerations": [TRUSTED] })).await;
    c.pass().await;
    h1.heartbeat().await.unwrap();
    let node = c.machine(&m["id"]).await["node"].clone();
    assert!(node.is_string(), "placed");

    // Every heartbeat minutes old at once: the scheduler's node was frozen
    // too (a VM paused while its machine slept), or it just took over.
    sqlx::query("update machines.hosts set last_heartbeat = now() - interval '10 minutes'")
        .execute(&c.pool)
        .await
        .unwrap();
    let opts = Options::default();
    let pass = |watched: u64| {
        let (db, opts) = (c.db.clone(), opts.clone());
        async move {
            anastro_scheduler::pass_watching(&db, &opts, Duration::from_secs(watched))
                .await
                .unwrap()
        }
    };
    assert!(pass(0).await.hosts.is_empty());
    assert!(pass(14).await.hosts.is_empty());
    // Watched past unreachable_after, but not lost_after: they stay put.
    let p = pass(20).await;
    assert_eq!(p.hosts.len(), 2, "{p:?}");
    assert!(p.hosts.iter().all(|h| h.state == "unreachable"));
    assert_eq!(c.machine(&m["id"]).await["node"], node);
    assert!(p.fenced.is_empty());

    // Silent while watched for longer than lost_after: lost, and moved.
    let p = pass(61).await;
    assert!(p.hosts.iter().all(|h| h.state == "lost"), "{p:?}");
    assert_eq!(c.events("host.lost").await, 2);
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn the_only_host_is_waited_for_not_lost(pool: PgPool) {
    let c = Cluster::new(pool, None).await;
    let cp1 = cp_node(&c.db, "cp1").await;
    let host = c.host("cp1", &cp1).await;
    let m = c.create(json!({ "name": "m" })).await;
    c.pass().await;
    host.heartbeat().await.unwrap();
    host.heartbeat().await.unwrap();
    assert_eq!(c.machine(&m["id"]).await["state"], "running");

    // Rebooting, past lost_after: nowhere else could take its machines.
    host.kill();
    sqlx::query("update machines.hosts set last_heartbeat = now() - interval '10 minutes'")
        .execute(&c.pool)
        .await
        .unwrap();
    let pass = c.pass().await;
    assert_eq!(pass.hosts.len(), 1);
    assert_eq!(pass.hosts[0].state, "unreachable");
    assert!(pass.hosts[0].machines.is_empty());
    c.pass().await;
    let got = c.machine(&m["id"]).await;
    assert_eq!(
        (got["node"].as_str(), got["state"].as_str()),
        (Some("cp1"), Some("running"))
    );
    assert_eq!(c.events("machine.host_lost").await, 0);

    // Back, it's still asked to run it.
    host.revive();
    let hb = host.heartbeat().await.unwrap();
    assert!(
        hb.desired
            .iter()
            .any(|d| d.machine_id.to_string() == m["id"].as_str().unwrap())
    );
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn cordons_capacity_failures_and_idle_machines(pool: PgPool) {
    let c = Cluster::new(pool, None).await;
    let cp1 = cp_node(&c.db, "cp1").await;
    let host = c
        .host_with(FakeHost::new("cp1", cp1, c.agent.clone()).with_capacity(4, 16 << 30))
        .await;

    // Cordoned: nothing lands.
    let (status, h) = c.post("/v1/hosts/cp1/cordon", json!({})).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(h["taints"], json!(["draining:NoSchedule"]));
    let a = c.create(json!({ "name": "a" })).await;
    let pass = c.pass().await;
    assert!(
        pass.waiting[0].1.contains("draining:NoSchedule"),
        "{pass:?}"
    );
    assert_eq!(c.events("machine.unschedulable").await, 1);
    c.pass().await;
    assert_eq!(c.events("machine.unschedulable").await, 1, "said once");
    c.post("/v1/hosts/cp1/uncordon", json!({})).await;
    assert_eq!(c.pass().await.placed.len(), 1);

    // Room for two 2-CPU machines on 4 CPUs.
    let b = c.create(json!({ "name": "b" })).await;
    let full = c.create(json!({ "name": "c" })).await;
    let pass = c.pass().await;
    assert_eq!(pass.placed.len(), 1);
    assert!(pass.waiting[0].1.contains("room"), "{pass:?}");
    // Spinning one down makes room; the waiting one takes it.
    c.post(
        &format!("/v1/machines/{}/spin-down", b["id"].as_str().unwrap()),
        json!({}),
    )
    .await;
    host.heartbeat().await.unwrap();
    host.heartbeat().await.unwrap();
    assert_eq!(c.machine(&b["id"]).await["state"], "stopped");
    assert_eq!(c.pass().await.placed.len(), 1);
    assert_eq!(c.machine(&full["id"]).await["state"], "starting");

    // A machine the host can't start fails, and says so.
    host.fail(Uuid::parse_str(full["id"].as_str().unwrap()).unwrap());
    host.heartbeat().await.unwrap();
    host.heartbeat().await.unwrap();
    let failed = c.machine(&full["id"]).await;
    assert_eq!(failed["state"], "failed");
    assert_eq!(failed["error"], "fake failure");

    // Idle machines spin down.
    let a_id = a["id"].as_str().unwrap();
    assert_eq!(c.machine(&a["id"]).await["state"], "running");
    sqlx::query(
        "update machines.machines set last_activity = now() - interval '1 hour', \
         running_since = now() - interval '1 hour' where id = $1::uuid",
    )
    .bind(a_id)
    .execute(&c.pool)
    .await
    .unwrap();
    let pass = c.pass().await;
    assert_eq!(pass.spun_down.len(), 1);
    assert_eq!(pass.spun_down[0].to_string(), a_id);
    assert_eq!(c.machine(&a["id"]).await["desired_state"], "stopped");
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn one_schedd_leads(pool: PgPool) {
    use anastro_db::leader::{Leadership, SCHEDD};
    let db = Db::from(pool);
    let mut first = Leadership::try_acquire(&db, SCHEDD).await.unwrap().unwrap();
    assert!(
        Leadership::try_acquire(&db, SCHEDD)
            .await
            .unwrap()
            .is_none()
    );
    assert!(first.held().await);
    first.release().await;
    assert!(
        Leadership::try_acquire(&db, SCHEDD)
            .await
            .unwrap()
            .is_some()
    );
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn the_browser_is_its_devtools_socket_through_the_host(pool: PgPool) {
    use futures::{SinkExt, StreamExt};
    use tokio_tungstenite::tungstenite::Message;

    let c = Cluster::new(pool, None).await;
    let cp1 = cp_node(&c.db, "cp1").await;
    let host = c.host("cp1", &cp1).await;
    let m = c.create(json!({ "name": "web" })).await;
    c.pass().await;
    host.heartbeat().await.unwrap();
    host.heartbeat().await.unwrap();

    let (client, server) = tokio::io::duplex(64 << 10);
    tokio::spawn(anastro_iroh_transport::serve_http(
        server,
        Peer(c.alice),
        c.api.clone(),
    ));
    let url = format!(
        "ws://anastro/v1/machines/{}/browser",
        m["id"].as_str().unwrap()
    );
    let (mut ws, _) = tokio_tungstenite::client_async(url, client).await.unwrap();
    ws.send(Message::text(r#"{"id":7,"method":"Target.getTargets"}"#))
        .await
        .unwrap();
    let Message::Text(t) = ws.next().await.unwrap().unwrap() else {
        panic!("not text")
    };
    let answer: serde_json::Value = serde_json::from_str(t.as_str()).unwrap();
    assert_eq!(
        answer,
        json!({ "id": 7, "result": { "method": "Target.getTargets", "path": "/devtools/browser/fake" } })
    );
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn a_page_is_its_own_devtools_socket_for_each_client(pool: PgPool) {
    use futures::{SinkExt, StreamExt};
    use tokio_tungstenite::tungstenite::Message;

    let c = Cluster::new(pool, None).await;
    let cp1 = cp_node(&c.db, "cp1").await;
    let host = c.host("cp1", &cp1).await;
    let m = c.create(json!({ "name": "web" })).await;
    c.pass().await;
    host.heartbeat().await.unwrap();
    host.heartbeat().await.unwrap();
    let id = m["id"].as_str().unwrap();
    let target = "0B1C2D3E4F5A6B7C8D9E0F1A2B3C4D5E";

    let open = |url: String| {
        let (client, server) = tokio::io::duplex(64 << 10);
        tokio::spawn(anastro_iroh_transport::serve_http(
            server,
            Peer(c.alice),
            c.api.clone(),
        ));
        async move { tokio_tungstenite::client_async(url, client).await }
    };
    // Two devices' DevTools on the same page at once, each its own socket.
    let url = format!("ws://anastro/v1/machines/{id}/browser/pages/{target}");
    let (mut a, _) = open(url.clone()).await.unwrap();
    let (mut b, _) = open(url).await.unwrap();
    for (n, ws) in [(1, &mut a), (2, &mut b)] {
        ws.send(Message::text(format!(
            r#"{{"id":{n},"method":"Runtime.enable"}}"#
        )))
        .await
        .unwrap();
        let Message::Text(t) = ws.next().await.unwrap().unwrap() else {
            panic!("not text")
        };
        let answer: serde_json::Value = serde_json::from_str(t.as_str()).unwrap();
        assert_eq!(
            answer,
            json!({ "id": n, "result": { "method": "Runtime.enable", "path": format!("/devtools/page/{target}") } })
        );
    }

    // Nothing but a target ID reaches the browser's path.
    let bad = format!("ws://anastro/v1/machines/{id}/browser/pages/..%2F..%2Fbrowser%2Ffake");
    assert!(open(bad).await.is_err());
}

async fn open_browser_socket(
    c: &Cluster,
    machine: &str,
    peer: EndpointId,
    authorization: Option<&str>,
) -> tokio_tungstenite::WebSocketStream<tokio::io::DuplexStream> {
    use tokio_tungstenite::tungstenite::client::IntoClientRequest;

    let (client, server) = tokio::io::duplex(64 << 10);
    tokio::spawn(anastro_iroh_transport::serve_http(
        server,
        Peer(peer),
        c.api.clone(),
    ));
    let mut req = format!("ws://anastro/v1/machines/{machine}/browser")
        .into_client_request()
        .unwrap();
    if let Some(authorization) = authorization {
        req.headers_mut().insert(
            axum::http::header::AUTHORIZATION,
            authorization.parse().unwrap(),
        );
    }
    tokio_tungstenite::client_async(req, client)
        .await
        .unwrap()
        .0
}

async fn browser_command_works(
    ws: &mut tokio_tungstenite::WebSocketStream<tokio::io::DuplexStream>,
    id: u64,
) {
    use futures::{SinkExt, StreamExt};
    use tokio_tungstenite::tungstenite::Message;

    ws.send(Message::text(format!(
        r#"{{"id":{id},"method":"Target.getTargets"}}"#
    )))
    .await
    .unwrap();
    let Message::Text(text) = ws.next().await.unwrap().unwrap() else {
        panic!("the authorized browser command got no response")
    };
    assert_eq!(
        serde_json::from_str::<Value>(text.as_str()).unwrap(),
        json!({ "id": id, "result": { "method": "Target.getTargets", "path": "/devtools/browser/fake" } })
    );
}

async fn browser_command_is_revoked(
    ws: &mut tokio_tungstenite::WebSocketStream<tokio::io::DuplexStream>,
) {
    use futures::{SinkExt, StreamExt};
    use tokio_tungstenite::tungstenite::Message;

    if ws
        .send(Message::text(r#"{"id":999,"method":"Target.getTargets"}"#))
        .await
        .is_err()
    {
        return;
    }
    let closed = tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            match ws.next().await {
                Some(Ok(Message::Close(frame))) => return frame,
                Some(Ok(Message::Ping(_) | Message::Pong(_))) => {}
                Some(Ok(Message::Text(text))) => {
                    panic!("a revoked browser command reached Chromium: {text}")
                }
                Some(Ok(other)) => panic!("unexpected browser message after revocation: {other:?}"),
                Some(Err(_)) | None => return None,
            }
        }
    })
    .await
    .expect("the stale browser socket should close");
    if let Some(frame) = closed {
        assert_eq!(u16::from(frame.code), 1008);
    }
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn browser_sockets_follow_thread_attachment_and_reassignment(pool: PgPool) {
    let c = Cluster::new(pool.clone(), None).await;
    let cp1 = cp_node(&c.db, "cp1").await;
    let host = c.host("cp1", &cp1).await;
    let first = c.thread().await;
    let second = c.thread().await;
    let m = c
        .create(json!({ "name": "thread-browser", "thread": first }))
        .await;
    c.pass().await;
    host.heartbeat().await.unwrap();
    host.heartbeat().await.unwrap();
    let machine = m["id"].as_str().unwrap();

    let (token, _) = anastro_db::threads::mint_token(&c.db, first)
        .await
        .unwrap()
        .unwrap();
    let auth = format!("Bearer {token}");
    let mut stale = open_browser_socket(&c, machine, c.alice, Some(&auth)).await;
    browser_command_works(&mut stale, 1).await;

    anastro_db::machines::detach(&c.db, machine.parse().unwrap(), "test")
        .await
        .unwrap();
    browser_command_is_revoked(&mut stale).await;

    anastro_db::machines::attach(&c.db, machine.parse().unwrap(), second, false, "test")
        .await
        .unwrap();
    let (token, _) = anastro_db::threads::mint_token(&c.db, second)
        .await
        .unwrap()
        .unwrap();
    let auth = format!("Bearer {token}");
    let mut reassigned = open_browser_socket(&c, machine, c.alice, Some(&auth)).await;
    browser_command_works(&mut reassigned, 2).await;

    let (bob, _bob_key) = user(&pool, "bob").await;
    sqlx::query(
        "insert into auth.project_members (project_id, user_id, role) values ($1, $2, 'editor')",
    )
    .bind(c.project)
    .bind(bob)
    .execute(&pool)
    .await
    .unwrap();
    anastro_db::threads::take_over(&c.db, second, bob)
        .await
        .unwrap();
    browser_command_is_revoked(&mut reassigned).await;

    let (token, _) = anastro_db::threads::mint_token(&c.db, second)
        .await
        .unwrap()
        .unwrap();
    let auth = format!("Bearer {token}");
    let mut current = open_browser_socket(&c, machine, c.alice, Some(&auth)).await;
    browser_command_works(&mut current, 3).await;
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn browser_sockets_follow_project_role_generation_and_deletion(pool: PgPool) {
    let c = Cluster::new(pool.clone(), None).await;
    let cp1 = cp_node(&c.db, "cp1").await;
    let host = c.host("cp1", &cp1).await;
    let m = c.create(json!({ "name": "bound-browser" })).await;
    c.pass().await;
    host.heartbeat().await.unwrap();
    host.heartbeat().await.unwrap();
    let machine = m["id"].as_str().unwrap();

    let mut stale = open_browser_socket(&c, machine, c.alice, None).await;
    browser_command_works(&mut stale, 1).await;
    sqlx::query(
        "update auth.project_members set role = 'viewer' where project_id = $1 and user_id = $2",
    )
    .bind(c.project)
    .bind(c.alice_id)
    .execute(&pool)
    .await
    .unwrap();
    browser_command_is_revoked(&mut stale).await;

    let (bob, bob_key) = user(&pool, "bob").await;
    sqlx::query(
        "insert into auth.project_members (project_id, user_id, role) values ($1, $2, 'editor')",
    )
    .bind(c.project)
    .bind(bob)
    .execute(&pool)
    .await
    .unwrap();
    let mut current = open_browser_socket(&c, machine, bob_key, None).await;
    browser_command_works(&mut current, 2).await;

    sqlx::query("update machines.machines set generation = generation + 1 where id = $1")
        .bind(machine.parse::<Uuid>().unwrap())
        .execute(&pool)
        .await
        .unwrap();
    browser_command_is_revoked(&mut current).await;
    let mut current = open_browser_socket(&c, machine, bob_key, None).await;
    browser_command_works(&mut current, 3).await;

    let other_project = project(&pool, "bob", "editor").await;
    sqlx::query("update machines.machines set project_id = $2 where id = $1")
        .bind(machine.parse::<Uuid>().unwrap())
        .bind(other_project)
        .execute(&pool)
        .await
        .unwrap();
    browser_command_is_revoked(&mut current).await;
    let mut moved = open_browser_socket(&c, machine, bob_key, None).await;
    browser_command_works(&mut moved, 4).await;

    sqlx::query("update machines.machines set owner_id = $2 where id = $1")
        .bind(machine.parse::<Uuid>().unwrap())
        .bind(bob)
        .execute(&pool)
        .await
        .unwrap();
    browser_command_is_revoked(&mut moved).await;
    let mut reassigned = open_browser_socket(&c, machine, bob_key, None).await;
    browser_command_works(&mut reassigned, 5).await;

    anastro_db::machines::request(
        &c.db,
        machine.parse().unwrap(),
        anastro_db::machines::Request::Destroy,
        "test",
    )
    .await
    .unwrap();
    browser_command_is_revoked(&mut reassigned).await;
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn browser_sockets_follow_device_enrollment(pool: PgPool) {
    let c = Cluster::new(pool.clone(), None).await;
    let cp1 = cp_node(&c.db, "cp1").await;
    let host = c.host("cp1", &cp1).await;
    let m = c.create(json!({ "name": "enrolled-browser" })).await;
    c.pass().await;
    host.heartbeat().await.unwrap();
    host.heartbeat().await.unwrap();
    let machine = m["id"].as_str().unwrap();

    let mut enrolled = open_browser_socket(&c, machine, c.alice, None).await;
    browser_command_works(&mut enrolled, 1).await;
    sqlx::query("update auth.devices set revoked_at = now() where endpoint_id = $1")
        .bind(c.alice.to_string())
        .execute(&pool)
        .await
        .unwrap();
    browser_command_is_revoked(&mut enrolled).await;

    let (bob, bob_key) = user(&pool, "bob").await;
    sqlx::query(
        "insert into auth.project_members (project_id, user_id, role) values ($1, $2, 'editor')",
    )
    .bind(c.project)
    .bind(bob)
    .execute(&pool)
    .await
    .unwrap();
    let mut replacement = open_browser_socket(&c, machine, bob_key, None).await;
    browser_command_works(&mut replacement, 2).await;
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn terminals_reach_the_machine_through_its_host(pool: PgPool) {
    use futures::{SinkExt, StreamExt};
    use tokio_tungstenite::tungstenite::Message;

    let c = Cluster::new(pool, None).await;
    let cp1 = cp_node(&c.db, "cp1").await;
    let host = c.host("cp1", &cp1).await;
    let m = c.create(json!({ "name": "term" })).await;
    c.pass().await;
    host.heartbeat().await.unwrap();
    host.heartbeat().await.unwrap();

    // Over a stream as iroh carries it, so the WebSocket can upgrade.
    let (client, server) = tokio::io::duplex(64 << 10);
    tokio::spawn(anastro_iroh_transport::serve_http(
        server,
        Peer(c.alice),
        c.api.clone(),
    ));
    let url = format!(
        "ws://anastro/v1/machines/{}/terminal?rows=24&cols=80",
        m["id"].as_str().unwrap()
    );
    let (mut ws, _) = tokio_tungstenite::client_async(url, client).await.unwrap();
    ws.send(Message::Binary(b"echo hi\n".to_vec().into()))
        .await
        .unwrap();
    let mut got = Vec::new();
    while got.len() < 8 {
        match ws.next().await.unwrap().unwrap() {
            Message::Binary(b) => got.extend_from_slice(&b),
            other => panic!("unexpected {other:?}"),
        }
    }
    assert_eq!(got, b"ECHO HI\n");
    ws.send(Message::Text(
        r#"{"type":"resize","rows":40,"cols":120}"#.into(),
    ))
    .await
    .unwrap();
    let mut got = Vec::new();
    while got.len() < 11 {
        if let Message::Binary(b) = ws.next().await.unwrap().unwrap() {
            got.extend_from_slice(&b);
        }
    }
    assert_eq!(got, b"\x1b[8;40;120T", "resizes go to the PTY in band");

    // The shell exiting closes the socket, saying so.
    ws.send(Message::Binary(b"exit\n".to_vec().into()))
        .await
        .unwrap();
    loop {
        match ws.next().await.unwrap().unwrap() {
            Message::Close(Some(frame)) => {
                assert_eq!(u16::from(frame.code), 1000);
                assert_eq!(frame.reason.as_str(), "exited");
                break;
            }
            Message::Binary(_) => {}
            other => panic!("unexpected {other:?}"),
        }
    }
}

async fn open_terminal_socket(
    c: &Cluster,
    machine: &str,
    peer: EndpointId,
) -> tokio_tungstenite::WebSocketStream<tokio::io::DuplexStream> {
    let (client, server) = tokio::io::duplex(64 << 10);
    tokio::spawn(anastro_iroh_transport::serve_http(
        server,
        Peer(peer),
        c.api.clone(),
    ));
    let url = format!("ws://anastro/v1/machines/{machine}/terminal?rows=24&cols=80");
    tokio_tungstenite::client_async(url, client)
        .await
        .unwrap()
        .0
}

async fn terminal_input_is_revoked(
    ws: &mut tokio_tungstenite::WebSocketStream<tokio::io::DuplexStream>,
) {
    use futures::{SinkExt, StreamExt};
    use tokio_tungstenite::tungstenite::Message;

    let _ = ws
        .send(Message::Binary(b"echo forbidden\n".to_vec().into()))
        .await;
    let ended = tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            match ws.next().await {
                Some(Ok(Message::Close(frame))) => return frame,
                Some(Ok(Message::Ping(_) | Message::Pong(_))) => {}
                Some(Ok(Message::Binary(bytes))) => {
                    panic!("revoked terminal input reached the guest: {bytes:?}")
                }
                Some(Ok(other)) => panic!("unexpected terminal frame after revocation: {other:?}"),
                Some(Err(_)) | None => return None,
            }
        }
    })
    .await
    .expect("revoked terminal socket should close");
    if let Some(frame) = ended {
        assert_eq!(u16::from(frame.code), 1008);
    }
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn terminals_recheck_each_input_and_close_while_idle(pool: PgPool) {
    let c = Cluster::new(pool.clone(), None).await;
    let cp1 = cp_node(&c.db, "cp1").await;
    let host = c.host("cp1", &cp1).await;
    let m = c.create(json!({ "name": "guarded-term" })).await;
    c.pass().await;
    host.heartbeat().await.unwrap();
    host.heartbeat().await.unwrap();
    let machine = m["id"].as_str().unwrap();

    let mut downgraded = open_terminal_socket(&c, machine, c.alice).await;
    sqlx::query(
        "update auth.project_members set role = 'viewer' where project_id = $1 and user_id = $2",
    )
    .bind(c.project)
    .bind(c.alice_id)
    .execute(&pool)
    .await
    .unwrap();
    terminal_input_is_revoked(&mut downgraded).await;

    // A different authorized account taking over the same device key cannot
    // reauthorize the socket that opened as Alice.
    sqlx::query(
        "update auth.project_members set role = 'editor' where project_id = $1 and user_id = $2",
    )
    .bind(c.project)
    .bind(c.alice_id)
    .execute(&pool)
    .await
    .unwrap();
    let mut replaced = open_terminal_socket(&c, machine, c.alice).await;
    let (bob, _) = user(&pool, "terminal-bob").await;
    sqlx::query(
        "insert into auth.project_members (project_id, user_id, role) values ($1, $2, 'editor')",
    )
    .bind(c.project)
    .bind(bob)
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query("update auth.devices set user_id = $2 where endpoint_id = $1")
        .bind(c.alice.to_string())
        .bind(bob)
        .execute(&pool)
        .await
        .unwrap();
    terminal_input_is_revoked(&mut replaced).await;

    let (idle_user, idle_key) = user(&pool, "terminal-idle").await;
    sqlx::query(
        "insert into auth.project_members (project_id, user_id, role) values ($1, $2, 'editor')",
    )
    .bind(c.project)
    .bind(idle_user)
    .execute(&pool)
    .await
    .unwrap();
    let mut idle = open_terminal_socket(&c, machine, idle_key).await;
    sqlx::query("update auth.devices set revoked_at = now() where endpoint_id = $1")
        .bind(idle_key.to_string())
        .execute(&pool)
        .await
        .unwrap();
    terminal_input_is_revoked(&mut idle).await;
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn converged_nodes_take_any_machine_while_there_are_no_workers(pool: PgPool) {
    let c = Cluster::new(pool, None).await;
    let _hosts = two_hosts(&c).await;
    let hosts = c.get("/v1/hosts").await;
    for h in hosts.as_array().unwrap() {
        assert_eq!(h["taints"], json!([]), "no dedicated workers: {h}");
    }
    let plain = c.create(json!({ "name": "plain" })).await;
    c.pass().await;
    let placed = c.machine(&plain["id"]).await;
    assert!(
        placed["node"] == "cp1" || placed["node"] == "cp2",
        "{placed}"
    );
}

/// Two control-plane nodes, each a host with a fake `dwfsd` on the catalog.
/// Machines tolerate `controlplane:trusted-only` to land on either.
async fn two_hosts(c: &Cluster) -> (FakeHost, FakeHost) {
    two_hosts_with(c, FakeGuests::default()).await
}

/// Sharing `guests`: a machine's commands and terminals go with it from
/// one to the other.
async fn two_hosts_with(c: &Cluster, guests: FakeGuests) -> (FakeHost, FakeHost) {
    let mut hosts = Vec::new();
    for node in ["cp1", "cp2"] {
        let key = cp_node(&c.db, node).await;
        let host = c
            .host_with(
                FakeHost::new(node, key, c.agent.clone())
                    .with_dwfs(c.db.clone())
                    .with_guests(guests.clone())
                    .with_scripts(|cmd| match cmd {
                        "sleep 600" => Script::Hang {
                            stdout: "sleeping\n".into(),
                        },
                        "stubborn" => Script::IgnoreSigint {
                            stdout: "ignoring\n".into(),
                        },
                        cmd => Script::Exit {
                            stdout: format!("ran: {cmd}\n"),
                            stderr: String::new(),
                            code: 0,
                        },
                    }),
            )
            .await;
        hosts.push(host);
    }
    let h2 = hosts.pop().unwrap();
    (hosts.pop().unwrap(), h2)
}

const TRUSTED: &str = "controlplane:trusted-only";

fn id_of(v: &Value) -> Uuid {
    v.as_str().unwrap().parse().unwrap()
}

impl Cluster {
    async fn grants(&self, workspace: &Value) -> Vec<String> {
        sqlx::query_scalar(
            "select runner from dwfs.grants where workspace_id = $1 and mode = 'rw' \
             and revoked_at is null order by runner",
        )
        .bind(id_of(workspace))
        .fetch_all(&self.pool)
        .await
        .unwrap()
    }

    async fn bash_with(&self, id: &Value, body: Value, headers: &[(&str, &str)]) -> Value {
        let mut all = vec![("content-type", "application/json")];
        all.extend_from_slice(headers);
        let (status, _, bytes) = self
            .send(
                Method::POST,
                &format!("/v1/machines/{}/bash", id.as_str().unwrap()),
                Some(self.alice),
                Some(body),
                &all,
            )
            .await;
        let r: Value = serde_json::from_slice(&bytes).unwrap_or_default();
        assert_eq!(status, StatusCode::OK, "{r}");
        r
    }
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn workspaces_follow_their_machines(pool: PgPool) {
    let c = Cluster::with_workspaces(pool).await;
    let (h1, h2) = two_hosts(&c).await;

    let m = c
        .create(json!({ "name": "ws", "tolerations": [TRUSTED] }))
        .await;
    let id = m["id"].clone();
    let path = format!("/v1/machines/{}", id.as_str().unwrap());
    assert!(m["workspace"].is_string() && m["branch"].is_string(), "{m}");
    assert_eq!(m["head"], Value::Null);
    let first_branch = m["branch"].clone();

    // Placed: the host may lease the workspace, and mounts it before it runs.
    c.pass().await;
    assert_eq!(c.machine(&id).await["node"], "cp1");
    assert_eq!(
        c.grants(&m["workspace"]).await,
        [h1.endpoint_id().to_string()]
    );
    let hb = h1.heartbeat().await.unwrap();
    let ws = hb.desired[0].spec.workspace.clone().expect("a workspace");
    assert_eq!(ws.branch, id_of(&first_branch));
    h1.heartbeat().await.unwrap();
    assert_eq!(c.machine(&id).await["state"], "running");
    assert!(h1.mount(id_of(&id)).is_some());

    // A committing call returns the snapshots around it; one that doesn't
    // commit leaves its changes for the next checkpoint.
    let r = c.bash_with(&id, json!({ "cmd": "touch a" }), &[]).await;
    assert_eq!(r["fs_before"], Value::Null);
    let x = r["fs_after"].as_str().unwrap().to_owned();
    assert_eq!(c.machine(&id).await["head"], x.as_str());
    let r = c
        .bash_with(&id, json!({ "cmd": "touch b", "commit": false }), &[])
        .await;
    assert_eq!(
        (&r["fs_before"], &r["fs_after"]),
        (&Value::Null, &Value::Null)
    );
    let (status, cp) = c.post(&format!("{path}/checkpoint"), json!({})).await;
    assert_eq!(status, StatusCode::OK, "{cp}");
    assert_eq!(cp["fs_before"], x.as_str());
    let y = cp["fs_id"].as_str().unwrap().to_owned();
    assert_ne!(x, y);
    let (_, again) = c.post(&format!("{path}/checkpoint"), json!({})).await;
    assert_eq!(
        (again["fs_id"].as_str(), again["fs_before"].as_str()),
        (Some(y.as_str()), Some(y.as_str())),
        "nothing changed"
    );

    // The sidecar's idempotency key replays the recorded result, snapshots
    // and all, without running anything.
    let key = [("idempotency-key", "t/5")];
    let r = c.bash_with(&id, json!({ "cmd": "touch c" }), &key).await;
    let z = r["fs_after"].as_str().unwrap().to_owned();
    let ran = h1.ran().len();
    let again = c.bash_with(&id, json!({ "cmd": "touch c" }), &key).await;
    assert_eq!(again["replayed"], true);
    assert_eq!(
        (again["fs_before"].as_str(), again["fs_after"].as_str()),
        (Some(y.as_str()), Some(z.as_str()))
    );
    assert_eq!(h1.ran().len(), ran);

    let history = c.get(&format!("{path}/history")).await;
    let ids: Vec<&str> = history
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["fs_id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, [z.as_str(), y.as_str(), x.as_str()]);
    assert_eq!(history[0]["head"], true);
    assert_eq!(history[0]["state"], "portable");

    // A restore remounts an earlier snapshot on a new branch; the old one
    // stays in the history.
    let (status, r) = c
        .post(&format!("{path}/restore"), json!({ "fs_id": x }))
        .await;
    assert_eq!(status, StatusCode::OK, "{r}");
    assert_ne!(r["branch"], first_branch);
    assert_eq!(r["head"], x.as_str());
    // It restarts to remount: starting until its host says it runs again,
    // so a bash call meanwhile waits rather than reaching the old VM.
    assert_eq!(r["state"], "starting");
    let hb = h1.heartbeat().await.unwrap();
    assert_eq!(
        hb.desired[0].spec.workspace.as_ref().unwrap().branch,
        id_of(&r["branch"])
    );
    assert_eq!(
        h1.mount(id_of(&id)).unwrap().head.as_deref(),
        Some(x.as_str())
    );
    assert_eq!(c.machine(&id).await["state"], "starting");
    h1.heartbeat().await.unwrap();
    assert_eq!(c.machine(&id).await["state"], "running");
    let r = c.bash_with(&id, json!({ "cmd": "touch d" }), &[]).await;
    assert_eq!(r["fs_before"], x.as_str());
    assert_eq!(
        c.get(&format!("{path}/history"))
            .await
            .as_array()
            .unwrap()
            .len(),
        4
    );
    let (status, _) = c
        .post(
            &format!("{path}/restore"),
            json!({ "fs_id": "0".repeat(64) }),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "not this machine's");

    // A new machine can start from a snapshot: its own workspace, the files
    // of the one it forked.
    let fork = c
        .create(json!({ "name": "fork", "from": y, "tolerations": [TRUSTED] }))
        .await;
    assert_ne!(fork["workspace"], m["workspace"]);
    assert_eq!(fork["head"], y.as_str());
    let (status, _) = c
        .post(
            "/v1/machines",
            json!({ "project": c.project, "from": "f".repeat(64) }),
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // Spin-down checkpoints first; stopped, it holds no lease, and it
    // resumes on another host from its head.
    c.bash_with(&id, json!({ "cmd": "touch e", "commit": false }), &[])
        .await;
    let checkpoints = h1.checkpoints().len();
    let (status, _) = c.post(&format!("{path}/spin-down"), json!({})).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(h1.checkpoints().len(), checkpoints + 1);
    let head = c.machine(&id).await["head"].as_str().unwrap().to_owned();
    h1.heartbeat().await.unwrap();
    h1.heartbeat().await.unwrap();
    assert_eq!(c.machine(&id).await["state"], "stopped");
    assert!(h1.mount(id_of(&id)).is_none());
    let (status, _) = c.post(&format!("{path}/checkpoint"), json!({})).await;
    assert_eq!(
        status,
        StatusCode::OK,
        "a stopped machine's head is its checkpoint"
    );
    c.post("/v1/hosts/cp1/cordon", json!({})).await;
    c.post(&format!("{path}/resume"), json!({})).await;
    let pass = c.pass().await;
    assert_eq!(c.machine(&id).await["node"], "cp2", "{pass:?}");
    assert_eq!(
        c.grants(&m["workspace"]).await,
        [h2.endpoint_id().to_string()],
        "the old host's grant goes"
    );
    h2.heartbeat().await.unwrap();
    assert_eq!(
        h2.mount(id_of(&id)).unwrap().head.as_deref(),
        Some(head.as_str())
    );
    assert!(
        h1.heartbeat()
            .await
            .unwrap()
            .desired
            .iter()
            .all(|d| d.machine_id != id_of(&id))
    );

    // Destroyed: a last checkpoint, then its branches stop being roots.
    h2.heartbeat().await.unwrap();
    let (status, _) = c.call(Method::DELETE, &path, Some(c.alice), None).await;
    assert_eq!(status, StatusCode::OK);
    h2.heartbeat().await.unwrap();
    h2.heartbeat().await.unwrap();
    assert_eq!(c.machine(&id).await["state"], "destroyed");
    let pass = c.pass().await;
    assert_eq!(pass.retired.len(), 2, "both branches: {pass:?}");
    let (live,): (i64,) = sqlx::query_as(
        "select count(*) from dwfs.branches where workspace_id = $1 and retired_at is null",
    )
    .bind(id_of(&m["workspace"]))
    .fetch_one(&c.pool)
    .await
    .unwrap();
    assert_eq!(live, 0);
    assert_eq!(c.events("machine.restored").await, 1);
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn a_machine_moved_off_a_lost_host_resumes_from_its_last_snapshot(pool: PgPool) {
    let c = Cluster::with_workspaces(pool).await;
    let (h1, h2) = two_hosts(&c).await;
    let m = c.create(json!({ "tolerations": [TRUSTED] })).await;
    let id = m["id"].clone();
    c.pass().await;
    h1.heartbeat().await.unwrap();
    h1.heartbeat().await.unwrap();
    let x = c.bash_with(&id, json!({ "cmd": "touch a" }), &[]).await["fs_after"]
        .as_str()
        .unwrap()
        .to_owned();
    c.bash_with(&id, json!({ "cmd": "touch b", "commit": false }), &[])
        .await;
    let mut stale = h1.mount(id_of(&id)).unwrap();

    // cp1 goes silent; its dwfsd's lease would still hold the branch.
    h1.kill();
    sqlx::query(
        "update machines.hosts set last_heartbeat = now() - interval '2 minutes' where node = 'cp1'",
    )
    .execute(&c.pool)
    .await
    .unwrap();
    let pass = c.pass().await;
    assert_eq!(pass.hosts[0].state, "lost");
    assert_eq!(pass.fenced, [id_of(&m["branch"])], "{pass:?}");
    assert_eq!(c.machine(&id).await["node"], "cp2");
    h2.heartbeat().await.unwrap();
    assert_eq!(
        h2.mount(id_of(&id)).unwrap().head.as_deref(),
        Some(x.as_str()),
        "the last committed snapshot"
    );
    h2.heartbeat().await.unwrap();
    assert_eq!(c.machine(&id).await["state"], "running");

    // The old writer is fenced: what it hadn't committed can't land.
    let old = anastro_fakehost::dwfsd::Dwfsd {
        db: c.db.clone(),
        runner: h1.endpoint_id().to_string(),
        store: std::sync::Arc::new(dwfs_control::store::MemoryStore::new()),
    };
    let fenced = old.checkpoint(&mut stale, None, 999).await.unwrap();
    assert!(fenced.is_err(), "{fenced:?}");
    let r = c.bash_with(&id, json!({ "cmd": "touch c" }), &[]).await;
    assert_eq!(r["fs_before"], x.as_str());
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn machines_move_gracefully_and_drains_move_them_all(pool: PgPool) {
    let c = Cluster::with_workspaces(pool).await;
    let (h1, h2) = two_hosts(&c).await;
    let m = c
        .create(json!({ "name": "mover", "tolerations": [TRUSTED] }))
        .await;
    let id = m["id"].clone();
    let path = format!("/v1/machines/{}", id.as_str().unwrap());
    c.pass().await;
    assert_eq!(c.machine(&id).await["node"], "cp1");
    h1.heartbeat().await.unwrap();
    h1.heartbeat().await.unwrap();
    c.bash_with(&id, json!({ "cmd": "touch a", "commit": false }), &[])
        .await;
    let epoch = h1.mount(id_of(&id)).unwrap().epoch;

    // A target that can't take it: it keeps running where it is, and says why.
    c.post("/v1/hosts/cp2/cordon", json!({})).await;
    let (status, r) = c
        .post(
            &format!("{path}/move"),
            json!({ "selector": "cp2", "graceful": true }),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{r}");
    assert_eq!(
        r["moving"],
        json!({
            "from": "cp1", "to": "cp2", "waiting": null,
            "live": false, "attempting": false, "failures": 0, "allow_stop": false,
        })
    );
    let pass = c.pass().await;
    assert!(pass.moving.is_empty(), "{pass:?}");
    let waiting = c.machine(&id).await;
    assert_eq!(waiting["state"], "running");
    assert!(
        waiting["moving"]["waiting"]
            .as_str()
            .unwrap()
            .contains("draining:NoSchedule"),
        "{waiting}"
    );
    let (status, _) = c
        .post(&format!("{path}/move"), json!({ "selector": "cp1" }))
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "it's there already");
    let (status, _) = c
        .post(&format!("{path}/move"), json!({ "selector": "macos" }))
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    // Room: the handover. Its host stops it, checkpointing what the guest
    // wrote, and lets the lease go; only then does it go to cp2.
    c.post("/v1/hosts/cp2/uncordon", json!({})).await;
    let pass = c.pass().await;
    assert_eq!(
        pass.moving,
        [(id_of(&id), h2.host_id().unwrap())],
        "{pass:?}"
    );
    assert_eq!(c.machine(&id).await["state"], "pending");
    let pass = c.pass().await;
    assert!(pass.placed.is_empty(), "cp1 still holds the branch");
    assert!(
        c.machine(&id).await["moving"]["waiting"]
            .as_str()
            .unwrap()
            .contains("waiting for cp1 to hand over its workspace")
    );
    let hosts = c.get("/v1/hosts").await;
    assert_eq!(
        hosts[1]["allocated"]["cpus"], 2,
        "cp2 holds its room meanwhile: {hosts}"
    );
    assert_eq!(c.machine(&id).await["head"], Value::Null);
    h1.heartbeat().await.unwrap();
    assert!(h1.mount(id_of(&id)).is_none());
    let head = c.machine(&id).await["head"]
        .as_str()
        .expect("the guest's writes, checkpointed on the way out")
        .to_owned();
    let pass = c.pass().await;
    assert_eq!(
        pass.placed,
        [(id_of(&id), h2.host_id().unwrap())],
        "{pass:?}"
    );
    let moved = c.machine(&id).await;
    assert_eq!(
        (&moved["node"], &moved["state"], &moved["moving"]),
        (&json!("cp2"), &json!("starting"), &Value::Null)
    );
    assert_eq!(c.events("machine.moved").await, 1);
    assert_eq!(
        c.grants(&m["workspace"]).await,
        [h2.endpoint_id().to_string()]
    );
    h2.heartbeat().await.unwrap();
    let mount = h2.mount(id_of(&id)).unwrap();
    assert_eq!(mount.head.as_deref(), Some(head.as_str()), "from the head");
    assert!(
        mount.epoch > epoch,
        "a new epoch: {} > {epoch}",
        mount.epoch
    );
    h2.heartbeat().await.unwrap();
    assert_eq!(c.machine(&id).await["state"], "running");
    assert!(
        h1.heartbeat()
            .await
            .unwrap()
            .desired
            .iter()
            .all(|d| d.machine_id != id_of(&id)),
        "cp1 no longer has it"
    );

    // A machine without a workspace can't move; a drain moves the rest,
    // and reports the one it can't.
    let plain = c
        .create(json!({ "name": "plain", "tolerations": [TRUSTED] }))
        .await;
    // As if made with the filesystem off.
    sqlx::query("update machines.machines set workspace_id = null, branch_id = null where id = $1")
        .bind(id_of(&plain["id"]))
        .execute(&c.pool)
        .await
        .unwrap();
    c.post("/v1/hosts/cp1/cordon", json!({})).await;
    c.pass().await;
    c.post("/v1/hosts/cp1/uncordon", json!({})).await;
    assert_eq!(c.machine(&plain["id"]).await["node"], "cp2");
    h2.heartbeat().await.unwrap();
    let (status, r) = c
        .post(
            &format!("/v1/machines/{}/move", plain["id"].as_str().unwrap()),
            json!({}),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{r}");
    let (status, d) = c
        .post("/v1/hosts/cp2/drain", json!({ "graceful": true }))
        .await;
    assert_eq!(status, StatusCode::OK, "{d}");
    assert_eq!(d["host"]["cordoned"], true);
    assert_eq!(d["moving"].as_array().unwrap().len(), 1, "{d}");
    assert_eq!(d["moving"][0]["moving"]["from"], "cp2");
    assert_eq!(d["unmovable"][0]["name"], "plain", "{d}");
    c.pass().await;
    h2.heartbeat().await.unwrap();
    c.pass().await;
    assert_eq!(c.machine(&id).await["node"], "cp1");
    h1.heartbeat().await.unwrap();
    h1.heartbeat().await.unwrap();
    assert_eq!(c.machine(&id).await["state"], "running");
    let (_, d) = c
        .post("/v1/hosts/cp2/drain", json!({ "graceful": true }))
        .await;
    assert_eq!(d["moving"], json!([]), "{d}");
    assert_eq!(d["unmovable"].as_array().unwrap().len(), 1);
    assert_eq!(c.events("machine.moved").await, 2);
}
#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn machines_live_move_and_fall_back_only_when_allowed(pool: PgPool) {
    let c = Cluster::with_workspaces(pool).await;
    let (h1, h2) = two_hosts(&c).await;
    let m = c
        .create(json!({ "name": "live", "tolerations": [TRUSTED] }))
        .await;
    let id = m["id"].clone();
    let mid = id_of(&id);
    let path = format!("/v1/machines/{}", id.as_str().unwrap());
    c.pass().await;
    h1.heartbeat().await.unwrap();
    h1.heartbeat().await.unwrap();
    let before = c.machine(&id).await;
    assert_eq!(
        (&before["node"], &before["state"]),
        (&json!("cp1"), &json!("running"))
    );
    let epoch = h1.mount(mid).unwrap().epoch;

    // Live by default: it keeps running on cp1 while both hosts move it.
    let (status, r) = c.post(&format!("{path}/move"), json!({})).await;
    assert_eq!(status, StatusCode::OK, "{r}");
    assert_eq!(r["moving"]["live"], true);
    let pass = c.pass().await;
    assert_eq!(pass.moving, [(mid, h2.host_id().unwrap())], "{pass:?}");
    let moving = c.machine(&id).await;
    assert_eq!(
        (
            &moving["node"],
            &moving["state"],
            &moving["moving"]["to"],
            &moving["moving"]["attempting"]
        ),
        (
            &json!("cp1"),
            &json!("running"),
            &json!("cp2"),
            &json!(true)
        )
    );
    let mut grants = vec![h1.endpoint_id().to_string(), h2.endpoint_id().to_string()];
    grants.sort();
    assert_eq!(
        c.grants(&m["workspace"]).await,
        grants,
        "the target may lease it"
    );
    let hosts = c.get("/v1/hosts").await;
    assert_eq!(
        hosts[1]["allocated"]["cpus"], 2,
        "cp2 holds its room: {hosts}"
    );
    let resp = h1.heartbeat().await.unwrap();
    let out = resp
        .desired
        .iter()
        .find(|d| d.machine_id == mid)
        .and_then(|d| d.migrate.clone())
        .expect("the source is told to send it");
    assert_eq!(out.to, h2.endpoint_id().to_string());
    assert_eq!(out.max_pause_ms, 1000);
    let resp = h2.heartbeat().await.unwrap();
    let incoming = resp
        .desired
        .iter()
        .find(|d| d.machine_id == mid)
        .and_then(|d| d.incoming.clone())
        .expect("the target expects it");
    assert_eq!(
        (incoming.attempt, incoming.from.as_str()),
        (out.attempt, h1.endpoint_id().to_string().as_str())
    );

    // It fails: cancelled, still running on cp1, and tried once more.
    h1.fail_live_move(mid, "boom").unwrap();
    h1.heartbeat().await.unwrap();
    let failed = c.machine(&id).await;
    assert_eq!(
        (
            &failed["node"],
            &failed["state"],
            &failed["moving"]["failures"],
            &failed["moving"]["attempting"]
        ),
        (&json!("cp1"), &json!("running"), &json!(1), &json!(false)),
        "{failed}"
    );
    assert_eq!(c.events("machine.move_failed").await, 1);
    h1.heartbeat().await.unwrap();
    assert_eq!(
        c.events("machine.move_failed").await,
        1,
        "an attempt fails once"
    );
    let pass = c.pass().await;
    assert_eq!(pass.moving.len(), 1, "again, on the only other host");
    h1.heartbeat().await.unwrap();
    let second = h1.live_moves()[&mid].attempt;
    assert_ne!(second, out.attempt);
    h1.fail_live_move(mid, "boom").unwrap();
    h1.heartbeat().await.unwrap();
    let given_up = c.machine(&id).await;
    assert!(
        given_up["moving"]["waiting"]
            .as_str()
            .unwrap()
            .contains("can't live-move (boom)"),
        "{given_up}"
    );
    assert!(c.pass().await.moving.is_empty(), "it gave up");
    assert_eq!(c.machine(&id).await["state"], "running");

    // A drain stops nothing, unless it may: then it moves gracefully.
    let (_, d) = c.post("/v1/hosts/cp1/drain", json!({})).await;
    assert_eq!(d["unmovable"][0]["name"], "live", "{d}");
    assert!(d["moving"].as_array().unwrap().is_empty(), "{d}");
    let (_, d) = c
        .post("/v1/hosts/cp1/drain", json!({ "allow_stop": true }))
        .await;
    assert_eq!(d["moving"][0]["moving"]["allow_stop"], true, "{d}");
    c.pass().await;
    let graceful = c.machine(&id).await;
    assert_eq!(graceful["moving"]["live"], false, "{graceful}");
    c.pass().await;
    assert_eq!(
        c.machine(&id).await["state"],
        "pending",
        "now it's stopped and moved"
    );
    h1.heartbeat().await.unwrap();
    c.pass().await;
    h2.heartbeat().await.unwrap();
    h2.heartbeat().await.unwrap();
    let moved = c.machine(&id).await;
    assert_eq!(
        (&moved["node"], &moved["state"]),
        (&json!("cp2"), &json!("running"))
    );
    assert_eq!(moved["last_move"]["live"], false);
    c.post("/v1/hosts/cp1/uncordon", json!({})).await;

    // A live move that works: the machine runs on cp2 without stopping,
    // the workspace's lease taken under a new epoch.
    let (_, r) = c
        .post(&format!("{path}/move"), json!({ "selector": "cp1" }))
        .await;
    assert_eq!(r["moving"]["to"], "cp1");
    c.pass().await;
    h2.heartbeat().await.unwrap();
    h1.heartbeat().await.unwrap();
    let epoch2 = h2.mount(mid).unwrap().epoch;
    assert!(epoch2 > epoch);
    h2.finish_live_move(mid, 120).await.unwrap();
    let resp = h2.heartbeat().await.unwrap();
    assert!(
        resp.desired.iter().all(|d| d.machine_id != mid),
        "cp2 no longer has it"
    );
    let moved = c.machine(&id).await;
    assert_eq!(
        (&moved["node"], &moved["state"], &moved["moving"]),
        (&json!("cp1"), &json!("running"), &Value::Null),
        "{moved}"
    );
    assert_eq!(
        (
            &moved["last_move"]["live"],
            &moved["last_move"]["pause_ms"],
            &moved["last_move"]["from"]
        ),
        (&json!(true), &json!(120), &json!("cp2"))
    );
    let events: Vec<Value> = sqlx::query_scalar(
        "select payload from core.events where type = 'machine.moved' order by id desc limit 1",
    )
    .fetch_all(&c.pool)
    .await
    .unwrap();
    assert_eq!(events[0]["live"], true);
    assert_eq!(events[0]["over_max_pause"], false);
    c.pass().await;
    h1.heartbeat().await.unwrap();
    let mount = h1.mount(mid).expect("cp1 leases it");
    assert!(mount.epoch > epoch2);
    assert_eq!(c.machine(&id).await["state"], "running");
    assert_eq!(
        c.grants(&m["workspace"]).await,
        [h1.endpoint_id().to_string()]
    );
    assert_eq!(c.events("machine.live_moving").await, 3);
}

impl Cluster {
    /// A machine running on cp1 of `two_hosts`.
    async fn running_on_cp1(&self, h1: &FakeHost, name: &str) -> Value {
        let m = self
            .create(json!({ "name": name, "tolerations": [TRUSTED] }))
            .await;
        self.pass().await;
        h1.heartbeat().await.unwrap();
        h1.heartbeat().await.unwrap();
        let m = self.machine(&m["id"]).await;
        assert_eq!(
            (&m["node"], &m["state"]),
            (&json!("cp1"), &json!("running"))
        );
        m
    }

    /// A streaming bash call's response body.
    async fn bash_stream(&self, id: &Value, cmd: &str) -> axum::body::Body {
        let mut req = Request::builder()
            .method(Method::POST)
            .uri(format!("/v1/machines/{}/bash", id.as_str().unwrap()))
            .header("content-type", "application/json")
            .header("accept", "text/event-stream")
            .body(Body::from(json!({ "cmd": cmd }).to_string()))
            .unwrap();
        req.extensions_mut().insert(Peer(self.alice));
        let resp = self.api.clone().oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        resp.into_body()
    }

    /// Live-move the machine from cp1 to cp2, both hosts heartbeating as
    /// they would; `between` runs while it's on neither.
    async fn live_move(&self, h1: &FakeHost, h2: &FakeHost, id: &Value, between: impl FnOnce()) {
        let mid = id_of(id);
        let (status, r) = self
            .post(
                &format!("/v1/machines/{}/move", id.as_str().unwrap()),
                json!({}),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{r}");
        self.pass().await;
        h1.heartbeat().await.unwrap();
        h2.heartbeat().await.unwrap();
        h1.finish_live_move(mid, 40).await.unwrap();
        between();
        h1.heartbeat().await.unwrap();
        h2.heartbeat().await.unwrap();
        h2.heartbeat().await.unwrap();
        let moved = self.machine(id).await;
        assert_eq!(
            (&moved["node"], &moved["state"]),
            (&json!("cp2"), &json!("running"))
        );
    }
}

/// SSE `data:` payloads, once `body` ends.
async fn sse_events(mut body: axum::body::Body, until: Option<&str>) -> (Vec<Value>, String) {
    let mut text = String::new();
    loop {
        if until.is_some_and(|u| text.contains(u)) {
            break;
        }
        match tokio::time::timeout(Duration::from_secs(20), body.frame()).await {
            Ok(Some(Ok(f))) => {
                if let Ok(d) = f.into_data() {
                    text.push_str(&String::from_utf8_lossy(&d));
                }
            }
            Ok(_) => break,
            Err(_) => panic!("no more events: {text}"),
        }
    }
    let events = text
        .lines()
        .filter_map(|l| l.strip_prefix("data:"))
        .map(|d| serde_json::from_str(d.trim()).unwrap())
        .collect();
    (events, text)
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn a_bash_call_and_a_terminal_go_on_across_a_live_move(pool: PgPool) {
    use futures::{SinkExt, StreamExt};
    use tokio_tungstenite::tungstenite::Message;

    let c = Cluster::with_workspaces(pool).await;
    let (h1, h2) = two_hosts(&c).await;
    let m = c.running_on_cp1(&h1, "busy").await;
    let id = m["id"].clone();
    let mid = id_of(&id);

    // A command printing and still running, streamed through cp1.
    let body = c.bash_stream(&id, "sleep 600").await;
    let (output, rest) = tokio::sync::oneshot::channel();
    let streaming = tokio::spawn(async move {
        let mut body = body;
        let mut seen = String::new();
        while !seen.contains("sleeping") {
            let f = body.frame().await.unwrap().unwrap();
            seen.push_str(&String::from_utf8_lossy(&f.into_data().unwrap()));
        }
        output.send(()).unwrap();
        let (events, text) = sse_events(body, None).await;
        (seen, events, text)
    });
    rest.await.unwrap();

    // And a terminal.
    let (client, server) = tokio::io::duplex(64 << 10);
    tokio::spawn(anastro_iroh_transport::serve_http(
        server,
        Peer(c.alice),
        c.api.clone(),
    ));
    let url = format!("ws://anastro/v1/machines/{}/terminal", id.as_str().unwrap());
    let (mut ws, _) = tokio_tungstenite::client_async(url, client).await.unwrap();
    let read = async |ws: &mut tokio_tungstenite::WebSocketStream<tokio::io::DuplexStream>,
                      n: usize| {
        let mut got = Vec::new();
        while got.len() < n {
            match tokio::time::timeout(Duration::from_secs(20), ws.next())
                .await
                .expect("terminal output")
                .unwrap()
                .unwrap()
            {
                Message::Binary(b) => got.extend_from_slice(&b),
                other => panic!("unexpected {other:?}"),
            }
        }
        got
    };
    ws.send(Message::Binary(b"before\n".to_vec().into()))
        .await
        .unwrap();
    assert_eq!(read(&mut ws, 7).await, b"BEFORE\n");

    // Live-moved to cp2, the command and the shell running on.
    c.live_move(&h1, &h2, &id, || {}).await;
    ws.send(Message::Binary(b"after\n".to_vec().into()))
        .await
        .unwrap();
    assert_eq!(
        read(&mut ws, 6).await,
        b"AFTER\n",
        "the same terminal, through cp2"
    );
    h2.guests().finish(mid, "woke\n", 0);
    let (seen, events, text) = streaming.await.unwrap();
    assert!(seen.contains("sleeping"), "{seen}");
    let result = events.last().unwrap();
    assert_eq!(result["exit_code"], 0, "{text}");
    assert_eq!(result["interrupted"], false, "{text}");
    assert_eq!(
        result["output"], "sleeping\nwoke\n",
        "nothing lost, nothing twice"
    );
    assert_eq!(
        h1.ran(),
        [(mid, "sleep 600".to_owned())],
        "it ran once, on cp1"
    );
    assert!(h2.ran().is_empty(), "and wasn't run again on cp2");
    let (status, host): (String, Uuid) =
        sqlx::query_as("select status, host_id from machines.bash_runs where machine_id = $1")
            .bind(mid)
            .fetch_one(&c.pool)
            .await
            .unwrap();
    assert_eq!(
        (status.as_str(), Some(host)),
        ("exited", h2.host_id()),
        "recorded where it ended"
    );
    ws.close(None).await.ok();
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn output_dropped_while_a_machine_moves_is_said_to_be(pool: PgPool) {
    let c = Cluster::with_workspaces(pool).await;
    // Each command keeps its last 16 bytes of output.
    let (h1, h2) = two_hosts_with(&c, FakeGuests::with_buffer(16)).await;
    let m = c.running_on_cp1(&h1, "loud").await;
    let id = m["id"].clone();
    let mid = id_of(&id);
    let mut body = c.bash_stream(&id, "sleep 600").await;
    let mut seen = String::new();
    while !seen.contains("sleeping") {
        let f = body.frame().await.unwrap().unwrap();
        seen.push_str(&String::from_utf8_lossy(&f.into_data().unwrap()));
    }
    let guests = h1.guests().clone();
    c.live_move(&h1, &h2, &id, move || {
        // With no host to send it to, more than it keeps.
        std::thread::sleep(Duration::from_millis(200));
        guests.finish(mid, "aaaa\nbbbb\ncccc\ndddd\n", 0);
        std::thread::sleep(Duration::from_millis(200));
    })
    .await;
    let (events, text) = sse_events(body, None).await;
    let result = events.last().unwrap();
    assert_eq!(result["exit_code"], 0, "{text}");
    assert_eq!(
        result["output"],
        "sleeping\n\n[anastro: 5 bytes of output were lost while the machine moved]\nbbbb\ncccc\ndddd\n"
    );
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn diffs_and_reads_run_on_a_host_holding_the_key(pool: PgPool) {
    let c = Cluster::with_workspaces(pool).await;
    let (h1, h2) = two_hosts(&c).await;
    let m = c
        .create(json!({ "name": "d", "tolerations": [TRUSTED] }))
        .await;
    let id = m["id"].clone();
    let path = format!("/v1/machines/{}", id.as_str().unwrap());
    let (status, _) = c
        .call(
            Method::GET,
            &format!("{path}/diff?from={}", "0".repeat(64)),
            Some(c.alice),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "no head to diff to yet");
    let zero = "0".repeat(64);
    let (status, _) = c
        .call(
            Method::GET,
            &format!("{path}/diff?from={zero}&to={zero}"),
            Some(c.alice),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "no such snapshot");
    c.pass().await;
    h1.heartbeat().await.unwrap();
    h1.heartbeat().await.unwrap();
    let x = c.bash_with(&id, json!({ "cmd": "touch a" }), &[]).await["fs_after"]
        .as_str()
        .unwrap()
        .to_owned();
    let y = c.bash_with(&id, json!({ "cmd": "touch b" }), &[]).await["fs_after"]
        .as_str()
        .unwrap()
        .to_owned();

    // Running: on its own host, with its mount; `to` is the head.
    let d = c.get(&format!("{path}/diff?from={x}")).await;
    assert_eq!(
        (d["from"].as_str(), d["to"].as_str()),
        (Some(x.as_str()), Some(y.as_str())),
        "{d}"
    );
    assert_eq!(d["diff"], format!("fake diff {x}..{y}\n"));
    let asked = h1.diffs();
    assert_eq!(asked.len(), 1);
    assert_eq!(
        (asked[0].machine, asked[0].patch, asked[0].ignore_whitespace),
        (Some(id_of(&id)), true, false)
    );
    let d = c
        .get(&format!(
            "{path}/diff?from={y}&to={x}&patch=false&ignore_whitespace=true&path=src/a.rs"
        ))
        .await;
    assert_eq!(d["to"], x.as_str());
    assert!(!h1.diffs()[1].patch);
    assert!(h1.diffs()[1].ignore_whitespace);
    assert_eq!(h1.diffs()[1].path.as_deref(), Some("src/a.rs"));
    assert_eq!(asked[0].path, None);
    let f = c.get(&format!("{path}/files?fs_id={x}")).await;
    assert_eq!(
        (f["kind"].as_str(), f["fs_id"].as_str()),
        (Some("dir"), Some(x.as_str())),
        "{f}"
    );
    assert_eq!(f["entries"], serde_json::json!([]));
    let f = c.get(&format!("{path}/files?fs_id={x}&search=main")).await;
    assert_eq!(f["entries"][0]["name"], "found/main", "{f}");
    let g = c
        .get(&format!(
            "{path}/files/grep?fs_id={x}&q=fn%20main&case_sensitive=true"
        ))
        .await;
    assert_eq!(
        g["matches"],
        serde_json::json!([{ "path": "found/fn main", "line": 1, "text": "fn main", "ranges": [{ "start": 0, "end": 7 }] }]),
        "{g}"
    );
    let (status, _) = c
        .call(
            Method::GET,
            &format!("{path}/files/grep?q="),
            Some(c.alice),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _) = c
        .call(
            Method::GET,
            &format!("{path}/files?path=nope"),
            Some(c.alice),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = c
        .call(
            Method::GET,
            &format!("{path}/diff?from=bogus"),
            Some(c.alice),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(h2.diffs().is_empty());
    let owner = c.get(&format!("/v1/machines?fs_id={x}")).await;
    assert_eq!(owner.as_array().unwrap().len(), 1);
    assert_eq!(owner[0]["id"], id);
    assert_eq!(
        c.get(&format!("/v1/machines?fs_id={}", "1".repeat(64)))
            .await,
        json!([])
    );

    // A fork reads its source's snapshots too: one lineage.
    let fork = c
        .create(json!({ "name": "f", "from": x, "tolerations": [TRUSTED] }))
        .await;
    let fork_path = format!("/v1/machines/{}", fork["id"].as_str().unwrap());
    let d = c.get(&format!("{fork_path}/diff?from={y}&to={x}")).await;
    assert_eq!(d["from"], y.as_str(), "{d}");
    let other = c
        .create(json!({ "name": "o", "tolerations": [TRUSTED] }))
        .await;
    let (status, _) = c
        .call(
            Method::GET,
            &format!(
                "/v1/machines/{}/diff?from={x}&to={y}",
                other["id"].as_str().unwrap()
            ),
            Some(c.alice),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "another lineage's snapshots");

    // Its host lost, the stopped machine has no host: another one reads,
    // under an RO grant that lasts until it expires.
    c.post(&format!("{path}/spin-down"), json!({})).await;
    h1.heartbeat().await.unwrap();
    h1.heartbeat().await.unwrap();
    assert_eq!(c.machine(&id).await["state"], "stopped");
    h1.kill();
    sqlx::query(
        "update machines.hosts set last_heartbeat = now() - interval '2 minutes' where node = 'cp1'",
    )
    .execute(&c.pool)
    .await
    .unwrap();
    c.pass().await;
    h2.heartbeat().await.unwrap();
    let d = c.get(&format!("{path}/diff?from={x}")).await;
    assert_eq!(d["to"], y.as_str(), "{d}");
    assert_eq!(h2.diffs().len(), 1);
    let (mode,): (String,) =
        sqlx::query_as("select mode from dwfs.grants where workspace_id = $1 and runner = $2")
            .bind(id_of(&m["workspace"]))
            .bind(h2.endpoint_id().to_string())
            .fetch_one(&c.pool)
            .await
            .unwrap();
    assert_eq!(mode, "ro");
    c.pass().await;
    assert!(
        c.get(&format!("{path}/diff?from={y}")).await["to"].is_string(),
        "the grant outlives a scheduling pass"
    );
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn a_caller_going_away_interrupts_and_checkpoints(pool: PgPool) {
    let c = Cluster::with_workspaces(pool).await;
    let (h1, _h2) = two_hosts(&c).await;
    let m = c.create(json!({ "tolerations": [TRUSTED] })).await;
    let id = m["id"].clone();
    c.pass().await;
    h1.heartbeat().await.unwrap();
    h1.heartbeat().await.unwrap();

    for (cmd, key, signals) in [
        ("sleep 600", "steer:1", vec![2]),
        ("stubborn", "steer:2", vec![2, 9]),
    ] {
        let before = h1.signals().len();
        let call = tokio::spawn({
            let (api, alice) = (c.api.clone(), c.alice);
            let bash = format!("/v1/machines/{}/bash", id.as_str().unwrap());
            let body = json!({ "cmd": cmd, "idempotency_key": key }).to_string();
            async move {
                let mut req = Request::post(&bash)
                    .header("content-type", "application/json")
                    .body(Body::from(body))
                    .unwrap();
                req.extensions_mut().insert(Peer(alice));
                api.oneshot(req).await.unwrap()
            }
        });
        while !h1.ran().iter().any(|(_, c)| c == cmd) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        // An interrupt-mode steer aborts the request.
        call.abort();
        let run = loop {
            let run = anastro_db::machines::find_run(&c.db, id_of(&id), key)
                .await
                .unwrap()
                .unwrap();
            if run.status != "running" {
                break run;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        };
        assert_eq!(run.status, "interrupted");
        assert_eq!(run.signal, signals.last().copied());
        assert!(
            run.fs_after.is_some(),
            "a checkpoint of what it left: {run:?}"
        );
        let sent: Vec<i32> = h1.signals()[before..].iter().map(|(_, s)| *s).collect();
        assert_eq!(sent, signals, "SIGINT, then SIGKILL after steer_grace");
        // A retry is answered from the record.
        let r = c
            .bash_with(&id, json!({ "cmd": cmd, "idempotency_key": key }), &[])
            .await;
        assert_eq!(
            (&r["interrupted"], &r["replayed"]),
            (&json!(true), &json!(true))
        );
        assert_eq!(r["fs_after"].as_str(), run.fs_after.as_deref());
    }
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn a_restarted_apid_marks_the_calls_it_left_running_interrupted(pool: PgPool) {
    let c = Cluster::new(pool, None).await;
    let m = c.create(json!({})).await;
    let id = id_of(&m["id"]);
    // apid on cp1 started one and stopped before it ended; cp2's runs on.
    for (key, node) in [("t/1", "cp1"), ("t/2", "cp2")] {
        let started =
            anastro_db::machines::start_run(&c.db, id, key, "sleep 600", true, None, Some(node))
                .await
                .unwrap();
        assert!(matches!(
            started,
            anastro_db::machines::StartRun::Started(_)
        ));
    }
    assert_eq!(
        anastro_db::machines::interrupt_orphaned_runs(&c.db, "cp1")
            .await
            .unwrap(),
        1
    );
    let run = |key| {
        let db = c.db.clone();
        async move {
            anastro_db::machines::find_run(&db, id, key)
                .await
                .unwrap()
                .unwrap()
        }
    };
    assert_eq!(run("t/1").await.status, "interrupted");
    assert_eq!(run("t/2").await.status, "running");
    // The sidecar's retry gets the record rather than waiting on it.
    let r = c
        .bash_with(
            &m["id"],
            json!({ "cmd": "sleep 600" }),
            &[("idempotency-key", "t/1")],
        )
        .await;
    assert_eq!(
        (&r["interrupted"], &r["replayed"]),
        (&json!(true), &json!(true)),
        "{r}"
    );
    assert!(r["error"].as_str().unwrap().contains("apid restarted"));
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn a_retried_create_gets_the_machine_it_made(pool: PgPool) {
    let c = Cluster::new(pool.clone(), None).await;
    let t = c.thread().await;
    let (token, _) = anastro_db::threads::mint_token(&c.db, t)
        .await
        .unwrap()
        .unwrap();
    let auth = format!("Bearer {token}");
    let create = async |key: &str, name: Option<&str>| {
        let body = json!({ "project": c.project, "thread": t, "name": name });
        let (status, _, bytes) = c
            .send(
                Method::POST,
                "/v1/machines",
                None,
                Some(body),
                &[("authorization", auth.as_str()), ("idempotency-key", key)],
            )
            .await;
        (
            status,
            serde_json::from_slice::<Value>(&bytes).unwrap_or_default(),
        )
    };

    let (status, first) = create("t/1", None).await;
    assert_eq!(status, StatusCode::CREATED, "{first}");
    let (status, again) = create("t/1", None).await;
    assert_eq!(status, StatusCode::OK, "{again}");
    assert_eq!(again["id"], first["id"], "the retry gets the first one");
    let (status, again) = create("t/1", Some("other")).await;
    assert_eq!((status, &again["id"]), (StatusCode::OK, &first["id"]));
    let (status, second) = create("t/2", None).await;
    assert_eq!(status, StatusCode::CREATED);
    assert_ne!(second["id"], first["id"], "another call makes another");

    // Two at once with one key: one makes it, the other gets it.
    let (a, b) = tokio::join!(create("t/3", Some("raced")), create("t/3", Some("raced")));
    let mut statuses = [a.0, b.0];
    statuses.sort();
    assert_eq!(
        statuses,
        [StatusCode::OK, StatusCode::CREATED],
        "{a:?} {b:?}"
    );
    assert_eq!(a.1["id"], b.1["id"]);

    // Keys are the caller's: alice's own "t/1" is a new call.
    let (status, _, bytes) = c
        .send(
            Method::POST,
            "/v1/machines",
            Some(c.alice),
            Some(json!({ "project": c.project })),
            &[("idempotency-key", "t/1")],
        )
        .await;
    assert_eq!(status, StatusCode::CREATED);
    let mine: Value = serde_json::from_slice(&bytes).unwrap();
    assert_ne!(mine["id"], first["id"]);
    let elsewhere = project(&pool, "alice", "editor").await;
    let (status, _, _) = c
        .send(
            Method::POST,
            "/v1/machines",
            Some(c.alice),
            Some(json!({ "project": elsewhere })),
            &[("idempotency-key", "t/1")],
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "the key made one elsewhere");

    let (status, list) = c
        .call(
            Method::GET,
            &format!("/v1/machines?project={}", c.project),
            Some(c.alice),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(list.as_array().unwrap().len(), 4, "{list}");
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn threads_work_on_their_own_machines_as_their_user(pool: PgPool) {
    let c = Cluster::with_workspaces(pool.clone()).await;
    let (h1, _h2) = two_hosts(&c).await;
    let t = c.thread().await;
    let other = c.thread().await;
    let (token, _) = anastro_db::threads::mint_token(&c.db, t)
        .await
        .unwrap()
        .unwrap();
    let auth = format!("Bearer {token}");
    let as_thread =
        async |method: Method, path: &str, body: Option<Value>, extra: &[(&str, &str)]| {
            let mut headers = vec![
                ("authorization", auth.as_str()),
                ("content-type", "application/json"),
            ];
            headers.extend_from_slice(extra);
            let (status, _, bytes) = c.send(method, path, None, body, &headers).await;
            (
                status,
                serde_json::from_slice::<Value>(&bytes).unwrap_or_default(),
            )
        };

    // It makes machines in its project, for itself, owned by its user.
    let (status, m) = as_thread(
        Method::POST,
        "/v1/machines",
        Some(json!({ "project": c.project, "thread": t, "tolerations": [TRUSTED] })),
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{m}");
    assert_eq!(m["created_by"], json!({ "kind": "thread", "id": t }));
    assert_eq!(m["owner"], json!(c.alice_id));
    assert_eq!(m["thread"], json!(t));
    let (status, _) = as_thread(
        Method::POST,
        "/v1/machines",
        Some(json!({ "project": c.project, "thread": other })),
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "only for itself");
    let elsewhere = project(&pool, "alice", "owner").await;
    let (status, _) = as_thread(
        Method::POST,
        "/v1/machines",
        Some(json!({ "project": elsewhere })),
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "only in its own project");
    let (status, list) = as_thread(Method::GET, "/v1/machines", None, &[]).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(list.as_array().unwrap().len(), 1);
    let (status, _) = as_thread(
        Method::GET,
        &format!("/v1/machines?project={elsewhere}"),
        None,
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    // Its committing calls link the snapshot to the tool call's entry, in
    // the head CAS's transaction (§14.5).
    c.pass().await;
    h1.heartbeat().await.unwrap();
    h1.heartbeat().await.unwrap();
    let bash = format!("/v1/machines/{}/bash", m["id"].as_str().unwrap());
    let (status, r) = as_thread(
        Method::POST,
        &bash,
        Some(json!({ "cmd": "pnpm test" })),
        &[
            ("idempotency-key", "t/5"),
            ("x-anastro-thread-entry", "1/5"),
        ],
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{r}");
    let (status, _) = as_thread(
        Method::POST,
        &bash,
        Some(json!({ "cmd": "pnpm build", "commit": false })),
        &[("x-anastro-thread-entry", "1/5")],
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, cp) = as_thread(
        Method::POST,
        &format!("/v1/machines/{}/checkpoint", m["id"].as_str().unwrap()),
        None,
        &[("x-anastro-thread-entry", "1/6")],
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{cp}");
    let links: Vec<(i64, i64, String)> = sqlx::query_as(
        "select conversation_id, entry_id, snapshot_id from threads.checkpoint_links \
         where thread_id = $1 order by entry_id",
    )
    .bind(t)
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(
        links,
        [
            (1, 5, r["fs_after"].as_str().unwrap().to_owned()),
            (1, 6, cp["fs_id"].as_str().unwrap().to_owned()),
        ]
    );
    assert_eq!(h1.checkpoints()[0].1.as_ref().unwrap().entry, "1/5");
    // A restore links the snapshot it restores.
    let (status, _) = as_thread(
        Method::POST,
        &format!("/v1/machines/{}/restore", m["id"].as_str().unwrap()),
        Some(json!({ "fs_id": r["fs_after"] })),
        &[("x-anastro-thread-entry", "1/7")],
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (snapshot,): (String,) = sqlx::query_as(
        "select snapshot_id from threads.checkpoint_links where thread_id = $1 and entry_id = 7",
    )
    .bind(t)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(snapshot, r["fs_after"].as_str().unwrap());

    // Other machines it may only attach, for itself, and never take.
    let free = c.create(json!({ "tolerations": [TRUSTED] })).await;
    let held = c.create(json!({ "thread": other })).await;
    let free_bash = format!("/v1/machines/{}/bash", free["id"].as_str().unwrap());
    let (status, _) = as_thread(Method::POST, &free_bash, Some(json!({ "cmd": "ls" })), &[]).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "not attached to it");
    let attach = |m: &Value| format!("/v1/machines/{}/attach", m["id"].as_str().unwrap());
    let (status, _) = as_thread(
        Method::POST,
        &attach(&free),
        Some(json!({ "thread": other })),
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _) = as_thread(
        Method::POST,
        &attach(&held),
        Some(json!({ "thread": t, "force": true })),
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _) = as_thread(
        Method::POST,
        &attach(&held),
        Some(json!({ "thread": t })),
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    let (status, a) = as_thread(
        Method::POST,
        &attach(&free),
        Some(json!({ "thread": t })),
        &[],
    )
    .await;
    assert_eq!((status, &a["thread"]), (StatusCode::OK, &json!(t)));
    let (status, _) = as_thread(
        Method::POST,
        &format!("/v1/machines/{}/detach", free["id"].as_str().unwrap()),
        None,
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    // No terminals for threads.
    let (status, _) = as_thread(
        Method::GET,
        &format!("/v1/machines/{}/terminal", m["id"].as_str().unwrap()),
        None,
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    // Its user loses editor: its token stops working.
    sqlx::query(
        "update auth.project_members set role = 'viewer' where project_id = $1 and user_id = $2",
    )
    .bind(c.project)
    .bind(c.alice_id)
    .execute(&pool)
    .await
    .unwrap();
    let (status, _) = as_thread(Method::GET, "/v1/machines", None, &[]).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

const SESSION: &str = "00000000-0000-7000-8000-00000000000a";

/// An agents sidecar for rollbacks and forks: a rollback makes conversation
/// 30, a fork conversation 40, both in `SESSION`.
async fn rollback_sidecar() -> String {
    use axum::extract::Path;
    use axum::routing::post;
    fn state(thread: &str, conversation: i64) -> Value {
        json!({
            "thread_id": thread, "session_id": SESSION, "conversation_id": conversation,
            "status": "idle", "pending_approvals": [], "pending_questions": [], "branches": [], "queued": [],
        })
    }
    let app = Router::new()
        .route(
            "/threads/{id}/rollback",
            post(|Path(id): Path<String>| async move {
                let mut s = state(&id, 30);
                s["previous_conversation_id"] = json!(1);
                axum::Json(s)
            }),
        )
        .route(
            "/threads/{id}/fork",
            post(|axum::Json(b): axum::Json<Value>| async move {
                axum::Json(state(b["thread_id"].as_str().unwrap(), 40))
            }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await });
    format!("http://{addr}")
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn rollback_and_fork_bring_back_the_threads_machines(pool: PgPool) {
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
    let c = Cluster::with_agents(pool.clone(), None, true, Some(rollback_sidecar().await)).await;
    let (h1, h2) = two_hosts(&c).await;
    let driver = drive(c.db.clone(), vec![h1, h2]);
    let t = c.thread().await;
    let other = c.thread().await;
    // The session as the sidecar keeps it: conversation 1, 30 (the rollback,
    // forked from it at entry 20) and 40 (the fork, at entry 30).
    let session: Uuid = SESSION.parse().unwrap();
    sqlx::query("insert into pi.sessions (id) values ($1)")
        .bind(session)
        .execute(&pool)
        .await
        .unwrap();
    for (conv, record) in [
        (1i64, r#"{"id":1}"#),
        (30, r#"{"id":30,"parent":{"conversationId":1,"at":20}}"#),
        (40, r#"{"id":40,"parent":{"conversationId":1,"at":30}}"#),
    ] {
        sqlx::query("insert into pi.conversations (session_id, id, record) values ($1, $2, $3)")
            .bind(session)
            .bind(conv)
            .bind(record)
            .execute(&pool)
            .await
            .unwrap();
    }
    sqlx::query(
        "insert into pi.threads (thread_id, session_id, conversation_id, project_id, access) \
         values ($1, $2, 1, $3, 'full')",
    )
    .bind(t)
    .bind(session)
    .bind(c.project)
    .execute(&pool)
    .await
    .unwrap();

    let (token, _) = anastro_db::threads::mint_token(&c.db, t)
        .await
        .unwrap()
        .unwrap();
    let auth = format!("Bearer {token}");
    let as_thread = async |method: Method, path: &str, body: Value, entry: &str| {
        let headers = [
            ("authorization", auth.as_str()),
            ("content-type", "application/json"),
            ("x-anastro-thread-entry", entry),
        ];
        let (status, _, bytes) = c.send(method, path, None, Some(body), &headers).await;
        let v = serde_json::from_slice::<Value>(&bytes).unwrap_or_default();
        assert!(status.is_success(), "{path}: {status} {v}");
        v
    };
    let new_machine = async |name: &str| {
        let body =
            json!({ "project": c.project, "thread": t, "name": name, "tolerations": [TRUSTED] });
        as_thread(Method::POST, "/v1/machines", body, "").await
    };
    let path = |m: &Value| format!("/v1/machines/{}", m["id"].as_str().unwrap());
    let bash = |m: &Value| format!("{}/bash", path(m));
    let fs_after = |r: Value| r["fs_after"].as_str().unwrap().to_owned();

    // m changes at entries 10 and 25; o at 15, then goes to another thread;
    // n is made after entry 20.
    let m = new_machine("m").await;
    let o = new_machine("o").await;
    let a = fs_after(as_thread(Method::POST, &bash(&m), json!({ "cmd": "echo a" }), "1/10").await);
    let os = fs_after(as_thread(Method::POST, &bash(&o), json!({ "cmd": "echo o" }), "1/15").await);
    let b = fs_after(as_thread(Method::POST, &bash(&m), json!({ "cmd": "echo b" }), "1/25").await);
    let n = new_machine("n").await;
    // A stopped machine deleted before the rollback point must stay gone.
    // A machine deleted after it must still be recreated from its checkpoint.
    let deleted = new_machine("deleted-before").await;
    let later = new_machine("deleted-after").await;
    as_thread(
        Method::POST,
        &bash(&deleted),
        json!({ "cmd": "echo deleted" }),
        "1/12",
    )
    .await;
    as_thread(
        Method::POST,
        &bash(&later),
        json!({ "cmd": "echo later" }),
        "1/12",
    )
    .await;
    as_thread(
        Method::POST,
        &format!("{}/spin-down", path(&deleted)),
        json!({}),
        "1/17",
    )
    .await;
    as_thread(Method::DELETE, &path(&deleted), json!({}), "1/18").await;
    as_thread(Method::DELETE, &path(&later), json!({}), "1/25").await;
    assert_eq!(
        c.post(&format!("{}/detach", path(&o)), json!({})).await.0,
        StatusCode::OK
    );
    let (status, _) = c
        .post(&format!("{}/attach", path(&o)), json!({ "thread": other }))
        .await;
    assert_eq!(status, StatusCode::OK);
    let m_branch = c.machine(&m["id"]).await["branch"].clone();

    let (status, rolled) = c
        .post(
            &format!("/v1/threads/{t}/rollback"),
            json!({ "to_entry": 20 }),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{rolled}");
    assert!(
        rolled["machines"]
            .as_array()
            .unwrap()
            .iter()
            .all(|m| m["machine"] != deleted["id"]),
        "{rolled}"
    );
    assert_eq!(
        c.machine(&deleted["id"]).await["desired_state"],
        "destroyed"
    );
    let outcome = |list: &Value, machine: &Value| {
        list.as_array()
            .unwrap()
            .iter()
            .find(|x| x["machine"] == *machine)
            .unwrap_or_else(|| panic!("no {machine} in {list}"))
            .clone()
    };
    let rm = outcome(&rolled["machines"], &m["id"]);
    let restored_later = outcome(&rolled["machines"], &later["id"]);
    assert_eq!(restored_later["action"], "recreated", "{rolled}");
    assert_eq!(
        (&rm["action"], &rm["snapshot"], &rm["current"]),
        (&json!("restored"), &json!(a), &m["id"]),
        "{rolled}"
    );
    let now = c.machine(&m["id"]).await;
    assert_ne!(now["branch"], m_branch, "a new branch");
    assert_eq!(now["head"], json!(a));
    let ro = outcome(&rolled["machines"], &o["id"]);
    assert_eq!(ro["action"], "recreated", "{rolled}");
    let copy = c.machine(&ro["current"]).await;
    assert_eq!((&copy["thread"], &copy["head"]), (&json!(t), &json!(os)));
    assert_eq!(copy["created_by"], json!({ "kind": "thread", "id": t }));
    assert_eq!(copy["desired_state"], "running");
    assert_eq!(
        c.machine(&o["id"]).await["thread"],
        json!(other),
        "untouched"
    );
    assert_eq!(rolled["stopped"], json!([n["id"]]));
    let n_now = c.machine(&n["id"]).await;
    assert_eq!(
        (&n_now["thread"], &n_now["desired_state"]),
        (&Value::Null, &json!("stopped"))
    );

    // A fork at entry 30 gets stopped copies of m (as of 25) and o (as of 15).
    let (status, forked) = c
        .post(&format!("/v1/threads/{t}/fork"), json!({ "at_entry": 30 }))
        .await;
    assert_eq!(status, StatusCode::CREATED, "{forked}");
    assert!(
        forked["machines"]
            .as_array()
            .unwrap()
            .iter()
            .all(|m| m["machine"] != deleted["id"] && m["machine"] != later["id"]),
        "{forked}"
    );
    let f: Uuid = forked["thread"]["thread"]["id"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    let fm = outcome(&forked["machines"], &m["id"]);
    assert_eq!(
        (&fm["action"], &fm["snapshot"]),
        (&json!("copied"), &json!(b))
    );
    let fm = c.machine(&fm["current"]).await;
    assert_eq!(
        (&fm["thread"], &fm["state"], &fm["head"], &fm["owner"]),
        (&json!(f), &json!("stopped"), &json!(b), &json!(c.alice_id))
    );
    assert_ne!(fm["workspace"], m["workspace"]);
    let fo = outcome(&forked["machines"], &o["id"]);
    assert_eq!(fo["action"], "copied");
    // The fork's own links reach its copies, as of any entry up to 30.
    let at = async |entry| {
        let mut v: Vec<(Uuid, String)> =
            anastro_db::threads::machines_at(&c.db, f, session, 40, entry)
                .await
                .unwrap()
                .into_iter()
                .map(|l| (l.machine_id, l.snapshot_id))
                .collect();
        v.sort();
        v
    };
    let fm_id = id_of(&fm["id"]);
    let mut want = vec![(fm_id, b.clone()), (id_of(&fo["current"]), os.clone())];
    want.sort();
    assert_eq!(at(40).await, want);
    assert_eq!(at(12).await, [(fm_id, a.clone())]);
    // It starts when it's used.
    let (status, _) = c.post(&format!("{}/resume", path(&fm)), json!({})).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(c.machine(&fm["id"]).await["desired_state"], "running");
    driver.abort();
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn saves_files_in_the_live_workspace_and_checkpoints(pool: PgPool) {
    use data_encoding::{BASE64, HEXLOWER};
    use sha2::{Digest, Sha256};
    let b64 = |s: &str| BASE64.encode(s.as_bytes());
    let sha = |s: &str| HEXLOWER.encode(&Sha256::digest(s.as_bytes()));

    let c = Cluster::with_workspaces(pool.clone()).await;
    let (h1, _h2) = two_hosts(&c).await;
    let m = c.running_on_cp1(&h1, "edit").await;
    let id = m["id"].clone();
    let mid = id_of(&id);
    let path = format!("/v1/machines/{}", id.as_str().unwrap());
    let save = |file: &str, body: Value| {
        let uri = format!("{path}/files?path={file}");
        let c = &c;
        async move { c.call(Method::PUT, &uri, Some(c.alice), Some(body)).await }
    };

    let (status, saved) = save("src/main.rs", json!({ "content": b64("fn main() {}\n") })).await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    assert_eq!(saved["path"], "src/main.rs");
    assert_eq!(saved["sha256"], sha("fn main() {}\n"));
    assert_eq!(
        h1.file(mid, "src/main.rs").as_deref(),
        Some(b"fn main() {}\n".as_slice())
    );
    // Checkpointed, linking nothing: the save is the machine's head.
    let head = saved["fs_id"].as_str().unwrap().to_owned();
    assert_eq!(c.machine(&id).await["head"], head.as_str());
    assert_eq!(h1.checkpoints().last(), Some(&(mid, None)));
    let history = c.get(&format!("{path}/history")).await;
    assert_eq!(history[0]["fs_id"], head.as_str(), "{history}");

    // Saved again from what it read.
    let (status, again) = save(
        "src/main.rs",
        json!({ "content": b64("fn main() { run() }\n"), "expected_sha256": sha("fn main() {}\n") }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{again}");
    assert_ne!(again["fs_id"], head.as_str());

    // A command changed it since: a save from the old version is refused,
    // and theirs is kept; without a hash it's replaced.
    h1.put_file(mid, "src/main.rs", b"theirs\n");
    let (status, body) = save(
        "src/main.rs",
        json!({ "content": b64("mine\n"), "expected_sha256": sha("fn main() { run() }\n") }),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["type"], "urn:anastro:problem:file-changed");
    assert_eq!(
        h1.file(mid, "src/main.rs").as_deref(),
        Some(b"theirs\n".as_slice())
    );
    let (status, _) = save("src/main.rs", json!({ "content": b64("mine\n") })).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        h1.file(mid, "src/main.rs").as_deref(),
        Some(b"mine\n".as_slice())
    );

    for bad in ["", "../etc/passwd", "src/./x", "a//b"] {
        let (status, body) = save(bad, json!({ "content": b64("x") })).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{bad:?}: {body}");
    }
    let (status, _) = save("x", json!({ "content": "not base64!" })).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    // Viewers read, editors save.
    let (_, viewer) = user(&pool, "victor").await;
    sqlx::query(
        "insert into auth.project_members (project_id, user_id, role) \
         select $1, id, 'viewer' from auth.users where name = 'victor'",
    )
    .bind(c.project)
    .execute(&pool)
    .await
    .unwrap();
    let (status, _) = c
        .call(
            Method::PUT,
            &format!("{path}/files?path=x"),
            Some(viewer),
            Some(json!({ "content": b64("x") })),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    // A machine going down isn't written: resume it first.
    let (status, _) = c.post(&format!("{path}/spin-down"), json!({})).await;
    assert_eq!(status, StatusCode::OK);
    let (status, body) = save("src/main.rs", json!({ "content": b64("late\n") })).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert!(
        body["detail"].as_str().unwrap().contains("resume"),
        "{body}"
    );
}

type ActivityCalls = Arc<std::sync::Mutex<Vec<(String, Value)>>>;

/// An agents sidecar that takes activity (§14.5): each is recorded, at 100,
/// 101, … of conversation 1, and a request ID it has seen is admitted once,
/// as Pi does. While `failing` is set it answers 503.
async fn activity_sidecar() -> (String, ActivityCalls, Arc<std::sync::atomic::AtomicBool>) {
    use axum::extract::{Path, State};
    use axum::routing::post;
    use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
    #[derive(Clone, Default)]
    struct Fake {
        calls: ActivityCalls,
        seen: Arc<std::sync::Mutex<std::collections::HashMap<String, i64>>>,
        failing: Arc<AtomicBool>,
        next: Arc<AtomicI64>,
    }
    let fake = Fake {
        next: Arc::new(AtomicI64::new(100)),
        ..Default::default()
    };
    let take = |State(f): State<Fake>, Path(id): Path<String>, axum::Json(b): axum::Json<Value>| async move {
        if f.failing.load(Ordering::SeqCst) {
            let down = json!({ "title": "down", "status": 503 });
            return (StatusCode::SERVICE_UNAVAILABLE, axum::Json(down));
        }
        let request = b["request_id"].as_str().unwrap().to_owned();
        let mut seen = f.seen.lock().unwrap();
        let at = *seen.entry(request).or_insert_with(|| {
            f.calls.lock().unwrap().push((id, b));
            f.next.fetch_add(1, Ordering::SeqCst)
        });
        let recorded = json!({ "submission_id": at, "conversation_id": 1, "at": at });
        (StatusCode::OK, axum::Json(recorded))
    };
    let app = Router::new()
        .route("/threads/{id}/activity", post(take))
        .with_state(fake.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await });
    (format!("http://{addr}"), fake.calls, fake.failing)
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn peoples_actions_on_a_threads_machine_are_in_its_log(pool: PgPool) {
    use data_encoding::BASE64;
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
    let (url, calls, _) = activity_sidecar().await;
    let c = Cluster::with_agents(pool.clone(), None, true, Some(url)).await;
    let (h1, _h2) = two_hosts(&c).await;
    let m = c.running_on_cp1(&h1, "box").await;
    let id = m["id"].clone();
    let mid = id_of(&id);
    let path = format!("/v1/machines/{}", id.as_str().unwrap());
    let thread = c.thread().await;
    let taken = || std::mem::take(&mut *calls.lock().unwrap());
    let links = || {
        let pool = pool.clone();
        async move {
            sqlx::query_as::<_, (i64, String)>(
                "select entry_id, snapshot_id from threads.checkpoint_links \
                 where thread_id = $1 and machine_id = $2 order by entry_id",
            )
            .bind(thread)
            .bind(mid)
            .fetch_all(&pool)
            .await
            .unwrap()
        }
    };

    let (status, _) = c
        .post(&format!("{path}/attach"), json!({ "thread": thread }))
        .await;
    assert_eq!(status, StatusCode::OK);
    let got = taken();
    assert_eq!(got.len(), 1, "{got:?}");
    assert_eq!(got[0].0, thread.to_string());
    assert_eq!(got[0].1["data"]["action"], "attached");
    assert_eq!(got[0].1["data"]["by"]["name"], "alice");
    assert_eq!(
        got[0].1["data"]["machine"],
        json!({ "id": id, "name": "box" })
    );
    assert_eq!(
        got[0].1["text"],
        "alice attached machine `box` to this thread."
    );

    // A save is linked where the sidecar placed it, as the machine's head.
    let (status, saved) = c
        .call(
            Method::PUT,
            &format!("{path}/files?path=src/a.rs"),
            Some(c.alice),
            Some(json!({ "content": BASE64.encode(b"a\n") })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    let head = saved["fs_id"].as_str().unwrap().to_owned();
    let got = taken();
    assert_eq!(got[0].1["text"], "alice saved `src/a.rs` in machine `box`.");
    let data = &got[0].1["data"];
    assert_eq!(
        (&data["action"], &data["path"]),
        (&json!("saved"), &json!("src/a.rs"))
    );
    assert_eq!(data["fs_after"], head.as_str());
    assert_eq!(data["fs_before"], m["head"]);
    assert_eq!(links().await, vec![(101, head.clone())]);

    // A person's committing command that changed the files.
    let ran = c.bash_with(&id, json!({ "cmd": "make fmt" }), &[]).await;
    let got = taken();
    assert_eq!(got[0].1["data"]["action"], "ran");
    assert_eq!(got[0].1["data"]["command"], "make fmt");
    assert_eq!(got[0].1["data"]["exit_code"], 0);
    assert_eq!(got[0].1["data"]["fs_after"], ran["fs_after"]);
    assert_eq!(
        got[0].1["text"],
        "alice ran `make fmt` in machine `box` (exit code 0), changing its files."
    );
    assert_eq!(
        links().await.last(),
        Some(&(102, ran["fs_after"].as_str().unwrap().to_owned()))
    );

    // While a committing command runs, it began before the save: its own
    // link will cover the save, so the save's isn't written.
    let host = c.machine(&id).await["host"]
        .as_str()
        .unwrap()
        .parse::<Uuid>()
        .unwrap();
    let running =
        anastro_db::machines::start_run(&c.db, mid, "k-running", "sleep 1", true, Some(host), None)
            .await
            .unwrap();
    assert!(matches!(
        running,
        anastro_db::machines::StartRun::Started(_)
    ));
    let (status, _) = c
        .call(
            Method::PUT,
            &format!("{path}/files?path=src/b.rs"),
            Some(c.alice),
            Some(json!({ "content": BASE64.encode(b"b\n") })),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(taken()[0].1["data"]["action"], "saved");
    assert_eq!(links().await.len(), 2);
    sqlx::query(
        "update machines.bash_runs set status = 'exited' where idempotency_key = 'k-running'",
    )
    .execute(&pool)
    .await
    .unwrap();

    // A head that moved on since isn't linked either.
    assert!(
        !anastro_db::threads::link_activity(&c.db, thread, 1, 200, mid, &head)
            .await
            .unwrap()
    );

    // Spinning down and detaching; once detached, nothing more is told.
    let (status, _) = c.post(&format!("{path}/spin-down"), json!({})).await;
    assert_eq!(status, StatusCode::OK);
    let (status, _) = c.post(&format!("{path}/detach"), json!({})).await;
    assert_eq!(status, StatusCode::OK);
    let (status, _) = c.post(&format!("{path}/resume"), json!({})).await;
    assert_eq!(status, StatusCode::OK);
    let got: Vec<_> = taken()
        .into_iter()
        .map(|(_, b)| b["data"]["action"].clone())
        .collect();
    assert_eq!(got, vec![json!("spun_down"), json!("detached")]);
}

/// A thread's machine with a workspace on cp1, which alice attached to the
/// thread; the fake sidecar's calls start empty, the attach having taken 100.
struct Attached {
    c: Cluster,
    _hosts: (FakeHost, FakeHost),
    machine: Value,
    thread: Uuid,
    calls: ActivityCalls,
    failing: Arc<std::sync::atomic::AtomicBool>,
}

async fn attached_machine(pool: &PgPool) -> Attached {
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
    let (url, calls, failing) = activity_sidecar().await;
    let c = Cluster::with_agents(pool.clone(), None, true, Some(url)).await;
    let (h1, h2) = two_hosts(&c).await;
    let machine = c.running_on_cp1(&h1, "box").await;
    let thread = c.thread().await;
    let attach = format!("/v1/machines/{}/attach", machine["id"].as_str().unwrap());
    let (status, _) = c.post(&attach, json!({ "thread": thread })).await;
    assert_eq!(status, StatusCode::OK);
    calls.lock().unwrap().clear();
    Attached {
        c,
        _hosts: (h1, h2),
        machine,
        thread,
        calls,
        failing,
    }
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn a_persons_deletion_stays_out_of_rollbacks_after_outbox_delivery(pool: PgPool) {
    use anastro_api::cluster::activity::deliver_due;
    use std::sync::atomic::Ordering;

    let a = attached_machine(&pool).await;
    let mid = id_of(&a.machine["id"]);
    a.c.bash_with(&a.machine["id"], json!({ "cmd": "echo saved" }), &[])
        .await;
    // The sidecar is unavailable when the person destroys the machine.
    a.failing.store(true, Ordering::SeqCst);
    let (status, _) =
        a.c.call(
            Method::DELETE,
            &format!("/v1/machines/{mid}"),
            Some(a.c.alice),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    a.failing.store(false, Ordering::SeqCst);
    sqlx::query("update threads.activity_outbox set next_at = now()")
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(deliver_due(&a.c.state).await.unwrap(), 1);
    let at = async |entry| {
        anastro_db::threads::machines_at(&a.c.db, a.thread, Uuid::nil(), 1, entry)
            .await
            .unwrap()
    };
    assert_eq!(at(101).await.len(), 1);
    assert!(at(102).await.is_empty());
    assert!(at(200).await.is_empty());
}

async fn links_of(pool: &PgPool, thread: Uuid, machine: Uuid) -> Vec<(i64, String)> {
    sqlx::query_as(
        "select entry_id, snapshot_id from threads.checkpoint_links \
         where thread_id = $1 and machine_id = $2 order by entry_id",
    )
    .bind(thread)
    .bind(machine)
    .fetch_all(pool)
    .await
    .unwrap()
}

/// The checkpoint links once there are `n`: each is written after the
/// sidecar has answered the call that made its entry.
async fn links_after(pool: &PgPool, thread: Uuid, machine: Uuid, n: usize) -> Vec<(i64, String)> {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        let links = links_of(pool, thread, machine).await;
        if links.len() >= n {
            return links;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out: {n} links"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

async fn until(what: &str, mut f: impl FnMut() -> bool) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while !f() {
        assert!(tokio::time::Instant::now() < deadline, "timed out: {what}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn a_terminal_tells_the_thread_what_it_changed_while_open_and_at_its_end(pool: PgPool) {
    use futures::{SinkExt, StreamExt};
    use tokio_tungstenite::tungstenite::Message;
    let a = attached_machine(&pool).await;
    let mid = id_of(&a.machine["id"]);
    let actions = || {
        let calls = a.calls.lock().unwrap();
        calls.iter().map(|(_, b)| b.clone()).collect::<Vec<_>>()
    };

    let (client, server) = tokio::io::duplex(64 << 10);
    tokio::spawn(anastro_iroh_transport::serve_http(
        server,
        Peer(a.c.alice),
        a.c.api.clone(),
    ));
    let url = format!("ws://anastro/v1/machines/{mid}/terminal?rows=24&cols=80");
    let (mut ws, _) = tokio_tungstenite::client_async(url, client).await.unwrap();
    async fn echoed<S>(ws: &mut tokio_tungstenite::WebSocketStream<S>, n: usize)
    where
        S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
    {
        let mut got = 0;
        while got < n {
            if let Message::Binary(b) = ws.next().await.unwrap().unwrap() {
                got += b.len();
            }
        }
    }

    // Typing, then quiet: checkpointed while the session stays open.
    ws.send(Message::Binary(b"touch a\n".to_vec().into()))
        .await
        .unwrap();
    echoed(&mut ws, 8).await;
    until("a checkpoint while the terminal is open", || {
        !actions().is_empty()
    })
    .await;
    let head = a.c.machine(&a.machine["id"]).await["head"]
        .as_str()
        .unwrap()
        .to_owned();
    let first = actions();
    assert_eq!(first.len(), 1, "{first:?}");
    assert_eq!(first[0]["data"]["action"], "terminal");
    assert_eq!(first[0]["data"]["fs_after"], head.as_str());
    assert_eq!(
        first[0]["text"],
        "alice changed files in machine `box` from a terminal."
    );
    assert_eq!(
        links_after(&pool, a.thread, mid, 1).await,
        vec![(101, head.clone())]
    );

    // Quiet with nothing typed since: no more.
    tokio::time::sleep(Duration::from_millis(800)).await;
    assert_eq!(actions().len(), 1);

    // Typing and leaving at once: the session's end tells it.
    ws.send(Message::Binary(b"touch b\n".to_vec().into()))
        .await
        .unwrap();
    echoed(&mut ws, 8).await;
    ws.send(Message::Binary(b"exit\n".to_vec().into()))
        .await
        .unwrap();
    while !matches!(ws.next().await, Some(Ok(Message::Close(_))) | None) {}
    until("an entry at the session's end", || actions().len() == 2).await;
    let after = a.c.machine(&a.machine["id"]).await["head"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_ne!(after, head);
    assert_eq!(actions()[1]["data"]["fs_before"], head.as_str());
    assert_eq!(
        links_after(&pool, a.thread, mid, 2).await.last(),
        Some(&(102, after))
    );
    tokio::time::sleep(Duration::from_millis(800)).await;
    assert_eq!(actions().len(), 2, "one entry per change");
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn actions_wait_in_the_outbox_while_the_sidecar_is_down_and_arrive_in_order(pool: PgPool) {
    use anastro_api::cluster::activity::{Delivered, deliver, deliver_due};
    use data_encoding::BASE64;
    use std::sync::atomic::Ordering;
    let a = attached_machine(&pool).await;
    let mid = id_of(&a.machine["id"]);
    let path = format!("/v1/machines/{mid}");
    let save = |file: &'static str| {
        let (c, path) = (&a.c, path.clone());
        async move {
            let body = json!({ "content": BASE64.encode(file.as_bytes()) });
            let uri = format!("{path}/files?path={file}");
            let (status, saved) = c.call(Method::PUT, &uri, Some(c.alice), Some(body)).await;
            assert_eq!(status, StatusCode::OK, "{saved}");
            saved["fs_id"].as_str().unwrap().to_owned()
        }
    };
    let queued = || {
        let pool = pool.clone();
        async move {
            sqlx::query_as::<_, (Uuid, i32)>(
                "select id, attempts from threads.activity_outbox order by created_at, id",
            )
            .fetch_all(&pool)
            .await
            .unwrap()
        }
    };
    let due_now = || {
        let pool = pool.clone();
        async move {
            sqlx::query("update threads.activity_outbox set next_at = now()")
                .execute(&pool)
                .await
                .unwrap();
        }
    };

    // The saves happen; their entries wait, the second behind the first.
    a.failing.store(true, Ordering::SeqCst);
    save("a.rs").await;
    let s2 = save("b.rs").await;
    let waiting = queued().await;
    assert_eq!(
        waiting.iter().map(|q| q.1).collect::<Vec<_>>(),
        vec![1, 0],
        "the first was tried at once, the second waits behind it"
    );
    assert!(a.calls.lock().unwrap().is_empty());

    // Still down: the first backs off, and the second isn't tried past it.
    due_now().await;
    assert_eq!(deliver_due(&a.c.state).await.unwrap(), 0);
    let attempts: Vec<_> = queued().await.into_iter().map(|q| q.1).collect();
    assert_eq!(attempts, vec![2, 0]);

    // Back: both arrive in order, and the change that's still the head links.
    a.failing.store(false, Ordering::SeqCst);
    due_now().await;
    assert_eq!(deliver_due(&a.c.state).await.unwrap(), 2);
    let calls = a.calls.lock().unwrap().clone();
    let paths: Vec<_> = calls
        .iter()
        .map(|(_, b)| b["data"]["path"].clone())
        .collect();
    assert_eq!(paths, vec![json!("a.rs"), json!("b.rs")]);
    assert!(queued().await.is_empty());
    assert_eq!(links_of(&pool, a.thread, mid).await, vec![(102, s2)]);

    // Delivered again, as after an answer lost on the way: still one entry.
    let again = anastro_db::threads::PendingActivity {
        id: waiting[1].0,
        thread_id: a.thread,
        machine_id: mid,
        body: json!({ "text": calls[1].1["text"], "data": calls[1].1["data"] }),
        snapshot_id: None,
        attempts: 0,
        created_at: time::OffsetDateTime::now_utc(),
    };
    assert_eq!(deliver(&a.c.state, &again).await, Delivered::Done);
    assert_eq!(a.calls.lock().unwrap().len(), 2);
}

/// An agents sidecar enough for sub-agents (§14.16): threads it's given
/// exist and are idle; one in `answered` has answered.
async fn subagent_sidecar() -> (
    String,
    Arc<std::sync::Mutex<std::collections::HashSet<String>>>,
) {
    use axum::extract::{Path, State};
    use axum::routing::{get, post};
    type Answered = Arc<std::sync::Mutex<std::collections::HashSet<String>>>;
    let answered: Answered = Arc::default();
    fn state(thread: &str) -> Value {
        json!({ "thread_id": thread, "session_id": SESSION, "conversation_id": 1, "status": "idle",
                "pending_approvals": [], "pending_questions": [], "branches": [], "queued": [] })
    }
    let app = Router::new()
        .route(
            "/threads",
            post(|axum::Json(b): axum::Json<Value>| async move {
                axum::Json(state(b["thread_id"].as_str().unwrap()))
            }),
        )
        .route("/threads/{id}", get(|Path(id): Path<String>| async move { axum::Json(state(&id)) }))
        .route("/threads/{id}/submit", post(|| async { axum::Json(json!({ "submission_id": 1 })) }))
        .route(
            "/threads/{id}/entries",
            get(|State(a): State<Answered>, Path(id): Path<String>| async move {
                let entries = if a.lock().unwrap().contains(&id) {
                    vec![json!({ "conversation_id": 1, "entry": { "id": 4, "kind": "pi.assistant",
                        "model": [{ "role": "assistant", "content": [{ "type": "text", "text": "done" }] }] } })]
                } else {
                    Vec::new()
                };
                axum::Json(json!({ "entries": entries }))
            }),
        )
        .with_state(answered.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await });
    (format!("http://{addr}"), answered)
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn sub_agents_get_copies_of_the_parents_machines_and_lent_ones_come_back(pool: PgPool) {
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
    let (url, answered) = subagent_sidecar().await;
    let c = Cluster::with_agents(pool.clone(), None, true, Some(url)).await;
    let (h1, h2) = two_hosts(&c).await;
    let parent = c.thread().await;
    let copied = c
        .create(json!({ "name": "src", "tolerations": [TRUSTED] }))
        .await;
    let lent = c
        .create(json!({ "name": "db", "tolerations": [TRUSTED] }))
        .await;
    c.pass().await;
    for _ in 0..2 {
        h1.heartbeat().await.unwrap();
        h2.heartbeat().await.unwrap();
    }
    for m in [&copied, &lent] {
        assert_eq!(c.machine(&m["id"]).await["state"], "running");
    }
    for m in [&copied, &lent] {
        let (status, _) = c
            .post(
                &format!("/v1/machines/{}/attach", m["id"].as_str().unwrap()),
                json!({ "thread": parent }),
            )
            .await;
        assert_eq!(status, StatusCode::OK);
    }
    // A head to copy from.
    c.bash_with(&copied["id"], json!({ "cmd": "make" }), &[])
        .await;
    let head = c.machine(&copied["id"]).await["head"]
        .as_str()
        .unwrap()
        .to_owned();

    let (status, sub) = c
        .post(
            &format!("/v1/threads/{parent}/subagents"),
            json!({ "task": "migrate the schema", "model": "gpt-5-codex", "lend": ["db"] }),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{sub}");
    let child = sub["thread"]["id"].as_str().unwrap().to_owned();

    // A stopped copy of `src` at its head; `db` itself, lent.
    let (_, mine) = c
        .call(
            Method::GET,
            &format!("/v1/machines?thread={child}"),
            Some(c.alice),
            None,
        )
        .await;
    let mine = mine.as_array().unwrap();
    assert_eq!(mine.len(), 2, "{mine:?}");
    let copy = mine.iter().find(|m| m["id"] != lent["id"]).unwrap();
    assert_ne!(copy["id"], copied["id"]);
    assert_eq!(copy["desired_state"], "stopped");
    assert_eq!(copy["head"], head.as_str());
    assert!(mine.iter().any(|m| m["id"] == lent["id"]));
    assert_eq!(
        c.machine(&copied["id"]).await["thread"],
        parent.to_string(),
        "the original stays"
    );
    assert_eq!(c.machine(&lent["id"]).await["thread"], child.as_str());

    // Done: `db` goes back to the parent; the copy stays the sub-agent's.
    answered.lock().unwrap().insert(child.clone());
    let (_, done) = c
        .call(
            Method::GET,
            &format!("/v1/threads/{parent}/subagents/{child}"),
            Some(c.alice),
            None,
        )
        .await;
    assert_eq!(done["status"], "done", "{done}");
    assert_eq!(done["returned"], json!([lent["id"]]));
    assert_eq!(c.machine(&lent["id"]).await["thread"], parent.to_string());
    assert_eq!(c.machine(&copy["id"]).await["thread"], child.as_str());
    // Asked again, nothing more to give back.
    let (_, again) = c
        .call(
            Method::GET,
            &format!("/v1/threads/{parent}/subagents/{child}"),
            Some(c.alice),
            None,
        )
        .await;
    assert_eq!(again["returned"], json!([]));
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn host_removal_requires_admin_and_drain_and_revokes_enrollment(pool: PgPool) {
    let c = Cluster::new(pool, None).await;
    let key = cp_node(&c.db, "cp1").await;
    let host = c.host("cp1", &key).await;
    let path = "/v1/hosts/cp1";
    let remove = || c.call(Method::DELETE, path, Some(c.alice), None);
    assert_eq!(remove().await.0, StatusCode::CONFLICT, "must cordon first");
    c.post("/v1/hosts/cp1/cordon", json!({})).await;
    for role in ["cluster:viewer", "cluster:operator"] {
        sqlx::query("update auth.users set cluster_role = $1 where id = $2")
            .bind(role)
            .bind(c.alice_id)
            .execute(&c.pool)
            .await
            .unwrap();
        assert_eq!(
            remove().await.0,
            StatusCode::FORBIDDEN,
            "{role} cannot remove a worker"
        );
    }
    sqlx::query("update auth.users set cluster_role = 'cluster:admin' where id = $1")
        .bind(c.alice_id)
        .execute(&c.pool)
        .await
        .unwrap();
    assert_eq!(remove().await.0, StatusCode::NO_CONTENT);
    assert!(
        !anastro_db::auth::identities(&c.db)
            .await
            .unwrap()
            .contains_key(&host.endpoint_id().to_string())
    );
    assert!(
        anastro_db::auth::identities(&c.db)
            .await
            .unwrap()
            .contains_key(&key.public().to_string()),
        "worker removal leaves control-plane membership"
    );
    assert!(
        host.register().await.is_err(),
        "old signed config cannot re-enroll a removed worker"
    );
    assert_eq!(c.events("host.removed").await, 1);
    assert_eq!(
        anastro_db::machines::removed_host_endpoints(&c.db)
            .await
            .unwrap(),
        vec![("cp1".to_owned(), host.endpoint_id().to_string())],
        "each relay receives the removed endpoint from the primary"
    );
    assert_eq!(
        c.post("/v1/hosts/enrollments/cp1", json!({})).await.0,
        StatusCode::NO_CONTENT
    );
    host.register().await.unwrap();
    assert_eq!(c.events("host.admitted").await, 1);
    assert!(
        anastro_db::machines::removed_host_endpoints(&c.db)
            .await
            .unwrap()
            .is_empty()
    );
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn host_removal_never_discards_machine_disks_or_active_moves(pool: PgPool) {
    let c = Cluster::new(pool, None).await;
    let key = cp_node(&c.db, "cp1").await;
    let _host = c.host("cp1", &key).await;
    let m = c.create(json!({"name": "local-disk"})).await;
    c.pass().await;
    c.post("/v1/hosts/cp1/cordon", json!({})).await;
    let remove = || {
        c.call(
            Method::DELETE,
            "/v1/hosts/cp1",
            Some(c.alice),
            Some(json!({"detach_stopped": true})),
        )
    };
    assert_eq!(remove().await.0, StatusCode::CONFLICT);
    sqlx::query(
        "update machines.machines set state = 'stopped', desired_state = 'stopped' where id = $1",
    )
    .bind(m["id"].as_str().unwrap().parse::<Uuid>().unwrap())
    .execute(&c.pool)
    .await
    .unwrap();
    assert_eq!(
        remove().await.0,
        StatusCode::CONFLICT,
        "even explicit detachment cannot discard a local disk"
    );
    assert_eq!(c.events("host.removed").await, 0);
    let key2 = cp_node(&c.db, "cp2").await;
    let _target = c.host("cp2", &key2).await;
    c.post("/v1/hosts/cp2/cordon", json!({})).await;
    sqlx::query("update machines.machines set move_to = (select id from machines.hosts where node = 'cp2') where id = $1")
        .bind(m["id"].as_str().unwrap().parse::<Uuid>().unwrap()).execute(&c.pool).await.unwrap();
    assert_eq!(
        c.call(Method::DELETE, "/v1/hosts/cp2", Some(c.alice), None)
            .await
            .0,
        StatusCode::CONFLICT,
        "a move target cannot be removed even with no owned machines"
    );
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn host_removal_waits_for_leases_then_detaches_durable_stopped_machines(pool: PgPool) {
    let c = Cluster::with_workspaces(pool).await;
    let key = cp_node(&c.db, "cp1").await;
    let h = c.host("cp1", &key).await;
    let m = c.create(json!({"name": "durable"})).await;
    c.pass().await;
    let mid = m["id"].as_str().unwrap().parse::<Uuid>().unwrap();
    let endpoint = h.endpoint_id().to_string();
    // A lease may still be valid after the machine reports stopped.
    sqlx::query(
        "update machines.machines set state = 'stopped', desired_state = 'stopped' where id = $1",
    )
    .bind(mid)
    .execute(&c.pool)
    .await
    .unwrap();
    sqlx::query("insert into dwfs.leases (id, org_id, workspace_id, lineage_id, branch_id, mode, epoch, runner, expires_at) \
        select $1, w.org_id, w.id, w.lineage_id, b.id, 'rw', b.epoch, $2, now() + interval '1 hour' \
        from machines.machines m join dwfs.workspaces w on w.id = m.workspace_id join dwfs.branches b on b.id = m.branch_id where m.id = $3")
        .bind(Uuid::now_v7()).bind(&endpoint).bind(mid).execute(&c.pool).await.unwrap();
    c.post("/v1/hosts/cp1/cordon", json!({})).await;
    let remove = |detach| {
        c.call(
            Method::DELETE,
            "/v1/hosts/cp1",
            Some(c.alice),
            Some(json!({"detach_stopped": detach})),
        )
    };
    assert_eq!(remove(false).await.0, StatusCode::CONFLICT);
    let (status, problem) = remove(true).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert!(
        problem["detail"]
            .as_str()
            .unwrap()
            .contains("live filesystem leases"),
        "{problem}"
    );
    sqlx::query(
        "update dwfs.leases set expires_at = now() - interval '1 second' where runner = $1",
    )
    .bind(&endpoint)
    .execute(&c.pool)
    .await
    .unwrap();
    let snapshot = "a".repeat(64);
    sqlx::query("insert into dwfs.snapshots (id, org_id, lineage_id, workspace_id, branch_id, epoch, state, format_version, manifest_key) \
        select $1, w.org_id, w.lineage_id, w.id, b.id, b.epoch, 'sealed', '1', 'local-manifest' \
        from machines.machines m join dwfs.workspaces w on w.id = m.workspace_id join dwfs.branches b on b.id = m.branch_id where m.id = $2")
        .bind(&snapshot).bind(mid).execute(&c.pool).await.unwrap();
    sqlx::query("update dwfs.branches set head = $1 where id = (select branch_id from machines.machines where id = $2)")
        .bind(&snapshot).bind(mid).execute(&c.pool).await.unwrap();
    let (status, problem) = remove(true).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert!(
        problem["detail"].as_str().unwrap().contains("not portable"),
        "{problem}"
    );
    assert!(
        !c.machine(&m["id"]).await["host"].is_null(),
        "the only checkpoint copy stays attached to its host"
    );
    sqlx::query("update dwfs.snapshots set verified_at = now(), verified_object_size = 0, verified_object_digest = repeat('0', 64), verified_manifest_digest = repeat('0', 64), verified_body_digest = repeat('0', 64), portable_at = now(), state = 'portable' where id = $1")
        .bind(&snapshot)
        .execute(&c.pool)
        .await
        .unwrap();
    assert_eq!(remove(true).await.0, StatusCode::NO_CONTENT);
    let machine = c.machine(&m["id"]).await;
    assert!(machine["host"].is_null());
    assert_eq!(machine["state"], "stopped");
    assert!(
        sqlx::query(
            "update dwfs.leases set expires_at = now() + interval '1 hour' where runner = $1"
        )
        .bind(&endpoint)
        .execute(&c.pool)
        .await
        .is_err(),
        "revoked runners cannot renew expired leases"
    );
    assert!(sqlx::query("insert into dwfs.grants (workspace_id, runner, mode) select workspace_id, $1, 'rw' from machines.machines where id = $2")
        .bind(&endpoint).bind(mid).execute(&c.pool).await.is_err(), "no new grant after revocation");
    sqlx::query("update dwfs.leases set released_at = now() where runner = $1")
        .bind(&endpoint)
        .execute(&c.pool)
        .await
        .unwrap();
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn operational_bridge_enforces_roles_and_preserves_node_errors(pool: PgPool) {
    use axum::{
        Json,
        routing::{get, post},
    };
    let mut c = Cluster::new(pool, None).await;
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("operations.sock");
    let listener = tokio::net::UnixListener::bind(&socket).unwrap();
    let local = Router::new()
        .route("/stores", get(|| async { Json(json!([{"name":"workspaces","provider":"s3","read_only":false,"workspaces":true,"backups":false}])) }))
        .route("/backups", post(|| async { (StatusCode::CONFLICT, Json(json!({"type":"about:blank","title":"Conflict","status":409,"detail":"this node is not the primary"}))) }));
    let task = tokio::spawn(async move {
        axum::serve(listener, local).await.unwrap();
    });
    let mut state = c.state.clone();
    state.node_operations = Some(socket);
    c.api = app(state, ServeOptions { ui_dir: None });
    for role in ["cluster:viewer", "cluster:operator", "cluster:admin"] {
        sqlx::query("update auth.users set cluster_role = $1 where id = $2")
            .bind(role)
            .bind(c.alice_id)
            .execute(&c.pool)
            .await
            .unwrap();
        let (status, stores) = c
            .call(Method::GET, "/v1/operations/stores", Some(c.alice), None)
            .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(stores[0]["name"], "workspaces");
        let (status, p) = c.post("/v1/operations/backups", json!({})).await;
        if role == "cluster:viewer" {
            assert_eq!(status, StatusCode::FORBIDDEN);
        } else {
            assert_eq!(status, StatusCode::CONFLICT);
            assert_eq!(p["detail"], "this node is not the primary");
        }
        assert_eq!(
            c.call(Method::GET, "/v1/operations/secrets", Some(c.alice), None)
                .await
                .0,
            StatusCode::NOT_FOUND
        );
    }
    sqlx::query("update auth.users set cluster_role = null where id = $1")
        .bind(c.alice_id)
        .execute(&c.pool)
        .await
        .unwrap();
    assert_eq!(
        c.call(Method::GET, "/v1/operations/stores", Some(c.alice), None)
            .await
            .0,
        StatusCode::FORBIDDEN
    );
    task.abort();
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn project_machine_defaults_inherit_override_and_require_owner(pool: PgPool) {
    let c = Cluster::new(pool, None).await;
    let path = format!("/v1/projects/{}/machine-defaults", c.project);
    let defaults = json!({"environment": {"kind": "macos"}, "capabilities": ["xcode"]});
    let (status, _) = c
        .call(Method::PUT, &path, Some(c.alice), Some(defaults.clone()))
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    sqlx::query(
        "update auth.project_members set role = 'owner' where project_id = $1 and user_id = $2",
    )
    .bind(c.project)
    .bind(c.alice_id)
    .execute(&c.pool)
    .await
    .unwrap();
    let (status, got) = c
        .call(Method::PUT, &path, Some(c.alice), Some(defaults.clone()))
        .await;
    assert_eq!(status, StatusCode::OK, "{got}");
    assert_eq!(c.get(&path).await, defaults);
    let mac = c.create(json!({"name":"mac"})).await;
    assert_eq!(mac["environment"], json!({"kind":"macos"}));
    assert_eq!(mac["capabilities"], json!(["xcode"]));
    assert_eq!(mac["resources"]["cpus"], 4);
    assert_eq!(mac["resources"]["disk_bytes"], 64_u64 << 30);
    let linux = c
        .create(json!({"environment":{"kind":"base"}, "capabilities":[]}))
        .await;
    assert_eq!(linux["environment"], json!({"kind":"base"}));
    assert_eq!(linux["capabilities"], json!([]));
    let (status, _) = c
        .post(
            "/v1/machines",
            json!({"project":c.project,"environment":{"kind":"macos"},"capabilities":["usb:lab"]}),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _) = c
        .call(
            Method::PUT,
            &path,
            Some(c.alice),
            Some(json!({"capabilities":["invalid capability"]})),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let other = project(&c.pool, "alice", "viewer").await;
    assert_eq!(
        c.get(&format!("/v1/projects/{other}/machine-defaults"))
            .await,
        json!({"environment":null,"capabilities":null})
    );
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn archived_machine_expiry_preserves_kept_reattached_direct_and_unarchived(pool: PgPool) {
    let c = Cluster::new(pool, None).await;
    let t = c.thread().await;
    let direct = c.create(json!({"thread":t})).await;
    let mut made = Vec::new();
    for name in ["expire", "kept", "reattached"] {
        let m = c.create(json!({"name":name, "thread":t})).await;
        let id = Uuid::parse_str(m["id"].as_str().unwrap()).unwrap();
        sqlx::query(
            "update machines.machines set creator_kind = 'thread', creator_id = $2 where id = $1",
        )
        .bind(id)
        .bind(t)
        .execute(&c.pool)
        .await
        .unwrap();
        made.push(id);
    }
    assert!(
        anastro_db::threads::archive(&c.db, t, c.alice_id)
            .await
            .unwrap()
    );
    for id in &made {
        let m = c.machine(&json!(id)).await;
        assert_eq!(m["thread"], Value::Null);
        assert_eq!(m["desired_state"], "stopped");
    }
    let keep_path = format!("/v1/machines/{}/retention", made[1]);
    let (status, kept) = c
        .call(
            Method::PUT,
            &keep_path,
            Some(c.alice),
            Some(json!({"retained":true})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{kept}");
    let next = c.thread().await;
    let (status, _) = c
        .post(
            &format!("/v1/machines/{}/attach", made[2]),
            json!({"thread":next}),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    sqlx::query("update threads.threads set archived_at = now() - interval '8 days' where id = $1")
        .bind(t)
        .execute(&c.pool)
        .await
        .unwrap();
    assert!(
        anastro_db::machines::destroy_archived(&c.db, Duration::from_secs(9 * 86400))
            .await
            .unwrap()
            .is_empty()
    );
    assert!(
        anastro_db::threads::unarchive(&c.db, t, c.alice_id)
            .await
            .unwrap()
    );
    assert!(
        anastro_db::machines::destroy_archived(&c.db, Duration::ZERO)
            .await
            .unwrap()
            .is_empty()
    );
    anastro_db::threads::archive(&c.db, t, c.alice_id)
        .await
        .unwrap();
    sqlx::query("update threads.threads set archived_at = now() - interval '8 days' where id = $1")
        .bind(t)
        .execute(&c.pool)
        .await
        .unwrap();
    let pass = c.pass().await;
    assert_eq!(pass.archive_destroyed, vec![made[0]]);
    assert!(c.pass().await.archive_destroyed.is_empty());
    assert_eq!(c.machine(&direct["id"]).await["desired_state"], "stopped");
    assert_eq!(c.machine(&json!(made[1])).await["desired_state"], "stopped");
    assert_eq!(c.machine(&json!(made[2])).await["thread"], json!(next));
    let (status, _) = c
        .call(
            Method::PUT,
            &format!("/v1/machines/{}/retention", made[0]),
            Some(c.alice),
            Some(json!({"retained":true})),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT);
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn a_snapshot_pin_protects_a_thread_created_machine_from_archive_expiry(pool: PgPool) {
    let c = Cluster::with_workspaces(pool).await;
    let t = c.thread().await;
    let m = c.create(json!({"thread":t})).await;
    let id = Uuid::parse_str(m["id"].as_str().unwrap()).unwrap();
    sqlx::query(
        "update machines.machines set creator_kind = 'thread', creator_id = $2 where id = $1",
    )
    .bind(id)
    .bind(t)
    .execute(&c.pool)
    .await
    .unwrap();
    let snapshot = "ab".repeat(32);
    sqlx::query("insert into dwfs.snapshots (id, org_id, lineage_id, workspace_id, branch_id, epoch, state, format_version, manifest_key) select $1, w.org_id, w.lineage_id, w.id, m.branch_id, 1, 'portable', '1', 'test' from machines.machines m join dwfs.workspaces w on w.id = m.workspace_id where m.id = $2")
        .bind(&snapshot).bind(id).execute(&c.pool).await.unwrap();
    // A new fork still has its source workspace's snapshot as its head.
    // Pinning that head protects the fork before its first own checkpoint.
    let fork = c.create(json!({"thread":t, "from":snapshot})).await;
    let fork_id: Uuid = fork["id"].as_str().unwrap().parse().unwrap();
    sqlx::query("update machines.machines set creator_kind='thread', creator_id=$2 where id=$1")
        .bind(fork_id)
        .bind(t)
        .execute(&c.pool)
        .await
        .unwrap();
    anastro_db::threads::archive(&c.db, t, c.alice_id)
        .await
        .unwrap();
    let mut pin = c.pool.begin().await.unwrap();
    sqlx::query("insert into dwfs.pins (snapshot_id, owner) values ($1, 'user')")
        .bind(&snapshot)
        .execute(&mut *pin)
        .await
        .unwrap();
    // The pin is still uncommitted. Its trigger must lock both the source
    // machine and the fork so expiry cannot race ahead of it.
    assert!(
        tokio::time::timeout(
            Duration::from_secs(2),
            anastro_db::machines::destroy_archived(&c.db, Duration::ZERO)
        )
        .await
        .unwrap()
        .unwrap()
        .is_empty()
    );
    pin.commit().await.unwrap();
    assert!(
        anastro_db::machines::destroy_archived(&c.db, Duration::ZERO)
            .await
            .unwrap()
            .is_empty()
    );
    sqlx::query("delete from dwfs.pins where snapshot_id = $1")
        .bind(snapshot)
        .execute(&c.pool)
        .await
        .unwrap();
    assert_eq!(
        anastro_db::machines::destroy_archived(&c.db, Duration::ZERO)
            .await
            .unwrap(),
        vec![id, fork_id]
    );
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn passthrough_capabilities_are_exclusive_across_passes_and_resumes(pool: PgPool) {
    let config = tempfile::tempdir().unwrap();
    let key = SecretKey::generate();
    let path = config.path().join("config.json");
    std::fs::write(&path, json!({"config":"", "issued_at":0, "signer":"", "signature":"", "endpoints":{"w1":key.public().to_string()}}).to_string()).unwrap();
    let c = Cluster::new(pool, Some(path)).await;
    let mut fake = FakeHost::new("w1", key, c.agent.clone());
    fake.inventory.capabilities = vec!["gpu:cuda".into()];
    let host = c.host_with(fake).await;
    let a = c.create(json!({"name":"first", "capabilities":["gpu:cuda"], "environment":{"kind":"nix","flake":"github:acme/images#cuda"}})).await;
    let b = c.create(json!({"name":"second", "capabilities":["gpu:cuda"], "environment":{"kind":"nix","flake":"github:acme/images#cuda"}})).await;
    assert_eq!(c.pass().await.placed.len(), 1);
    host.heartbeat().await.unwrap();
    host.heartbeat().await.unwrap();
    assert_eq!(c.machine(&b["id"]).await["state"], "pending");
    // A failed machine still belongs to this host and will retry there. Its
    // device cannot be promised to a second VM between retry heartbeats.
    sqlx::query("update machines.machines set state = 'failed' where id = $1")
        .bind(a["id"].as_str().unwrap().parse::<Uuid>().unwrap())
        .execute(&c.pool)
        .await
        .unwrap();
    assert!(c.pass().await.placed.is_empty());
    host.heartbeat().await.unwrap();
    c.post(
        &format!("/v1/machines/{}/spin-down", a["id"].as_str().unwrap()),
        json!({}),
    )
    .await;
    host.heartbeat().await.unwrap();
    host.heartbeat().await.unwrap();
    assert_eq!(c.pass().await.placed.len(), 1);
    host.heartbeat().await.unwrap();
    host.heartbeat().await.unwrap();
    c.post(
        &format!("/v1/machines/{}/resume", a["id"].as_str().unwrap()),
        json!({}),
    )
    .await;
    assert!(
        c.pass().await.placed.is_empty(),
        "a previous host does not let it take a device another machine uses"
    );
    assert_eq!(c.machine(&a["id"]).await["state"], "pending");
    assert_eq!(c.machine(&b["id"]).await["state"], "running");
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn archive_cleanup_catches_up_with_archives_from_older_nodes(pool: PgPool) {
    let c = Cluster::new(pool, None).await;
    let thread = c.thread().await;
    let made = c.create(json!({"thread": thread})).await;
    let direct = c.create(json!({"thread": thread})).await;
    let id = Uuid::parse_str(made["id"].as_str().unwrap()).unwrap();
    sqlx::query(
        "update machines.machines set creator_kind = 'thread', creator_id = $2 where id = $1",
    )
    .bind(id)
    .bind(thread)
    .execute(&c.pool)
    .await
    .unwrap();
    // The old archive operation only changed archived_at and token validity.
    sqlx::query("update threads.threads set archived_at = now() - interval '8 days' where id = $1")
        .bind(thread)
        .execute(&c.pool)
        .await
        .unwrap();
    let pass = c.pass().await;
    assert_eq!(pass.archive_destroyed, vec![id]);
    let direct = c.machine(&direct["id"]).await;
    assert!(direct["thread"].is_null());
    assert_eq!(direct["desired_state"], "stopped");
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn archive_expiry_skips_a_workspace_while_a_pin_commits(pool: PgPool) {
    let c = Cluster::with_workspaces(pool).await;
    let thread = c.thread().await;
    let made = c.create(json!({"thread":thread})).await;
    let id: Uuid = made["id"].as_str().unwrap().parse().unwrap();
    sqlx::query("update machines.machines set creator_kind='thread', creator_id=$2 where id=$1")
        .bind(id)
        .bind(thread)
        .execute(&c.pool)
        .await
        .unwrap();
    let snapshot = "cd".repeat(32);
    sqlx::query("insert into dwfs.snapshots (id, org_id, lineage_id, workspace_id, branch_id, epoch, state, format_version, manifest_key) select $1, w.org_id, w.lineage_id, w.id, m.branch_id, 1, 'portable', '1', 'test' from machines.machines m join dwfs.workspaces w on w.id=m.workspace_id where m.id=$2")
        .bind(&snapshot).bind(id).execute(&c.pool).await.unwrap();
    anastro_db::threads::archive(&c.db, thread, c.alice_id)
        .await
        .unwrap();
    let mut pin = c.pool.begin().await.unwrap();
    sqlx::query("insert into dwfs.pins (snapshot_id, owner) values ($1,'user')")
        .bind(&snapshot)
        .execute(&mut *pin)
        .await
        .unwrap();
    assert!(
        anastro_db::machines::destroy_archived(&c.db, Duration::ZERO)
            .await
            .unwrap()
            .is_empty()
    );
    pin.commit().await.unwrap();
    assert!(
        anastro_db::machines::destroy_archived(&c.db, Duration::ZERO)
            .await
            .unwrap()
            .is_empty()
    );
    assert_ne!(c.machine(&made["id"]).await["desired_state"], "destroyed");
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn user_snapshot_pins_are_project_scoped_and_owned(pool: PgPool) {
    let c = Cluster::with_workspaces(pool.clone()).await;
    let (host, _) = two_hosts(&c).await;
    let m = c.running_on_cp1(&host, "pinned").await;
    let path = format!("/v1/machines/{}", m["id"].as_str().unwrap());
    let (status, checkpoint) = c.post(&format!("{path}/checkpoint"), json!({})).await;
    assert_eq!(status, StatusCode::OK, "{checkpoint}");
    let snapshot = checkpoint["fs_id"].as_str().unwrap();
    let pin = format!("{path}/pins/{snapshot}");
    let (status, body) = c
        .call(
            Method::PUT,
            &pin,
            Some(c.alice),
            Some(json!({"note":"release"})),
        )
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    assert_eq!(c.get(&format!("{path}/pins")).await[0]["note"], "release");
    let (status, _) = c.call(Method::DELETE, &pin, None, None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, _) = c
        .call(
            Method::PUT,
            &format!("{path}/pins/{}", "00".repeat(32)),
            Some(c.alice),
            Some(json!({})),
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = c.call(Method::DELETE, &pin, Some(c.alice), None).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert_eq!(c.get(&format!("{path}/pins")).await, json!([]));
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn workstation_takeover_fences_hosts_and_revoked_users(pool: PgPool) {
    use anastro_api_types::dwfs::LeaseMode;
    use dwfs_control::catalog::{self, LeaseTiming, Target};
    let c = Cluster::with_workspaces(pool.clone()).await;
    let (host, _) = two_hosts(&c).await;
    let m = c.running_on_cp1(&host, "workstation").await;
    let id = m["id"].as_str().unwrap();
    let branch: Uuid = m["branch"].as_str().unwrap().parse().unwrap();
    let path = format!("/v1/machines/{id}/mount/writable");
    let body = json!({"confirmation":format!("take over {id}")});
    assert_eq!(
        c.call(
            Method::PUT,
            &path,
            Some(c.alice),
            Some(json!({"confirmation":"yes"}))
        )
        .await
        .0,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(c.machine(&m["id"]).await["desired_state"], "running");
    let (status, r) = c
        .call(Method::PUT, &path, Some(c.alice), Some(body.clone()))
        .await;
    assert_eq!(status, StatusCode::OK, "{r}");
    assert_eq!(r["ready"], false);
    assert_eq!(
        c.post(&format!("/v1/machines/{id}/resume"), json!({}))
            .await
            .0,
        StatusCode::CONFLICT
    );
    assert_eq!(
        c.call(
            Method::DELETE,
            &format!("/v1/machines/{id}"),
            Some(c.alice),
            None
        )
        .await
        .0,
        StatusCode::CONFLICT
    );
    host.heartbeat().await.unwrap();
    host.heartbeat().await.unwrap();
    let (status, r) = c
        .call(Method::PUT, &path, Some(c.alice), Some(body.clone()))
        .await;
    assert_eq!(status, StatusCode::OK, "{r}");
    assert_eq!(r["ready"], true);
    let mut conn = c.db.write().await.unwrap();
    // The scheduler's preexisting grant cannot bypass the reservation.
    let host_runner: String =
        sqlx::query_scalar("select endpoint_id from machines.hosts where id=$1")
            .bind(m["host"].as_str().unwrap().parse::<Uuid>().unwrap())
            .fetch_one(&mut *conn)
            .await
            .unwrap();
    // Expiry of the former writer does not make its sealed head safe to mount.
    // Match host removal's Portable guard, including the direct lease endpoint.
    let sealed = "71".repeat(32);
    sqlx::query("insert into dwfs.snapshots(id,org_id,lineage_id,workspace_id,branch_id,epoch,state,format_version,manifest_key) select $2,w.org_id,w.lineage_id,w.id,b.id,b.epoch,'sealed','1','unuploaded' from dwfs.branches b join dwfs.workspaces w on w.id=b.workspace_id where b.id=$1")
        .bind(branch).bind(&sealed).execute(&mut *conn).await.unwrap();
    sqlx::query("update dwfs.branches set head=$2 where id=$1")
        .bind(branch)
        .bind(&sealed)
        .execute(&mut *conn)
        .await
        .unwrap();
    sqlx::query("update dwfs.leases set expires_at=now()-interval '1 second',released_at=null where branch_id=$1 and mode='rw'")
        .bind(branch).execute(&mut *conn).await.unwrap();
    let (status, waiting) = c
        .call(Method::PUT, &path, Some(c.alice), Some(body.clone()))
        .await;
    assert_eq!(status, StatusCode::OK, "{waiting}");
    assert_eq!(waiting["ready"], false);
    assert!(
        catalog::acquire_lease(
            &mut conn,
            &c.alice.to_string(),
            &Target::Branch(branch),
            LeaseMode::Rw,
            LeaseTiming::default()
        )
        .await
        .is_err()
    );
    sqlx::query("update dwfs.snapshots set verified_at=now(),verified_object_size=0,verified_object_digest=repeat('0',64),verified_manifest_digest=repeat('0',64),verified_body_digest=repeat('0',64),portable_at=now(),state='portable' where id=$1")
        .bind(&sealed)
        .execute(&mut *conn)
        .await
        .unwrap();
    let (status, ready) = c
        .call(Method::PUT, &path, Some(c.alice), Some(body.clone()))
        .await;
    assert_eq!(status, StatusCode::OK, "{ready}");
    assert_eq!(ready["ready"], true);
    assert!(
        catalog::acquire_lease(
            &mut conn,
            &host_runner,
            &Target::Branch(branch),
            LeaseMode::Rw,
            LeaseTiming::default()
        )
        .await
        .is_err()
    );
    let device = c.alice.to_string();
    let lease = catalog::acquire_lease(
        &mut conn,
        &device,
        &Target::Branch(branch),
        LeaseMode::Rw,
        LeaseTiming::default(),
    )
    .await
    .unwrap();
    assert!(catalog::current(&mut conn, &lease).await.unwrap());
    assert_eq!(
        c.call(Method::DELETE, &path, Some(c.alice), None).await.0,
        StatusCode::CONFLICT
    );
    // A reservation grants only this live branch, never all branches in the workspace.
    let other = catalog::create_workspace(&mut conn, lease.org, "other")
        .await
        .unwrap();
    assert!(
        catalog::acquire_lease(
            &mut conn,
            &device,
            &Target::Branch(other.branch),
            LeaseMode::Rw,
            LeaseTiming::default()
        )
        .await
        .is_err()
    );
    sqlx::query("update auth.project_members set role='viewer' where project_id=$1 and user_id=$2")
        .bind(c.project)
        .bind(c.alice_id)
        .execute(&mut *conn)
        .await
        .unwrap();
    assert!(
        catalog::held_lease(&mut conn, &device, lease.id, true)
            .await
            .is_err()
    );
    assert!(!catalog::current(&mut conn, &lease).await.unwrap());
    assert!(
        catalog::renew_lease(&mut conn, &device, lease.id, LeaseTiming::default())
            .await
            .is_err()
    );
    // Expiry fences the writer but does not discard its journal. Resume needs a clean close.
    sqlx::query("update dwfs.workstation_mounts set expires_at=now()-interval '1 second'")
        .execute(&mut *conn)
        .await
        .unwrap();
    sqlx::query("update auth.project_members set role='editor' where project_id=$1 and user_id=$2")
        .bind(c.project)
        .bind(c.alice_id)
        .execute(&mut *conn)
        .await
        .unwrap();
    catalog::release_lease(&mut conn, &device, lease.id)
        .await
        .unwrap();
    assert_eq!(
        c.post(&format!("/v1/machines/{id}/resume"), json!({}))
            .await
            .0,
        StatusCode::CONFLICT
    );
    assert!(
        catalog::acquire_lease(
            &mut conn,
            &host_runner,
            &Target::Branch(branch),
            LeaseMode::Rw,
            LeaseTiming::default()
        )
        .await
        .is_err(),
        "expiry cannot bypass the interrupted workstation writer"
    );
    let stale = sqlx::query("update machines.machines set desired_state='running' where id=$1")
        .bind(id.parse::<Uuid>().unwrap())
        .execute(&mut *conn)
        .await
        .unwrap_err();
    assert_eq!(
        stale.as_database_error().unwrap().code().as_deref(),
        Some("55000")
    );
    // The same device can recover after expiry, but another host cannot resume it.
    let (status, ready) = c.call(Method::PUT, &path, Some(c.alice), Some(body)).await;
    assert_eq!(status, StatusCode::OK, "{ready}");
    assert_eq!(ready["ready"], true);
    assert_eq!(
        c.call(Method::DELETE, &path, Some(c.alice), None).await.0,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        c.post(&format!("/v1/machines/{id}/resume"), json!({}))
            .await
            .0,
        StatusCode::OK
    );
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn workstation_reservations_require_editor_and_current_device(pool: PgPool) {
    let c = Cluster::with_workspaces(pool.clone()).await;
    let m = c.create(json!({"name":"reserved"})).await;
    let id = m["id"].as_str().unwrap();
    let path = format!("/v1/machines/{id}/mount/writable");
    let body = json!({"confirmation":format!("take over {id}")});
    let stranger = SecretKey::generate().public();
    let mut tx = pool.begin().await.unwrap();
    let bob = anastro_db::auth::create_user(&mut tx, "bob", None)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    anastro_db::auth::enroll_device(
        &c.db,
        bob,
        &stranger.to_string(),
        "test",
        None,
        false,
        &serde_json::json!({}),
    )
    .await
    .unwrap();
    assert_eq!(
        c.call(Method::PUT, &path, Some(stranger), Some(body.clone()))
            .await
            .0,
        StatusCode::FORBIDDEN
    );
    sqlx::query("update auth.project_members set role='viewer' where project_id=$1 and user_id=$2")
        .bind(c.project)
        .bind(c.alice_id)
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(
        c.call(Method::PUT, &path, Some(c.alice), Some(body.clone()))
            .await
            .0,
        StatusCode::FORBIDDEN
    );
    sqlx::query("update auth.project_members set role='editor' where project_id=$1 and user_id=$2")
        .bind(c.project)
        .bind(c.alice_id)
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(
        c.call(Method::PUT, &path, Some(c.alice), Some(body.clone()))
            .await
            .0,
        StatusCode::OK
    );
    let bob: Uuid = sqlx::query_scalar("select id from auth.users where name='bob'")
        .fetch_one(&pool)
        .await
        .unwrap();
    sqlx::query("insert into auth.project_members(project_id,user_id,role) values($1,$2,'editor')")
        .bind(c.project)
        .bind(bob)
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(
        c.call(Method::PUT, &path, Some(stranger), Some(body))
            .await
            .0,
        StatusCode::CONFLICT
    );
    assert_eq!(
        c.call(Method::DELETE, &path, Some(stranger), None).await.0,
        StatusCode::CONFLICT
    );
    assert_eq!(
        c.call(Method::DELETE, &path, Some(c.alice), None).await.0,
        StatusCode::NO_CONTENT
    );
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn archived_cleanup_waits_for_workstation_recovery(pool: PgPool) {
    use dwfs_control::catalog::{self, LeaseTiming, Target};
    let c = Cluster::with_workspaces(pool).await;
    let thread = c.thread().await;
    let m = c
        .create(json!({"thread":thread,"name":"recover-before-expiry"}))
        .await;
    let id: Uuid = m["id"].as_str().unwrap().parse().unwrap();
    let branch: Uuid = m["branch"].as_str().unwrap().parse().unwrap();
    sqlx::query("update machines.machines set creator_kind='thread',creator_id=$2,desired_state='stopped',state='stopped' where id=$1")
        .bind(id).bind(thread).execute(&c.pool).await.unwrap();
    let path = format!("/v1/machines/{id}/mount/writable");
    assert_eq!(
        c.call(
            Method::PUT,
            &path,
            Some(c.alice),
            Some(json!({"confirmation":format!("take over {id}")}))
        )
        .await
        .0,
        StatusCode::OK
    );
    let mut conn = c.db.write().await.unwrap();
    let runner = c.alice.to_string();
    let lease = catalog::acquire_lease(
        &mut conn,
        &runner,
        &Target::Branch(branch),
        anastro_api_types::dwfs::LeaseMode::Rw,
        LeaseTiming::default(),
    )
    .await
    .unwrap();
    catalog::release_lease(&mut conn, &runner, lease.id)
        .await
        .unwrap();
    sqlx::query("update dwfs.workstation_mounts set expires_at=now()-interval '1 second' where machine_id=$1").bind(id).execute(&mut *conn).await.unwrap();
    drop(conn);
    anastro_db::threads::archive(&c.db, thread, c.alice_id)
        .await
        .unwrap();
    assert!(
        anastro_db::machines::destroy_archived(&c.db, Duration::ZERO)
            .await
            .unwrap()
            .is_empty()
    );
    assert_ne!(c.machine(&m["id"]).await["desired_state"], "destroyed");
    sqlx::query("update dwfs.workstation_mounts set closed_at=now() where machine_id=$1")
        .bind(id)
        .execute(&c.pool)
        .await
        .unwrap();
    assert_eq!(
        anastro_db::machines::destroy_archived(&c.db, Duration::ZERO)
            .await
            .unwrap(),
        [id]
    );
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn threads_everyone_settled_long_enough_are_archived(pool: PgPool) {
    let c = Cluster::new(pool, None).await;
    let thread = c.thread().await;
    let attached = c.create(json!({"thread": thread})).await;
    sqlx::query("update threads.threads set created_at = now() - interval '30 days' where id = $1")
        .bind(thread)
        .execute(&c.pool)
        .await
        .unwrap();
    let mut tx = c.pool.begin().await.unwrap();
    let bob = anastro_db::auth::create_user(&mut tx, "bob", None)
        .await
        .unwrap();
    // Not a member: their state of it doesn't count.
    let carol = anastro_db::auth::create_user(&mut tx, "carol", None)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    sqlx::query(
        "insert into auth.project_members (project_id, user_id, role) values ($1, $2, 'viewer')",
    )
    .bind(c.project)
    .bind(bob)
    .execute(&c.pool)
    .await
    .unwrap();
    let set = |user: Uuid, sql: &'static str| {
        let pool = c.pool.clone();
        async move {
            sqlx::query("insert into threads.thread_user_state (user_id, thread_id) values ($1, $2) on conflict do nothing")
                .bind(user)
                .bind(thread)
                .execute(&pool)
                .await
                .unwrap();
            sqlx::query(sqlx::AssertSqlSafe(format!(
                "update threads.thread_user_state set {sql} where user_id = $1 and thread_id = $2"
            )))
            .bind(user)
            .bind(thread)
            .execute(&pool)
            .await
            .unwrap();
        }
    };
    let after = Duration::from_secs(14 * 24 * 3600);
    let due = || anastro_db::threads::archive_settled(&c.db, after);

    set(c.alice_id, "settled_at = now() - interval '20 days'").await;
    set(bob, "auto_settle = false").await;
    set(carol, "auto_settle = false").await;
    assert_eq!(due().await.unwrap(), None, "bob never lets it settle");

    set(bob, "auto_settle = true, pinned_at = now()").await;
    assert_eq!(due().await.unwrap(), None, "bob pinned it");

    set(
        bob,
        "pinned_at = null, snoozed_until = now() + interval '1 day'",
    )
    .await;
    assert_eq!(due().await.unwrap(), None, "bob snoozed it");

    set(bob, "snoozed_until = null").await;
    // Inactive this long, a thread left to auto-settle counts as settled;
    // settling it by hand counts from then.
    set(
        c.alice_id,
        "auto_settle = false, settled_at = now() - interval '3 days'",
    )
    .await;
    assert_eq!(due().await.unwrap(), None, "alice settled it too recently");

    set(c.alice_id, "settled_at = now() - interval '20 days'").await;
    assert_eq!(due().await.unwrap(), Some(thread));
    assert_eq!(due().await.unwrap(), None, "archived once");
    let t = anastro_db::threads::get(&c.db, thread)
        .await
        .unwrap()
        .unwrap();
    assert!(t.archived_at.is_some());
    let m = c.machine(&attached["id"]).await;
    assert!(m["thread"].is_null());
    assert_eq!(m["desired_state"], "stopped");
}
