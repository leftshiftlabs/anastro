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
    /// A macOS VM cloned from the worker's configured Tart image.
    Macos,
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
    #[serde(default)]
    pub capabilities: Vec<String>,
    /// Keep this machine after its creating thread is archived.
    #[serde(default)]
    pub retained: bool,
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
    /// Its address on the machines' network: its own, the same on any host
    /// (§9.6).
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
    /// Its workspace (§13.11); null when the cluster's filesystem is off and
    /// its files stay on its host.
    #[serde(default)]
    pub workspace: Option<Uuid>,
    /// The branch of the workspace it mounts: a restore makes a new one.
    #[serde(default)]
    pub branch: Option<Uuid>,
    /// Its head snapshot: what it resumes from (§14.2).
    #[serde(default)]
    pub head: Option<String>,
    /// A move under way (§13.7).
    #[serde(default)]
    pub moving: Option<MachineMove>,
    /// How its last move went.
    #[serde(default)]
    pub last_move: Option<LastMove>,
}

/// A move (§9.6, §13.7). A live one: the machine runs on `from` until a
/// host in its migration group has room for it, then keeps running while
/// its memory, disk and workspace move, paused only for the last of it. A
/// graceful one: it runs on `from` until a host has room for it, then
/// checkpoints there, hands its workspace over and boots on `to`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct MachineMove {
    /// The node it leaves.
    pub from: String,
    /// The node it goes to: the one asked for, or the one the scheduler
    /// found room on; null until then.
    pub to: Option<String>,
    /// Why it hasn't left yet.
    pub waiting: Option<String>,
    /// Live, rather than graceful.
    #[serde(default)]
    pub live: bool,
    /// A live attempt is under way.
    #[serde(default)]
    pub attempting: bool,
    /// Live attempts that failed.
    #[serde(default)]
    pub failures: u32,
    /// It may be stopped: a live move that fails falls back to a graceful
    /// one, and a drain with no room for it stops it.
    #[serde(default)]
    pub allow_stop: bool,
}

/// A machine's last move, once it's on the new host.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct LastMove {
    pub live: bool,
    /// The nodes it left and went to.
    pub from: Option<String>,
    pub to: Option<String>,
    /// How long a live move paused it, as its old host measured.
    pub pause_ms: Option<u64>,
    /// `[machines.drain] max_pause` then.
    pub max_pause_ms: Option<u64>,
    #[serde(with = "time::serde::rfc3339")]
    pub at: OffsetDateTime,
}

/// `POST /v1/machines/{id}/move` (`Machine.Move`, §13.11).
#[derive(Debug, Clone, Default, Serialize, Deserialize, ToSchema)]
pub struct MoveMachine {
    /// The host to move to, by node name or host ID. Default: whichever
    /// other host the scheduler finds room on.
    #[serde(default)]
    pub selector: Option<String>,
    /// Stop it and boot it on the new host from its workspace's head,
    /// rather than live-move it (§9.6): its processes restart.
    #[serde(default)]
    pub graceful: bool,
    /// If live moves fail, fall back to a graceful one.
    #[serde(default)]
    pub allow_stop: bool,
}

/// `POST /v1/hosts/{host}/drain`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, ToSchema)]
pub struct DrainHost {
    /// Move its machines gracefully rather than live.
    #[serde(default)]
    pub graceful: bool,
    /// A machine that can't live-move moves gracefully, and one with no room
    /// anywhere is stopped (§9.6). Without it the drain stops nothing.
    #[serde(default)]
    pub allow_stop: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct CreateMachine {
    /// Overrides the project's required worker capabilities, including with [].
    pub capabilities: Option<Vec<String>>,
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
    /// Start from this snapshot (`fs_id`) of a machine in a project you can
    /// see, in the same org; default: an empty workspace (§13.11).
    #[serde(default)]
    pub from: Option<String>,
}

/// `POST /v1/machines/{id}/checkpoint` (§13.11, §14.3).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct Checkpoint {
    /// The new head snapshot; the same as `fs_before` when nothing changed.
    pub fs_id: String,
    /// The head before it; null for the workspace's first snapshot.
    pub fs_before: Option<String>,
}

/// `POST /v1/machines/{id}/restore` (§14.8).
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct RestoreMachine {
    /// A snapshot in the machine's history.
    pub fs_id: String,
}

/// A snapshot in a machine's history (§14.8), newest first.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct MachineSnapshot {
    pub fs_id: String,
    pub parent: Option<String>,
    /// The branch it was committed on.
    pub branch: Option<Uuid>,
    /// `sealed` (only on the host that made it so far), `portable` (in the
    /// object store) or `orphaned`.
    pub state: String,
    /// It is the machine's head.
    pub head: bool,
    #[serde(with = "time::serde::rfc3339::option")]
    pub committed_at: Option<OffsetDateTime>,
}

/// Something the package firewall turned away for the machine
/// (`docs/package-firewall.md`), newest first.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct PackageRefusal {
    /// OSV's name for it: `npm`, `PyPI`, `crates.io`, `Go`, `RubyGems`,
    /// `Maven`.
    pub ecosystem: String,
    pub package: String,
    pub version: Option<String>,
    /// `refused` (a download, or the package's metadata, turned away) or
    /// `left_out` (a version left out of the package's metadata).
    pub action: String,
    /// `malware`, or `unchecked` (OSV couldn't be reached).
    pub reason: String,
    /// The malware's OSV IDs.
    pub ids: Vec<String>,
    #[serde(with = "time::serde::rfc3339")]
    pub at: OffsetDateTime,
}

#[derive(Debug, Clone, Serialize, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct HistoryQuery {
    /// Default 50, at most 500.
    pub limit: Option<i64>,
}

/// `GET /v1/machines/{id}/diff` (`Fs.Diff`, §13.11).
#[derive(Debug, Clone, Serialize, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct DiffQuery {
    /// A snapshot of the machine's workspace, or of another in its lineage
    /// (the one it was made from) that you can see.
    pub from: String,
    /// Default: the machine's head.
    pub to: Option<String>,
    /// Include `diff`, the unified diff of the text files (default true).
    pub patch: Option<bool>,
    /// Compare lines ignoring whitespace, as `git diff -w` (default
    /// false): a file whose lines differ only in whitespace has no hunks.
    pub ignore_whitespace: Option<bool>,
    /// Only the change at this path (relative to the workspace root), and
    /// only its part of `diff`: how a file past a truncated diff's cap is
    /// read.
    pub path: Option<String>,
}

/// What changed between two snapshots, computed on a worker host holding
/// the lineage's key (§13.11).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct FsDiff {
    pub from: String,
    pub to: String,
    /// By path; a deleted or new directory lists what was or is in it.
    pub changes: Vec<FsChange>,
    /// A unified diff of the text files that changed, and a line for every
    /// other change (binary, too large, renamed, mode, directories).
    #[serde(default)]
    pub diff: String,
    /// `diff` stopped at its size cap.
    #[serde(default)]
    pub truncated: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum FsChangeKind {
    Added,
    Deleted,
    /// Contents, mode or xattrs; or a new file under the same name.
    Modified,
    /// The same file under another name (`from`).
    Renamed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum FsKind {
    File,
    Dir,
    Symlink,
    Fifo,
    Socket,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct FsChange {
    /// Relative to the workspace root; non-UTF-8 bytes are replaced.
    pub path: String,
    /// Renamed: where it was.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<String>,
    pub change: FsChangeKind,
    pub kind: FsKind,
    /// Its contents (a file's data, a symlink's target) differ.
    pub content: bool,
    pub size_before: Option<u64>,
    pub size_after: Option<u64>,
    pub mode_before: Option<u32>,
    pub mode_after: Option<u32>,
}

/// `GET /v1/machines/{id}/files`: a file or directory at a snapshot, for
/// the file browser (§15.3).
#[derive(Debug, Clone, Serialize, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct FilesQuery {
    /// Default: the machine's head.
    pub fs_id: Option<String>,
    /// Relative to the workspace root; default the root.
    pub path: Option<String>,
    /// Bytes of a file to return: default 1 MiB, at most 16 MiB.
    pub limit: Option<u64>,
    /// At a directory, search it instead of listing it: `entries` are what
    /// is under it at any depth whose name contains this, ignoring case
    /// (its path below the directory, with a `/` in it), each named by that
    /// path; at most 200, and `truncated` if there were more.
    pub search: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct FsEntry {
    pub fs_id: String,
    pub path: String,
    pub kind: FsKind,
    pub size: u64,
    pub mode: u32,
    #[serde(with = "time::serde::rfc3339")]
    pub mtime: OffsetDateTime,
    /// A directory's entries, by name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entries: Option<Vec<FsDirEntry>>,
    /// A file's contents, or a symlink's target, base64.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content: Option<String>,
    /// `content` is the first `limit` bytes.
    #[serde(default)]
    pub truncated: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct FsDirEntry {
    pub name: String,
    pub kind: FsKind,
    pub size: u64,
}

/// `GET /v1/machines/{id}/files/grep`: the lines of the text files at a
/// snapshot that contain something (§15.3, T3 Code's project content search).
#[derive(Debug, Clone, Serialize, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct GrepQuery {
    /// What to find: 1 to 256 characters, taken as they are (whitespace too).
    pub q: String,
    /// Default: the machine's head.
    pub fs_id: Option<String>,
    /// Match case; default ignoring it.
    pub case_sensitive: Option<bool>,
    /// Only where it's a whole word.
    pub whole_word: Option<bool>,
    /// `q` is a regular expression (Rust's `regex` syntax).
    pub regex: Option<bool>,
}

/// What a content search found, by path (a directory's files before its
/// directories): at most 500 lines, of files
/// up to 1 MiB; `truncated` if it stopped there, or ran out of time.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct FsGrep {
    pub fs_id: String,
    pub matches: Vec<FsMatch>,
    #[serde(default)]
    pub truncated: bool,
}

/// A line that matched: its path from the workspace root, its number from
/// 1, its text (cut at 1000 characters), and where in it each match is, in
/// UTF-16 code units, as JavaScript counts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct FsMatch {
    pub path: String,
    pub line: u64,
    pub text: String,
    pub ranges: Vec<FsMatchRange>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct FsMatchRange {
    pub start: u32,
    pub end: u32,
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
    /// Only the machine whose workspace holds this snapshot.
    pub fs_id: Option<String>,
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
    /// Checkpoint the machine's workspace after the command (§14.5), and
    /// return `fs_before` and `fs_after`. Called by a thread with
    /// `X-Anastro-Thread-Entry`, the checkpoint links the entry.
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
    /// The command didn't end on its own: the caller went away (an
    /// interrupt-mode steer, §14.6), which sends SIGINT and then SIGKILL, or
    /// the host or its connection did first. It is never run again
    /// (§14.10).
    pub interrupted: bool,
    pub error: Option<String>,
    /// This is the recorded result of an earlier call with the same key.
    pub replayed: bool,
    /// The machine's head before and after the call's checkpoint (§14.5),
    /// interrupted or not; null without `commit` or a workspace.
    pub fs_before: Option<String>,
    pub fs_after: Option<String>,
    /// Why a committing call has no checkpoint.
    #[serde(default)]
    pub checkpoint_error: Option<String>,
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
    #[serde(default)]
    pub capabilities: Vec<String>,
    pub arch: String,
    pub cpus: u32,
    pub memory_bytes: u64,
    pub disk_bytes: u64,
    pub migration_group: String,
    pub hypervisor: String,
    pub environments: Vec<String>,
}

/// `POST /v1/hosts/{host}/drain` (§9.6): the host, cordoned, and how far
/// its machines have got off it. It's drained when both lists are empty.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct HostDrain {
    pub host: Host,
    /// Machines still on it, each moving off it.
    pub moving: Vec<Machine>,
    /// Machines that can't move (a live move that gave up among them), which
    /// hold the drain.
    pub unmovable: Vec<Unmovable>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct Unmovable {
    pub machine: Uuid,
    pub name: String,
    pub reason: String,
}

/// `POST /v1/hosts/rebalance`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, ToSchema)]
pub struct RebalanceHosts {
    /// A rollout asks, after its last node: with `[machines.drain]
    /// rebalance = false` nothing moves.
    #[serde(default)]
    pub after_rollout: bool,
}

/// A rebalance (§9.6): `schedd` live-moves machines, `parallel` at a time
/// per host, until no host's load is more than one machine's share above
/// its migration group's mean. It's done once `finished_at` is set.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct HostRebalance {
    pub id: Uuid,
    pub after_rollout: bool,
    #[serde(with = "time::serde::rfc3339")]
    pub requested_at: OffsetDateTime,
    #[serde(default, with = "time::serde::rfc3339::option")]
    pub finished_at: Option<OffsetDateTime>,
    /// Why it ended without moving anything, if it did.
    pub note: Option<String>,
    /// Moves `schedd` will ask for once their hosts have fewer than
    /// `parallel` under way, as it last planned them.
    pub planned: Vec<RebalanceMove>,
    /// Asked for, and on their way.
    pub moving: Vec<RebalanceMove>,
    pub moved: Vec<RebalanceMove>,
    /// Moves that didn't happen, each with why; the machine runs on where
    /// it was.
    pub skipped: Vec<RebalanceMove>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct RebalanceMove {
    pub machine: Uuid,
    pub name: String,
    /// Nodes.
    pub from: String,
    pub to: String,
    pub memory_bytes: u64,
    pub reason: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct Host {
    pub id: Uuid,
    pub node: String,
    pub endpoint_id: String,
    pub state: HostState,
    /// `anastroctl cluster host cordon`: no new machine lands on it.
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
    /// Its node's hardware, health and benchmark scores (§2.4).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hardware: Option<crate::hardware::HardwareSummary>,
    #[serde(with = "time::serde::rfc3339")]
    pub last_heartbeat: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339")]
    pub registered_at: OffsetDateTime,
}

/// `PUT /v1/machines/{id}/files?path=`: the file to replace in the running
/// machine's workspace.
#[derive(Debug, Clone, Serialize, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct SaveFileQuery {
    /// Relative to the workspace root, without `..`.
    pub path: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct SaveFile {
    /// The file's new contents, base64.
    pub content: String,
    /// The SHA-256 (hex) of the contents the edit started from: if the file
    /// holds anything else now (a command or terminal changed it), the save
    /// is refused with 409. Without it the file is replaced.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_sha256: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct SavedFile {
    pub path: String,
    /// The SHA-256 (hex) of what was written.
    pub sha256: String,
    /// The checkpoint that recorded the save: the machine's new head. Null
    /// if it failed (`checkpoint_error`); the save is then in the next one.
    pub fs_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checkpoint_error: Option<String>,
}

/// Removal never stops machines. Drain first; optionally detach stopped machines
/// whose files are durable in DWFS. The control-plane node stays enrolled.
#[derive(Debug, Default, Clone, serde::Serialize, serde::Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct RemoveHost {
    #[serde(default)]
    pub detach_stopped: bool,
}

/// Project defaults applied when a create omits its environment or capabilities.
#[derive(Debug, Clone, Default, Serialize, Deserialize, ToSchema)]
pub struct MachineDefaults {
    pub environment: Option<Environment>,
    pub capabilities: Option<Vec<String>>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct MachineRetention {
    pub retained: bool,
}
