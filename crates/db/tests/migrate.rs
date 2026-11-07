//! Migrations wait out a major upgrade (§6.5). Needs Postgres, as `auth.rs` does.

use anastro_db::{Db, MIGRATIONS_SETTING, PgPool};

async fn set(pool: &PgPool, frozen: bool) {
    let (db,): (String,) = sqlx::query_as("select current_database()")
        .fetch_one(pool)
        .await
        .unwrap();
    let q = if frozen {
        format!("alter database \"{db}\" set {MIGRATIONS_SETTING} = 'frozen'")
    } else {
        format!("alter database \"{db}\" reset {MIGRATIONS_SETTING}")
    };
    sqlx::raw_sql(sqlx::AssertSqlSafe(q))
        .execute(pool)
        .await
        .unwrap();
}

async fn applied(pool: &PgPool) -> Option<i64> {
    sqlx::query_scalar("select count(*) from _sqlx_migrations")
        .fetch_one(pool)
        .await
        .ok()
}

#[sqlx::test(migrations = false)]
async fn frozen_migrations_wait_and_then_run(pool: PgPool) {
    let db = Db::from(pool.clone());
    set(&pool, true).await;
    assert!(!anastro_db::migrate(&db).await.unwrap());
    // Not even the migrations table: that's DDL too.
    assert_eq!(applied(&pool).await, None);

    set(&pool, false).await;
    assert!(anastro_db::migrate(&db).await.unwrap());
    let all = anastro_db::MIGRATOR.iter().count() as i64;
    assert_eq!(applied(&pool).await, Some(all));

    // Frozen with nothing pending is done.
    set(&pool, true).await;
    assert!(anastro_db::migrate(&db).await.unwrap());
}
