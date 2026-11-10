//! Rebalancing (§9.6 step 6) end to end on real Postgres (`just test`):
//! `apid`'s cluster API, `schedd`'s passes and fake host agents in process,
//! every step driven by the test. Its own binary, so `machines.rs` doesn't
//! hold more test databases open at once.

use std::sync::Arc;

use anastro_api::{AppState, ServeOptions, agent, app};
use anastro_db::{Db, PgPool};
use anastro_fakehost::{FakeHost, FakeLink};
use anastro_iroh_transport::{EndpointId, Peer, SecretKey};
use anastro_scheduler::Options;
use axum::Router;
use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tower::ServiceExt;
use uuid::Uuid;

const TRUSTED: &str = "controlplane:trusted-only";

struct Cluster {
    pool: PgPool,
    db: Db,
    api: Router,
    agent: Router,
    link: FakeLink,
    alice: EndpointId,
    project: Uuid,
}

impl Drop for Cluster {
    fn drop(&mut self) {
        self.link.clear();
    }
}

impl Cluster {
    /// With the filesystem on: machines get workspaces, so they can move.
    async fn with_workspaces(pool: PgPool) -> Self {
        let db = Db::from(pool.clone());
        let alice = SecretKey::generate().public();
        anastro_db::auth::bootstrap_admin(&db, "alice", &alice.to_string())
            .await
            .unwrap();
        let (user,): (Uuid,) = sqlx::query_as("select id from auth.users where name = 'alice'")
            .fetch_one(&pool)
            .await
            .unwrap();
        let (org, project) = (Uuid::now_v7(), Uuid::now_v7());
        sqlx::query("insert into auth.orgs (id, name) values ($1, 'acme')")
            .bind(org)
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("insert into auth.projects (id, org_id, name) values ($1, $2, 'api')")
            .bind(project)
            .bind(org)
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query(
            "insert into auth.project_members (project_id, user_id, role) values ($1, $2, 'editor')",
        )
        .bind(project)
        .bind(user)
        .execute(&pool)
        .await
        .unwrap();
        let link = FakeLink::default();
        let state = AppState {
            db: Some(db.clone()),
            hosts: Some(Arc::new(link.clone())),
            workspaces: true,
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

    async fn host_with(&self, host: FakeHost) -> FakeHost {
        host.register().await.unwrap();
        self.link.add(&host);
        host
    }

    async fn call(&self, method: Method, path: &str, body: Option<Value>) -> (StatusCode, Value) {
        let mut req = Request::builder().method(method).uri(path);
        if body.is_some() {
            req = req.header("content-type", "application/json");
        }
        let mut req = req
            .body(body.map_or(Body::empty(), |b| Body::from(b.to_string())))
            .unwrap();
        req.extensions_mut().insert(Peer(self.alice));
        let res = self.api.clone().oneshot(req).await.unwrap();
        let status = res.status();
        let bytes = res.into_body().collect().await.unwrap().to_bytes();
        (status, serde_json::from_slice(&bytes).unwrap_or_default())
    }

    async fn post(&self, path: &str, body: Value) -> (StatusCode, Value) {
        self.call(Method::POST, path, Some(body)).await
    }

    async fn get(&self, path: &str) -> Value {
        let (status, body) = self.call(Method::GET, path, None).await;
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

async fn cp_node(db: &Db, name: &str) -> SecretKey {
    let key = SecretKey::generate();
    anastro_db::auth::register_node(db, name, &key.public().to_string())
        .await
        .unwrap();
    key
}

fn id_of(v: &Value) -> Uuid {
    v.as_str().unwrap().parse().unwrap()
}

/// Hosts on converged nodes, each `(node, migration group, Cloud
/// Hypervisor)`, with room for eight 2-CPU, 4 GiB machines.
async fn hosts_like(c: &Cluster, nodes: &[(&str, &str, &str)]) -> Vec<FakeHost> {
    let mut hosts = Vec::new();
    for (node, group, hypervisor) in nodes {
        let key = cp_node(&c.db, node).await;
        let mut h = FakeHost::new(node, key, c.agent.clone())
            .with_dwfs(c.db.clone())
            .with_capacity(16, 32 << 30);
        h.inventory.migration_group = (*group).into();
        h.inventory.hypervisor = (*hypervisor).into();
        hosts.push(c.host_with(h).await);
    }
    hosts
}

impl Cluster {
    /// Machines called `names`, running on `host`.
    async fn running_on(&self, host: &FakeHost, names: &[&str]) -> Vec<Uuid> {
        let mut ids = Vec::new();
        for name in names {
            let m = self
                .create(json!({ "name": name, "tolerations": [TRUSTED] }))
                .await;
            ids.push(id_of(&m["id"]));
        }
        self.pass().await;
        host.heartbeat().await.unwrap();
        host.heartbeat().await.unwrap();
        for id in &ids {
            let m = self.machine(&json!(id.to_string())).await;
            assert_eq!(
                (&m["node"], &m["state"]),
                (&json!(host.node), &json!("running"))
            );
        }
        ids
    }

    async fn rebalance(&self, body: Value) -> Value {
        let (status, r) = self.post("/v1/hosts/rebalance", body).await;
        assert_eq!(status, StatusCode::OK, "{r}");
        r
    }

    async fn rebalance_now(&self, r: &Value) -> Value {
        self.get(&format!(
            "/v1/hosts/rebalance/{}",
            r["id"].as_str().unwrap()
        ))
        .await
    }

    async fn on_hosts(&self) -> Vec<(String, u64)> {
        self.get("/v1/hosts")
            .await
            .as_array()
            .unwrap()
            .iter()
            .map(|h| {
                (
                    h["node"].as_str().unwrap().to_owned(),
                    h["machines"].as_u64().unwrap(),
                )
            })
            .collect()
    }
}

/// Live-move what `from` was asked to send: done, at its next heartbeat.
async fn land(from: &FakeHost) -> Vec<Uuid> {
    from.heartbeat().await.unwrap();
    let ids: Vec<Uuid> = from.live_moves().into_keys().collect();
    for id in &ids {
        from.finish_live_move(*id, 50).await.unwrap();
    }
    from.heartbeat().await.unwrap();
    ids
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn rebalancing_evens_out_hosts_parallel_at_a_time(pool: PgPool) {
    let c = Cluster::with_workspaces(pool).await;
    let hosts = hosts_like(&c, &[("cp1", "g", "fake")]).await;
    let ids = c
        .running_on(&hosts[0], &["m1", "m2", "m3", "m4", "m5", "m6"])
        .await;
    let more = hosts_like(&c, &[("cp2", "g", "fake"), ("cp3", "g", "fake")]).await;
    for h in &more {
        h.heartbeat().await.unwrap();
    }

    // 24 GiB over three 32 GiB hosts: 8 each. Two at a time off cp1.
    let r = c.rebalance(json!({})).await;
    assert!(r["finished_at"].is_null(), "{r}");
    let pass = c.pass().await;
    assert_eq!(pass.rebalancing.len(), 2, "{pass:?}");
    assert_eq!(pass.moving.len(), 2, "they begin at once: {pass:?}");
    let mut targets: Vec<Uuid> = pass.rebalancing.iter().map(|(_, t)| *t).collect();
    targets.sort();
    let mut want = vec![more[0].host_id().unwrap(), more[1].host_id().unwrap()];
    want.sort();
    assert_eq!(targets, want, "the emptiest hosts");
    let again = c.rebalance(json!({})).await;
    assert_eq!(again["id"], r["id"], "one at a time");
    assert_eq!(again["moving"].as_array().unwrap().len(), 2, "{again}");
    assert_eq!(again["planned"].as_array().unwrap().len(), 2, "{again}");
    assert_eq!(again["planned"][0]["from"], "cp1");
    assert!(c.pass().await.rebalancing.is_empty(), "parallel = 2");

    assert_eq!(land(&hosts[0]).await.len(), 2);
    for h in &more {
        h.heartbeat().await.unwrap();
    }
    let pass = c.pass().await;
    assert_eq!(pass.rebalancing.len(), 2, "{pass:?}");
    assert_eq!(land(&hosts[0]).await.len(), 2);
    c.pass().await;
    let done = c.rebalance_now(&r).await;
    assert!(!done["finished_at"].is_null(), "{done}");
    assert_eq!(done["moved"].as_array().unwrap().len(), 4, "{done}");
    assert!(done["moving"].as_array().unwrap().is_empty());
    assert!(done["planned"].as_array().unwrap().is_empty());
    assert_eq!(
        c.on_hosts().await,
        [("cp1".into(), 2), ("cp2".into(), 2), ("cp3".into(), 2)]
    );
    for id in ids {
        let m = c.machine(&json!(id.to_string())).await;
        assert_eq!(m["state"], "running", "{m}");
    }
    assert_eq!(c.events("hosts.rebalanced").await, 1);

    // Balanced now: another moves nothing.
    let r = c.rebalance(json!({})).await;
    assert_ne!(r["id"], done["id"]);
    let pass = c.pass().await;
    assert!(
        pass.rebalancing.is_empty() && pass.moving.is_empty(),
        "{pass:?}"
    );
    let r = c.rebalance_now(&r).await;
    assert!(!r["finished_at"].is_null(), "{r}");
    assert!(r["moved"].as_array().unwrap().is_empty());
    assert!(r["note"].is_null());
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn rebalancing_keeps_to_migration_groups_versions_and_busy_machines(pool: PgPool) {
    let c = Cluster::with_workspaces(pool).await;
    let v54 = "cloud-hypervisor v54.0";
    let hosts = hosts_like(&c, &[("cp1", "g", v54)]).await;
    let ids = c.running_on(&hosts[0], &["a", "b", "c", "d"]).await;
    let others = hosts_like(
        &c,
        &[
            ("cp2", "other", v54),
            ("cp3", "g", "cloud-hypervisor v53.0"),
        ],
    )
    .await;
    for h in &others {
        h.heartbeat().await.unwrap();
    }

    // Another CPU, or an older Cloud Hypervisor: nowhere to go.
    let r = c.rebalance(json!({})).await;
    let pass = c.pass().await;
    assert!(pass.rebalancing.is_empty(), "{pass:?}");
    let r = c.rebalance_now(&r).await;
    assert!(!r["finished_at"].is_null(), "{r}");

    // A rollout's, with `rebalance = false`: nothing moves.
    let cp4 = hosts_like(&c, &[("cp4", "g", "cloud-hypervisor v55.0")]).await;
    cp4[0].heartbeat().await.unwrap();
    let r = c.rebalance(json!({ "after_rollout": true })).await;
    assert_eq!(r["after_rollout"], true);
    let off = Options {
        rebalance: false,
        ..Options::default()
    };
    let pass = anastro_scheduler::pass(&c.db, &off).await.unwrap();
    assert!(pass.rebalancing.is_empty(), "{pass:?}");
    let r = c.rebalance_now(&r).await;
    assert_eq!(r["note"], "[machines.drain] rebalance is off", "{r}");

    // A newer one in its group takes two, 8 GiB each (cp3 can take
    // nothing). Not `a`, whose bash call is under way, nor `b` once its
    // moves fail: `d` instead.
    sqlx::query(
        "insert into machines.bash_runs (id, machine_id, idempotency_key, command, commit, status) \
         values ($1, $2, 'k', 'sleep 600', false, 'running')",
    )
    .bind(Uuid::now_v7())
    .bind(ids[0])
    .execute(&c.pool)
    .await
    .unwrap();
    let r = c.rebalance(json!({})).await;
    let pass = c.pass().await;
    let to = cp4[0].host_id().unwrap();
    assert_eq!(pass.rebalancing, [(ids[1], to), (ids[2], to)], "{pass:?}");
    for _ in 0..2 {
        hosts[0].heartbeat().await.unwrap();
        hosts[0].fail_live_move(ids[1], "boom").unwrap();
        hosts[0].heartbeat().await.unwrap();
        c.pass().await;
    }
    let now = c.rebalance_now(&r).await;
    assert_eq!(now["skipped"][0]["name"], "b", "{now}");
    assert!(
        now["skipped"][0]["reason"]
            .as_str()
            .unwrap()
            .contains("boom"),
        "{now}"
    );
    let b = c.machine(&json!(ids[1].to_string())).await;
    assert_eq!(
        (&b["node"], &b["state"], &b["moving"]),
        (&json!("cp1"), &json!("running"), &Value::Null),
        "{b}"
    );
    let names = |v: &Value| -> Vec<String> {
        v.as_array()
            .unwrap()
            .iter()
            .map(|m| m["name"].as_str().unwrap().to_owned())
            .collect()
    };
    assert_eq!(names(&now["moving"]), ["c", "d"], "{now}");
    assert_eq!(land(&hosts[0]).await, [ids[2], ids[3]]);
    c.pass().await;
    let now = c.rebalance_now(&r).await;
    assert!(!now["finished_at"].is_null(), "{now}");
    assert_eq!(names(&now["moved"]), ["c", "d"], "{now}");
    assert_eq!(now["moved"][0]["to"], "cp4");
    assert_eq!(
        c.on_hosts().await,
        [
            ("cp1".into(), 2),
            ("cp2".into(), 0),
            ("cp3".into(), 0),
            ("cp4".into(), 2)
        ]
    );
    assert_eq!(c.machine(&json!(ids[0].to_string())).await["node"], "cp1");
}
