//! The host agent and the host's `dwfsd` (§13.2): HTTP/1.1 with JSON bodies
//! on the Unix socket [`SOCKET`]. `dwfsd` holds the leases and keys; the host
//! agent only says which machine's workspace to mount where, and when to
//! checkpoint it.

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::{CheckpointLink, Checkpointed, WorkspaceSpec};

pub const SOCKET: &str = "/run/anastro-dwfsd/dwfsd.sock";

/// `dwfsd` reaches the control plane through the host agent: runners
/// authenticate with the host agent's iroh key (§13.2), and the host agent
/// forwards each request on this root-only socket over its own endpoint.
/// `/dwfs/1/<path>` goes to `dwfs/1` (`apid`), `/dwfs-key/1/<path>` to
/// `dwfs-key/1` (`keyd`), on whichever control-plane node answers.
pub const UPSTREAM_SOCKET: &str = "/run/anastro-hostagent/upstream.sock";
pub const UPSTREAM_DWFS: &str = "/dwfs/1";
pub const UPSTREAM_KEY: &str = "/dwfs-key/1";

/// `PUT /v1/mounts/{machine}`: lease the branch RW (`AcquireLease`), mount
/// its head at `path` with FUSE, and answer once the mount is up. Idempotent:
/// an existing mount of the same branch is kept; one of another branch (a
/// restore) is checkpointed and unmounted first. Answered by [`Mount`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MountRequest {
    pub workspace: WorkspaceSpec,
    /// `<workspaces>/<machine>`, which `virtiofsd` shares into the guest.
    pub path: String,
    /// A live move's target: resume the branch's local state as the source
    /// left it, staged with [`LOCAL_STATE`] chunks, if all of it came.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub staged: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Mount {
    pub machine: Uuid,
    pub branch: Uuid,
    pub epoch: u64,
    /// The branch head as `dwfsd` last committed it; null for an empty
    /// branch.
    pub head: Option<String>,
    /// New each time the FUSE mount is made: a `virtiofsd` started on an
    /// older one shares a dead mount, and its machine has to restart.
    #[serde(default)]
    pub session: Uuid,
    /// The lease couldn't be renewed for `pause_after`, or was fenced: the
    /// mount is read-only (§13.7).
    #[serde(default)]
    pub paused: bool,
    #[serde(default)]
    pub fenced: bool,
    /// Handed over to another host in a live move ([`Handover`]): read-only,
    /// its lease released.
    #[serde(default)]
    pub handed_over: bool,
    /// How long the oldest snapshot sealed here that isn't Portable yet has
    /// waited, in seconds: how far back a forced move would resume (§13.7).
    /// None: everything is Portable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub portability_lag_secs: Option<u64>,
}

/// `POST /v1/mounts/{machine}/handover`: hand the workspace to another
/// host's `dwfsd`, for a live move (§9.6, §13.7). Without `release`, while
/// the machine runs: checkpoint, and answer once every snapshot is
/// Portable, keeping the lease. With it, in the move's pause: `syncfs`,
/// seal, commit, upload and mark Portable what's left, and release the
/// lease, so the target can take it; the mount stays, read-only, until it's
/// unmounted (no checkpoint then). Answered by [`HandedOver`].
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Handover {
    #[serde(default)]
    pub release: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HandedOver {
    /// The branch head the target mounts.
    pub head: Option<String>,
    /// How long it took.
    pub ms: u64,
}

/// `POST /v1/mounts/{machine}/local-state`: the next chunk of the
/// machine's local state (its journal and data files: the local layer and
/// what isn't sealed yet), for a live move's target, as bytes; empty when
/// there's no more for now. With `restart`, from the start, recording what
/// changes from then on; with `rest`, once handed over ([`Handover`]), what
/// changed since and then the end. The target passes each chunk, in order,
/// to its `dwfsd` as `PUT /v1/local-state/{branch}`, answered by
/// [`LocalStaged`].
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct LocalStateRequest {
    #[serde(default)]
    pub restart: bool,
    #[serde(default)]
    pub rest: bool,
}

pub const LOCAL_STATE: &str = "/v1/local-state";

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct LocalStaged {
    /// The end came: a mount with `staged` resumes it.
    pub complete: bool,
}

/// `POST /v1/mounts/{machine}/checkpoint`, after the guest's `syncfs`:
/// `syncfs` on the mount, seal, upload, `CommitSnapshot` with `link`.
/// Answered by [`Checkpointed`].
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CheckpointMount {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub link: Option<CheckpointLink>,
}

/// `DELETE /v1/mounts/{machine}?checkpoint=true|false`: unmount and release
/// the lease, checkpointing first unless told not to. Answered by
/// [`Checkpointed`] when it checkpointed, else 204.
pub type Unmounted = Option<Checkpointed>;

/// `GET /v1/mounts`: every mount, for the host agent to adopt after a
/// restart; `GET /v1/mounts/{machine}` is one [`Mount`], or 404.
pub type Mounts = Vec<Mount>;

/// `POST /v1/diff` (`Fs.Diff`, §13.11), passed on from `anastro/host/1`'s
/// `POST /v1/fs/diff`: the changes between two snapshots of a lineage,
/// read with the machine's mounted volume when it's mounted here and holds
/// both, else under read-only leases on them (which need a grant). Answered
/// by `anastro_api_types::machines::FsDiff`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiffRequest {
    pub from: String,
    pub to: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub machine: Option<Uuid>,
    /// With the unified diff of the text files.
    #[serde(default)]
    pub patch: bool,
    /// Lines that differ only in whitespace compare equal.
    #[serde(default)]
    pub ignore_whitespace: bool,
    /// Only the change at this path.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
}

/// `POST /v1/read`, from `anastro/host/1`'s `POST /v1/fs/read`: a file or
/// directory at a snapshot, the same way. Answered by
/// `anastro_api_types::machines::FsEntry`; with `grep`, by
/// `anastro_api_types::machines::FsGrep`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReadRequest {
    pub fs_id: String,
    #[serde(default)]
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub machine: Option<Uuid>,
    /// Bytes of a file to return.
    pub limit: u64,
    /// At a directory, what's under it matching this, instead of its entries.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub search: Option<String>,
    /// At a directory, the lines of the text files under it that match.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub grep: Option<Grep>,
}

/// A content search, as `GET /v1/machines/{id}/files/grep` takes it.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Grep {
    pub pattern: String,
    #[serde(default)]
    pub case_sensitive: bool,
    #[serde(default)]
    pub whole_word: bool,
    #[serde(default)]
    pub regex: bool,
}
