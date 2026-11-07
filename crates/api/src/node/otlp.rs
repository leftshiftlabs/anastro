//! OTLP export (§10): when `observability.otlp_endpoint` is set, each node
//! pushes its metrics there after every round of alerts, and each alert it
//! raises or clears as a log record. OTLP over HTTP with JSON bodies, to
//! `<endpoint>/v1/metrics` and `<endpoint>/v1/logs`, with the headers in
//! `observability.otlp_headers`. The config is read every round, so a change
//! takes effect at the next.

use std::time::Duration;

use anastro_api_types::{Alert, BaseBackup};
use anastro_config::Config;
use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
use serde_json::{Value, json};
use time::OffsetDateTime;

use super::NodeState;
use super::alerts::Facts;
use super::{services, system};

/// The alerts a node raises (`super::alerts`). Each is exported every round,
/// 0 while it isn't raised, so a cleared alert shows as cleared.
const ALERTS: [&str; 7] = [
    "BackupsDisabled",
    "BaseBackupMissed",
    "BackupVerifyFailed",
    "EtcdQuorumAtRisk",
    "PostgresNoPrimary",
    "ReplicationLagHigh",
    "WalArchiveStalled",
];
/// Alert records kept while the endpoint doesn't take them.
const PENDING: usize = 100;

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
        let sample = Sample {
            cfg,
            failing: &failing,
            sealed,
            alerts,
            facts,
            base_backups,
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

/// `ExportMetricsServiceRequest`, as OTLP's JSON encoding writes it. All
/// gauges but the archiver's failures, a cumulative sum.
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
        m.push(json!({
            "name": "anastro.backup.wal_archive_failures",
            "unit": "1",
            "description": "WAL segments that failed to archive, since Postgres started counting",
            "sum": {
                "aggregationTemporality": 2,
                "isMonotonic": true,
                "dataPoints": [{
                    "startTimeUnixNano": nanos(started),
                    "timeUnixNano": nanos(now),
                    "asInt": a.failed_count.to_string(),
                }],
            },
        }));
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
