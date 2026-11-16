//! Draining a node of its machines (§9.6): `anastroctl cluster host drain`, and the
//! drain `apply --reboot`, `upgrade` and `reset` put before each node they
//! reboot, with the uncordon once it's back.

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use anastro_api_types::machines::{Host, HostDrain, HostRebalance, HostState};
use anastro_api_types::{ActiveConfig, NodeInfo};
use anastro_config::{Config, OnNoCapacity, Role};
use anastro_iroh_transport::Method;
use anyhow::{Context as _, bail};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use crate::remote::Session;

/// The cluster API, as a drain calls it.
pub(crate) trait Api {
    async fn cluster(
        &self,
        method: Method,
        path: &str,
        body: Option<&Value>,
    ) -> anyhow::Result<Value>;
}

impl Api for Session {
    async fn cluster(
        &self,
        method: Method,
        path: &str,
        body: Option<&Value>,
    ) -> anyhow::Result<Value> {
        self.call(None, method, path, body).await
    }
}

async fn call<T: DeserializeOwned>(
    api: &impl Api,
    method: Method,
    path: &str,
    body: Option<&Value>,
) -> anyhow::Result<T> {
    let v = api.cluster(method, path, body).await?;
    serde_json::from_value(v).with_context(|| format!("decoding the response to {path}"))
}

/// How to drain a host.
#[derive(Debug, Clone)]
pub struct Options {
    /// Move its machines gracefully rather than live.
    pub graceful: bool,
    /// What can't live-move moves gracefully, and what has no room anywhere
    /// is stopped.
    pub allow_stop: bool,
    /// Wait until it runs no machines, rather than return once the moves
    /// are asked for.
    pub wait: bool,
    /// How long to wait.
    pub timeout: Duration,
    /// How often to ask how far it got.
    pub poll: Duration,
}

/// Drain `host`, reporting each machine as it moves or what it waits for,
/// until it runs none. Past `timeout`, fails naming the machines holding it.
pub async fn drain(api: &impl Api, host: &str, opts: &Options) -> anyhow::Result<HostDrain> {
    let deadline = Instant::now() + opts.timeout;
    let mut said = BTreeMap::new();
    let body = json!({ "graceful": opts.graceful, "allow_stop": opts.allow_stop });
    loop {
        // Idempotent: each call reports what's left.
        let d: HostDrain = call(
            api,
            Method::POST,
            &format!("/v1/hosts/{host}/drain"),
            Some(&body),
        )
        .await?;
        for (id, name, line) in holding(&d) {
            if said.get(&id) != Some(&line) {
                println!("{name}: {line}");
                said.insert(id, line);
            }
        }
        if d.moving.is_empty() && d.unmovable.is_empty() || !opts.wait {
            return Ok(d);
        }
        if Instant::now() >= deadline {
            let left: Vec<String> = holding(&d)
                .into_iter()
                .map(|(_, name, line)| format!("{name} ({line})"))
                .collect();
            bail!(
                "{}: {} machines still on it after {}: {}",
                d.host.node,
                left.len(),
                humantime::format_duration(opts.timeout),
                left.join(", ")
            );
        }
        tokio::time::sleep(opts.poll).await;
    }
}

/// What each machine still on the host is doing.
fn holding(d: &HostDrain) -> Vec<(uuid::Uuid, String, String)> {
    let moving = d.moving.iter().map(|m| {
        let mv = m.moving.as_ref();
        let live = mv.is_some_and(|v| v.live);
        let line = match (
            mv.and_then(|v| v.to.as_deref()),
            mv.and_then(|v| v.waiting.as_deref()),
        ) {
            (_, Some(w)) => format!("waiting: {w}"),
            (Some(to), None) if live => format!("live-moving to {to}"),
            (Some(to), None) => format!("moving to {to}"),
            (None, None) => "moving".into(),
        };
        (m.id, m.name.clone(), line)
    });
    let stuck = d.unmovable.iter().map(|u| {
        (
            u.machine,
            u.name.clone(),
            format!("can't move: {}", u.reason),
        )
    });
    moving.chain(stuck).collect()
}

/// What a rollout needs to know to drain a node: from the config it runs.
#[derive(Debug, Clone)]
pub struct Settings {
    /// It runs a host agent.
    pub worker: bool,
    /// `[machines.drain] timeout`.
    pub timeout: Duration,
    /// `[machines.drain] on_no_capacity = "stop"`: `schedd` stops what the
    /// drain has no room for.
    pub stop: bool,
    /// `[machines.drain] rebalance`: even the hosts out after the last node.
    pub rebalance: bool,
}

impl Settings {
    pub fn of(cfg: &Config) -> anyhow::Result<Self> {
        let drain = &cfg.machines.drain;
        Ok(Self {
            worker: cfg
                .node
                .as_ref()
                .is_some_and(|n| n.roles.contains(&Role::Worker)),
            timeout: humantime::parse_duration(&drain.timeout)
                .with_context(|| format!("machines.drain.timeout {:?}", drain.timeout))?,
            stop: drain.on_no_capacity == OnNoCapacity::Stop,
            rebalance: drain.rebalance,
        })
    }

    /// From the config `node` runs.
    pub async fn of_node(session: &Session, node: &str) -> anyhow::Result<Self> {
        let active: ActiveConfig = session
            .call_node(Some(node), Method::GET, "/v1/config", None)
            .await?;
        let cfg: Config = anastro_config::from_stored(&active.config)
            .with_context(|| format!("{node}: reading the config it runs"))?;
        Self::of(&cfg)
    }
}

/// The drains of a rollout: one before each node it reboots (§9.6).
#[derive(Debug, Clone)]
pub struct Rollout {
    /// `--allow-stop`.
    pub allow_stop: bool,
    /// How often to look.
    pub poll: Duration,
    /// How long a host agent has to register again once its node is back.
    pub host_back: Duration,
    /// The cluster is one node, as the client file has it: there's nowhere
    /// to move machines, nor need to ask the cluster API.
    pub only_node: bool,
    /// The nodes drained so far, in order.
    pub drained: Vec<String>,
    /// The last drained node's settings, for the rebalance after the last.
    pub settings: Option<Settings>,
}

/// Whether a node was drained, and so is to be uncordoned.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[must_use]
pub enum Drained {
    Yes,
    /// It runs no host agent, or is the cluster's only node.
    No,
}

impl Rollout {
    pub fn new(session: &Session, allow_stop: bool) -> Self {
        Self {
            allow_stop,
            poll: Duration::from_secs(2),
            host_back: Duration::from_secs(300),
            only_node: session.context().nodes.len() <= 1,
            drained: Vec::new(),
            settings: None,
        }
    }

    /// Steps 1–3 of §9.6 for `node`, before it reboots: cordon it and move
    /// its machines off, waiting for room up to the drain's `timeout`. A node
    /// without a host agent needs nothing; on the cluster's only node there's
    /// nowhere to move them, and it isn't drained. A drain that doesn't
    /// finish fails naming what's holding it, and leaves the node cordoned.
    pub async fn before_reboot(
        &mut self,
        api: &impl Api,
        node: &str,
        settings: &Settings,
    ) -> anyhow::Result<Drained> {
        if !settings.worker {
            return Ok(Drained::No);
        }
        let only = || {
            println!(
                "{node}: the cluster's only node: its machines have nowhere to move, so they're saved across the reboot and restored after"
            );
            Ok(Drained::No)
        };
        if self.only_node {
            return only();
        }
        let hosts: Vec<Host> = call(api, Method::GET, "/v1/hosts", None)
            .await
            .with_context(|| format!("{node}: finding its host to drain it"))?;
        if !hosts.iter().any(|h| h.node == node) {
            return Ok(Drained::No);
        }
        let nodes: Vec<NodeInfo> = call(api, Method::GET, "/v1/cluster/nodes", None).await?;
        let mut names: Vec<&str> = hosts
            .iter()
            .map(|h| h.node.as_str())
            .chain(nodes.iter().map(|n| n.name.as_str()))
            .collect();
        names.sort_unstable();
        names.dedup();
        if names.len() <= 1 {
            return only();
        }
        println!("{node}: draining");
        let opts = Options {
            graceful: false,
            allow_stop: self.allow_stop,
            wait: true,
            timeout: settings.timeout,
            poll: self.poll,
        };
        drain(api, node, &opts).await.map_err(|e| {
            let hint = if self.allow_stop || settings.stop {
                ""
            } else {
                " (--allow-stop moves what can't live-move gracefully, and stops what has no room)"
            };
            e.context(format!(
                "{node}: the drain didn't finish, so it isn't rebooted and the rollout stops here; \
                 it stays cordoned until `anastroctl cluster host uncordon {node}`{hint}"
            ))
        })?;
        println!("{node}: drained");
        self.drained.push(node.to_owned());
        self.settings = Some(settings.clone());
        Ok(Drained::Yes)
    }

    /// Step 5 of §9.6, once `node` is back from its reboot: wait for its host
    /// agent to register again and uncordon it.
    pub async fn after_reboot(
        &self,
        api: &impl Api,
        node: &str,
        drained: Drained,
    ) -> anyhow::Result<()> {
        if drained == Drained::No {
            return Ok(());
        }
        let deadline = Instant::now() + self.host_back;
        // A heartbeat after the first one seen here comes from the host
        // agent the node started on this boot: the one before went down
        // with it.
        let mut first = None;
        loop {
            let host: Host = call(api, Method::GET, &format!("/v1/hosts/{node}"), None).await?;
            let seen = *first.get_or_insert(host.last_heartbeat);
            if host.state == HostState::Ready && host.last_heartbeat > seen {
                break;
            }
            if Instant::now() >= deadline {
                bail!(
                    "{node}: back, but its host agent didn't register again within {}; \
                     it stays cordoned until `anastroctl cluster host uncordon {node}`",
                    humantime::format_duration(self.host_back)
                );
            }
            tokio::time::sleep(self.poll).await;
        }
        uncordon(api, node).await
    }

    /// Take back a node drained for a reboot that didn't happen.
    pub async fn cancel(&self, api: &impl Api, node: &str, drained: Drained) {
        if drained == Drained::Yes
            && let Err(e) = uncordon(api, node).await
        {
            eprintln!("{node}: uncordoning: {e:#}");
        }
    }

    /// Reboot `node` drained (§9.6): drain it, then `request` the reboot,
    /// which says whether the node is rebooting; then `back` waits for it to
    /// come back, and once its host agent has too, it's uncordoned. A node
    /// that wasn't asked to reboot after all, or refused, is uncordoned right
    /// away; one that didn't come back stays cordoned.
    pub async fn reboot<T>(
        &mut self,
        api: &impl Api,
        node: &str,
        settings: &Settings,
        request: impl AsyncFnOnce() -> anyhow::Result<(T, bool)>,
        back: impl AsyncFnOnce(&T) -> anyhow::Result<()>,
    ) -> anyhow::Result<T> {
        let drained = self.before_reboot(api, node, settings).await?;
        let (out, rebooting) = match request().await {
            Ok(r) => r,
            Err(e) => {
                self.cancel(api, node, drained).await;
                return Err(e);
            }
        };
        if !rebooting {
            self.cancel(api, node, drained).await;
            return Ok(out);
        }
        back(&out).await.map_err(|e| {
            if drained == Drained::Yes {
                e.context(format!(
                    "{node} stays cordoned until `anastroctl cluster host uncordon {node}`"
                ))
            } else {
                e
            }
        })?;
        self.after_reboot(api, node, drained).await?;
        Ok(out)
    }

    /// After the last node, step 6 of §9.6: with `[machines.drain]
    /// rebalance`, even out the hosts the drains moved machines onto, waiting
    /// up to the drain's `timeout`. The nodes are done by then, so a
    /// rebalance that fails or runs out of time is only warned about.
    pub async fn finish(&self, api: &impl Api) -> anyhow::Result<()> {
        let Some(settings) = self.settings.as_ref().filter(|s| s.rebalance) else {
            return Ok(());
        };
        println!("rebalancing the hosts");
        if let Err(e) = rebalance(api, true, Some(settings.timeout), self.poll).await {
            eprintln!(
                "warning: {e:#}; the rollout is done, and the rebalance carries on \
                 (`anastroctl cluster host rebalance` follows it)"
            );
        }
        Ok(())
    }
}

/// Rebalance the hosts (§9.6 step 6, `POST /v1/hosts/rebalance`), printing
/// each move as it goes, and with `wait`, wait up to that long for it to
/// finish (an error after), asking every `poll`. A rollout asks with
/// `after_rollout`: then `schedd` moves nothing if `[machines.drain]
/// rebalance = false`. Asking while a rebalance is under way follows that one.
pub async fn rebalance(
    api: &impl Api,
    after_rollout: bool,
    wait: Option<Duration>,
    poll: Duration,
) -> anyhow::Result<HostRebalance> {
    let body = json!({ "after_rollout": after_rollout });
    let mut r: HostRebalance = call(api, Method::POST, "/v1/hosts/rebalance", Some(&body)).await?;
    let deadline = wait.map(|w| Instant::now() + w);
    let mut said = BTreeMap::new();
    loop {
        let lines = r
            .moving
            .iter()
            .map(|m| (m, format!("live-moving from {} to {}", m.from, m.to)))
            .chain(
                r.moved
                    .iter()
                    .map(|m| (m, format!("moved from {} to {}", m.from, m.to))),
            )
            .chain(r.skipped.iter().map(|m| {
                let why = m.reason.as_deref().unwrap_or("");
                (m, format!("stays on {}: {why}", m.from))
            }));
        for (m, line) in lines {
            if said.get(&m.machine) != Some(&line) {
                println!("{}: {line}", m.name);
                said.insert(m.machine, line);
            }
        }
        if r.finished_at.is_some() {
            match (&r.note, r.moved.len()) {
                (Some(note), _) => println!("rebalance: nothing moved ({note})"),
                (None, 0) => println!("rebalance: the hosts are balanced; nothing moved"),
                (None, n) => println!("rebalance: done, {n} machines moved"),
            }
            return Ok(r);
        }
        let Some(deadline) = deadline else {
            println!(
                "rebalance: {} machines moving, {} more planned",
                r.moving.len(),
                r.planned.len()
            );
            return Ok(r);
        };
        if Instant::now() >= deadline {
            bail!(
                "the rebalance didn't finish within {}: {} machines moving, {} more planned",
                humantime::format_duration(wait.unwrap_or_default()),
                r.moving.len(),
                r.planned.len()
            );
        }
        tokio::time::sleep(poll).await;
        r = call(
            api,
            Method::GET,
            &format!("/v1/hosts/rebalance/{}", r.id),
            None,
        )
        .await?;
    }
}

async fn uncordon(api: &impl Api, node: &str) -> anyhow::Result<()> {
    let _: Host = call(
        api,
        Method::POST,
        &format!("/v1/hosts/{node}/uncordon"),
        None,
    )
    .await?;
    println!("{node}: uncordoned");
    Ok(())
}

/// Rollouts' drains against `apid`'s cluster API, `schedd`'s passes and fake
/// host agents in one process, on real Postgres (`just test`), as an
/// operator key calls them.
#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    use anastro_api::{AppState, ServeOptions, agent, app};
    use anastro_db::{Db, PgPool};
    use anastro_fakehost::{FakeHost, FakeLink};
    use anastro_iroh_transport::{EndpointId, Peer, SecretKey};
    use axum::Router;
    use axum::body::Body;
    use axum::http::Request;
    use http_body_util::BodyExt;
    use tower::ServiceExt;
    use uuid::Uuid;

    use super::*;

    const TRUSTED: &str = "controlplane:trusted-only";

    /// The cluster API as one peer calls it.
    struct As {
        api: Router,
        peer: EndpointId,
    }

    impl Api for As {
        async fn cluster(
            &self,
            method: Method,
            path: &str,
            body: Option<&Value>,
        ) -> anyhow::Result<Value> {
            let mut req = Request::builder()
                .method(method)
                .uri(path)
                .header("content-type", "application/json")
                .body(body.map_or(Body::empty(), |b| Body::from(b.to_string())))?;
            req.extensions_mut().insert(Peer(self.peer));
            let res = self.api.clone().oneshot(req).await?;
            let status = res.status();
            let bytes = res.into_body().collect().await?.to_bytes();
            if !status.is_success() {
                bail!("{path}: {status}: {}", String::from_utf8_lossy(&bytes));
            }
            Ok(serde_json::from_slice(&bytes).unwrap_or_default())
        }
    }

    struct Cluster {
        db: Db,
        agent: Router,
        /// The operator key a rollout connects with.
        operator: As,
        /// A project editor.
        alice: As,
        project: Uuid,
        _operators: tokio::sync::watch::Sender<anastro_iroh_transport::EndpointSet>,
    }

    impl Cluster {
        async fn new(pool: PgPool) -> Self {
            let db = Db::from(pool.clone());
            let alice = SecretKey::generate().public();
            anastro_db::auth::bootstrap_admin(&db, "alice", &alice.to_string())
                .await
                .unwrap();
            let project = project(&pool).await;
            let operator = SecretKey::generate().public();
            let (keys, operators) =
                tokio::sync::watch::channel(Arc::new([operator].into_iter().collect()));
            let state = AppState {
                db: Some(db.clone()),
                hosts: Some(Arc::new(FakeLink::default())),
                workspaces: true,
                operators: Some(operators),
                ..Default::default()
            };
            let api = app(state.clone(), ServeOptions { ui_dir: None });
            Self {
                db,
                agent: agent::app(state),
                operator: As {
                    api: api.clone(),
                    peer: operator,
                },
                alice: As { api, peer: alice },
                project,
                _operators: keys,
            }
        }

        /// A converged node's host agent.
        async fn host(&self, node: &str, cpus: u32) -> FakeHost {
            let key = SecretKey::generate();
            anastro_db::auth::register_node(&self.db, node, &key.public().to_string())
                .await
                .unwrap();
            let host = FakeHost::new(node, key, self.agent.clone())
                .with_dwfs(self.db.clone())
                .with_capacity(cpus, u64::from(cpus) << 31);
            host.register().await.unwrap();
            host
        }

        async fn create(&self, name: &str) -> Uuid {
            let m = self
                .alice
                .cluster(
                    Method::POST,
                    "/v1/machines",
                    Some(
                        &json!({ "project": self.project, "name": name, "tolerations": [TRUSTED] }),
                    ),
                )
                .await
                .unwrap();
            m["id"].as_str().unwrap().parse().unwrap()
        }

        async fn machine(&self, id: Uuid) -> Value {
            self.alice
                .cluster(Method::GET, &format!("/v1/machines/{id}"), None)
                .await
                .unwrap()
        }

        async fn host_of(&self, node: &str) -> Host {
            call(
                &self.operator,
                Method::GET,
                &format!("/v1/hosts/{node}"),
                None,
            )
            .await
            .unwrap()
        }

        /// Wait for `machine` to run on `node`.
        async fn runs_on(&self, machine: Uuid, node: &str) {
            for _ in 0..500 {
                let m = self.machine(machine).await;
                if m["state"] == "running" && m["node"] == node {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            panic!(
                "{machine} doesn't run on {node}: {}",
                self.machine(machine).await
            );
        }
    }

    async fn project(pool: &PgPool) -> Uuid {
        let (user,): (Uuid,) = sqlx::query_as("select id from auth.users where name = 'alice'")
            .fetch_one(pool)
            .await
            .unwrap();
        let (org, project) = (Uuid::now_v7(), Uuid::now_v7());
        sqlx::query("insert into auth.orgs (id, name) values ($1, 'acme')")
            .bind(org)
            .execute(pool)
            .await
            .unwrap();
        sqlx::query("insert into auth.projects (id, org_id, name) values ($1, $2, 'api')")
            .bind(project)
            .bind(org)
            .execute(pool)
            .await
            .unwrap();
        sqlx::query(
            "insert into auth.project_members (project_id, user_id, role) values ($1, $2, 'editor')",
        )
        .bind(project)
        .bind(user)
        .execute(pool)
        .await
        .unwrap();
        project
    }

    /// Keep `schedd` and the host agents going, live moves finishing as
    /// soon as they're asked for.
    fn drive(db: Db, hosts: Vec<FakeHost>) -> tokio::task::JoinHandle<()> {
        tokio::spawn(async move {
            loop {
                anastro_scheduler::pass(&db, &anastro_scheduler::Options::default())
                    .await
                    .unwrap();
                for h in hosts.iter().filter(|h| !h.is_down()) {
                    h.heartbeat().await.unwrap();
                    for m in h.live_moves().into_keys() {
                        h.finish_live_move(m, 50).await.ok();
                    }
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
    }

    fn rollout(allow_stop: bool) -> Rollout {
        Rollout {
            allow_stop,
            poll: Duration::from_millis(20),
            host_back: Duration::from_secs(10),
            only_node: false,
            drained: Vec::new(),
            settings: None,
        }
    }

    fn worker(timeout: Duration) -> Settings {
        Settings {
            worker: true,
            timeout,
            stop: false,
            rebalance: true,
        }
    }

    /// §9.6 steps 1–5: the node is rebooted only once it runs no machines,
    /// they keep running on the other host, and it's uncordoned once its
    /// host agent is back.
    #[sqlx::test(migrator = "anastro_db::MIGRATOR")]
    async fn a_rollout_drains_each_node_before_its_reboot(pool: PgPool) {
        let c = Cluster::new(pool).await;
        let h1 = c.host("cp1", 8).await;
        let h2 = c.host("cp2", 8).await;
        // Both on cp1.
        call::<Host>(&c.operator, Method::POST, "/v1/hosts/cp2/cordon", None)
            .await
            .unwrap();
        let driving = drive(c.db.clone(), vec![h1.clone(), h2.clone()]);
        let machines = [c.create("a").await, c.create("b").await];
        for m in machines {
            c.runs_on(m, "cp1").await;
        }
        call::<Host>(&c.operator, Method::POST, "/v1/hosts/cp2/uncordon", None)
            .await
            .unwrap();
        // The operator key reaches nothing else of the cluster API.
        assert!(
            c.operator
                .cluster(Method::GET, &format!("/v1/machines/{}", machines[0]), None)
                .await
                .is_err()
        );

        let mut r = rollout(false);
        let rebooted = AtomicBool::new(false);
        r.reboot(
            &c.operator,
            "cp1",
            &worker(Duration::from_secs(10)),
            async || {
                let host = c.host_of("cp1").await;
                assert!(host.cordoned);
                assert_eq!(host.machines, 0, "drained before it reboots");
                for m in machines {
                    let m = c.machine(m).await;
                    assert_eq!(
                        (&m["node"], &m["state"]),
                        (&json!("cp2"), &json!("running"))
                    );
                    assert_eq!(m["last_move"]["live"], true, "{m}");
                }
                h1.kill();
                rebooted.store(true, Ordering::SeqCst);
                Ok(((), true))
            },
            async |_| {
                assert!(c.host_of("cp1").await.cordoned, "cordoned while it's away");
                tokio::time::sleep(Duration::from_millis(100)).await;
                h1.revive();
                h1.register().await?;
                Ok(())
            },
        )
        .await
        .unwrap();
        assert!(rebooted.load(Ordering::SeqCst));
        let host = c.host_of("cp1").await;
        assert!(!host.cordoned, "uncordoned once it's back");
        assert_eq!(host.state, HostState::Ready);
        assert_eq!(r.drained, ["cp1"]);
        for m in machines {
            assert_eq!(
                c.machine(m).await["node"],
                "cp2",
                "they stay where they went"
            );
        }

        // A reboot that's refused uncordons the node right away.
        let err = r
            .reboot(
                &c.operator,
                "cp2",
                &worker(Duration::from_secs(10)),
                async || -> anyhow::Result<((), bool)> { bail!("refused") },
                async |_| unreachable!(),
            )
            .await
            .unwrap_err();
        assert_eq!(err.to_string(), "refused");
        assert!(!c.host_of("cp2").await.cordoned);
        for m in machines {
            c.runs_on(m, "cp1").await;
        }
        driving.abort();
    }

    /// A drain that can't finish within `timeout` halts the rollout before
    /// the reboot, naming the machine holding it; `--allow-stop` stops it.
    #[sqlx::test(migrator = "anastro_db::MIGRATOR")]
    async fn a_drain_that_runs_out_of_time_halts_the_rollout(pool: PgPool) {
        let c = Cluster::new(pool).await;
        let h1 = c.host("cp1", 8).await;
        // No room for a 2-CPU machine.
        let h2 = c.host("cp2", 1).await;
        let driving = drive(c.db.clone(), vec![h1.clone(), h2.clone()]);
        let m = c.create("big").await;
        c.runs_on(m, "cp1").await;

        let mut r = rollout(false);
        let err = r
            .reboot(
                &c.operator,
                "cp1",
                &worker(Duration::from_millis(300)),
                async || -> anyhow::Result<((), bool)> { panic!("rebooted undrained") },
                async |_| unreachable!(),
            )
            .await
            .unwrap_err();
        let msg = format!("{err:#}");
        assert!(msg.contains("the rollout stops here"), "{msg}");
        assert!(msg.contains("big (waiting: no host has room"), "{msg}");
        assert!(msg.contains("--allow-stop"), "{msg}");
        assert!(c.host_of("cp1").await.cordoned, "it stays cordoned");
        assert_eq!(c.machine(m).await["state"], "running", "nothing stopped");
        assert!(r.drained.is_empty());

        let mut r = rollout(true);
        r.reboot(
            &c.operator,
            "cp1",
            &worker(Duration::from_secs(10)),
            async || {
                assert_eq!(c.machine(m).await["desired_state"], "stopped");
                Ok(((), false))
            },
            async |_| unreachable!(),
        )
        .await
        .unwrap();
        assert!(!c.host_of("cp1").await.cordoned, "no reboot after all");
        driving.abort();
    }

    /// No drain on a node without a host agent, nor on the cluster's only
    /// node, where there's nowhere to move its machines.
    #[sqlx::test(migrator = "anastro_db::MIGRATOR")]
    async fn nodes_with_nowhere_to_drain_to_reboot_as_they_are(pool: PgPool) {
        let c = Cluster::new(pool).await;
        let h1 = c.host("cp1", 8).await;
        let driving = drive(c.db.clone(), vec![h1.clone()]);
        let m = c.create("solo").await;
        c.runs_on(m, "cp1").await;

        let mut r = rollout(false);
        for settings in [
            worker(Duration::from_millis(100)),
            Settings {
                worker: false,
                ..worker(Duration::from_millis(100))
            },
        ] {
            r.reboot(
                &c.operator,
                "cp1",
                &settings,
                async || {
                    assert!(!c.host_of("cp1").await.cordoned);
                    Ok(((), true))
                },
                async |_| Ok(()),
            )
            .await
            .unwrap();
        }
        assert!(r.drained.is_empty());
        assert_eq!(c.machine(m).await["node"], "cp1");
        driving.abort();
    }

    /// §9.6 step 6: after the last node, the rollout evens out the hosts
    /// its drains piled machines onto, with `[machines.drain] rebalance`.
    #[sqlx::test(migrator = "anastro_db::MIGRATOR")]
    async fn a_rollout_rebalances_after_its_last_node(pool: PgPool) {
        let c = Cluster::new(pool).await;
        let h1 = c.host("cp1", 8).await;
        let h2 = c.host("cp2", 8).await;
        call::<Host>(&c.operator, Method::POST, "/v1/hosts/cp2/cordon", None)
            .await
            .unwrap();
        let driving = drive(c.db.clone(), vec![h1.clone(), h2.clone()]);
        let machines = [
            c.create("a").await,
            c.create("b").await,
            c.create("c").await,
        ];
        for m in machines {
            c.runs_on(m, "cp1").await;
        }
        call::<Host>(&c.operator, Method::POST, "/v1/hosts/cp2/uncordon", None)
            .await
            .unwrap();
        let rebalances = async || -> i64 {
            sqlx::query_scalar("select count(*) from machines.rebalances")
                .fetch_one(c.db.pool())
                .await
                .unwrap()
        };

        // Nothing drained: nothing to even out.
        let mut r = rollout(false);
        r.finish(&c.operator).await.unwrap();
        assert_eq!(rebalances().await, 0);

        // cp1's drain puts all three on cp2; one goes back after.
        r.reboot(
            &c.operator,
            "cp1",
            &worker(Duration::from_secs(10)),
            async || Ok(((), true)),
            async |_| Ok(()),
        )
        .await
        .unwrap();
        for m in machines {
            c.runs_on(m, "cp2").await;
        }
        r.finish(&c.operator).await.unwrap();
        let mut on = BTreeMap::new();
        for m in machines {
            let m = c.machine(m).await;
            assert_eq!(m["state"], "running", "{m}");
            *on.entry(m["node"].as_str().unwrap().to_owned())
                .or_insert(0) += 1;
        }
        assert_eq!(on, [("cp1".to_owned(), 1), ("cp2".to_owned(), 2)].into());
        assert_eq!(rebalances().await, 1);

        // With `rebalance = false` it isn't asked for.
        r.settings.as_mut().unwrap().rebalance = false;
        r.finish(&c.operator).await.unwrap();
        assert_eq!(rebalances().await, 1);
        driving.abort();
    }
}
