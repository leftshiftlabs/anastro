//! Restore (§7.4): replace the database with a base backup from the backups
//! store and the WAL archived after it, up to a moment or to the end of the
//! archive. The restored database promotes onto the archive's next timeline
//! and goes on archiving there, so every history stays restorable.
//!
//! In single mode one node does it all. A Patroni cluster is restored in three
//! steps, which `anastroctl cluster backup restore` runs: every node is **held**
//! (Patroni and `apid` stopped, the database set aside, a marker on /var that
//! keeps them stopped across reboots); one node **restores**, wiping the
//! cluster from etcd and bootstrapping a new one from the backup with Patroni's
//! custom bootstrap; then the others are **released** and copy the restored
//! database from it. If the restore fails, releasing with `abort` puts every
//! node's previous database back.

use std::io::Write as _;
use std::os::unix::fs::{MetadataExt, PermissionsExt, chown};
use std::path::{Path, PathBuf};
use std::time::Duration;

use anastro_api_types::{
    BaseBackup, Problem, RestoreRelease, RestoreRequest, RestoreResult, RestoreStep,
};
use anastro_config::Config;
use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use serde_json::{Value, json};
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;
use tokio::process::Command;
use utoipa_axum::{router::OpenApiRouter, routes};

use super::NodeState;
use super::backup::{Backups, backups, internal, list, output, psql};
use super::pg_upgrade;
use super::services::{self, APID, Layout, PATRONI, POSTGRESQL, SCHEDD};
use crate::ApiError;

/// Settings recovery runs with, dropped once the database is promoted.
const RECOVERY: [&str; 4] = [
    "restore_command",
    "recovery_target_action",
    "recovery_target_timeline",
    "recovery_target_time",
];

pub fn router() -> OpenApiRouter<NodeState> {
    OpenApiRouter::new()
        .routes(routes!(restore))
        .routes(routes!(hold))
        .routes(routes!(release))
}

/// Replace the database with one restored from the backups store, as it was
/// at `target_time` or at the end of the archived WAL. In single mode the
/// database being replaced is kept until the restored one is up, and put back
/// if it doesn't come up. In a Patroni cluster every node must be held first;
/// this node then bootstraps a new cluster from the backup and leads it.
#[utoipa::path(
    post,
    path = "/v1/backups/restore",
    tag = "backups",
    operation_id = "restore",
    extensions(("x-roles" = json!(["cluster:admin"]))),
    request_body = RestoreRequest,
    responses(
        (status = 200, description = "The database is restored and running", body = RestoreResult),
        (status = 409, description = "Backups are off, a node isn't held, a backup is running, or no base backup is old enough", body = Problem),
        (status = 503, description = "Fetching the backup or recovering failed: in single mode the previous database is back; in a Patroni cluster the node is held again", body = Problem),
    )
)]
async fn restore(
    State(state): State<NodeState>,
    Json(req): Json<RestoreRequest>,
) -> Result<Json<RestoreResult>, ApiError> {
    // A client that gives up mustn't leave the node halfway.
    tokio::spawn(run(state, req))
        .await
        .map_err(internal)?
        .map(Json)
}

/// Hold this node for a restore of the Patroni cluster: stop `apid` and
/// Patroni and set the database aside, until it's released. In single mode
/// there's nothing to do.
#[utoipa::path(
    post,
    path = "/v1/backups/restore/hold",
    tag = "backups",
    operation_id = "restore_hold",
    extensions(("x-roles" = json!(["cluster:admin"]))),
    responses(
        (status = 200, body = RestoreStep),
        (status = 409, description = "The node can't be held", body = Problem),
    )
)]
async fn hold(State(state): State<NodeState>) -> Result<Json<RestoreStep>, ApiError> {
    tokio::spawn(hold_node(state))
        .await
        .map_err(internal)?
        .map(Json)
}

/// Let a held node run Patroni again: it copies the restored database from the
/// new leader, or, with `abort`, goes back to its previous database.
#[utoipa::path(
    post,
    path = "/v1/backups/restore/release",
    tag = "backups",
    operation_id = "restore_release",
    extensions(("x-roles" = json!(["cluster:admin"]))),
    request_body = RestoreRelease,
    responses(
        (status = 200, body = RestoreStep),
        (status = 409, description = "The node can't be released", body = Problem),
    )
)]
async fn release(
    State(state): State<NodeState>,
    Json(req): Json<RestoreRelease>,
) -> Result<Json<RestoreStep>, ApiError> {
    tokio::spawn(release_node(state, req))
        .await
        .map_err(internal)?
        .map(Json)
}

fn conflict(msg: impl Into<String>) -> ApiError {
    ApiError::new(StatusCode::CONFLICT, msg)
}

/// What every step needs: WAL-G, the config, and services machined manages.
fn setup(state: &NodeState) -> Result<(&Backups, Config, &Layout), ApiError> {
    let b = backups(state)?;
    let cfg = state.config.config().ok_or_else(super::config::no_config)?;
    let layout = state.layout.as_deref().ok_or_else(|| {
        conflict("machined doesn't manage this node's services, so it can't restore its database")
    })?;
    Ok((b, cfg, layout))
}

/// Where the database being replaced waits.
fn previous(b: &Backups) -> PathBuf {
    b.pgdata.with_extension("pre-restore")
}

async fn run(state: NodeState, req: RestoreRequest) -> Result<RestoreResult, ApiError> {
    let (b, cfg, layout) = setup(&state)?;
    if !cfg.backup.enabled {
        return Err(conflict(
            "backups are off (backup.enabled): turn them on to restore from backup.store",
        ));
    }
    let _applying = state.config.applying.lock().await;
    let _running = b
        .running
        .try_lock()
        .map_err(|_| conflict("a base backup is running"))?;
    let ha = services::ha(&cfg);
    if pg_upgrade::under_way(layout) {
        return Err(conflict(
            "a Postgres major upgrade is under way: finish, roll back or abort it first",
        ));
    }
    // Before a major upgrade's cutover: the backups of the major it left.
    let era = if ha {
        None
    } else {
        pg_upgrade::era(layout, req.target_time)
    };
    let prefix = b.prefix.lock().expect("prefix lock").clone();
    if let Some(e) = &era {
        if !layout.postgres_majors.contains_key(&e.major) {
            return Err(conflict(format!(
                "that's before the cutover from Postgres {}, which this image no longer ships",
                e.major
            )));
        }
        *b.prefix.lock().expect("prefix lock") = e.prefix.clone();
    }
    let result = async {
        b.render(&cfg).map_err(internal)?;
        let backup = pick(&list(b).await?, req.target_time)?.name.clone();
        tracing::warn!(backup, target = ?req.target_time, major = era.as_ref().map(|e| e.major), "restoring the database");
        let timeline = if ha {
            restore_ha(b, layout, &cfg, &state.node, &backup, req.target_time).await?
        } else {
            restore_single(b, layout, &cfg, era.as_ref(), &backup, req.target_time).await?
        };
        Ok::<_, ApiError>((backup, timeline))
    }
    .await;
    if result.is_err() && era.is_some() {
        *b.prefix.lock().expect("prefix lock") = prefix;
        b.render(&cfg).ok();
    }
    let (backup, timeline) = result?;
    if !ha && let Err(e) = pg_upgrade::restored(b).await {
        tracing::error!(error = ?e.detail, "clearing a major upgrade from the restored database");
    }
    if let Err(e) = fence_dwfs(b, req.target_time).await {
        tracing::error!(error = ?e.detail, "fencing DWFS runners after the restore");
    }
    systemctl("start", APID).await?;
    systemctl("start", SCHEDD).await?;
    if era.is_some() {
        pg_upgrade::restart_machined();
    }
    tracing::warn!(backup, timeline, "restored the database");
    Ok(RestoreResult {
        node: state.node.clone(),
        backup,
        target_time: req.target_time,
        timeline,
    })
}

/// The workspaces store holds what was written after the target; the restored
/// catalog doesn't (§13.14). Fence every runner and hold DWFS GC until a
/// reindex, before `apid` serves again. A database from before the DWFS
/// schema has nothing to fence.
async fn fence_dwfs(b: &Backups, target: Option<OffsetDateTime>) -> Result<(), ApiError> {
    let target = match target {
        Some(t) => format!("'{}'", t.format(&Rfc3339).map_err(internal)?),
        None => "null".into(),
    };
    let sql = format!(
        "do $$ begin if to_regprocedure('dwfs.begin_restore(timestamptz)') is not null then \
         perform dwfs.begin_restore({target}::timestamptz); end if; end $$"
    );
    let mut cmd = Command::new("runuser");
    cmd.args(["-u", &b.pg_user, "--", "psql", "-X", "-h", &b.pg_socket])
        .args([
            "-U",
            "postgres",
            "-d",
            "anastro",
            "-v",
            "ON_ERROR_STOP=1",
            "-tAc",
        ])
        .arg(sql);
    output(&mut cmd).await?;
    tracing::warn!(restore_target = %target, "fenced DWFS runners; GC waits for a reindex");
    Ok(())
}

/// Restore `backup`, of the running major or of `era`'s, which the node then
/// runs from its own data directory.
async fn restore_single(
    b: &Backups,
    layout: &Layout,
    cfg: &Config,
    era: Option<&pg_upgrade::Era>,
    backup: &str,
    target: Option<OffsetDateTime>,
) -> Result<u32, ApiError> {
    systemctl("stop", APID).await?;
    systemctl("stop", SCHEDD).await?;
    systemctl("stop", POSTGRESQL).await?;
    let previous = previous(b);
    if previous.exists() {
        std::fs::remove_dir_all(&previous).map_err(internal)?;
    }
    std::fs::rename(&b.pgdata, &previous).map_err(internal)?;
    let pgdata = era.map_or_else(|| b.pgdata.clone(), |e| services::single_pgdata(e.major));
    let mut undo = None;
    let result = async {
        if let Some(e) = era {
            if pgdata.exists() {
                std::fs::remove_dir_all(&pgdata).map_err(internal)?;
            }
            undo = Some(pg_upgrade::enter(layout, e)?);
            units(cfg, layout).await?;
        }
        recover(b, &pgdata, &previous, backup, target).await
    }
    .await;
    match result {
        Ok(timeline) => {
            std::fs::remove_dir_all(&previous).ok();
            Ok(timeline)
        }
        Err(e) => {
            tracing::error!(error = ?e.detail, "restoring failed; putting the previous database back");
            systemctl("stop", POSTGRESQL).await.ok();
            std::fs::remove_dir_all(&pgdata).ok();
            // Before Postgres archives again.
            if let Some(st) = &undo {
                pg_upgrade::put_back(layout, b, st);
                b.render(cfg).ok();
                units(cfg, layout).await.ok();
            }
            std::fs::rename(&previous, &b.pgdata).map_err(internal)?;
            systemctl("start", POSTGRESQL).await?;
            systemctl("start", APID).await?;
            systemctl("start", SCHEDD).await?;
            Err(e)
        }
    }
}

async fn restore_ha(
    b: &Backups,
    layout: &Layout,
    cfg: &Config,
    node: &str,
    backup: &str,
    target: Option<OffsetDateTime>,
) -> Result<u32, ApiError> {
    if !layout.restore_hold.exists() {
        return Err(conflict(
            "hold every node first: `anastroctl cluster backup restore` holds them all",
        ));
    }
    if b.pgdata.exists() {
        return Err(conflict(format!(
            "{} is back: hold the node again",
            b.pgdata.display()
        )));
    }
    let plan = services::plan(cfg, layout).map_err(internal)?;
    let url = plan
        .patroni_url()
        .ok_or_else(|| internal("no Patroni address"))?;
    let http = reqwest::Client::builder()
        .timeout(Duration::from_secs(5))
        .build()
        .map_err(internal)?;
    // One running Patroni would bootstrap a cluster of its own, or join this
    // one half made.
    let running = running_peers(cfg, node, &http).await;
    if !running.is_empty() {
        return Err(conflict(format!(
            "Patroni runs on {}: hold every node first",
            running.join(", ")
        )));
    }
    let scope = services::scope(cfg, plan.walg_prefix.as_deref());
    wipe_dcs(&scope, &http).await?;
    let mut bootstrap = plan
        .files
        .iter()
        .find(|f| f.unit == Some(PATRONI) && f.path.ends_with("patroni.yml"))
        .cloned()
        .ok_or_else(|| internal("no Patroni config in the plan"))?;
    bootstrap.content =
        restoring(&bootstrap.content, &b.walg, &b.pgdata, backup, target).map_err(internal)?;

    let since = format!("@{}", OffsetDateTime::now_utc().unix_timestamp());
    let result = async {
        services::write(std::slice::from_ref(&bootstrap)).map_err(internal)?;
        std::fs::remove_file(&layout.restore_hold).map_err(internal)?;
        let owner =
            std::fs::metadata(b.pgdata.parent().unwrap_or(Path::new("/"))).map_err(internal)?;
        std::fs::create_dir(&b.pgdata).map_err(internal)?;
        chown(&b.pgdata, Some(owner.uid()), Some(owner.gid())).map_err(internal)?;
        std::fs::set_permissions(&b.pgdata, std::fs::Permissions::from_mode(0o700))
            .map_err(internal)?;
        // The start resets the restart count too: count from there.
        services::reset_start_limit(PATRONI).await;
        let before = restarts(PATRONI).await?;
        systemctl("start", PATRONI).await?;
        // A failed bootstrap stops Patroni, and systemd starts it again.
        loop {
            let primary = http.get(format!("{url}/primary")).send().await;
            if primary.is_ok_and(|r| r.status().is_success()) {
                break;
            }
            if restarts(PATRONI).await? != before {
                return Err(ApiError::new(
                    StatusCode::SERVICE_UNAVAILABLE,
                    why(PATRONI, &since).await,
                ));
            }
            tokio::time::sleep(Duration::from_secs(2)).await;
        }
        // Bootstrapping is done: back to the config the node always runs.
        services::write(&plan.files).map_err(internal)?;
        systemctl("reload", PATRONI).await?;
        timeline(b).await
    }
    .await;
    match result {
        Ok(timeline) => {
            std::fs::remove_dir_all(previous(b)).ok();
            Ok(timeline)
        }
        Err(e) => {
            tracing::error!(error = ?e.detail, "restoring failed; holding the node again");
            std::fs::write(&layout.restore_hold, "").map_err(internal)?;
            systemctl("stop", PATRONI).await.ok();
            wipe_dcs(&scope, &http).await.ok();
            services::write(&plan.files).ok();
            // Patroni moves the data directory of a failed bootstrap aside.
            let parent = b.pgdata.parent().unwrap_or(Path::new("/"));
            let name = b.pgdata.file_name().unwrap_or_default().to_string_lossy();
            for entry in std::fs::read_dir(parent).into_iter().flatten().flatten() {
                if entry
                    .file_name()
                    .to_string_lossy()
                    .starts_with(&format!("{name}_"))
                {
                    std::fs::remove_dir_all(entry.path()).ok();
                }
            }
            std::fs::remove_dir_all(&b.pgdata).ok();
            Err(e)
        }
    }
}

async fn hold_node(state: NodeState) -> Result<RestoreStep, ApiError> {
    let (b, cfg, layout) = setup(&state)?;
    let mut step = RestoreStep {
        node: state.node.clone(),
        ha: services::ha(&cfg),
        actions: Vec::new(),
    };
    if !step.ha {
        return Ok(step);
    }
    let _applying = state.config.applying.lock().await;
    std::fs::write(&layout.restore_hold, "").map_err(internal)?;
    systemctl("stop", APID).await?;
    systemctl("stop", SCHEDD).await?;
    systemctl("stop", PATRONI).await?;
    step.actions.push("stopped apid and Patroni".into());
    let previous = previous(b);
    match (b.pgdata.exists(), previous.exists()) {
        (true, false) => {
            std::fs::rename(&b.pgdata, &previous).map_err(internal)?;
            step.actions.push("set its database aside".into());
        }
        (true, true) => {
            return Err(conflict(format!(
                "both {} and {} exist: remove one",
                b.pgdata.display(),
                previous.display()
            )));
        }
        (false, true) => step
            .actions
            .push("its database was set aside already".into()),
        (false, false) => step.actions.push("it has no database".into()),
    }
    tracing::warn!("held for a restore");
    Ok(step)
}

async fn release_node(state: NodeState, req: RestoreRelease) -> Result<RestoreStep, ApiError> {
    let (b, cfg, layout) = setup(&state)?;
    let mut step = RestoreStep {
        node: state.node.clone(),
        ha: services::ha(&cfg),
        actions: Vec::new(),
    };
    let _applying = state.config.applying.lock().await;
    if !step.ha || !layout.restore_hold.exists() {
        step.actions.push("it wasn't held".into());
        return Ok(step);
    }
    let previous = previous(b);
    if req.abort {
        if previous.exists() {
            if b.pgdata.exists() {
                std::fs::remove_dir_all(&b.pgdata).map_err(internal)?;
            }
            std::fs::rename(&previous, &b.pgdata).map_err(internal)?;
            step.actions.push("put its previous database back".into());
        }
    } else {
        if previous.exists() {
            std::fs::remove_dir_all(&previous).map_err(internal)?;
            step.actions.push("dropped its previous database".into());
        }
        step.actions
            .push("copies the restored database from the leader".into());
    }
    std::fs::remove_file(&layout.restore_hold).map_err(internal)?;
    systemctl("start", PATRONI).await?;
    systemctl("start", APID).await?;
    systemctl("start", SCHEDD).await?;
    step.actions.push("started Patroni and apid".into());
    tracing::warn!(abort = req.abort, "released from a restore");
    Ok(step)
}

/// `patroni.yml` (JSON) that bootstraps the cluster from `backup` instead of
/// running initdb.
fn restoring(
    yml: &str,
    walg: &Path,
    pgdata: &Path,
    backup: &str,
    target: Option<OffsetDateTime>,
) -> anyhow::Result<String> {
    let mut doc: Value = serde_json::from_str(yml)?;
    let mut recovery = json!({
        "restore_command": format!("{} wal-fetch %f %p", walg.display()),
        "recovery_target_action": "promote",
        "recovery_target_timeline": "latest",
    });
    if let Some(t) = target {
        recovery["recovery_target_time"] = pg_time(t).into();
    }
    doc["bootstrap"]["method"] = "anastro_restore".into();
    doc["bootstrap"]["anastro_restore"] = json!({
        "command": format!("{} backup-fetch {} {backup}", walg.display(), pgdata.display()),
        "no_params": true,
        "recovery_conf": recovery,
    });
    Ok(serde_json::to_string_pretty(&doc)?)
}

/// Control-plane peers whose Patroni answers. One that's down doesn't.
async fn running_peers(cfg: &Config, me: &str, http: &reqwest::Client) -> Vec<String> {
    let Some(members) = cfg.network.private.as_ref().map(|p| &p.members) else {
        return Vec::new();
    };
    let mut running = Vec::new();
    for name in cfg.cluster.control_plane.iter().filter(|n| *n != me) {
        let Some(addr) = members.get(name) else {
            continue;
        };
        if http
            .get(format!("http://{addr}:8008/liveness"))
            .send()
            .await
            .is_ok()
        {
            running.push(name.clone());
        }
    }
    running
}

/// Delete a cluster's keys from etcd (Patroni's `/service/<scope>/`), so a
/// Patroni that starts finds no cluster to join and bootstraps one.
pub(super) async fn wipe_dcs(scope: &str, http: &reqwest::Client) -> Result<(), ApiError> {
    let key = format!("/service/{scope}/").into_bytes();
    let mut end = key.clone();
    *end.last_mut().expect("not empty") += 1;
    let b64 = |b: &[u8]| data_encoding::BASE64.encode(b);
    let resp = http
        .post("http://127.0.0.1:2379/v3/kv/deleterange")
        .json(&json!({ "key": b64(&key), "range_end": b64(&end) }))
        .send()
        .await
        .map_err(|e| ApiError::new(StatusCode::SERVICE_UNAVAILABLE, format!("etcd: {e}")))?;
    if !resp.status().is_success() {
        let text = resp.text().await.unwrap_or_default();
        return Err(ApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            format!("etcd: {}", text.trim()),
        ));
    }
    Ok(())
}

async fn timeline(b: &Backups) -> Result<u32, ApiError> {
    let wal = psql(b, "select pg_walfile_name(pg_current_wal_lsn())").await?;
    u32::from_str_radix(wal.trim().get(..8).unwrap_or_default(), 16)
        .map_err(|e| internal(format!("the timeline of {}: {e}", wal.trim())))
}

/// The newest base backup that finished by `target`.
pub(super) fn pick(
    backups: &[BaseBackup],
    target: Option<OffsetDateTime>,
) -> Result<&BaseBackup, ApiError> {
    let found = match target {
        None => backups.last(),
        Some(t) => backups
            .iter()
            .rev()
            .find(|b| b.finished.is_some_and(|f| f <= t)),
    };
    found.ok_or_else(|| {
        let msg = match (target, backups.first().and_then(|b| b.finished)) {
            (Some(t), Some(oldest)) => format!(
                "no base backup finished by {}: the oldest finished at {}",
                t.format(&Rfc3339).unwrap_or_default(),
                oldest.format(&Rfc3339).unwrap_or_default()
            ),
            _ => "the store holds no base backups".to_owned(),
        };
        ApiError::new(StatusCode::CONFLICT, msg)
    })
}

/// Render the node's units for the major it now runs.
async fn units(cfg: &Config, layout: &Layout) -> Result<(), ApiError> {
    let plan = services::plan(cfg, layout).map_err(internal)?;
    services::write(&plan.files).map_err(internal)?;
    output(Command::new("systemctl").arg("daemon-reload"))
        .await
        .map(drop)
}

/// Fetch `backup` into `pgdata`, a new directory owned like `previous`,
/// replay the archive to `target`, and wait for the promotion. Returns the
/// timeline the database now writes on.
async fn recover(
    b: &Backups,
    pgdata: &Path,
    previous: &Path,
    backup: &str,
    target: Option<OffsetDateTime>,
) -> Result<u32, ApiError> {
    let owner = std::fs::metadata(previous).map_err(internal)?;
    let own = |path: &Path| chown(path, Some(owner.uid()), Some(owner.gid())).map_err(internal);
    std::fs::create_dir(pgdata).map_err(internal)?;
    own(pgdata)?;
    std::fs::set_permissions(pgdata, std::fs::Permissions::from_mode(0o700)).map_err(internal)?;
    output(&mut b.walg(&["backup-fetch", &pgdata.to_string_lossy(), backup])).await?;

    let conf = pgdata.join("postgresql.auto.conf");
    let mut settings = format!(
        "restore_command = '{} wal-fetch %f %p'\nrecovery_target_action = 'promote'\nrecovery_target_timeline = 'latest'\n",
        b.walg.display()
    );
    if let Some(t) = target {
        settings += &format!("recovery_target_time = '{}'\n", pg_time(t));
    }
    std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&conf)
        .and_then(|mut f| f.write_all(settings.as_bytes()))
        .map_err(internal)?;
    own(&conf)?;
    let signal = pgdata.join("recovery.signal");
    std::fs::write(&signal, "").map_err(internal)?;
    own(&signal)?;

    let since = format!("@{}", OffsetDateTime::now_utc().unix_timestamp());
    // The start resets the restart count too: count from there.
    services::reset_start_limit(POSTGRESQL).await;
    let before = restarts(POSTGRESQL).await?;
    let failed = || async {
        ApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            why(POSTGRESQL, &since).await,
        )
    };
    if systemctl("start", POSTGRESQL).await.is_err() {
        return Err(failed().await);
    }
    // Recovery that ends short of its target stops Postgres, and systemd starts
    // it again.
    loop {
        match psql(b, "select pg_is_in_recovery()").await {
            Ok(r) if r.trim() == "f" => break,
            _ if restarts(POSTGRESQL).await? != before => return Err(failed().await),
            _ => tokio::time::sleep(Duration::from_secs(1)).await,
        }
    }
    for setting in RECOVERY {
        psql(b, &format!("alter system reset {setting}")).await?;
    }
    psql(b, "select pg_reload_conf()").await?;
    timeline(b).await
}

/// `recovery_target_time` takes no RFC 3339 `T…Z`.
fn pg_time(t: OffsetDateTime) -> String {
    let t = t.to_offset(time::UtcOffset::UTC);
    format!(
        "{} {:02}:{:02}:{:02}.{:06}+00",
        t.date(),
        t.hour(),
        t.minute(),
        t.second(),
        t.microsecond()
    )
}

pub(super) async fn systemctl(verb: &str, unit: &str) -> Result<(), ApiError> {
    if matches!(verb, "start" | "restart") {
        services::reset_start_limit(unit).await;
    }
    output(Command::new("systemctl").args([verb, unit]))
        .await
        .map(drop)
}

async fn restarts(unit: &str) -> Result<String, ApiError> {
    output(Command::new("systemctl").args(["show", "-p", "NRestarts", "--value", unit])).await
}

/// The unit's last FATAL (or ERROR) since `since`: why recovery stopped.
pub(super) async fn why(unit: &str, since: &str) -> String {
    let log = output(Command::new("journalctl").args(["-u", unit, "-o", "cat", "--since", since]))
        .await
        .unwrap_or_default();
    let last = |word: &str| log.lines().rev().find(|l| l.contains(word));
    match last("FATAL").or_else(|| last("ERROR")) {
        Some(line) => format!("recovery failed: {}", line.trim()),
        None => format!("recovery failed: {unit} didn't come up (journalctl -u {unit})"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(t: &str) -> OffsetDateTime {
        OffsetDateTime::parse(t, &Rfc3339).unwrap()
    }

    fn backup(name: &str, finished: &str) -> BaseBackup {
        BaseBackup {
            name: name.into(),
            finished: Some(at(finished)),
            compressed_size: None,
            uncompressed_size: None,
        }
    }

    #[test]
    fn picks_the_newest_backup_finished_by_the_target() {
        let backups = [
            backup("a", "2026-11-01T03:15:00Z"),
            backup("b", "2026-11-02T03:15:00Z"),
        ];
        assert_eq!(pick(&backups, None).unwrap().name, "b");
        let name = |t| pick(&backups, Some(at(t))).unwrap().name.clone();
        assert_eq!(name("2026-11-02T03:00:00Z"), "a");
        assert_eq!(name("2026-11-03T00:00:00Z"), "b");
        let e = pick(&backups, Some(at("2026-10-31T00:00:00Z"))).unwrap_err();
        assert!(
            e.detail
                .as_deref()
                .unwrap()
                .contains("the oldest finished at 2026-11-01T03:15:00Z")
        );
        assert!(pick(&[], None).is_err());
        assert_eq!(
            pg_time(at("2026-11-06T07:51:51.5981+01:00")),
            "2026-11-06 06:51:51.598100+00"
        );
    }

    #[test]
    fn patroni_bootstraps_from_the_backup() {
        let yml =
            r#"{"scope": "ha", "bootstrap": {"dcs": {"ttl": 30}, "initdb": ["data-checksums"]}}"#;
        let doc: Value = serde_json::from_str(
            &restoring(
                yml,
                Path::new("/bin/walg"),
                Path::new("/var/lib/patroni/pgdata"),
                "base_0001",
                Some(at("2026-11-06T06:51:51Z")),
            )
            .unwrap(),
        )
        .unwrap();
        let b = &doc["bootstrap"];
        assert_eq!(b["method"], "anastro_restore");
        assert_eq!(b["dcs"]["ttl"], 30);
        let r = &b["anastro_restore"];
        assert_eq!(
            r["command"],
            "/bin/walg backup-fetch /var/lib/patroni/pgdata base_0001"
        );
        assert_eq!(r["no_params"], true);
        assert_eq!(
            r["recovery_conf"]["restore_command"],
            "/bin/walg wal-fetch %f %p"
        );
        assert_eq!(
            r["recovery_conf"]["recovery_target_time"],
            "2026-11-06 06:51:51.000000+00"
        );
    }
}
