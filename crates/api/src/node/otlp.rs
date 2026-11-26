//! OTLP export (§10): when `observability.otlp_endpoint` is set, each node
//! pushes its metrics there after every round of alerts, and each alert it
//! raises or clears as a log record. OTLP over HTTP with JSON bodies, to
//! `<endpoint>/v1/metrics` and `<endpoint>/v1/logs`, with the headers in
//! `observability.otlp_headers`. The config is read every round, so a change
//! takes effect at the next. Postgres's own metrics come from one query of its
//! statistics views, on every node.

use std::collections::BTreeMap;
use std::time::Duration;

use anastro_api_types::{Alert, BaseBackup};
use anastro_config::Config;
use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
use serde::Deserialize;
use serde_json::{Value, json};
use time::OffsetDateTime;

use super::NodeState;
use super::alerts::Facts;
use super::backup::{self, Backups};
use super::{services, system};

/// The alerts a node raises (`super::alerts`). Each is exported every round,
/// 0 while it isn't raised, so a cleared alert shows as cleared.
const ALERTS: [&str; 14] = [
    "BackupsDisabled",
    "BaseBackupMissed",
    "BackupVerifyFailed",
    "CertExpiringSoon",
    "EtcdQuorumAtRisk",
    "GcStalled",
    "KeyProviderUnavailable",
    "PostgresNoPrimary",
    "ReplicationLagHigh",
    "SecretStoreUnavailable",
    "StoreUnreachable",
    "TunnelDown",
    "TunnelStopped",
    "WalArchiveStalled",
];
/// Alert records kept while the endpoint doesn't take them.
const PENDING: usize = 100;
/// How far a database's oldest unfrozen transaction ID may fall behind before
/// transaction IDs wrap around.
const XID_WRAP: i64 = 1 << 31;

/// This node's Postgres, in one round trip: its databases, client connections,
/// locks, checkpoints and WAL, and the replicas streaming from it.
/// `pg_stat_checkpointer` is Postgres 17's and later.
const PG_STATS: &str = "select json_build_object(
  'replica', pg_is_in_recovery(),
  'max_connections', current_setting('max_connections')::int,
  'databases', (
    select coalesce(json_agg(d order by d.name), '[]') from (
      select d.datname as name, pg_database_size(d.oid) as size_bytes,
        age(d.datfrozenxid) as xid_age, s.xact_commit as commits,
        s.xact_rollback as rollbacks, s.blks_read, s.blks_hit, s.deadlocks,
        s.conflicts, s.temp_files, s.temp_bytes
      from pg_database d join pg_stat_database s on s.datid = d.oid
      where not d.datistemplate and d.datconnlimit <> -2
    ) d),
  'backends', (
    select coalesce(json_object_agg(state, n), '{}') from (
      select coalesce(state, 'unknown') as state, count(*) as n from pg_stat_activity
      where backend_type = 'client backend' and pid <> pg_backend_pid() group by 1
    ) a),
  'oldest_transaction_seconds', (
    select coalesce(extract(epoch from now() - min(xact_start))::bigint, 0)
    from pg_stat_activity
    where backend_type = 'client backend' and pid <> pg_backend_pid()),
  'locks', (
    select coalesce(json_object_agg(mode, n), '{}') from (
      select mode, count(*) as n from pg_locks
      where granted and pid is distinct from pg_backend_pid() group by 1
    ) l),
  'locks_waiting', (select count(*) from pg_locks where not granted),
  'replicas', (
    select coalesce(json_agg(r order by r.name), '[]') from (
      select application_name as name, state, pg_wal_lsn_diff(
        case when pg_is_in_recovery() then pg_last_wal_replay_lsn()
          else pg_current_wal_lsn() end,
        replay_lsn)::bigint as lag_bytes
      from pg_stat_replication
    ) r),
  'checkpoints_timed', c.num_timed,
  'checkpoints_requested', c.num_requested,
  'checkpoint_milliseconds', (c.write_time + c.sync_time)::bigint,
  'checkpoint_buffers_written', c.buffers_written,
  'bgwriter_buffers_written', b.buffers_clean,
  'buffers_allocated', b.buffers_alloc,
  'wal_bytes', w.wal_bytes::bigint
) from pg_stat_checkpointer c, pg_stat_bgwriter b, pg_stat_wal w";

/// What `PG_STATS` reads. Counts are since Postgres last reset its statistics.
#[derive(Debug, Default, Deserialize)]
pub(super) struct PgStats {
    /// In recovery: a replica.
    pub replica: bool,
    pub max_connections: i64,
    /// All but the templates.
    pub databases: Vec<PgDatabase>,
    /// Client connections, by state.
    pub backends: BTreeMap<String, i64>,
    /// The oldest open transaction's age; 0 with none.
    pub oldest_transaction_seconds: i64,
    /// Locks held, by mode.
    pub locks: BTreeMap<String, i64>,
    pub locks_waiting: i64,
    /// Those streaming from this node.
    pub replicas: Vec<PgReplica>,
    pub checkpoints_timed: i64,
    pub checkpoints_requested: i64,
    /// Writing and syncing.
    pub checkpoint_milliseconds: i64,
    pub checkpoint_buffers_written: i64,
    pub bgwriter_buffers_written: i64,
    pub buffers_allocated: i64,
    pub wal_bytes: i64,
}

#[derive(Debug, Default, Deserialize)]
pub(super) struct PgDatabase {
    pub name: String,
    pub size_bytes: i64,
    /// `age(datfrozenxid)`.
    pub xid_age: i64,
    pub commits: i64,
    pub rollbacks: i64,
    pub blks_read: i64,
    pub blks_hit: i64,
    pub deadlocks: i64,
    /// Queries a replica canceled for recovery.
    pub conflicts: i64,
    pub temp_files: i64,
    pub temp_bytes: i64,
}

#[derive(Debug, Default, Deserialize)]
pub(super) struct PgReplica {
    /// Its `application_name`: Patroni's member name.
    pub name: String,
    pub state: String,
    /// Not yet known while it connects.
    pub lag_bytes: Option<i64>,
}

pub(super) struct Exporter {
    http: reqwest::Client,
    /// The start of the sums.
    started: OffsetDateTime,
    /// Alert log records not yet sent.
    pending: Vec<Value>,
    /// Where it exports to, and why it last failed: each logged when it changes.
    endpoint: Option<String>,
    error: Option<String>,
}

/// What one round exports.
pub(super) struct Sample<'a> {
    pub cfg: &'a Config,
    /// Checks the node fails (`GET /v1/health`).
    pub failing: &'a [String],
    /// Whether the node lacks secrets its config needs, where `machined`
    /// holds them.
    pub sealed: Option<bool>,
    pub alerts: &'a [Alert],
    pub facts: &'a Facts,
    /// On the primary with backups on: what's in the store.
    pub base_backups: Option<&'a [BaseBackup]>,
    /// This node's Postgres, when it answers.
    pub postgres: Option<&'a PgStats>,
}

impl Exporter {
    pub fn new() -> Self {
        Self {
            http: reqwest::Client::builder()
                .timeout(Duration::from_secs(10))
                .build()
                .expect("HTTP client"),
            started: OffsetDateTime::now_utc(),
            pending: Vec::new(),
            endpoint: None,
            error: None,
        }
    }

    pub fn raised(&mut self, cfg: &Config, a: &Alert) {
        self.queue(cfg, alert_record(OffsetDateTime::now_utc(), a, true));
    }

    pub fn cleared(&mut self, cfg: &Config, a: &Alert) {
        self.queue(cfg, alert_record(OffsetDateTime::now_utc(), a, false));
    }

    fn queue(&mut self, cfg: &Config, record: Value) {
        if cfg.observability.otlp_endpoint.is_some() {
            if self.pending.len() == PENDING {
                self.pending.remove(0);
            }
            self.pending.push(record);
        }
    }

    pub async fn export(
        &mut self,
        state: &NodeState,
        cfg: &Config,
        alerts: &[Alert],
        facts: &Facts,
        base_backups: Option<&[BaseBackup]>,
    ) {
        let Some(endpoint) = cfg.observability.otlp_endpoint.as_deref() else {
            if self.endpoint.take().is_some() {
                tracing::info!("OTLP export off");
            }
            self.pending.clear();
            self.error = None;
            return;
        };
        let endpoint = endpoint.trim_end_matches('/');
        if self.endpoint.as_deref() != Some(endpoint) {
            tracing::info!(endpoint, "exporting OTLP");
            self.endpoint = Some(endpoint.to_owned());
            self.error = None;
        }
        let failing = system::failing(state).await.unwrap_or_else(|e| {
            tracing::debug!(error = %e, "health, for OTLP");
            Vec::new()
        });
        let sealed = state
            .secrets
            .as_ref()
            .map(|_| failing.iter().any(|f| f == "secrets"));
        let pg = match state.backups.as_deref() {
            Some(b) => pg_stats(b)
                .await
                .inspect_err(|e| tracing::debug!(error = %e, "Postgres statistics, for OTLP"))
                .ok(),
            None => None,
        };
        let sample = Sample {
            cfg,
            failing: &failing,
            sealed,
            alerts,
            facts,
            base_backups,
            postgres: pg.as_ref(),
        };
        let now = OffsetDateTime::now_utc();
        let resource = resource(&state.node, cfg);
        let result = async {
            let headers = headers(state, cfg)?;
            let body = metrics(&resource, &sample, self.started, now);
            self.post(&format!("{endpoint}/v1/metrics"), &headers, &body)
                .await?;
            if !self.pending.is_empty() {
                let body = logs(&resource, &self.pending);
                self.post(&format!("{endpoint}/v1/logs"), &headers, &body)
                    .await?;
                self.pending.clear();
            }
            anyhow::Ok(())
        }
        .await;
        match result {
            Ok(()) => {
                if self.error.take().is_some() {
                    tracing::info!(endpoint, "OTLP export works again");
                }
            }
            Err(e) => {
                let e = format!("{e:#}");
                if self.error.as_ref() != Some(&e) {
                    tracing::warn!(endpoint, error = e, "OTLP export failed");
                    self.error = Some(e);
                }
            }
        }
    }

    async fn post(&self, url: &str, headers: &HeaderMap, body: &Value) -> anyhow::Result<()> {
        let resp = self
            .http
            .post(url)
            .headers(headers.clone())
            .json(body)
            .send()
            .await?;
        let status = resp.status();
        if !status.is_success() {
            let text = resp.text().await.unwrap_or_default();
            anyhow::bail!("{url}: {status}: {}", text.trim());
        }
        Ok(())
    }
}

async fn pg_stats(b: &Backups) -> anyhow::Result<PgStats> {
    let out = backup::psql(b, PG_STATS)
        .await
        .map_err(|e| anyhow::anyhow!("{e}"))?;
    Ok(serde_json::from_str(out.trim())?)
}

/// `observability.otlp_headers`, from the secrets they name.
fn headers(state: &NodeState, cfg: &Config) -> anyhow::Result<HeaderMap> {
    let mut map = HeaderMap::new();
    for (name, secret) in &cfg.observability.otlp_headers {
        let value = state
            .secrets
            .as_ref()
            .and_then(|s| s.read(secret.path()))
            .or_else(|| {
                let layout = state.layout.as_ref()?;
                std::fs::read_to_string(layout.secrets_dir.join(secret.path())).ok()
            })
            .ok_or_else(|| anyhow::anyhow!("header {name}: this node doesn't have {secret}"))?;
        map.insert(
            HeaderName::from_bytes(name.as_bytes())
                .map_err(|_| anyhow::anyhow!("header {name:?}: not a header name"))?,
            HeaderValue::from_str(value.trim_end_matches(['\r', '\n']))
                .map_err(|_| anyhow::anyhow!("header {name}: {secret} isn't a header value"))?,
        );
    }
    Ok(map)
}

/// Who's reporting: the cluster and the node.
fn resource(node: &str, cfg: &Config) -> Value {
    let version = system::image_version().unwrap_or_else(|| env!("CARGO_PKG_VERSION").into());
    json!({
        "attributes": attributes(&[
            ("service.name", "anastro-machined"),
            ("service.namespace", &cfg.cluster.name),
            ("service.instance.id", node),
            ("service.version", &version),
            ("host.name", node),
            ("anastro.cluster.id", &cfg.cluster.id),
            ("anastro.cluster.name", &cfg.cluster.name),
            ("anastro.node.name", node),
        ])
    })
}

/// `ExportMetricsServiceRequest`, as OTLP's JSON encoding writes it. Gauges,
/// and cumulative sums for what Postgres counts.
pub(super) fn metrics(
    resource: &Value,
    s: &Sample,
    started: OffsetDateTime,
    now: OffsetDateTime,
) -> Value {
    let at = |value: i64, attrs: &[(&str, &str)]| point(now, value, attrs);
    let mut m = vec![
        gauge(
            "anastro.node.healthy",
            "1",
            "1 when every check in GET /v1/health passes",
            vec![at(s.failing.is_empty().into(), &[])],
        ),
        gauge(
            "anastro.node.failing",
            "1",
            "Each check the node fails",
            s.failing.iter().map(|f| at(1, &[("check", f)])).collect(),
        ),
    ];
    if let Some(sealed) = s.sealed {
        m.push(gauge(
            "anastro.node.sealed",
            "1",
            "1 while the node lacks secrets its config needs",
            vec![at(sealed.into(), &[])],
        ));
    }
    let mut names: Vec<&str> = ALERTS.to_vec();
    names.extend(
        s.alerts
            .iter()
            .map(|a| a.name.as_str())
            .filter(|n| !ALERTS.contains(n)),
    );
    m.push(gauge(
        "anastro.alert.active",
        "1",
        "1 while the node raises the alert",
        names
            .iter()
            .map(|n| {
                at(
                    s.alerts.iter().any(|a| a.name == *n).into(),
                    &[("alert", n)],
                )
            })
            .collect(),
    ));
    m.push(gauge(
        "anastro.postgres.primary",
        "1",
        "1 when this node's Postgres takes the writes",
        vec![at(s.facts.primary.into(), &[])],
    ));
    if services::ha(s.cfg) {
        let member = s.facts.member.as_ref();
        m.push(gauge(
            "anastro.postgres.member",
            "1",
            "This node's Patroni member, by its role and state",
            member
                .map(|p| vec![at(1, &[("role", &p.role), ("state", &p.state)])])
                .unwrap_or_default(),
        ));
        if let Some(lag) = member.and_then(|p| p.lag_bytes) {
            m.push(gauge(
                "anastro.postgres.replication_lag_bytes",
                "By",
                "How far this replica is behind the primary",
                vec![at(lag as i64, &[])],
            ));
        }
        if !s.facts.etcd.is_empty() {
            m.push(gauge(
                "anastro.etcd.member_healthy",
                "1",
                "1 when the etcd member answers healthy, as the primary sees it",
                s.facts
                    .etcd
                    .iter()
                    .map(|(name, up)| at((*up).into(), &[("member", name)]))
                    .collect(),
            ));
        }
    }
    if let Some(pg) = s.postgres {
        m.extend(postgres(pg, started, now));
    }
    let seconds = |t: OffsetDateTime| (now - t).whole_seconds().max(0);
    if let Some(a) = &s.facts.archiver {
        if let Some(t) = a.last_archived_time {
            m.push(gauge(
                "anastro.backup.wal_archive_age_seconds",
                "s",
                "Since the last WAL segment was archived",
                vec![at(seconds(t), &[])],
            ));
        }
        m.push(sum(
            "anastro.backup.wal_archive_failures",
            "1",
            "WAL segments that failed to archive, since Postgres started counting",
            vec![counter(started, now, a.failed_count, &[])],
        ));
    }
    if let Some(list) = s.base_backups {
        m.push(gauge(
            "anastro.backup.base_backups",
            "1",
            "Base backups in the store",
            vec![at(list.len() as i64, &[])],
        ));
        if let Some(newest) = list.iter().filter_map(|b| b.finished).max() {
            m.push(gauge(
                "anastro.backup.base_backup_age_seconds",
                "s",
                "Since the newest base backup finished",
                vec![at(seconds(newest), &[])],
            ));
        }
    }
    if let Some((ok, t)) = s.facts.verified {
        m.push(gauge(
            "anastro.backup.verify_ok",
            "1",
            "1 when the latest backup verification passed",
            vec![at(ok.into(), &[])],
        ));
        m.push(gauge(
            "anastro.backup.verify_age_seconds",
            "s",
            "Since the latest backup verification",
            vec![at(seconds(t), &[])],
        ));
    }
    json!({
        "resourceMetrics": [{
            "resource": resource,
            "scopeMetrics": [{ "scope": scope(), "metrics": m }],
        }]
    })
}

/// Postgres's own metrics, each labeled with the node's role in replication.
fn postgres(pg: &PgStats, started: OffsetDateTime, now: OffsetDateTime) -> Vec<Value> {
    let role = if pg.replica { "replica" } else { "primary" };
    let at = |value: i64, attrs: &[(&str, &str)]| {
        point(now, value, &[attrs, &[("role", role)]].concat())
    };
    let count = |value: i64, attrs: &[(&str, &str)]| {
        counter(started, now, value, &[attrs, &[("role", role)]].concat())
    };
    let gauges = |f: fn(&PgDatabase) -> i64| -> Vec<Value> {
        pg.databases
            .iter()
            .map(|d| at(f(d), &[("database", &d.name)]))
            .collect()
    };
    let sums = |f: fn(&PgDatabase) -> i64| -> Vec<Value> {
        pg.databases
            .iter()
            .map(|d| count(f(d), &[("database", &d.name)]))
            .collect()
    };
    let oldest = pg.databases.iter().map(|d| d.xid_age).max().unwrap_or(0);
    let mut m = vec![
        gauge(
            "anastro.postgres.database_size_bytes",
            "By",
            "Each database's size on disk",
            gauges(|d| d.size_bytes),
        ),
        gauge(
            "anastro.postgres.xid_age",
            "1",
            "Transactions since each database's oldest unfrozen transaction ID",
            gauges(|d| d.xid_age),
        ),
        gauge(
            "anastro.postgres.xid_headroom",
            "1",
            "Transaction IDs left before wraparound, for the oldest database; Postgres stops taking writes 3 million short",
            vec![at(XID_WRAP - oldest, &[])],
        ),
        sum(
            "anastro.postgres.commits",
            "1",
            "Transactions committed",
            sums(|d| d.commits),
        ),
        sum(
            "anastro.postgres.rollbacks",
            "1",
            "Transactions rolled back",
            sums(|d| d.rollbacks),
        ),
        sum(
            "anastro.postgres.blocks_hit",
            "1",
            "Blocks found in shared buffers",
            sums(|d| d.blks_hit),
        ),
        sum(
            "anastro.postgres.blocks_read",
            "1",
            "Blocks read from outside shared buffers",
            sums(|d| d.blks_read),
        ),
        sum(
            "anastro.postgres.deadlocks",
            "1",
            "Deadlocks detected",
            sums(|d| d.deadlocks),
        ),
        sum(
            "anastro.postgres.conflicts",
            "1",
            "Queries a replica canceled for conflicting with recovery",
            sums(|d| d.conflicts),
        ),
        sum(
            "anastro.postgres.temp_files",
            "1",
            "Temporary files queries wrote",
            sums(|d| d.temp_files),
        ),
        sum(
            "anastro.postgres.temp_bytes",
            "By",
            "What queries wrote to temporary files",
            sums(|d| d.temp_bytes),
        ),
        gauge(
            "anastro.postgres.backends",
            "1",
            "Client connections, by state",
            pg.backends
                .iter()
                .map(|(state, n)| at(*n, &[("state", state)]))
                .collect(),
        ),
        gauge(
            "anastro.postgres.max_connections",
            "1",
            "Connections Postgres takes (max_connections)",
            vec![at(pg.max_connections, &[])],
        ),
        gauge(
            "anastro.postgres.oldest_transaction_seconds",
            "s",
            "Since the oldest open transaction began; 0 with none",
            vec![at(pg.oldest_transaction_seconds, &[])],
        ),
        gauge(
            "anastro.postgres.locks",
            "1",
            "Locks held, by mode",
            pg.locks
                .iter()
                .map(|(mode, n)| at(*n, &[("mode", mode)]))
                .collect(),
        ),
        gauge(
            "anastro.postgres.locks_waiting",
            "1",
            "Locks waited for",
            vec![at(pg.locks_waiting, &[])],
        ),
        sum(
            "anastro.postgres.checkpoints",
            "1",
            "Checkpoints, by what started them",
            vec![
                count(pg.checkpoints_timed, &[("kind", "timed")]),
                count(pg.checkpoints_requested, &[("kind", "requested")]),
            ],
        ),
        sum(
            "anastro.postgres.checkpoint_milliseconds",
            "ms",
            "Time checkpoints spent writing and syncing files",
            vec![count(pg.checkpoint_milliseconds, &[])],
        ),
        sum(
            "anastro.postgres.checkpoint_buffers_written",
            "1",
            "Buffers checkpoints wrote",
            vec![count(pg.checkpoint_buffers_written, &[])],
        ),
        sum(
            "anastro.postgres.bgwriter_buffers_written",
            "1",
            "Buffers the background writer wrote",
            vec![count(pg.bgwriter_buffers_written, &[])],
        ),
        sum(
            "anastro.postgres.buffers_allocated",
            "1",
            "Shared buffers allocated",
            vec![count(pg.buffers_allocated, &[])],
        ),
        sum(
            "anastro.postgres.wal_bytes",
            "By",
            "WAL written",
            vec![count(pg.wal_bytes, &[])],
        ),
    ];
    if !pg.replicas.is_empty() {
        m.push(gauge(
            "anastro.postgres.replica_lag_bytes",
            "By",
            "How far each replica streaming from this node is behind it in replaying WAL",
            pg.replicas
                .iter()
                .filter_map(|r| {
                    Some(at(
                        r.lag_bytes?,
                        &[("replica", &r.name), ("state", &r.state)],
                    ))
                })
                .collect(),
        ));
    }
    m
}

/// `ExportLogsServiceRequest` for alert records.
pub(super) fn logs(resource: &Value, records: &[Value]) -> Value {
    json!({
        "resourceLogs": [{
            "resource": resource,
            "scopeLogs": [{ "scope": scope(), "logRecords": records }],
        }]
    })
}

/// An alert raised (WARN) or cleared (INFO).
fn alert_record(now: OffsetDateTime, a: &Alert, raised: bool) -> Value {
    let (state, severity, text) = if raised {
        ("raised", 13, "WARN")
    } else {
        ("cleared", 9, "INFO")
    };
    let body = if a.detail.is_empty() {
        format!("alert {} {state}", a.name)
    } else {
        format!("alert {} {state}: {}", a.name, a.detail)
    };
    json!({
        "timeUnixNano": nanos(now),
        "observedTimeUnixNano": nanos(now),
        "severityNumber": severity,
        "severityText": text,
        "eventName": format!("anastro.alert.{state}"),
        "body": { "stringValue": body },
        "attributes": attributes(&[
            ("alert.name", &a.name),
            ("alert.state", state),
            ("alert.detail", &a.detail),
        ]),
    })
}

fn scope() -> Value {
    json!({ "name": "anastro", "version": env!("CARGO_PKG_VERSION") })
}

fn gauge(name: &str, unit: &str, description: &str, points: Vec<Value>) -> Value {
    json!({
        "name": name,
        "unit": unit,
        "description": description,
        "gauge": { "dataPoints": points },
    })
}

/// A cumulative, monotonic sum.
fn sum(name: &str, unit: &str, description: &str, points: Vec<Value>) -> Value {
    json!({
        "name": name,
        "unit": unit,
        "description": description,
        "sum": {
            "aggregationTemporality": 2,
            "isMonotonic": true,
            "dataPoints": points,
        },
    })
}

fn counter(
    started: OffsetDateTime,
    now: OffsetDateTime,
    value: i64,
    attrs: &[(&str, &str)],
) -> Value {
    let mut p = point(now, value, attrs);
    p["startTimeUnixNano"] = nanos(started).into();
    p
}

fn point(now: OffsetDateTime, value: i64, attrs: &[(&str, &str)]) -> Value {
    json!({
        "timeUnixNano": nanos(now),
        "asInt": value.to_string(),
        "attributes": attributes(attrs),
    })
}

fn attributes(kv: &[(&str, &str)]) -> Value {
    kv.iter()
        .map(|(k, v)| json!({ "key": k, "value": { "stringValue": v } }))
        .collect()
}

/// OTLP's JSON encoding writes 64-bit integers as strings.
fn nanos(t: OffsetDateTime) -> String {
    t.unix_timestamp_nanos().to_string()
}

#[cfg(test)]
mod tests {
    use anastro_api_types::{PostgresMember, WalArchiver};
    use time::format_description::well_known::Rfc3339;

    use super::*;

    fn at(t: &str) -> OffsetDateTime {
        OffsetDateTime::parse(t, &Rfc3339).unwrap()
    }

    fn config(ha: bool) -> Config {
        toml::from_str(&format!(
            r#"
            [cluster]
            name = "prod"
            id = "c_1"
            control_plane = {}
            [observability]
            otlp_endpoint = "http://otel:4318"
            "#,
            if ha {
                r#"["cp1", "cp2", "cp3"]"#
            } else {
                r#"["cp1"]"#
            }
        ))
        .unwrap()
    }

    /// Each point of the metric `name`: its attributes and value.
    fn points(body: &Value, name: &str) -> Vec<(Vec<(String, String)>, String)> {
        let metrics = body["resourceMetrics"][0]["scopeMetrics"][0]["metrics"]
            .as_array()
            .unwrap();
        let m = metrics
            .iter()
            .find(|m| m["name"] == name)
            .unwrap_or_else(|| panic!("no {name}"));
        let data = if m["gauge"].is_object() {
            &m["gauge"]
        } else {
            &m["sum"]
        };
        data["dataPoints"]
            .as_array()
            .unwrap()
            .iter()
            .map(|p| {
                let attrs = p["attributes"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|a| {
                        (
                            a["key"].as_str().unwrap().to_owned(),
                            a["value"]["stringValue"].as_str().unwrap().to_owned(),
                        )
                    })
                    .collect();
                (attrs, p["asInt"].as_str().unwrap().to_owned())
            })
            .collect()
    }

    fn names(body: &Value) -> Vec<String> {
        body["resourceMetrics"][0]["scopeMetrics"][0]["metrics"]
            .as_array()
            .unwrap()
            .iter()
            .map(|m| m["name"].as_str().unwrap().to_owned())
            .collect()
    }

    fn value(body: &Value, name: &str) -> String {
        let p = points(body, name);
        assert_eq!(p.len(), 1, "{name}: {p:?}");
        p[0].1.clone()
    }

    #[test]
    fn a_single_node_without_backups() {
        let cfg = config(false);
        let alerts = [Alert {
            name: "BackupsDisabled".into(),
            detail: "backups are off".into(),
        }];
        let facts = Facts {
            primary: true,
            ..Facts::default()
        };
        let failing = ["apid".to_owned()];
        let s = Sample {
            cfg: &cfg,
            failing: &failing,
            sealed: Some(false),
            alerts: &alerts,
            facts: &facts,
            base_backups: None,
            postgres: None,
        };
        let now = at("2026-11-06T12:00:00Z");
        let body = metrics(&resource("cp1", &cfg), &s, now, now);
        assert_eq!(
            names(&body),
            [
                "anastro.node.healthy",
                "anastro.node.failing",
                "anastro.node.sealed",
                "anastro.alert.active",
                "anastro.postgres.primary",
            ]
        );
        assert_eq!(value(&body, "anastro.node.healthy"), "0");
        assert_eq!(
            points(&body, "anastro.node.failing"),
            [(vec![("check".into(), "apid".into())], "1".into())]
        );
        assert_eq!(value(&body, "anastro.node.sealed"), "0");
        assert_eq!(value(&body, "anastro.postgres.primary"), "1");
        let active = points(&body, "anastro.alert.active");
        assert_eq!(active.len(), ALERTS.len());
        for (attrs, v) in active {
            let expect = if attrs[0].1 == "BackupsDisabled" {
                "1"
            } else {
                "0"
            };
            assert_eq!((attrs[0].0.as_str(), v.as_str()), ("alert", expect));
        }
        let point =
            &body["resourceMetrics"][0]["scopeMetrics"][0]["metrics"][0]["gauge"]["dataPoints"][0];
        assert_eq!(point["timeUnixNano"], "1793966400000000000");
        let res = &body["resourceMetrics"][0]["resource"]["attributes"];
        assert!(
            res.as_array()
                .unwrap()
                .iter()
                .any(|a| a["key"] == "anastro.cluster.id" && a["value"]["stringValue"] == "c_1"),
            "{res}"
        );
    }

    #[test]
    fn the_ha_primary_with_backups() {
        let cfg = config(true);
        let facts = Facts {
            primary: true,
            member: Some(PostgresMember {
                name: "cp1".into(),
                role: "leader".into(),
                state: "running".into(),
                timeline: Some(2),
                lag_bytes: None,
            }),
            etcd: vec![("cp1".into(), true), ("cp2".into(), false)],
            archiver: Some(WalArchiver {
                last_archived_wal: None,
                last_archived_time: Some(at("2026-11-06T11:59:00Z")),
                failed_count: 3,
                last_failed_wal: None,
                last_failed_time: None,
            }),
            verified: Some((false, at("2026-11-06T10:00:00Z"))),
        };
        let base = |t: &str| BaseBackup {
            name: "base".into(),
            finished: Some(at(t)),
            compressed_size: None,
            uncompressed_size: None,
        };
        let list = [base("2026-11-05T03:16:00Z"), base("2026-11-06T03:16:00Z")];
        let s = Sample {
            cfg: &cfg,
            failing: &[],
            sealed: None,
            alerts: &[],
            facts: &facts,
            base_backups: Some(&list),
            postgres: None,
        };
        let now = at("2026-11-06T12:00:00Z");
        let body = metrics(&resource("cp1", &cfg), &s, at("2026-11-06T00:00:00Z"), now);
        assert_eq!(value(&body, "anastro.node.healthy"), "1");
        assert!(points(&body, "anastro.node.failing").is_empty());
        assert!(!names(&body).contains(&"anastro.node.sealed".into()));
        assert!(!names(&body).contains(&"anastro.postgres.replication_lag_bytes".into()));
        assert_eq!(
            points(&body, "anastro.postgres.member"),
            [(
                vec![
                    ("role".into(), "leader".into()),
                    ("state".into(), "running".into())
                ],
                "1".into()
            )]
        );
        assert_eq!(
            points(&body, "anastro.etcd.member_healthy"),
            [
                (vec![("member".into(), "cp1".into())], "1".into()),
                (vec![("member".into(), "cp2".into())], "0".into()),
            ]
        );
        assert_eq!(value(&body, "anastro.backup.wal_archive_age_seconds"), "60");
        assert_eq!(value(&body, "anastro.backup.wal_archive_failures"), "3");
        assert_eq!(value(&body, "anastro.backup.base_backups"), "2");
        assert_eq!(
            value(&body, "anastro.backup.base_backup_age_seconds"),
            (8 * 3600 + 44 * 60).to_string()
        );
        assert_eq!(value(&body, "anastro.backup.verify_ok"), "0");
        assert_eq!(value(&body, "anastro.backup.verify_age_seconds"), "7200");
        let sum = &body["resourceMetrics"][0]["scopeMetrics"][0]["metrics"]
            .as_array()
            .unwrap()
            .iter()
            .find(|m| m["name"] == "anastro.backup.wal_archive_failures")
            .unwrap()["sum"];
        assert_eq!(
            (
                sum["isMonotonic"].as_bool(),
                sum["aggregationTemporality"].as_i64()
            ),
            (Some(true), Some(2))
        );
    }

    #[test]
    fn a_replica_reports_its_lag() {
        let cfg = config(true);
        let facts = Facts {
            member: Some(PostgresMember {
                name: "cp2".into(),
                role: "replica".into(),
                state: "streaming".into(),
                timeline: Some(2),
                lag_bytes: Some(4096),
            }),
            ..Facts::default()
        };
        let s = Sample {
            cfg: &cfg,
            failing: &[],
            sealed: Some(false),
            alerts: &[],
            facts: &facts,
            base_backups: None,
            postgres: None,
        };
        let now = at("2026-11-06T12:00:00Z");
        let body = metrics(&resource("cp2", &cfg), &s, now, now);
        assert_eq!(value(&body, "anastro.postgres.primary"), "0");
        assert_eq!(
            value(&body, "anastro.postgres.replication_lag_bytes"),
            "4096"
        );
        assert!(!names(&body).contains(&"anastro.etcd.member_healthy".into()));
        assert!(
            !names(&body)
                .iter()
                .any(|n| n.starts_with("anastro.backup."))
        );
    }

    fn metric<'a>(body: &'a Value, name: &str) -> &'a Value {
        body["resourceMetrics"][0]["scopeMetrics"][0]["metrics"]
            .as_array()
            .unwrap()
            .iter()
            .find(|m| m["name"] == name)
            .unwrap_or_else(|| panic!("no {name}"))
    }

    #[test]
    fn postgres_reports_its_own_metrics_by_role() {
        let cfg = config(true);
        let database = |name: &str, commits| PgDatabase {
            name: name.into(),
            size_bytes: 8 << 20,
            xid_age: 1000,
            commits,
            blks_hit: 990,
            blks_read: 10,
            ..PgDatabase::default()
        };
        let pg = PgStats {
            replica: true,
            max_connections: 200,
            databases: vec![
                database("anastro", 42),
                PgDatabase {
                    xid_age: 5000,
                    ..database("postgres", 7)
                },
            ],
            backends: [("active".into(), 1), ("idle".into(), 4)].into(),
            oldest_transaction_seconds: 3,
            locks: [("AccessShareLock".into(), 2)].into(),
            locks_waiting: 1,
            replicas: vec![
                PgReplica {
                    name: "cp3".into(),
                    state: "streaming".into(),
                    lag_bytes: Some(512),
                },
                PgReplica {
                    name: "cp4".into(),
                    state: "startup".into(),
                    lag_bytes: None,
                },
            ],
            checkpoints_timed: 5,
            checkpoints_requested: 2,
            wal_bytes: 1 << 30,
            ..PgStats::default()
        };
        let s = Sample {
            cfg: &cfg,
            failing: &[],
            sealed: None,
            alerts: &[],
            facts: &Facts::default(),
            base_backups: None,
            postgres: Some(&pg),
        };
        let started = at("2026-11-06T00:00:00Z");
        let body = metrics(
            &resource("cp2", &cfg),
            &s,
            started,
            at("2026-11-06T12:00:00Z"),
        );
        let replica = |kv: &[(&str, &str)]| -> Vec<(String, String)> {
            kv.iter()
                .chain(&[("role", "replica")])
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect()
        };
        assert_eq!(
            points(&body, "anastro.postgres.commits"),
            [
                (replica(&[("database", "anastro")]), "42".into()),
                (replica(&[("database", "postgres")]), "7".into()),
            ]
        );
        assert_eq!(
            points(&body, "anastro.postgres.database_size_bytes")[0],
            (replica(&[("database", "anastro")]), (8 << 20).to_string())
        );
        assert_eq!(
            points(&body, "anastro.postgres.xid_headroom"),
            [(replica(&[]), ((1i64 << 31) - 5000).to_string())]
        );
        assert_eq!(
            points(&body, "anastro.postgres.backends"),
            [
                (replica(&[("state", "active")]), "1".into()),
                (replica(&[("state", "idle")]), "4".into()),
            ]
        );
        assert_eq!(
            points(&body, "anastro.postgres.checkpoints"),
            [
                (replica(&[("kind", "timed")]), "5".into()),
                (replica(&[("kind", "requested")]), "2".into()),
            ]
        );
        assert_eq!(
            points(&body, "anastro.postgres.replica_lag_bytes"),
            [(
                replica(&[("replica", "cp3"), ("state", "streaming")]),
                "512".into()
            )]
        );
        assert_eq!(value(&body, "anastro.postgres.max_connections"), "200");
        assert_eq!(value(&body, "anastro.postgres.locks_waiting"), "1");
        assert_eq!(
            value(&body, "anastro.postgres.wal_bytes"),
            (1 << 30).to_string()
        );
        for name in ["anastro.postgres.commits", "anastro.postgres.wal_bytes"] {
            let m = metric(&body, name);
            assert_eq!(m["sum"]["isMonotonic"], true, "{name}");
            assert_eq!(
                m["sum"]["dataPoints"][0]["startTimeUnixNano"],
                nanos(started),
                "{name}"
            );
        }
        for name in [
            "anastro.postgres.database_size_bytes",
            "anastro.postgres.backends",
            "anastro.postgres.locks",
        ] {
            assert!(metric(&body, name)["gauge"].is_object(), "{name}");
        }
    }

    /// `PG_STATS` against a real Postgres (`just db-up`), as `machined` reads it.
    #[sqlx::test(migrator = "anastro_db::MIGRATOR")]
    async fn the_statistics_query_reads_postgres(pool: sqlx::PgPool) {
        let mut holder = pool.acquire().await.unwrap();
        sqlx::query("begin").execute(&mut *holder).await.unwrap();
        sqlx::query("lock table core.events in share row exclusive mode")
            .execute(&mut *holder)
            .await
            .unwrap();
        let row: Value = sqlx::query_scalar(PG_STATS).fetch_one(&pool).await.unwrap();
        let pg: PgStats = serde_json::from_value(row).unwrap();
        let db: String = sqlx::query_scalar("select current_database()")
            .fetch_one(&pool)
            .await
            .unwrap();
        let d = pg
            .databases
            .iter()
            .find(|d| d.name == db)
            .unwrap_or_else(|| panic!("no {db}: {pg:?}"));
        assert!(d.size_bytes > 0 && d.xid_age > 0, "{d:?}");
        assert!(!pg.replica);
        assert!(pg.max_connections > 0);
        assert!(pg.backends["idle in transaction"] >= 1, "{pg:?}");
        assert!(pg.locks["ShareRowExclusiveLock"] >= 1, "{pg:?}");
        assert!(pg.wal_bytes > 0);
        assert!(pg.replicas.is_empty());
        sqlx::query("rollback").execute(&mut *holder).await.unwrap();
    }

    #[test]
    fn alerts_are_log_records() {
        let now = at("2026-11-06T12:00:00Z");
        let a = Alert {
            name: "WalArchiveStalled".into(),
            detail: "WAL hasn't archived".into(),
        };
        let raised = alert_record(now, &a, true);
        assert_eq!(raised["severityText"], "WARN");
        assert_eq!(raised["eventName"], "anastro.alert.raised");
        assert_eq!(
            raised["body"]["stringValue"],
            "alert WalArchiveStalled raised: WAL hasn't archived"
        );
        let cleared = alert_record(
            now,
            &Alert {
                name: a.name.clone(),
                detail: String::new(),
            },
            false,
        );
        assert_eq!(cleared["severityNumber"], 9);
        assert_eq!(
            cleared["body"]["stringValue"],
            "alert WalArchiveStalled cleared"
        );
        let body = logs(&json!({}), &[raised, cleared]);
        assert_eq!(
            body["resourceLogs"][0]["scopeLogs"][0]["logRecords"]
                .as_array()
                .unwrap()
                .len(),
            2
        );
    }
}
