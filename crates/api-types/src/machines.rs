//! Machines and hosts (§14, §15.5).

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use time::OffsetDateTime;
use utoipa::{IntoParams, ToSchema};
use uuid::Uuid;

/// Where a machine is in its lifecycle (§14.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum MachineState {
    /// Waiting for a host, or for room on its own.
    Pending,
    Starting,
    Running,
    Stopping,
    Stopped,
    Failed,
    Destroying,
    Destroyed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum DesiredMachineState {
    Running,
    Stopped,
    Destroyed,
}

/// What a machine boots.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Environment {
    /// The guest image shipped with Anastro.
    Base,
    /// A Nix flake output that builds a guest environment, e.g.
    /// `github:acme/envs#node`.
    Nix { flake: String },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct MachineResources {
    pub cpus: u32,
    pub memory_bytes: u64,
    pub disk_bytes: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum CreatorKind {
    User,
    Thread,
    ServiceAccount,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct Creator {
    pub kind: CreatorKind,
    pub id: Uuid,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct Machine {
    pub id: Uuid,
    pub project: Uuid,
    pub name: String,
    pub state: MachineState,
    pub desired_state: DesiredMachineState,
    /// Bumped on every change to what the machine should be.
    pub generation: u64,
    /// The host it runs on, or keeps its disk on while stopped.
    pub host: Option<Uuid>,
    /// That host's node.
    pub node: Option<String>,
    pub environment: Environment,
    pub resources: MachineResources,
    /// The thread it's attached to.
    pub thread: Option<Uuid>,
    /// Whose access it acts with when unattached (§18.6).
    pub owner: Uuid,
    pub created_by: Creator,
    /// Its address on its host's machine network.
    pub ip: Option<String>,
    /// Why it failed, or why it waits for a host.
    pub error: Option<String>,
    #[serde(with = "time::serde::rfc3339::option")]
    pub last_activity: Option<OffsetDateTime>,
    #[serde(with = "time::serde::rfc3339::option")]
    pub running_since: Option<OffsetDateTime>,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339")]
    pub updated_at: OffsetDateTime,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct CreateMachine {
    pub project: Uuid,
    /// Unique in the project among machines that exist. Default: generated.
    pub name: Option<String>,
    /// Default: `base`.
    pub environment: Option<Environment>,
    /// Default: 2.
    pub cpus: Option<u32>,
    /// Default: 4 GiB.
    pub memory_bytes: Option<u64>,
    /// Default: 20 GiB.
    pub disk_bytes: Option<u64>,
    /// Added to the environment of every process started in it.
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    /// Host taints it may land on, e.g. `controlplane:trusted-only` (§2.3).
    #[serde(default)]
    pub tolerations: Vec<String>,
    /// Attach it to this thread.
    pub thread: Option<Uuid>,
}

#[derive(Debug, Clone, Serialize, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct MachineQuery {
    /// Only this project's machines. Default: every project you can see.
    pub project: Option<Uuid>,
    /// Only attached (`true`) or unattached (`false`) machines.
    pub attached: Option<bool>,
    pub state: Option<MachineState>,
    /// Only machines attached to this thread.
    pub thread: Option<Uuid>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct AttachMachine {
    pub thread: Uuid,
    /// Take it from the thread that holds it. Project owners only.
    #[serde(default)]
    pub force: bool,
}

/// `POST /v1/machines/{id}/bash`.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct BashRequest {
    /// Run as `bash -lc <cmd>`.
    pub cmd: String,
    /// Checkpoint the machine after the command (§14.5). Accepted; the
    /// checkpoint itself isn't taken yet, so `fs_before` and `fs_after` are
    /// null.
    #[serde(default = "yes")]
    pub commit: bool,
    /// A retry with the same key returns the recorded result and never runs
    /// the command again (§14.9). Default: a new key, so every call runs.
    pub idempotency_key: Option<String>,
    pub cwd: Option<String>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    pub timeout_secs: Option<u64>,
}

fn yes() -> bool {
    true
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum OutputStream {
    Stdout,
    Stderr,
}

/// How a bash call ended.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct BashResult {
    pub run: Uuid,
    /// Null when killed by a signal, or interrupted.
    pub exit_code: Option<i32>,
    pub signal: Option<i32>,
    /// Stdout and stderr as they arrived (the record keeps the first MiB).
    pub output: String,
    /// The host or its connection went away before the command ended. It is
    /// never run again (§14.10).
    pub interrupted: bool,
    pub error: Option<String>,
    /// This is the recorded result of an earlier call with the same key.
    pub replayed: bool,
    pub fs_before: Option<String>,
    pub fs_after: Option<String>,
}

/// `text/event-stream` events of a bash call: `output` events, then one
/// `result`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum BashEvent {
    Output { stream: OutputStream, data: String },
    Result(BashResult),
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct SignalMachine {
    /// e.g. 2 (SIGINT), 15 (SIGTERM), 9 (SIGKILL).
    pub signal: i32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum HostState {
    Ready,
    /// Missed its heartbeats; its machines stay where they are.
    Unreachable,
    /// Gone long enough that its machines were moved (§14.10).
    Lost,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct HostInventory {
    pub arch: String,
    pub cpus: u32,
    pub memory_bytes: u64,
    pub disk_bytes: u64,
    pub migration_group: String,
    pub hypervisor: String,
    pub environments: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct Host {
    pub id: Uuid,
    pub node: String,
    pub endpoint_id: String,
    pub state: HostState,
    /// `anastroctl hosts cordon`: no new machine lands on it.
    pub cordoned: bool,
    /// What the scheduler sees: the node's, plus `draining:NoSchedule` while
    /// cordoned and `controlplane:trusted-only` on a converged node (§2.3).
    pub taints: Vec<String>,
    /// The node also runs the control plane.
    pub converged: bool,
    pub inventory: Option<HostInventory>,
    /// What its machines take.
    pub allocated: MachineResources,
    /// What it reported free.
    pub free: Option<MachineResources>,
    pub machines: u32,
    #[serde(with = "time::serde::rfc3339")]
    pub last_heartbeat: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339")]
    pub registered_at: OffsetDateTime,
}
