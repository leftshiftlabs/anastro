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
pub mod firewall;
pub mod guest;
pub mod lease;
#[cfg(target_os = "linux")]
pub mod mountinfo;
pub mod secrets;

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use time::OffsetDateTime;
use uuid::Uuid;

pub const AGENT_ALPN: &[u8] = b"anastro/agent/1";
pub const HOST_ALPN: &[u8] = b"anastro/host/1";
/// Security options required on every host and guest workspace mount.
///
/// These are per-mount restrictions. Callers must verify the effective mount
/// after mounting or remounting rather than trusting the requested options.
pub const WORKSPACE_MOUNT_POLICY: [&str; 3] = ["nodev", "nosuid", "noexec"];
/// Served by host agents to each other: a live move's VM state, disk and
/// workspace handover (§9.6). Open to any endpoint at the handshake; each
/// stream is checked against the move `apid` named.
pub const MIGRATE_ALPN: &[u8] = b"anastro/migrate/1";
/// The `Upgrade:` protocol of a terminal on `anastro/host/1`.
pub const TERMINAL_UPGRADE: &str = "anastro-terminal";
/// The `Upgrade:` protocol of a machine's browser on `anastro/host/1`:
/// `GET /v1/machines/{id}/browser`, answered with 101 and
/// [`DEVTOOLS_PATH`], then the raw bytes of its DevTools port.
pub const BROWSER_UPGRADE: &str = "anastro-browser";
/// The 101's header naming the browser's DevTools WebSocket path
/// (`/devtools/browser/<id>`), for the WebSocket handshake over the stream.
pub const DEVTOOLS_PATH: &str = "x-anastro-devtools-path";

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
    /// Maximum running machines, e.g. the macOS license limit.
    #[serde(default)]
    pub max_machines: Option<u32>,
    /// Capabilities explicitly configured on this worker.
    #[serde(default)]
    pub capabilities: Vec<String>,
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
    /// The node's hardware report (§2.4), when it changed since the last
    /// heartbeat of this session.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hardware: Option<serde_json::Value>,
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
    /// A benchmark asked of the node (§2.4), for its `machined`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub benchmark: Option<BenchmarkAsk>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct BenchmarkAsk {
    #[serde(with = "time::serde::rfc3339")]
    pub requested_at: time::OffsetDateTime,
    pub force: bool,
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
    /// Required worker capabilities; an empty list allows any compatible worker.
    #[serde(default)]
    pub capabilities: Vec<String>,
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
    /// A macOS VM cloned from the worker's configured Tart image.
    Macos,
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
    /// Its workspace mount's [`dwfsd::Mount::portability_lag_secs`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub portability_lag_secs: Option<u64>,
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
/// newline-delimited [`ExecEvent`]s, ending with [`ExecEvent::Exit`], or with
/// [`ExecEvent::Moved`] if the machine live-moved off the host meanwhile:
/// then `POST /v1/machines/{id}/exec/{session}/attach` with an
/// [`ExecAttach`] on its new host goes on from there (§9.6).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExecRequest {
    /// Run as `bash -lc <command>`.
    pub command: String,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    pub cwd: Option<String>,
    pub timeout_secs: Option<u64>,
    /// The guest agent's session for it, by which it's resumed; unique in
    /// the machine (a second exec with the same one is refused, so it never
    /// runs twice). `apid` sends the bash run's ID; the host agent makes one
    /// up without it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
}

/// `POST /v1/machines/{id}/exec/{session}/attach` on `anastro/host/1`: the
/// session's output from these offsets (bytes of each stream the guest
/// printed), then as [`ExecRequest`]'s response goes on. 410 if the guest
/// has no such session.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExecAttach {
    #[serde(default)]
    pub stdout: u64,
    #[serde(default)]
    pub stderr: u64,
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
    /// This many bytes of each stream were dropped before they were sent:
    /// more than the guest keeps came while no host read them (§9.6).
    Lost {
        stdout: u64,
        stderr: u64,
    },
    /// The last event from a host the machine live-moved off: the command
    /// runs on, and its output goes on from these offsets on the new host
    /// ([`ExecAttach`]). Everything before them was sent.
    Moved {
        stdout: u64,
        stderr: u64,
    },
}

/// `GET /v1/machines/{id}/terminal?rows=&cols=` on `anastro/host/1` upgrades
/// the connection to the terminal's raw bytes (`Upgrade:` [`TERMINAL_UPGRADE`],
/// answered with 101). With `&session=<id>` the terminal is a session the
/// guest keeps across a live move, and what it prints comes back in
/// [`terminal`] frames (the answer says so with [`terminal::FRAMES`]); with
/// `&offset=` too, it's that session again, from that offset.
/// `POST /v1/machines/{id}/signal` sends a signal to every process a running
/// exec started.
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

/// `PUT /v1/machines/{id}/files` on `anastro/host/1`: replace a file in the
/// running machine's workspace (`/workspace` in the guest) through its guest
/// agent, so the write takes the path a command's does and is in the next
/// checkpoint (§13.11). Answered by [`FileWritten`]; 412 if the file doesn't
/// hold what `expected_sha256` says.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WriteFile {
    /// Relative to the workspace, without `..`.
    pub path: String,
    /// Base64.
    pub content: String,
    /// The SHA-256 (hex) of what the writer read: the write is refused if
    /// the file holds anything else. The compared target must be a stable,
    /// non-sparse regular file no larger than 64 MiB and reached without
    /// symlinks. Without this field, the file is replaced unconditionally.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_sha256: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileWritten {
    /// The SHA-256 (hex) of what was written.
    pub sha256: String,
}

/// What a terminal opened with a session prints, from the host agent to
/// `apid` (§9.6): frames of a kind byte, a big-endian `u32` length and the
/// payload. [`DATA`](terminal::DATA) is the terminal's output;
/// [`MOVED`](terminal::MOVED) (an 8-byte big-endian offset) is the last frame
/// from a host the machine live-moved off: the offset in what the guest
/// printed to go on from on the new host. Keystrokes the other way stay raw.
pub mod terminal {
    /// The answer's header that says the output is framed.
    pub const FRAMES: &str = "anastro-terminal-frames";
    pub const DATA: u8 = 0;
    pub const MOVED: u8 = 1;
    /// Larger payloads are refused.
    pub const MAX: usize = 1 << 20;

    pub fn encode(kind: u8, payload: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(5 + payload.len());
        out.push(kind);
        out.extend_from_slice(&(payload.len() as u32).to_be_bytes());
        out.extend_from_slice(payload);
        out
    }

    pub fn moved(offset: u64) -> Vec<u8> {
        encode(MOVED, &offset.to_be_bytes())
    }

    #[derive(Debug, PartialEq, Eq)]
    pub enum Frame {
        Data(Vec<u8>),
        Moved(u64),
    }

    /// Frames out of a byte stream, however it's split.
    #[derive(Default)]
    pub struct Decoder {
        buf: Vec<u8>,
    }

    impl Decoder {
        pub fn push(&mut self, bytes: &[u8]) {
            self.buf.extend_from_slice(bytes);
        }

        /// The next whole frame; an error for one that can't be.
        pub fn next_frame(&mut self) -> Result<Option<Frame>, String> {
            if self.buf.len() < 5 {
                return Ok(None);
            }
            let len = u32::from_be_bytes(self.buf[1..5].try_into().expect("4 bytes")) as usize;
            if len > MAX {
                return Err(format!("a terminal frame of {len} bytes"));
            }
            if self.buf.len() < 5 + len {
                return Ok(None);
            }
            let kind = self.buf[0];
            let payload: Vec<u8> = self.buf.drain(..5 + len).skip(5).collect();
            match kind {
                DATA => Ok(Some(Frame::Data(payload))),
                MOVED => {
                    let offset: [u8; 8] = payload
                        .try_into()
                        .map_err(|_| "a moved frame without its offset".to_owned())?;
                    Ok(Some(Frame::Moved(u64::from_be_bytes(offset))))
                }
                other => Err(format!("a terminal frame of kind {other}")),
            }
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn frames_split_anywhere() {
            let mut bytes = encode(DATA, b"hello");
            bytes.extend(moved(1 << 40));
            for split in 0..bytes.len() {
                let mut d = Decoder::default();
                let mut got = Vec::new();
                for part in [&bytes[..split], &bytes[split..]] {
                    d.push(part);
                    while let Some(f) = d.next_frame().unwrap() {
                        got.push(f);
                    }
                }
                assert_eq!(
                    got,
                    [Frame::Data(b"hello".to_vec()), Frame::Moved(1 << 40)],
                    "split at {split}"
                );
            }
            let mut d = Decoder::default();
            d.push(&[7, 0, 0, 0, 0]);
            assert!(d.next_frame().is_err());
        }
    }
}

pub mod git;
