//! Migrations wait out a major upgrade (§6.5). Needs Postgres, as `auth.rs` does.

use anastro_db::{Db, MIGRATIONS_SETTING, PgPool};
use uuid::Uuid;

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

#[sqlx::test(migrations = false)]
async fn dwfs_grant_fence_migration_invalidates_existing_ro_leases(pool: PgPool) {
    use sqlx::migrate::Migrate;

    let mut conn = pool.acquire().await.unwrap();
    conn.ensure_migrations_table("_sqlx_migrations")
        .await
        .unwrap();
    for migration in anastro_db::MIGRATOR.iter().filter(|m| m.version < 44) {
        conn.apply("_sqlx_migrations", migration).await.unwrap();
    }
    let (org, lineage, workspace, lease) = (
        Uuid::now_v7(),
        Uuid::now_v7(),
        Uuid::now_v7(),
        Uuid::now_v7(),
    );
    let snapshot = format!("{}{}", "0".repeat(32), lease.simple());
    sqlx::query("insert into auth.orgs (id, name) values ($1, 'migration-test')")
        .bind(org)
        .execute(&mut *conn)
        .await
        .unwrap();
    sqlx::query("insert into dwfs.orgs (org_id) values ($1)")
        .bind(org)
        .execute(&mut *conn)
        .await
        .unwrap();
    sqlx::query("insert into dwfs.lineages (id, org_id) values ($1, $2)")
        .bind(lineage)
        .bind(org)
        .execute(&mut *conn)
        .await
        .unwrap();
    sqlx::query(
        "insert into dwfs.workspaces (id, org_id, lineage_id, name) values ($1, $2, $3, 'old')",
    )
    .bind(workspace)
    .bind(org)
    .bind(lineage)
    .execute(&mut *conn)
    .await
    .unwrap();
    sqlx::query(
        "insert into dwfs.snapshots \
         (id, org_id, lineage_id, workspace_id, epoch, state, format_version, manifest_key, portable_at) \
         values ($1, $2, $3, $4, 1, 'portable', '1.0', $5, now())",
    )
    .bind(&snapshot)
    .bind(org)
    .bind(lineage)
    .bind(workspace)
    .bind(format!("o/{org}/snap/{snapshot}"))
    .execute(&mut *conn)
    .await
    .unwrap();
    sqlx::query(
        "insert into dwfs.grants (workspace_id, runner, mode, expires_at) \
         values ($1, 'reader', 'ro', now() + interval '1 hour')",
    )
    .bind(workspace)
    .execute(&mut *conn)
    .await
    .unwrap();
    sqlx::query(
        "insert into dwfs.leases \
         (id, org_id, workspace_id, lineage_id, snapshot_id, mode, epoch, runner, expires_at) \
         values ($1, $2, $3, $4, $5, 'ro', 1, 'reader', now() + interval '1 hour')",
    )
    .bind(lease)
    .bind(org)
    .bind(workspace)
    .bind(lineage)
    .bind(&snapshot)
    .execute(&mut *conn)
    .await
    .unwrap();
    drop(conn);

    anastro_db::MIGRATOR.run(&pool).await.unwrap();
    let (released, expired, generation, grant_generation): (bool, bool, i64, i64) = sqlx::query_as(
        "select l.released_at is not null, l.expires_at <= now(), g.generation, l.grant_generation \
             from dwfs.leases l join dwfs.grants g on g.workspace_id = l.workspace_id \
             where l.id = $1",
    )
    .bind(lease)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        (released, expired, generation, grant_generation),
        (true, true, 1, 0)
    );

    let legacy_lease = Uuid::now_v7();
    sqlx::query(
        "insert into dwfs.leases \
         (id, org_id, workspace_id, lineage_id, snapshot_id, mode, epoch, runner, expires_at) \
         values ($1, $2, $3, $4, $5, 'ro', 1, 'reader', now() + interval '1 hour')",
    )
    .bind(legacy_lease)
    .bind(org)
    .bind(workspace)
    .bind(lineage)
    .bind(&snapshot)
    .execute(&pool)
    .await
    .unwrap();
    let stamped: (i64,) = sqlx::query_as("select grant_generation from dwfs.leases where id = $1")
        .bind(legacy_lease)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(
        stamped.0, 1,
        "the trigger fences inserts from an older apid"
    );

    sqlx::query(
        "update dwfs.grants set revoked_at = now(), generation = generation + 1 \
         where workspace_id = $1 and runner = 'reader'",
    )
    .bind(workspace)
    .execute(&pool)
    .await
    .unwrap();
    let renewal =
        sqlx::query("update dwfs.leases set expires_at = now() + interval '2 hours' where id = $1")
            .bind(legacy_lease)
            .execute(&pool)
            .await;
    assert!(
        renewal.is_err(),
        "the trigger fences renewal from an older apid"
    );
}

#[sqlx::test(migrations = false)]
async fn garage_security_migrations_upgrade_current_main_without_trusting_legacy_rows(
    pool: PgPool,
) {
    use sqlx::migrate::Migrate;

    let mut conn = pool.acquire().await.unwrap();
    conn.ensure_migrations_table("_sqlx_migrations")
        .await
        .unwrap();
    for migration in anastro_db::MIGRATOR.iter().filter(|m| m.version < 89) {
        conn.apply("_sqlx_migrations", migration).await.unwrap();
    }

    let org = Uuid::now_v7();
    let lineage = Uuid::now_v7();
    let workspace = Uuid::now_v7();
    let snapshot = "a".repeat(64);
    sqlx::query("insert into auth.orgs (id, name) values ($1, 'garage-upgrade-test')")
        .bind(org)
        .execute(&mut *conn)
        .await
        .unwrap();
    sqlx::query("insert into dwfs.orgs (org_id) values ($1)")
        .bind(org)
        .execute(&mut *conn)
        .await
        .unwrap();
    sqlx::query("insert into dwfs.lineages (id, org_id) values ($1, $2)")
        .bind(lineage)
        .bind(org)
        .execute(&mut *conn)
        .await
        .unwrap();
    sqlx::query(
        "insert into dwfs.workspaces (id, org_id, lineage_id, name) values ($1, $2, $3, 'old')",
    )
    .bind(workspace)
    .bind(org)
    .bind(lineage)
    .execute(&mut *conn)
    .await
    .unwrap();
    sqlx::query(
        "insert into dwfs.snapshots \
         (id, org_id, lineage_id, workspace_id, epoch, state, format_version, manifest_key, portable_at) \
         values ($1, $2, $3, $4, 1, 'portable', '1.0', $5, now())",
    )
    .bind(&snapshot)
    .bind(org)
    .bind(lineage)
    .bind(workspace)
    .bind(format!("o/{org}/snap/{snapshot}"))
    .execute(&mut *conn)
    .await
    .unwrap();
    drop(conn);

    anastro_db::MIGRATOR.run(&pool).await.unwrap();

    let (state, portable, verified): (String, bool, bool) = sqlx::query_as(
        "select state, portable_at is not null, verified_at is not null \
         from dwfs.snapshots where id = $1",
    )
    .bind(&snapshot)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(state, "sealed");
    assert!(!portable);
    assert!(!verified);

    let tables: i64 = sqlx::query_scalar(
        "select count(*) from information_schema.tables \
         where (table_schema, table_name) in \
         (('objects', 'garage_put_once'), ('dwfs', 'object_quotas'), ('dwfs', 'object_accounting'))",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(tables, 3);
}
