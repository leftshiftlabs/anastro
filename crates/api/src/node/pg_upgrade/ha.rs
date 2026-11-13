//! Major upgrades of a Patroni cluster (§6.5), with single mode's state and
//! replication. Green is a second Patroni cluster on every node, under a scope
//! and data directory of its own named for its WAL-G prefix
//! (`<cluster>-pg18-<started>`), on 5433 with its REST API on 8009
//! (`patroni-other.service`). The first node's green bootstraps it and leads
//! it: it's given blue's roles and schema and subscribes to blue's leader; the
//! others join it and copy from it.
//!
//! `anastroctl` runs a cutover across the nodes, a step each: every node
//! pauses `apid` (writes, and reads with them: each node's Postgres restarts);
//! one turns blue read-only, waits for green to catch up and copies the
//! sequences; every node restarts both Patronis swapped, green on 5432 under
//! `patroni.service`, blue on 5433; green, leading again, takes writes once a
//! slot keeps them for blue; every node's `apid` repoints and resumes; and
//! blue's leader subscribes to that slot. A rollback runs the same steps the
//! other way, dropping green; `finish` drops blue.

use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use anastro_api_types::{
    PgUpgradeCutover, PgUpgradePhase, PgUpgradePlan, PgUpgradeRequest, PgUpgradeStatus,
    PgUpgradeStep, PgUpgradeStepRequest, PgUpgradeStepResult, Problem, VerifyCheck,
};
use anastro_config::Config;
use anastro_db::{MIGRATION_LOCK, MIGRATIONS_SETTING, control};
use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use serde_json::{Value, json};
use time::OffsetDateTime;
use tokio::process::Command;
use tokio::sync::Mutex;
use utoipa_axum::{router::OpenApiRouter, routes};

use super::{
    Direction, MAX_WRITE_PAUSE, OTHER_PORT, PORT, Upgrade, bin, conflict, free_bytes, names, read,
    restart_machined, write,
};
use crate::ApiError;
use crate::node::NodeState;
use crate::node::backup::{self, Backups, backups, internal, output};
use crate::node::postgres::{self, Postgres};
use crate::node::restore::{systemctl, wipe_dcs};
use crate::node::services::{self, Layout, PATRONI, PATRONI_OTHER, patroni_pgdata, patroni_ports};

/// `apid`'s pause, held between the steps of a cutover; dropping it resumes
/// `apid`. A cutover that doesn't come back for it within a minute does.
static PAUSED: Mutex<Option<(u64, control::Client)>> = Mutex::const_new(None);
static PAUSES: AtomicU64 = AtomicU64::new(0);
const PAUSE_LIMIT: Duration = Duration::from_secs(60);

/// The other major's Patroni cluster while an upgrade is under way: its major
/// and WAL-G prefix. Green before a cutover, blue after.
pub(in crate::node) fn other(layout: &Layout) -> Option<(u32, Option<String>)> {
    let u = read(layout).upgrade?;
    Some(match u.phase {
        PgUpgradePhase::Replicating => (u.to, Some(u.to_prefix)),
        PgUpgradePhase::CutOver => (u.from, u.from_prefix),
    })
}

pub(super) fn on(state: &NodeState) -> bool {
    state.config.config().is_some_and(|c| services::ha(&c))
}

pub(super) fn router() -> OpenApiRouter<NodeState> {
    OpenApiRouter::new().routes(routes!(upgrade_step))
}

/// One node's part of a Patroni cluster's cutover or rollback, which
/// `anastroctl` runs on every node in turn.
#[utoipa::path(
    post,
    path = "/v1/postgres/upgrade/step",
    tag = "postgres",
    operation_id = "pg_upgrade_step",
    extensions(("x-roles" = json!(["cluster:admin"]))),
    request_body = PgUpgradeStepRequest,
    responses(
        (status = 200, body = PgUpgradeStepResult),
        (status = 409, description = "Single mode, or the upgrade isn't where the step needs it", body = Problem),
        (status = 503, description = "A Patroni cluster or apid didn't do its part in time", body = Problem),
    )
)]
async fn upgrade_step(
    State(state): State<NodeState>,
    Json(req): Json<PgUpgradeStepRequest>,
) -> Result<Json<PgUpgradeStepResult>, ApiError> {
    tokio::spawn(async move { step(&state, req).await })
        .await
        .map_err(internal)?
        .map(Json)
}

/// What the steps need: the node's Patroni and the cluster's superuser, to
/// reach any member's Postgres over the private network.
struct Ha<'a> {
    state: &'a NodeState,
    cfg: Config,
    layout: &'a Layout,
    b: &'a Backups,
    http: &'a reqwest::Client,
    ip: String,
    peers: Vec<(String, String)>,
    password: String,
}

/// A member of a Patroni cluster, as its DCS has it.
#[derive(Debug, Clone, PartialEq)]
struct Member {
    name: String,
    host: String,
    port: u16,
    role: String,
    state: String,
}

impl Member {
    fn leads(&self) -> bool {
        self.role == "leader" && self.state == "running"
    }

    fn up(&self) -> bool {
        matches!(self.state.as_str(), "running" | "streaming")
    }
}

fn setup(state: &NodeState) -> Result<Ha<'_>, ApiError> {
    let cfg = state
        .config
        .config()
        .ok_or_else(crate::node::config::no_config)?;
    let layout = state
        .layout
        .as_deref()
        .ok_or_else(|| conflict("machined doesn't manage this node's Postgres"))?;
    let b = backups(state)?;
    let Postgres::Patroni { http, .. } = &state.postgres else {
        return Err(conflict("Patroni isn't set up on this node yet"));
    };
    let plan = services::plan(&cfg, layout).map_err(internal)?;
    let ip = plan
        .ip
        .ok_or_else(|| internal("no private address"))?
        .to_string();
    let password = std::fs::read_to_string(layout.secrets_dir.join("postgres/superuser"))
        .map_err(internal)?
        .trim_end()
        .to_owned();
    Ok(Ha {
        state,
        cfg,
        layout,
        b,
        http,
        ip,
        peers: plan.peers,
        password,
    })
}

impl Ha<'_> {
    /// This node's Patroni: the cluster writes go to, or the other.
    fn api(&self, other: bool) -> String {
        format!("http://{}:{}", self.ip, patroni_ports(other).1)
    }

    async fn members(&self, other: bool) -> Result<Vec<Member>, ApiError> {
        Ok(members(
            &postgres::cluster(&self.api(other), self.http).await?,
        ))
    }

    async fn leader(&self, other: bool) -> Result<Member, ApiError> {
        self.members(other)
            .await?
            .into_iter()
            .find(Member::leads)
            .ok_or_else(|| {
                ApiError::new(
                    StatusCode::SERVICE_UNAVAILABLE,
                    format!("{} Patroni cluster has no leader", side(other)),
                )
            })
    }

    async fn wait_leader(&self, other: bool) -> Result<Member, ApiError> {
        let deadline = Instant::now() + Duration::from_secs(90);
        loop {
            match self.leader(other).await {
                Ok(m) => return Ok(m),
                Err(e) if Instant::now() > deadline => return Err(e),
                Err(_) => tokio::time::sleep(Duration::from_millis(500)).await,
            }
        }
    }

    /// One query as the superuser on a member's Postgres. Its session can
    /// write while the instance is read-only for everyone else.
    async fn sql(&self, m: &Member, db: &str, query: &str) -> Result<String, ApiError> {
        let mut cmd = Command::new("psql");
        cmd.env("PGPASSWORD", &self.password)
            .env("PGOPTIONS", "-c default_transaction_read_only=off")
            .env("PGCONNECT_TIMEOUT", "5")
            .args(["-X", "-v", "ON_ERROR_STOP=1", "-tAc", query])
            .arg(conninfo(&m.host, m.port, db));
        output(&mut cmd).await
    }

    /// User databases: every one but `postgres` and the templates.
    async fn databases(&self, m: &Member) -> Result<Vec<String>, ApiError> {
        let out = self
            .sql(
                m,
                "postgres",
                "select datname from pg_database where datallowconn and not datistemplate and datname <> 'postgres' order by 1",
            )
            .await?;
        Ok(out
            .lines()
            .map(|l| l.trim().to_owned())
            .filter(|l| !l.is_empty())
            .collect())
    }

    /// New client sessions on a cluster's databases read-only, or not. A
    /// setting of each database, so every member has it, a member that takes
    /// over included, and none keeps it after.
    async fn read_only(&self, other: bool, on: bool) -> Result<(), ApiError> {
        let leader = self.leader(other).await?;
        let set = if on {
            "set default_transaction_read_only = on"
        } else {
            "reset default_transaction_read_only"
        };
        for db in self.databases(&leader).await? {
            self.sql(&leader, "postgres", &format!("alter database {db} {set}"))
                .await?;
        }
        Ok(())
    }

    async fn patch_config(&self, other: bool, body: &Value) -> Result<(), ApiError> {
        let resp = self
            .http
            .patch(format!("{}/config", self.api(other)))
            .json(body)
            .send()
            .await
            .map_err(postgres::unavailable)?;
        if !resp.status().is_success() {
            let text = resp.text().await.unwrap_or_default();
            return Err(conflict(format!("Patroni: {}", text.trim())));
        }
        Ok(())
    }

    /// Some other node's Patroni runs the cluster `scope`, on either port.
    async fn runs_elsewhere(&self, scope: &str) -> bool {
        let http = crate::node::etcd::http();
        for (_, addr) in self.peers.iter().filter(|(_, a)| *a != self.ip) {
            for other in [false, true] {
                let url = format!("http://{addr}:{}/patroni", patroni_ports(other).1);
                let Ok(resp) = http.get(url).send().await else {
                    continue;
                };
                let me: Value = resp.json().await.unwrap_or_default();
                if me["patroni"]["scope"] == scope {
                    return true;
                }
            }
        }
        false
    }

    /// Its keys in etcd, once no node runs the cluster.
    async fn forget(&self, scope: &str, actions: &mut Vec<String>) {
        if self.runs_elsewhere(scope).await {
            return;
        }
        match wipe_dcs(scope, &crate::node::etcd::http()).await {
            Ok(()) => actions.push(format!("dropped Patroni cluster {scope} from etcd")),
            Err(e) => {
                tracing::warn!(scope, error = ?e.detail, "dropping a Patroni cluster from etcd")
            }
        }
    }

    /// Write the node's settings for the state on /var.
    fn render(&self) -> Result<(), ApiError> {
        let plan = services::plan(&self.cfg, self.layout).map_err(internal)?;
        services::write(&plan.files).map_err(internal)?;
        Ok(())
    }
}

fn side(other: bool) -> &'static str {
    if other { "the other major's" } else { "the" }
}

fn members(cluster: &Value) -> Vec<Member> {
    cluster["members"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|m| Member {
            name: m["name"].as_str().unwrap_or_default().to_owned(),
            host: m["host"].as_str().unwrap_or_default().to_owned(),
            port: m["port"].as_u64().unwrap_or_default() as u16,
            role: m["role"].as_str().unwrap_or_default().to_owned(),
            state: m["state"].as_str().unwrap_or_default().to_owned(),
        })
        .collect()
}

fn conninfo(host: &str, port: u16, db: &str) -> String {
    format!("host={host} port={port} dbname={db} user=postgres")
}

/// A subscription's connection, as an SQL string literal's contents.
fn subscription_conninfo(m: &Member, db: &str, password: &str) -> String {
    let password = password.replace('\\', r"\\").replace('\'', r"\'");
    format!("{} password='{password}'", conninfo(&m.host, m.port, db)).replace('\'', "''")
}

async fn wait_ok(url: &str, http: &reqwest::Client, limit: Duration) -> Result<(), ApiError> {
    let deadline = Instant::now() + limit;
    loop {
        if http
            .get(url)
            .send()
            .await
            .is_ok_and(|r| r.status().is_success())
        {
            return Ok(());
        }
        if Instant::now() > deadline {
            return Err(ApiError::new(
                StatusCode::SERVICE_UNAVAILABLE,
                format!("{url} didn't answer within {}s", limit.as_secs()),
            ));
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
}

/// A shell pipeline as root, with the superuser's password for every
/// connection in it.
async fn shell(h: &Ha<'_>, script: &str) -> Result<String, ApiError> {
    output(
        Command::new("/bin/sh")
            .env("PGPASSWORD", &h.password)
            .args(["-euc", &format!("set -o pipefail; {script}")]),
    )
    .await
}

pub(super) async fn plan(state: &NodeState, to: u32) -> Result<PgUpgradePlan, ApiError> {
    let h = setup(state)?;
    Ok(preflight(&h, to).await)
}

async fn preflight(h: &Ha<'_>, to: u32) -> PgUpgradePlan {
    let layout = h.layout;
    let from = super::active(layout);
    let mut checks = Vec::new();
    let mut check = |name: &str, ok: bool, detail: String| {
        checks.push(VerifyCheck {
            name: name.into(),
            ok,
            detail,
        })
    };
    let st = read(layout);
    check(
        "idle",
        st.upgrade.is_none(),
        match &st.upgrade {
            None => "no major upgrade under way".into(),
            Some(u) => format!("an upgrade from {} to {} is under way", u.from, u.to),
        },
    );
    let shipped = layout.postgres_majors.contains_key(&to);
    check(
        "binaries",
        to > from && shipped,
        if to <= from {
            format!("the node runs Postgres {from}: upgrade to a later major")
        } else if shipped {
            format!("the image ships Postgres {to}")
        } else {
            format!("the image doesn't ship Postgres {to}")
        },
    );
    let blue = match h.members(false).await {
        Ok(members) => {
            let up = members.iter().filter(|m| m.up()).count();
            let leader = members.iter().find(|m| m.leads()).cloned();
            check(
                "cluster",
                leader.is_some() && up == h.peers.len(),
                format!(
                    "{up} of {} members running{}",
                    h.peers.len(),
                    if leader.is_some() { "" } else { ", no leader" }
                ),
            );
            leader
        }
        Err(e) => {
            check("cluster", false, e.detail.unwrap_or_default());
            None
        }
    };
    let Some(blue) = blue else {
        let ok = false;
        return PgUpgradePlan {
            from,
            to,
            ok,
            checks,
        };
    };
    match h.sql(&blue, "postgres", "show wal_level").await {
        Ok(level) => check(
            "wal-level",
            level.trim() == "logical",
            if level.trim() == "logical" {
                "wal_level is logical".into()
            } else {
                format!(
                    "wal_level is {}: set it to logical in Patroni's config (`patronictl edit-config`) and restart every member",
                    level.trim()
                )
            },
        ),
        Err(e) => check("wal-level", false, e.detail.unwrap_or_default()),
    }
    let mut missing = Vec::new();
    for db in h.databases(&blue).await.unwrap_or_default() {
        let out = h
            .sql(
                &blue,
                &db,
                "select n.nspname || '.' || c.relname from pg_class c join pg_namespace n on n.oid = c.relnamespace \
                 where c.relkind in ('r', 'p') and not c.relispartition \
                   and n.nspname not in ('pg_catalog', 'information_schema') \
                   and not exists (select from pg_index i where i.indrelid = c.oid and i.indisprimary)",
            )
            .await
            .unwrap_or_default();
        missing.extend(out.lines().map(|t| format!("{db}: {t}")));
    }
    check(
        "primary-keys",
        missing.is_empty(),
        if missing.is_empty() {
            "every table has a primary key".into()
        } else {
            format!("logical replication needs one: {}", missing.join(", "))
        },
    );
    let size: u64 = h
        .sql(
            &blue,
            "postgres",
            "select sum(pg_database_size(datname)) from pg_database",
        )
        .await
        .ok()
        .and_then(|s| s.trim().parse().ok())
        .unwrap_or_default();
    let free = free_bytes(Path::new("/var/lib/patroni")).unwrap_or_default();
    let need = size + size / 4 + (256 << 20);
    check(
        "disk",
        free >= need,
        format!(
            "{} MiB free; green needs about {} MiB",
            free >> 20,
            need >> 20
        ),
    );
    let ok = checks.iter().all(|c| c.ok);
    PgUpgradePlan {
        from,
        to,
        ok,
        checks,
    }
}

/// `pg18-<started>`: the attempt's WAL-G prefix, and when it started.
fn attempt(to: u32, given: Option<&str>) -> Result<(String, OffsetDateTime), ApiError> {
    let Some(a) = given else {
        let now = OffsetDateTime::now_utc();
        return Ok((format!("pg{to}-{}", now.unix_timestamp()), now));
    };
    a.strip_prefix(&format!("pg{to}-"))
        .and_then(|t| t.parse::<i64>().ok())
        .and_then(|t| OffsetDateTime::from_unix_timestamp(t).ok())
        .map(|t| (a.to_owned(), t))
        .ok_or_else(|| conflict(format!("{a:?} isn't an upgrade to Postgres {to}")))
}

pub(super) async fn start(
    state: &NodeState,
    req: PgUpgradeRequest,
) -> Result<PgUpgradeStatus, ApiError> {
    let h = setup(state)?;
    let layout = h.layout;
    let _applying = state.config.applying.lock().await;
    let plan = preflight(&h, req.to).await;
    if !plan.ok {
        let failed: Vec<_> = plan
            .checks
            .iter()
            .filter(|c| !c.ok)
            .map(|c| format!("{}: {}", c.name, c.detail))
            .collect();
        return Err(conflict(format!("preflight: {}", failed.join("; "))));
    }
    let (from, to) = (plan.from, req.to);
    let leads = req.attempt.is_none();
    let (to_prefix, started_at) = attempt(to, req.attempt.as_deref())?;
    if leads {
        // For a cluster bootstrapped before its config said so.
        h.patch_config(false, &json!({ "ignore_slots": [{ "type": "logical" }] }))
            .await?;
    }
    let mut st = read(layout);
    st.active = Some(from);
    st.upgrade = Some(Upgrade {
        from,
        to,
        phase: PgUpgradePhase::Replicating,
        started_at,
        cut_over_at: None,
        from_prefix: st.prefix.clone(),
        to_prefix: to_prefix.clone(),
        // Green archives once it takes writes, and backs up then.
        backed_up: false,
    });
    write(layout, &st)?;
    tracing::warn!(
        from,
        to,
        attempt = to_prefix,
        leads,
        "building green for a major upgrade"
    );
    let result = async {
        h.render()?;
        systemctl("start", PATRONI_OTHER).await?;
        if !leads {
            // Patroni copies green from its leader.
            return wait_ok(
                &format!("{}/health", h.api(true)),
                h.http,
                Duration::from_secs(600),
            )
            .await;
        }
        wait_ok(
            &format!("{}/primary", h.api(true)),
            h.http,
            Duration::from_secs(180),
        )
        .await?;
        let blue = h.leader(false).await?;
        let green = Member {
            name: state.node.clone(),
            host: h.ip.clone(),
            port: OTHER_PORT,
            role: "leader".into(),
            state: "running".into(),
        };
        migrations(&h, &blue, true).await?;
        // Roles, then each database's schema, with the new major's tools.
        let tools = bin(layout, to)?.display().to_string();
        let src = |db: &str| conninfo(&blue.host, blue.port, db);
        let dst = conninfo(&green.host, green.port, "postgres");
        shell(
            &h,
            &format!(
                "{tools}/pg_dumpall -d 'host={} port={} user=postgres' --roles-only | {tools}/psql -X -q -d '{dst}'",
                blue.host, blue.port
            ),
        )
        .await?;
        let dbs = h.databases(&blue).await?;
        for db in &dbs {
            shell(
                &h,
                &format!(
                    "{tools}/pg_dump -d '{}' --schema-only --create | {tools}/psql -X -q -v ON_ERROR_STOP=1 -d '{dst}'",
                    src(db)
                ),
            )
            .await?;
        }
        migrations(&h, &green, true).await?;
        for db in &dbs {
            let name = names(db, Direction::Forward);
            h.sql(&blue, db, &format!("create publication {name} for all tables with (publish_via_partition_root = true)")).await?;
            h.sql(
                &green,
                db,
                &format!(
                    "create subscription {name} connection '{}' publication {name}",
                    subscription_conninfo(&blue, db, &h.password)
                ),
            )
            .await?;
        }
        Ok(())
    }
    .await;
    if let Err(e) = result {
        tracing::error!(error = ?e.detail, "building green failed; dropping it");
        let mut actions = Vec::new();
        drop_green(&h, leads, &mut actions).await;
        return Err(e);
    }
    tracing::warn!(from, to, attempt = to_prefix, "green replicates from blue");
    let s = status(state).await;
    // For the services the node runs now.
    restart_machined();
    s
}

/// Undo `start` on this node: green's subscriptions and blue's publications
/// and slots (whichever node gets here first), green's Patroni and data here,
/// and its keys in etcd once no node runs it.
async fn drop_green(h: &Ha<'_>, cluster: bool, actions: &mut Vec<String>) {
    let mut st = read(h.layout);
    let Some(u) = st.upgrade.clone() else {
        return;
    };
    if cluster && let Ok(green) = h.leader(true).await {
        for db in h.databases(&green).await.unwrap_or_default() {
            let name = names(&db, Direction::Forward);
            h.sql(&green, &db, &format!("drop subscription if exists {name}"))
                .await
                .ok();
        }
    }
    systemctl("stop", PATRONI_OTHER).await.ok();
    actions.push(format!("stopped Postgres {}", u.to));
    std::fs::remove_dir_all(patroni_pgdata(Some(&u.to_prefix))).ok();
    std::fs::remove_file(h.layout.run_dir.join("patroni-other/patroni.yml")).ok();
    st.upgrade = None;
    write(h.layout, &st).ok();
    if cluster {
        if let Ok(blue) = h.leader(false).await {
            for db in h.databases(&blue).await.unwrap_or_default() {
                drop_publication(h, &blue, &db, Direction::Forward).await;
            }
            if let Err(e) = migrations(h, &blue, false).await {
                tracing::error!(error = ?e.detail, "thawing migrations");
            }
        }
        h.forget(&services::scope(&h.cfg, Some(&u.to_prefix)), actions)
            .await;
    }
}

/// Freeze `apid`'s migrations in every database of the cluster `m` leads, or
/// thaw them: logical replication carries no DDL. Like `read_only`, a setting
/// of each database. Freezing waits out a migration under way.
async fn migrations(h: &Ha<'_>, m: &Member, frozen: bool) -> Result<(), ApiError> {
    for db in h.databases(m).await? {
        let set = if frozen {
            format!("set {MIGRATIONS_SETTING} = 'frozen'")
        } else {
            format!("reset {MIGRATIONS_SETTING}")
        };
        h.sql(m, "postgres", &format!("alter database {db} {set}"))
            .await?;
        if frozen {
            h.sql(
                m,
                &db,
                &format!("select pg_advisory_lock({MIGRATION_LOCK}), pg_advisory_unlock({MIGRATION_LOCK})"),
            )
            .await?;
        }
    }
    Ok(())
}

/// A publication and its slot, once nothing reads from it.
async fn drop_publication(h: &Ha<'_>, m: &Member, db: &str, dir: Direction) {
    let name = names(db, dir);
    h.sql(m, db, &format!("drop publication if exists {name}"))
        .await
        .ok();
    h.sql(m, "postgres", &format!("select pg_drop_replication_slot(slot_name) from pg_replication_slots where slot_name = '{name}' and not active")).await.ok();
}

pub(super) async fn status(state: &NodeState) -> Result<PgUpgradeStatus, ApiError> {
    let h = setup(state)?;
    let st = read(h.layout);
    let mut s = PgUpgradeStatus {
        active: st.active.unwrap_or_else(|| h.layout.default_major()),
        from: None,
        to: None,
        phase: None,
        started_at: None,
        cut_over_at: None,
        tables: 0,
        tables_ready: 0,
        lag_bytes: None,
        differing: Vec::new(),
        attempt: None,
    };
    let Some(u) = st.upgrade else {
        return Ok(s);
    };
    s.from = Some(u.from);
    s.to = Some(u.to);
    s.phase = Some(u.phase);
    s.started_at = Some(u.started_at);
    s.cut_over_at = u.cut_over_at;
    s.attempt = Some(u.to_prefix.clone());
    // Green follows blue before cutover, blue green after: the other cluster
    // always follows the one writes go to.
    let dir = match u.phase {
        PgUpgradePhase::Replicating => Direction::Forward,
        PgUpgradePhase::CutOver => Direction::Back,
    };
    let (Ok(publisher), Ok(follower)) = (h.leader(false).await, h.leader(true).await) else {
        return Ok(s);
    };
    for db in h.databases(&publisher).await? {
        let name = names(&db, dir);
        if let Ok(out) = h
            .sql(
                &follower,
                &db,
                "select count(*), count(*) filter (where srsubstate = 'r') from pg_subscription_rel",
            )
            .await
            && let Some((all, ready)) = out.trim().split_once('|')
        {
            s.tables += all.parse::<u64>().unwrap_or_default();
            s.tables_ready += ready.parse::<u64>().unwrap_or_default();
        }
        if let Ok(lag) = h
            .sql(
                &publisher,
                "postgres",
                &format!("select pg_wal_lsn_diff(pg_current_wal_lsn(), confirmed_flush_lsn)::bigint from pg_replication_slots where slot_name = '{name}'"),
            )
            .await
            && let Ok(lag) = lag.trim().parse::<i64>()
        {
            s.lag_bytes = Some(s.lag_bytes.unwrap_or_default() + lag);
        }
        let here = counts(&h, &publisher, &db).await;
        let there = counts(&h, &follower, &db).await;
        for (table, n) in &here {
            match there.iter().find(|(t, _)| t == table) {
                Some((_, m)) if m == n => {}
                Some((_, m)) => s
                    .differing
                    .push(format!("{db}: {table}: {n} here, {m} on the other")),
                None => s
                    .differing
                    .push(format!("{db}: {table}: {n} here, missing on the other")),
            }
        }
    }
    Ok(s)
}

/// Rows in every table of `db` on a member.
async fn counts(h: &Ha<'_>, m: &Member, db: &str) -> Vec<(String, String)> {
    let out = h
        .sql(
            m,
            db,
            "select n.nspname || '.' || c.relname, \
               (xpath('/row/n/text()', query_to_xml(format('select count(*) as n from %I.%I', n.nspname, c.relname), false, true, '')))[1]::text \
             from pg_class c join pg_namespace n on n.oid = c.relnamespace \
             where c.relkind in ('r', 'p') and not c.relispartition \
               and n.nspname not in ('pg_catalog', 'information_schema') \
               and n.nspname not like 'pg\\_toast%' and n.nspname not like 'pg\\_temp%'",
        )
        .await
        .unwrap_or_default();
    out.lines()
        .filter_map(|l| l.split_once('|'))
        .map(|(t, n)| (t.to_owned(), n.to_owned()))
        .collect()
}

/// The cutover's (or rollback's) middle, on one node, with every node's
/// `apid` paused: the cluster writes leave turns read-only, the other applies
/// up to its last LSN and takes its sequences, and stops following it. Every
/// node then `move`s.
pub(super) async fn switch(
    state: &NodeState,
    dir: Direction,
) -> Result<PgUpgradeCutover, ApiError> {
    let h = setup(state)?;
    let _applying = state.config.applying.lock().await;
    let Some(u) = read(h.layout).upgrade else {
        return Err(conflict(
            "no major upgrade under way: `anastroctl cluster postgres upgrade start`",
        ));
    };
    let (want, from, to) = match dir {
        Direction::Forward => (PgUpgradePhase::Replicating, u.from, u.to),
        Direction::Back => (PgUpgradePhase::CutOver, u.to, u.from),
    };
    if u.phase != want {
        return Err(conflict(match dir {
            Direction::Forward => "already cut over: roll back or finish",
            Direction::Back => "not cut over yet: abort instead",
        }));
    }
    // The follower's subscriptions are named for the direction.
    let following = dir;
    let publisher = h.leader(false).await?;
    let follower = h.leader(true).await?;
    let dbs = h.databases(&publisher).await?;
    if dir == Direction::Forward {
        let (mut tables, mut ready) = (0, 0);
        for db in &dbs {
            let out = h
                .sql(
                    &follower,
                    db,
                    "select count(*), count(*) filter (where srsubstate = 'r') from pg_subscription_rel",
                )
                .await?;
            let (all, done) = out.trim().split_once('|').unwrap_or_default();
            tables += all.parse::<u64>().unwrap_or_default();
            ready += done.parse::<u64>().unwrap_or_default();
        }
        if tables == 0 || ready < tables {
            return Err(conflict(format!(
                "green has copied {ready} of {tables} tables: wait for `anastroctl cluster postgres upgrade status`"
            )));
        }
        // Green is HA before it takes writes.
        let up = h.members(true).await?.iter().filter(|m| m.up()).count();
        if up < h.peers.len() {
            return Err(conflict(format!(
                "green runs on {up} of {} nodes: start it on every node",
                h.peers.len()
            )));
        }
    }

    tracing::warn!(from, to, "cutting the Patroni cluster over: writes stop");
    let paused = Instant::now();
    let caught_up = async {
        h.read_only(false, true).await?;
        // `apid` closed its own sessions when it paused; the rest are ended,
        // so nothing can commit after this. Patroni's are its own.
        h.sql(
            &publisher,
            "postgres",
            "select count(pg_terminate_backend(pid)) from pg_stat_activity where backend_type = 'client backend' and pid <> pg_backend_pid() and application_name not like 'Patroni%'",
        )
        .await?;
        let last = h
            .sql(&publisher, "postgres", "select pg_current_wal_lsn()")
            .await?;
        let last = last.trim().to_owned();
        let deadline = Instant::now() + MAX_WRITE_PAUSE;
        loop {
            let mut behind = false;
            for db in &dbs {
                let out = h
                    .sql(
                        &publisher,
                        "postgres",
                        &format!(
                            "select coalesce(bool_and(confirmed_flush_lsn >= '{last}'), false) from pg_replication_slots where slot_name = '{}'",
                            names(db, following)
                        ),
                    )
                    .await?;
                behind |= out.trim() != "t";
            }
            if !behind {
                return Ok(last);
            }
            if Instant::now() > deadline {
                return Err(ApiError::new(
                    StatusCode::SERVICE_UNAVAILABLE,
                    format!(
                        "the other major didn't apply up to {last} within {}s: writes go on where they were",
                        MAX_WRITE_PAUSE.as_secs()
                    ),
                ));
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }
    .await;
    let last = match caught_up {
        Ok(last) => last,
        Err(e) => {
            h.read_only(false, false).await.ok();
            return Err(e);
        }
    };

    // Sequences: logical replication doesn't carry them.
    for db in &dbs {
        let seqs = h
            .sql(
                &publisher,
                db,
                "select format('%I.%I', schemaname, sequencename), last_value from pg_sequences where last_value is not null",
            )
            .await?;
        for (seq, value) in seqs.lines().filter_map(|l| l.split_once('|')) {
            h.sql(&follower, db, &format!("select setval('{seq}', {value})"))
                .await?;
        }
        let name = names(db, following);
        // Drops its slot on the publisher too.
        h.sql(&follower, db, &format!("drop subscription {name}"))
            .await?;
        h.sql(
            &publisher,
            db,
            &format!("drop publication if exists {name}"),
        )
        .await?;
    }
    // Green takes writes once a slot keeps them for blue (`open`), on 5432,
    // whichever member leads it then.
    if dir == Direction::Forward {
        h.read_only(true, true).await?;
    }
    tracing::warn!(
        from,
        to,
        lsn = last,
        "the other major has every write: every node moves now"
    );
    Ok(PgUpgradeCutover {
        from,
        to,
        lsn: last,
        pause_ms: paused.elapsed().as_millis() as u64,
    })
}

async fn step(
    state: &NodeState,
    req: PgUpgradeStepRequest,
) -> Result<PgUpgradeStepResult, ApiError> {
    if !on(state) {
        return Err(conflict(
            "single mode cuts over in one request: `anastroctl cluster postgres upgrade cutover`",
        ));
    }
    let h = setup(state)?;
    let mut actions = Vec::new();
    match req.step {
        PgUpgradeStep::Pause => pause(&h, &mut actions).await?,
        PgUpgradeStep::Move => {
            let _applying = state.config.applying.lock().await;
            move_node(&h, req.to, &mut actions).await?
        }
        PgUpgradeStep::Open => open(&h, req.to, &mut actions).await?,
        PgUpgradeStep::Resume => resume_apid(&h, &mut actions).await,
        PgUpgradeStep::Follow => follow(&h, req.to, &mut actions).await?,
    }
    Ok(PgUpgradeStepResult {
        node: state.node.clone(),
        actions,
    })
}

async fn pause(h: &Ha<'_>, actions: &mut Vec<String>) -> Result<(), ApiError> {
    if h.b.running.try_lock().is_err() {
        return Err(conflict("a base backup is running"));
    }
    let mut paused = PAUSED.lock().await;
    if paused.is_some() {
        actions.push("apid is paused already".into());
        return Ok(());
    }
    let mut client = match control::Client::connect(&h.layout.apid_control).await {
        Ok(c) => c,
        Err(e) => {
            tracing::warn!(error = %e, "apid takes no pause: its writes fail during the cutover");
            actions.push("apid isn't answering: nothing to pause".into());
            return Ok(());
        }
    };
    let unavailable = |e: std::io::Error| {
        ApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            format!("couldn't pause apid ({e}): nothing changed"),
        )
    };
    client.pause().await.map_err(unavailable)?;
    // Every Postgres on the node restarts: reads wait too.
    client.hold().await.map_err(unavailable)?;
    let id = PAUSES.fetch_add(1, Ordering::Relaxed);
    *paused = Some((id, client));
    tokio::spawn(async move {
        tokio::time::sleep(PAUSE_LIMIT).await;
        let mut paused = PAUSED.lock().await;
        if paused.as_ref().is_some_and(|(i, _)| *i == id) {
            tracing::warn!("the cutover didn't come back for apid: its writes resume");
            *paused = None;
        }
    });
    tracing::warn!("paused apid's writes and held its reads for a cutover");
    actions.push("paused apid's writes and held its reads".into());
    Ok(())
}

async fn resume_apid(h: &Ha<'_>, actions: &mut Vec<String>) {
    match PAUSED.lock().await.take() {
        Some((_, mut client)) => {
            // To whichever node's Postgres takes writes now.
            let dsn = services::ha_dsn(&h.peers);
            match client.repoint(Some(&dsn)).await {
                Ok(()) => actions.push("repointed apid".into()),
                Err(e) => {
                    tracing::warn!(error = %e, "repointing apid");
                    actions.push(format!("couldn't repoint apid: {e}"));
                }
            }
            if let Err(e) = client.resume().await {
                tracing::warn!(error = %e, "resuming apid's writes");
            }
            actions.push("resumed apid's writes".into());
        }
        None => actions.push("apid wasn't paused".into()),
    }
    // For the services and data directory the node runs now.
    let plan = services::plan(&h.cfg, h.layout);
    if plan.is_ok_and(|p| p.services != h.state.services || p.pgdata != h.b.pgdata) {
        restart_machined();
    }
}

/// Restart both Patroni clusters swapped: the one writes go to on 5432 (its
/// member's address in etcd changes before the other takes the ports it had),
/// the other on 5433. After a rollback, green is dropped.
async fn move_node(h: &Ha<'_>, to: u32, actions: &mut Vec<String>) -> Result<(), ApiError> {
    let layout = h.layout;
    let mut st = read(layout);
    let forward = match &st.upgrade {
        Some(u) if u.phase == PgUpgradePhase::Replicating && u.to == to => Some(true),
        Some(u) if u.phase == PgUpgradePhase::CutOver && u.from == to => Some(false),
        Some(u) if u.phase == PgUpgradePhase::CutOver && u.to == to => None,
        None if super::active(layout) == to => None,
        _ => {
            return Err(conflict(format!(
                "this node can't move to Postgres {to} from where its upgrade is"
            )));
        }
    };
    if let Some(forward) = forward {
        output(Command::new("systemctl").args(["stop", PATRONI, PATRONI_OTHER])).await?;
        actions.push("stopped both Patroni clusters".into());
        let mut u = st.upgrade.clone().expect("an upgrade is under way");
        st.base_backup_due = true;
        if forward {
            st.active = Some(u.to);
            st.prefix = Some(u.to_prefix.clone());
            u.phase = PgUpgradePhase::CutOver;
            u.cut_over_at = Some(OffsetDateTime::now_utc());
            st.upgrade = Some(u.clone());
        } else {
            st.active = Some(u.from);
            st.prefix = u.from_prefix.clone();
            st.upgrade = None;
            std::fs::remove_dir_all(patroni_pgdata(Some(&u.to_prefix))).ok();
            std::fs::remove_file(layout.run_dir.join("patroni-other/patroni.yml")).ok();
            actions.push(format!("dropped Postgres {}", u.to));
        }
        write(layout, &st)?;
        *h.b.prefix.lock().expect("prefix lock") = st.prefix.clone();
        h.b.render(&h.cfg).map_err(internal)?;
        h.render()?;
        if !forward {
            h.forget(&services::scope(&h.cfg, Some(&u.to_prefix)), actions)
                .await;
        }
    }
    systemctl("start", PATRONI).await?;
    wait_ok(
        &format!("{}/health", h.api(false)),
        h.http,
        Duration::from_secs(120),
    )
    .await?;
    actions.push(format!("Postgres {to} runs on {PORT}"));
    if let Some(u) = &st.upgrade {
        systemctl("start", PATRONI_OTHER).await?;
        actions.push(format!("Postgres {} runs on {OTHER_PORT}", u.from));
    }
    Ok(())
}

/// The cluster writes go to takes them, once it leads again. After a
/// cutover, a slot on its leader keeps every write from here for blue, which
/// subscribes to it later (`follow`).
async fn open(h: &Ha<'_>, to: u32, actions: &mut Vec<String>) -> Result<(), ApiError> {
    let st = read(h.layout);
    let forward = match &st.upgrade {
        Some(u) if u.phase == PgUpgradePhase::CutOver && u.to == to => true,
        None if super::active(h.layout) == to => false,
        _ => {
            return Err(conflict(format!(
                "Postgres {to} isn't the major writes go to here: move every node first"
            )));
        }
    };
    let leader = h.wait_leader(false).await?;
    actions.push(format!("{} leads Postgres {to}", leader.name));
    if forward {
        for db in h.databases(&leader).await? {
            let name = names(&db, Direction::Back);
            let exists = h
                .sql(
                    &leader,
                    &db,
                    &format!("select 1 from pg_publication where pubname = '{name}'"),
                )
                .await?;
            if exists.trim().is_empty() {
                h.sql(&leader, &db, &format!("create publication {name} for all tables with (publish_via_partition_root = true)")).await?;
            }
            h.sql(
                &leader,
                &db,
                &format!("select pg_create_logical_replication_slot('{name}', 'pgoutput') where not exists (select from pg_replication_slots where slot_name = '{name}')"),
            )
            .await?;
        }
        actions.push("a slot keeps every write for the old major".into());
    }
    h.read_only(false, false).await?;
    actions.push(format!("Postgres {to} takes writes"));
    // Rolled back: the upgrade is over.
    if !forward {
        migrations(h, &leader, false).await?;
    }
    Ok(())
}

/// After a cutover: blue's leader subscribes to the slot `open` made on
/// green's, for a rollback.
async fn follow(h: &Ha<'_>, to: u32, actions: &mut Vec<String>) -> Result<(), ApiError> {
    let st = read(h.layout);
    if !st
        .upgrade
        .as_ref()
        .is_some_and(|u| u.phase == PgUpgradePhase::CutOver && u.to == to)
    {
        return Err(conflict(format!("no cutover to Postgres {to} to follow")));
    }
    let green = h.wait_leader(false).await?;
    let blue = h.wait_leader(true).await?;
    // Blue's subscription writes; nothing else reaches it on 5433.
    h.read_only(true, false).await?;
    for db in h.databases(&green).await? {
        let name = names(&db, Direction::Back);
        let exists = h
            .sql(
                &blue,
                &db,
                &format!("select 1 from pg_subscription where subname = '{name}'"),
            )
            .await?;
        if exists.trim().is_empty() {
            h.sql(
                &blue,
                &db,
                &format!(
                    "create subscription {name} connection '{}' publication {name} with (copy_data = false, create_slot = false, slot_name = '{name}')",
                    subscription_conninfo(&green, &db, &h.password)
                ),
            )
            .await?;
        }
    }
    actions.push(format!(
        "{}'s Postgres {} follows {}'s",
        blue.name,
        st.upgrade.map(|u| u.from).unwrap_or_default(),
        green.name
    ));
    Ok(())
}

/// On every node: blue stops following green (its subscription goes, from
/// whichever node gets here first), then its Patroni and data here, then the
/// slot it read from once no node runs it.
pub(super) async fn finish(state: &NodeState) -> Result<PgUpgradeStatus, ApiError> {
    let h = setup(state)?;
    {
        let _applying = state.config.applying.lock().await;
        let mut st = read(h.layout);
        let Some(u) = st
            .upgrade
            .clone()
            .filter(|u| u.phase == PgUpgradePhase::CutOver)
        else {
            return Err(conflict("no cutover to finish"));
        };
        if let Ok(blue) = h.leader(true).await {
            for db in h.databases(&blue).await.unwrap_or_default() {
                let name = names(&db, Direction::Back);
                if let Err(e) = h
                    .sql(&blue, &db, &format!("drop subscription if exists {name}"))
                    .await
                {
                    tracing::warn!(error = ?e.detail, "dropping blue's subscription");
                }
            }
        }
        systemctl("stop", PATRONI_OTHER).await?;
        std::fs::remove_dir_all(patroni_pgdata(u.from_prefix.as_deref())).ok();
        std::fs::remove_file(h.layout.run_dir.join("patroni-other/patroni.yml")).ok();
        st.upgrade = None;
        write(h.layout, &st)?;
        let mut actions = Vec::new();
        if let Ok(green) = h.leader(false).await {
            for db in h.databases(&green).await.unwrap_or_default() {
                drop_publication(&h, &green, &db, Direction::Back).await;
            }
            if let Err(e) = migrations(&h, &green, false).await {
                tracing::error!(error = ?e.detail, "thawing migrations");
            }
        }
        h.forget(
            &services::scope(&h.cfg, u.from_prefix.as_deref()),
            &mut actions,
        )
        .await;
        tracing::warn!(
            from = u.from,
            to = u.to,
            "finished the major upgrade; dropped blue on this node"
        );
    }
    let s = status(state).await;
    restart_machined();
    s
}

/// On every node, before a cutover: green goes.
pub(super) async fn abort(state: &NodeState) -> Result<PgUpgradeStatus, ApiError> {
    let h = setup(state)?;
    {
        let _applying = state.config.applying.lock().await;
        let Some(u) = read(h.layout).upgrade else {
            return Err(conflict("no major upgrade under way"));
        };
        if u.phase != PgUpgradePhase::Replicating {
            return Err(conflict("already cut over: roll back instead"));
        }
        let mut actions = Vec::new();
        drop_green(&h, true, &mut actions).await;
        tracing::warn!(
            from = u.from,
            to = u.to,
            "aborted the major upgrade on this node"
        );
    }
    let s = status(state).await;
    restart_machined();
    s
}

/// On machined's start: the finish once the rollback window has passed, and
/// the base backup a cutover left due, on the primary. Patroni runs the other
/// cluster: it's in the node's services.
pub(super) async fn resume(state: &NodeState) {
    let Some(layout) = state.layout.as_deref() else {
        return;
    };
    tokio::spawn(super::finish_when_due(state.clone()));
    let st = read(layout);
    if !st.base_backup_due || !state.config.config().is_some_and(|c| c.backup.enabled) {
        return;
    }
    let clear = || {
        let mut st = read(layout);
        st.base_backup_due = false;
        write(layout, &st).ok();
    };
    match backup::is_primary(&state.postgres).await {
        Ok(true) => match backup::base_backup(state).await {
            Ok(bb) => {
                tracing::info!(backup = bb.name, "base backup after a Postgres cutover");
                clear();
            }
            Err(e) => tracing::error!(error = ?e.detail, "base backup after a Postgres cutover"),
        },
        // The primary takes it.
        Ok(false) => clear(),
        Err(_) => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_attempts() {
        let (a, t) = attempt(18, Some("pg18-1794043000")).unwrap();
        assert_eq!(
            (a.as_str(), t.unix_timestamp()),
            ("pg18-1794043000", 1794043000)
        );
        assert!(attempt(18, Some("pg17-1794043000")).is_err());
        assert!(attempt(18, Some("pg18-x")).is_err());
        assert!(attempt(18, None).unwrap().0.starts_with("pg18-"));
    }

    #[test]
    fn reads_members_and_quotes_conninfo() {
        let c = json!({"members": [
            {"name": "cp1", "role": "replica", "state": "streaming", "host": "10.0.0.1", "port": 5433},
            {"name": "cp2", "role": "leader", "state": "running", "host": "10.0.0.2", "port": 5433},
        ]});
        let m = members(&c);
        assert!(!m[0].leads() && m[0].up() && m[1].leads());
        assert_eq!(m[1].port, 5433);
        assert_eq!(
            subscription_conninfo(&m[1], "anastro", r"it's\x"),
            r"host=10.0.0.2 port=5433 dbname=anastro user=postgres password=''it\''s\\x''"
        );
    }
}
