//! GC over what runners actually write (§13.12): real engine volumes seal,
//! upload and commit random histories with deduplicated blocks; GC passes
//! (with `grace` and `delete_after` at zero, and repacking) run in between;
//! after each, every retained snapshot mounts fresh, read-only, from the
//! store alone and reads back exactly what was written.

mod common;

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;
use std::time::Duration;

use anastro_api_types::dwfs::CommitOutcome;
use anastro_db::Db;
use anastro_dwfs_engine::crypto::{Key32, VolumeKeys};
use anastro_dwfs_engine::ids::{EntryId, Location as ELocation, PackId as EPackId};
use anastro_dwfs_engine::model::{Kind, ROOT_INO};
use anastro_dwfs_engine::pack::PackSize;
use anastro_dwfs_engine::remote::{LocationIndex, Remote};
use anastro_dwfs_engine::volume::CacheLimits;
use anastro_dwfs_engine::{Mode, Owner, Volume, VolumeOptions};
use common::*;
use dwfs_control::catalog::{self, Commit, Location};
use dwfs_control::gc::{self, GcOptions};
use dwfs_control::ids::{ObjectId, SnapshotId, snapshot_key};
use dwfs_control::repack::RepackPolicy;
use dwfs_control::store::LocalStore;
use proptest::prelude::*;
use proptest::strategy::ValueTree;
use proptest::test_runner::{Config, TestRunner};
use sqlx::PgPool;
use uuid::Uuid;

const BLOCK: usize = 64 << 10;
const FILES: u8 = 5;

#[derive(Debug, Clone)]
enum Op {
    /// A file of whole blocks from a small pool (so blocks repeat across
    /// files and within one), plus a tail.
    Write(u8, Vec<u8>, u8),
    Delete(u8),
    Checkpoint,
    Gc,
}

fn op() -> impl Strategy<Value = Op> {
    prop_oneof![
        5 => (0..FILES, prop::collection::vec(0u8..4, 0..7), any::<u8>())
            .prop_map(|(f, b, t)| Op::Write(f, b, t)),
        1 => (0..FILES).prop_map(Op::Delete),
        3 => Just(Op::Checkpoint),
        1 => Just(Op::Gc),
    ]
}

fn contents(blocks: &[u8], tail: u8) -> Vec<u8> {
    let mut out = Vec::new();
    for b in blocks {
        out.extend(std::iter::repeat_n(*b + 1, BLOCK));
    }
    out.extend(std::iter::repeat_n(tail, usize::from(tail) * 37));
    out
}

type Files = BTreeMap<Vec<u8>, Vec<u8>>;

/// The location index as GC left it, for readers whose pack hints went stale.
struct Index(HashMap<[u8; 32], (EPackId, u64, u32)>);

impl LocationIndex for Index {
    fn lookup(&self, ids: &[EntryId]) -> anastro_dwfs_engine::Result<Vec<Option<ELocation>>> {
        Ok(ids
            .iter()
            .map(|e| {
                self.0.get(&e.id).map(|(pack_id, offset, len)| ELocation {
                    kind: e.kind,
                    id: e.id,
                    pack_id: *pack_id,
                    offset: *offset,
                    len: *len,
                })
            })
            .collect())
    }
}

struct Env {
    dir: tempfile::TempDir,
    org: Uuid,
    lineage: Uuid,
    lmk: Key32,
    ock: Key32,
    rt: tokio::runtime::Runtime,
}

impl Env {
    fn remote(&self) -> Remote {
        Remote::local(
            &self.dir.path().join("bucket"),
            self.org,
            self.rt.handle().clone(),
        )
        .unwrap()
    }

    fn opts(&self, state: &str, mode: Mode, base: Option<SnapshotId>) -> VolumeOptions {
        let rw = matches!(mode, Mode::ReadWrite { .. });
        VolumeOptions {
            state_dir: self.dir.path().join(state),
            org: self.org,
            lineage: self.lineage,
            mode,
            base: base.map(|b| b.as_str().parse().unwrap()),
            keys: VolumeKeys::new(&self.lmk, rw.then_some(&self.ock)),
            remote: Some(self.remote()),
            locations: None,
            pack_size: PackSize {
                target: 100_000,
                max: 200_000,
            },
            cache: CacheLimits {
                memory_bytes: 1 << 20,
                disk_bytes: 16 << 20,
            },
            owner: Owner::default(),
            compact_journal_at: 4096,
        }
    }
}

fn write(v: &Volume, name: &[u8], data: &[u8]) {
    if v.lookup(ROOT_INO, name).is_ok() {
        v.unlink(ROOT_INO, name).unwrap();
    }
    let a = v.create(ROOT_INO, name, Kind::File, 0o644).unwrap();
    if !data.is_empty() {
        v.write(a.ino, 0, data).unwrap();
    }
}

fn read_tree(v: &Volume) -> Files {
    let mut out = Files::new();
    for e in v.readdir(ROOT_INO, None, 1000).unwrap() {
        let size = v.getattr(e.ino).unwrap().size;
        let mut data = Vec::new();
        while (data.len() as u64) < size {
            let chunk = v.read(e.ino, data.len() as u64, 1 << 20).unwrap();
            assert!(!chunk.is_empty());
            data.extend(chunk);
        }
        out.insert(e.name, data);
    }
    out
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn gc_keeps_what_engine_snapshots_reach(pool: PgPool) {
    let db = Db::from(pool);
    let opts = GcOptions {
        grace: Duration::ZERO,
        delete_after: Duration::ZERO,
        orphan_retention: Duration::ZERO,
        history_keep_last: 2,
        history_keep_age: Duration::ZERO,
        repack: Some(RepackPolicy {
            min_live_ratio: 0.5,
            small_below: 1 << 20,
            small_older_than: Duration::ZERO,
            target: 400_000,
        }),
        extra_roots: Vec::new(),
    };
    let mut runner = TestRunner::new(Config {
        cases: 6,
        ..Config::default()
    });
    let strategy = prop::collection::vec(op(), 10..40);
    let mut collected = 0usize;
    let mut repacked = 0usize;
    for case in 0..6 {
        let mut ops = strategy.new_tree(&mut runner).unwrap().current();
        ops.push(Op::Checkpoint);
        ops.push(Op::Gc);
        let org = org(&db).await;
        let ws = workspace(&db, org, &["r"]).await;
        let lease = acquire(&db, "r", ws.branch).await.unwrap();
        let env = Arc::new(Env {
            dir: tempfile::tempdir().unwrap(),
            org,
            lineage: ws.lineage,
            lmk: Key32::generate(),
            ock: Key32::generate(),
            rt: tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .enable_all()
                .build()
                .unwrap(),
        });
        let store = LocalStore::new(env.dir.path().join("bucket"));
        let rw = {
            let env = env.clone();
            let epoch = lease.epoch as u64;
            let branch = ws.branch;
            tokio::task::spawn_blocking(move || {
                Arc::new(
                    Volume::mount(env.opts("rw", Mode::ReadWrite { branch, epoch }, None)).unwrap(),
                )
            })
            .await
            .unwrap()
        };
        let mut live = Files::new();
        let mut snapshots: HashMap<SnapshotId, Files> = HashMap::new();
        let mut head: Option<SnapshotId> = None;

        for op in &ops {
            match op {
                Op::Write(f, blocks, tail) => {
                    let name = format!("f{f}").into_bytes();
                    let data = contents(blocks, *tail);
                    write(&rw, &name, &data);
                    live.insert(name, data);
                }
                Op::Delete(f) => {
                    let name = format!("f{f}").into_bytes();
                    if live.remove(&name).is_some() {
                        rw.unlink(ROOT_INO, &name).unwrap();
                    }
                }
                Op::Checkpoint => {
                    let sealed = rw.checkpoint().unwrap();
                    if sealed.unchanged {
                        continue;
                    }
                    let id: SnapshotId = sealed.snapshot_id.to_hex().parse().unwrap();
                    let up = rw
                        .store()
                        .upload(&sealed.snapshot_id, &env.remote())
                        .await
                        .unwrap();
                    let mut locations: Vec<Location> = up
                        .locations
                        .iter()
                        .map(|l| Location {
                            id: ObjectId(l.id),
                            pack: l.pack_id.to_hex().parse().unwrap(),
                            offset: l.offset,
                            len: l.len,
                        })
                        .collect();
                    let mut conn = db.write().await.unwrap();
                    let ids: Vec<ObjectId> = locations.iter().map(|location| location.id).collect();
                    let existing = catalog::lookup_locations(&mut conn, "r", lease.id, &ids)
                        .await
                        .unwrap();
                    let existing: std::collections::HashSet<ObjectId> =
                        existing.into_iter().map(|location| location.id).collect();
                    locations.retain(|location| !existing.contains(&location.id));
                    if !locations.is_empty() {
                        catalog::register_locations(&mut conn, &store, "r", lease.id, &locations)
                            .await
                            .unwrap();
                    }
                    let r = catalog::commit_snapshot(
                        &mut conn,
                        "r",
                        &Commit {
                            lease: lease.id,
                            expected_parent: head.clone(),
                            epoch: lease.epoch,
                            snapshot: id.clone(),
                            manifest_key: snapshot_key(org, &id),
                            format_version: "1.0".into(),
                        },
                        &store,
                        None,
                    )
                    .await
                    .unwrap();
                    assert_eq!(r.outcome, CommitOutcome::Ok);
                    catalog::mark_portable(&mut conn, "r", lease.id, &id, &store)
                        .await
                        .unwrap();
                    snapshots.insert(id.clone(), live.clone());
                    head = Some(id);
                }
                Op::Gc => {
                    let report = gc::run_once(&db, &store, &opts).await.unwrap();
                    for o in &report.orgs {
                        assert!(o.errors.is_empty(), "{:?}", o.errors);
                        collected += o.deleted_packs.len();
                        repacked += o.repacked.len();
                    }
                    check(&db, &env, &opts, &snapshots, case).await;
                }
            }
        }
        // Its runtime can't be dropped on this one.
        drop(rw);
        tokio::task::spawn_blocking(move || drop(env))
            .await
            .unwrap();
    }
    // The histories exercised collection and repacking, not just marking.
    assert!(collected > 0 && repacked > 0, "{collected} {repacked}");
}

/// Every retention root reads back as written, from a fresh mount.
async fn check(
    db: &Db,
    env: &Arc<Env>,
    opts: &GcOptions,
    snapshots: &HashMap<SnapshotId, Files>,
    case: usize,
) {
    let mut conn = db.read().await.unwrap();
    let roots = gc::roots(&mut conn, env.org, opts).await.unwrap();
    let rows: Vec<(Vec<u8>, String, i64, i32)> =
        sqlx::query_as("select id, pack_id, \"offset\", len from dwfs.locations where org_id = $1")
            .bind(env.org)
            .fetch_all(&mut *conn)
            .await
            .unwrap();
    drop(conn);
    let index = Arc::new(Index(
        rows.into_iter()
            .map(|(id, pack, off, len)| {
                (
                    id.try_into().unwrap(),
                    (pack.parse().unwrap(), off as u64, len as u32),
                )
            })
            .collect(),
    ));
    for (n, root) in roots.iter().enumerate() {
        let id: SnapshotId = root.parse().unwrap();
        let want = snapshots[&id].clone();
        let env = env.clone();
        let index = index.clone();
        let got = tokio::task::spawn_blocking(move || {
            let mut o = env.opts(
                &format!("ro-{}-{n}", Uuid::new_v4()),
                Mode::ReadOnly,
                Some(id),
            );
            o.locations = Some(index);
            read_tree(&Volume::mount(o).unwrap())
        })
        .await
        .unwrap();
        assert_eq!(got, want, "case {case}: root {root}");
    }
}
