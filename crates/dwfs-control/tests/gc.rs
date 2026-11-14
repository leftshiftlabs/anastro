mod common;

use std::time::Duration;

use anastro_api_types::dwfs::{AdoptOutcome, CommitOutcome, SnapshotState};
use anastro_db::Db;
use common::*;
use dwfs_control::catalog;
use dwfs_control::format::{EntryKind, encode_pack};
use dwfs_control::gc::{self, GcOptions};
use dwfs_control::ids::{pack_key, snapshot_key};
use dwfs_control::repack::RepackPolicy;
use dwfs_control::restore;
use dwfs_control::store::{MemoryStore, ObjectStore};
use sqlx::PgPool;
use time::OffsetDateTime;

const DELETE_AFTER: Duration = Duration::from_millis(300);

async fn wait_out_delete_after() {
    tokio::time::sleep(DELETE_AFTER + Duration::from_millis(100)).await;
}

fn now_opts() -> GcOptions {
    GcOptions {
        grace: Duration::ZERO,
        delete_after: DELETE_AFTER,
        orphan_retention: Duration::from_secs(3600),
        history_keep_last: 1,
        history_keep_age: Duration::ZERO,
        repack: None,
        extra_roots: Vec::new(),
    }
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn pins_wait_for_collection_and_recheck_retention(pool: PgPool) {
    let db = Db::from(pool.clone());
    let store = MemoryStore::new();
    let org = org(&db).await;
    let ws = workspace(&db, org, &["a"]).await;
    let lease = acquire(&db, "a", ws.branch).await.unwrap();
    let pack = upload_pack(&db, &store, &lease, &[oid(1)], long_ago()).await;
    let (snapshot, _) = commit(&db, &store, &lease, None, &[oid(1)], &[]).await;
    portable(&db, &store, &lease, &snapshot).await;
    let mut collector = pool.acquire().await.unwrap();
    catalog::retire_branch(&mut collector, ws.branch)
        .await
        .unwrap();
    sqlx::query("select pg_advisory_lock($1)")
        .bind(gc::GC_LOCK)
        .execute(&mut *collector)
        .await
        .unwrap();
    let (ready, started) = tokio::sync::oneshot::channel();
    let pool_for_pin = pool.clone();
    let snapshot_for_pin = snapshot.clone();
    let pin = tokio::spawn(async move {
        let mut conn = pool_for_pin.acquire().await.unwrap();
        let pid: i32 = sqlx::query_scalar("select pg_backend_pid()")
            .fetch_one(&mut *conn)
            .await
            .unwrap();
        ready.send(pid).unwrap();
        catalog::pin(&mut conn, &snapshot_for_pin, "user:test", None).await
    });
    let pid = started.await.unwrap();
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            let waiting: bool = sqlx::query_scalar("select exists(select from pg_locks where pid=$1 and locktype='advisory' and not granted)")
                .bind(pid).fetch_one(&mut *collector).await.unwrap();
            if waiting { break; }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }).await.expect("pin must wait for the collection pass");
    // Emulate the collector retiring this root while the pin is waiting.
    sqlx::query("update dwfs.snapshots set unreferenced_at=now() where id=$1")
        .bind(snapshot.as_str())
        .execute(&mut *collector)
        .await
        .unwrap();
    sqlx::query("select pg_advisory_unlock($1)")
        .bind(gc::GC_LOCK)
        .execute(&mut *collector)
        .await
        .unwrap();
    assert!(matches!(
        pin.await.unwrap(),
        Err(catalog::Error::Conflict(_))
    ));
    let count: i64 = sqlx::query_scalar("select count(*) from dwfs.pins")
        .fetch_one(&mut *collector)
        .await
        .unwrap();
    assert_eq!(
        count, 0,
        "a failed pin must not claim to preserve collected data"
    );

    // A pin completed before the next collection is included in its roots.
    sqlx::query("update dwfs.snapshots set unreferenced_at=null where id=$1")
        .bind(snapshot.as_str())
        .execute(&mut *collector)
        .await
        .unwrap();
    catalog::pin(&mut collector, &snapshot, "user:test", None)
        .await
        .unwrap();
    drop(collector);
    let report = gc::run_once(&db, &store, &now_opts()).await.unwrap();
    assert_eq!(report.orgs[0].live_snapshots, 1);
    assert!(store.contains(&pack_key(org, &pack)));
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn marks_tombstones_then_deletes(pool: PgPool) {
    let db = Db::from(pool);
    let store = MemoryStore::new();
    let org = org(&db).await;
    let ws = workspace(&db, org, &["a"]).await;
    let a = acquire(&db, "a", ws.branch).await.unwrap();
    let p1 = upload_pack(&db, &store, &a, &[oid(1), oid(2)], long_ago()).await;
    let (s1, _) = commit(&db, &store, &a, None, &[oid(1), oid(2)], &[]).await;
    portable(&db, &store, &a, &s1).await;
    let p2 = upload_pack(&db, &store, &a, &[oid(3)], long_ago()).await;
    let (s2, _) = commit(&db, &store, &a, Some(&s1), &[oid(3)], &[oid(1)]).await;
    // Uploaded for a snapshot that never committed.
    let junk = upload_pack(&db, &store, &a, &[oid(9)], long_ago()).await;
    // Uploaded just now: grace protects it.
    let fresh = upload_pack(&db, &store, &a, &[oid(10)], OffsetDateTime::now_utc()).await;
    let opts = GcOptions {
        grace: Duration::from_secs(3600),
        ..now_opts()
    };

    let r = gc::run_once(&db, &store, &opts).await.unwrap();
    let o = &r.orgs[0];
    assert_eq!((o.snapshots, o.live_snapshots, o.manifests_read), (2, 1, 2));
    assert_eq!(o.live_objects, 2, "oid 2 and 3");
    assert_eq!(o.tombstoned, [junk.to_string()]);
    assert!(o.deleted_packs.is_empty() && !o.deletion_blocked);

    wait_out_delete_after().await;
    let r = gc::run_once(&db, &store, &opts).await.unwrap();
    assert_eq!(r.orgs[0].deleted_packs, [junk.to_string()]);
    for p in [&p1, &p2, &fresh] {
        assert!(store.contains(&pack_key(org, p)), "{p}");
    }
    assert!(!store.contains(&pack_key(org, &junk)));
    let mut conn = db.write().await.unwrap();
    let usage = catalog::usage(&mut conn, org, Some(ws.workspace))
        .await
        .unwrap()
        .unwrap();
    assert_eq!((usage.referenced_bytes, usage.exclusive_bytes), (256, 256));

    // The machine is destroyed: nothing is live, and it all goes.
    catalog::retire_branch(&mut conn, ws.branch).await.unwrap();
    drop(conn);
    gc::run_once(&db, &store, &now_opts()).await.unwrap();
    wait_out_delete_after().await;
    let r = gc::run_once(&db, &store, &now_opts()).await.unwrap();
    let o = &r.orgs[0];
    assert_eq!(o.deleted_snapshots.len(), 2);
    assert_eq!(o.deleted_packs.len(), 3, "{o:?}");
    assert!(store.keys().is_empty(), "{:?}", store.keys());
    let mut conn = db.write().await.unwrap();
    assert!(
        catalog::find_snapshot(&mut conn, &s2)
            .await
            .unwrap()
            .is_none()
    );
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn repacks_sparse_packs(pool: PgPool) {
    let db = Db::from(pool);
    let store = MemoryStore::new();
    let org = org(&db).await;
    let ws = workspace(&db, org, &["a"]).await;
    let a = acquire(&db, "a", ws.branch).await.unwrap();
    let ids = [oid(1), oid(2), oid(3), oid(4)];
    let p1 = upload_pack(&db, &store, &a, &ids, long_ago()).await;
    let (s1, _) = commit(&db, &store, &a, None, &ids, &[]).await;
    commit(&db, &store, &a, Some(&s1), &[], &ids[1..]).await;
    let opts = GcOptions {
        repack: Some(RepackPolicy::default()),
        ..now_opts()
    };
    let r = gc::run_once(&db, &store, &opts).await.unwrap();
    let done = &r.orgs[0].repacked;
    assert_eq!(done.len(), 1, "{r:?}");
    assert_eq!(done[0].old, [p1.to_string()]);
    assert_eq!(done[0].entries, 1);

    let mut conn = db.write().await.unwrap();
    let loc = catalog::lookup_locations(&mut conn, "a", a.id, &[oid(1)])
        .await
        .unwrap();
    assert_eq!(loc[0].pack.to_string(), done[0].new);
    let bytes = store
        .get_range(
            &pack_key(org, &loc[0].pack),
            loc[0].offset,
            loc[0].offset + u64::from(loc[0].len),
        )
        .await
        .unwrap();
    assert_eq!(bytes.as_ref(), oid(1).0.repeat(4).as_slice());
    drop(conn);

    // The superseded pack waits out delete_after, then goes.
    assert!(store.contains(&pack_key(org, &p1)));
    wait_out_delete_after().await;
    let r = gc::run_once(&db, &store, &opts).await.unwrap();
    assert_eq!(r.orgs[0].deleted_packs, [p1.to_string()]);
    assert!(store.contains(&pack_key(org, &loc[0].pack)));
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn restores_fence_reindex_and_adopt(pool: PgPool) {
    let db = Db::from(pool);
    let store = MemoryStore::new();
    let org = org(&db).await;
    let ws = workspace(&db, org, &["a", "b"]).await;
    let a = acquire(&db, "a", ws.branch).await.unwrap();
    upload_pack(&db, &store, &a, &[oid(1)], long_ago()).await;
    let (s1, _) = commit(&db, &store, &a, None, &[oid(1)], &[]).await;
    portable(&db, &store, &a, &s1).await;
    let target = OffsetDateTime::now_utc();

    // Written after the restore's target: in the store, not the catalog.
    let (p2, pack, _) = encode_pack(&[(oid(2), EntryKind::Block, b"two")]);
    store.insert_at(&pack_key(org, &p2), pack, OffsetDateTime::now_utc());
    let (s2, bytes) = snapshot_object(Some(&s1), a.epoch, &[oid(2)], &[], &[]);
    store.insert_at(&snapshot_key(org, &s2), bytes, OffsetDateTime::now_utc());
    // And one whose data never made it.
    let (s3, bytes) = snapshot_object(Some(&s2), a.epoch, &[oid(7)], &[], &[]);
    store.insert_at(&snapshot_key(org, &s3), bytes, long_ago());

    let mut conn = db.write().await.unwrap();
    restore::begin_restore(&mut conn, Some(target))
        .await
        .unwrap();
    assert_eq!(
        restore::state(&mut conn).await.unwrap().reindex_since,
        Some(target)
    );
    drop(conn);
    // Every runner is fenced.
    let (_, out) = commit(&db, &store, &a, Some(&s1), &[oid(5)], &[]).await;
    assert_eq!(out, CommitOutcome::Fenced);

    let r = gc::run_once(&db, &store, &now_opts()).await.unwrap();
    let ri = r.reindex.unwrap();
    assert_eq!(
        (ri.packs_added, ri.locations_added, ri.snapshots_added),
        (1, 1, 1)
    );
    let mut conn = db.write().await.unwrap();
    assert_eq!(restore::state(&mut conn).await.unwrap().reindex_since, None);
    assert_eq!(
        catalog::get_snapshot(&mut conn, &s2).await.unwrap().state,
        SnapshotState::Orphaned
    );
    assert!(r.orgs[0].tombstoned.is_empty(), "the orphan keeps p2 live");
    drop(conn);

    let b = acquire(&db, "b", ws.branch).await.unwrap();
    let missing = restore::adopt_orphan(&db, &store, "b", b.id, &s3)
        .await
        .unwrap();
    assert_eq!(missing.outcome, AdoptOutcome::MissingPacks);
    assert_eq!(missing.missing_objects, [oid(7).to_string()]);

    let ok = restore::adopt_orphan(&db, &store, "b", b.id, &s2)
        .await
        .unwrap();
    assert_eq!(ok.outcome, AdoptOutcome::Ok);
    let mut conn = db.write().await.unwrap();
    assert_eq!(
        catalog::get_branch(&mut conn, ws.branch)
            .await
            .unwrap()
            .head
            .as_ref(),
        Some(&s2)
    );
    let s = catalog::get_snapshot(&mut conn, &s2).await.unwrap();
    assert_eq!((s.state, s.portable), (SnapshotState::Portable, true));
}
