//! Postgres major upgrades, blue/green with logical replication (§6.5).
//! This is single mode; a Patroni cluster's is in `ha`, with the same state
//! and replication. Blue is the running major; green, the new one, is
//! made beside it (its own data directory, a transient unit on port 5433,
//! archiving under its own WAL-G prefix from a base backup of its own),
//! given blue's roles and schema, and subscribed to a publication of every
//! table; `apid`'s migrations are frozen meanwhile. At cutover `apid`'s
//! writes pause (§6.2), blue turns read-only, green applies up to blue's last
//! LSN and takes its sequences, and `postgresql.service` restarts on green
//! while `apid` holds its reads too. Blue then runs on 5433, subscribed to
//! green, so a rollback loses nothing written since; `finish`, or the end of
//! the rollback window, drops it.

use std::path::Path;
use std::time::{Duration, Instant};

use anastro_api_types::{
    PgUpgradeCutover, PgUpgradePhase, PgUpgradePlan, PgUpgradeRequest, PgUpgradeStatus, Problem,
    VerifyCheck,
};
use anastro_db::{MIGRATION_LOCK, MIGRATIONS_SETTING, control};
use axum::Json;
use axum::extract::{Query, State};
use axum::http::StatusCode;
use serde::{Deserialize, Serialize};
use time::OffsetDateTime;
use tokio::process::Command;
use utoipa_axum::{router::OpenApiRouter, routes};

use super::NodeState;
use super::backup::{Backups, backups, internal, output};
use super::restore::{systemctl, why};
use super::services::{self, Layout, POSTGRESQL, single_pgdata};
use crate::ApiError;

pub(super) mod ha;

/// Whichever of blue and green isn't `postgresql.service`.
const OTHER: &str = "anastro-postgres-other.service";
const PORT: u16 = 5432;
const OTHER_PORT: u16 = 5433;
const SOCKET: &str = "/run/postgresql";
/// Longest writes wait at cutover for green to catch up, before it aborts.
const MAX_WRITE_PAUSE: Duration = Duration::from_secs(30);

/// What's kept on /var: the major the node runs, and an upgrade under way.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub(super) struct PgState {
    active: Option<u32>,
    upgrade: Option<Upgrade>,
    /// A base backup is due: the WAL the node wrote since its last one isn't
    /// all in the store (§6.5).
    #[serde(default)]
    base_backup_due: bool,
    /// Where the running database archives, under the cluster's WAL-G prefix:
    /// none for the image's first, `pg<major>-<started>` for one a major
    /// upgrade made.
    #[serde(default)]
    prefix: Option<String>,
    /// What the node ran before each cutover, oldest first.
    #[serde(default)]
    history: Vec<Era>,
}

/// A major the node ran until a cutover, and where it archived: what a
/// restore to a moment before `until` needs (§6.5).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct Era {
    pub(super) major: u32,
    #[serde(default)]
    pub(super) prefix: Option<String>,
    #[serde(with = "time::serde::rfc3339")]
    pub(super) until: OffsetDateTime,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Upgrade {
    from: u32,
    to: u32,
    phase: PgUpgradePhase,
    #[serde(with = "time::serde::rfc3339")]
    started_at: OffsetDateTime,
    #[serde(default, with = "time::serde::rfc3339::option")]
    cut_over_at: Option<OffsetDateTime>,
    /// Blue's and green's WAL-G prefixes.
    #[serde(default)]
    from_prefix: Option<String>,
    to_prefix: String,
    /// Green has a base backup under its prefix, so it's backed up from
    /// the cutover on.
    #[serde(default)]
    backed_up: bool,
}

fn read(layout: &Layout) -> PgState {
    std::fs::read(&layout.postgres_state)
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

fn write(layout: &Layout, st: &PgState) -> Result<(), ApiError> {
    anastro_iroh_transport::write_atomic(
        &layout.postgres_state,
        &serde_json::to_vec_pretty(st).expect("state serializes"),
        0o644,
    )
    .map_err(internal)
}

/// Where the running database archives under the cluster's WAL-G prefix.
pub(super) fn prefix(layout: &Layout) -> Option<String> {
    read(layout).prefix
}

/// Whether a major upgrade is under way.
pub(super) fn under_way(layout: &Layout) -> bool {
    read(layout).upgrade.is_some()
}

/// The major the node runs.
pub(super) fn active(layout: &Layout) -> u32 {
    read(layout)
        .active
        .unwrap_or_else(|| layout.default_major())
}

pub fn router() -> OpenApiRouter<NodeState> {
    OpenApiRouter::new()
        .routes(routes!(upgrade_status))
        .routes(routes!(upgrade_plan))
        .routes(routes!(upgrade_start))
        .routes(routes!(upgrade_cutover))
        .routes(routes!(upgrade_rollback))
        .routes(routes!(upgrade_finish))
        .routes(routes!(upgrade_abort))
        .merge(ha::router())
}

fn conflict(msg: impl Into<String>) -> ApiError {
    ApiError::new(StatusCode::CONFLICT, msg)
}

fn layout(state: &NodeState) -> Result<&Layout, ApiError> {
    let cfg = state.config.config().ok_or_else(super::config::no_config)?;
    if services::ha(&cfg) {
        return Err(conflict(
            "a Patroni cluster upgrades through `ha`, not single mode's steps",
        ));
    }
    state
        .layout
        .as_deref()
        .ok_or_else(|| conflict("machined doesn't manage this node's Postgres"))
}

/// The major upgrade under way, if any, and how far green has got.
#[utoipa::path(
    get,
    path = "/v1/postgres/upgrade",
    tag = "postgres",
    operation_id = "pg_upgrade_status",
    extensions(("x-roles" = json!(["cluster:viewer"]))),
    responses(
        (status = 200, body = PgUpgradeStatus),
        (status = 409, description = "machined doesn't manage this node's Postgres", body = Problem),
    )
)]
pub(super) async fn upgrade_status(
    State(state): State<NodeState>,
) -> Result<Json<PgUpgradeStatus>, ApiError> {
    if ha::on(&state) {
        return ha::status(&state).await.map(Json);
    }
    let layout = layout(&state)?;
    let b = backups(&state)?;
    status(b, layout).await.map(Json)
}

#[derive(Deserialize, utoipa::IntoParams)]
struct PlanQuery {
    to: u32,
}

/// Preflight for a major upgrade to `to`: what would stop it.
#[utoipa::path(
    get,
    path = "/v1/postgres/upgrade/plan",
    tag = "postgres",
    operation_id = "pg_upgrade_plan",
    extensions(("x-roles" = json!(["cluster:viewer"]))),
    params(PlanQuery),
    responses(
        (status = 200, body = PgUpgradePlan),
        (status = 409, description = "machined doesn't manage this node's Postgres", body = Problem),
    )
)]
async fn upgrade_plan(
    State(state): State<NodeState>,
    Query(q): Query<PlanQuery>,
) -> Result<Json<PgUpgradePlan>, ApiError> {
    if ha::on(&state) {
        return ha::plan(&state, q.to).await.map(Json);
    }
    let layout = layout(&state)?;
    let b = backups(&state)?;
    Ok(Json(preflight(b, layout, q.to).await))
}

/// Build green: a new major beside the running one, given its roles and
/// schema and subscribed to every table. Returns once it's replicating. In a
/// Patroni cluster, the first node's green leads (and subscribes); each
/// other node then joins its `attempt`, copying from it.
#[utoipa::path(
    post,
    path = "/v1/postgres/upgrade",
    tag = "postgres",
    operation_id = "pg_upgrade_start",
    extensions(("x-roles" = json!(["cluster:admin"]))),
    request_body = PgUpgradeRequest,
    responses(
        (status = 200, body = PgUpgradeStatus),
        (status = 409, description = "Preflight failed, or an upgrade is under way", body = Problem),
    )
)]
async fn upgrade_start(
    State(state): State<NodeState>,
    Json(req): Json<PgUpgradeRequest>,
) -> Result<Json<PgUpgradeStatus>, ApiError> {
    if ha::on(&state) {
        return tokio::spawn(async move { ha::start(&state, req).await })
            .await
            .map_err(internal)?
            .map(Json);
    }
    tokio::spawn(async move { start(&state, req.to).await })
        .await
        .map_err(internal)?
        .map(Json)
}

/// Move the node onto green: writes pause until green has everything blue
/// committed, then resume on green, with blue following it for a rollback.
/// In a Patroni cluster, the part that waits for green, once every node's
/// `apid` is paused (`step`).
#[utoipa::path(
    post,
    path = "/v1/postgres/upgrade/cutover",
    tag = "postgres",
    operation_id = "pg_upgrade_cutover",
    extensions(("x-roles" = json!(["cluster:admin"]))),
    responses(
        (status = 200, body = PgUpgradeCutover),
        (status = 409, description = "Nothing to cut over to, or green isn't caught up", body = Problem),
        (status = 503, description = "Green didn't catch up in time: back on blue, nothing changed", body = Problem),
    )
)]
async fn upgrade_cutover(
    State(state): State<NodeState>,
) -> Result<Json<PgUpgradeCutover>, ApiError> {
    if ha::on(&state) {
        return tokio::spawn(async move { ha::switch(&state, Direction::Forward).await })
            .await
            .map_err(internal)?
            .map(Json);
    }
    tokio::spawn(async move { switch(&state, Direction::Forward).await })
        .await
        .map_err(internal)?
        .map(Json)
}

/// Back onto blue, within the rollback window: the same cutover, reversed.
#[utoipa::path(
    post,
    path = "/v1/postgres/upgrade/rollback",
    tag = "postgres",
    operation_id = "pg_upgrade_rollback",
    extensions(("x-roles" = json!(["cluster:admin"]))),
    responses(
        (status = 200, body = PgUpgradeCutover),
        (status = 409, description = "No cutover to roll back", body = Problem),
        (status = 503, description = "Blue didn't catch up in time: still on green", body = Problem),
    )
)]
async fn upgrade_rollback(
    State(state): State<NodeState>,
) -> Result<Json<PgUpgradeCutover>, ApiError> {
    if ha::on(&state) {
        return tokio::spawn(async move { ha::switch(&state, Direction::Back).await })
            .await
            .map_err(internal)?
            .map(Json);
    }
    tokio::spawn(async move { switch(&state, Direction::Back).await })
        .await
        .map_err(internal)?
        .map(Json)
}

/// End the rollback window: stop following green with blue, and drop blue.
#[utoipa::path(
    post,
    path = "/v1/postgres/upgrade/finish",
    tag = "postgres",
    operation_id = "pg_upgrade_finish",
    extensions(("x-roles" = json!(["cluster:admin"]))),
    responses(
        (status = 200, body = PgUpgradeStatus),
        (status = 409, description = "No cutover to finish", body = Problem),
    )
)]
async fn upgrade_finish(State(state): State<NodeState>) -> Result<Json<PgUpgradeStatus>, ApiError> {
    if ha::on(&state) {
        return tokio::spawn(async move { ha::finish(&state).await })
            .await
            .map_err(internal)?
            .map(Json);
    }
    tokio::spawn(async move { finish(&state).await })
        .await
        .map_err(internal)?
        .map(Json)
}

/// Before cutover: drop green, and the publication on blue.
#[utoipa::path(
    post,
    path = "/v1/postgres/upgrade/abort",
    tag = "postgres",
    operation_id = "pg_upgrade_abort",
    extensions(("x-roles" = json!(["cluster:admin"]))),
    responses(
        (status = 200, body = PgUpgradeStatus),
        (status = 409, description = "Nothing to abort, or already cut over: roll back instead", body = Problem),
    )
)]
async fn upgrade_abort(State(state): State<NodeState>) -> Result<Json<PgUpgradeStatus>, ApiError> {
    if ha::on(&state) {
        return tokio::spawn(async move { ha::abort(&state).await })
            .await
            .map_err(internal)?
            .map(Json);
    }
    tokio::spawn(async move { abort(&state).await })
        .await
        .map_err(internal)?
        .map(Json)
}

/// One query as the superuser, on the instance at `port`. Its session can
/// write while the instance is read-only for everyone else.
async fn sql(b: &Backups, port: u16, db: &str, query: &str) -> Result<String, ApiError> {
    let mut cmd = Command::new("runuser");
    cmd.env("PGOPTIONS", "-c default_transaction_read_only=off");
    cmd.args([
        "-u",
        &b.pg_user,
        "--",
        "psql",
        "-X",
        "-v",
        "ON_ERROR_STOP=1",
    ])
    .args([
        "-h",
        SOCKET,
        "-p",
        &port.to_string(),
        "-U",
        "postgres",
        "-d",
        db,
        "-tAc",
        query,
    ]);
    output(&mut cmd).await
}

/// User databases: every one but `postgres` and the templates.
async fn databases(b: &Backups, port: u16) -> Result<Vec<String>, ApiError> {
    let out = sql(
        b,
        port,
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

fn bin(layout: &Layout, major: u32) -> Result<&Path, ApiError> {
    layout
        .postgres_majors
        .get(&major)
        .map(|p| p.as_path())
        .ok_or_else(|| conflict(format!("this image has no Postgres {major}")))
}

/// Publication and subscription names, per database and direction.
fn names(db: &str, dir: Direction) -> String {
    match dir {
        Direction::Forward => format!("anastro_upgrade_{db}"),
        Direction::Back => format!("anastro_rollback_{db}"),
    }
}

async fn preflight(b: &Backups, layout: &Layout, to: u32) -> PgUpgradePlan {
    let from = active(layout);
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
    check(
        "binaries",
        to > from && layout.postgres_majors.contains_key(&to),
        if to <= from {
            format!("the node runs Postgres {from}: upgrade to a later major")
        } else if layout.postgres_majors.contains_key(&to) {
            format!("the image ships Postgres {to}")
        } else {
            format!(
                "the image ships Postgres {} only",
                layout
                    .postgres_majors
                    .keys()
                    .map(u32::to_string)
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        },
    );
    match sql(b, PORT, "postgres", "show wal_level").await {
        Ok(level) => check(
            "wal-level",
            level.trim() == "logical",
            format!("wal_level is {}", level.trim()),
        ),
        Err(e) => check("wal-level", false, e.detail.unwrap_or_default()),
    }
    let mut missing = Vec::new();
    for db in databases(b, PORT).await.unwrap_or_default() {
        let out = sql(
            b,
            PORT,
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
    let size: u64 = sql(
        b,
        PORT,
        "postgres",
        "select sum(pg_database_size(datname)) from pg_database",
    )
    .await
    .ok()
    .and_then(|s| s.trim().parse().ok())
    .unwrap_or_default();
    let free = free_bytes(Path::new("/var/lib/postgresql")).unwrap_or_default();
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

fn free_bytes(path: &Path) -> Option<u64> {
    let out = std::process::Command::new("df")
        .args(["-B1", "--output=avail"])
        .arg(path)
        .output()
        .ok()?;
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .nth(1)?
        .trim()
        .parse()
        .ok()
}

/// Run `major` from `dir` as the other instance: port 5433, archiving with
/// the environment `render_other` wrote.
async fn start_other(b: &Backups, layout: &Layout, major: u32, dir: &Path) -> Result<(), ApiError> {
    systemctl("stop", OTHER).await.ok();
    systemctl("reset-failed", OTHER).await.ok();
    let since = format!("@{}", OffsetDateTime::now_utc().unix_timestamp());
    output(
        Command::new("systemd-run")
            .args(["--unit", OTHER, "--collect", "--quiet"])
            .args(["-p", "User=postgres", "-p", "Group=postgres"])
            .args(["-p", "KillSignal=SIGINT", "-p", "TimeoutStopSec=120"])
            .arg(bin(layout, major)?.join("postgres"))
            .arg("-D")
            .arg(dir)
            .arg(format!("--config_file={}", layout.postgres_conf.display()))
            .arg(format!(
                "--archive_command=ANASTRO_WALG_ENV={} {} wal-push %p",
                b.other_env().display(),
                b.walg.display()
            ))
            .args([
                &format!("--port={OTHER_PORT}"),
                "--archive_mode=on",
                "--wal_level=logical",
                // So green confirms what it has applied quickly at cutover.
                "--wal_receiver_status_interval=1",
            ]),
    )
    .await?;
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        if sql(b, OTHER_PORT, "postgres", "select 1").await.is_ok() {
            return Ok(());
        }
        if Instant::now() > deadline || systemctl("is-active", OTHER).await.is_err() {
            return Err(ApiError::new(
                StatusCode::SERVICE_UNAVAILABLE,
                why(OTHER, &since).await,
            ));
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
}

async fn wait_ready(b: &Backups, port: u16) -> Result<(), ApiError> {
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        if sql(b, port, "postgres", "select 1").await.is_ok() {
            return Ok(());
        }
        if Instant::now() > deadline {
            return Err(ApiError::new(
                StatusCode::SERVICE_UNAVAILABLE,
                format!("Postgres on port {port} didn't come up"),
            ));
        }
        tokio::time::sleep(Duration::from_millis(300)).await;
    }
}

async fn start(state: &NodeState, to: u32) -> Result<PgUpgradeStatus, ApiError> {
    let layout = layout(state)?;
    let b = backups(state)?;
    let _applying = state.config.applying.lock().await;
    let plan = preflight(b, layout, to).await;
    if !plan.ok {
        let failed: Vec<_> = plan
            .checks
            .iter()
            .filter(|c| !c.ok)
            .map(|c| format!("{}: {}", c.name, c.detail))
            .collect();
        return Err(conflict(format!("preflight: {}", failed.join("; "))));
    }
    let from = plan.from;
    let dir = single_pgdata(to);
    let started_at = OffsetDateTime::now_utc();
    let to_prefix = format!("pg{to}-{}", started_at.unix_timestamp());
    tracing::warn!(from, to, "building green for a major upgrade");
    let result = async {
        if dir.exists() {
            std::fs::remove_dir_all(&dir).map_err(internal)?;
        }
        // As blue was made: its encoding, locale and checksums.
        let out = sql(
            b,
            PORT,
            "postgres",
            "select pg_encoding_to_char(encoding), datcollate, datctype, current_setting('data_checksums') \
             from pg_database where datname = 'template1'",
        )
        .await?;
        let cols: Vec<&str> = out.trim().split('|').collect();
        let [encoding, collate, ctype, checksums] = cols[..] else {
            return Err(internal(format!("template1: {out}")));
        };
        migrations(b, PORT, true).await?;
        let mut initdb = Command::new("runuser");
        initdb
            .args(["-u", "postgres", "--"])
            .arg(bin(layout, to)?.join("initdb"))
            .arg("-D")
            .arg(&dir)
            .args(["-U", "postgres", &format!("--encoding={encoding}")])
            .args([&format!("--lc-collate={collate}"), &format!("--lc-ctype={ctype}")])
            .arg(if checksums == "on" {
                "--data-checksums"
            } else {
                "--no-data-checksums"
            });
        output(&mut initdb).await?;
        render_other(state, Some(&to_prefix))?;
        start_other(b, layout, to, &dir).await?;

        // Roles, then each database's schema, with the new major's tools.
        let tools = bin(layout, to)?;
        let src = format!("-h {SOCKET} -p {PORT} -U postgres");
        let dst = format!("-h {SOCKET} -p {OTHER_PORT} -U postgres");
        shell(&format!(
            "{t}/pg_dumpall {src} --roles-only | {t}/psql -X -q {dst} -d postgres",
            t = tools.display()
        ))
        .await?;
        let dbs = databases(b, PORT).await?;
        for db in &dbs {
            shell(&format!(
                "{t}/pg_dump {src} --schema-only --create {db} | {t}/psql -X -q -v ON_ERROR_STOP=1 {dst} -d postgres",
                t = tools.display()
            ))
            .await?;
        }
        migrations(b, OTHER_PORT, true).await?;
        for db in &dbs {
            let name = names(db, Direction::Forward);
            sql(b, PORT, db, &format!("create publication {name} for all tables with (publish_via_partition_root = true)")).await?;
            sql(
                b,
                OTHER_PORT,
                db,
                &format!("create subscription {name} connection 'host={SOCKET} port={PORT} dbname={db} user=postgres' publication {name}"),
            )
            .await?;
        }
        let mut st = read(layout);
        let mut u = Upgrade {
            from,
            to,
            phase: PgUpgradePhase::Replicating,
            started_at,
            cut_over_at: None,
            from_prefix: st.prefix.clone(),
            to_prefix: to_prefix.clone(),
            backed_up: false,
        };
        st.active = Some(from);
        st.upgrade = Some(u.clone());
        write(layout, &st)?;
        u.backed_up = green_backup(state, &u).await?;
        st.upgrade = Some(u);
        write(layout, &st)?;
        Ok(())
    }
    .await;
    if let Err(e) = result {
        tracing::error!(error = ?e.detail, "building green failed; dropping it");
        drop_green(b, layout, to).await;
        return Err(e);
    }
    tracing::warn!(from, to, "green replicates from blue");
    status(b, layout).await
}

/// WAL-G's environment for the instance on 5433, archiving under `prefix`.
fn render_other(state: &NodeState, prefix: Option<&str>) -> Result<(), ApiError> {
    let b = backups(state)?;
    let cfg = state.config.config().ok_or_else(super::config::no_config)?;
    b.render_to(&cfg, &b.other_env(), prefix, Some(OTHER_PORT))
        .map(drop)
        .map_err(internal)
}

/// Green's first base backup, under its own prefix (§6.5), so it's backed up
/// from its first write. False with backups off.
async fn green_backup(state: &NodeState, u: &Upgrade) -> Result<bool, ApiError> {
    let b = backups(state)?;
    let cfg = state.config.config().ok_or_else(super::config::no_config)?;
    if !cfg.backup.enabled {
        return Ok(false);
    }
    render_other(state, Some(&u.to_prefix))?;
    tracing::info!(prefix = u.to_prefix, "base backup of green");
    let mut cmd = b.walg(&["backup-push", &single_pgdata(u.to).to_string_lossy()]);
    output(cmd.env("ANASTRO_WALG_ENV", b.other_env()))
        .await
        .map_err(|e| {
            ApiError::new(
                e.status,
                format!("green's base backup: {}", e.detail.unwrap_or_default()),
            )
        })?;
    Ok(true)
}

/// A shell pipeline as `postgres`.
async fn shell(script: &str) -> Result<String, ApiError> {
    output(Command::new("runuser").args([
        "-u",
        "postgres",
        "--",
        "/bin/sh",
        "-euc",
        &format!("set -o pipefail; {script}"),
    ]))
    .await
}

/// Freeze `apid`'s migrations in every database on the instance at `port`, or
/// thaw them: logical replication carries no DDL (§6.5). Freezing waits out
/// a migration under way.
async fn migrations(b: &Backups, port: u16, frozen: bool) -> Result<(), ApiError> {
    for db in databases(b, port).await? {
        let set = if frozen {
            format!("set {MIGRATIONS_SETTING} = 'frozen'")
        } else {
            format!("reset {MIGRATIONS_SETTING}")
        };
        sql(b, port, "postgres", &format!("alter database {db} {set}")).await?;
        if frozen {
            sql(
                b,
                port,
                &db,
                &format!("select pg_advisory_lock({MIGRATION_LOCK}), pg_advisory_unlock({MIGRATION_LOCK})"),
            )
            .await?;
        }
    }
    Ok(())
}

/// Undo `start`: subscriptions (and so their slots on blue), publications,
/// the other instance and green's data.
async fn drop_green(b: &Backups, layout: &Layout, to: u32) {
    for db in databases(b, OTHER_PORT).await.unwrap_or_default() {
        let name = names(&db, Direction::Forward);
        sql(
            b,
            OTHER_PORT,
            &db,
            &format!("drop subscription if exists {name}"),
        )
        .await
        .ok();
    }
    for db in databases(b, PORT).await.unwrap_or_default() {
        let name = names(&db, Direction::Forward);
        sql(b, PORT, &db, &format!("drop publication if exists {name}"))
            .await
            .ok();
        // A subscription that never connected leaves its slot behind.
        sql(b, PORT, "postgres", &format!("select pg_drop_replication_slot(slot_name) from pg_replication_slots where slot_name = '{name}'")).await.ok();
    }
    systemctl("stop", OTHER).await.ok();
    std::fs::remove_dir_all(single_pgdata(to)).ok();
    if let Err(e) = migrations(b, PORT, false).await {
        tracing::error!(error = ?e.detail, "thawing migrations");
    }
    let mut st = read(layout);
    st.upgrade = None;
    write(layout, &st).ok();
}

async fn status(b: &Backups, layout: &Layout) -> Result<PgUpgradeStatus, ApiError> {
    let st = read(layout);
    let mut s = PgUpgradeStatus {
        active: st.active.unwrap_or_else(|| layout.default_major()),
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
    s.attempt = Some(u.to_prefix.clone());
    s.from = Some(u.from);
    s.to = Some(u.to);
    s.phase = Some(u.phase);
    s.started_at = Some(u.started_at);
    s.cut_over_at = u.cut_over_at;
    // Who follows whom: green follows blue before cutover, blue green after.
    let dir = match u.phase {
        PgUpgradePhase::Replicating => Direction::Forward,
        PgUpgradePhase::CutOver => Direction::Back,
    };
    for db in databases(b, PORT).await? {
        let name = names(&db, dir);
        if let Ok(out) = sql(
            b,
            OTHER_PORT,
            &db,
            "select count(*), count(*) filter (where srsubstate = 'r') from pg_subscription_rel",
        )
        .await
            && let Some((all, ready)) = out.trim().split_once('|')
        {
            s.tables += all.parse::<u64>().unwrap_or_default();
            s.tables_ready += ready.parse::<u64>().unwrap_or_default();
        }
        if let Ok(lag) = sql(
            b,
            PORT,
            "postgres",
            &format!("select pg_wal_lsn_diff(pg_current_wal_lsn(), confirmed_flush_lsn)::bigint from pg_replication_slots where slot_name = '{name}'"),
        )
        .await
            && let Ok(lag) = lag.trim().parse::<i64>()
        {
            s.lag_bytes = Some(s.lag_bytes.unwrap_or_default() + lag);
        }
        let here = super::verify::counts_at(b, Path::new(SOCKET), PORT, &db)
            .await
            .unwrap_or_default();
        let there = super::verify::counts_at(b, Path::new(SOCKET), OTHER_PORT, &db)
            .await
            .unwrap_or_default();
        for (table, n) in &here {
            match there.get(table) {
                Some(m) if m == n => {}
                Some(m) => s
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Direction {
    /// Blue to green: the cutover.
    Forward,
    /// Green to blue: the rollback.
    Back,
}

/// Cutover or rollback: move writes from the instance on 5432 to the one on
/// 5433, which follows it, without losing any.
async fn switch(state: &NodeState, dir: Direction) -> Result<PgUpgradeCutover, ApiError> {
    let layout = layout(state)?;
    let b = backups(state)?;
    let _applying = state.config.applying.lock().await;
    let _running = b
        .running
        .try_lock()
        .map_err(|_| conflict("a base backup is running"))?;
    let mut st = read(layout);
    let Some(mut u) = st.upgrade.clone() else {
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
    let dbs = databases(b, PORT).await?;
    if dir == Direction::Forward {
        let s = status(b, layout).await?;
        if s.tables == 0 || s.tables_ready < s.tables {
            return Err(conflict(format!(
                "green has copied {} of {} tables: wait for `anastroctl cluster postgres upgrade status`",
                s.tables_ready, s.tables
            )));
        }
        // Backups were off when it started.
        if !u.backed_up {
            u.backed_up = green_backup(state, &u).await?;
            st.upgrade = Some(u.clone());
            write(layout, &st)?;
        }
    }

    tracing::warn!(from, to, "cutting Postgres over: writes pause");
    let paused = Instant::now();
    let mut apid = pause_apid(layout).await?;
    let read_only_at = |port: u16, on: bool| {
        let q = if on {
            "alter system set default_transaction_read_only = on"
        } else {
            "alter system reset default_transaction_read_only"
        };
        async move {
            sql(b, port, "postgres", q).await?;
            sql(b, port, "postgres", "select pg_reload_conf()").await
        }
    };
    let read_only = |on: bool| read_only_at(PORT, on);
    let caught_up = async {
        read_only(true).await?;
        // apid closes its own sessions, so no read of its is cut off.
        if let Some(c) = &mut apid
            && let Err(e) = c.hold().await
        {
            tracing::warn!(error = %e, "holding apid's reads");
        }
        // Nothing can commit after this: the sessions left are ended.
        sql(
            b,
            PORT,
            "postgres",
            "select count(pg_terminate_backend(pid)) from pg_stat_activity where backend_type = 'client backend' and pid <> pg_backend_pid()",
        )
        .await?;
        if let Some(c) = &mut apid
            && let Err(e) = c.repoint(None).await
        {
            tracing::warn!(error = %e, "letting apid's reads go on");
        }
        let last = sql(b, PORT, "postgres", "select pg_current_wal_lsn()").await?;
        let last = last.trim().to_owned();
        let deadline = Instant::now() + MAX_WRITE_PAUSE;
        loop {
            let mut behind = false;
            for db in &dbs {
                let out = sql(
                    b,
                    PORT,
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
                        "the other instance didn't apply up to {last} within {}s: writes resumed where they were",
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
            read_only(false).await.ok();
            if let Some(c) = &mut apid {
                c.resume().await.ok();
            }
            return Err(e);
        }
    };

    // Sequences: logical replication doesn't carry them.
    for db in &dbs {
        let seqs = sql(
            b,
            PORT,
            db,
            "select format('%I.%I', schemaname, sequencename), last_value from pg_sequences where last_value is not null",
        )
        .await?;
        for (seq, value) in seqs.lines().filter_map(|l| l.split_once('|')) {
            sql(
                b,
                OTHER_PORT,
                db,
                &format!("select setval('{seq}', {value})"),
            )
            .await?;
        }
        let name = names(db, following);
        // Drops its slot on this side too.
        sql(b, OTHER_PORT, db, &format!("drop subscription {name}")).await?;
        sql(b, PORT, db, &format!("drop publication if exists {name}")).await?;
    }
    // The instance writes leave stays read-only until it's off 5432, where
    // clients are: a write it took now would be on neither side's way.
    // Green takes writes only once blue follows it: none can go missing
    // from a rollback.
    if dir == Direction::Forward {
        read_only_at(OTHER_PORT, true).await?;
    }

    // The instance on 5433 becomes postgresql.service.
    st.history.push(Era {
        major: from,
        prefix: st.prefix.clone(),
        until: OffsetDateTime::now_utc(),
    });
    st.active = Some(to);
    // Green archived from a base backup of its own.
    st.base_backup_due = dir == Direction::Back || !u.backed_up;
    match dir {
        Direction::Forward => {
            st.prefix = Some(u.to_prefix.clone());
            u.phase = PgUpgradePhase::CutOver;
            u.cut_over_at = Some(OffsetDateTime::now_utc());
            st.upgrade = Some(u.clone());
        }
        Direction::Back => {
            st.prefix = u.from_prefix.clone();
            st.upgrade = None;
        }
    }
    write(layout, &st)?;
    // Its reads wait while no Postgres is on 5432.
    if let Some(c) = &mut apid
        && let Err(e) = c.hold().await
    {
        tracing::warn!(error = %e, "holding apid's reads");
    }
    systemctl("stop", OTHER).await?;
    systemctl("stop", POSTGRESQL).await?;
    *b.prefix.lock().expect("prefix lock") = st.prefix.clone();
    let cfg = state.config.config().ok_or_else(super::config::no_config)?;
    b.render(&cfg).map_err(internal)?;
    let plan = services::plan(&cfg, layout).map_err(internal)?;
    services::write(&plan.files).map_err(internal)?;
    output(Command::new("systemctl").arg("daemon-reload")).await?;
    systemctl("start", POSTGRESQL).await?;
    wait_ready(b, PORT).await?;
    // Reads go on, on the instance writes now go to; writes wait for it to
    // take them.
    if let Some(c) = &mut apid
        && let Err(e) = c.repoint(None).await
    {
        tracing::warn!(error = %e, "repointing apid");
    }

    match dir {
        // Blue follows green from here, for a rollback.
        Direction::Forward => {
            render_other(state, u.from_prefix.as_deref())?;
            start_other(b, layout, from, &single_pgdata(from)).await?;
            read_only_at(OTHER_PORT, false).await?;
            for db in &dbs {
                let name = names(db, Direction::Back);
                sql(b, PORT, db, &format!("create publication {name} for all tables with (publish_via_partition_root = true)")).await?;
                sql(
                    b,
                    OTHER_PORT,
                    db,
                    &format!("create subscription {name} connection 'host={SOCKET} port={PORT} dbname={db} user=postgres' publication {name} with (copy_data = false)"),
                )
                .await?;
            }
            read_only(false).await?;
        }
        Direction::Back => {
            std::fs::remove_dir_all(single_pgdata(from)).ok();
            if let Err(e) = migrations(b, PORT, false).await {
                tracing::error!(error = ?e.detail, "thawing migrations");
            }
        }
    }
    if let Some(c) = &mut apid
        && let Err(e) = c.resume().await
    {
        tracing::warn!(error = %e, "resuming apid's writes");
    }
    drop(apid);
    let pause = paused.elapsed();
    tracing::warn!(
        from,
        to,
        pause_ms = pause.as_millis() as u64,
        lsn = last,
        "cut Postgres over"
    );
    restart_machined();
    Ok(PgUpgradeCutover {
        from,
        to,
        lsn: last,
        pause_ms: pause.as_millis() as u64,
    })
}

/// Pause `apid`'s writes for a cutover (§6.2): they wait rather than fail.
/// Dropping the client resumes them, so every early return does. None when
/// `apid` isn't answering: there's nothing to pause.
async fn pause_apid(layout: &Layout) -> Result<Option<control::Client>, ApiError> {
    let mut client = match control::Client::connect(&layout.apid_control).await {
        Ok(c) => c,
        Err(e) => {
            tracing::warn!(error = %e, "apid takes no pause: its writes fail during the cutover");
            return Ok(None);
        }
    };
    client.pause().await.map_err(|e| {
        ApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            format!("couldn't pause apid's writes ({e}): nothing changed"),
        )
    })?;
    Ok(Some(client))
}

async fn finish(state: &NodeState) -> Result<PgUpgradeStatus, ApiError> {
    let layout = layout(state)?;
    let b = backups(state)?;
    let _applying = state.config.applying.lock().await;
    let mut st = read(layout);
    let Some(u) = st
        .upgrade
        .clone()
        .filter(|u| u.phase == PgUpgradePhase::CutOver)
    else {
        return Err(conflict("no cutover to finish"));
    };
    for db in databases(b, PORT).await? {
        let name = names(&db, Direction::Back);
        sql(
            b,
            OTHER_PORT,
            &db,
            &format!("drop subscription if exists {name}"),
        )
        .await?;
        sql(b, PORT, &db, &format!("drop publication if exists {name}")).await?;
    }
    migrations(b, PORT, false).await?;
    systemctl("stop", OTHER).await?;
    std::fs::remove_dir_all(single_pgdata(u.from)).map_err(internal)?;
    st.upgrade = None;
    write(layout, &st)?;
    tracing::warn!(
        from = u.from,
        to = u.to,
        "finished the major upgrade; dropped blue"
    );
    status(b, layout).await
}

async fn abort(state: &NodeState) -> Result<PgUpgradeStatus, ApiError> {
    let layout = layout(state)?;
    let b = backups(state)?;
    let _applying = state.config.applying.lock().await;
    let Some(u) = read(layout).upgrade else {
        return Err(conflict("no major upgrade under way"));
    };
    if u.phase != PgUpgradePhase::Replicating {
        return Err(conflict("already cut over: roll back instead"));
    }
    drop_green(b, layout, u.to).await;
    tracing::warn!(from = u.from, to = u.to, "aborted the major upgrade");
    status(b, layout).await
}

/// A restored database has no upgrade under way, though it may come from a
/// moment one was: thaw its migrations and drop the upgrade's publications.
pub(super) async fn restored(b: &Backups) -> Result<(), ApiError> {
    migrations(b, PORT, false).await?;
    for db in databases(b, PORT).await? {
        let pubs = sql(
            b,
            PORT,
            &db,
            "select pubname from pg_publication where pubname like 'anastro\\_upgrade\\_%' or pubname like 'anastro\\_rollback\\_%'",
        )
        .await?;
        for name in pubs.lines().filter(|l| !l.is_empty()) {
            sql(b, PORT, &db, &format!("drop publication {name}")).await?;
        }
    }
    Ok(())
}

/// Finish a cutover once `postgres.upgrade.rollback_window` has passed (§6.5).
async fn finish_when_due(state: NodeState) {
    let mut failed = None;
    loop {
        tokio::time::sleep(Duration::from_secs(10)).await;
        let (Some(layout), Some(cfg)) = (state.layout.as_deref(), state.config.config()) else {
            continue;
        };
        let Some(window) = cfg.postgres.upgrade.rollback_window() else {
            continue;
        };
        let cut_over_at = read(layout)
            .upgrade
            .filter(|u| u.phase == PgUpgradePhase::CutOver)
            .and_then(|u| u.cut_over_at);
        if cut_over_at.is_none_or(|at| OffsetDateTime::now_utc() < at + window) {
            continue;
        }
        if failed.is_none() {
            tracing::warn!(
                rollback_window = cfg.postgres.upgrade.rollback_window,
                "the rollback window has passed: finishing the major upgrade"
            );
        }
        // In a Patroni cluster, each node finishes on its own.
        let finished = if services::ha(&cfg) {
            ha::finish(&state).await
        } else {
            finish(&state).await
        };
        match finished {
            Ok(_) => failed = None,
            Err(e) => {
                if failed.as_ref() != e.detail.as_ref() {
                    tracing::error!(error = ?e.detail, "finishing the major upgrade");
                }
                failed = e.detail;
            }
        }
    }
}

/// The major and prefix a restore to `target` needs, if not the running
/// one's: `target` is before a cutover, so it's in the backups of the major
/// the node ran then.
pub(super) fn era(layout: &Layout, target: Option<OffsetDateTime>) -> Option<Era> {
    let t = target?;
    read(layout).history.into_iter().find(|e| t < e.until)
}

/// Run `era`'s major and archive under its prefix from here on, as a restore
/// into its backups leaves the node: the cutovers since are history no more.
/// Returns the state `put_back` restores if the restore fails.
pub(super) fn enter(layout: &Layout, era: &Era) -> Result<PgState, ApiError> {
    let before = read(layout);
    let mut st = before.clone();
    st.active = Some(era.major);
    st.prefix = era.prefix.clone();
    st.history.retain(|e| e.until < era.until);
    st.base_backup_due = false;
    write(layout, &st)?;
    Ok(before)
}

/// Undo `enter`, and archive where the node did before.
pub(super) fn put_back(layout: &Layout, b: &Backups, st: &PgState) {
    if let Err(e) = write(layout, st) {
        tracing::error!(error = ?e.detail, "putting the Postgres state back");
    }
    *b.prefix.lock().expect("prefix lock") = st.prefix.clone();
}

/// After the reply: machined starts again, with the major it now runs.
pub(super) fn restart_machined() {
    tokio::spawn(async {
        tokio::time::sleep(Duration::from_secs(1)).await;
        tracing::warn!("restarting machined for the services it now runs");
        std::process::exit(0);
    });
}

/// On machined's start: run the other instance an upgrade needs, and take
/// the base backup a cutover left due.
pub async fn resume(state: &NodeState) {
    if ha::on(state) {
        return ha::resume(state).await;
    }
    let (Some(layout), Some(b)) = (state.layout.as_deref(), state.backups.as_deref()) else {
        return;
    };
    tokio::spawn(finish_when_due(state.clone()));
    let st = read(layout);
    if let Some(u) = &st.upgrade {
        let (major, prefix) = match u.phase {
            PgUpgradePhase::Replicating => (u.to, Some(u.to_prefix.as_str())),
            PgUpgradePhase::CutOver => (u.from, u.from_prefix.as_deref()),
        };
        let dir = single_pgdata(major);
        if systemctl("is-active", OTHER).await.is_err()
            && let Err(e) = async {
                wait_ready(b, PORT).await?;
                render_other(state, prefix)?;
                start_other(b, layout, major, &dir).await
            }
            .await
        {
            tracing::error!(error = ?e.detail, major, "starting the other Postgres of the major upgrade");
        }
    }
    if st.base_backup_due && state.config.config().is_some_and(|c| c.backup.enabled) {
        match super::backup::base_backup(state).await {
            Ok(bb) => {
                tracing::info!(backup = bb.name, "base backup after a Postgres cutover");
                let mut st = read(layout);
                st.base_backup_due = false;
                write(layout, &st).ok();
            }
            Err(e) => tracing::error!(error = ?e.detail, "base backup after a Postgres cutover"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn state_round_trips_and_defaults() {
        let st: PgState = serde_json::from_str("{}").unwrap();
        assert!(st.active.is_none() && st.upgrade.is_none() && !st.base_backup_due);
        let st = PgState {
            active: Some(17),
            upgrade: Some(Upgrade {
                from: 17,
                to: 18,
                phase: PgUpgradePhase::CutOver,
                started_at: OffsetDateTime::UNIX_EPOCH,
                cut_over_at: None,
                from_prefix: None,
                to_prefix: "pg18-0".into(),
                backed_up: true,
            }),
            base_backup_due: true,
            prefix: None,
            history: vec![Era {
                major: 17,
                prefix: None,
                until: OffsetDateTime::UNIX_EPOCH,
            }],
        };
        let back: PgState = serde_json::from_str(&serde_json::to_string(&st).unwrap()).unwrap();
        assert_eq!(back.upgrade.unwrap().phase, PgUpgradePhase::CutOver);
        assert_eq!(back.history[0].until, OffsetDateTime::UNIX_EPOCH);
        assert_eq!(
            names("anastro", Direction::Back),
            "anastro_rollback_anastro"
        );
    }
}
