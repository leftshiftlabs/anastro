//! Backup verification (§7.3): restore the newest base backup and the WAL
//! archived after it into a scratch Postgres beside the live one, check it,
//! compare it with the live database, and throw it away. The scratch instance
//! doesn't archive, so nothing it does reaches the store.

use std::collections::BTreeMap;
use std::os::unix::fs::{MetadataExt, PermissionsExt, chown};
use std::path::Path;
use std::time::Duration;

use anastro_api_types::{BackupVerification, PostgresMode, PostgresStatus, Problem, VerifyCheck};
use anastro_config::Config;
use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;
use tokio::process::Command;
use utoipa_axum::{router::OpenApiRouter, routes};

use super::NodeState;
use super::backup::{Backups, backups, internal, list, output};
use super::postgres::{self, Postgres};
use super::restore::{pick, systemctl, why};
use super::services::{self, Layout};
use crate::ApiError;

/// The scratch instance runs as this transient unit, with its resources capped.
const UNIT: &str = "anastro-backup-verify.service";

/// Settings recovery needs at least the live database's values of.
const AT_LEAST_LIVE: [&str; 5] = [
    "max_connections",
    "max_worker_processes",
    "max_wal_senders",
    "max_prepared_transactions",
    "max_locks_per_transaction",
];

pub fn router() -> OpenApiRouter<NodeState> {
    OpenApiRouter::new().routes(routes!(backup_verify))
}

/// Restore the newest base backup and the WAL archived after it into a
/// scratch instance on this node, check it (amcheck, and row counts and the
/// latest event against the live database), and drop it. Records a
/// `backup.verified` or `backup.verify_failed` event.
#[utoipa::path(
    post,
    path = "/v1/backups/verify",
    tag = "backups",
    operation_id = "backup_verify",
    extensions(("x-roles" = json!(["cluster:operator"]))),
    responses(
        (status = 200, description = "What was checked, and whether it passed", body = BackupVerification),
        (status = 409, description = "Backups are off, or a verification is running", body = Problem),
        (status = 503, description = "The live database isn't answering", body = Problem),
    )
)]
async fn backup_verify(
    State(state): State<NodeState>,
) -> Result<Json<BackupVerification>, ApiError> {
    // A client that gives up mustn't leave the scratch instance running.
    tokio::spawn(async move { verify(&state).await })
        .await
        .map_err(internal)?
        .map(Json)
}

fn conflict(msg: impl Into<String>) -> ApiError {
    ApiError::new(StatusCode::CONFLICT, msg)
}

pub(super) async fn verify(state: &NodeState) -> Result<BackupVerification, ApiError> {
    let b = backups(state)?;
    let cfg = state.config.config().ok_or_else(super::config::no_config)?;
    if !cfg.backup.enabled {
        return Err(conflict("backups are off (backup.enabled)"));
    }
    let layout = state.layout.as_deref().ok_or_else(|| {
        conflict(
            "machined doesn't manage this node's services, so it has no Postgres to verify with",
        )
    })?;
    let _verifying = b
        .verifying
        .try_lock()
        .map_err(|_| conflict("a verification is already running"))?;
    b.render(&cfg).map_err(internal)?;
    // Before restoring, so the restore can only be newer.
    let live = Live::read(b).await?;

    let mut v = BackupVerification {
        node: state.node.clone(),
        backup: None,
        ok: false,
        restored_to: None,
        checks: Vec::new(),
    };
    let scratch = b.pgdata.with_extension("verify");
    tracing::info!("verifying the newest base backup");
    if let Err(e) = check(b, &live, &scratch, &mut v).await {
        v.checks.push(VerifyCheck {
            name: "restore".into(),
            ok: false,
            detail: e.detail.unwrap_or_default(),
        });
    }
    systemctl("stop", UNIT).await.ok();
    std::fs::remove_dir_all(&scratch).ok();
    v.ok = v.checks.iter().all(|c| c.ok);
    if v.ok {
        tracing::info!(backup = v.backup, "backup verified");
    } else {
        let failed: Vec<_> = v
            .checks
            .iter()
            .filter(|c| !c.ok)
            .map(|c| format!("{}: {}", c.name, c.detail))
            .collect();
        tracing::error!(
            backup = v.backup,
            failed = failed.join("; "),
            "backup verification failed"
        );
    }
    if let Err(e) = record(b, layout, &cfg, &v).await {
        tracing::error!(error = ?e.detail, "recording the verification");
    }
    Ok(v)
}

/// Restore into `scratch` and run the checks. An error is a failed restore.
async fn check(
    b: &Backups,
    live: &Live,
    scratch: &Path,
    v: &mut BackupVerification,
) -> Result<(), ApiError> {
    let backup = pick(&list(b).await?, None)?.name.clone();
    v.backup = Some(backup.clone());
    systemctl("stop", UNIT).await.ok();
    systemctl("reset-failed", UNIT).await.ok();
    if scratch.exists() {
        std::fs::remove_dir_all(scratch).map_err(internal)?;
    }
    let owner = std::fs::metadata(b.pgdata.parent().unwrap_or(Path::new("/"))).map_err(internal)?;
    let own = |path: &Path| chown(path, Some(owner.uid()), Some(owner.gid())).map_err(internal);
    std::fs::create_dir(scratch).map_err(internal)?;
    own(scratch)?;
    std::fs::set_permissions(scratch, std::fs::Permissions::from_mode(0o700)).map_err(internal)?;
    output(&mut b.walg(&["backup-fetch", &scratch.to_string_lossy(), &backup])).await?;

    // The backup's own settings are the live node's: listening on its
    // addresses, archiving to the store. These replace them.
    let mut conf = format!(
        "listen_addresses = ''\nunix_socket_directories = '{dir}'\narchive_mode = off\nhot_standby = off\nshared_buffers = '64MB'\nrestore_command = '{walg} wal-fetch %f %p'\nrecovery_target_timeline = 'latest'\n",
        dir = scratch.display(),
        walg = b.walg.display(),
    );
    for (name, value) in &live.settings {
        conf += &format!("{name} = {value}\n");
    }
    for f in ["postgresql.base.conf", "standby.signal", "recovery.conf"] {
        std::fs::remove_file(scratch.join(f)).ok();
    }
    for (f, text) in [
        ("postgresql.conf", conf.as_str()),
        ("postgresql.auto.conf", ""),
        ("pg_hba.conf", "local all all trust\n"),
        ("pg_ident.conf", ""),
        ("recovery.signal", ""),
    ] {
        let path = scratch.join(f);
        std::fs::remove_file(&path).ok();
        std::fs::write(&path, text).map_err(internal)?;
        own(&path)?;
    }

    let since = format!("@{}", OffsetDateTime::now_utc().unix_timestamp());
    output(
        Command::new("systemd-run")
            .args(["--unit", UNIT, "--collect", "--quiet"])
            .args(["-p", &format!("User={}", b.pg_user)])
            .args([
                "-p",
                "MemoryMax=1G",
                "-p",
                "CPUWeight=20",
                "-p",
                "IOWeight=20",
            ])
            .arg(b.pg_bin.join("postgres"))
            .arg("-D")
            .arg(scratch),
    )
    .await?;
    loop {
        match query(b, scratch, "postgres", "select pg_is_in_recovery()").await {
            Ok(r) if r.trim() == "f" => break,
            _ if systemctl("is-active", UNIT).await.is_err() => {
                return Err(ApiError::new(
                    StatusCode::SERVICE_UNAVAILABLE,
                    why(UNIT, &since).await,
                ));
            }
            _ => tokio::time::sleep(Duration::from_secs(1)).await,
        }
    }
    v.restored_to = epoch(
        &query(
            b,
            scratch,
            "postgres",
            "select extract(epoch from pg_last_xact_replay_timestamp())",
        )
        .await?,
    );
    v.checks.push(VerifyCheck {
        name: "restore".into(),
        ok: true,
        detail: match v.restored_to {
            Some(_) => format!(
                "{backup} restored and promoted, replayed to {}",
                show(v.restored_to)
            ),
            None => format!("{backup} restored and promoted; no transactions after it to replay"),
        },
    });

    v.checks.push(match amcheck(b, scratch).await {
        Ok(detail) => VerifyCheck {
            name: "amcheck".into(),
            ok: true,
            detail,
        },
        Err(e) => VerifyCheck {
            name: "amcheck".into(),
            ok: false,
            detail: e.detail.unwrap_or_default(),
        },
    });
    let restored = counts(b, scratch).await?;
    v.checks.push(rows(&live.counts, &restored));
    let latest = epoch(&query(b, scratch, "anastro", LATEST_EVENT).await?);
    v.checks
        .push(events(live.latest_event, latest, live.archive_timeout));
    Ok(())
}

/// What the restore is compared with, read from the live database.
struct Live {
    settings: Vec<(String, String)>,
    counts: BTreeMap<String, i64>,
    latest_event: Option<OffsetDateTime>,
    /// WAL is archived at least this often (seconds), so the archive is never
    /// further behind than that.
    archive_timeout: i64,
}

impl Live {
    async fn read(b: &Backups) -> Result<Self, ApiError> {
        let socket = Path::new(&b.pg_socket);
        let names = AT_LEAST_LIVE
            .iter()
            .chain(["archive_timeout"].iter())
            .map(|n| format!("'{n}'"))
            .collect::<Vec<_>>()
            .join(", ");
        let out = query(
            b,
            socket,
            "postgres",
            &format!("select name, setting from pg_settings where name in ({names})"),
        )
        .await?;
        let mut settings = Vec::new();
        let mut archive_timeout = 60;
        for (name, value) in out.lines().filter_map(|l| l.split_once('|')) {
            if name == "archive_timeout" {
                archive_timeout = value.parse().unwrap_or(60);
            } else {
                settings.push((name.to_owned(), value.to_owned()));
            }
        }
        Ok(Self {
            settings,
            counts: counts(b, socket).await?,
            latest_event: epoch(&query(b, socket, "anastro", LATEST_EVENT).await?),
            archive_timeout,
        })
    }
}

const LATEST_EVENT: &str = "select extract(epoch from max(created_at)) from core.events";

/// Rows in every table of `apid`'s database, by `schema.table`.
async fn counts(b: &Backups, host: &Path) -> Result<BTreeMap<String, i64>, ApiError> {
    counts_at(b, host, 5432, "anastro").await
}

/// Rows in every table of `db`, on the instance at `port`.
pub(super) async fn counts_at(
    b: &Backups,
    host: &Path,
    port: u16,
    db: &str,
) -> Result<BTreeMap<String, i64>, ApiError> {
    let out = query_at(
        b,
        host,
        port,
        db,
        "select n.nspname || '.' || c.relname, \
           (xpath('/row/n/text()', query_to_xml(format('select count(*) as n from %I.%I', n.nspname, c.relname), false, true, '')))[1]::text \
         from pg_class c join pg_namespace n on n.oid = c.relnamespace \
         where c.relkind in ('r', 'p') and not c.relispartition \
           and n.nspname not in ('pg_catalog', 'information_schema') \
           and n.nspname not like 'pg\\_toast%' and n.nspname not like 'pg\\_temp%'",
    )
    .await?;
    Ok(out
        .lines()
        .filter_map(|l| l.split_once('|'))
        .filter_map(|(t, n)| Some((t.to_owned(), n.parse().ok()?)))
        .collect())
}

/// Every btree index and every table of every database, with amcheck.
async fn amcheck(b: &Backups, scratch: &Path) -> Result<String, ApiError> {
    let dbs = query(
        b,
        scratch,
        "postgres",
        "select datname from pg_database where datallowconn and not datistemplate",
    )
    .await?;
    let (mut indexes, mut tables) = (0, 0);
    for db in dbs.lines().map(str::trim).filter(|d| !d.is_empty()) {
        query(b, scratch, db, "create extension if not exists amcheck").await?;
        // A line per index checked; a corrupt one fails the query.
        let checked = query(
            b,
            scratch,
            db,
            "select c.oid, bt_index_check(c.oid) from pg_index i \
             join pg_class c on c.oid = i.indexrelid join pg_am a on a.oid = c.relam \
             where a.amname = 'btree' and i.indisvalid and i.indisready and c.relpersistence <> 't'",
        )
        .await?;
        indexes += checked.lines().filter(|l| !l.trim().is_empty()).count();
        let out = query(
            b,
            scratch,
            db,
            "select count(distinct c.oid), count(h.msg), min(c.relname || ': ' || h.msg) \
             from pg_class c left join lateral verify_heapam(c.oid) h on true \
             where c.relkind in ('r', 'm', 't') and c.relpersistence <> 't'",
        )
        .await?;
        let mut cols = out.trim().splitn(3, '|');
        tables += cols
            .next()
            .and_then(|n| n.parse::<u64>().ok())
            .unwrap_or_default();
        let corrupt: u64 = cols.next().and_then(|n| n.parse().ok()).unwrap_or_default();
        if corrupt > 0 {
            return Err(ApiError::new(
                StatusCode::SERVICE_UNAVAILABLE,
                format!(
                    "{db}: {corrupt} corrupt tuples, first {}",
                    cols.next().unwrap_or_default()
                ),
            ));
        }
    }
    Ok(format!("{indexes} indexes and {tables} tables check out"))
}

/// Row counts within tolerance of the live database's: writes since the
/// archive's end, and while verifying, account for the difference.
fn rows(live: &BTreeMap<String, i64>, restored: &BTreeMap<String, i64>) -> VerifyCheck {
    let mut off = Vec::new();
    for (table, &n) in live {
        match restored.get(table) {
            None => off.push(format!("{table}: {n} live, missing from the restore")),
            Some(&r) if (n - r).abs() > (n / 10).max(100) => {
                off.push(format!("{table}: {n} live, {r} restored"))
            }
            Some(_) => {}
        }
    }
    VerifyCheck {
        name: "rows".into(),
        ok: off.is_empty(),
        detail: if off.is_empty() {
            format!("{} tables match the live database", live.len())
        } else {
            off.join("; ")
        },
    }
}

/// The restore holds the events the live database had, short of the WAL not
/// yet archived.
fn events(
    live: Option<OffsetDateTime>,
    restored: Option<OffsetDateTime>,
    archive_timeout: i64,
) -> VerifyCheck {
    let slack = time::Duration::seconds(2 * archive_timeout.max(1));
    let ok = match (live, restored) {
        (None, _) => true,
        (Some(l), Some(r)) => r >= l - slack,
        (Some(_), None) => false,
    };
    VerifyCheck {
        name: "events".into(),
        ok,
        detail: if ok {
            format!("latest {} (live: {})", show(restored), show(live))
        } else {
            format!(
                "the restore's latest event is from {}, the live database's from {}: WAL archived after the base backup is missing",
                show(restored),
                show(live)
            )
        },
    }
}

/// Record the verification as an event, on the primary.
async fn record(
    b: &Backups,
    layout: &Layout,
    cfg: &Config,
    v: &BackupVerification,
) -> Result<(), ApiError> {
    let kind = if v.ok {
        "backup.verified"
    } else {
        "backup.verify_failed"
    };
    let payload = serde_json::to_string(v).map_err(internal)?;
    let sql = format!(
        "insert into core.events (type, subject, payload) values ('{kind}', {}, {}::jsonb)",
        literal(&format!("node:{}", v.node)),
        literal(&payload)
    );
    let mut cmd = Command::new("runuser");
    cmd.args([
        "-u",
        &b.pg_user,
        "--",
        "psql",
        "-X",
        "-v",
        "ON_ERROR_STOP=1",
    ]);
    if services::ha(cfg) {
        let members = cfg.network.private.as_ref().map(|p| &p.members);
        let hosts: Vec<_> = cfg
            .cluster
            .control_plane
            .iter()
            .filter_map(|n| members?.get(n))
            .map(|a| a.to_string())
            .collect();
        let password = std::fs::read_to_string(layout.secrets_dir.join("postgres/superuser"))
            .map_err(internal)?;
        cmd.env("PGPASSWORD", password.trim_end()).arg("-d").arg(format!(
            "host={} port=5432 dbname=anastro user=postgres target_session_attrs=read-write connect_timeout=5",
            hosts.join(",")
        ));
    } else {
        cmd.args(["-h", &b.pg_socket, "-U", "postgres", "-d", "anastro"]);
    }
    output(cmd.arg("-c").arg(sql)).await.map(drop)
}

/// One query as the Postgres superuser, over the socket in `host`.
pub(super) async fn query(
    b: &Backups,
    host: &Path,
    db: &str,
    sql: &str,
) -> Result<String, ApiError> {
    query_at(b, host, 5432, db, sql).await
}

async fn query_at(
    b: &Backups,
    host: &Path,
    port: u16,
    db: &str,
    sql: &str,
) -> Result<String, ApiError> {
    let mut cmd = Command::new("runuser");
    cmd.args(["-u", &b.pg_user, "--", "psql", "-X", "-h"])
        .arg(host)
        .args([
            "-p",
            &port.to_string(),
            "-U",
            "postgres",
            "-d",
            db,
            "-tAc",
            sql,
        ]);
    output(&mut cmd).await
}

fn literal(s: &str) -> String {
    format!("'{}'", s.replace('\'', "''"))
}

pub(super) fn epoch(s: &str) -> Option<OffsetDateTime> {
    let secs: f64 = s.trim().parse().ok()?;
    OffsetDateTime::from_unix_timestamp_nanos((secs * 1e9) as i128).ok()
}

fn show(t: Option<OffsetDateTime>) -> String {
    t.and_then(|t| t.replace_nanosecond(0).ok()?.format(&Rfc3339).ok())
        .unwrap_or_else(|| "nothing".into())
}

/// Verify on `backup.verify.schedule` (default weekly, Sunday 05:00 UTC), on
/// the node `PostgresStatus::verifier` picks.
pub(super) async fn scheduled(state: NodeState) {
    let status = match &state.postgres {
        Postgres::Patroni { url, http } => match postgres::cluster(url, http).await {
            Ok(c) => PostgresStatus {
                mode: PostgresMode::Ha,
                members: postgres::members(&c),
            },
            Err(e) => {
                tracing::error!(error = ?e.detail, "scheduled backup verification: no cluster");
                return;
            }
        },
        _ => {
            if let Err(e) = verify(&state).await {
                tracing::error!(error = ?e.detail, "scheduled backup verification");
            }
            return;
        }
    };
    if status.verifier() != Some(state.node.as_str()) {
        return;
    }
    if let Err(e) = verify(&state).await {
        tracing::error!(error = ?e.detail, "scheduled backup verification");
    }
}

pub(super) const DEFAULT_SCHEDULE: &str = "weekly sun 05:00";

#[cfg(test)]
mod tests {
    use anastro_api_types::PostgresMember;

    use super::*;

    #[test]
    fn rows_and_events_allow_for_what_isnt_archived_yet() {
        let live = BTreeMap::from([("core.events".to_owned(), 1000), ("auth.users".into(), 2)]);
        assert!(
            rows(
                &live,
                &BTreeMap::from([("core.events".into(), 950), ("auth.users".into(), 2)])
            )
            .ok
        );
        let short = rows(&live, &BTreeMap::from([("core.events".into(), 800)]));
        assert!(!short.ok);
        assert_eq!(
            short.detail,
            "auth.users: 2 live, missing from the restore; core.events: 1000 live, 800 restored"
        );

        let at = |s: i64| OffsetDateTime::from_unix_timestamp(1_800_000_000 + s).ok();
        assert!(events(None, None, 60).ok);
        assert!(events(at(0), at(-120), 60).ok);
        assert!(!events(at(0), at(-121), 60).ok);
        assert!(!events(at(0), None, 60).ok);
        assert_eq!(literal("it's"), "'it''s'");
    }

    #[test]
    fn verifies_on_a_replica() {
        let m = |name: &str, role: &str, state: &str| PostgresMember {
            name: name.into(),
            role: role.into(),
            state: state.into(),
            timeline: None,
            lag_bytes: None,
        };
        let status = |members| PostgresStatus {
            mode: PostgresMode::Ha,
            members,
        };
        let s = status(vec![
            m("cp1", "leader", "running"),
            m("cp3", "replica", "streaming"),
            m("cp2", "sync_standby", "streaming"),
        ]);
        assert_eq!(s.verifier(), Some("cp2"));
        let s = status(vec![
            m("cp1", "leader", "running"),
            m("cp2", "replica", "stopped"),
        ]);
        assert_eq!(s.verifier(), Some("cp1"));
    }
}
