//! Garage object quota races, lease recovery, and reconciliation. Needs Postgres.

use std::time::Duration;

use anastro_db::object_quota::{self, Error, ObjectKind, Reserved};
use anastro_db::{Db, PgPool};
use uuid::Uuid;

async fn make_org(pool: &PgPool, name: &str) -> Uuid {
    let id = Uuid::now_v7();
    sqlx::query("insert into auth.orgs (id, name) values ($1, $2)")
        .bind(id)
        .bind(name)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("insert into dwfs.orgs (org_id) values ($1)")
        .bind(id)
        .execute(pool)
        .await
        .unwrap();
    id
}

fn key(org: Uuid, n: usize) -> String {
    format!("o/{org}/packs/{n:064x}")
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn put_once_fence_can_take_over_without_stale_release(pool: PgPool) {
    let db = Db::from(pool.clone());
    let org = make_org(&pool, "fenced-takeover").await;
    let key = key(org, 99);
    let Reserved::New(old) = object_quota::reserve(
        &db,
        org,
        &key,
        ObjectKind::Pack,
        10,
        100,
        Duration::from_secs(30),
    )
    .await
    .unwrap() else {
        panic!("first lease was not new");
    };
    let Reserved::New(current) = object_quota::reserve_fenced(
        &db,
        org,
        &key,
        ObjectKind::Pack,
        10,
        100,
        Duration::from_secs(30),
    )
    .await
    .unwrap() else {
        panic!("fenced lease was not new");
    };
    assert_ne!(old.lease, current.lease);
    assert!(!object_quota::release_reservation(&db, &old).await.unwrap());
    object_quota::commit(&db, &current).await.unwrap();
    let counters: (i64, i64) = sqlx::query_as(
        "select reserved_bytes, committed_bytes from dwfs.object_quotas where org_id=$1",
    )
    .bind(org)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(counters, (0, 10));
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn concurrent_gateways_cannot_oversubscribe_an_org(pool: PgPool) {
    let db = Db::from(pool.clone());
    let org = make_org(&pool, "race").await;
    let mut uploads = Vec::new();
    for n in 0..32 {
        let db = db.clone();
        uploads.push(tokio::spawn(async move {
            object_quota::reserve(
                &db,
                org,
                &key(org, n),
                ObjectKind::Pack,
                10,
                100,
                Duration::from_secs(30),
            )
            .await
        }));
    }
    let mut admitted = Vec::new();
    let mut rejected = 0;
    for upload in uploads {
        match upload.await.unwrap() {
            Ok(Reserved::New(r)) => admitted.push(r),
            Err(Error::QuotaExceeded) => rejected += 1,
            other => panic!("unexpected reservation result: {other:?}"),
        }
    }
    assert_eq!((admitted.len(), rejected), (10, 22));
    let counters: (i64, i64) = sqlx::query_as(
        "select reserved_bytes, committed_bytes from dwfs.object_quotas where org_id = $1",
    )
    .bind(org)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(counters, (100, 0));
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn quota_boundary_retry_and_integer_limits_fail_closed(pool: PgPool) {
    let db = Db::from(pool.clone());
    let org = make_org(&pool, "boundary").await;
    let object = key(org, 1);
    let Reserved::New(mut reservation) = object_quota::reserve(
        &db,
        org,
        &object,
        ObjectKind::Pack,
        100,
        100,
        Duration::from_secs(30),
    )
    .await
    .unwrap() else {
        panic!("new reservation")
    };
    assert!(matches!(
        object_quota::reserve(
            &db,
            org,
            &object,
            ObjectKind::Pack,
            100,
            100,
            Duration::from_secs(30)
        )
        .await,
        Err(Error::Busy)
    ));
    object_quota::resize(&db, &mut reservation, 99)
        .await
        .unwrap();
    object_quota::commit(&db, &reservation).await.unwrap();
    assert_eq!(
        object_quota::reserve(
            &db,
            org,
            &object,
            ObjectKind::Pack,
            99,
            100,
            Duration::from_secs(30)
        )
        .await
        .unwrap(),
        Reserved::AlreadyCommitted
    );
    assert!(matches!(
        object_quota::reserve(
            &db,
            org,
            &key(org, 2),
            ObjectKind::Pack,
            2,
            100,
            Duration::from_secs(30)
        )
        .await,
        Err(Error::QuotaExceeded)
    ));
    assert!(matches!(
        object_quota::reserve(
            &db,
            org,
            &key(org, 3),
            ObjectKind::Pack,
            u64::MAX,
            u64::MAX,
            Duration::from_secs(30)
        )
        .await,
        Err(Error::Invalid(_))
    ));
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn expiry_recovers_capacity_without_stale_release(pool: PgPool) {
    let db = Db::from(pool.clone());
    let org = make_org(&pool, "leases").await;
    let abandoned = key(org, 1);
    let Reserved::New(old) = object_quota::reserve(
        &db,
        org,
        &abandoned,
        ObjectKind::Pack,
        80,
        100,
        Duration::from_secs(1),
    )
    .await
    .unwrap() else {
        panic!("new reservation")
    };
    sqlx::query(
        "update dwfs.object_accounting set lease_expires_at = now() - interval '1 second' \
         where object_key = $1",
    )
    .bind(&abandoned)
    .execute(&pool)
    .await
    .unwrap();
    let Reserved::New(new) = object_quota::reserve(
        &db,
        org,
        &key(org, 2),
        ObjectKind::Pack,
        60,
        100,
        Duration::from_secs(30),
    )
    .await
    .unwrap() else {
        panic!("reservation after abandoned upload")
    };
    assert_ne!(old.lease, new.lease);
    assert!(!object_quota::release_reservation(&db, &old).await.unwrap());
    object_quota::renew(&db, &new, Duration::from_secs(30))
        .await
        .unwrap();
    object_quota::commit(&db, &new).await.unwrap();
    let counters: (i64, i64) = sqlx::query_as(
        "select reserved_bytes, committed_bytes from dwfs.object_quotas where org_id = $1",
    )
    .bind(org)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(counters, (0, 60));
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn delete_is_idempotent_and_accounting_survives_restart(pool: PgPool) {
    let org = make_org(&pool, "restart").await;
    let object = key(org, 1);
    let first = Db::from(pool.clone());
    let Reserved::New(reservation) = object_quota::reserve(
        &first,
        org,
        &object,
        ObjectKind::Pack,
        73,
        100,
        Duration::from_secs(30),
    )
    .await
    .unwrap() else {
        panic!("new reservation")
    };
    object_quota::commit(&first, &reservation).await.unwrap();
    drop(first);

    let restarted = Db::from(pool.clone());
    assert!(
        object_quota::release_object(&restarted, org, &object)
            .await
            .unwrap()
    );
    assert!(
        !object_quota::release_object(&restarted, org, &object)
            .await
            .unwrap()
    );
    let counters: (i64, i64) = sqlx::query_as(
        "select reserved_bytes, committed_bytes from dwfs.object_quotas where org_id = $1",
    )
    .bind(org)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(counters, (0, 0));
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn reconciliation_adopts_orphans_and_releases_missing_objects(pool: PgPool) {
    let db = Db::from(pool.clone());
    let org = make_org(&pool, "reconcile").await;
    let missing = key(org, 1);
    let present = key(org, 2);
    object_quota::adopt(&db, org, &missing, ObjectKind::Pack, 40, 50)
        .await
        .unwrap();
    let started = object_quota::reconciliation_started(&db).await.unwrap();
    object_quota::adopt(&db, org, &present, ObjectKind::Snapshot, 30, 50)
        .await
        .unwrap();
    assert_eq!(object_quota::release_unseen(&db, started).await.unwrap(), 1);
    let counters: (i64, i64) = sqlx::query_as(
        "select reserved_bytes, committed_bytes from dwfs.object_quotas where org_id = $1",
    )
    .bind(org)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(counters, (0, 30));

    let other = make_org(&pool, "other").await;
    assert!(matches!(
        object_quota::adopt(&db, other, &present, ObjectKind::Snapshot, 30, 50).await,
        Err(Error::Invalid(_))
    ));
}
