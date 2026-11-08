//! The machine control plane end to end on real Postgres (`just test`):
//! `apid`'s cluster API and `anastro/agent/1`, `schedd`'s passes, and fake
//! host agents in process (§16.3), every step driven by the test.

use std::sync::Arc;
use std::time::Duration;

use anastro_api::{AppState, ServeOptions, agent, app};
use anastro_db::{Db, PgPool};
use anastro_fakehost::{FakeHost, FakeLink, Script};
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
    pool: PgPool,
    db: Db,
    api: Router,
    agent: Router,
    link: FakeLink,
    /// A project member with `editor`.
    alice: EndpointId,
    project: Uuid,
}

impl Cluster {
    async fn new(pool: PgPool, node_config: Option<std::path::PathBuf>) -> Self {
        let db = Db::from(pool.clone());
        let alice = SecretKey::generate().public();
        anastro_db::auth::bootstrap_admin(&db, "alice", &alice.to_string())
            .await
            .unwrap();
        let project = project(&pool, "alice", "editor").await;
        let link = FakeLink::default();
        let state = AppState {
            db: Some(db.clone()),
            hosts: Some(Arc::new(link.clone())),
            node_config,
            ..Default::default()
        };
        Self {
            api: app(state.clone(), ServeOptions { ui_dir: None }),
            agent: agent::app(state),
            pool,
            db,
            link,
            alice,
            project,
        }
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
        let mut req = Request::builder().method(method).uri(path);
        if body.is_some() {
            req = req.header("content-type", "application/json");
        }
        if let Some(accept) = accept {
            req = req.header("accept", accept);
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
    let thread = Uuid::now_v7();
    let attach = format!("/v1/machines/{}/attach", id.as_str().unwrap());
    let (status, m) = c.post(&attach, json!({ "thread": thread })).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(m["thread"], json!(thread));
    let (status, _) = c.post(&attach, json!({ "thread": Uuid::now_v7() })).await;
    assert_eq!(status, StatusCode::CONFLICT, "held by another thread");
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
        StatusCode::NOT_FOUND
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
    c.post(
        &format!("{path}/attach"),
        json!({ "thread": Uuid::now_v7() }),
    )
    .await;
    let (status, _) = c
        .post(
            &format!("{path}/attach"),
            json!({ "thread": Uuid::now_v7(), "force": true }),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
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
    ws.close(None).await.ok();
}
