//! The fake host's `dwfsd` (§13.2): workspaces "mounted" in memory, with
//! leases, commits and checkpoint links in the real catalog, so tests see
//! what `apid` and `schedd` do to it. A machine's files are a dirty flag a
//! command sets; a checkpoint of a dirty tree commits a new snapshot (marked
//! Portable at once, as if uploads were instant), and of a clean one answers
//! its head.

use std::collections::HashMap;
use std::sync::Arc;

use anastro_agent_proto::{CheckpointLink, Checkpointed, WorkspaceSpec};
use anastro_api_types::dwfs::{CheckpointLink as Link, CommitOutcome, LeaseMode};
use anastro_db::Db;
use dwfs_control::catalog::{self, Commit, LeaseTiming, LinkWriter, Target};
use dwfs_control::ids::snapshot_key;
use dwfs_control::store::{MemoryStore, ObjectStore};
use dwfs_control::{SnapshotId, format};
use futures::future::BoxFuture;
use sqlx::PgConnection;
use uuid::Uuid;

#[derive(Debug, Clone)]
pub struct FakeMount {
    pub workspace: WorkspaceSpec,
    pub lease: Uuid,
    pub epoch: i64,
    pub head: Option<String>,
    pub dirty: bool,
}

/// Writes links the way `apid`'s writer does: the entry is
/// `<conversation>/<task>` (§14.5).
struct Links;

impl LinkWriter for Links {
    fn write<'a>(
        &'a self,
        conn: &'a mut PgConnection,
        snapshot: &'a SnapshotId,
        link: &'a Link,
    ) -> BoxFuture<'a, Result<(), sqlx::Error>> {
        Box::pin(async move {
            let (conversation, entry) = link
                .entry
                .split_once('/')
                .and_then(|(c, e)| Some((c.parse().ok()?, e.parse().ok()?)))
                .ok_or_else(|| sqlx::Error::Protocol(format!("bad entry {:?}", link.entry)))?;
            anastro_db::threads::link_checkpoint(
                conn,
                link.thread,
                conversation,
                entry,
                link.machine,
                snapshot.as_str(),
            )
            .await
        })
    }
}

#[derive(Clone)]
pub struct Dwfsd {
    pub db: Db,
    pub runner: String,
    pub store: Arc<MemoryStore>,
}

impl Dwfsd {
    /// `PUT /v1/mounts/{machine}`: lease the branch RW and mount its head.
    pub async fn mount(&self, workspace: &WorkspaceSpec) -> anyhow::Result<FakeMount> {
        let mut conn = self.db.write().await?;
        let lease = catalog::acquire_lease(
            &mut conn,
            &self.runner,
            &Target::Branch(workspace.branch),
            LeaseMode::Rw,
            LeaseTiming::default(),
        )
        .await?;
        let head = catalog::get_branch(&mut conn, workspace.branch)
            .await?
            .head
            .map(|h| h.to_string());
        Ok(FakeMount {
            workspace: workspace.clone(),
            lease: lease.id,
            epoch: lease.epoch,
            head,
            dirty: false,
        })
    }

    /// `POST /v1/mounts/{machine}/checkpoint`.
    pub async fn checkpoint(
        &self,
        mount: &mut FakeMount,
        link: Option<&CheckpointLink>,
        seq: u64,
    ) -> anyhow::Result<Result<Checkpointed, String>> {
        let parent = mount.head.clone();
        if !mount.dirty
            && let Some(head) = &parent
        {
            return Ok(Ok(Checkpointed {
                parent: parent.clone(),
                snapshot: head.clone(),
            }));
        }
        let parent_id = parent
            .as_deref()
            .map(str::parse)
            .transpose()
            .map_err(anyhow::Error::msg)?;
        let meta = anastro_dwfs_engine::crypto::MetaKeys::new(
            &anastro_dwfs_engine::crypto::Key32::from_bytes([7; 32]),
        );
        let body = anastro_dwfs_engine::snapshot::SnapshotBody {
            root: anastro_dwfs_engine::snapshot::RootRef {
                id: anastro_dwfs_engine::ids::NodeId(
                    *blake3::hash(format!("{}/{seq}", mount.workspace.branch).as_bytes())
                        .as_bytes(),
                ),
                loc: None,
            },
            next_ino: seq + 2,
            sealed_at_ns: seq as i64,
            org: mount.workspace.org,
            lineage: Uuid::nil(),
            branch: Some(mount.workspace.branch),
            prefetch: Vec::new(),
        };
        let (engine_id, bytes) = anastro_dwfs_engine::snapshot::build(
            &meta,
            parent_id,
            mount.epoch as u64,
            &anastro_dwfs_engine::snapshot::RefManifest::default(),
            &body,
        );
        let id: SnapshotId = engine_id.to_hex().parse().map_err(anyhow::Error::msg)?;
        let key = snapshot_key(mount.workspace.org, &id);
        self.store.put(&key, bytes::Bytes::from(bytes)).await?;
        let link = link.map(|l| Link {
            thread: l.thread,
            entry: l.entry.clone(),
            machine: l.machine,
        });
        let mut conn = self.db.write().await?;
        let committed = catalog::commit_snapshot(
            &mut conn,
            &self.runner,
            &Commit {
                lease: mount.lease,
                expected_parent: parent
                    .as_deref()
                    .map(|p| p.parse())
                    .transpose()
                    .map_err(anyhow::Error::msg)?,
                epoch: mount.epoch,
                snapshot: id.clone(),
                manifest_key: key,
                format_version: format::FORMAT_VERSION.into(),
            },
            self.store.as_ref(),
            link.as_ref().map(|l| (&Links as &dyn LinkWriter, l)),
        )
        .await?;
        if committed.outcome != CommitOutcome::Ok {
            return Ok(Err(format!(
                "{:?}: the lease was fenced",
                committed.outcome
            )));
        }
        catalog::mark_portable(
            &mut conn,
            &self.runner,
            mount.lease,
            &id,
            self.store.as_ref(),
        )
        .await?;
        mount.head = Some(id.to_string());
        mount.dirty = false;
        Ok(Ok(Checkpointed {
            parent,
            snapshot: id.to_string(),
        }))
    }

    /// What `Fs.Diff` and reads need without a mount (§13.11): an RO lease
    /// on the snapshot, under a grant, released at once. The refusal's
    /// status, as `dwfs/1` would answer it.
    pub async fn read_only(&self, snapshot: &str) -> anyhow::Result<Result<(), (u16, String)>> {
        let id: SnapshotId = snapshot.parse().map_err(anyhow::Error::msg)?;
        let mut conn = self.db.write().await?;
        let lease = match catalog::acquire_lease(
            &mut conn,
            &self.runner,
            &Target::Snapshot(id),
            LeaseMode::Ro,
            LeaseTiming::default(),
        )
        .await
        {
            Ok(l) => l,
            Err(e @ catalog::Error::Forbidden(_)) => return Ok(Err((403, e.to_string()))),
            Err(e @ catalog::Error::Conflict(_)) => return Ok(Err((409, e.to_string()))),
            Err(e @ catalog::Error::NotFound(_)) => return Ok(Err((404, e.to_string()))),
            Err(e) => return Err(e.into()),
        };
        catalog::release_lease(&mut conn, &self.runner, lease.id).await?;
        Ok(Ok(()))
    }

    /// `DELETE /v1/mounts/{machine}?checkpoint=true`.
    pub async fn unmount(&self, mut mount: FakeMount, seq: u64) -> anyhow::Result<()> {
        if mount.dirty {
            self.checkpoint(&mut mount, None, seq).await?.ok();
        }
        let mut conn = self.db.write().await?;
        catalog::release_lease(&mut conn, &self.runner, mount.lease).await?;
        Ok(())
    }
}

pub(crate) type Mounts = HashMap<Uuid, FakeMount>;
