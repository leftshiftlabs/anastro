//! DWFS GC under schedd (§13.12): due on its schedule and for a reindex.

use std::sync::Arc;
use std::time::Duration;

use anastro_db::{Db, PgPool};
use anastro_scheduler::Gc;
use dwfs_control::gc::GcOptions;
use dwfs_control::store::MemoryStore;
use time::OffsetDateTime;

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn gc_runs_on_its_schedule_and_for_a_reindex(pool: PgPool) {
    let db = Db::from(pool);
    let gc = Gc {
        schedule: "daily 04:30".parse().unwrap(),
        options: GcOptions {
            extra_roots: vec![anastro_db::threads::LINK_ROOTS.into()],
            ..GcOptions::default()
        },
        store: Arc::new(MemoryStore::new()),
        retry_after: Duration::from_secs(300),
    };
    let now = OffsetDateTime::now_utc();
    assert!(gc.due(&db, now).await.unwrap(), "never ran");
    let org = uuid::Uuid::now_v7();
    sqlx::query("insert into auth.orgs (id, name) values ($1, 'acme')")
        .bind(org)
        .execute(db.pool())
        .await
        .unwrap();
    let mut conn = db.write().await.unwrap();
    dwfs_control::catalog::ensure_org(&mut conn, org)
        .await
        .unwrap();
    drop(conn);

    let report = gc.run(&db).await.unwrap();
    assert_eq!(report.orgs.len(), 1);
    assert!(
        report.orgs[0].errors.is_empty(),
        "{:?}",
        report.orgs[0].errors
    );
    assert!(!gc.due(&db, OffsetDateTime::now_utc()).await.unwrap());
    let tomorrow = OffsetDateTime::now_utc() + time::Duration::days(1);
    assert!(gc.due(&db, tomorrow).await.unwrap());

    let mut conn = db.write().await.unwrap();
    dwfs_control::restore::request_reindex(&mut conn, now)
        .await
        .unwrap();
    drop(conn);
    assert!(gc.due(&db, OffsetDateTime::now_utc()).await.unwrap());
}
