mod common;

use std::sync::Arc;

use anastro_api_types::dwfs::{CommitOutcome, LeaseMode, SnapshotState};
use anastro_db::Db;
use async_trait::async_trait;
use bytes::Bytes;
use common::*;
use dwfs_control::catalog::{self, Error, Target};
use dwfs_control::store::{MemoryStore, ObjectMeta, ObjectPage, ObjectStore};
use sqlx::{Connection, PgPool};
use tokio::sync::Barrier;

/// Records the links it's asked to write.
#[derive(Default)]
struct Links(std::sync::Mutex<Vec<(String, anastro_api_types::dwfs::CheckpointLink)>>);

impl catalog::LinkWriter for Links {
    fn write<'a>(
        &'a self,
        _conn: &'a mut sqlx::PgConnection,
        snapshot: &'a dwfs_control::ids::SnapshotId,
        link: &'a anastro_api_types::dwfs::CheckpointLink,
    ) -> futures::future::BoxFuture<'a, Result<(), sqlx::Error>> {
        self.0
            .lock()
            .unwrap()
            .push((snapshot.to_string(), link.clone()));
        Box::pin(async { Ok(()) })
    }
}

/// Holds `HEAD` until the test has made a concurrent catalog change.
struct HeadGate {
    store: Arc<MemoryStore>,
    entered: Barrier,
    resume: Barrier,
}

impl HeadGate {
    fn new(store: Arc<MemoryStore>, callers: usize) -> Arc<Self> {
        Arc::new(Self {
            store,
            entered: Barrier::new(callers + 1),
            resume: Barrier::new(callers + 1),
        })
    }
}

#[async_trait]
impl ObjectStore for HeadGate {
    async fn get_limited(&self, key: &str, max: u64) -> anyhow::Result<Option<Bytes>> {
        self.store.get_limited(key, max).await
    }

    async fn get_range(&self, key: &str, start: u64, end: u64) -> anyhow::Result<Bytes> {
        self.store.get_range(key, start, end).await
    }

    async fn head(&self, key: &str) -> anyhow::Result<Option<ObjectMeta>> {
        let meta = self.store.head(key).await?;
        self.entered.wait().await;
        self.resume.wait().await;
        Ok(meta)
    }

    async fn list_page(
        &self,
        prefix: &str,
        continuation: Option<&str>,
        limit: usize,
    ) -> anyhow::Result<ObjectPage> {
        self.store.list_page(prefix, continuation, limit).await
    }

    async fn put(&self, key: &str, bytes: Bytes) -> anyhow::Result<()> {
        self.store.put(key, bytes).await
    }

    async fn delete(&self, key: &str) -> anyhow::Result<()> {
        self.store.delete(key).await
    }
}

async fn portable_event_count(db: &Db, snapshot: &dwfs_control::ids::SnapshotId) -> i64 {
    sqlx::query_scalar(
        "select count(*) from core.events where type = 'snapshot.portable' and subject = $1",
    )
    .bind(format!("snapshot:{snapshot}"))
    .fetch_one(&mut *db.read().await.unwrap())
    .await
    .unwrap()
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn mark_portable_rejects_a_lease_fenced_during_object_head(pool: PgPool) {
    let db = Db::from(pool);
    let store = Arc::new(MemoryStore::new());
    let org = org(&db).await;
    let ws = workspace(&db, org, &["runner"]).await;
    let lease = acquire(&db, "runner", ws.branch).await.unwrap();
    let (snapshot, _) = commit(&db, &store, &lease, None, &[oid(1)], &[]).await;
    let gate = HeadGate::new(store, 1);

    let marking = {
        let db = db.clone();
        let gate = gate.clone();
        let snapshot = snapshot.clone();
        tokio::spawn(async move {
            catalog::mark_portable(
                &mut db.write().await.unwrap(),
                "runner",
                lease.id,
                &snapshot,
                Some(gate.as_ref()),
            )
            .await
        })
    };
    gate.entered.wait().await;
    catalog::fence_branch(&mut db.write().await.unwrap(), ws.branch)
        .await
        .unwrap();
    gate.resume.wait().await;

    assert!(matches!(marking.await.unwrap(), Err(Error::Fenced)));
    let snapshot_row = catalog::get_snapshot(&mut db.read().await.unwrap(), &snapshot)
        .await
        .unwrap();
    assert_eq!(snapshot_row.state, SnapshotState::Sealed);
    assert!(!snapshot_row.portable);
    assert_eq!(portable_event_count(&db, &snapshot).await, 0);
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn concurrent_mark_portable_calls_emit_one_event(pool: PgPool) {
    let db = Db::from(pool);
    let store = Arc::new(MemoryStore::new());
    let org = org(&db).await;
    let ws = workspace(&db, org, &["runner"]).await;
    let lease = acquire(&db, "runner", ws.branch).await.unwrap();
    let (snapshot, _) = commit(&db, &store, &lease, None, &[oid(1)], &[]).await;
    let gate = HeadGate::new(store, 2);

    let mut calls = Vec::new();
    for _ in 0..2 {
        let db = db.clone();
        let gate = gate.clone();
        let snapshot = snapshot.clone();
        calls.push(tokio::spawn(async move {
            catalog::mark_portable(
                &mut db.write().await.unwrap(),
                "runner",
                lease.id,
                &snapshot,
                Some(gate.as_ref()),
            )
            .await
        }));
    }
    gate.entered.wait().await;
    gate.resume.wait().await;

    let mut changed = Vec::new();
    for call in calls {
        changed.push(call.await.unwrap().unwrap());
    }
    changed.sort_unstable();
    assert_eq!(changed, [false, true]);
    assert_eq!(portable_event_count(&db, &snapshot).await, 1);
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn mark_portable_rejects_snapshot_identity_changed_during_object_head(pool: PgPool) {
    let db = Db::from(pool);
    let store = Arc::new(MemoryStore::new());
    let primary_org = org(&db).await;
    let other_org = org(&db).await;
    let _other_ws = workspace(&db, other_org, &[]).await;
    let ws = workspace(&db, primary_org, &["runner"]).await;
    let lease = acquire(&db, "runner", ws.branch).await.unwrap();
    let (snapshot, _) = commit(&db, &store, &lease, None, &[oid(1)], &[]).await;
    let gate = HeadGate::new(store, 1);

    let marking = {
        let db = db.clone();
        let gate = gate.clone();
        let snapshot = snapshot.clone();
        tokio::spawn(async move {
            catalog::mark_portable(
                &mut db.write().await.unwrap(),
                "runner",
                lease.id,
                &snapshot,
                Some(gate.as_ref()),
            )
            .await
        })
    };
    gate.entered.wait().await;
    sqlx::query(
        "update dwfs.snapshots set org_id = $2, manifest_key = manifest_key || '.replaced' \
         where id = $1",
    )
    .bind(snapshot.as_str())
    .bind(other_org)
    .execute(&mut *db.write().await.unwrap())
    .await
    .unwrap();
    gate.resume.wait().await;

    assert!(matches!(marking.await.unwrap(), Err(Error::Conflict(_))));
    let snapshot_row = catalog::get_snapshot(&mut db.read().await.unwrap(), &snapshot)
        .await
        .unwrap();
    assert_eq!(snapshot_row.state, SnapshotState::Sealed);
    assert!(!snapshot_row.portable);
    assert_eq!(portable_event_count(&db, &snapshot).await, 0);
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn mark_portable_rejects_snapshot_state_changed_during_object_head(pool: PgPool) {
    let db = Db::from(pool);
    let store = Arc::new(MemoryStore::new());
    let org = org(&db).await;
    let ws = workspace(&db, org, &["runner"]).await;
    let lease = acquire(&db, "runner", ws.branch).await.unwrap();
    let (snapshot, _) = commit(&db, &store, &lease, None, &[oid(1)], &[]).await;
    let gate = HeadGate::new(store, 1);

    let marking = {
        let db = db.clone();
        let gate = gate.clone();
        let snapshot = snapshot.clone();
        tokio::spawn(async move {
            catalog::mark_portable(
                &mut db.write().await.unwrap(),
                "runner",
                lease.id,
                &snapshot,
                Some(gate.as_ref()),
            )
            .await
        })
    };
    gate.entered.wait().await;
    sqlx::query("update dwfs.snapshots set state = 'orphaned' where id = $1")
        .bind(snapshot.as_str())
        .execute(&mut *db.write().await.unwrap())
        .await
        .unwrap();
    gate.resume.wait().await;

    assert!(matches!(marking.await.unwrap(), Err(Error::Conflict(_))));
    let snapshot_row = catalog::get_snapshot(&mut db.read().await.unwrap(), &snapshot)
        .await
        .unwrap();
    assert_eq!(snapshot_row.state, SnapshotState::Orphaned);
    assert!(!snapshot_row.portable);
    assert_eq!(portable_event_count(&db, &snapshot).await, 0);
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn mark_portable_rejects_snapshot_owned_by_another_tenant(pool: PgPool) {
    let db = Db::from(pool);
    let store = MemoryStore::new();
    let primary_org = org(&db).await;
    let other_org = org(&db).await;
    let _other_ws = workspace(&db, other_org, &[]).await;
    let ws = workspace(&db, primary_org, &["runner"]).await;
    let lease = acquire(&db, "runner", ws.branch).await.unwrap();
    let (snapshot, _) = commit(&db, &store, &lease, None, &[oid(1)], &[]).await;
    sqlx::query("update dwfs.snapshots set org_id = $2 where id = $1")
        .bind(snapshot.as_str())
        .bind(other_org)
        .execute(&mut *db.write().await.unwrap())
        .await
        .unwrap();

    let result = catalog::mark_portable(
        &mut db.write().await.unwrap(),
        "runner",
        lease.id,
        &snapshot,
        None,
    )
    .await;
    assert!(matches!(result, Err(Error::Forbidden(_))));
    assert_eq!(portable_event_count(&db, &snapshot).await, 0);
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn leases_epochs_and_the_head_cas(pool: PgPool) {
    let db = Db::from(pool);
    let store = MemoryStore::new();
    let org = org(&db).await;
    let ws = workspace(&db, org, &["a", "b"]).await;

    let a = acquire(&db, "a", ws.branch).await.unwrap();
    assert_eq!((a.epoch, a.snapshot.clone()), (1, None));
    assert!(matches!(
        acquire(&db, "b", ws.branch).await,
        Err(Error::LeaseHeld { .. })
    ));
    assert!(matches!(
        acquire(&db, "stranger", ws.branch).await,
        Err(Error::Forbidden(_))
    ));

    let (s1, out) = commit(&db, &store, &a, None, &[oid(1)], &[]).await;
    assert_eq!(out, CommitOutcome::Ok);
    // A retry of an acknowledged commit is still ok.
    let (_, again) = {
        let mut conn = db.write().await.unwrap();
        let r = catalog::commit_snapshot(
            &mut conn,
            "a",
            &catalog::Commit {
                lease: a.id,
                expected_parent: None,
                epoch: a.epoch,
                snapshot: s1.clone(),
                manifest_key: dwfs_control::ids::snapshot_key(org, &s1),
                format_version: "1.0".into(),
            },
            None,
        )
        .await
        .unwrap();
        (r.head, r.outcome)
    };
    assert_eq!(again, CommitOutcome::Ok);

    // A checkpoint that changed nothing commits the head again, with its link.
    let links = Links::default();
    let link = anastro_api_types::dwfs::CheckpointLink {
        thread: uuid::Uuid::new_v4(),
        entry: "c/9".into(),
        machine: uuid::Uuid::new_v4(),
    };
    {
        let mut conn = db.write().await.unwrap();
        let r = catalog::commit_snapshot(
            &mut conn,
            "a",
            &catalog::Commit {
                lease: a.id,
                expected_parent: Some(s1.clone()),
                epoch: a.epoch,
                snapshot: s1.clone(),
                manifest_key: dwfs_control::ids::snapshot_key(org, &s1),
                format_version: "1.0".into(),
            },
            Some((&links, &link)),
        )
        .await
        .unwrap();
        assert_eq!(r.outcome, CommitOutcome::Ok);
    }
    assert_eq!(*links.0.lock().unwrap(), [(s1.to_string(), link)]);

    let (s2, out) = commit(&db, &store, &a, Some(&s1), &[oid(2)], &[]).await;
    assert_eq!(out, CommitOutcome::Ok);
    // A stale parent conflicts, and the snapshot is kept as Orphaned.
    let (s3, out) = commit(&db, &store, &a, Some(&s1), &[oid(3)], &[]).await;
    assert_eq!(out, CommitOutcome::Conflict);
    let mut conn = db.write().await.unwrap();
    assert_eq!(
        catalog::get_snapshot(&mut conn, &s3).await.unwrap().state,
        SnapshotState::Orphaned
    );
    assert_eq!(
        catalog::get_branch(&mut conn, ws.branch)
            .await
            .unwrap()
            .head,
        Some(s2.clone())
    );

    // Fenced: a lost host's lease is taken over under a new epoch.
    catalog::fence_branch(&mut conn, ws.branch).await.unwrap();
    drop(conn);
    let b = acquire(&db, "b", ws.branch).await.unwrap();
    assert_eq!(b.epoch, 3);
    let (s4, out) = commit(&db, &store, &a, Some(&s2), &[oid(4)], &[]).await;
    assert_eq!(out, CommitOutcome::Fenced);
    let mut conn = db.write().await.unwrap();
    assert_eq!(
        catalog::get_snapshot(&mut conn, &s4).await.unwrap().state,
        SnapshotState::Orphaned
    );
    assert!(matches!(
        catalog::renew_lease(&mut conn, "a", a.id, TIMING).await,
        Err(Error::Conflict(_) | Error::Fenced)
    ));
    // The new writer's head is the last Portable snapshot: none was, so the
    // unportable ones were orphaned and it starts empty.
    assert_eq!(b.snapshot, None);
    assert_eq!(
        catalog::get_snapshot(&mut conn, &s2).await.unwrap().state,
        SnapshotState::Orphaned
    );
    let renewed = catalog::renew_lease(&mut conn, "b", b.id, TIMING)
        .await
        .unwrap();
    assert!(renewed.expires_at >= b.expires_at);
    catalog::release_lease(&mut conn, "b", b.id).await.unwrap();
    catalog::release_lease(&mut conn, "b", b.id).await.unwrap();
    drop(conn);
    // Released, not expired: the next writer keeps the head.
    let a2 = acquire(&db, "a", ws.branch).await.unwrap();
    assert_eq!(a2.epoch, 4);
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn forced_moves_resume_at_the_last_portable_snapshot(pool: PgPool) {
    let db = Db::from(pool);
    let store = MemoryStore::new();
    let org = org(&db).await;
    let ws = workspace(&db, org, &["a", "b"]).await;
    let a = acquire(&db, "a", ws.branch).await.unwrap();
    let (s1, _) = commit(&db, &store, &a, None, &[oid(1)], &[]).await;
    let (s2, _) = commit(&db, &store, &a, Some(&s1), &[oid(2)], &[]).await;
    let (s3, _) = commit(&db, &store, &a, Some(&s2), &[oid(3)], &[]).await;
    portable(&db, &a, &s1).await;
    // Never before the parent.
    {
        let mut conn = db.write().await.unwrap();
        assert!(matches!(
            catalog::mark_portable(&mut conn, "a", a.id, &s3, None).await,
            Err(Error::Conflict(_))
        ));
        catalog::fence_branch(&mut conn, ws.branch).await.unwrap();
    }
    let b = acquire(&db, "b", ws.branch).await.unwrap();
    assert_eq!(b.snapshot, Some(s1.clone()));
    let mut conn = db.write().await.unwrap();
    for s in [&s2, &s3] {
        assert_eq!(
            catalog::get_snapshot(&mut conn, s).await.unwrap().state,
            SnapshotState::Orphaned
        );
    }
    // Events: s1 became Portable.
    let (n,): (i64,) = sqlx::query_as(
        "select count(*) from core.events where type = 'snapshot.portable' and subject = $1",
    )
    .bind(format!("snapshot:{s1}"))
    .fetch_one(&mut *conn)
    .await
    .unwrap();
    assert_eq!(n, 1);
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn read_only_leases_branches_and_locations(pool: PgPool) {
    let db = Db::from(pool);
    let store = MemoryStore::new();
    let org = org(&db).await;
    let ws = workspace(&db, org, &["a"]).await;
    let a = acquire(&db, "a", ws.branch).await.unwrap();
    let pack = upload_pack(&db, &store, &a, &[oid(1), oid(2)], long_ago()).await;
    let (s1, _) = commit(&db, &store, &a, None, &[oid(1), oid(2)], &[]).await;

    let mut conn = db.write().await.unwrap();
    catalog::grant(&mut conn, ws.workspace, "reader", LeaseMode::Ro, None)
        .await
        .unwrap();
    // Not Portable yet.
    assert!(matches!(
        catalog::acquire_lease(
            &mut conn,
            "reader",
            &Target::Snapshot(s1.clone()),
            LeaseMode::Ro,
            TIMING
        )
        .await,
        Err(Error::Conflict(_))
    ));
    drop(conn);
    portable(&db, &a, &s1).await;
    let mut conn = db.write().await.unwrap();
    let ro = catalog::acquire_lease(
        &mut conn,
        "reader",
        &Target::Branch(ws.branch),
        LeaseMode::Ro,
        TIMING,
    )
    .await
    .unwrap();
    assert_eq!(ro.snapshot, Some(s1.clone()));
    assert!(matches!(
        catalog::acquire_lease(
            &mut conn,
            "reader",
            &Target::Branch(ws.branch),
            LeaseMode::Rw,
            TIMING
        )
        .await,
        Err(Error::Forbidden(_))
    ));

    let found = catalog::lookup_locations(&mut conn, "reader", ro.id, &[oid(1), oid(9)])
        .await
        .unwrap();
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].pack, pack);
    // A tombstoned pack's locations aren't offered for dedup.
    sqlx::query("update dwfs.packs set state = 'tombstoned'")
        .execute(&mut *conn)
        .await
        .unwrap();
    assert!(
        catalog::lookup_locations(&mut conn, "reader", ro.id, &[oid(1)])
            .await
            .unwrap()
            .is_empty()
    );
    // Uploading it again brings it back.
    catalog::touch_packs(&mut conn, org, std::slice::from_ref(&pack))
        .await
        .unwrap();
    assert_eq!(
        catalog::lookup_locations(&mut conn, "reader", ro.id, &[oid(1)])
            .await
            .unwrap()
            .len(),
        1
    );

    // Time travel: a branch from s1, then a fork into a new workspace.
    let b = catalog::create_branch(&mut conn, &s1, None).await.unwrap();
    assert_eq!((b.head.clone(), b.epoch), (Some(s1.clone()), 0));
    let fork = catalog::fork_workspace(&mut conn, &s1, "fork")
        .await
        .unwrap();
    assert_eq!(fork.lineage, ws.lineage);
    let other = catalog::create_workspace(&mut conn, org, "other")
        .await
        .unwrap();
    assert!(matches!(
        catalog::create_branch(&mut conn, &s1, Some(other.workspace)).await,
        Err(Error::Invalid(_))
    ));

    // Retain sets only move forward.
    catalog::put_retain_set(&mut conn, ws.workspace, "pi", 2, std::slice::from_ref(&s1))
        .await
        .unwrap();
    assert!(matches!(
        catalog::put_retain_set(&mut conn, ws.workspace, "pi", 2, &[]).await,
        Err(Error::Conflict(_))
    ));
    catalog::pin(&mut conn, &s1, "user:x", Some("keep"))
        .await
        .unwrap();
    assert!(catalog::unpin(&mut conn, &s1, "user:x").await.unwrap());
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn an_unchanged_checkpoint_on_a_restored_branch_commits_its_head_again(pool: PgPool) {
    let db = Db::from(pool);
    let store = MemoryStore::new();
    let org = org(&db).await;
    let ws = workspace(&db, org, &["a"]).await;
    let a = acquire(&db, "a", ws.branch).await.unwrap();
    let (s1, _) = commit(&db, &store, &a, None, &[oid(1)], &[]).await;
    portable(&db, &a, &s1).await;
    // A restore: a new branch from s1, whose mount seals the same tree.
    let b = {
        let mut conn = db.write().await.unwrap();
        catalog::create_branch(&mut conn, &s1, None).await.unwrap()
    };
    let l = acquire(&db, "a", b.id).await.unwrap();
    let links = Links::default();
    let link = anastro_api_types::dwfs::CheckpointLink {
        thread: uuid::Uuid::new_v4(),
        entry: "c/3".into(),
        machine: uuid::Uuid::new_v4(),
    };
    let mut conn = db.write().await.unwrap();
    let r = catalog::commit_snapshot(
        &mut conn,
        "a",
        &catalog::Commit {
            lease: l.id,
            expected_parent: None,
            epoch: l.epoch,
            snapshot: s1.clone(),
            manifest_key: dwfs_control::ids::snapshot_key(org, &s1),
            format_version: "1.0".into(),
        },
        Some((&links, &link)),
    )
    .await
    .unwrap();
    assert_eq!((r.outcome, r.head), (CommitOutcome::Ok, Some(s1.clone())));
    assert_eq!(*links.0.lock().unwrap(), [(s1.to_string(), link)]);
}
#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn read_only_grants_expire_and_never_take_from_rw(pool: PgPool) {
    use time::{Duration, OffsetDateTime};

    let db = Db::from(pool);
    let org = org(&db).await;
    let ws = workspace(&db, org, &["writer"]).await;
    let grant = |runner: &'static str| {
        let (db, ws) = (db.clone(), ws.workspace);
        async move {
            sqlx::query_as::<_, (String, Option<OffsetDateTime>)>(
                "select mode, expires_at from dwfs.grants where workspace_id = $1 and runner = $2",
            )
            .bind(ws)
            .bind(runner)
            .fetch_one(&mut *db.read().await.unwrap())
            .await
            .unwrap()
        }
    };
    let mut conn = db.write().await.unwrap();
    let soon = OffsetDateTime::now_utc() + Duration::minutes(10);
    // An RW grant stays RW, and doesn't expire.
    catalog::grant_ro(&mut conn, ws.workspace, "writer", soon)
        .await
        .unwrap();
    assert_eq!(grant("writer").await, ("rw".into(), None));

    catalog::grant_ro(&mut conn, ws.workspace, "reader", soon)
        .await
        .unwrap();
    catalog::check_grant(&mut conn, ws.workspace, "reader", LeaseMode::Ro)
        .await
        .unwrap();
    assert!(matches!(
        catalog::check_grant(&mut conn, ws.workspace, "reader", LeaseMode::Rw).await,
        Err(Error::Forbidden(_))
    ));
    // A shorter one doesn't cut it short; a lapsed one allows nothing.
    catalog::grant_ro(
        &mut conn,
        ws.workspace,
        "reader",
        soon - Duration::minutes(5),
    )
    .await
    .unwrap();
    assert_eq!(
        grant("reader").await.1.unwrap().unix_timestamp(),
        soon.unix_timestamp()
    );
    catalog::grant_ro(
        &mut conn,
        ws.workspace,
        "late",
        OffsetDateTime::now_utc() - Duration::seconds(1),
    )
    .await
    .unwrap();
    assert!(matches!(
        catalog::check_grant(&mut conn, ws.workspace, "late", LeaseMode::Ro).await,
        Err(Error::Forbidden(_))
    ));
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn read_only_leases_require_the_current_active_grant(pool: PgPool) {
    use time::{Duration, OffsetDateTime};

    let db = Db::from(pool);
    let store = MemoryStore::new();
    let org = org(&db).await;
    let ws = workspace(&db, org, &["writer"]).await;
    let writer = acquire(&db, "writer", ws.branch).await.unwrap();
    let (snapshot, _) = commit(&db, &store, &writer, None, &[oid(1)], &[]).await;
    portable(&db, &writer, &snapshot).await;

    let grant_expires = OffsetDateTime::now_utc() + Duration::seconds(30);
    let mut conn = db.write().await.unwrap();
    catalog::grant(
        &mut conn,
        ws.workspace,
        "reader",
        LeaseMode::Ro,
        Some(grant_expires),
    )
    .await
    .unwrap();
    let lease = catalog::acquire_lease(
        &mut conn,
        "reader",
        &Target::Snapshot(snapshot),
        LeaseMode::Ro,
        TIMING,
    )
    .await
    .unwrap();
    assert!(
        lease.expires_at <= grant_expires,
        "the grant caps the lease"
    );
    let renewed = catalog::renew_lease(&mut conn, "reader", lease.id, TIMING)
        .await
        .unwrap();
    assert!(
        renewed.expires_at <= grant_expires,
        "the grant caps renewal"
    );

    sqlx::query(
        "update dwfs.grants set expires_at = now() where workspace_id = $1 and runner = 'reader'",
    )
    .bind(ws.workspace)
    .execute(&mut *conn)
    .await
    .unwrap();
    assert!(matches!(
        catalog::renew_lease(&mut conn, "reader", lease.id, TIMING).await,
        Err(Error::Forbidden(_))
    ));
    assert!(matches!(
        catalog::held_lease(&mut conn, "reader", lease.id, false).await,
        Err(Error::Forbidden(_))
    ));
    assert!(
        !catalog::may_read(&mut conn, "reader", ws.lineage)
            .await
            .unwrap()
    );

    catalog::grant(
        &mut conn,
        ws.workspace,
        "reader",
        LeaseMode::Ro,
        Some(OffsetDateTime::now_utc() + Duration::minutes(5)),
    )
    .await
    .unwrap();
    assert!(
        matches!(
            catalog::held_lease(&mut conn, "reader", lease.id, false).await,
            Err(Error::Forbidden(_))
        ),
        "a regrant has a new generation and cannot revive the old lease"
    );

    let replacement = catalog::acquire_lease(
        &mut conn,
        "reader",
        &Target::Branch(ws.branch),
        LeaseMode::Ro,
        TIMING,
    )
    .await
    .unwrap();
    assert!(
        catalog::revoke_grant(&mut conn, ws.workspace, "reader")
            .await
            .unwrap()
    );
    let revoked = catalog::get_lease(&mut conn, "reader", replacement.id)
        .await
        .unwrap();
    assert!(revoked.released);
    assert!(revoked.expires_at <= OffsetDateTime::now_utc());
    assert!(matches!(
        catalog::renew_lease(&mut conn, "reader", replacement.id, TIMING).await,
        Err(Error::Forbidden(_) | Error::Conflict(_))
    ));
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn revoke_orders_after_an_in_flight_read_only_renewal(pool: PgPool) {
    let db = Db::from(pool.clone());
    let store = MemoryStore::new();
    let org = org(&db).await;
    let ws = workspace(&db, org, &["writer"]).await;
    let writer = acquire(&db, "writer", ws.branch).await.unwrap();
    let (snapshot, _) = commit(&db, &store, &writer, None, &[oid(1)], &[]).await;
    portable(&db, &writer, &snapshot).await;
    let lease = {
        let mut conn = db.write().await.unwrap();
        catalog::grant(&mut conn, ws.workspace, "reader", LeaseMode::Ro, None)
            .await
            .unwrap();
        catalog::acquire_lease(
            &mut conn,
            "reader",
            &Target::Snapshot(snapshot),
            LeaseMode::Ro,
            TIMING,
        )
        .await
        .unwrap()
    };

    let mut renewing = pool.acquire().await.unwrap();
    let mut outer = renewing.begin().await.unwrap();
    let renewed = catalog::renew_lease(&mut outer, "reader", lease.id, TIMING)
        .await
        .unwrap();
    assert!(!renewed.released);

    let revoke_db = db.clone();
    let workspace = ws.workspace;
    let revoke = tokio::spawn(async move {
        catalog::revoke_grant(&mut revoke_db.write().await.unwrap(), workspace, "reader")
            .await
            .unwrap()
    });
    tokio::task::yield_now().await;
    assert!(
        !revoke.is_finished(),
        "revocation waits for the renewal's grant lock"
    );
    outer.commit().await.unwrap();
    assert!(revoke.await.unwrap());

    let mut conn = db.write().await.unwrap();
    assert!(
        catalog::get_lease(&mut conn, "reader", lease.id)
            .await
            .unwrap()
            .released
    );
    assert!(
        catalog::renew_lease(&mut conn, "reader", lease.id, TIMING)
            .await
            .is_err()
    );
}
