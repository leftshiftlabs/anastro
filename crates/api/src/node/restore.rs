//! Restore (§7.4): replace this node's database with a base backup from the
//! backups store and the WAL archived after it, up to a moment or to the end of
//! the archive. The restored database promotes onto the archive's next
//! timeline and goes on archiving there, so every history stays restorable.

use std::io::Write as _;
use std::os::unix::fs::{MetadataExt, PermissionsExt, chown};
use std::path::Path;
use std::time::Duration;

use anastro_api_types::{BaseBackup, Problem, RestoreRequest, RestoreResult};
use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;
use tokio::process::Command;
use utoipa_axum::{router::OpenApiRouter, routes};

use super::NodeState;
use super::backup::{Backups, backups, internal, list, output, psql};
use super::services::{self, APID, POSTGRESQL};
use crate::ApiError;

/// Settings recovery runs with, dropped once the database is promoted.
const RECOVERY: [&str; 4] = [
    "restore_command",
    "recovery_target_action",
    "recovery_target_timeline",
    "recovery_target_time",
];

pub fn router() -> OpenApiRouter<NodeState> {
    OpenApiRouter::new().routes(routes!(restore))
}

/// Replace this node's database with one restored from the backups store, as
/// it was at `target_time` or at the end of the archived WAL. The database
/// being replaced is kept until the restored one is up, and put back if it
/// doesn't come up.
#[utoipa::path(
    post,
    path = "/v1/backups/restore",
    tag = "backups",
    operation_id = "restore",
    extensions(("x-roles" = json!(["cluster:admin"]))),
    request_body = RestoreRequest,
    responses(
        (status = 200, description = "The database is restored and running", body = RestoreResult),
        (status = 409, description = "Backups are off, the cluster runs Patroni, a backup is running, or no base backup is old enough", body = Problem),
        (status = 503, description = "Fetching the backup or recovering failed; the previous database is back", body = Problem),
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

async fn run(state: NodeState, req: RestoreRequest) -> Result<RestoreResult, ApiError> {
    let b = backups(&state)?;
    let cfg = state.config.config().ok_or_else(super::config::no_config)?;
    let conflict = |msg: &str| ApiError::new(StatusCode::CONFLICT, msg.to_owned());
    if state.layout.is_none() {
        return Err(conflict(
            "machined doesn't manage this node's services, so it can't restore its database",
        ));
    }
    if services::ha(&cfg) {
        return Err(conflict(
            "restoring a Patroni cluster isn't built yet: only postgres.mode = \"single\"",
        ));
    }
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
    b.render(&cfg).map_err(internal)?;
    let backup = pick(&list(b).await?, req.target_time)?.name.clone();

    tracing::warn!(backup, target = ?req.target_time, "restoring the database");
    systemctl("stop", APID).await?;
    systemctl("stop", POSTGRESQL).await?;
    let previous = b.pgdata.with_extension("pre-restore");
    if previous.exists() {
        std::fs::remove_dir_all(&previous).map_err(internal)?;
    }
    std::fs::rename(&b.pgdata, &previous).map_err(internal)?;
    match recover(b, &previous, &backup, req.target_time).await {
        Ok(timeline) => {
            std::fs::remove_dir_all(&previous).ok();
            systemctl("start", APID).await?;
            tracing::warn!(backup, timeline, "restored the database");
            Ok(RestoreResult {
                node: state.node.clone(),
                backup,
                target_time: req.target_time,
                timeline,
            })
        }
        Err(e) => {
            tracing::error!(error = ?e.detail, "restoring failed; putting the previous database back");
            systemctl("stop", POSTGRESQL).await.ok();
            std::fs::remove_dir_all(&b.pgdata).ok();
            std::fs::rename(&previous, &b.pgdata).map_err(internal)?;
            systemctl("start", POSTGRESQL).await?;
            systemctl("start", APID).await?;
            Err(e)
        }
    }
}

/// The newest base backup that finished by `target`.
fn pick(backups: &[BaseBackup], target: Option<OffsetDateTime>) -> Result<&BaseBackup, ApiError> {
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

/// Fetch `backup` into an empty data directory owned like `previous`, replay
/// the archive to `target`, and wait for the promotion. Returns the timeline
/// the database now writes on.
async fn recover(
    b: &Backups,
    previous: &Path,
    backup: &str,
    target: Option<OffsetDateTime>,
) -> Result<u32, ApiError> {
    let owner = std::fs::metadata(previous).map_err(internal)?;
    let own = |path: &Path| chown(path, Some(owner.uid()), Some(owner.gid())).map_err(internal);
    std::fs::create_dir(&b.pgdata).map_err(internal)?;
    own(&b.pgdata)?;
    std::fs::set_permissions(&b.pgdata, std::fs::Permissions::from_mode(0o700))
        .map_err(internal)?;
    output(&mut b.walg(&["backup-fetch", &b.pgdata.to_string_lossy(), backup])).await?;

    let conf = b.pgdata.join("postgresql.auto.conf");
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
    let signal = b.pgdata.join("recovery.signal");
    std::fs::write(&signal, "").map_err(internal)?;
    own(&signal)?;

    let since = format!("@{}", OffsetDateTime::now_utc().unix_timestamp());
    let before = restarts().await?;
    let failed = || async { ApiError::new(StatusCode::SERVICE_UNAVAILABLE, why(&since).await) };
    if systemctl("start", POSTGRESQL).await.is_err() {
        return Err(failed().await);
    }
    // Recovery that ends short of its target stops Postgres, and systemd starts
    // it again.
    loop {
        match psql(b, "select pg_is_in_recovery()").await {
            Ok(r) if r.trim() == "f" => break,
            _ if restarts().await? != before => return Err(failed().await),
            _ => tokio::time::sleep(Duration::from_secs(1)).await,
        }
    }
    for setting in RECOVERY {
        psql(b, &format!("alter system reset {setting}")).await?;
    }
    psql(b, "select pg_reload_conf()").await?;
    let wal = psql(b, "select pg_walfile_name(pg_current_wal_lsn())").await?;
    u32::from_str_radix(wal.trim().get(..8).unwrap_or_default(), 16)
        .map_err(|e| internal(format!("the timeline of {}: {e}", wal.trim())))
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

async fn systemctl(verb: &str, unit: &str) -> Result<(), ApiError> {
    output(Command::new("systemctl").args([verb, unit]))
        .await
        .map(drop)
}

async fn restarts() -> Result<String, ApiError> {
    output(Command::new("systemctl").args(["show", "-p", "NRestarts", "--value", POSTGRESQL])).await
}

/// Postgres's last FATAL since `since`: why recovery stopped.
async fn why(since: &str) -> String {
    let log =
        output(Command::new("journalctl").args(["-u", POSTGRESQL, "-o", "cat", "--since", since]))
            .await
            .unwrap_or_default();
    match log.lines().rev().find(|l| l.contains("FATAL")) {
        Some(line) => format!("recovery failed: {}", line.trim()),
        None => "recovery failed: Postgres didn't come up (journalctl -u postgresql)".to_owned(),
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
}
