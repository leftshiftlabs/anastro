//! Request and response types shared by the server and generated clients.

use serde::{Deserialize, Serialize};
use time::OffsetDateTime;
use utoipa::ToSchema;
use uuid::Uuid;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum HealthStatus {
    Ok,
    Degraded,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ComponentStatus {
    Ok,
    Down,
    Disabled,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct Health {
    pub status: HealthStatus,
    pub database: ComponentStatus,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct VersionInfo {
    pub version: String,
    pub git_sha: Option<String>,
}

/// RFC 9457 problem details.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct Problem {
    #[serde(rename = "type", default = "about_blank")]
    pub type_: String,
    pub title: String,
    pub status: u16,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub instance: Option<String>,
}

fn about_blank() -> String {
    "about:blank".into()
}

/// The caller as the API sees it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum WhoAmI {
    Anonymous,
    User {
        id: Uuid,
        name: String,
        cluster_role: Option<String>,
        /// Endpoint ID of the device key this request came from.
        device: String,
    },
    Node {
        name: String,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct StartDeviceLogin {
    /// The new device's iroh endpoint ID.
    pub endpoint_id: String,
    /// Shown to the approver and in the device list.
    pub name: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct DeviceLogin {
    /// Poll `GET /v1/auth/device-logins/{id}` with this.
    pub id: Uuid,
    /// What the user enters to approve the device, e.g. `KQ7-4MZ`.
    pub code: String,
    #[serde(with = "time::serde::rfc3339")]
    pub expires_at: OffsetDateTime,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum DeviceLoginStatus {
    Pending,
    Approved,
    Expired,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct DeviceLoginState {
    pub status: DeviceLoginStatus,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct ApproveDevice {
    pub code: String,
    /// The device stops working after this many days. Default: never.
    pub expires_in_days: Option<u16>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct Device {
    pub endpoint_id: String,
    pub name: String,
    #[serde(with = "time::serde::rfc3339")]
    pub approved_at: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339::option")]
    pub expires_at: Option<OffsetDateTime>,
    #[serde(with = "time::serde::rfc3339::option")]
    pub revoked_at: Option<OffsetDateTime>,
    /// The device making this request.
    pub current: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct NodeInfo {
    pub name: String,
    pub endpoint_id: String,
    #[serde(with = "time::serde::rfc3339")]
    pub registered_at: OffsetDateTime,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct NodeVersion {
    pub node: String,
    pub version: String,
    pub git_sha: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct NodeHealth {
    pub node: String,
    pub status: HealthStatus,
    /// Services that aren't active.
    pub failing: Vec<String>,
}

/// A systemd unit `machined` manages.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct ServiceInfo {
    /// What the node API calls it: `apid`, `postgres`, `etcd`, …
    pub name: String,
    pub unit: String,
    /// systemd's `ActiveState`: `active`, `inactive`, `failed`, `activating`, …
    pub active_state: String,
    pub sub_state: String,
    /// When it last entered `active`.
    #[serde(with = "time::serde::rfc3339::option")]
    pub since: Option<OffsetDateTime>,
    pub main_pid: Option<u32>,
}

/// One journal entry, sent as a `log` Server-Sent Event.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct LogEntry {
    #[serde(with = "time::serde::rfc3339")]
    pub time: OffsetDateTime,
    /// syslog priority: 0 (emergency) to 7 (debug).
    pub priority: Option<u8>,
    pub message: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum PostgresMode {
    /// One node, plain Postgres.
    Single,
    /// Patroni across the control plane (§6.1).
    Ha,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct PostgresMember {
    pub name: String,
    /// `leader`, `sync_standby` or `replica` (`primary` in single mode).
    pub role: String,
    /// `running`, `streaming`, `stopped`, …
    pub state: String,
    pub timeline: Option<u64>,
    /// Replication lag in bytes, for replicas.
    pub lag_bytes: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct PostgresStatus {
    pub mode: PostgresMode,
    pub members: Vec<PostgresMember>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct Switchover {
    /// The member to promote. Default: Patroni picks a healthy sync standby.
    pub target: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct SwitchoverResult {
    pub from: String,
    /// The new leader, once Patroni reports one.
    pub to: Option<String>,
}
