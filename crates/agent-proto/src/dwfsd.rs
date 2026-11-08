//! The host agent and the host's `dwfsd` (§13.2): HTTP/1.1 with JSON bodies
//! on the Unix socket [`SOCKET`]. `dwfsd` holds the leases and keys; the host
//! agent only says which machine's workspace to mount where, and when to
//! checkpoint it.

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::{CheckpointLink, Checkpointed, WorkspaceSpec};

pub const SOCKET: &str = "/run/anastro-dwfsd/dwfsd.sock";

/// `PUT /v1/mounts/{machine}`: lease the branch RW (`AcquireLease`), mount
/// its head at `path` with FUSE, and answer once the mount is up. Idempotent:
/// an existing mount of the same branch is kept. Answered by [`Mount`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MountRequest {
    pub workspace: WorkspaceSpec,
    /// `<workspaces>/<machine>`, which `virtiofsd` shares into the guest.
    pub path: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Mount {
    pub machine: Uuid,
    pub branch: Uuid,
    pub epoch: u64,
    /// The snapshot mounted (the branch head); null for an empty branch.
    pub head: Option<String>,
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
/// restart.
pub type Mounts = Vec<Mount>;
