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

/// Every table has a primary key (§6.4): a major upgrade replicates them
/// logically, which needs one (§6.5), and refuses to start without.
#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn every_table_has_a_primary_key(pool: PgPool) {
    let missing: Vec<String> = sqlx::query_scalar(
        "select n.nspname || '.' || c.relname from pg_class c \
         join pg_namespace n on n.oid = c.relnamespace \
         where c.relkind in ('r', 'p') \
           and n.nspname not in ('pg_catalog', 'information_schema') \
           and not exists (select 1 from pg_constraint k where k.conrelid = c.oid and k.contype = 'p') \
         order by 1",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    assert!(
        missing.is_empty(),
        "tables without a primary key: {missing:?}"
    );
}
