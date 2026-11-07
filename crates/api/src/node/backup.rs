//! Postgres backups with WAL-G (§7): continuous WAL archiving and base backups to
//! the `backup.store`, encrypted client-side.
//!
//! Postgres always archives through a wrapper that reads WAL-G's environment
//! from a file `machined` renders from the node's config, so `backup.*` and
//! `storage.*` changes take effect without a restart. With backups off, the
//! wrapper drops WAL instead of letting it pile up.

use std::os::unix::fs::{MetadataExt, PermissionsExt, chown};
use std::path::{Path, PathBuf};
use std::time::Duration;

use anastro_api_types::{BackupStatus, BaseBackup, Problem, WalArchiver};
use anastro_config::{Config, Schedule, SecretRef, StoreProvider};
use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use serde_json::Value;
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;
use tokio::process::Command;
use tokio::sync::Mutex;
use utoipa_axum::{router::OpenApiRouter, routes};

use super::NodeState;
use super::postgres::{self, Postgres};
use crate::ApiError;

const TICK: Duration = Duration::from_secs(20);

/// How this node runs WAL-G.
pub struct Backups {
    /// Sources `env_file`, then runs `wal-g` with its arguments.
    pub walg: PathBuf,
    /// WAL-G's environment, readable by `pg_user`'s group only.
    pub env_file: PathBuf,
    /// Secret references resolve to files here: `secret:a/b` is `<dir>/a/b`. A
    /// stand-in until secretd (§8).
    pub secrets_dir: PathBuf,
    /// The OS user Postgres runs as.
    pub pg_user: String,
    /// Postgres's Unix socket directory.
    pub pg_socket: String,
    pub pgdata: PathBuf,
    /// The binaries of the Postgres major it runs.
    pub pg_bin: PathBuf,
    /// A database a major upgrade made archives under its own prefix
    /// (`<cluster id>/<prefix>/wal-g`, e.g. `pg18-1794043000`): a new
    /// cluster's WAL would clash with the old one's, and with an earlier
    /// attempt's (§6.5). Changes at a major upgrade's cutover.
    pub(super) prefix: std::sync::Mutex<Option<String>>,
    pub(super) running: Mutex<()>,
    pub(super) verifying: Mutex<()>,
}

impl Backups {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        walg: PathBuf,
        env_file: PathBuf,
        secrets_dir: PathBuf,
        pg_user: String,
        pg_socket: String,
        pgdata: PathBuf,
        pg_bin: PathBuf,
        prefix: Option<String>,
    ) -> Self {
        Self {
            walg,
            env_file,
            secrets_dir,
            pg_user,
            pg_socket,
            pgdata,
            pg_bin,
            prefix: std::sync::Mutex::new(prefix),
            running: Mutex::new(()),
            verifying: Mutex::new(()),
        }
    }

    /// Write WAL-G's environment for `cfg`. Returns whether it changed.
    pub fn render(&self, cfg: &Config) -> anyhow::Result<bool> {
        let prefix = self.prefix.lock().expect("prefix lock").clone();
        self.render_to(cfg, &self.env_file, prefix.as_deref(), None)
    }

    /// WAL-G's environment for the other instance of a major upgrade (§6.5),
    /// which archives under a prefix of its own.
    pub(super) fn other_env(&self) -> PathBuf {
        self.env_file.with_file_name("walg-other.env")
    }

    /// Write WAL-G's environment to `file`: archiving under `major`, for the
    /// Postgres on `port` (default 5432).
    pub(super) fn render_to(
        &self,
        cfg: &Config,
        file: &Path,
        major: Option<&str>,
        port: Option<u16>,
    ) -> anyhow::Result<bool> {
        let mut vars = vec![
            ("PGHOST".to_owned(), self.pg_socket.clone()),
            ("PGUSER".to_owned(), "postgres".to_owned()),
        ];
        if let Some(port) = port {
            vars.push(("PGPORT".to_owned(), port.to_string()));
        }
        if cfg.backup.enabled {
            vars.extend(env(cfg, &self.secrets_dir, major)?);
        } else {
            vars.push(("ANASTRO_BACKUP".into(), "off".into()));
        }
        let text: String = vars
            .iter()
            .map(|(k, v)| format!("{k}={}\n", shell_quote(v)))
            .collect();

        // Postgres owns its data directory, and the directory above it, which
        // is all there is while a restore holds the node: its user and group
        // own everything WAL-G reads or writes.
        let owner = std::fs::metadata(&self.pgdata)
            .or_else(|_| std::fs::metadata(self.pgdata.parent().unwrap_or(Path::new("/"))))
            .map_err(|e| anyhow::anyhow!("{}: {e}", self.pgdata.display()))?;
        if cfg.backup.enabled
            && let Some(dir) = local_dir(cfg, major)
        {
            std::fs::create_dir_all(&dir)?;
            chown(&dir, Some(owner.uid()), Some(owner.gid()))?;
            std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))?;
        }
        if std::fs::read_to_string(file).ok().as_deref() == Some(text.as_str()) {
            return Ok(false);
        }
        let dir = file.parent().unwrap_or(Path::new("/"));
        std::fs::create_dir_all(dir)?;
        chown(dir, Some(0), Some(owner.gid()))?;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o750))?;
        let tmp = file.with_extension("tmp");
        std::fs::write(&tmp, &text)?;
        chown(&tmp, Some(0), Some(owner.gid()))?;
        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o640))?;
        std::fs::rename(&tmp, file)?;
        Ok(true)
    }

    pub(super) fn walg(&self, args: &[&str]) -> Command {
        let mut cmd = Command::new("runuser");
        cmd.args(["-u", &self.pg_user, "--"])
            .arg(&self.walg)
            .args(args)
            .kill_on_drop(true);
        cmd
    }
}

/// WAL-G's settings for the backups store (§7.2, §12.2): objects go under
/// `<prefix><cluster id>/wal-g/`.
fn env(cfg: &Config, secrets: &Path, major: Option<&str>) -> anyhow::Result<Vec<(String, String)>> {
    let name = cfg
        .backup
        .store
        .as_deref()
        .ok_or_else(|| anyhow::anyhow!("backup.store isn't set"))?;
    let store = cfg
        .storage
        .get(name)
        .ok_or_else(|| anyhow::anyhow!("no [storage.{name}]"))?;
    let id = match major {
        Some(m) => format!("{}/{m}", cfg.cluster.id),
        None => cfg.cluster.id.clone(),
    };
    let mut vars: Vec<(String, String)> = Vec::new();
    let mut set = |k: &str, v: String| vars.push((k.to_owned(), v));
    match store.provider {
        StoreProvider::Local => set(
            "WALG_FILE_PREFIX",
            local_dir(cfg, major)
                .expect("local store")
                .to_string_lossy()
                .into_owned(),
        ),
        StoreProvider::R2 | StoreProvider::S3 => {
            let bucket = store
                .bucket
                .as_deref()
                .ok_or_else(|| anyhow::anyhow!("storage.{name}.bucket isn't set"))?;
            let prefix = store.prefix.as_deref().unwrap_or("");
            set(
                "WALG_S3_PREFIX",
                format!("s3://{bucket}/{prefix}{id}/wal-g"),
            );
            set("AWS_S3_FORCE_PATH_STYLE", "true".into());
            if store.provider == StoreProvider::R2 {
                let account = store.account_id.as_deref().unwrap_or_default();
                set(
                    "AWS_ENDPOINT",
                    format!("https://{account}.r2.cloudflarestorage.com"),
                );
                set("AWS_REGION", "auto".into());
            } else {
                if let Some(endpoint) = &store.endpoint {
                    set("AWS_ENDPOINT", endpoint.clone());
                }
                set(
                    "AWS_REGION",
                    store.region.clone().unwrap_or_else(|| "us-east-1".into()),
                );
            }
            for (var, secret) in [
                ("AWS_ACCESS_KEY_ID", &store.access_key_id),
                ("AWS_SECRET_ACCESS_KEY", &store.secret_access_key),
            ] {
                let secret = secret
                    .as_ref()
                    .ok_or_else(|| anyhow::anyhow!("storage.{name} has no credentials"))?;
                set(var, read_secret(secrets, secret)?);
            }
        }
    }
    // A database that isn't the one in the store (a new cluster's, before it
    // restores) must not replace the WAL a restore needs.
    set("WALG_PREVENT_WAL_OVERWRITE", "true".into());
    if let Some(key) = &cfg.backup.policy.encryption_key {
        set("WALG_LIBSODIUM_KEY", read_secret(secrets, key)?);
        set("WALG_LIBSODIUM_KEY_TRANSFORM", "hex".into());
    }
    Ok(vars)
}

fn local_dir(cfg: &Config, major: Option<&str>) -> Option<PathBuf> {
    let store = cfg.storage.get(cfg.backup.store.as_deref()?)?;
    let path = store
        .path
        .as_deref()
        .filter(|_| store.provider == StoreProvider::Local)?;
    let mut dir = PathBuf::from(path).join(&cfg.cluster.id);
    if let Some(m) = major {
        dir = dir.join(m);
    }
    Some(dir.join("wal-g"))
}

fn read_secret(dir: &Path, secret: &SecretRef) -> anyhow::Result<String> {
    let path = dir.join(secret.path());
    std::fs::read_to_string(&path)
        .map(|s| s.trim_end().to_owned())
        .map_err(|e| anyhow::anyhow!("{secret}: {}: {e}", path.display()))
}

fn shell_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', r"'\''"))
}

pub fn router() -> OpenApiRouter<NodeState> {
    OpenApiRouter::new()
        .routes(routes!(backup_status, backup_now))
        .merge(super::restore::router())
        .merge(super::verify::router())
}

/// Base backups in the store, and this node's WAL archiving.
#[utoipa::path(
    get,
    path = "/v1/backups",
    tag = "backups",
    operation_id = "backup_status",
    extensions(("x-roles" = json!(["cluster:viewer"]))),
    responses(
        (status = 200, body = BackupStatus),
        (status = 503, description = "WAL-G or Postgres isn't answering", body = Problem),
    )
)]
async fn backup_status(State(state): State<NodeState>) -> Result<Json<BackupStatus>, ApiError> {
    let b = backups(&state)?;
    let cfg = state.config.config().ok_or_else(super::config::no_config)?;
    let stored = if cfg.backup.enabled {
        stored(b).await?
    } else {
        Vec::new()
    };
    let other_database = match system_identifier(b).await {
        Ok(ours) => Some(other_database(&stored, ours).is_some()),
        Err(_) => None,
    };
    Ok(Json(BackupStatus {
        node: state.node.clone(),
        enabled: cfg.backup.enabled,
        store: cfg.backup.store.clone(),
        primary: is_primary(&state.postgres).await?,
        backups: sorted(&stored),
        archiver: archiver(b).await.ok(),
        other_database,
    }))
}

/// Take a base backup now, then drop the ones `backup.policy.retain_full` no
/// longer keeps. Only the Postgres primary can.
#[utoipa::path(
    post,
    path = "/v1/backups",
    tag = "backups",
    operation_id = "backup_now",
    extensions(("x-roles" = json!(["cluster:operator"]))),
    responses(
        (status = 200, description = "The new backup", body = BaseBackup),
        (status = 409, description = "Backups are off, this node isn't the primary, a backup is running, or the store holds another database's backups", body = Problem),
    )
)]
async fn backup_now(State(state): State<NodeState>) -> Result<Json<BaseBackup>, ApiError> {
    Ok(Json(base_backup(&state).await?))
}

pub(super) async fn base_backup(state: &NodeState) -> Result<BaseBackup, ApiError> {
    let b = backups(state)?;
    let cfg = state.config.config().ok_or_else(super::config::no_config)?;
    if !cfg.backup.enabled {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "backups are off (backup.enabled)",
        ));
    }
    if !is_primary(&state.postgres).await? {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            format!("{} isn't the Postgres primary", state.node),
        ));
    }
    let _running = b
        .running
        .try_lock()
        .map_err(|_| ApiError::new(StatusCode::CONFLICT, "a base backup is already running"))?;
    b.render(&cfg).map_err(internal)?;
    // Retention would delete them: they're what a restore needs.
    let ours = system_identifier(b).await?;
    if let Some(theirs) = other_database(&stored(b).await?, ours) {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            format!(
                "the store holds base backups of another database (system identifier {theirs}; this one is {ours}): restore from them with `anastroctl backup restore`, or point backup.store elsewhere"
            ),
        ));
    }
    tracing::info!("base backup");
    output(&mut b.walg(&["backup-push", &b.pgdata.to_string_lossy()])).await?;
    let keep = cfg.backup.policy.retain_full.max(1).to_string();
    output(&mut b.walg(&["delete", "retain", "FULL", &keep, "--confirm"])).await?;
    list(b)
        .await?
        .pop()
        .ok_or_else(|| internal("WAL-G lists no backups after taking one"))
}

/// Keep WAL-G's environment current, take base backups on the primary on
/// `backup.policy.base_backup`, and verify them on `backup.verify.schedule`.
pub fn spawn_scheduler(state: NodeState) {
    tokio::spawn(async move {
        let mut next_backup = None;
        let mut next_verify = None;
        let mut last_error = None;
        loop {
            if let (Some(b), Some(cfg)) = (&state.backups, state.config.config()) {
                match b.render(&cfg) {
                    Ok(true) => tracing::info!(enabled = cfg.backup.enabled, "WAL-G configured"),
                    Ok(false) => {}
                    Err(e) => {
                        let e = e.to_string();
                        if last_error.as_ref() != Some(&e) {
                            tracing::warn!(error = e, "WAL-G not configured");
                        }
                        last_error = Some(e);
                    }
                }
                let on = cfg.backup.enabled;
                let base = Some(cfg.backup.policy.base_backup.as_str()).filter(|_| on);
                if due(&mut next_backup, base) {
                    scheduled(&state).await;
                }
                let verify = cfg.backup.verify.enabled && on;
                let spec = cfg.backup.verify.schedule.as_deref();
                let spec = spec.unwrap_or(super::verify::DEFAULT_SCHEDULE);
                if due(&mut next_verify, Some(spec).filter(|_| verify)) {
                    tokio::spawn(super::verify::scheduled(state.clone()));
                }
            }
            tokio::time::sleep(TICK).await;
        }
    });
}

/// Whether `spec`'s next time has come since the last call. A new or changed
/// schedule starts counting from now.
fn due(next: &mut Option<(String, OffsetDateTime)>, spec: Option<&str>) -> bool {
    let Some((spec, schedule)) = spec.and_then(|s| Some((s, s.parse::<Schedule>().ok()?))) else {
        *next = None;
        return false;
    };
    let now = OffsetDateTime::now_utc();
    let fire = matches!(next, Some((s, at)) if s == spec && now >= *at);
    if fire || next.as_ref().is_none_or(|(s, _)| s != spec) {
        *next = Some((spec.to_owned(), schedule.next_after(now)));
    }
    fire
}

async fn scheduled(state: &NodeState) {
    match is_primary(&state.postgres).await {
        Ok(true) => match base_backup(state).await {
            Ok(b) => tracing::info!(backup = b.name, "scheduled base backup"),
            Err(e) => tracing::error!(error = ?e.detail, "scheduled base backup failed"),
        },
        Ok(false) => {}
        Err(e) => tracing::error!(error = ?e.detail, "scheduled base backup: no primary"),
    }
}

pub(super) async fn is_primary(pg: &Postgres) -> Result<bool, ApiError> {
    let Postgres::Patroni { url, http } = pg else {
        return Ok(true);
    };
    let me: Value = http
        .get(format!("{url}/patroni"))
        .send()
        .await
        .map_err(postgres::unavailable)?
        .json()
        .await
        .map_err(postgres::unavailable)?;
    Ok(matches!(me["role"].as_str(), Some("primary" | "master")))
}

/// Oldest first.
pub(super) async fn list(b: &Backups) -> Result<Vec<BaseBackup>, ApiError> {
    Ok(sorted(&stored(b).await?))
}

fn sorted(stored: &[Value]) -> Vec<BaseBackup> {
    let mut backups: Vec<BaseBackup> = stored.iter().map(base).collect();
    backups.sort_by_key(|b| b.finished);
    backups
}

/// The system identifier of a database other than `ours` that the store holds
/// base backups of.
fn other_database(stored: &[Value], ours: u64) -> Option<u64> {
    stored
        .iter()
        .filter_map(|v| v["system_identifier"].as_u64())
        .find(|id| *id != ours)
}

/// WAL-G's details of every base backup in the store.
async fn stored(b: &Backups) -> Result<Vec<Value>, ApiError> {
    let out = output(&mut b.walg(&["backup-list", "--json", "--detail"])).await?;
    if out.trim().is_empty() {
        return Ok(Vec::new());
    }
    serde_json::from_str(&out).map_err(|e| internal(format!("wal-g backup-list: {e}")))
}

async fn system_identifier(b: &Backups) -> Result<u64, ApiError> {
    let out = psql(b, "select system_identifier from pg_control_system()").await?;
    out.trim()
        .parse()
        .map_err(|e| internal(format!("pg_control_system: {e}")))
}

/// One query as the Postgres superuser, over the local socket.
pub(super) async fn psql(b: &Backups, sql: &str) -> Result<String, ApiError> {
    let mut cmd = Command::new("runuser");
    cmd.args(["-u", &b.pg_user, "--", "psql", "-X", "-h", &b.pg_socket])
        .args(["-U", "postgres", "-d", "postgres", "-tAc"])
        .arg(sql);
    output(&mut cmd).await
}

fn base(v: &Value) -> BaseBackup {
    BaseBackup {
        name: v["backup_name"].as_str().unwrap_or_default().to_owned(),
        finished: v["finish_time"]
            .as_str()
            .and_then(|t| OffsetDateTime::parse(t, &Rfc3339).ok()),
        compressed_size: v["compressed_size"].as_u64(),
        uncompressed_size: v["uncompressed_size"].as_u64(),
    }
}

pub(super) async fn archiver(b: &Backups) -> Result<WalArchiver, ApiError> {
    let out = psql(b, "select row_to_json(a) from pg_stat_archiver a").await?;
    let row: Value =
        serde_json::from_str(out.trim()).map_err(|e| internal(format!("pg_stat_archiver: {e}")))?;
    Ok(archived(&row))
}

fn archived(row: &Value) -> WalArchiver {
    let text = |k: &str| row[k].as_str().map(str::to_owned);
    let at = |k: &str| {
        row[k]
            .as_str()
            .and_then(|t| OffsetDateTime::parse(t, &Rfc3339).ok())
    };
    WalArchiver {
        last_archived_wal: text("last_archived_wal"),
        last_archived_time: at("last_archived_time"),
        failed_count: row["failed_count"].as_i64().unwrap_or_default(),
        last_failed_wal: text("last_failed_wal"),
        last_failed_time: at("last_failed_time"),
    }
}

pub(super) async fn output(cmd: &mut Command) -> Result<String, ApiError> {
    // What runs, past `runuser -u <user> --`.
    let std = cmd.as_std();
    let name = std
        .get_args()
        .skip_while(|a| *a != "--")
        .nth(1)
        .unwrap_or(std.get_program());
    let name = Path::new(name)
        .file_name()
        .unwrap_or(name)
        .to_string_lossy()
        .into_owned();
    let out = cmd
        .output()
        .await
        .map_err(|e| internal(format!("{name}: {e}")))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        let line = err
            .lines()
            .rev()
            .find(|l| !l.trim().is_empty())
            .unwrap_or("");
        return Err(ApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            format!("{name}: {}", line.trim()),
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

pub(super) fn backups(state: &NodeState) -> Result<&Backups, ApiError> {
    state.backups.as_deref().ok_or_else(|| {
        ApiError::new(
            StatusCode::NOT_FOUND,
            "this node isn't set up for backups (machined has no --walg)",
        )
    })
}

pub(super) fn internal(e: impl std::fmt::Display) -> ApiError {
    ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, e.to_string())
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn cfg(extra: &str) -> Config {
        toml::from_str(&format!(
            "[cluster]\nname = \"t\"\nid = \"c_1\"\ncontrol_plane = [\"a\"]\n{extra}"
        ))
        .unwrap()
    }

    #[test]
    fn walg_env_for_each_provider() {
        let dir = std::env::temp_dir().join(format!("anastro-secrets-{}", uuid::Uuid::now_v7()));
        std::fs::create_dir_all(dir.join("s3")).unwrap();
        std::fs::write(dir.join("s3/id"), "AKID\n").unwrap();
        std::fs::write(dir.join("s3/secret"), "it's secret").unwrap();
        std::fs::write(dir.join("key"), "00ff").unwrap();

        let s3 = cfg(r#"
            [storage.backups]
            provider = "s3"
            endpoint = "http://10.0.0.9:9000"
            bucket = "b"
            prefix = "pg/"
            access_key_id = "secret:s3/id"
            secret_access_key = "secret:s3/secret"
            [backup]
            enabled = true
            store = "backups"
            [backup.policy]
            base_backup = "daily 03:15"
            retain_full = 2
            pitr_window = "7d"
            encryption_key = "secret:key"
        "#);
        let vars: std::collections::BTreeMap<_, _> =
            env(&s3, &dir, None).unwrap().into_iter().collect();
        assert_eq!(vars["WALG_S3_PREFIX"], "s3://b/pg/c_1/wal-g");
        assert_eq!(vars["AWS_ENDPOINT"], "http://10.0.0.9:9000");
        assert_eq!(vars["AWS_REGION"], "us-east-1");
        assert_eq!(vars["AWS_ACCESS_KEY_ID"], "AKID");
        assert_eq!(vars["AWS_SECRET_ACCESS_KEY"], "it's secret");
        assert_eq!(vars["WALG_LIBSODIUM_KEY"], "00ff");
        assert_eq!(shell_quote("it's"), r"'it'\''s'");

        let local = cfg(r#"
            [storage.backups]
            provider = "local"
            path = "/var/lib/anastro-backups"
            [backup]
            enabled = true
            store = "backups"
        "#);
        let vars = env(&local, &dir, None).unwrap();
        assert_eq!(
            vars,
            [
                (
                    "WALG_FILE_PREFIX".to_owned(),
                    "/var/lib/anastro-backups/c_1/wal-g".to_owned()
                ),
                ("WALG_PREVENT_WAL_OVERWRITE".to_owned(), "true".to_owned())
            ]
        );
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn reads_walg_and_postgres_output() {
        let b = base(&json!({
            "backup_name": "base_000000010000000000000004",
            "finish_time": "2026-11-03T20:42:12.859814Z",
            "compressed_size": 3_200_000u64,
            "uncompressed_size": 40_000_000u64,
        }));
        assert_eq!(b.name, "base_000000010000000000000004");
        assert!(b.finished.is_some());
        let a = archived(&json!({
            "archived_count": 3,
            "last_archived_wal": "000000010000000000000004",
            "last_archived_time": "2026-11-03T20:42:12.859814+00:00",
            "failed_count": 0,
            "last_failed_wal": null,
            "last_failed_time": null,
        }));
        assert_eq!(
            a.last_archived_wal.as_deref(),
            Some("000000010000000000000004")
        );
        assert!(a.last_archived_time.is_some());
        assert_eq!(a.failed_count, 0);
    }

    #[test]
    fn tells_another_databases_backups() {
        let stored = [
            json!({"backup_name": "base_1", "system_identifier": 7u64}),
            json!({"backup_name": "base_2", "system_identifier": 7u64}),
        ];
        assert_eq!(other_database(&stored, 7), None);
        assert_eq!(other_database(&stored, 8), Some(7));
        assert_eq!(other_database(&[], 8), None);
        assert_eq!(sorted(&stored).len(), 2);
    }
}
