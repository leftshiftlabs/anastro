#![allow(dead_code)]

use std::time::Duration;

use anastro_api_types::dwfs::{CommitOutcome, LeaseMode};
use anastro_db::Db;
use anastro_dwfs_engine::crypto::{Key32, MetaKeys};
use anastro_dwfs_engine::snapshot::{BlockDelta, NodeRef, RefManifest, RootRef, SnapshotBody};
use dwfs_control::catalog::{self, Commit, Lease, LeaseTiming, Location, NewWorkspace, Target};
use dwfs_control::format::{EntryKind, encode_pack};
use dwfs_control::ids::{ObjectId, PackId, SnapshotId, pack_key, snapshot_key};
use dwfs_control::store::MemoryStore;
use time::OffsetDateTime;
use uuid::Uuid;

pub const TIMING: LeaseTiming = LeaseTiming {
    ttl: Duration::from_secs(60),
    renew_every: Duration::from_secs(15),
    pause_after: Duration::from_secs(30),
};

pub fn oid(n: u32) -> ObjectId {
    let mut b = [0u8; 32];
    b[..4].copy_from_slice(&n.to_be_bytes());
    ObjectId(b)
}

pub fn long_ago() -> OffsetDateTime {
    OffsetDateTime::now_utc() - time::Duration::days(60)
}

pub async fn org(db: &Db) -> Uuid {
    let id = Uuid::new_v4();
    sqlx::query("insert into auth.orgs (id, name) values ($1, $2)")
        .bind(id)
        .bind(format!("org-{id}"))
        .execute(db.pool())
        .await
        .unwrap();
    id
}

pub async fn workspace(db: &Db, org: Uuid, runners: &[&str]) -> NewWorkspace {
    let mut conn = db.write().await.unwrap();
    let ws = catalog::create_workspace(&mut conn, org, "ws")
        .await
        .unwrap();
    for r in runners {
        catalog::grant(&mut conn, ws.workspace, r, LeaseMode::Rw, None)
            .await
            .unwrap();
    }
    ws
}

pub async fn acquire(db: &Db, runner: &str, branch: Uuid) -> catalog::Result<Lease> {
    let mut conn = db.write().await.unwrap();
    catalog::acquire_lease(
        &mut conn,
        runner,
        &Target::Branch(branch),
        LeaseMode::Rw,
        TIMING,
    )
    .await
}

/// Upload a pack holding `ids` (as if at `at`) and register its locations.
pub async fn upload_pack(
    db: &Db,
    store: &MemoryStore,
    lease: &Lease,
    ids: &[ObjectId],
    at: OffsetDateTime,
) -> PackId {
    let data: Vec<Vec<u8>> = ids.iter().map(|i| i.0.repeat(4)).collect();
    let entries: Vec<(ObjectId, EntryKind, &[u8])> = ids
        .iter()
        .zip(&data)
        .map(|(i, d)| (*i, EntryKind::Block, d.as_slice()))
        .collect();
    let (pack, bytes, index) = encode_pack(&entries);
    store.insert_at(&pack_key(lease.org, &pack), bytes, at);
    let locations: Vec<Location> = index
        .iter()
        .map(|e| Location {
            id: e.id,
            pack: pack.clone(),
            offset: e.offset,
            len: e.len,
        })
        .collect();
    let mut conn = db.write().await.unwrap();
    catalog::register_locations(&mut conn, store, &lease.runner, lease.id, &locations)
        .await
        .unwrap();
    sqlx::query("update dwfs.packs set written_at = $3 where org_id = $1 and id = $2")
        .bind(lease.org)
        .bind(pack.as_str())
        .bind(at)
        .execute(db.pool())
        .await
        .unwrap();
    pack
}

/// A snapshot object as the engine writes it, whose manifest adds `added`
/// and removes `removed` as tree nodes, and changes `blocks` by their counts.
pub fn snapshot_object(
    parent: Option<&SnapshotId>,
    epoch: i64,
    added: &[ObjectId],
    removed: &[ObjectId],
    blocks: &[(ObjectId, i64)],
) -> (SnapshotId, Vec<u8>) {
    let manifest = RefManifest {
        nodes_added: added
            .iter()
            .map(|i| NodeRef {
                id: anastro_dwfs_engine::ids::NodeId(i.0),
                len: 128,
            })
            .collect(),
        nodes_removed: removed
            .iter()
            .map(|i| anastro_dwfs_engine::ids::NodeId(i.0))
            .collect(),
        blocks: blocks
            .iter()
            .map(|(i, refs)| BlockDelta {
                id: anastro_dwfs_engine::ids::BlockId(i.0),
                len: 128,
                refs: *refs,
            })
            .collect(),
        packs: Vec::new(),
    };
    // A fresh root, so every call is a new snapshot.
    let mut root = [0u8; 32];
    root[..16].copy_from_slice(Uuid::new_v4().as_bytes());
    let body = SnapshotBody {
        root: RootRef {
            id: anastro_dwfs_engine::ids::NodeId(root),
            loc: None,
        },
        next_ino: 2,
        sealed_at_ns: 0,
        org: Uuid::nil(),
        lineage: Uuid::nil(),
        branch: None,
        prefetch: Vec::new(),
    };
    let parent = parent.map(|p| p.as_str().parse().unwrap());
    let meta = MetaKeys::new(&Key32::from_bytes([7; 32]));
    let (id, bytes) =
        anastro_dwfs_engine::snapshot::build(&meta, parent, epoch as u64, &manifest, &body);
    (id.to_hex().parse().unwrap(), bytes)
}

/// Seal a snapshot object, upload it and commit it.
pub async fn commit(
    db: &Db,
    store: &MemoryStore,
    lease: &Lease,
    parent: Option<&SnapshotId>,
    added: &[ObjectId],
    removed: &[ObjectId],
) -> (SnapshotId, CommitOutcome) {
    let (id, bytes) = snapshot_object(parent, lease.epoch, added, removed, &[]);
    let key = snapshot_key(lease.org, &id);
    store.insert_at(&key, bytes, long_ago());
    let mut conn = db.write().await.unwrap();
    let r = catalog::commit_snapshot(
        &mut conn,
        &lease.runner,
        &Commit {
            lease: lease.id,
            expected_parent: parent.cloned(),
            epoch: lease.epoch,
            snapshot: id.clone(),
            manifest_key: key,
            format_version: "1.0".into(),
        },
        store,
        None,
    )
    .await
    .unwrap();
    (id, r.outcome)
}

pub async fn portable(db: &Db, store: &MemoryStore, lease: &Lease, id: &SnapshotId) {
    let mut conn = db.write().await.unwrap();
    catalog::mark_portable(&mut conn, &lease.runner, lease.id, id, store)
        .await
        .unwrap();
}
