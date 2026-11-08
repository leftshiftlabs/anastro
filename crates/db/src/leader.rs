//! Leader-only work (§2.1): `schedd` runs on every control-plane node, and the
//! one holding a session-level `pg_try_advisory_lock` does the work. The lock
//! lives on a connection of its own; it ends with that connection, after a
//! failover say, and whoever takes it next leads.

use sqlx::{Connection, PgConnection};

use crate::Db;

/// `schedd`'s lock: scheduling, reconcilers, DWFS GC and repacking.
pub const SCHEDD: i64 = 0x616e_6173_7472_6f01;

pub struct Leadership {
    conn: PgConnection,
    key: i64,
}

impl Leadership {
    /// Lead, if nobody else does.
    pub async fn try_acquire(db: &Db, key: i64) -> Result<Option<Self>, sqlx::Error> {
        let mut conn = db.pool().acquire().await?.detach();
        let (got,): (bool,) = sqlx::query_as("select pg_try_advisory_lock($1)")
            .bind(key)
            .fetch_one(&mut conn)
            .await?;
        Ok(got.then_some(Self { conn, key }))
    }

    /// Whether the lock's connection is still there: the lock is as long as
    /// it is.
    pub async fn held(&mut self) -> bool {
        sqlx::query("select 1")
            .execute(&mut self.conn)
            .await
            .is_ok()
    }

    pub async fn release(mut self) {
        sqlx::query("select pg_advisory_unlock($1)")
            .bind(self.key)
            .execute(&mut self.conn)
            .await
            .ok();
        self.conn.close().await.ok();
    }
}
