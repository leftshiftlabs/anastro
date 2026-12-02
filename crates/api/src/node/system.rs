use std::time::Duration;

use anastro_api_types::{HealthStatus, LogEntry, NodeHealth, NodeVersion, Problem, ServiceInfo};
use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::sse::{Event, KeepAlive, Sse};
use futures::Stream;
use serde::Deserialize;
use time::OffsetDateTime;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::Command;
use utoipa::IntoParams;
use utoipa_axum::{router::OpenApiRouter, routes};

use super::NodeState;
use crate::ApiError;

const RESTART_TIMEOUT: Duration = Duration::from_secs(90);
const MAX_LINES: u32 = 10_000;

pub fn router() -> OpenApiRouter<NodeState> {
    OpenApiRouter::new()
        .routes(routes!(version))
        .routes(routes!(liveness))
        .routes(routes!(health))
        .routes(routes!(list_services))
        .routes(routes!(restart_service))
        .routes(routes!(service_logs))
}

/// Process liveness. It deliberately does not inspect Garage, Postgres, or peers.
#[utoipa::path(
    get,
    path = "/v1/liveness",
    tag = "system",
    operation_id = "node_liveness",
    extensions(("x-roles" = json!(["cluster:viewer"]))),
    responses((status = 200, body = String))
)]
async fn liveness() -> &'static str {
    "ok"
}

#[utoipa::path(
    get,
    path = "/v1/version",
    tag = "system",
    operation_id = "node_version",
    extensions(("x-roles" = json!(["cluster:viewer"]))),
    responses((status = 200, body = NodeVersion))
)]
pub(super) async fn version(State(state): State<NodeState>) -> Json<NodeVersion> {
    Json(NodeVersion {
        node: state.node,
        version: env!("CARGO_PKG_VERSION").into(),
        git_sha: option_env!("ANASTRO_GIT_SHA").map(Into::into),
        boot_id: std::fs::read_to_string("/proc/sys/kernel/random/boot_id")
            .ok()
            .map(|s| s.trim().to_owned()),
        image_version: image_version(),
        boot_complete: boot_complete().await,
        boot_blessed: Some(boot_blessed().await),
        arch: anastro_config::release::expected_architecture()
            .ok()
            .map(Into::into),
        secure_boot_certificate_sha256: image_trust_sha256(
            "ANASTRO_SECURE_BOOT_CERTIFICATE",
            anastro_config::release::secure_boot_certificate_sha256,
        ),
        pcr_public_key_sha256: image_trust_sha256(
            "ANASTRO_PCR_PUBLIC_KEY",
            anastro_config::release::pcr_public_key_sha256,
        ),
        release_floor: state
            .layout
            .as_ref()
            .and_then(|layout| super::upgrade::release_floor(layout)),
    })
}

/// A key the image trusts releases to be signed with, hashed as a release's
/// `ANASTRO-SECURITY.json` names it.
fn image_trust_sha256(variable: &str, hash: fn(&[u8]) -> Result<String, String>) -> Option<String> {
    let pem = super::upgrade::read_image_trust(variable).ok()?;
    hash(&pem).ok()
}

/// Whether this boot has reached `boot-complete.target`. A boot
/// systemd-boot isn't counting has nothing to bless.
async fn boot_complete() -> bool {
    !std::path::Path::new(BOOT_COUNT_VAR).exists() || active("boot-complete.target").await
}

/// Whether this boot can no longer fall back to the previous slot on its own
/// (§9.3): systemd-boot isn't counting it, or `systemd-bless-boot` has
/// blessed it, and on a production image `anastro-release-floor` has
/// recorded the release as the floor too (it runs only after the blessing).
/// `boot-complete.target` alone comes before both.
pub async fn boot_blessed() -> bool {
    if !std::path::Path::new(BOOT_COUNT_VAR).exists() {
        return true;
    }
    let unit = if std::path::Path::new("/etc/anastro/production-image").exists() {
        "anastro-release-floor.service"
    } else {
        "systemd-bless-boot.service"
    };
    active(unit).await
}

async fn active(unit: &str) -> bool {
    Command::new("systemctl")
        .args(["is-active", "--quiet", unit])
        .status()
        .await
        .is_ok_and(|s| s.success())
}

/// Degraded when any of the node's services isn't active.
#[utoipa::path(
    get,
    path = "/v1/health",
    tag = "system",
    operation_id = "node_health",
    extensions(("x-roles" = json!(["cluster:viewer"]))),
    responses(
        (status = 200, description = "Every service and role-specific dependency is ready, including Garage and Postgres where assigned", body = NodeHealth),
        (status = 503, description = "Something isn't", body = NodeHealth),
    )
)]
async fn health(
    State(state): State<NodeState>,
) -> Result<(StatusCode, Json<NodeHealth>), ApiError> {
    let failing = failing(&state).await?;
    let (code, status) = if failing.is_empty() {
        (StatusCode::OK, HealthStatus::Ok)
    } else {
        (StatusCode::SERVICE_UNAVAILABLE, HealthStatus::Degraded)
    };
    Ok((
        code,
        Json(NodeHealth {
            alerts: state.alerts.lock().expect("alerts lock").clone(),
            node: state.node,
            status,
            failing,
        }),
    ))
}

/// The checks the node fails, as `GET /v1/health` names them: its services
/// that aren't active, and the rest.
pub(super) async fn failing(state: &NodeState) -> Result<Vec<String>, ApiError> {
    let mut failing: Vec<String> = services(state)
        .await?
        .into_iter()
        .filter(|s| s.active_state != "active")
        .map(|s| s.name)
        .collect();
    if let super::Postgres::Patroni { url, http } = &state.postgres {
        failing.extend(super::services::failing_ha(url, http).await);
    }
    if state
        .config
        .config()
        .and_then(|c| c.node)
        .is_some_and(|n| n.boot.secure_boot)
        && !super::services::secure_boot_on()
    {
        failing.push("secure-boot".into());
    }
    if !super::services::image_security_ok() {
        failing.push("image-security".into());
    }
    // Sealed: nothing that needs a secret runs (§8.4).
    if let (Some(secrets), Some(cfg)) = (&state.secrets, state.config.config())
        && !secrets.missing(&cfg).is_empty()
    {
        failing.push("secrets".into());
    }
    // The API a sealed node serves runs nothing yet, unsealed or not: the
    // node starts its services once it's served its last request.
    if state.secrets.is_some() && state.layout.is_none() {
        failing.push("starting".into());
    }
    if let Some(layout) = &state.layout
        && let Some(reason) = super::services::readiness_failure_at(
            &layout.run_dir.join("readiness.json"),
            Duration::from_secs(30),
        )
    {
        failing.push(reason);
    }
    failing.sort();
    failing.dedup();
    Ok(failing)
}

#[utoipa::path(
    get,
    path = "/v1/services",
    tag = "system",
    operation_id = "list_services",
    extensions(("x-roles" = json!(["cluster:viewer"]))),
    responses((status = 200, body = Vec<ServiceInfo>))
)]
async fn list_services(State(state): State<NodeState>) -> Result<Json<Vec<ServiceInfo>>, ApiError> {
    Ok(Json(services(&state).await?))
}

/// Restart a service and wait for systemd to finish the job.
#[utoipa::path(
    post,
    path = "/v1/services/{name}/restart",
    tag = "system",
    operation_id = "restart_service",
    extensions(("x-roles" = json!(["cluster:operator"]))),
    params(("name" = String, Path, description = "A name from `GET /v1/services`")),
    responses(
        (status = 200, description = "Restarted", body = ServiceInfo),
        (status = 404, body = Problem),
        (status = 409, description = "Etcd restart is locked or would lose quorum", body = Problem),
        (status = 500, description = "systemd couldn't restart it", body = Problem),
    )
)]
async fn restart_service(
    State(state): State<NodeState>,
    Path(name): Path<String>,
) -> Result<Json<ServiceInfo>, ApiError> {
    let unit = unit(&state, &name)?;
    let mut etcd_restart = if unit == super::services::ETCD {
        let conflict = |e| ApiError::new(StatusCode::CONFLICT, format!("{e:#}"));
        let cfg = state
            .config
            .config()
            .ok_or_else(|| conflict(anyhow::anyhow!("no etcd configuration")))?;
        let lock = super::etcd::lock_restart(&super::etcd::peers(&cfg), &state.node)
            .await
            .map_err(conflict)?;
        super::etcd::quorum_without(&cfg, &state.node, "restarting")
            .await
            .map_err(|why| ApiError::new(StatusCode::CONFLICT, why))?;
        Some(lock)
    } else {
        None
    };
    if let Some(lock) = etcd_restart.as_mut() {
        lock.pin()
            .await
            .map_err(|e| ApiError::new(StatusCode::CONFLICT, format!("{e:#}")))?;
    }
    tracing::info!(service = name, unit, "restarting");
    let out = tokio::time::timeout(
        RESTART_TIMEOUT,
        Command::new("systemctl").args(["restart", unit]).output(),
    )
    .await
    .map_err(|_| ApiError::new(StatusCode::GATEWAY_TIMEOUT, "restart is taking too long"))?
    .map_err(|e| internal(format!("systemctl: {e}")))?;
    if !out.status.success() {
        return Err(ApiError::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            String::from_utf8_lossy(&out.stderr).trim().to_owned(),
        ));
    }
    if let Some(lock) = etcd_restart {
        lock.release()
            .await
            .map_err(|e| internal(format!("{e:#}")))?;
    }
    Ok(Json(show(&name, unit).await?))
}

#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
struct LogsQuery {
    /// How many past entries to send first (default 100, at most 10000).
    lines: Option<u32>,
    /// Keep sending new entries until the client goes away.
    #[serde(default)]
    follow: bool,
}

/// A service's journal, as `log` Server-Sent Events carrying a `LogEntry`.
#[utoipa::path(
    get,
    path = "/v1/services/{name}/logs",
    tag = "system",
    operation_id = "service_logs",
    extensions(("x-roles" = json!(["cluster:operator"]))),
    params(("name" = String, Path), LogsQuery),
    responses(
        (status = 200, content_type = "text/event-stream", body = LogEntry),
        (status = 404, body = Problem),
    )
)]
async fn service_logs(
    State(state): State<NodeState>,
    Path(name): Path<String>,
    Query(q): Query<LogsQuery>,
) -> Result<Sse<impl Stream<Item = Result<Event, std::convert::Infallible>>>, ApiError> {
    let unit = log_unit(&state, &name)?;
    let lines = q.lines.unwrap_or(100).min(MAX_LINES).to_string();
    let mut cmd = Command::new("journalctl");
    cmd.args([
        "--unit",
        unit,
        "--output=json",
        "--no-pager",
        "--lines",
        &lines,
    ]);
    if q.follow {
        cmd.arg("--follow");
    }
    let mut child = cmd
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| internal(format!("journalctl: {e}")))?;
    let stdout = child.stdout.take().expect("piped");
    // The child lives as long as the stream: when the client goes away, the
    // stream is dropped and journalctl is killed.
    let stream = futures::stream::unfold(
        (BufReader::new(stdout).lines(), child),
        |(mut lines, child)| async move {
            loop {
                match lines.next_line().await {
                    Ok(Some(line)) => {
                        if let Some(entry) = parse_entry(&line) {
                            let event = Event::default()
                                .event("log")
                                .json_data(entry)
                                .expect("log entries serialize");
                            return Some((Ok(event), (lines, child)));
                        }
                    }
                    Ok(None) | Err(_) => return None,
                }
            }
        },
    );
    Ok(Sse::new(stream).keep_alive(KeepAlive::default()))
}

fn parse_entry(line: &str) -> Option<LogEntry> {
    let v: serde_json::Value = serde_json::from_str(line).ok()?;
    let micros: i128 = v["__REALTIME_TIMESTAMP"].as_str()?.parse().ok()?;
    let time = OffsetDateTime::from_unix_timestamp_nanos(micros * 1000).ok()?;
    // journald sends non-UTF-8 messages as an array of bytes.
    let message = match &v["MESSAGE"] {
        serde_json::Value::String(s) => s.clone(),
        serde_json::Value::Array(bytes) => String::from_utf8_lossy(
            &bytes
                .iter()
                .filter_map(|b| b.as_u64().map(|b| b as u8))
                .collect::<Vec<u8>>(),
        )
        .into_owned(),
        _ => String::new(),
    };
    let priority = v["PRIORITY"].as_str().and_then(|p| p.parse().ok());
    Some(LogEntry {
        time,
        priority,
        message,
    })
}

/// A service's journal: one in the node's plan, or one every node runs that
/// no plan lists, `machined` itself (its WAL-G, config and service work) and
/// Garage's disk preparation. Only logs: these aren't restarted from here.
fn log_unit<'a>(state: &'a NodeState, name: &str) -> Result<&'a str, ApiError> {
    match name {
        "machined" => Ok("anastro-machined.service"),
        "garage-prepare" => Ok("anastro-garage-prepare.service"),
        _ => unit(state, name),
    }
}

fn unit<'a>(state: &'a NodeState, name: &str) -> Result<&'a str, ApiError> {
    state.unit(name).ok_or_else(|| {
        ApiError::new(
            StatusCode::NOT_FOUND,
            format!("no service {name:?} on this node"),
        )
    })
}

pub(super) async fn services(state: &NodeState) -> Result<Vec<ServiceInfo>, ApiError> {
    let mut out = Vec::with_capacity(state.services.len());
    for (name, unit) in &state.services {
        out.push(show(name, unit).await?);
    }
    Ok(out)
}

pub(super) async fn show(name: &str, unit: &str) -> Result<ServiceInfo, ApiError> {
    let out = Command::new("systemctl")
        .args([
            "show",
            "--timestamp=unix",
            "--property=ActiveState,SubState,MainPID,ActiveEnterTimestamp",
            unit,
        ])
        .output()
        .await
        .map_err(|e| internal(format!("systemctl: {e}")))?;
    if !out.status.success() {
        return Err(ApiError::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            String::from_utf8_lossy(&out.stderr).trim().to_owned(),
        ));
    }
    Ok(parse_show(
        name,
        unit,
        &String::from_utf8_lossy(&out.stdout),
    ))
}

fn parse_show(name: &str, unit: &str, text: &str) -> ServiceInfo {
    let get = |key: &str| {
        text.lines()
            .find_map(|l| l.strip_prefix(key)?.strip_prefix('='))
            .unwrap_or("")
    };
    ServiceInfo {
        name: name.to_owned(),
        unit: unit.to_owned(),
        active_state: get("ActiveState").to_owned(),
        sub_state: get("SubState").to_owned(),
        since: get("ActiveEnterTimestamp")
            .strip_prefix('@')
            .and_then(|s| s.parse().ok())
            .and_then(|s| OffsetDateTime::from_unix_timestamp(s).ok()),
        main_pid: get("MainPID").parse().ok().filter(|&p| p != 0),
    }
}

fn internal(e: impl std::fmt::Display) -> ApiError {
    tracing::error!(error = %e, "node operation");
    ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, e.to_string())
}

/// Set by systemd-boot when it boots an entry with tries left.
const BOOT_COUNT_VAR: &str =
    "/sys/firmware/efi/efivars/LoaderBootCountPath-4a67b082-0a4c-41cf-b6c7-440b29bb8c4f";

pub(super) use anastro_hardware::image_version;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_systemctl_show() {
        let s = parse_show(
            "apid",
            "anastro-apid.service",
            "MainPID=812\nActiveState=active\nSubState=running\nActiveEnterTimestamp=@1700000000\n",
        );
        assert_eq!(s.active_state, "active");
        assert_eq!(s.sub_state, "running");
        assert_eq!(s.main_pid, Some(812));
        assert_eq!(s.since.unwrap().unix_timestamp(), 1_700_000_000);

        let s = parse_show(
            "relay",
            "anastro-relay.service",
            "MainPID=0\nActiveState=inactive\nSubState=dead\nActiveEnterTimestamp=\n",
        );
        assert_eq!((s.main_pid, s.since), (None, None));
    }

    #[test]
    fn parses_journal_entries() {
        let e = parse_entry(
            r#"{"__REALTIME_TIMESTAMP":"1700000000123456","PRIORITY":"6","MESSAGE":"hello"}"#,
        )
        .unwrap();
        assert_eq!(e.message, "hello");
        assert_eq!(e.priority, Some(6));
        assert_eq!(e.time.unix_timestamp(), 1_700_000_000);
        let e = parse_entry(r#"{"__REALTIME_TIMESTAMP":"1","MESSAGE":[104,105,255]}"#).unwrap();
        assert_eq!(e.message, "hi\u{fffd}");
        assert!(parse_entry("not json").is_none());
    }
}
