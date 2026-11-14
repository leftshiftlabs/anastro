//! Property tests for the DWFS invariants (§16.3): never two RW leases with
//! one epoch, an acknowledged CAS is never lost, no referenced pack is
//! deleted. Random operation sequences run against the real catalog; each
//! case gets its own org in the test's database.

mod common;

use std::collections::{HashMap, HashSet};
use std::time::Duration;

use anastro_api_types::dwfs::CommitOutcome;
use anastro_db::Db;
use common::*;
use dwfs_control::catalog::{self, Lease};
use dwfs_control::gc::{self, GcOptions};
use dwfs_control::ids::{ObjectId, SnapshotId, pack_key};
use dwfs_control::mark::{self, Node};
use dwfs_control::store::MemoryStore;
use proptest::prelude::*;
use proptest::strategy::ValueTree;
use proptest::test_runner::{Config, TestRunner};
use sqlx::PgPool;
use uuid::Uuid;

const RUNNERS: [&str; 3] = ["r0", "r1", "r2"];

#[derive(Debug, Clone)]
enum LeaseOp {
    Acquire(usize),
    Commit(usize, bool),
    Portable(usize),
    Renew(usize),
    Release(usize),
    /// The runner's host goes quiet: its lease runs out.
    Expire(usize),
    /// The scheduler declares a host lost.
    Fence,
}

fn lease_op() -> impl Strategy<Value = LeaseOp> {
    let r = 0..RUNNERS.len();
    prop_oneof![
        3 => r.clone().prop_map(LeaseOp::Acquire),
        6 => (r.clone(), any::<bool>()).prop_map(|(r, stale)| LeaseOp::Commit(r, stale)),
        3 => r.clone().prop_map(LeaseOp::Portable),
        1 => r.clone().prop_map(LeaseOp::Renew),
        1 => r.clone().prop_map(LeaseOp::Release),
        1 => r.prop_map(LeaseOp::Expire),
        1 => Just(LeaseOp::Fence),
    ]
}

fn cases<S: Strategy>(strategy: S, n: u32) -> Vec<S::Value> {
    let mut runner = TestRunner::new(Config {
        cases: n,
        ..Config::default()
    });
    (0..n)
        .map(|_| strategy.new_tree(&mut runner).expect("case").current())
        .collect()
}

#[derive(Default)]
struct Runner {
    lease: Option<Lease>,
    /// The head as this runner last knew it.
    head: Option<SnapshotId>,
    last: Option<SnapshotId>,
}

async fn ancestors(db: &Db, mut at: Option<SnapshotId>) -> HashSet<SnapshotId> {
    let mut conn = db.read().await.unwrap();
    let mut out = HashSet::new();
    while let Some(id) = at {
        at = catalog::get_snapshot(&mut conn, &id).await.unwrap().parent;
        out.insert(id);
    }
    out
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn leases_fence_and_acknowledged_commits_survive(pool: PgPool) {
    let db = Db::from(pool);
    let store = MemoryStore::new();
    for ops in cases(prop::collection::vec(lease_op(), 1..40), 32) {
        let org = org(&db).await;
        let ws = workspace(&db, org, &RUNNERS).await;
        let mut runners: Vec<Runner> = (0..RUNNERS.len()).map(|_| Runner::default()).collect();
        let mut acknowledged: Vec<(SnapshotId, usize)> = Vec::new();
        let mut n = 0u32;

        for op in &ops {
            match *op {
                LeaseOp::Acquire(r) => {
                    if let Ok(l) = acquire(&db, RUNNERS[r], ws.branch).await {
                        runners[r].head = l.snapshot.clone();
                        runners[r].lease = Some(l);
                    }
                }
                LeaseOp::Commit(r, stale) => {
                    let Some(l) = runners[r].lease.clone() else {
                        continue;
                    };
                    n += 1;
                    let parent = if stale {
                        runners[r].last.clone()
                    } else {
                        runners[r].head.clone()
                    };
                    let (id, out) = commit(&db, &store, &l, parent.as_ref(), &[oid(n)], &[]).await;
                    if out == CommitOutcome::Ok {
                        // A fenced writer's CAS always fails: whoever
                        // commits holds the branch's current epoch.
                        let mut conn = db.read().await.unwrap();
                        let b = catalog::get_branch(&mut conn, ws.branch).await.unwrap();
                        assert_eq!(b.epoch, l.epoch, "{ops:?}");
                        assert_eq!(b.head.as_ref(), Some(&id));
                        runners[r].head = Some(id.clone());
                        acknowledged.push((id.clone(), r));
                    }
                    runners[r].last = Some(id);
                }
                LeaseOp::Portable(r) => {
                    if let (Some(l), Some(id)) = (&runners[r].lease, &runners[r].head) {
                        let mut conn = db.write().await.unwrap();
                        let _ =
                            catalog::mark_portable(&mut conn, RUNNERS[r], l.id, id, &store).await;
                    }
                }
                LeaseOp::Renew(r) => {
                    if let Some(l) = &runners[r].lease {
                        let mut conn = db.write().await.unwrap();
                        let _ = catalog::renew_lease(&mut conn, RUNNERS[r], l.id, TIMING).await;
                    }
                }
                LeaseOp::Release(r) => {
                    if let Some(l) = runners[r].lease.take() {
                        let mut conn = db.write().await.unwrap();
                        catalog::release_lease(&mut conn, RUNNERS[r], l.id)
                            .await
                            .unwrap();
                    }
                }
                LeaseOp::Expire(r) => {
                    if let Some(l) = &runners[r].lease {
                        sqlx::query("update dwfs.leases set expires_at = now() where id = $1")
                            .bind(l.id)
                            .execute(db.pool())
                            .await
                            .unwrap();
                    }
                }
                LeaseOp::Fence => {
                    let mut conn = db.write().await.unwrap();
                    catalog::fence_branch(&mut conn, ws.branch).await.unwrap();
                }
            }

            // Never two RW leases with one epoch, and at most one in force.
            let (dupes, live): (i64, i64) = sqlx::query_as(
                "select \
                   (select count(*) from (select epoch from dwfs.leases where branch_id = $1 and mode = 'rw' \
                                          group by epoch having count(*) > 1) d), \
                   (select count(*) from dwfs.leases where branch_id = $1 and mode = 'rw' \
                     and released_at is null and expires_at > now())",
            )
            .bind(ws.branch)
            .fetch_one(db.pool())
            .await
            .unwrap();
            assert_eq!(dupes, 0, "{ops:?}");
            assert!(live <= 1, "{ops:?}");
        }

        // Every acknowledged commit is on the branch, or recoverable as an
        // orphan; and a Portable one is never dropped from the branch.
        let mut conn = db.read().await.unwrap();
        let head = catalog::get_branch(&mut conn, ws.branch)
            .await
            .unwrap()
            .head;
        drop(conn);
        let on_branch = ancestors(&db, head).await;
        let mut conn = db.read().await.unwrap();
        for (id, _) in &acknowledged {
            let s = catalog::get_snapshot(&mut conn, id).await.unwrap();
            assert!(s.committed_at.is_some());
            if s.portable {
                assert!(
                    on_branch.contains(id),
                    "portable {id} left the branch: {ops:?}"
                );
            } else {
                assert!(
                    on_branch.contains(id)
                        || s.state == anastro_api_types::dwfs::SnapshotState::Orphaned,
                    "{id} lost: {ops:?}"
                );
            }
        }
    }
}

#[derive(Debug, Clone)]
enum GcOp {
    /// Commit on branch `b`: add IDs (deduplicated against live locations,
    /// as a runner does) and remove some the head reaches.
    Commit {
        b: usize,
        add: Vec<u8>,
        remove: Vec<prop::sample::Index>,
    },
    Pin(prop::sample::Index),
    Unpin(prop::sample::Index),
    /// Time travel: a new branch from an earlier snapshot.
    Branch(prop::sample::Index),
    Retire(usize),
    Gc,
}

fn gc_op() -> impl Strategy<Value = GcOp> {
    prop_oneof![
        6 => (0..3usize, prop::collection::vec(0u8..30, 0..5), prop::collection::vec(any::<prop::sample::Index>(), 0..3))
            .prop_map(|(b, add, remove)| GcOp::Commit { b, add, remove }),
        1 => any::<prop::sample::Index>().prop_map(GcOp::Pin),
        1 => any::<prop::sample::Index>().prop_map(GcOp::Unpin),
        1 => any::<prop::sample::Index>().prop_map(GcOp::Branch),
        1 => (0..3usize).prop_map(GcOp::Retire),
        3 => Just(GcOp::Gc),
    ]
}

/// ID, parent index, added, removed.
type ModelSnap = (SnapshotId, Option<usize>, Vec<ObjectId>, Vec<ObjectId>);

struct Model {
    snaps: Vec<ModelSnap>,
    index: HashMap<SnapshotId, usize>,
}

impl Model {
    fn reach(&self, id: &SnapshotId) -> HashSet<ObjectId> {
        let nodes: Vec<Node> = self
            .snaps
            .iter()
            .map(|(_, parent, added, removed)| Node {
                parent: *parent,
                changes: added
                    .iter()
                    .map(|i| (*i, 1))
                    .chain(removed.iter().map(|i| (*i, -1)))
                    .collect(),
                ..Node::default()
            })
            .collect();
        mark::reach(&nodes, self.index[id])
    }
}

/// GC deletes with `grace` and `delete_after` at zero (the harshest
/// setting): every pack a retention root reaches must still be in the store.
#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn gc_never_deletes_a_referenced_pack(pool: PgPool) {
    let db = Db::from(pool);
    let opts = GcOptions {
        grace: Duration::ZERO,
        delete_after: Duration::ZERO,
        orphan_retention: Duration::ZERO,
        history_keep_last: 2,
        history_keep_age: Duration::ZERO,
        repack: Some(Default::default()),
        extra_roots: Vec::new(),
    };
    for ops in cases(prop::collection::vec(gc_op(), 1..30), 32) {
        let store = MemoryStore::new();
        let org = org(&db).await;
        let ws = workspace(&db, org, &["r"]).await;
        let mut branches = vec![ws.branch];
        let mut leases: Vec<Option<Lease>> = vec![None];
        let mut model = Model {
            snaps: Vec::new(),
            index: HashMap::new(),
        };

        for op in &ops {
            match op {
                GcOp::Commit { b, add, remove } => {
                    let b = *b % branches.len();
                    let lease = match &leases[b] {
                        Some(l) => l.clone(),
                        None => match acquire(&db, "r", branches[b]).await {
                            Ok(l) => {
                                leases[b] = Some(l.clone());
                                l
                            }
                            Err(_) => continue,
                        },
                    };
                    let mut conn = db.read().await.unwrap();
                    let head = catalog::get_branch(&mut conn, branches[b])
                        .await
                        .unwrap()
                        .head;
                    drop(conn);
                    let reach: Vec<ObjectId> = head
                        .as_ref()
                        .map(|h| model.reach(h).into_iter().collect())
                        .unwrap_or_default();
                    let mut sorted = reach.clone();
                    sorted.sort();
                    let removed: Vec<ObjectId> = if sorted.is_empty() {
                        Vec::new()
                    } else {
                        let mut r: Vec<ObjectId> = remove
                            .iter()
                            .map(|i| sorted[i.index(sorted.len())])
                            .collect();
                        r.sort();
                        r.dedup();
                        r
                    };
                    let mut added: Vec<ObjectId> = add
                        .iter()
                        .map(|n| oid(u32::from(*n)))
                        .filter(|id| !reach.contains(id) || removed.contains(id))
                        .collect();
                    added.sort();
                    added.dedup();
                    let removed: Vec<ObjectId> =
                        removed.into_iter().filter(|r| !added.contains(r)).collect();
                    // Upload what the location index doesn't offer.
                    let mut conn = db.write().await.unwrap();
                    let have: HashSet<ObjectId> =
                        catalog::lookup_locations(&mut conn, "r", lease.id, &added)
                            .await
                            .unwrap()
                            .into_iter()
                            .map(|l| l.id)
                            .collect();
                    drop(conn);
                    let fresh: Vec<ObjectId> = added
                        .iter()
                        .filter(|i| !have.contains(i))
                        .copied()
                        .collect();
                    if !fresh.is_empty() {
                        upload_pack(&db, &store, &lease, &fresh, long_ago()).await;
                    }
                    let (id, out) =
                        commit(&db, &store, &lease, head.as_ref(), &added, &removed).await;
                    if out == CommitOutcome::Ok {
                        let parent = head.as_ref().map(|h| model.index[h]);
                        model.index.insert(id.clone(), model.snaps.len());
                        model.snaps.push((id, parent, added, removed));
                    }
                }
                GcOp::Pin(i) | GcOp::Unpin(i) if !model.snaps.is_empty() => {
                    let id = model.snaps[i.index(model.snaps.len())].0.clone();
                    let mut conn = db.write().await.unwrap();
                    if catalog::find_snapshot(&mut conn, &id)
                        .await
                        .unwrap()
                        .is_none()
                    {
                        continue;
                    }
                    if matches!(op, GcOp::Pin(_)) {
                        // Refused once GC found it unreferenced.
                        match catalog::pin(&mut conn, &id, "user:t", None).await {
                            Ok(()) | Err(catalog::Error::Conflict(_)) => {}
                            Err(e) => panic!("{e}"),
                        }
                    } else {
                        catalog::unpin(&mut conn, &id, "user:t").await.unwrap();
                    }
                }
                GcOp::Branch(i) if !model.snaps.is_empty() => {
                    let id = model.snaps[i.index(model.snaps.len())].0.clone();
                    let mut conn = db.write().await.unwrap();
                    if let Ok(b) = catalog::create_branch(&mut conn, &id, None).await {
                        branches.push(b.id);
                        leases.push(None);
                    }
                }
                GcOp::Retire(b) => {
                    let b = *b % branches.len();
                    let mut conn = db.write().await.unwrap();
                    catalog::retire_branch(&mut conn, branches[b])
                        .await
                        .unwrap();
                    leases[b] = None;
                }
                GcOp::Gc => {
                    gc::run_once(&db, &store, &opts).await.unwrap();
                    check_roots(&db, &store, org, &opts, &model, &ops).await;
                }
                _ => {}
            }
        }
        gc::run_once(&db, &store, &opts).await.unwrap();
        check_roots(&db, &store, org, &opts, &model, &ops).await;
    }
}

async fn check_roots(
    db: &Db,
    store: &MemoryStore,
    org: Uuid,
    opts: &GcOptions,
    model: &Model,
    ops: &[GcOp],
) {
    let mut conn = db.read().await.unwrap();
    let roots = gc::roots(&mut conn, org, opts).await.unwrap();
    for root in roots {
        let id: SnapshotId = root.parse().unwrap();
        for obj in model.reach(&id) {
            let loc: Option<(String,)> =
                sqlx::query_as("select pack_id from dwfs.locations where org_id = $1 and id = $2")
                    .bind(org)
                    .bind(obj.0.to_vec())
                    .fetch_optional(&mut *conn)
                    .await
                    .unwrap();
            let (pack,) =
                loc.unwrap_or_else(|| panic!("{obj} of root {id} lost its location: {ops:?}"));
            assert!(
                store.contains(&pack_key(org, &pack.parse().unwrap())),
                "{obj} of root {id}: pack {pack} deleted: {ops:?}"
            );
        }
    }
}
