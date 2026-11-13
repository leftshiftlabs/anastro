//! The `dwfs/1` API between runners and the control plane (§13.10).
//!
//! Snapshot, pack and object (block or tree node) IDs are 64 lowercase hex
//! characters: BLAKE3 hashes (§13.3, §13.8).

use serde::{Deserialize, Serialize};
use time::OffsetDateTime;
use utoipa::ToSchema;
use uuid::Uuid;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum LeaseMode {
    /// Mount a branch read-write; one holder per branch, fenced by epoch.
    Rw,
    /// Mount a Portable snapshot read-only; any number of holders.
    Ro,
}

impl LeaseMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Rw => "rw",
            Self::Ro => "ro",
        }
    }
}

impl std::str::FromStr for LeaseMode {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, String> {
        match s {
            "rw" => Ok(Self::Rw),
            "ro" => Ok(Self::Ro),
            other => Err(format!("unknown lease mode {other:?}")),
        }
    }
}

/// `AcquireLease(branch | snapshot, mode)`. RW needs a branch; RO takes a
/// snapshot, or a branch for its head.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct AcquireLease {
    pub mode: LeaseMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<Uuid>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshot: Option<String>,
}

/// Read-only, lease-scoped object-store credentials for `o/<org>/` (§12.3).
/// For a `local` store (single-node clusters) `endpoint` is `file://<dir>`,
/// read directly on the node, with `prefix` under it and no keys.
/// [`crate::storage::TempCredentials`] is the same thing, which
/// `anastro_objstore::reader` opens.
#[derive(Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct TempCredentials {
    pub endpoint: String,
    #[serde(default = "default_region")]
    pub region: String,
    pub bucket: String,
    /// Every key the credentials reach starts with this (`<prefix>o/<org>/`).
    pub prefix: String,
    #[serde(default)]
    pub path_style: bool,
    pub access_key_id: String,
    pub secret_access_key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_token: Option<String>,
    #[serde(with = "time::serde::rfc3339")]
    pub expires_at: OffsetDateTime,
}

fn default_region() -> String {
    "auto".into()
}

impl std::fmt::Debug for TempCredentials {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TempCredentials")
            .field("endpoint", &self.endpoint)
            .field("bucket", &self.bucket)
            .field("prefix", &self.prefix)
            .field("access_key_id", &self.access_key_id)
            .field("expires_at", &self.expires_at)
            .finish_non_exhaustive()
    }
}

impl From<crate::storage::TempCredentials> for TempCredentials {
    fn from(c: crate::storage::TempCredentials) -> Self {
        use crate::storage::TempCredentials as S;
        match c {
            S::S3 {
                endpoint,
                region,
                bucket,
                prefix,
                path_style,
                access_key_id,
                secret_access_key,
                session_token,
                expires_at,
            } => Self {
                endpoint,
                region,
                bucket,
                prefix,
                path_style,
                access_key_id,
                secret_access_key,
                session_token,
                expires_at,
            },
            S::Local {
                path,
                prefix,
                expires_at,
            } => Self {
                endpoint: format!("file://{path}"),
                region: default_region(),
                bucket: String::new(),
                prefix,
                path_style: false,
                access_key_id: String::new(),
                secret_access_key: String::new(),
                session_token: None,
                expires_at,
            },
        }
    }
}

impl From<TempCredentials> for crate::storage::TempCredentials {
    fn from(c: TempCredentials) -> Self {
        match c.endpoint.strip_prefix("file://") {
            Some(path) => Self::Local {
                path: path.into(),
                prefix: c.prefix,
                expires_at: c.expires_at,
            },
            None => Self::S3 {
                endpoint: c.endpoint,
                region: c.region,
                bucket: c.bucket,
                prefix: c.prefix,
                path_style: c.path_style,
                access_key_id: c.access_key_id,
                secret_access_key: c.secret_access_key,
                session_token: c.session_token,
                expires_at: c.expires_at,
            },
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct Lease {
    pub id: Uuid,
    pub mode: LeaseMode,
    pub epoch: i64,
    pub org: Uuid,
    pub workspace: Uuid,
    pub lineage: Uuid,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<Uuid>,
    /// RO: the leased snapshot. RW: the branch head when the lease was granted
    /// (null for an empty branch).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshot: Option<String>,
    #[serde(with = "time::serde::rfc3339")]
    pub expires_at: OffsetDateTime,
    /// Signed with the cluster lease-signing key; `keyd` and peer runners
    /// verify it against `token_key` (§13.10, §13.8).
    pub token: String,
    /// The lease-signing public key, as an iroh endpoint ID.
    pub token_key: String,
    /// Null when the cluster has no credential issuer for the store.
    pub credentials: Option<TempCredentials>,
    /// Runners that recently sealed or mounted the snapshot (§13.8).
    pub providers: Vec<String>,
    pub renew_every_secs: u64,
    pub pause_after_secs: u64,
    /// The lineage's LMK as the key provider wrapped it (base64), for the
    /// runner to unwrap with `token` on `dwfs-key/1` (§13.13). On
    /// `AcquireLease`, once the provider has made it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wrapped_lmk: Option<String>,
    /// The org's OCK, wrapped: RW leases only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wrapped_ock: Option<String>,
}

/// `PresignPuts([pack_id])`, plus the snapshot objects the lease uploads.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct PresignPuts {
    #[serde(default)]
    pub packs: Vec<String>,
    #[serde(default)]
    pub snapshots: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct PresignedPut {
    /// The object key: `o/<org>/packs/<id>` or `o/<org>/snap/<id>`.
    pub key: String,
    /// `PUT` the object here with `headers`. It can't overwrite: an object
    /// already there answers 412, which means it's stored. For a `local`
    /// store it's `file://`, written on the same node only if absent.
    pub url: String,
    #[serde(default)]
    pub headers: std::collections::BTreeMap<String, String>,
    #[serde(with = "time::serde::rfc3339")]
    pub expires_at: OffsetDateTime,
}

/// `CreateBranch(from_snapshot)`: time travel and forks (§13.7).
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct CreateBranch {
    pub from_snapshot: String,
    /// Defaults to the snapshot's own workspace; must share its lineage.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace: Option<Uuid>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct Branch {
    pub id: Uuid,
    pub workspace: Uuid,
    pub lineage: Uuid,
    pub head: Option<String>,
    pub epoch: i64,
    pub forked_from: Option<String>,
}

/// Ties a thread's log entry to the snapshot a tool call produced (§14.5).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct CheckpointLink {
    pub thread: Uuid,
    pub entry: String,
    pub machine: Uuid,
}

/// `CommitSnapshot(branch, expected_parent, epoch, snapshot_id, manifest_key, checkpoint_link?)`.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct CommitSnapshot {
    pub lease: Uuid,
    /// Null for a branch's first snapshot.
    pub expected_parent: Option<String>,
    pub epoch: i64,
    pub snapshot: String,
    /// Where the snapshot object and its ref manifest are: `o/<org>/snap/<snapshot>`.
    pub manifest_key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub format_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checkpoint_link: Option<CheckpointLink>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum CommitOutcome {
    /// The head moved to the snapshot (or already had: a retry).
    Ok,
    /// The head isn't `expected_parent`. The snapshot is kept as Orphaned.
    Conflict,
    /// A newer lease holds the branch. The snapshot is kept as Orphaned.
    Fenced,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct CommitResult {
    pub outcome: CommitOutcome,
    /// The branch head after the call.
    pub head: Option<String>,
    /// The branch epoch after the call.
    pub epoch: i64,
}

/// `AdoptOrphan(snapshot_id, branch)`.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct AdoptOrphan {
    pub lease: Uuid,
    pub snapshot: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum AdoptOutcome {
    Ok,
    MissingPacks,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct AdoptResult {
    pub outcome: AdoptOutcome,
    /// Object IDs the snapshot references with no location, or whose pack is
    /// gone (at most 100). Run a reindex (§13.14) or upload them, then retry.
    pub missing_objects: Vec<String>,
    pub missing_packs: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct Location {
    /// Block or tree-node ID.
    pub id: String,
    pub pack: String,
    pub offset: u64,
    pub len: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct RegisterLocations {
    pub lease: Uuid,
    pub locations: Vec<Location>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct LookupLocations {
    pub lease: Uuid,
    pub ids: Vec<String>,
}

/// Only locations in live packs: an ID whose pack is tombstoned or
/// superseded is missing, so the runner uploads it again (§13.12).
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct Locations {
    pub locations: Vec<Location>,
}

/// A call made under a lease.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct WithLease {
    pub lease: Uuid,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum SnapshotState {
    Sealed,
    Portable,
    Orphaned,
}

/// A snapshot's public fields (§13.3): the rest of it is encrypted.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct Snapshot {
    pub id: String,
    pub parent: Option<String>,
    pub epoch: i64,
    pub state: SnapshotState,
    pub format_version: String,
    pub manifest_key: String,
    pub org: Uuid,
    pub workspace: Uuid,
    pub lineage: Uuid,
    pub branch: Option<Uuid>,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
    #[serde(default, with = "time::serde::rfc3339::option")]
    pub committed_at: Option<OffsetDateTime>,
    /// Uploaded: packs, ref manifest and snapshot object are in the store.
    pub portable: bool,
    pub providers: Vec<String>,
}

/// `PutRetainSet(workspace, publisher, seq, [snapshot_id])`.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct PutRetainSet {
    /// Must exceed the stored one.
    pub seq: i64,
    pub snapshots: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct Pin {
    pub lease: Uuid,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// As of the last GC pass (§13.12).
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct Usage {
    pub org: Uuid,
    pub workspace: Option<Uuid>,
    /// Logical size of the blocks and nodes live snapshots reach.
    pub referenced_bytes: i64,
    /// What deleting the workspace (or org) would free.
    pub exclusive_bytes: i64,
    /// Packs waiting out `delete_after`; counted per org only.
    pub tombstoned_bytes: i64,
    #[serde(with = "time::serde::rfc3339")]
    pub computed_at: OffsetDateTime,
}

/// DWFS GC and restore state (§13.12, §13.14), on the cluster API.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct FsStatus {
    /// Set while the catalog was restored and GC waits for a reindex.
    #[serde(default, with = "time::serde::rfc3339::option")]
    pub restore_target: Option<OffsetDateTime>,
    /// GC reindexes the store from here on its next pass, before collecting.
    #[serde(default, with = "time::serde::rfc3339::option")]
    pub reindex_since: Option<OffsetDateTime>,
    #[serde(default, with = "time::serde::rfc3339::option")]
    pub last_gc_at: Option<OffsetDateTime>,
    /// A pass asked for (`anastroctl cluster fs gc --now`) that hasn't started yet:
    /// the latest request, cleared by a pass that starts after it.
    #[serde(default, with = "time::serde::rfc3339::option")]
    pub gc_requested_at: Option<OffsetDateTime>,
    /// The last GC pass's report.
    #[schema(value_type = Option<Object>)]
    pub last_gc: Option<serde_json::Value>,
}

/// `anastroctl cluster fs reindex --since <T>`.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct Reindex {
    #[serde(with = "time::serde::rfc3339")]
    pub since: OffsetDateTime,
}

/// A person's snapshot retention pin. It requires no runner lease.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct UserPin {
    #[serde(default)]
    pub note: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct SnapshotPin {
    pub snapshot: String,
    pub note: Option<String>,
}

/// Deliberate confirmation of cryptographic org destruction.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct ShredOrg {
    /// Must be exactly `shred <org UUID>`.
    pub confirmation: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct MountSnapshot {
    pub snapshot: String,
}

/// A serving runner checks this lease online before returning ciphertext to a peer.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct PeerAuthorization {
    pub token: String,
    pub peer: String,
    pub org: Uuid,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct TransferLease {
    pub source_token: String,
    pub source_peer: String,
    pub snapshot: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct PeerRoutes {
    pub lease: Uuid,
    pub providers: Vec<String>,
}
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct PeerRoute {
    pub endpoint: String,
    pub ticket: String,
    pub lan: bool,
}

/// Taking the live branch stops its machine until the workstation unmounts.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct TakeoverMount {
    /// Must be exactly `take over <machine UUID>`.
    pub confirmation: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct WorkstationMount {
    pub org: Uuid,
    pub workspace: Uuid,
    pub branch: Uuid,
    /// The machine has stopped and its previous writer has released the lease.
    pub ready: bool,
}
