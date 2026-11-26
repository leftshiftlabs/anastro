mod common;

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use anastro_api_types::dwfs::{CommitOutcome, LeaseMode, SnapshotState};
use anastro_db::Db;
use async_trait::async_trait;
use bytes::Bytes;
use common::*;
use dwfs_control::catalog::{self, Error, Target};
use dwfs_control::format::{EntryKind, encode_pack};
use dwfs_control::ids::{PackId, pack_key};
use dwfs_control::store::{
    EnumerationBudget, EnumerationError, MemoryStore, ObjectMeta, ObjectPage, ObjectStore,
    list_bounded,
};
use sqlx::{Connection, PgPool};
use time::OffsetDateTime;
use tokio::sync::Barrier;

/// Records the links it's asked to write.
#[derive(Default)]
struct Links(std::sync::Mutex<Vec<(String, anastro_api_types::dwfs::CheckpointLink)>>);

struct FlipStore {
    key: String,
    first: Bytes,
    second: Bytes,
    reads: AtomicUsize,
}

fn tamper_snapshot_part(bytes: &[u8], part: usize) -> Vec<u8> {
    let mut out = bytes.to_vec();
    let mut at = 8;
    for current in 0..=part {
        let len = u32::from_le_bytes(out[at..at + 4].try_into().unwrap()) as usize;
        at += 4;
        if current == part {
            out[at + len - 1] ^= 1;
            return out;
        }
        at += len;
    }
    unreachable!()
}

#[async_trait]
impl ObjectStore for FlipStore {
    async fn get_limited(&self, key: &str, max: u64) -> anyhow::Result<Option<Bytes>> {
        assert_eq!(key, self.key);
        let n = self.reads.fetch_add(1, Ordering::SeqCst);
        let bytes = if n == 0 {
            self.first.clone()
        } else {
            self.second.clone()
        };
        anyhow::ensure!(bytes.len() as u64 <= max, "object exceeds read limit");
        Ok(Some(bytes))
    }

    async fn get_range(&self, _: &str, _: u64, _: u64) -> anyhow::Result<Bytes> {
        anyhow::bail!("unused")
    }

    async fn head(&self, key: &str) -> anyhow::Result<Option<ObjectMeta>> {
        assert_eq!(key, self.key);
        Ok(Some(ObjectMeta {
            key: key.into(),
            size: self.first.len() as u64,
            last_modified: time::OffsetDateTime::UNIX_EPOCH,
            metadata_bytes: key.len() + std::mem::size_of::<ObjectMeta>(),
        }))
    }

    async fn list_page(&self, _: &str, _: Option<&str>, _: usize) -> anyhow::Result<ObjectPage> {
        anyhow::bail!("unused")
    }

    async fn put(&self, _: &str, _: Bytes) -> anyhow::Result<()> {
        anyhow::bail!("unused")
    }

    async fn delete(&self, _: &str) -> anyhow::Result<()> {
        anyhow::bail!("unused")
    }
}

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
    blocked_heads: usize,
    head_calls: AtomicUsize,
    entered: Barrier,
    resume: Barrier,
}

impl HeadGate {
    fn new(store: Arc<MemoryStore>, callers: usize) -> Arc<Self> {
        Arc::new(Self {
            store,
            blocked_heads: callers,
            head_calls: AtomicUsize::new(0),
            entered: Barrier::new(callers + 1),
            resume: Barrier::new(callers + 1),
        })
    }
}

#[async_trait]
impl ObjectStore for HeadGate {
    async fn get_limited(&self, key: &str, max: u64) -> anyhow::Result<Option<Bytes>> {
        // Preserve the caller's bound. Calling `get` here would turn this
        // fault-injection adapter into an unbounded object read.
        self.store.get_limited(key, max).await
    }

    async fn get_range(&self, key: &str, start: u64, end: u64) -> anyhow::Result<Bytes> {
        self.store.get_range(key, start, end).await
    }

    async fn head(&self, key: &str) -> anyhow::Result<Option<ObjectMeta>> {
        let meta = self.store.head(key).await?;
        // The catalog race tests mutate database state after object storage
        // has been observed but before MarkPortable starts its transaction.
        if self.head_calls.fetch_add(1, Ordering::SeqCst) < self.blocked_heads {
            self.entered.wait().await;
            self.resume.wait().await;
        }
        Ok(meta)
    }

    async fn list_page(
        &self,
        prefix: &str,
        continuation: Option<&str>,
        limit: usize,
    ) -> anyhow::Result<ObjectPage> {
        // Preserve the page boundary so list_bounded can enforce its total
        // request, item, and metadata budgets around this adapter.
        self.store.list_page(prefix, continuation, limit).await
    }

    async fn put(&self, key: &str, bytes: Bytes) -> anyhow::Result<()> {
        self.store.put(key, bytes).await
    }

    async fn delete(&self, key: &str) -> anyhow::Result<()> {
        self.store.delete(key).await
    }
}

#[tokio::test]
async fn head_gate_preserves_bounded_store_reads() {
    let store = Arc::new(MemoryStore::new());
    store
        .put("o/a/snap/large", Bytes::from_static(b"too large"))
        .await
        .unwrap();
    let gate = HeadGate::new(store, 0);

    let error = gate.get_limited("o/a/snap/large", 3).await.unwrap_err();
    assert!(error.to_string().contains("exceeds 3 bytes"));
}

#[tokio::test]
async fn head_gate_preserves_enumeration_budgets() {
    let store = Arc::new(MemoryStore::new());
    for key in ["o/a/packs/1", "o/a/packs/2"] {
        store.put(key, Bytes::new()).await.unwrap();
    }
    let gate = HeadGate::new(store, 0);

    let first = gate.list_page("o/a/", None, 1).await.unwrap();
    assert_eq!(first.objects.len(), 1);
    assert!(first.continuation.is_some());

    let error = list_bounded(
        gate.as_ref(),
        "o/a/",
        EnumerationBudget {
            page_size: 1,
            max_pages: 1,
            ..EnumerationBudget::default()
        },
    )
    .await
    .unwrap_err();
    assert!(matches!(
        error,
        EnumerationError::Budget {
            kind: "page/request",
            limit: 1
        }
    ));
}

#[tokio::test]
async fn head_gate_head_wait_is_cancellable() {
    let store = Arc::new(MemoryStore::new());
    store
        .put("o/a/snap/1", Bytes::from_static(b"snapshot"))
        .await
        .unwrap();
    let gate = HeadGate::new(store, 1);
    let waiting = {
        let gate = gate.clone();
        tokio::spawn(async move { gate.head("o/a/snap/1").await })
    };

    gate.entered.wait().await;
    waiting.abort();
    assert!(waiting.await.unwrap_err().is_cancelled());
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
                gate.as_ref(),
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
                gate.as_ref(),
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
                gate.as_ref(),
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
                gate.as_ref(),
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
        &store,
    )
    .await;
    assert!(matches!(result, Err(Error::Forbidden(_))));
    assert_eq!(portable_event_count(&db, &snapshot).await, 0);
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn new_epoch_finishes_inherited_upload_duty_after_handoff(pool: PgPool) {
    let db = Db::from(pool);
    let store = MemoryStore::new();
    let org = org(&db).await;
    let ws = workspace(&db, org, &["source", "target", "successor"]).await;
    let source = acquire(&db, "source", ws.branch).await.unwrap();
    let (first, first_outcome) = commit(&db, &store, &source, None, &[oid(1)], &[]).await;
    let (head, head_outcome) = commit(&db, &store, &source, Some(&first), &[oid(2)], &[]).await;
    assert_eq!(first_outcome, CommitOutcome::Ok);
    assert_eq!(head_outcome, CommitOutcome::Ok);

    catalog::release_lease(&mut db.write().await.unwrap(), "source", source.id)
        .await
        .unwrap();
    let target = acquire(&db, "target", ws.branch).await.unwrap();
    assert_eq!(target.epoch, source.epoch + 1);
    assert_eq!(target.snapshot.as_ref(), Some(&head));

    // Process death or an object-store outage after lease transfer must leave
    // the sealed snapshot retryable under the same destination lease.
    let first_key = dwfs_control::ids::snapshot_key(org, &first);
    let first_object = store.get(&first_key).await.unwrap().unwrap();
    store.delete(&first_key).await.unwrap();
    let interrupted = catalog::mark_portable(
        &mut db.write().await.unwrap(),
        "target",
        target.id,
        &first,
        &store,
    )
    .await;
    assert!(matches!(interrupted, Err(Error::Conflict(_))));
    assert_eq!(portable_event_count(&db, &first).await, 0);
    store.put(&first_key, first_object).await.unwrap();

    // The released source cannot replay its old lease after ownership moved.
    assert!(matches!(
        catalog::mark_portable(
            &mut db.write().await.unwrap(),
            "source",
            source.id,
            &first,
            &store,
        )
        .await,
        Err(Error::Conflict(_))
    ));

    assert!(
        catalog::mark_portable(
            &mut db.write().await.unwrap(),
            "target",
            target.id,
            &first,
            &store,
        )
        .await
        .unwrap()
    );
    assert!(
        !catalog::mark_portable(
            &mut db.write().await.unwrap(),
            "target",
            target.id,
            &first,
            &store,
        )
        .await
        .unwrap(),
        "an exact replay is idempotent"
    );
    assert!(
        catalog::mark_portable(
            &mut db.write().await.unwrap(),
            "target",
            target.id,
            &head,
            &store,
        )
        .await
        .unwrap()
    );
    assert_eq!(portable_event_count(&db, &first).await, 1);
    assert_eq!(portable_event_count(&db, &head).await, 1);

    catalog::release_lease(&mut db.write().await.unwrap(), "target", target.id)
        .await
        .unwrap();
    let successor = acquire(&db, "successor", ws.branch).await.unwrap();
    assert_eq!(successor.epoch, target.epoch + 1);
    assert!(matches!(
        catalog::mark_portable(
            &mut db.write().await.unwrap(),
            "target",
            target.id,
            &head,
            &store,
        )
        .await,
        Err(Error::Conflict(_))
    ));
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn inherited_upload_duty_rejects_wrong_branch_epoch_and_concurrent_handoff(pool: PgPool) {
    let db = Db::from(pool);
    let store = MemoryStore::new();
    let org = org(&db).await;
    let ws = workspace(&db, org, &["source", "target", "other"]).await;
    let source = acquire(&db, "source", ws.branch).await.unwrap();
    let (snapshot, outcome) = commit(&db, &store, &source, None, &[oid(1)], &[]).await;
    assert_eq!(outcome, CommitOutcome::Ok);
    catalog::release_lease(&mut db.write().await.unwrap(), "source", source.id)
        .await
        .unwrap();
    let target = acquire(&db, "target", ws.branch).await.unwrap();

    assert!(matches!(
        acquire(&db, "other", ws.branch).await,
        Err(Error::LeaseHeld { .. })
    ));

    let other_branch = catalog::create_branch(
        &mut db.write().await.unwrap(),
        &snapshot,
        Some(ws.workspace),
    )
    .await
    .unwrap();
    let wrong_branch = acquire(&db, "other", other_branch.id).await.unwrap();
    assert!(matches!(
        catalog::mark_portable(
            &mut db.write().await.unwrap(),
            "other",
            wrong_branch.id,
            &snapshot,
            &store,
        )
        .await,
        Err(Error::Forbidden(_))
    ));

    sqlx::query("update dwfs.snapshots set epoch = $2 where id = $1")
        .bind(snapshot.as_str())
        .bind(target.epoch + 1)
        .execute(db.pool())
        .await
        .unwrap();
    assert!(matches!(
        catalog::mark_portable(
            &mut db.write().await.unwrap(),
            "target",
            target.id,
            &snapshot,
            &store,
        )
        .await,
        Err(Error::Forbidden(_))
    ));
    assert_eq!(portable_event_count(&db, &snapshot).await, 0);
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn snapshot_admission_binds_storage_identity_and_metadata(pool: PgPool) {
    let db = Db::from(pool);
    let store = MemoryStore::new();
    let org = org(&db).await;
    let ws = workspace(&db, org, &["a"]).await;
    let lease = acquire(&db, "a", ws.branch).await.unwrap();
    let (id, bytes) = snapshot_object(None, lease.epoch, &[oid(1)], &[], &[]);
    let key = dwfs_control::ids::snapshot_key(org, &id);
    let base = catalog::Commit {
        lease: lease.id,
        expected_parent: None,
        epoch: lease.epoch,
        snapshot: id.clone(),
        manifest_key: key.clone(),
        format_version: "1.0".into(),
    };

    for bad in [
        catalog::Commit {
            expected_parent: Some("11".repeat(32).parse().unwrap()),
            ..base.clone()
        },
        catalog::Commit {
            epoch: lease.epoch + 1,
            ..base.clone()
        },
        catalog::Commit {
            format_version: "1.7".into(),
            ..base.clone()
        },
    ] {
        store.insert_at(&key, bytes.clone(), OffsetDateTime::now_utc());
        let mut conn = db.write().await.unwrap();
        assert!(matches!(
            catalog::commit_snapshot(&mut conn, "a", &bad, &store, None).await,
            Err(Error::Invalid(_))
        ));
    }

    store.insert_at(
        &key,
        b"not a snapshot".as_slice(),
        OffsetDateTime::now_utc(),
    );
    let mut conn = db.write().await.unwrap();
    assert!(matches!(
        catalog::commit_snapshot(&mut conn, "a", &base, &store, None).await,
        Err(Error::Invalid(_))
    ));
    drop(conn);

    for tampered in [
        tamper_snapshot_part(&bytes, 1),
        tamper_snapshot_part(&bytes, 2),
    ] {
        store.insert_at(&key, tampered, OffsetDateTime::now_utc());
        let mut conn = db.write().await.unwrap();
        assert!(matches!(
            catalog::commit_snapshot(&mut conn, "a", &base, &store, None).await,
            Err(Error::Invalid(_))
        ));
    }

    let (_, other) = snapshot_object(None, lease.epoch, &[oid(2)], &[], &[]);
    store.insert_at(&key, other, OffsetDateTime::now_utc());
    let mut conn = db.write().await.unwrap();
    assert!(matches!(
        catalog::commit_snapshot(&mut conn, "a", &base, &store, None).await,
        Err(Error::Invalid(_))
    ));
    drop(conn);

    store.insert_at(&key, bytes.clone(), OffsetDateTime::now_utc());
    let mut conn = db.write().await.unwrap();
    let first = catalog::commit_snapshot(&mut conn, "a", &base, &store, None)
        .await
        .unwrap();
    assert_eq!(first.outcome, CommitOutcome::Ok);
    let retry = catalog::commit_snapshot(&mut conn, "a", &base, &store, None)
        .await
        .unwrap();
    assert_eq!(retry.outcome, CommitOutcome::Ok);
    let snap = catalog::get_snapshot(&mut conn, &id).await.unwrap();
    assert!(snap.verification.is_some());
    drop(conn);

    let restarted_store = MemoryStore::new();
    restarted_store.insert_at(&key, bytes.clone(), OffsetDateTime::now_utc());
    let mut conn = db.write().await.unwrap();
    assert_eq!(
        catalog::commit_snapshot(&mut conn, "a", &base, &restarted_store, None)
            .await
            .unwrap()
            .outcome,
        CommitOutcome::Ok
    );

    let mut changed = bytes.clone();
    *changed.last_mut().unwrap() ^= 1;
    restarted_store.insert_at(&key, changed, OffsetDateTime::now_utc());
    assert!(matches!(
        catalog::mark_portable(&mut conn, "a", lease.id, &id, &restarted_store).await,
        Err(Error::Invalid(_) | Error::Conflict(_))
    ));
    assert!(
        !catalog::get_snapshot(&mut conn, &id)
            .await
            .unwrap()
            .portable
    );
    restarted_store.insert_at(&key, bytes, OffsetDateTime::now_utc());
    assert!(
        catalog::mark_portable(&mut conn, "a", lease.id, &id, &restarted_store)
            .await
            .unwrap()
    );
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn storage_changes_during_admission_fail_closed(pool: PgPool) {
    let db = Db::from(pool);
    let org = org(&db).await;
    let ws = workspace(&db, org, &["a"]).await;
    let lease = acquire(&db, "a", ws.branch).await.unwrap();
    let (id, bytes) = snapshot_object(None, lease.epoch, &[oid(1)], &[], &[]);
    let key = dwfs_control::ids::snapshot_key(org, &id);
    let mut invalid = bytes.clone();
    *invalid.last_mut().unwrap() ^= 1;
    let store = FlipStore {
        key: key.clone(),
        first: bytes.clone().into(),
        second: invalid.clone().into(),
        reads: AtomicUsize::new(0),
    };
    let commit = catalog::Commit {
        lease: lease.id,
        expected_parent: None,
        epoch: lease.epoch,
        snapshot: id.clone(),
        manifest_key: key,
        format_version: "1.0".into(),
    };
    let mut conn = db.write().await.unwrap();
    assert!(matches!(
        catalog::commit_snapshot(&mut conn, "a", &commit, &store, None).await,
        Err(Error::Invalid(_) | Error::Conflict(_))
    ));
    assert_eq!(
        catalog::get_branch(&mut conn, ws.branch)
            .await
            .unwrap()
            .head,
        None
    );
    assert!(matches!(
        catalog::get_snapshot(&mut conn, &id).await,
        Err(Error::NotFound("snapshot"))
    ));

    let stable = MemoryStore::new();
    stable.insert_at(
        &commit.manifest_key,
        bytes.clone(),
        OffsetDateTime::now_utc(),
    );
    assert_eq!(
        catalog::commit_snapshot(&mut conn, "a", &commit, &stable, None)
            .await
            .unwrap()
            .outcome,
        CommitOutcome::Ok
    );
    let changing = FlipStore {
        key: commit.manifest_key.clone(),
        first: bytes.into(),
        second: invalid.into(),
        reads: AtomicUsize::new(0),
    };
    assert!(matches!(
        catalog::mark_portable(&mut conn, "a", lease.id, &id, &changing).await,
        Err(Error::Invalid(_) | Error::Conflict(_))
    ));
    assert!(
        !catalog::get_snapshot(&mut conn, &id)
            .await
            .unwrap()
            .portable
    );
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
            &store,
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
            &store,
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

/// A seal from an earlier epoch, committed under `lease`.
async fn commit_sealed_at(
    db: &Db,
    store: &MemoryStore,
    lease: &catalog::Lease,
    sealed_at: i64,
    parent: Option<&dwfs_control::ids::SnapshotId>,
    added: u32,
) -> Result<CommitOutcome, Error> {
    let (id, bytes) = snapshot_object(parent, sealed_at, &[oid(added)], &[], &[]);
    let key = dwfs_control::ids::snapshot_key(lease.org, &id);
    store.insert_at(&key, bytes, long_ago());
    let mut conn = db.write().await.unwrap();
    catalog::commit_snapshot(
        &mut conn,
        &lease.runner,
        &catalog::Commit {
            lease: lease.id,
            expected_parent: parent.cloned(),
            epoch: lease.epoch,
            snapshot: id,
            manifest_key: key,
            format_version: "1.0".into(),
        },
        store,
        None,
    )
    .await
    .map(|r| r.outcome)
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn a_runner_commits_its_own_seals_from_an_earlier_lease(pool: PgPool) {
    let db = Db::from(pool);
    let store = MemoryStore::new();
    let org = org(&db).await;
    let ws = workspace(&db, org, &["a", "b"]).await;
    let a1 = acquire(&db, "a", ws.branch).await.unwrap();
    let (s1, out) = commit(&db, &store, &a1, None, &[oid(1)], &[]).await;
    assert_eq!(out, CommitOutcome::Ok);

    // Sealed at epoch 1 with the control plane down; the runner comes back
    // under a new lease of its own.
    let a2 = acquire(&db, "a", ws.branch).await.unwrap();
    assert_eq!(a2.epoch, 2);
    assert_eq!(
        commit_sealed_at(&db, &store, &a2, 1, Some(&s1), 2)
            .await
            .unwrap(),
        CommitOutcome::Ok
    );
    let head = {
        let mut conn = db.write().await.unwrap();
        let head = catalog::get_branch(&mut conn, ws.branch)
            .await
            .unwrap()
            .head
            .unwrap();
        assert_eq!(
            catalog::get_snapshot(&mut conn, &head).await.unwrap().epoch,
            1
        );
        head
    };
    // And uploads it under that lease, after the head it started from.
    portable(&db, &store, &a2, &s1).await;
    portable(&db, &store, &a2, &head).await;

    // Not across a fence.
    catalog::fence_branch(&mut db.write().await.unwrap(), ws.branch)
        .await
        .unwrap();
    let a4 = acquire(&db, "a", ws.branch).await.unwrap();
    assert_eq!(a4.epoch, 4);
    assert!(matches!(
        commit_sealed_at(&db, &store, &a4, 2, Some(&head), 3).await,
        Err(Error::Invalid(_))
    ));

    // Nor across another runner's lease.
    catalog::release_lease(&mut db.write().await.unwrap(), "a", a4.id)
        .await
        .unwrap();
    let b = acquire(&db, "b", ws.branch).await.unwrap();
    catalog::release_lease(&mut db.write().await.unwrap(), "b", b.id)
        .await
        .unwrap();
    let a6 = acquire(&db, "a", ws.branch).await.unwrap();
    assert_eq!(a6.epoch, 6);
    assert!(matches!(
        commit_sealed_at(&db, &store, &a6, 4, Some(&head), 4).await,
        Err(Error::Invalid(_))
    ));
    // Nor from a later epoch than the lease's.
    assert!(matches!(
        commit_sealed_at(&db, &store, &a6, 7, Some(&head), 5).await,
        Err(Error::Invalid(_))
    ));
    assert_eq!(
        commit_sealed_at(&db, &store, &a6, 6, Some(&head), 6)
            .await
            .unwrap(),
        CommitOutcome::Ok
    );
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
    portable(&db, &store, &a, &s1).await;
    // Never before the parent.
    {
        let mut conn = db.write().await.unwrap();
        assert!(matches!(
            catalog::mark_portable(&mut conn, "a", a.id, &s3, &store).await,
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
async fn location_registration_serializes_with_fencing(pool: PgPool) {
    let db = Db::from(pool);
    let store = Arc::new(MemoryStore::new());
    let org = org(&db).await;
    let ws = workspace(&db, org, &["a"]).await;
    let lease = acquire(&db, "a", ws.branch).await.unwrap();
    let (pack, bytes, index) =
        encode_pack(&[(oid(1), EntryKind::Block, b"authenticated ciphertext")]);
    store.insert_at(&pack_key(org, &pack), bytes, long_ago());
    let locations = vec![catalog::Location {
        id: index[0].id,
        pack,
        offset: index[0].offset,
        len: index[0].len,
    }];
    let gated = HeadGate::new(store, 1);
    let register_locations = locations.clone();
    let register = {
        let db = db.clone();
        let gated = gated.clone();
        tokio::spawn(async move {
            let mut conn = db.write().await.unwrap();
            catalog::register_locations(
                &mut conn,
                gated.as_ref(),
                "a",
                lease.id,
                &register_locations,
            )
            .await
        })
    };
    gated.entered.wait().await;
    let mut fence = {
        let db = db.clone();
        let mut conn = db.write().await.unwrap();
        tokio::spawn(async move { catalog::fence_branch(&mut conn, ws.branch).await })
    };
    assert!(
        tokio::time::timeout(std::time::Duration::from_millis(100), &mut fence)
            .await
            .is_err(),
        "fencing must wait for registration's branch lock"
    );
    gated.resume.wait().await;
    register.await.unwrap().unwrap();
    fence.await.unwrap().unwrap();
    let count: i64 = sqlx::query_scalar("select count(*) from dwfs.locations where org_id = $1")
        .bind(org)
        .fetch_one(db.pool())
        .await
        .unwrap();
    assert_eq!(count, 1);
    let mut conn = db.write().await.unwrap();
    assert!(matches!(
        catalog::register_locations(&mut conn, gated.store.as_ref(), "a", lease.id, &locations)
            .await,
        Err(Error::Fenced | Error::Conflict(_))
    ));
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn location_registration_revives_a_superseded_pack_before_gc_can_claim_it(pool: PgPool) {
    let db = Db::from(pool);
    let store = Arc::new(MemoryStore::new());
    let org = org(&db).await;
    let ws = workspace(&db, org, &["a"]).await;
    let lease = acquire(&db, "a", ws.branch).await.unwrap();
    let (pack, bytes, index) =
        encode_pack(&[(oid(1), EntryKind::Block, b"authenticated ciphertext")]);
    let key = pack_key(org, &pack);
    store.insert_at(&key, bytes, long_ago());
    sqlx::query(
        "insert into dwfs.packs (org_id, id, state, state_changed_at, written_at) \
         values ($1, $2, 'superseded', now() - interval '1 hour', now() - interval '1 hour')",
    )
    .bind(org)
    .bind(pack.as_str())
    .execute(db.pool())
    .await
    .unwrap();
    let locations = vec![catalog::Location {
        id: index[0].id,
        pack: pack.clone(),
        offset: index[0].offset,
        len: index[0].len,
    }];
    let gated = HeadGate::new(store.clone(), 1);
    let register = {
        let db = db.clone();
        let gated = gated.clone();
        tokio::spawn(async move {
            let mut conn = db.write().await.unwrap();
            catalog::register_locations(&mut conn, gated.as_ref(), "a", lease.id, &locations).await
        })
    };
    gated.entered.wait().await;
    let mut delete = {
        let db = db.clone();
        let store = store.clone();
        let pack = pack.clone();
        let key = key.clone();
        tokio::spawn(async move {
            let mut conn = db.write().await.unwrap();
            let claimed: Option<(String,)> = sqlx::query_as(
                "update dwfs.packs set state = 'deleting', state_changed_at = now() \
                 where org_id = $1 and id = $2 and state in ('tombstoned', 'superseded') returning id",
            )
            .bind(org)
            .bind(pack.as_str())
            .fetch_optional(&mut *conn)
            .await
            .unwrap();
            if claimed.is_some() {
                store.delete(&key).await.unwrap();
            }
            claimed.is_some()
        })
    };
    assert!(
        tokio::time::timeout(std::time::Duration::from_millis(100), &mut delete)
            .await
            .is_err(),
        "GC's claim must wait for registration's pack-row lock"
    );
    gated.resume.wait().await;
    register.await.unwrap().unwrap();
    assert!(!delete.await.unwrap(), "a revived pack must not be claimed");
    assert!(store.head(&key).await.unwrap().is_some());
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn location_registration_authenticates_and_commits_atomically(pool: PgPool) {
    let db = Db::from(pool);
    let store = MemoryStore::new();
    let org_a = org(&db).await;
    let ws_a = workspace(&db, org_a, &["a"]).await;
    let lease_a = acquire(&db, "a", ws_a.branch).await.unwrap();
    let org_b = org(&db).await;
    let ws_b = workspace(&db, org_b, &["b"]).await;
    let lease_b = acquire(&db, "b", ws_b.branch).await.unwrap();

    let data = [
        b"first ciphertext".as_slice(),
        b"second ciphertext".as_slice(),
    ];
    let (pack, bytes, index) = encode_pack(&[
        (oid(1), EntryKind::Block, data[0]),
        (oid(2), EntryKind::Block, data[1]),
    ]);
    store.insert_at(&pack_key(org_a, &pack), bytes.clone(), long_ago());
    let locations: Vec<catalog::Location> = index
        .iter()
        .map(|entry| catalog::Location {
            id: entry.id,
            pack: pack.clone(),
            offset: entry.offset,
            len: entry.len,
        })
        .collect();

    let mut wrong = locations.clone();
    wrong[1].len += 1;
    let mut conn = db.write().await.unwrap();
    assert!(matches!(
        catalog::register_locations(&mut conn, &store, "a", lease_a.id, &wrong).await,
        Err(Error::Invalid(_))
    ));
    let count: i64 = sqlx::query_scalar("select count(*) from dwfs.locations where org_id = $1")
        .bind(org_a)
        .fetch_one(&mut *conn)
        .await
        .unwrap();
    assert_eq!(
        count, 0,
        "a rejected batch must not register its valid prefix"
    );
    let count: i64 = sqlx::query_scalar("select count(*) from dwfs.packs where org_id = $1")
        .bind(org_a)
        .fetch_one(&mut *conn)
        .await
        .unwrap();
    assert_eq!(count, 0, "a rejected batch must not touch its packs");

    assert!(matches!(
        catalog::register_locations(&mut conn, &store, "b", lease_b.id, &locations).await,
        Err(Error::Invalid(_))
    ));
    assert!(matches!(
        catalog::register_locations(&mut conn, &store, "stranger", lease_a.id, &locations).await,
        Err(Error::NotFound("lease"))
    ));
    assert!(matches!(
        catalog::register_locations(
            &mut conn,
            &store,
            "a",
            lease_a.id,
            &[locations[0].clone(), locations[0].clone()],
        )
        .await,
        Err(Error::Invalid(_))
    ));

    let mut zero = locations[0].clone();
    zero.len = 0;
    assert!(matches!(
        catalog::register_locations(&mut conn, &store, "a", lease_a.id, &[zero]).await,
        Err(Error::Invalid(_))
    ));
    let mut overflow = locations[0].clone();
    overflow.offset = u64::MAX;
    assert!(matches!(
        catalog::register_locations(&mut conn, &store, "a", lease_a.id, &[overflow]).await,
        Err(Error::Invalid(_))
    ));
    let oversized = vec![locations[0].clone(); catalog::MAX_REGISTER_LOCATIONS + 1];
    assert!(matches!(
        catalog::register_locations(&mut conn, &store, "a", lease_a.id, &oversized).await,
        Err(Error::Invalid(_))
    ));

    let too_many_bytes: Vec<catalog::Location> = (0..129)
        .map(|n| catalog::Location {
            id: oid(10_000 + n),
            pack: PackId::of(b"aggregate-limit"),
            offset: 0,
            len: 1 << 20,
        })
        .collect();
    assert!(matches!(
        catalog::register_locations(&mut conn, &store, "a", lease_a.id, &too_many_bytes).await,
        Err(Error::Invalid(_))
    ));

    let bad_pack = PackId::of(b"wrong identity");
    store.insert_at(&pack_key(org_a, &bad_pack), bytes, long_ago());
    let mut unauthenticated = locations[0].clone();
    unauthenticated.pack = bad_pack;
    assert!(matches!(
        catalog::register_locations(&mut conn, &store, "a", lease_a.id, &[unauthenticated],).await,
        Err(Error::Invalid(_))
    ));

    catalog::register_locations(&mut conn, &store, "a", lease_a.id, &locations)
        .await
        .unwrap();
    catalog::register_locations(&mut conn, &store, "a", lease_a.id, &locations)
        .await
        .unwrap();
    let verified_size: i64 =
        sqlx::query_scalar("select size from dwfs.packs where org_id = $1 and id = $2")
            .bind(org_a)
            .bind(pack.as_str())
            .fetch_one(&mut *conn)
            .await
            .unwrap();
    assert_eq!(
        verified_size,
        store
            .head(&pack_key(org_a, &pack))
            .await
            .unwrap()
            .unwrap()
            .size as i64
    );

    let (conflicting_pack, conflicting_bytes, conflicting_index) =
        encode_pack(&[(oid(1), EntryKind::Block, b"different ciphertext")]);
    store.insert_at(
        &pack_key(org_a, &conflicting_pack),
        conflicting_bytes,
        long_ago(),
    );
    let conflicting = catalog::Location {
        id: conflicting_index[0].id,
        pack: conflicting_pack,
        offset: conflicting_index[0].offset,
        len: conflicting_index[0].len,
    };
    assert!(matches!(
        catalog::register_locations(&mut conn, &store, "a", lease_a.id, &[conflicting]).await,
        Err(Error::Conflict(_))
    ));
    let stored: (String, i64, i32) = sqlx::query_as(
        "select pack_id, \"offset\", len from dwfs.locations where org_id = $1 and id = $2",
    )
    .bind(org_a)
    .bind(oid(1).0.to_vec())
    .fetch_one(&mut *conn)
    .await
    .unwrap();
    assert_eq!(
        stored,
        (
            pack.to_string(),
            locations[0].offset as i64,
            locations[0].len as i32
        )
    );
    catalog::fence_branch(&mut conn, ws_a.branch).await.unwrap();
    assert!(matches!(
        catalog::register_locations(&mut conn, &store, "a", lease_a.id, &locations).await,
        Err(Error::Fenced | Error::Conflict(_))
    ));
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
    portable(&db, &store, &a, &s1).await;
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
    portable(&db, &store, &a, &s1).await;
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
        &store,
        Some((&links, &link)),
    )
    .await
    .unwrap();
    assert_eq!((r.outcome, r.head), (CommitOutcome::Ok, Some(s1.clone())));
    assert_eq!(*links.0.lock().unwrap(), [(s1.to_string(), link)]);
}

/// dwfsd links an unchanged checkpoint (one before a stop) to the head it
/// mounted, with no expected parent. That head has a parent, and was sealed
/// under an earlier lease, here another runner's (a resume elsewhere).
#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn an_unchanged_checkpoint_links_a_head_sealed_under_another_lease(pool: PgPool) {
    let db = Db::from(pool);
    let store = MemoryStore::new();
    let org = org(&db).await;
    let ws = workspace(&db, org, &["a", "b"]).await;
    let a = acquire(&db, "a", ws.branch).await.unwrap();
    let (s1, _) = commit(&db, &store, &a, None, &[oid(1)], &[]).await;
    let (s2, _) = commit(&db, &store, &a, Some(&s1), &[oid(2)], &[]).await;
    portable(&db, &store, &a, &s1).await;
    portable(&db, &store, &a, &s2).await;
    catalog::release_lease(&mut db.write().await.unwrap(), "a", a.id)
        .await
        .unwrap();
    let b = acquire(&db, "b", ws.branch).await.unwrap();
    assert!(b.epoch > a.epoch);
    let links = Links::default();
    let link = anastro_api_types::dwfs::CheckpointLink {
        thread: uuid::Uuid::new_v4(),
        entry: "c/4".into(),
        machine: uuid::Uuid::new_v4(),
    };
    let mut conn = db.write().await.unwrap();
    let r = catalog::commit_snapshot(
        &mut conn,
        "b",
        &catalog::Commit {
            lease: b.id,
            expected_parent: None,
            epoch: b.epoch,
            snapshot: s2.clone(),
            manifest_key: dwfs_control::ids::snapshot_key(org, &s2),
            format_version: "1.0".into(),
        },
        &store,
        Some((&links, &link)),
    )
    .await
    .unwrap();
    assert_eq!((r.outcome, r.head), (CommitOutcome::Ok, Some(s2.clone())));
    assert_eq!(*links.0.lock().unwrap(), [(s2.to_string(), link)]);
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
    portable(&db, &store, &writer, &snapshot).await;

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
    portable(&db, &store, &writer, &snapshot).await;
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
