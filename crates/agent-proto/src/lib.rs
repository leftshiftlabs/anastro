//! Wire types between a worker's host agent, the control plane and the guest
//! agent inside each microVM (§2.3, §5.2, §14).
//!
//! - `anastro/agent/1`, served by `apid`: the host agent registers, then
//!   heartbeats. Each heartbeat reports what runs and returns the full desired
//!   set of machines for the host (level-triggered: the host agent converges
//!   on it, whatever it missed).
//! - `anastro/host/1`, served by the host agent: `apid` runs commands and
//!   terminals in a machine. `apid` dials it through `machined`'s endpoint, so
//!   the host agent accepts only the endpoints in [`HeartbeatResponse::trusted`].
//! - `anastro/migrate/1`, between host agents: a live move (§9.6), from the
//!   host the move's [`MigrateIn::from`] names.
//! - [`guest`]: the host agent and the guest agent, over vsock.
//! - [`lease`] and [`dwfs_key`]: DWFS lease tokens, and the key provider
//!   runners unwrap keys with (`dwfs-key/1`, §13.13).
//! - [`secrets`]: git credentials and secrets for machines, on
//!   `anastro/agent/1` and from inside the guest (§19).
//!
//! Both iroh protocols carry HTTP/1.1 over each QUIC bidirectional stream, as
//! `anastro/api/1` does (§5.3), with JSON bodies.

pub mod dwfs_key;
pub mod dwfsd;
pub mod guest;
pub mod lease;
pub mod secrets;

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use time::OffsetDateTime;
use uuid::Uuid;

pub const AGENT_ALPN: &[u8] = b"anastro/agent/1";
pub const HOST_ALPN: &[u8] = b"anastro/host/1";
/// Served by host agents to each other: a live move's VM state, disk and
/// workspace handover (§9.6). Open to any endpoint at the handshake; each
/// stream is checked against the move `apid` named.
pub const MIGRATE_ALPN: &[u8] = b"anastro/migrate/1";
/// The `Upgrade:` protocol of a terminal on `anastro/host/1`.
pub const TERMINAL_UPGRADE: &str = "anastro-terminal";

/// `POST /v1/agent/register`. Open to endpoints that aren't enrolled yet: the
/// proof is what enrolls the host agent's endpoint.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RegisterRequest {
    /// The Anastro node the host agent runs on (converged or worker-only).
    pub node: String,
    /// The node's own iroh key's signature (hex) over [`node_proof_message`]
    /// of the host agent's endpoint ID, written by `machined` for the host
    /// agent. `apid` checks it against the node's endpoint in the signed
    /// cluster config.
    pub node_proof: String,
    pub inventory: Inventory,
    /// `node.worker.taints` from the node's config. The scheduler adds
    /// `controlplane:trusted-only` itself for a converged node in a
    /// multi-node cluster (§2.3).
    #[serde(default)]
    pub taints: Vec<String>,
}

/// What a node's key signs to vouch for its host agent's endpoint.
pub fn node_proof_message(host_endpoint_id: &str) -> Vec<u8> {
    format!("anastro-host-agent:{host_endpoint_id}").into_bytes()
}

/// What a host agent presents to the cluster's relays, which let it in
/// before it has registered (§11.4): `<node endpoint>.<node proof>`, the
/// proof it registers with and the key that signed it.
pub fn relay_token(node_endpoint: &str, node_proof: &str) -> String {
    format!("{node_endpoint}.{node_proof}")
}

/// The node endpoint and proof in a [`relay_token`].
pub fn parse_relay_token(token: &str) -> Option<(&str, &str)> {
    token.split_once('.')
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RegisterResponse {
    pub host_id: Uuid,
    pub heartbeat_interval_secs: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Inventory {
    /// `aarch64` or `x86_64`.
    pub arch: String,
    pub cpus: u32,
    pub memory_bytes: u64,
    /// Space for machines on `node.worker.vm_disk`.
    pub disk_bytes: u64,
    /// Hosts with the same group can live-move machines between them (§9.6).
    pub migration_group: String,
    /// e.g. `cloud-hypervisor v48.0`.
    pub hypervisor: String,
    /// How to reach the host agent's endpoint, as hints: the addresses it
    /// listens on (`ip:port`), and the URL of the relay it's homed on (§11.3).
    pub addrs: Vec<String>,
    /// Guest environments this host can boot without building (`base`, ...).
    pub environments: Vec<String>,
}

/// `POST /v1/agent/heartbeat`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Heartbeat {
    pub host_id: Uuid,
    pub machines: Vec<ObservedMachine>,
    pub free: Resources,
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize)]
pub struct Resources {
    pub cpus: u32,
    pub memory_bytes: u64,
    pub disk_bytes: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HeartbeatResponse {
    /// Every machine that should exist on this host. A machine the host has
    /// that isn't listed is destroyed.
    pub desired: Vec<DesiredMachine>,
    /// Endpoint IDs allowed to dial `anastro/host/1`: the control-plane nodes'.
    pub trusted: Vec<String>,
    pub heartbeat_interval_secs: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DesiredMachine {
    pub machine_id: Uuid,
    /// Bumped on every change to the spec or desired state.
    pub generation: u64,
    pub state: DesiredState,
    pub spec: MachineSpec,
    /// Live-move this running machine to another host (§9.6): the attempt
    /// under way.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub migrate: Option<MigrateOut>,
    /// A machine live-moving here: get ready for it and take its state from
    /// the host named, rather than booting it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub incoming: Option<MigrateIn>,
}

/// A live move's source side (§9.6).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MigrateOut {
    /// New for each attempt: a failed one is never resumed.
    pub attempt: Uuid,
    /// The target host agent's endpoint ID.
    pub to: String,
    /// Its inventory's `addrs`.
    #[serde(default)]
    pub addrs: Vec<String>,
    /// `[machines.drain] max_pause`.
    pub max_pause_ms: u64,
}

/// A live move's target side.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MigrateIn {
    pub attempt: Uuid,
    /// The source host agent's endpoint ID: the only one that may send it.
    pub from: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DesiredState {
    Running,
    /// Shut down and release compute, keeping the machine's disk on this host.
    Stopped,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MachineSpec {
    pub name: String,
    pub cpus: u32,
    pub memory_bytes: u64,
    pub disk_bytes: u64,
    pub environment: Environment,
    /// Added to the environment of every process started in the machine.
    pub env: BTreeMap<String, String>,
    /// The machine's workspace (§13.11): the host's `dwfsd` mounts this
    /// branch, leased RW, at the machine's workspace path before it starts.
    /// None: a plain directory on the host, kept only there.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace: Option<WorkspaceSpec>,
    /// Its place on the machines' network, the same on every host: its
    /// address is the network's `slot + 1`th (§9.6). None: the host picks.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slot: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceSpec {
    pub org: Uuid,
    pub workspace: Uuid,
    pub branch: Uuid,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Environment {
    /// The guest image shipped with Anastro.
    Base,
    /// A Nix flake output that builds a guest environment.
    Nix { flake: String },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ObservedMachine {
    pub machine_id: Uuid,
    /// The desired generation this state was reached for.
    pub generation: u64,
    pub state: ObservedState,
    /// The machine's address on the host's machine network.
    pub ip: Option<String>,
    /// The last command, terminal or service activity, for idle spin-down.
    #[serde(with = "time::serde::rfc3339::option")]
    pub last_activity: Option<OffsetDateTime>,
    pub error: Option<String>,
    /// How its last live move ended, on this side (§9.6).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub migration: Option<MigrationReport>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MigrationReport {
    pub attempt: Uuid,
    #[serde(flatten)]
    pub outcome: MigrationOutcome,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum MigrationOutcome {
    /// It runs on the target. `pause_ms`: how long it was paused, as the
    /// source measured it.
    Done { pause_ms: Option<u64> },
    /// Cancelled: it still runs on the source, unless `restarted`: it failed
    /// after its workspace was handed over, and the source booted it again.
    Failed {
        error: String,
        #[serde(default)]
        restarted: bool,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ObservedState {
    Starting,
    Running,
    Stopping,
    Stopped,
    Failed,
}

/// `POST /v1/machines/{id}/exec` on `anastro/host/1`. The response body is
/// newline-delimited [`ExecEvent`]s, ending with [`ExecEvent::Exit`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExecRequest {
    /// Run as `bash -lc <command>`.
    pub command: String,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    pub cwd: Option<String>,
    pub timeout_secs: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ExecEvent {
    Stdout {
        data: String,
    },
    Stderr {
        data: String,
    },
    /// `code` is null if the process was killed by a signal.
    Exit {
        code: Option<i32>,
        signal: Option<i32>,
    },
    Error {
        message: String,
    },
}

/// `GET /v1/machines/{id}/terminal?rows=&cols=` on `anastro/host/1` upgrades
/// the connection to the terminal's raw bytes (`Upgrade:` [`TERMINAL_UPGRADE`],
/// answered with 101). `POST /v1/machines/{id}/signal`
/// sends a signal to every process a running exec started.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SignalRequest {
    pub signal: i32,
}

/// `POST /v1/machines/{id}/checkpoint` on `anastro/host/1` (§13.7, §14.5):
/// the guest flushes (`syncfs`), then `dwfsd` seals, uploads and commits the
/// workspace's snapshot, writing `link` in the same transaction as the head
/// CAS. Answered by [`Checkpointed`]; 409 if the machine has no workspace or
/// its lease is fenced.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CheckpointRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub link: Option<CheckpointLink>,
}

/// `(thread, entry, machine) -> snapshot` (§14.5).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckpointLink {
    pub thread: Uuid,
    pub entry: String,
    pub machine: Uuid,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Checkpointed {
    /// The branch head before (`fs_before`); null for its first snapshot.
    pub parent: Option<String>,
    /// The new head (`fs_after`). Equal to `parent` when nothing changed.
    pub snapshot: String,
}
