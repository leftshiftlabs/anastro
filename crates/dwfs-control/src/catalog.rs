//! Catalog operations behind `dwfs/1` (§13.7, §13.9, §13.10): workspaces and
//! branches, leases and their epochs, the head CAS, locations, providers,
//! retain sets and pins.
//!
//! Every function takes a connection and opens its own transaction on it, so
//! a caller already in a transaction (a thread's tool call writing its
//! checkpoint link, §14.5) gets a savepoint inside its own.

use std::collections::{HashMap, HashSet};
use std::time::Duration;

use anastro_api_types::dwfs::{CheckpointLink, CommitOutcome, LeaseMode, SnapshotState};
use futures::future::BoxFuture;
use sqlx::{Connection, PgConnection};
use time::OffsetDateTime;
use uuid::Uuid;

use crate::ids::{ObjectId, PackId, SnapshotId, org_prefix};
use crate::store::ObjectStore;
use crate::token::LeaseClaims;

/// Bounds one `RegisterLocations` call before any store read or catalog write.
pub const MAX_REGISTER_LOCATIONS: usize = 5_000;
pub const MAX_REGISTER_PACKS: usize = 16;
pub const MAX_REGISTER_BYTES: u64 = 128 << 20;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("no such {0}")]
    NotFound(&'static str),
    #[error("{0}")]
    Invalid(String),
    #[error("{0}")]
    Forbidden(String),
    #[error("{0}")]
    Conflict(String),
    #[error("another runner holds the branch's lease until {until}")]
    LeaseHeld { until: OffsetDateTime },
    #[error("fenced: a newer lease holds the branch")]
    Fenced,
    #[error("{0}")]
    Unavailable(String),
    #[error(transparent)]
    Db(#[from] sqlx::Error),
    #[error("object store: {0:#}")]
    Store(anyhow::Error),
}

pub type Result<T, E = Error> = std::result::Result<T, E>;

fn invalid(e: impl std::fmt::Display) -> Error {
    Error::Invalid(e.to_string())
}

/// `[filesystem.leases]` (§4.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LeaseTiming {
    pub ttl: Duration,
    pub renew_every: Duration,
    pub pause_after: Duration,
}

impl Default for LeaseTiming {
    fn default() -> Self {
        Self {
            ttl: Duration::from_secs(60),
            renew_every: Duration::from_secs(15),
            pause_after: Duration::from_secs(30),
        }
    }
}

impl LeaseTiming {
    pub fn from_config(leases: &anastro_config::Leases) -> anyhow::Result<Self> {
        let d = |name: &str, v: &str| {
            humantime::parse_duration(v)
                .map_err(|e| anyhow::anyhow!("filesystem.leases.{name}: {e}"))
        };
        Ok(Self {
            ttl: d("ttl", &leases.ttl)?,
            renew_every: d("renew_every", &leases.renew_every)?,
            pause_after: d("pause_after", &leases.pause_after)?,
        })
    }
}

/// Writes a thread's checkpoint link in the head CAS's transaction (§14.5).
/// The `threads` schema owns the table; `apid` registers the writer.
pub trait LinkWriter: Send + Sync {
    fn write<'a>(
        &'a self,
        conn: &'a mut PgConnection,
        snapshot: &'a SnapshotId,
        link: &'a CheckpointLink,
    ) -> BoxFuture<'a, Result<(), sqlx::Error>>;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewWorkspace {
    pub workspace: Uuid,
    pub lineage: Uuid,
    pub branch: Uuid,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Branch {
    pub id: Uuid,
    pub workspace: Uuid,
    pub lineage: Uuid,
    pub org: Uuid,
    pub head: Option<SnapshotId>,
    pub epoch: i64,
    pub forked_from: Option<SnapshotId>,
    pub retired: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Lease {
    pub id: Uuid,
    pub org: Uuid,
    pub workspace: Uuid,
    pub lineage: Uuid,
    pub branch: Option<Uuid>,
    /// RO: the leased snapshot. RW: the head when granted.
    pub snapshot: Option<SnapshotId>,
    pub mode: LeaseMode,
    pub epoch: i64,
    pub runner: String,
    pub expires_at: OffsetDateTime,
    pub released: bool,
    /// The RO grant generation that created this lease. RW leases use zero.
    pub grant_generation: i64,
}

impl Lease {
    pub fn claims(&self, now: OffsetDateTime) -> LeaseClaims {
        LeaseClaims {
            lease: self.id,
            org: self.org,
            workspace: self.workspace,
            lineage: self.lineage,
            branch: self.branch,
            snapshot: if self.mode == LeaseMode::Ro {
                self.snapshot.clone()
            } else {
                None
            },
            mode: self.mode,
            epoch: self.epoch,
            grant_generation: self.grant_generation,
            runner: self.runner.clone(),
            iat: now.unix_timestamp(),
            exp: self.expires_at.unix_timestamp(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Snapshot {
    pub id: SnapshotId,
    pub parent: Option<SnapshotId>,
    pub epoch: i64,
    pub state: SnapshotState,
    pub format_version: String,
    pub manifest_key: String,
    pub org: Uuid,
    pub workspace: Uuid,
    pub lineage: Uuid,
    pub branch: Option<Uuid>,
    pub created_at: OffsetDateTime,
    pub committed_at: Option<OffsetDateTime>,
    pub portable: bool,
    pub verification: Option<SnapshotVerification>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SnapshotVerification {
    pub object_size: i64,
    pub object_digest: String,
    pub manifest_digest: String,
    pub body_digest: String,
}

#[derive(sqlx::FromRow)]
struct ExistingSnapshotRow {
    org_id: Uuid,
    lineage_id: Uuid,
    workspace_id: Uuid,
    branch_id: Option<Uuid>,
    committed: bool,
    parent: Option<String>,
    epoch: i64,
    format_version: String,
    manifest_key: String,
    verified_object_size: Option<i64>,
    verified_object_digest: Option<String>,
    verified_manifest_digest: Option<String>,
    verified_body_digest: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    Branch(Uuid),
    Snapshot(SnapshotId),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Commit {
    pub lease: Uuid,
    pub expected_parent: Option<SnapshotId>,
    pub epoch: i64,
    pub snapshot: SnapshotId,
    pub manifest_key: String,
    pub format_version: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommitResult {
    pub outcome: CommitOutcome,
    pub head: Option<SnapshotId>,
    pub epoch: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Location {
    pub id: ObjectId,
    pub pack: PackId,
    pub offset: u64,
    pub len: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Usage {
    pub org: Uuid,
    pub workspace: Option<Uuid>,
    pub referenced_bytes: i64,
    pub exclusive_bytes: i64,
    pub tombstoned_bytes: i64,
    pub computed_at: OffsetDateTime,
}

pub(crate) fn mode(s: &str) -> LeaseMode {
    s.parse().unwrap_or(LeaseMode::Ro)
}

pub(crate) fn state(s: &str) -> SnapshotState {
    match s {
        "portable" => SnapshotState::Portable,
        "orphaned" => SnapshotState::Orphaned,
        _ => SnapshotState::Sealed,
    }
}

fn snapshot_id(s: String) -> SnapshotId {
    s.try_into().expect("the catalog holds valid snapshot IDs")
}

fn pg_interval(d: Duration) -> f64 {
    d.as_secs_f64()
}

/// Make sure the org has DWFS state (§13.9).
pub async fn ensure_org(conn: &mut PgConnection, org: Uuid) -> Result<()> {
    sqlx::query("insert into dwfs.orgs (org_id) values ($1) on conflict do nothing")
        .bind(org)
        .execute(conn)
        .await?;
    Ok(())
}

/// A new, empty workspace on a new lineage, with one branch
/// (`Machine.Create` without an `fs_id`, §13.11).
pub async fn create_workspace(
    conn: &mut PgConnection,
    org: Uuid,
    name: &str,
) -> Result<NewWorkspace> {
    let mut tx = conn.begin().await?;
    ensure_org(&mut tx, org).await?;
    let lineage = Uuid::now_v7();
    sqlx::query("insert into dwfs.lineages (id, org_id) values ($1, $2)")
        .bind(lineage)
        .bind(org)
        .execute(&mut *tx)
        .await?;
    let out = insert_workspace(&mut tx, org, lineage, name, None).await?;
    tx.commit().await?;
    Ok(out)
}

/// A new workspace forked from a snapshot, in its lineage, so it shares the
/// snapshot's tree and key (`Machine.Create({fs_id})`, §13.11).
pub async fn fork_workspace(
    conn: &mut PgConnection,
    from: &SnapshotId,
    name: &str,
) -> Result<NewWorkspace> {
    let mut tx = conn.begin().await?;
    let snap = get_snapshot(&mut tx, from).await?;
    let out = insert_workspace(&mut tx, snap.org, snap.lineage, name, Some(from)).await?;
    tx.commit().await?;
    Ok(out)
}

async fn insert_workspace(
    conn: &mut PgConnection,
    org: Uuid,
    lineage: Uuid,
    name: &str,
    head: Option<&SnapshotId>,
) -> Result<NewWorkspace> {
    let workspace = Uuid::now_v7();
    let branch = Uuid::now_v7();
    sqlx::query(
        "insert into dwfs.workspaces (id, org_id, lineage_id, name) values ($1, $2, $3, $4)",
    )
    .bind(workspace)
    .bind(org)
    .bind(lineage)
    .bind(name)
    .execute(&mut *conn)
    .await?;
    sqlx::query(
        "insert into dwfs.branches (id, workspace_id, head, forked_from) values ($1, $2, $3, $3)",
    )
    .bind(branch)
    .bind(workspace)
    .bind(head.map(SnapshotId::as_str))
    .execute(&mut *conn)
    .await?;
    if let Some(head) = head {
        retained(conn, head).await?;
    }
    Ok(NewWorkspace {
        workspace,
        lineage,
        branch,
    })
}

/// `CreateBranch(from_snapshot)`: a new branch whose head is the snapshot
/// (time travel, rollback, fork; §13.7). It starts at epoch 0: the first RW
/// lease makes it 1.
pub async fn create_branch(
    conn: &mut PgConnection,
    from: &SnapshotId,
    workspace: Option<Uuid>,
) -> Result<Branch> {
    let mut tx = conn.begin().await?;
    let snap = get_snapshot(&mut tx, from).await?;
    let workspace = workspace.unwrap_or(snap.workspace);
    let lineage: Option<(Uuid,)> =
        sqlx::query_as("select lineage_id from dwfs.workspaces where id = $1")
            .bind(workspace)
            .fetch_optional(&mut *tx)
            .await?;
    match lineage {
        None => return Err(Error::NotFound("workspace")),
        Some((l,)) if l != snap.lineage => {
            return Err(Error::Invalid(
                "the snapshot belongs to another lineage than the workspace".into(),
            ));
        }
        Some(_) => {}
    }
    let id = Uuid::now_v7();
    sqlx::query(
        "insert into dwfs.branches (id, workspace_id, head, forked_from) values ($1, $2, $3, $3)",
    )
    .bind(id)
    .bind(workspace)
    .bind(from.as_str())
    .execute(&mut *tx)
    .await?;
    retained(&mut tx, from).await?;
    tx.commit().await?;
    Ok(Branch {
        id,
        workspace,
        lineage: snap.lineage,
        org: snap.org,
        head: Some(from.clone()),
        epoch: 0,
        forked_from: Some(from.clone()),
        retired: false,
    })
}

/// Which snapshots may become retention roots (pins, branches, RO leases):
/// those GC found live at the org's last mark, or newer than it. Any other
/// may reach packs GC has already collected (a history entry that aged out,
/// an ancestor kept only for its manifest), so it stays out. Only
/// `AdoptOrphan` brings one back, after checking every pack under the packs'
/// row locks.
pub(crate) const RETAINED: &str = "s.unreferenced_at is null and (o.marked_at is null \
     or coalesce(s.live_at >= o.marked_at, false) or coalesce(s.committed_at, s.created_at) > o.marked_at)";

async fn retained(conn: &mut PgConnection, id: &SnapshotId) -> Result<()> {
    let (retained,): (bool,) = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "select {RETAINED} from dwfs.snapshots s join dwfs.orgs o on o.org_id = s.org_id where s.id = $1"
    )))
    .bind(id.as_str())
    .fetch_optional(conn)
    .await?
    .ok_or(Error::NotFound("snapshot"))?;
    if !retained {
        return Err(Error::Conflict(format!(
            "snapshot {id} is no longer retained; GC is collecting it"
        )));
    }
    Ok(())
}

type BranchRow = (Uuid, Uuid, Uuid, Option<String>, i64, Option<String>, bool);

pub async fn get_branch(conn: &mut PgConnection, id: Uuid) -> Result<Branch> {
    let row: Option<BranchRow> = sqlx::query_as(
        "select b.workspace_id, w.lineage_id, w.org_id, b.head, b.epoch, b.forked_from, \
             b.retired_at is not null from dwfs.branches b \
             join dwfs.workspaces w on w.id = b.workspace_id where b.id = $1",
    )
    .bind(id)
    .fetch_optional(conn)
    .await?;
    let (workspace, lineage, org, head, epoch, forked_from, retired) =
        row.ok_or(Error::NotFound("branch"))?;
    Ok(Branch {
        id,
        workspace,
        lineage,
        org,
        head: head.map(snapshot_id),
        epoch,
        forked_from: forked_from.map(snapshot_id),
        retired,
    })
}

/// Stop treating the branch's head and history as retention roots: its
/// machine was destroyed (§13.11). Fences any writer.
pub async fn retire_branch(conn: &mut PgConnection, branch: Uuid) -> Result<bool> {
    let mut tx = conn.begin().await?;
    let done = sqlx::query(
        "update dwfs.branches set retired_at = now(), updated_at = now() \
         where id = $1 and retired_at is null",
    )
    .bind(branch)
    .execute(&mut *tx)
    .await?
    .rows_affected()
        == 1;
    if done {
        fence(&mut tx, branch).await?;
    }
    tx.commit().await?;
    Ok(done)
}

/// Fence the branch's writer: bump its epoch and expire its leases, so its
/// next CAS fails (a host that is `Lost`, §13.7). Returns the new epoch.
pub async fn fence_branch(conn: &mut PgConnection, branch: Uuid) -> Result<i64> {
    let mut tx = conn.begin().await?;
    let epoch = fence(&mut tx, branch).await?;
    tx.commit().await?;
    Ok(epoch)
}

async fn fence(conn: &mut PgConnection, branch: Uuid) -> Result<i64> {
    let (epoch,): (i64,) = sqlx::query_as(
        "update dwfs.branches set epoch = epoch + 1, updated_at = now() where id = $1 returning epoch",
    )
    .bind(branch)
    .fetch_optional(&mut *conn)
    .await?
    .ok_or(Error::NotFound("branch"))?;
    sqlx::query(
        "update dwfs.leases set expires_at = least(expires_at, now()) \
         where branch_id = $1 and released_at is null",
    )
    .bind(branch)
    .execute(&mut *conn)
    .await?;
    Ok(epoch)
}

/// Let `runner` lease the workspace's branches (RW) or snapshots (RO). The
/// scheduler grants the host it places a machine on.
pub async fn grant(
    conn: &mut PgConnection,
    workspace: Uuid,
    runner: &str,
    mode: LeaseMode,
    expires_at: Option<OffsetDateTime>,
) -> Result<()> {
    sqlx::query(
        "insert into dwfs.grants (workspace_id, runner, mode, expires_at) values ($1, $2, $3, $4) \
         on conflict (workspace_id, runner) do update \
         set mode = excluded.mode, expires_at = excluded.expires_at, revoked_at = null, \
             generation = case when dwfs.grants.revoked_at is not null \
                                    or dwfs.grants.expires_at <= now() \
                               then dwfs.grants.generation + 1 else dwfs.grants.generation end",
    )
    .bind(workspace)
    .bind(runner)
    .bind(mode.as_str())
    .bind(expires_at)
    .execute(conn)
    .await?;
    Ok(())
}

/// Let `runner` take RO leases on the workspace's snapshots until
/// `expires_at`, for reading them (`Fs.Diff`, §13.11). An RW grant it holds
/// already allows that and stays as it is; an RO one lasts the longer of
/// the two.
pub async fn grant_ro(
    conn: &mut PgConnection,
    workspace: Uuid,
    runner: &str,
    expires_at: OffsetDateTime,
) -> Result<()> {
    sqlx::query(
        "insert into dwfs.grants (workspace_id, runner, mode, expires_at) values ($1, $2, 'ro', $3) \
         on conflict (workspace_id, runner) do update \
         set mode = case when dwfs.grants.revoked_at is null and dwfs.grants.mode = 'rw' \
                                   and (dwfs.grants.expires_at is null or dwfs.grants.expires_at > now()) \
                              then 'rw' else 'ro' end, \
             expires_at = case when dwfs.grants.revoked_at is null and dwfs.grants.mode = 'rw' \
                                        and (dwfs.grants.expires_at is null or dwfs.grants.expires_at > now()) \
                                   then dwfs.grants.expires_at \
                                   when dwfs.grants.revoked_at is null and dwfs.grants.expires_at > now() \
                                   then greatest(dwfs.grants.expires_at, excluded.expires_at) \
                                   else excluded.expires_at end, \
             revoked_at = null, \
             generation = case when dwfs.grants.revoked_at is not null \
                                    or dwfs.grants.expires_at <= now() \
                               then dwfs.grants.generation + 1 else dwfs.grants.generation end",
    )
    .bind(workspace)
    .bind(runner)
    .bind(expires_at)
    .execute(conn)
    .await?;
    Ok(())
}

pub async fn revoke_grant(conn: &mut PgConnection, workspace: Uuid, runner: &str) -> Result<bool> {
    let mut tx = conn.begin().await?;
    let revoked: Option<(i64,)> = sqlx::query_as(
        "update dwfs.grants set revoked_at = now(), generation = generation + 1 \
         where workspace_id = $1 and runner = $2 and revoked_at is null returning generation",
    )
    .bind(workspace)
    .bind(runner)
    .fetch_optional(&mut *tx)
    .await?;
    if revoked.is_some() {
        sqlx::query(
            "update dwfs.leases set expires_at = least(expires_at, now()), \
                                      released_at = coalesce(released_at, now()) \
             where workspace_id = $1 and runner = $2 and mode = 'ro' and released_at is null",
        )
        .bind(workspace)
        .bind(runner)
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    Ok(revoked.is_some())
}

#[derive(Debug, Clone, Copy)]
struct Grant {
    mode: LeaseMode,
    generation: i64,
    expires_at: Option<OffsetDateTime>,
}

async fn active_grant(
    conn: &mut PgConnection,
    workspace: Uuid,
    runner: &str,
    lock: bool,
) -> Result<Option<Grant>> {
    let row: Option<(String, i64, Option<OffsetDateTime>)> = if lock {
        sqlx::query_as(
            "select mode, generation, expires_at from dwfs.grants \
             where workspace_id = $1 and runner = $2 and revoked_at is null \
               and (expires_at is null or expires_at > now()) for share",
        )
        .bind(workspace)
        .bind(runner)
        .fetch_optional(conn)
        .await?
    } else {
        sqlx::query_as(
            "select mode, generation, expires_at from dwfs.grants \
             where workspace_id = $1 and runner = $2 and revoked_at is null \
               and (expires_at is null or expires_at > now())",
        )
        .bind(workspace)
        .bind(runner)
        .fetch_optional(conn)
        .await?
    };
    Ok(row.map(|(m, generation, expires_at)| Grant {
        mode: mode(&m),
        generation,
        expires_at,
    }))
}

fn validate_grant(grant: Option<Grant>, want: LeaseMode) -> Result<Grant> {
    match grant {
        Some(g) if g.mode == LeaseMode::Rw || g.mode == want => Ok(g),
        _ => Err(Error::Forbidden(format!(
            "this runner may not take {} leases on the workspace",
            want.as_str()
        ))),
    }
}

/// Whether `runner` may take `want` leases on the workspace (an RW grant
/// allows RO too).
pub async fn check_grant(
    conn: &mut PgConnection,
    workspace: Uuid,
    runner: &str,
    want: LeaseMode,
) -> Result<()> {
    validate_grant(active_grant(conn, workspace, runner, false).await?, want).map(|_| ())
}

/// Whether `runner` may read the lineage's metadata: it holds a grant on one
/// of its workspaces or an unreleased lease in it.
pub async fn may_read(conn: &mut PgConnection, runner: &str, lineage: Uuid) -> Result<bool> {
    let (ok,): (bool,) = sqlx::query_as(
        "select exists (select from dwfs.grants g join dwfs.workspaces w on w.id = g.workspace_id \
                         where w.lineage_id = $1 and g.runner = $2 \
                           and g.revoked_at is null \
                           and (g.expires_at is null or g.expires_at > now())) \
             or exists (select from dwfs.leases l join dwfs.branches b on b.id = l.branch_id \
                        where l.lineage_id = $1 and l.runner = $2 and l.mode = 'rw' \
                          and l.released_at is null and l.expires_at > now() and b.epoch = l.epoch)",
    )
    .bind(lineage)
    .bind(runner)
    .fetch_one(conn)
    .await?;
    Ok(ok)
}

macro_rules! lease_columns {
    () => {
        " id, org_id, workspace_id, lineage_id, branch_id, snapshot_id, mode, epoch, runner, \
         expires_at, released_at is not null, grant_generation "
    };
}

type LeaseRow = (
    Uuid,
    Uuid,
    Uuid,
    Uuid,
    Option<Uuid>,
    Option<String>,
    String,
    i64,
    String,
    OffsetDateTime,
    bool,
    i64,
);

fn lease(row: LeaseRow) -> Lease {
    let (
        id,
        org,
        workspace,
        lineage,
        branch,
        snapshot,
        m,
        epoch,
        runner,
        expires_at,
        released,
        grant_generation,
    ) = row;
    Lease {
        id,
        org,
        workspace,
        lineage,
        branch,
        snapshot: snapshot.map(snapshot_id),
        mode: mode(&m),
        epoch,
        runner,
        expires_at,
        released,
        grant_generation,
    }
}

/// `AcquireLease(branch | snapshot, mode)` for `runner` (§13.7).
///
/// RW bumps the branch's epoch under the branch's row lock, so no two RW
/// leases share an epoch, and fences whoever held it before. It fails while
/// another runner's lease is unexpired. A writer that let its lease expire
/// without releasing it (a lost host) loses its head too, if that isn't
/// Portable: the new writer starts at the last Portable snapshot, and the
/// rest become Orphaned (a forced move).
pub async fn acquire_lease(
    conn: &mut PgConnection,
    runner: &str,
    target: &Target,
    want: LeaseMode,
    timing: LeaseTiming,
) -> Result<Lease> {
    match (want, target) {
        (LeaseMode::Rw, Target::Branch(b)) => acquire_rw(conn, runner, *b, timing).await,
        (LeaseMode::Rw, Target::Snapshot(_)) => Err(Error::Invalid(
            "an RW lease is on a branch: create one from the snapshot first".into(),
        )),
        (LeaseMode::Ro, Target::Snapshot(s)) => acquire_ro(conn, runner, s, timing, false).await,
        (LeaseMode::Ro, Target::Branch(b)) => {
            let head = get_branch(conn, *b)
                .await?
                .head
                .ok_or_else(|| Error::Conflict("the branch has no snapshot yet".into()))?;
            acquire_ro(conn, runner, &head, timing, false).await
        }
    }
}

async fn acquire_rw(
    conn: &mut PgConnection,
    runner: &str,
    branch: Uuid,
    timing: LeaseTiming,
) -> Result<Lease> {
    let mut tx = conn.begin().await?;
    let row: Option<(Uuid, Uuid, Uuid, Option<String>, i64, bool)> = sqlx::query_as(
        "select b.workspace_id, w.org_id, w.lineage_id, b.head, b.epoch, b.retired_at is not null \
         from dwfs.branches b join dwfs.workspaces w on w.id = b.workspace_id \
         where b.id = $1 for update of b",
    )
    .bind(branch)
    .fetch_optional(&mut *tx)
    .await?;
    let (workspace, org, lineage, mut head, epoch, retired) =
        row.ok_or(Error::NotFound("branch"))?;
    if retired {
        return Err(Error::Conflict("the branch is retired".into()));
    }
    let workstation = crate::workstation::acquire(&mut tx, branch, runner).await?;
    if workstation.is_none() {
        validate_grant(
            active_grant(&mut tx, workspace, runner, true).await?,
            LeaseMode::Rw,
        )?;
    }

    let last: Option<(String, OffsetDateTime, bool)> = sqlx::query_as(
        "select runner, expires_at, released_at is not null from dwfs.leases \
         where branch_id = $1 and mode = 'rw' order by epoch desc limit 1",
    )
    .bind(branch)
    .fetch_optional(&mut *tx)
    .await?;
    let now = OffsetDateTime::now_utc();
    if let Some((holder, until, released)) = &last {
        if !released && *until > now && holder != runner {
            return Err(Error::LeaseHeld { until: *until });
        }
        if !released && *until <= now && holder != runner {
            head = rewind_to_portable(&mut tx, head).await?;
        }
    }

    let epoch = epoch + 1;
    sqlx::query("update dwfs.branches set epoch = $2, head = $3, updated_at = now() where id = $1")
        .bind(branch)
        .bind(epoch)
        .bind(&head)
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "update dwfs.leases set released_at = now() \
         where branch_id = $1 and mode = 'rw' and released_at is null",
    )
    .bind(branch)
    .execute(&mut *tx)
    .await?;
    let id = Uuid::new_v4();
    let row: LeaseRow = sqlx::query_as(concat!(
        "insert into dwfs.leases (id, org_id, workspace_id, lineage_id, branch_id, snapshot_id, mode, epoch, runner, expires_at, workstation_mount_id) \
         values ($1, $2, $3, $4, $5, $6, 'rw', $7, $8, least(now() + make_interval(secs => $9), coalesce($10, 'infinity'::timestamptz)), $11) returning",
        lease_columns!()
    ))
    .bind(id)
    .bind(org)
    .bind(workspace)
    .bind(lineage)
    .bind(branch)
    .bind(&head)
    .bind(epoch)
    .bind(runner)
    .bind(pg_interval(timing.ttl))
    .bind(workstation.map(|(_, until)| until))
    .bind(workstation.map(|(id, _)| id))
    .fetch_one(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(lease(row))
}

/// The nearest Portable snapshot at or above `head`; the ones skipped become
/// Orphaned.
async fn rewind_to_portable(
    conn: &mut PgConnection,
    mut head: Option<String>,
) -> Result<Option<String>> {
    while let Some(id) = head.clone() {
        let (parent, portable): (Option<String>, bool) = sqlx::query_as(
            "select parent, portable_at is not null from dwfs.snapshots where id = $1",
        )
        .bind(&id)
        .fetch_one(&mut *conn)
        .await?;
        if portable {
            break;
        }
        tracing::warn!(
            snapshot = id,
            "forced move: orphaning a snapshot that never became portable"
        );
        sqlx::query(
            "update dwfs.snapshots set state = 'orphaned', orphaned_at = coalesce(orphaned_at, now()) \
             where id = $1",
        )
        .bind(&id)
        .execute(&mut *conn)
        .await?;
        head = parent;
    }
    Ok(head)
}

pub async fn acquire_transfer_reader(
    conn: &mut PgConnection,
    runner: &str,
    source: &Lease,
    snapshot: &SnapshotId,
    timing: LeaseTiming,
) -> Result<Lease> {
    let mut tx = conn.begin().await?;
    let authorized: bool = sqlx::query_scalar("select exists(select from machines.machines m join machines.hosts target on target.id=m.move_to join dwfs.branches b on b.id=m.branch_id where b.id=$1 and b.head=$2 and b.epoch=$3 and target.endpoint_id=$4 and m.workspace_id=$5)")
        .bind(source.branch).bind(snapshot.as_str()).bind(source.epoch).bind(runner).bind(source.workspace).fetch_one(&mut *tx).await?;
    if source.mode != LeaseMode::Rw || !authorized {
        return Err(Error::Forbidden("not the scheduled handoff target".into()));
    }
    check_grant(&mut tx, source.workspace, runner, LeaseMode::Rw).await?;
    check_grant(&mut tx, source.workspace, &source.runner, LeaseMode::Rw).await?;
    let reader = acquire_ro(&mut tx, runner, snapshot, timing, true).await?;
    tx.commit().await?;
    Ok(reader)
}

async fn acquire_ro(
    conn: &mut PgConnection,
    runner: &str,
    snapshot: &SnapshotId,
    timing: LeaseTiming,
    transfer: bool,
) -> Result<Lease> {
    let mut tx = conn.begin().await?;
    let snap = get_snapshot(&mut tx, snapshot).await?;
    if !snap.portable && !transfer {
        return Err(Error::Conflict(
            "read-only leases are on Portable snapshots; this one isn't yet".into(),
        ));
    }
    let grant = validate_grant(
        active_grant(&mut tx, snap.workspace, runner, true).await?,
        LeaseMode::Ro,
    )?;
    retained(&mut tx, snapshot).await?;
    let row: LeaseRow = sqlx::query_as(concat!(
        "insert into dwfs.leases (id, org_id, workspace_id, lineage_id, snapshot_id, mode, epoch, runner, expires_at, grant_generation) \
         values ($1, $2, $3, $4, $5, 'ro', $6, $7, \
                 least(now() + make_interval(secs => $8), coalesce($9, 'infinity'::timestamptz)), $10) returning",
        lease_columns!()
    ))
    .bind(Uuid::new_v4())
    .bind(snap.org)
    .bind(snap.workspace)
    .bind(snap.lineage)
    .bind(snapshot.as_str())
    .bind(snap.epoch)
    .bind(runner)
    .bind(pg_interval(timing.ttl))
    .bind(grant.expires_at)
    .bind(grant.generation)
    .fetch_one(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(lease(row))
}

/// `(LMK, OCK)`, as the key provider wrapped them.
pub type WrappedKeys = (Option<Vec<u8>>, Option<Vec<u8>>);

/// The lineage's wrapped LMK and its org's wrapped OCK, as the key provider
/// made them (§13.13); none until it has.
pub async fn wrapped_keys(conn: &mut PgConnection, lineage: Uuid) -> Result<WrappedKeys> {
    let row: Option<WrappedKeys> = sqlx::query_as(
        "select l.wrapped_lmk, o.wrapped_ock from dwfs.lineages l \
         join dwfs.orgs o on o.org_id = l.org_id where l.id = $1",
    )
    .bind(lineage)
    .fetch_optional(conn)
    .await?;
    row.ok_or(Error::NotFound("lineage"))
}

/// The caller's lease, released or not.
pub async fn get_lease(conn: &mut PgConnection, runner: &str, id: Uuid) -> Result<Lease> {
    let row: Option<LeaseRow> = sqlx::query_as(concat!(
        "select",
        lease_columns!(),
        "from dwfs.leases where id = $1 and runner = $2"
    ))
    .bind(id)
    .bind(runner)
    .fetch_optional(conn)
    .await?;
    row.map(lease).ok_or(Error::NotFound("lease"))
}

/// The caller's lease, if it hasn't been released; with `rw`, only an RW one.
pub async fn held_lease(
    conn: &mut PgConnection,
    runner: &str,
    id: Uuid,
    rw: bool,
) -> Result<Lease> {
    let l = get_lease(conn, runner, id).await?;
    if l.released {
        return Err(Error::Conflict("the lease was released".into()));
    }
    if l.expires_at <= OffsetDateTime::now_utc() {
        return Err(Error::Conflict("the lease expired".into()));
    }
    crate::workstation::lease_expiry(conn, l.id, runner).await?;
    if rw && l.mode != LeaseMode::Rw {
        return Err(Error::Forbidden("this needs an RW lease".into()));
    }
    if l.mode == LeaseMode::Ro {
        let grant = active_grant(conn, l.workspace, runner, false).await?;
        if !grant.is_some_and(|g| {
            (g.mode == LeaseMode::Ro || g.mode == LeaseMode::Rw)
                && g.generation == l.grant_generation
        }) {
            return Err(Error::Forbidden(
                "the read-only lease's grant expired or was revoked".into(),
            ));
        }
    }
    Ok(l)
}

/// `RenewLease`: extend it by the TTL. An RW lease renews as long as no newer
/// lease took the branch, even after it expired (§13.7: a runner that
/// couldn't renew in time resumes once it can).
pub async fn renew_lease(
    conn: &mut PgConnection,
    runner: &str,
    id: Uuid,
    timing: LeaseTiming,
) -> Result<Lease> {
    let mut tx = conn.begin().await?;
    let initial = get_lease(&mut tx, runner, id).await?;
    let grant = if initial.mode == LeaseMode::Ro {
        Some(validate_grant(
            active_grant(&mut tx, initial.workspace, runner, true).await?,
            LeaseMode::Ro,
        )?)
    } else {
        None
    };
    let row: Option<LeaseRow> = sqlx::query_as(concat!(
        "select",
        lease_columns!(),
        "from dwfs.leases where id = $1 and runner = $2 for update"
    ))
    .bind(id)
    .bind(runner)
    .fetch_optional(&mut *tx)
    .await?;
    let l = row.map(lease).ok_or(Error::NotFound("lease"))?;
    if l.released {
        return Err(Error::Conflict("the lease was released".into()));
    }
    if l.mode == LeaseMode::Ro {
        let grant = grant.expect("RO grant checked");
        if l.expires_at <= OffsetDateTime::now_utc() {
            return Err(Error::Conflict("the lease expired".into()));
        }
        if grant.generation != l.grant_generation {
            return Err(Error::Forbidden(
                "the read-only lease's grant was replaced".into(),
            ));
        }
    }
    if let Some(branch) = l.branch {
        let (epoch,): (i64,) =
            sqlx::query_as("select epoch from dwfs.branches where id = $1 for share")
                .bind(branch)
                .fetch_one(&mut *tx)
                .await?;
        if epoch != l.epoch {
            return Err(Error::Fenced);
        }
    }
    let workstation_expiry = crate::workstation::lease_expiry(&mut tx, id, runner).await?;
    if workstation_expiry.is_some() && l.expires_at <= OffsetDateTime::now_utc() {
        return Err(Error::Conflict("the workstation lease expired".into()));
    }
    let grant_expires_at = workstation_expiry.or_else(|| grant.and_then(|g| g.expires_at));
    let row: LeaseRow = sqlx::query_as(concat!(
        "update dwfs.leases \
         set expires_at = least(now() + make_interval(secs => $2), coalesce($3, 'infinity'::timestamptz)) \
         where id = $1 returning",
        lease_columns!()
    ))
    .bind(id)
    .bind(pg_interval(timing.ttl))
    .bind(grant_expires_at)
    .fetch_one(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(lease(row))
}

/// `ReleaseLease`. Releasing twice is fine.
pub async fn release_lease(conn: &mut PgConnection, runner: &str, id: Uuid) -> Result<()> {
    let l = get_lease(conn, runner, id).await?;
    if !l.released {
        sqlx::query(
            "update dwfs.leases set released_at = now() where id = $1 and released_at is null",
        )
        .bind(l.id)
        .execute(conn)
        .await?;
    }
    Ok(())
}

/// Whether the RW lease still holds its branch's epoch.
pub async fn current(conn: &mut PgConnection, lease: &Lease) -> Result<bool> {
    if lease.released || lease.expires_at <= OffsetDateTime::now_utc() {
        return Ok(false);
    }
    if crate::workstation::lease_expiry(conn, lease.id, &lease.runner)
        .await
        .is_err()
    {
        return Ok(false);
    }
    let Some(branch) = lease.branch else {
        let grant = active_grant(conn, lease.workspace, &lease.runner, false).await?;
        return Ok(grant.is_some_and(|g| g.generation == lease.grant_generation));
    };
    let (epoch,): (i64,) = sqlx::query_as("select epoch from dwfs.branches where id = $1")
        .bind(branch)
        .fetch_one(conn)
        .await?;
    Ok(epoch == lease.epoch)
}

fn check_manifest_key(org: Uuid, snapshot: &SnapshotId, key: &str) -> Result<()> {
    let prefix = format!("{}snap/", org_prefix(org));
    if key == format!("{prefix}{snapshot}") {
        Ok(())
    } else {
        Err(Error::Invalid(format!(
            "manifest_key must be under {prefix} and name the snapshot"
        )))
    }
}

async fn verify_snapshot_object(
    store: &dyn ObjectStore,
    key: &str,
    claimed: &SnapshotId,
) -> Result<(crate::format::SnapshotObject, i64)> {
    let meta = store
        .head(key)
        .await
        .map_err(Error::Store)?
        .ok_or_else(|| Error::Conflict(format!("{key} isn't in the store yet")))?;
    if meta.size > anastro_dwfs_engine::snapshot::MAX_SNAPSHOT_SIZE as u64 {
        return Err(Error::Invalid(format!(
            "snapshot object is {} bytes, limit is {}",
            meta.size,
            anastro_dwfs_engine::snapshot::MAX_SNAPSHOT_SIZE
        )));
    }
    let bytes = store
        .get(key)
        .await
        .map_err(Error::Store)?
        .ok_or_else(|| Error::Conflict(format!("{key} disappeared during verification")))?;
    if bytes.len() as u64 != meta.size {
        return Err(Error::Conflict(format!(
            "{key} changed size during verification"
        )));
    }
    let object = crate::format::SnapshotObject::decode(&bytes)
        .map_err(|e| Error::Invalid(format!("invalid snapshot object {key}: {e}")))?;
    if object.id() != claimed {
        return Err(Error::Invalid(format!(
            "snapshot object {} is stored under claimed ID {claimed}",
            object.id()
        )));
    }
    let size = i64::try_from(object.object_size)
        .map_err(|_| Error::Invalid("snapshot object size is out of range".into()))?;
    Ok((object, size))
}

/// Whether `runner` held every RW lease on the branch from epoch `from`
/// through `to`: its seals from an earlier lease of its own (a crash, or a
/// reboot with its control plane down) are still its to commit. A fence, or
/// any other runner's lease, in between makes them another writer's past.
async fn held_throughout(
    conn: &mut PgConnection,
    branch: Uuid,
    runner: &str,
    from: i64,
    to: i64,
) -> Result<bool> {
    let (own, other): (i64, i64) = sqlx::query_as(
        "select count(distinct epoch) filter (where runner = $4), count(*) filter (where runner <> $4) \
           from dwfs.leases where branch_id = $1 and mode = 'rw' and epoch between $2 and $3",
    )
    .bind(branch)
    .bind(from)
    .bind(to)
    .bind(runner)
    .fetch_one(conn)
    .await?;
    Ok(other == 0 && own == to - from + 1)
}

/// `CommitSnapshot` (§13.7, §13.9): the head CAS, in one transaction with the
/// lease check and the checkpoint link.
///
/// `ok` is durable: a retry of a commit that already moved the head (its
/// answer lost) is `ok` again. On `conflict` or `fenced` the snapshot is kept
/// as Orphaned, so a fenced writer's work is recoverable with `AdoptOrphan`.
pub async fn commit_snapshot(
    conn: &mut PgConnection,
    runner: &str,
    c: &Commit,
    store: &dyn ObjectStore,
    link: Option<(&dyn LinkWriter, &CheckpointLink)>,
) -> Result<CommitResult> {
    if !crate::format::supported(&c.format_version) {
        return Err(Error::Invalid(format!(
            "unsupported format version {}",
            c.format_version
        )));
    }
    // Storage reads cannot join the SQL transaction. Verify first, then bind
    // the result in the same transaction as the lease check and head CAS.
    // Accepted snapshot encodings are canonical and content addressed, so a
    // second accepted writer for this key can only publish identical bytes.
    let l = get_lease(conn, runner, c.lease).await?;
    let branch = l
        .branch
        .ok_or_else(|| Error::Forbidden("commits need an RW lease".into()))?;
    check_manifest_key(l.org, &c.snapshot, &c.manifest_key)?;
    let (verified, verified_size) =
        verify_snapshot_object(store, &c.manifest_key, &c.snapshot).await?;
    // dwfsd sends no expected parent when it links an unchanged checkpoint
    // to its head, which may have been sealed under another lease (a fork, a
    // restore, a resume elsewhere). Re-committing the head moves nothing; the
    // transaction below rechecks it under lock.
    let current_head: Option<String> =
        sqlx::query_scalar("select head from dwfs.branches where id = $1")
            .bind(branch)
            .fetch_one(&mut *conn)
            .await?;
    let unchanged_checkpoint = c.expected_parent.as_ref() == Some(&c.snapshot)
        || current_head.as_deref() == Some(c.snapshot.as_str());
    let epoch_ok = unchanged_checkpoint
        || verified.header.epoch == c.epoch
        || (verified.header.epoch < c.epoch
            && held_throughout(conn, branch, runner, verified.header.epoch, c.epoch).await?);
    if (!unchanged_checkpoint && verified.header.parent != c.expected_parent)
        || !epoch_ok
        || verified.header.format_version != c.format_version
    {
        return Err(Error::Invalid(
            "commit metadata does not match the verified snapshot object".into(),
        ));
    }

    let mut tx = conn.begin().await?;
    // A fenced writer may still register its sealed snapshot as Orphaned so
    // its work is recoverable. The head CAS below is the authorization point
    // and requires an active lease.
    let l = get_lease(&mut tx, runner, c.lease).await?;
    let tx_branch = l
        .branch
        .ok_or_else(|| Error::Forbidden("commits need an RW lease".into()))?;
    if tx_branch != branch {
        return Err(Error::Fenced);
    }
    let (head, epoch): (Option<String>, i64) =
        sqlx::query_as("select head, epoch from dwfs.branches where id = $1 for update")
            .bind(branch)
            .fetch_one(&mut *tx)
            .await?;
    let (transaction_verified, transaction_size) =
        verify_snapshot_object(store, &c.manifest_key, &c.snapshot).await?;
    if transaction_size != verified_size
        || transaction_verified.object_digest != verified.object_digest
        || transaction_verified.manifest_digest != verified.manifest_digest
        || transaction_verified.body_digest != verified.body_digest
        || transaction_verified.header != verified.header
    {
        return Err(Error::Conflict(
            "the snapshot object changed during catalog admission".into(),
        ));
    }

    let existing: Option<ExistingSnapshotRow> = sqlx::query_as(
        "select org_id, lineage_id, workspace_id, branch_id, committed_at is not null as committed, \
                parent, epoch, format_version, manifest_key, verified_object_size, \
                verified_object_digest, verified_manifest_digest, verified_body_digest \
           from dwfs.snapshots where id = $1 for update",
    )
    .bind(c.snapshot.as_str())
    .fetch_optional(&mut *tx)
    .await?;
    if let Some(existing) = existing {
        if existing.org_id != l.org
            || existing.lineage_id != l.lineage
            || existing.workspace_id != l.workspace
        {
            return Err(Error::Invalid(
                "that snapshot belongs to another org, lineage or workspace".into(),
            ));
        }
        if existing.parent.as_deref() != verified.header.parent.as_ref().map(SnapshotId::as_str)
            || existing.epoch != verified.header.epoch
            || existing.format_version != c.format_version
            || existing.manifest_key != c.manifest_key
            || existing
                .verified_object_size
                .is_some_and(|v| v != verified_size)
            || existing
                .verified_object_digest
                .as_deref()
                .is_some_and(|v| v != verified.object_digest)
            || existing
                .verified_manifest_digest
                .as_deref()
                .is_some_and(|v| v != verified.manifest_digest)
            || existing
                .verified_body_digest
                .as_deref()
                .is_some_and(|v| v != verified.body_digest)
        {
            return Err(Error::Invalid(
                "stored catalog metadata conflicts with the verified snapshot object".into(),
            ));
        }
        sqlx::query(
            "update dwfs.snapshots set verified_at = coalesce(verified_at, now()), \
                    verified_object_size = coalesce(verified_object_size, $2), \
                    verified_object_digest = coalesce(verified_object_digest, $3), \
                    verified_manifest_digest = coalesce(verified_manifest_digest, $4), \
                    verified_body_digest = coalesce(verified_body_digest, $5) \
              where id = $1",
        )
        .bind(c.snapshot.as_str())
        .bind(verified_size)
        .bind(&verified.object_digest)
        .bind(&verified.manifest_digest)
        .bind(&verified.body_digest)
        .execute(&mut *tx)
        .await?;
        if existing.committed
            && (existing.branch_id == Some(branch) || head.as_deref() == Some(c.snapshot.as_str()))
        {
            // A retry, or a checkpoint that changed nothing (on a branch
            // restored or forked from another's snapshot too): a thread's
            // link still names the head (§14.5), if the caller still holds it.
            if let Some((writer, link)) = link
                && head.as_deref() == Some(c.snapshot.as_str())
                && !l.released
                && l.epoch == epoch
            {
                writer.write(&mut tx, &c.snapshot, link).await?;
            }
            tx.commit().await?;
            return Ok(CommitResult {
                outcome: CommitOutcome::Ok,
                head: head.map(snapshot_id),
                epoch,
            });
        }
    } else {
        let parent_known = match &c.expected_parent {
            None => true,
            Some(p) => sqlx::query_as::<_, (i32,)>("select 1 from dwfs.snapshots where id = $1")
                .bind(p.as_str())
                .fetch_optional(&mut *tx)
                .await?
                .is_some(),
        };
        if parent_known {
            sqlx::query(
                "insert into dwfs.snapshots (id, org_id, lineage_id, workspace_id, branch_id, parent, epoch, state, format_version, manifest_key, verified_at, verified_object_size, verified_object_digest, verified_manifest_digest, verified_body_digest) \
                 values ($1, $2, $3, $4, $5, $6, $7, 'sealed', $8, $9, now(), $10, $11, $12, $13)",
            )
            .bind(c.snapshot.as_str())
            .bind(l.org)
            .bind(l.lineage)
            .bind(l.workspace)
            .bind(branch)
            .bind(verified.header.parent.as_ref().map(SnapshotId::as_str))
            .bind(verified.header.epoch)
            .bind(&c.format_version)
            .bind(&c.manifest_key)
            .bind(verified_size)
            .bind(&verified.object_digest)
            .bind(&verified.manifest_digest)
            .bind(&verified.body_digest)
            .execute(&mut *tx)
            .await?;
        }
    }

    // The CAS (§13.9), with the lease check in the same statement.
    let moved: Option<(Uuid,)> = sqlx::query_as(
        "update dwfs.branches b set head = $2, updated_at = now() \
          where b.id = $1 and b.head is not distinct from $3 and b.epoch = $4 \
            and exists (select from dwfs.leases l where l.id = $5 and l.branch_id = b.id \
                        and l.epoch = b.epoch and l.runner = $6 and l.mode = 'rw' \
                        and l.released_at is null and l.expires_at > now()) \
         returning b.id",
    )
    .bind(branch)
    .bind(c.snapshot.as_str())
    .bind(c.expected_parent.as_ref().map(SnapshotId::as_str))
    .bind(c.epoch)
    .bind(c.lease)
    .bind(runner)
    .fetch_optional(&mut *tx)
    .await?;

    if moved.is_some() {
        sqlx::query(
            "update dwfs.snapshots s set orphaned_at = null, \
                    branch_id = case when s.committed_at is null then $2 else s.branch_id end, \
                    committed_at = coalesce(s.committed_at, now()), \
                    state = case when s.portable_at is not null then 'portable' else 'sealed' end \
              where s.id = $1",
        )
        .bind(c.snapshot.as_str())
        .bind(branch)
        .execute(&mut *tx)
        .await?;
        record_provider(&mut tx, &c.snapshot, runner).await?;
        if let Some((writer, link)) = link {
            writer.write(&mut tx, &c.snapshot, link).await?;
        }
        tx.commit().await?;
        return Ok(CommitResult {
            outcome: CommitOutcome::Ok,
            head: Some(c.snapshot.clone()),
            epoch,
        });
    }

    let fenced = l.released
        || l.expires_at <= OffsetDateTime::now_utc()
        || l.epoch != epoch
        || c.epoch != epoch;
    sqlx::query(
        "update dwfs.snapshots set state = 'orphaned', orphaned_at = coalesce(orphaned_at, now()) \
         where id = $1 and committed_at is null",
    )
    .bind(c.snapshot.as_str())
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(CommitResult {
        outcome: if fenced {
            CommitOutcome::Fenced
        } else {
            CommitOutcome::Conflict
        },
        head: head.map(snapshot_id),
        epoch,
    })
}

/// `MarkPortable`: the snapshot's packs, ref manifest and object are in the
/// store. The current writer may finish upload duty inherited with its lease's
/// starting head. Never before the parent (§13.7). With a store, the snapshot
/// object must be there. Returns whether it changed; a Sealed snapshot that
/// becomes Portable emits `snapshot.portable` (§13.11).
pub async fn mark_portable(
    conn: &mut PgConnection,
    runner: &str,
    lease: Uuid,
    snapshot: &SnapshotId,
    store: &dyn ObjectStore,
) -> Result<bool> {
    let l = held_lease(conn, runner, lease, true).await?;
    let snap = get_snapshot(conn, snapshot).await?;
    validate_portable_owner(conn, &l, &snap).await?;
    if !current(conn, &l).await? {
        return Err(Error::Fenced);
    }
    if snap.portable && snap.state != SnapshotState::Portable {
        return Err(Error::Conflict("the snapshot state is inconsistent".into()));
    }
    if !snap.portable && snap.state != SnapshotState::Sealed {
        return Err(Error::Conflict("the snapshot is not sealed".into()));
    }
    if snap.committed_at.is_none() {
        return Err(Error::Conflict("the snapshot is not committed".into()));
    }
    let verification = if snap.portable {
        None
    } else {
        let verification = snap
            .verification
            .as_ref()
            .ok_or_else(|| Error::Conflict("the snapshot has no verified storage state".into()))?;
        let (object, size) = verify_snapshot_object(store, &snap.manifest_key, snapshot).await?;
        if size != verification.object_size
            || object.object_digest != verification.object_digest
            || object.manifest_digest != verification.manifest_digest
            || object.body_digest != verification.body_digest
            || object.header.parent != snap.parent
            || object.header.epoch != snap.epoch
            || object.header.format_version != snap.format_version
        {
            return Err(Error::Conflict(
                "the stored snapshot no longer matches its verified catalog state".into(),
            ));
        }
        Some(verification)
    };
    if let Some(parent) = &snap.parent
        && !get_snapshot(conn, parent).await?.portable
    {
        return Err(Error::Conflict(format!(
            "its parent {parent} isn't Portable yet"
        )));
    }
    let mut tx = conn.begin().await?;
    let branch = l.branch.expect("an RW lease has a branch");
    let epoch: Option<i64> =
        sqlx::query_scalar("select epoch from dwfs.branches where id = $1 for share")
            .bind(branch)
            .fetch_optional(&mut *tx)
            .await?;
    if epoch != Some(l.epoch) {
        return Err(Error::Fenced);
    }
    let fresh_lease: Option<LeaseRow> = sqlx::query_as(concat!(
        "select",
        lease_columns!(),
        "from dwfs.leases where id = $1 and runner = $2 for update"
    ))
    .bind(lease)
    .bind(runner)
    .fetch_optional(&mut *tx)
    .await?;
    let fresh_lease = fresh_lease
        .map(crate::catalog::lease)
        .ok_or(Error::NotFound("lease"))?;
    if !same_lease_identity(&l, &fresh_lease) {
        return Err(Error::Forbidden(
            "the lease changed while it was checked".into(),
        ));
    }
    let fresh_lease = held_lease(&mut tx, runner, lease, true).await?;
    let row: Option<SnapshotRow> = sqlx::query_as(
        "select id, parent, epoch, state, format_version, manifest_key, org_id, workspace_id, \
                lineage_id, branch_id, created_at, committed_at, portable_at is not null as portable, \
                verified_object_size, verified_object_digest, verified_manifest_digest, \
                verified_body_digest \
         from dwfs.snapshots where id = $1 for update",
    )
    .bind(snapshot.as_str())
    .fetch_optional(&mut *tx)
    .await?;
    let fresh = row
        .map(crate::catalog::snapshot)
        .ok_or(Error::NotFound("snapshot"))?;
    if !same_snapshot_identity(&snap, &fresh) {
        return Err(Error::Conflict(
            "the snapshot changed while it was checked".into(),
        ));
    }
    validate_portable_owner(&mut tx, &fresh_lease, &fresh).await?;
    if fresh.portable {
        if fresh.state != SnapshotState::Portable {
            return Err(Error::Conflict("the snapshot state is inconsistent".into()));
        }
        tx.commit().await?;
        return Ok(false);
    }
    if snap.portable || fresh.state != SnapshotState::Sealed || fresh.committed_at.is_none() {
        return Err(Error::Conflict(
            "the snapshot state changed while it was checked".into(),
        ));
    }
    if let Some(parent) = &fresh.parent {
        let parent_portable: Option<bool> = sqlx::query_scalar(
            "select portable_at is not null from dwfs.snapshots where id = $1 for share",
        )
        .bind(parent.as_str())
        .fetch_optional(&mut *tx)
        .await?;
        match parent_portable {
            Some(true) => {}
            Some(false) => {
                return Err(Error::Conflict(format!(
                    "its parent {parent} isn't Portable yet"
                )));
            }
            None => return Err(Error::NotFound("snapshot")),
        }
    }
    let verification = verification
        .ok_or_else(|| Error::Conflict("the snapshot state changed while it was checked".into()))?;
    let (transaction_object, transaction_size) =
        verify_snapshot_object(store, &fresh.manifest_key, snapshot).await?;
    if transaction_size != verification.object_size
        || transaction_object.object_digest != verification.object_digest
        || transaction_object.manifest_digest != verification.manifest_digest
        || transaction_object.body_digest != verification.body_digest
        || transaction_object.header.parent != fresh.parent
        || transaction_object.header.epoch != fresh.epoch
        || transaction_object.header.format_version != fresh.format_version
    {
        return Err(Error::Conflict(
            "the snapshot object changed during portable admission".into(),
        ));
    }
    let changed = sqlx::query(
        "update dwfs.snapshots set portable_at = now(), state = 'portable' \
         where id = $1 and portable_at is null and state = 'sealed' \
           and verified_at is not null \
           and verified_object_size = $2 and verified_object_digest = $3 \
           and verified_manifest_digest = $4 and verified_body_digest = $5",
    )
    .bind(snapshot.as_str())
    .bind(verification.object_size)
    .bind(&verification.object_digest)
    .bind(&verification.manifest_digest)
    .bind(&verification.body_digest)
    .execute(&mut *tx)
    .await?
    .rows_affected();
    if changed != 1 {
        return Err(Error::Conflict(
            "the snapshot state changed while it was checked".into(),
        ));
    }
    anastro_db::emit_event(
        &mut *tx,
        "snapshot.portable",
        &format!("snapshot:{snapshot}"),
        serde_json::json!({
            "org": fresh.org,
            "workspace": fresh.workspace,
            "branch": fresh.branch,
        }),
    )
    .await?;
    tx.commit().await?;
    Ok(true)
}

async fn validate_portable_owner(
    conn: &mut PgConnection,
    lease: &Lease,
    snapshot: &Snapshot,
) -> Result<()> {
    if snapshot.org != lease.org
        || snapshot.workspace != lease.workspace
        || snapshot.lineage != lease.lineage
        || snapshot.branch != lease.branch
        || snapshot.epoch > lease.epoch
    {
        return Err(Error::Forbidden(
            "the snapshot does not belong to the lease".into(),
        ));
    }
    if snapshot.epoch == lease.epoch {
        return Ok(());
    }
    if let Some(branch) = lease.branch
        && held_throughout(conn, branch, &lease.runner, snapshot.epoch, lease.epoch).await?
    {
        return Ok(());
    }

    // A graceful handoff leaves committed snapshots stamped with the source
    // epoch. The next RW lease records the inherited head in `snapshot_id`;
    // only that head and its ancestors carry upload duty into the new epoch.
    let Some(inherited_head) = &lease.snapshot else {
        return Err(Error::Forbidden(
            "the snapshot does not belong to the lease".into(),
        ));
    };
    let inherited: bool = sqlx::query_scalar(
        "with recursive ancestors(id, parent) as ( \
             select id, parent from dwfs.snapshots where id = $1 \
             union \
             select s.id, s.parent from dwfs.snapshots s \
             join ancestors a on s.id = a.parent \
         ) select exists(select from ancestors where id = $2)",
    )
    .bind(inherited_head.as_str())
    .bind(snapshot.id.as_str())
    .fetch_one(conn)
    .await?;
    if !inherited {
        return Err(Error::Forbidden(
            "the snapshot does not belong to the lease".into(),
        ));
    }
    Ok(())
}

fn same_lease_identity(left: &Lease, right: &Lease) -> bool {
    left.id == right.id
        && left.org == right.org
        && left.workspace == right.workspace
        && left.lineage == right.lineage
        && left.branch == right.branch
        && left.snapshot == right.snapshot
        && left.mode == right.mode
        && left.epoch == right.epoch
        && left.runner == right.runner
        && left.grant_generation == right.grant_generation
}

fn same_snapshot_identity(left: &Snapshot, right: &Snapshot) -> bool {
    left.id == right.id
        && left.parent == right.parent
        && left.epoch == right.epoch
        && left.format_version == right.format_version
        && left.manifest_key == right.manifest_key
        && left.org == right.org
        && left.workspace == right.workspace
        && left.lineage == right.lineage
        && left.branch == right.branch
        && left.created_at == right.created_at
        && left.committed_at == right.committed_at
        && left.verification == right.verification
}

macro_rules! snapshot_columns {
    () => {
        " id, parent, epoch, state, format_version, manifest_key, org_id, workspace_id, \
         lineage_id, branch_id, created_at, committed_at, portable_at is not null as portable, \
         verified_object_size, verified_object_digest, verified_manifest_digest, verified_body_digest "
    };
}

#[derive(sqlx::FromRow)]
struct SnapshotRow {
    id: String,
    parent: Option<String>,
    epoch: i64,
    state: String,
    format_version: String,
    manifest_key: String,
    org_id: Uuid,
    workspace_id: Uuid,
    lineage_id: Uuid,
    branch_id: Option<Uuid>,
    created_at: OffsetDateTime,
    committed_at: Option<OffsetDateTime>,
    portable: bool,
    verified_object_size: Option<i64>,
    verified_object_digest: Option<String>,
    verified_manifest_digest: Option<String>,
    verified_body_digest: Option<String>,
}

fn snapshot(row: SnapshotRow) -> Snapshot {
    Snapshot {
        id: snapshot_id(row.id),
        parent: row.parent.map(snapshot_id),
        epoch: row.epoch,
        state: state(&row.state),
        format_version: row.format_version,
        manifest_key: row.manifest_key,
        org: row.org_id,
        workspace: row.workspace_id,
        lineage: row.lineage_id,
        branch: row.branch_id,
        created_at: row.created_at,
        committed_at: row.committed_at,
        portable: row.portable,
        verification: match (
            row.verified_object_size,
            row.verified_object_digest,
            row.verified_manifest_digest,
            row.verified_body_digest,
        ) {
            (Some(object_size), Some(object_digest), Some(manifest_digest), Some(body_digest)) => {
                Some(SnapshotVerification {
                    object_size,
                    object_digest,
                    manifest_digest,
                    body_digest,
                })
            }
            _ => None,
        },
    }
}

pub async fn get_snapshot(conn: &mut PgConnection, id: &SnapshotId) -> Result<Snapshot> {
    let row: Option<SnapshotRow> = sqlx::query_as(concat!(
        "select",
        snapshot_columns!(),
        "from dwfs.snapshots where id = $1"
    ))
    .bind(id.as_str())
    .fetch_optional(conn)
    .await?;
    row.map(snapshot).ok_or(Error::NotFound("snapshot"))
}

pub async fn find_snapshot(conn: &mut PgConnection, id: &SnapshotId) -> Result<Option<Snapshot>> {
    match get_snapshot(conn, id).await {
        Ok(s) => Ok(Some(s)),
        Err(Error::NotFound(_)) => Ok(None),
        Err(e) => Err(e),
    }
}

async fn record_provider(
    conn: &mut PgConnection,
    snapshot: &SnapshotId,
    runner: &str,
) -> Result<()> {
    sqlx::query(
        "insert into dwfs.provider_hints (snapshot_id, runner) values ($1, $2) \
         on conflict (snapshot_id, runner) do update set reported_at = now()",
    )
    .bind(snapshot.as_str())
    .bind(runner)
    .execute(conn)
    .await?;
    Ok(())
}

/// `ReportProvider`: the caller holds the snapshot's packs, for peers (§13.8).
pub async fn report_provider(
    conn: &mut PgConnection,
    runner: &str,
    lease: Uuid,
    snapshot: &SnapshotId,
) -> Result<()> {
    let l = held_lease(conn, runner, lease, false).await?;
    if get_snapshot(conn, snapshot).await?.lineage != l.lineage {
        return Err(Error::Forbidden(
            "the snapshot is in another lineage than the lease".into(),
        ));
    }
    record_provider(conn, snapshot, runner).await
}

/// Runners that sealed, mounted or reported the snapshot in the last day,
/// newest first.
pub async fn providers(
    conn: &mut PgConnection,
    snapshot: &SnapshotId,
    except: &str,
) -> Result<Vec<String>> {
    let rows: Vec<(String,)> = sqlx::query_as(
        "select runner from dwfs.provider_hints where snapshot_id = $1 and runner <> $2 \
         and reported_at > now() - interval '1 day' order by reported_at desc limit 8",
    )
    .bind(snapshot.as_str())
    .bind(except)
    .fetch_all(conn)
    .await?;
    Ok(rows.into_iter().map(|(r,)| r).collect())
}

/// Note uploads of these packs: each refreshes the pack's timestamp, so GC's
/// grace protects it (§13.12), and brings a tombstoned or superseded pack
/// back. Fails for a pack GC is deleting right now.
pub async fn touch_packs(conn: &mut PgConnection, org: Uuid, packs: &[PackId]) -> Result<()> {
    if packs.is_empty() {
        return Ok(());
    }
    let ids: Vec<&str> = packs.iter().map(PackId::as_str).collect();
    let deleting: Vec<(String,)> = sqlx::query_as(
        "insert into dwfs.packs (org_id, id) select $1, unnest($2::text[]) \
         on conflict (org_id, id) do update \
         set written_at = greatest(clock_timestamp(), dwfs.packs.written_at + interval '1 microsecond'), \
             state = case when dwfs.packs.state in ('tombstoned', 'superseded') then 'live' else dwfs.packs.state end, \
             state_changed_at = case when dwfs.packs.state in ('tombstoned', 'superseded') then now() else dwfs.packs.state_changed_at end \
         returning id, state",
    )
    .bind(org)
    .bind(&ids)
    .fetch_all(conn)
    .await?
    .into_iter()
    .filter_map(|(id, state): (String, String)| (state == "deleting").then_some((id,)))
    .collect();
    if let Some((id,)) = deleting.first() {
        return Err(Error::Conflict(format!(
            "pack {id} is being deleted; upload it again in a minute"
        )));
    }
    Ok(())
}

/// `RegisterLocations` (§13.7 step 2). The RW lease is the capability to add
/// org-wide dedup locations. Each tuple must match the authenticated index of
/// a pack already stored under that org. Exact retries are idempotent; a live
/// location cannot be replaced.
pub async fn register_locations(
    conn: &mut PgConnection,
    store: &dyn ObjectStore,
    runner: &str,
    lease: Uuid,
    locations: &[Location],
) -> Result<()> {
    if locations.is_empty() {
        return Err(Error::Invalid("locations must not be empty".into()));
    }
    if locations.len() > MAX_REGISTER_LOCATIONS {
        return Err(Error::Invalid(format!(
            "at most {MAX_REGISTER_LOCATIONS} locations per registration"
        )));
    }
    let mut seen = HashSet::with_capacity(locations.len());
    let mut by_pack: HashMap<&PackId, Vec<&Location>> = HashMap::new();
    let mut declared_bytes = 0u64;
    for location in locations {
        if !seen.insert(location.id) {
            return Err(Error::Invalid(format!(
                "duplicate object ID {}",
                location.id
            )));
        }
        if location.len == 0 {
            return Err(Error::Invalid("location len must be positive".into()));
        }
        let end = location
            .offset
            .checked_add(u64::from(location.len))
            .ok_or_else(|| Error::Invalid("location range overflows".into()))?;
        if end > anastro_dwfs_engine::limits::PACK_WIRE_MAX {
            return Err(Error::Invalid(
                "location range exceeds the pack limit".into(),
            ));
        }
        declared_bytes = declared_bytes
            .checked_add(u64::from(location.len))
            .ok_or_else(|| Error::Invalid("location byte total overflows".into()))?;
        if declared_bytes > MAX_REGISTER_BYTES {
            return Err(Error::Invalid(format!(
                "locations describe more than {MAX_REGISTER_BYTES} bytes"
            )));
        }
        by_pack.entry(&location.pack).or_default().push(location);
    }
    if by_pack.len() > MAX_REGISTER_PACKS {
        return Err(Error::Invalid(format!(
            "at most {MAX_REGISTER_PACKS} packs per registration"
        )));
    }

    let l = held_lease(conn, runner, lease, true).await?;
    if !current(conn, &l).await? {
        return Err(Error::Fenced);
    }
    let branch = l.branch.expect("an RW lease has a branch");
    let mut packs: Vec<PackId> = by_pack.keys().map(|pack| (*pack).clone()).collect();
    packs.sort();

    // Match the branch-before-lease order used by acquisition and fencing.
    // Keep the pack rows locked from before store verification through the
    // location commit, so GC cannot delete an object after we authenticate it.
    let mut tx = conn.begin().await?;
    let epoch: i64 = sqlx::query_scalar("select epoch from dwfs.branches where id = $1 for share")
        .bind(branch)
        .fetch_one(&mut *tx)
        .await?;
    if epoch != l.epoch {
        return Err(Error::Fenced);
    }
    let row: Option<LeaseRow> = sqlx::query_as(concat!(
        "select",
        lease_columns!(),
        "from dwfs.leases where id = $1 and runner = $2 for update"
    ))
    .bind(lease)
    .bind(runner)
    .fetch_optional(&mut *tx)
    .await?;
    let locked = row
        .map(crate::catalog::lease)
        .ok_or(Error::NotFound("lease"))?;
    if !same_lease_identity(&l, &locked) {
        return Err(Error::Forbidden(
            "the lease changed while locations were verified".into(),
        ));
    }
    let fresh = held_lease(&mut tx, runner, lease, true).await?;
    if fresh.epoch != epoch {
        return Err(Error::Fenced);
    }
    touch_packs(&mut tx, l.org, &packs).await?;

    let mut pack_sizes = HashMap::with_capacity(by_pack.len());
    let mut stored_bytes = 0u64;
    for pack in by_pack.keys() {
        let key = crate::ids::pack_key(l.org, pack);
        let meta = store
            .head(&key)
            .await
            .map_err(Error::Store)?
            .ok_or_else(|| Error::Invalid(format!("pack {pack} is not in the lease's org")))?;
        if meta.size > anastro_dwfs_engine::limits::PACK_WIRE_MAX {
            return Err(Error::Invalid(format!(
                "pack {pack} exceeds the pack limit"
            )));
        }
        stored_bytes = stored_bytes
            .checked_add(meta.size)
            .ok_or_else(|| Error::Invalid("pack byte total overflows".into()))?;
        if stored_bytes > MAX_REGISTER_BYTES {
            return Err(Error::Invalid(format!(
                "registration reads more than {MAX_REGISTER_BYTES} pack bytes"
            )));
        }
        pack_sizes.insert((*pack).clone(), meta.size);
    }

    for (pack, requested) in &by_pack {
        let key = crate::ids::pack_key(l.org, pack);
        let bytes = store
            .get_limited(&key, anastro_dwfs_engine::limits::PACK_WIRE_MAX)
            .await
            .map_err(Error::Store)?
            .ok_or_else(|| {
                Error::Invalid(format!("pack {pack} disappeared during registration"))
            })?;
        if bytes.len() as u64 != pack_sizes[*pack] {
            return Err(Error::Conflict(format!(
                "pack {pack} changed during registration"
            )));
        }
        let entries = crate::format::pack_index(pack, &bytes)
            .map_err(|e| Error::Invalid(format!("pack {pack}: {e}")))?;
        let mut wanted: HashMap<ObjectId, (u64, u32)> = requested
            .iter()
            .map(|location| (location.id, (location.offset, location.len)))
            .collect();
        let mut matched = HashSet::with_capacity(wanted.len());
        for entry in entries {
            if matched.contains(&entry.id) {
                return Err(Error::Invalid(format!(
                    "object {} occurs more than once in pack {pack}",
                    entry.id
                )));
            }
            if let Some(expected) = wanted.get(&entry.id).copied() {
                matched.insert(entry.id);
                if expected != (entry.offset, entry.len) {
                    return Err(Error::Invalid(format!(
                        "location for {} does not match pack {pack}",
                        entry.id
                    )));
                }
                wanted.remove(&entry.id);
            }
        }
        if let Some(id) = wanted.keys().next() {
            return Err(Error::Invalid(format!("object {id} is not in pack {pack}")));
        }
    }

    for (pack, size) in &pack_sizes {
        let size = i64::try_from(*size).map_err(invalid)?;
        let changed = sqlx::query(
            "update dwfs.packs set size = $3 where org_id = $1 and id = $2 and (size = 0 or size = $3)",
        )
        .bind(l.org)
        .bind(pack.as_str())
        .bind(size)
        .execute(&mut *tx)
        .await?
        .rows_affected();
        if changed != 1 {
            return Err(Error::Conflict(format!(
                "pack {pack} has a conflicting verified size"
            )));
        }
    }
    // Every registration takes location row locks in the same order.
    let mut ordered: Vec<&Location> = locations.iter().collect();
    ordered.sort_unstable_by_key(|location| location.id);
    let ids: Vec<Vec<u8>> = ordered.iter().map(|l| l.id.0.to_vec()).collect();
    let pack_ids: Vec<&str> = ordered.iter().map(|l| l.pack.as_str()).collect();
    let offsets: Vec<i64> = ordered
        .iter()
        .map(|l| i64::try_from(l.offset).map_err(invalid))
        .collect::<Result<_>>()?;
    let lens: Vec<i32> = ordered
        .iter()
        .map(|l| match i32::try_from(l.len) {
            Ok(n) if n > 0 => Ok(n),
            _ => Err(Error::Invalid("len must be 1..2^31".into())),
        })
        .collect::<Result<_>>()?;
    let changed = sqlx::query(
        "insert into dwfs.locations (org_id, id, pack_id, \"offset\", len) \
         select $1, * from unnest($2::bytea[], $3::text[], $4::int8[], $5::int4[]) \
         on conflict (org_id, id) do update \
             set pack_id = excluded.pack_id, \"offset\" = excluded.\"offset\", len = excluded.len \
           where (dwfs.locations.pack_id, dwfs.locations.\"offset\", dwfs.locations.len) = \
                 (excluded.pack_id, excluded.\"offset\", excluded.len) \
              or exists (select from dwfs.packs p where p.org_id = dwfs.locations.org_id \
                          and p.id = dwfs.locations.pack_id and p.state <> 'live')",
    )
    .bind(l.org)
    .bind(&ids)
    .bind(&pack_ids)
    .bind(&offsets)
    .bind(&lens)
    .execute(&mut *tx)
    .await?
    .rows_affected();
    if changed != ordered.len() as u64 {
        return Err(Error::Conflict(
            "an object already has a different live location".into(),
        ));
    }
    tx.commit().await?;
    Ok(())
}

/// Most IDs one lookup takes.
pub const MAX_LOOKUP: usize = 50_000;

/// `LookupLocations` in the lease's org: only IDs in live packs (§13.12), so
/// a runner never dedups against a pack GC may delete.
pub async fn lookup_locations(
    conn: &mut PgConnection,
    runner: &str,
    lease: Uuid,
    ids: &[ObjectId],
) -> Result<Vec<Location>> {
    if ids.len() > MAX_LOOKUP {
        return Err(Error::Invalid(format!(
            "at most {MAX_LOOKUP} IDs per lookup"
        )));
    }
    let l = held_lease(conn, runner, lease, false).await?;
    lookup(conn, l.org, ids).await
}

pub(crate) async fn lookup(
    conn: &mut PgConnection,
    org: Uuid,
    ids: &[ObjectId],
) -> Result<Vec<Location>> {
    let raw: Vec<Vec<u8>> = ids.iter().map(|i| i.0.to_vec()).collect();
    let rows: Vec<(Vec<u8>, String, i64, i32)> = sqlx::query_as(
        "select l.id, l.pack_id, l.\"offset\", l.len from dwfs.locations l \
         join dwfs.packs p on p.org_id = l.org_id and p.id = l.pack_id \
         where l.org_id = $1 and l.id = any($2) and p.state = 'live'",
    )
    .bind(org)
    .bind(&raw)
    .fetch_all(conn)
    .await?;
    Ok(rows
        .into_iter()
        .map(|(id, pack, offset, len)| Location {
            id: ObjectId::from_slice(&id).expect("32-byte ID"),
            pack: pack.try_into().expect("valid pack ID"),
            offset: offset as u64,
            len: len as u32,
        })
        .collect())
}

/// `PutRetainSet` (§13.11): a publication at or below the stored `seq` is
/// rejected.
pub async fn put_retain_set(
    conn: &mut PgConnection,
    workspace: Uuid,
    publisher: &str,
    seq: i64,
    snapshots: &[SnapshotId],
) -> Result<()> {
    let ids: Vec<&str> = snapshots.iter().map(SnapshotId::as_str).collect();
    let done = sqlx::query(
        "insert into dwfs.retain_sets (workspace_id, publisher, seq, snapshot_ids) values ($1, $2, $3, $4) \
         on conflict (workspace_id, publisher) do update \
             set seq = excluded.seq, snapshot_ids = excluded.snapshot_ids, updated_at = now() \
           where dwfs.retain_sets.seq < excluded.seq",
    )
    .bind(workspace)
    .bind(publisher)
    .bind(seq)
    .bind(&ids)
    .execute(conn)
    .await?
    .rows_affected();
    if done == 0 {
        return Err(Error::Conflict(format!(
            "seq {seq} isn't above the stored one"
        )));
    }
    Ok(())
}

/// Grant check for calls about a workspace that aren't under a lease.
pub async fn require_grant(conn: &mut PgConnection, workspace: Uuid, runner: &str) -> Result<()> {
    check_grant(conn, workspace, runner, LeaseMode::Ro).await
}

/// A pin is a retention root until unpinned (§13.11). `owner` is a subject
/// (`user:<id>`, `runner:<endpoint>`).
pub async fn pin(
    conn: &mut PgConnection,
    snapshot: &SnapshotId,
    owner: &str,
    note: Option<&str>,
) -> Result<()> {
    let mut tx = conn.begin().await?;
    // GC chooses its roots before sweeping packs. Serialize creation of a new
    // retention root with that whole pass, then recheck that its data survived.
    sqlx::query("select pg_advisory_xact_lock_shared($1)")
        .bind(crate::gc::GC_LOCK)
        .execute(&mut *tx)
        .await?;
    get_snapshot(&mut tx, snapshot).await?;
    retained(&mut tx, snapshot).await?;
    sqlx::query(
        "insert into dwfs.pins (snapshot_id, owner, note) values ($1, $2, $3) \
         on conflict (snapshot_id, owner) do update set note = excluded.note",
    )
    .bind(snapshot.as_str())
    .bind(owner)
    .bind(note)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(())
}

pub async fn unpin(conn: &mut PgConnection, snapshot: &SnapshotId, owner: &str) -> Result<bool> {
    Ok(
        sqlx::query("delete from dwfs.pins where snapshot_id = $1 and owner = $2")
            .bind(snapshot.as_str())
            .bind(owner)
            .execute(conn)
            .await?
            .rows_affected()
            == 1,
    )
}

/// Usage as of the last GC pass, for a workspace or (without one) its org.
pub async fn usage(
    conn: &mut PgConnection,
    org: Uuid,
    workspace: Option<Uuid>,
) -> Result<Option<Usage>> {
    let row: Option<(i64, i64, i64, OffsetDateTime)> = sqlx::query_as(
        "select referenced_bytes, exclusive_bytes, tombstoned_bytes, computed_at from dwfs.usage \
         where org_id = $1 and workspace_id is not distinct from $2",
    )
    .bind(org)
    .bind(workspace)
    .fetch_optional(conn)
    .await?;
    Ok(row.map(|(r, e, t, at)| Usage {
        org,
        workspace,
        referenced_bytes: r,
        exclusive_bytes: e,
        tombstoned_bytes: t,
        computed_at: at,
    }))
}

pub async fn workspace_org(conn: &mut PgConnection, workspace: Uuid) -> Result<(Uuid, Uuid)> {
    let row: Option<(Uuid, Uuid)> =
        sqlx::query_as("select org_id, lineage_id from dwfs.workspaces where id = $1")
            .bind(workspace)
            .fetch_optional(conn)
            .await?;
    row.ok_or(Error::NotFound("workspace"))
}
