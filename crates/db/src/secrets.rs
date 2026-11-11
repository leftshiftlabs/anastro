//! The cluster secret store, `secrets.secrets` (migration 0037, §8.2). Rows
//! hold ciphertext only: `secretd` seals each version before it's written
//! and opens it after it's read, so nothing here sees a value or a key.
//! Every write, removal, read and reveal is an event (§18.7): `secret.set`,
//! `secret.rotated`, `secret.removed`, `secret.read`, `secret.revealed`,
//! subject `secret:<path>`, with `by`, who did it.

use serde_json::json;
use time::OffsetDateTime;

use crate::{Db, emit_event};

/// A version as stored: the value under its DEK, and the DEK under the KEK.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sealed {
    pub ciphertext: Vec<u8>,
    pub wrapped_dek: Vec<u8>,
    /// Which KEK wrapped the DEK.
    pub kek_id: Vec<u8>,
}

/// What a listing shows of a secret: never its value.
#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct Entry {
    pub path: String,
    pub version: i32,
    pub consumers: Vec<String>,
    pub created_at: OffsetDateTime,
    pub rotated_at: OffsetDateTime,
}

/// One version, sealed.
#[derive(Debug, Clone)]
pub struct Stored {
    pub entry: Entry,
    pub sealed: Sealed,
}

type Row = (
    String,
    i32,
    Vec<String>,
    OffsetDateTime,
    OffsetDateTime,
    Vec<u8>,
    Vec<u8>,
    Vec<u8>,
);

/// Each secret's newest version, by path.
pub async fn list(db: &Db) -> Result<Vec<Entry>, sqlx::Error> {
    let mut conn = db.read().await?;
    sqlx::query_as(
        "select distinct on (path) path, version, consumers, created_at, rotated_at \
           from secrets.secrets order by path, version desc",
    )
    .fetch_all(&mut *conn)
    .await
}

/// `path` at `version`, or its newest.
pub async fn get(db: &Db, path: &str, version: Option<i32>) -> Result<Option<Stored>, sqlx::Error> {
    let mut conn = db.read().await?;
    let row: Option<Row> = sqlx::query_as(
        "select path, version, consumers, created_at, rotated_at, ciphertext, wrapped_dek, kek_id \
           from secrets.secrets where path = $1 and ($2::integer is null or version = $2) \
          order by version desc limit 1",
    )
    .bind(path)
    .bind(version)
    .fetch_optional(&mut *conn)
    .await?;
    Ok(row.map(
        |(path, version, consumers, created_at, rotated_at, ciphertext, wrapped_dek, kek_id)| {
            Stored {
                entry: Entry {
                    path,
                    version,
                    consumers,
                    created_at,
                    rotated_at,
                },
                sealed: Sealed {
                    ciphertext,
                    wrapped_dek,
                    kek_id,
                },
            }
        },
    ))
}

/// Write `path`'s next version, sealed by `seal` for that version number
/// (1 for a new secret). `consumers` replaces the ones it had; None keeps
/// them. The version before stays, for consumers that haven't reloaded;
/// older ones go. `rotate` names the event `secret.rotated` rather than
/// `secret.set`.
pub async fn put(
    db: &Db,
    path: &str,
    consumers: Option<&[String]>,
    by: &str,
    rotate: bool,
    seal: impl FnOnce(i32) -> Sealed,
) -> Result<Entry, sqlx::Error> {
    let mut conn = db.write().await?;
    let mut tx = conn.begin().await?;
    // Writers of one path take turns, so each gets the next version.
    sqlx::query("select pg_advisory_xact_lock(hashtextextended('anastro/secrets/' || $1, 0))")
        .bind(path)
        .execute(&mut *tx)
        .await?;
    let current: Option<(i32, Vec<String>, OffsetDateTime)> = sqlx::query_as(
        "select version, consumers, created_at from secrets.secrets \
          where path = $1 order by version desc limit 1",
    )
    .bind(path)
    .fetch_optional(&mut *tx)
    .await?;
    let version = current.as_ref().map_or(1, |c| c.0 + 1);
    let consumers = match (consumers, &current) {
        (Some(c), _) => c.to_vec(),
        (None, Some(c)) => c.1.clone(),
        (None, None) => Vec::new(),
    };
    let sealed = seal(version);
    let entry: Entry = sqlx::query_as(
        "insert into secrets.secrets \
           (path, version, ciphertext, wrapped_dek, kek_id, consumers, created_at) \
         values ($1, $2, $3, $4, $5, $6, coalesce($7, now())) \
         returning path, version, consumers, created_at, rotated_at",
    )
    .bind(path)
    .bind(version)
    .bind(&sealed.ciphertext)
    .bind(&sealed.wrapped_dek)
    .bind(&sealed.kek_id)
    .bind(&consumers)
    .bind(current.as_ref().map(|c| c.2))
    .fetch_one(&mut *tx)
    .await?;
    sqlx::query("delete from secrets.secrets where path = $1 and version < $2")
        .bind(path)
        .bind(version - 1)
        .execute(&mut *tx)
        .await?;
    emit_event(
        &mut *tx,
        if rotate {
            "secret.rotated"
        } else {
            "secret.set"
        },
        &format!("secret:{path}"),
        json!({ "path": path, "version": version, "consumers": consumers, "by": by }),
    )
    .await?;
    tx.commit().await?;
    Ok(entry)
}

/// Remove every version of `path`. False if there is none.
pub async fn remove(db: &Db, path: &str, by: &str) -> Result<bool, sqlx::Error> {
    let mut conn = db.write().await?;
    let mut tx = conn.begin().await?;
    let gone = sqlx::query("delete from secrets.secrets where path = $1")
        .bind(path)
        .execute(&mut *tx)
        .await?
        .rows_affected();
    if gone == 0 {
        return Ok(false);
    }
    emit_event(
        &mut *tx,
        "secret.removed",
        &format!("secret:{path}"),
        json!({ "path": path, "versions": gone, "by": by }),
    )
    .await?;
    tx.commit().await?;
    Ok(true)
}

/// Record that `by` read (`secret.read`) or revealed (`secret.revealed`)
/// `path` at `version`, before the value is handed over.
pub async fn record_read(
    db: &Db,
    path: &str,
    version: i32,
    by: &str,
    reveal: bool,
) -> Result<(), sqlx::Error> {
    let mut conn = db.write().await?;
    emit_event(
        &mut *conn,
        if reveal {
            "secret.revealed"
        } else {
            "secret.read"
        },
        &format!("secret:{path}"),
        json!({ "path": path, "version": version, "by": by }),
    )
    .await?;
    Ok(())
}

/// Up to `limit` versions whose DEK another KEK than `kek_id` wrapped, for a
/// rekey: `(path, version, wrapped_dek, kek_id)`.
pub async fn wrapped_by_others(
    db: &Db,
    kek_id: &[u8],
    limit: i64,
) -> Result<Vec<(String, i32, Vec<u8>, Vec<u8>)>, sqlx::Error> {
    let mut conn = db.read().await?;
    sqlx::query_as(
        "select path, version, wrapped_dek, kek_id from secrets.secrets \
          where kek_id <> $1 order by path, version limit $2",
    )
    .bind(kek_id)
    .bind(limit)
    .fetch_all(&mut *conn)
    .await
}

/// Replace a version's wrapped DEK, if `old_kek_id` still wrapped it.
pub async fn rewrap(
    db: &Db,
    path: &str,
    version: i32,
    old_kek_id: &[u8],
    wrapped_dek: &[u8],
    kek_id: &[u8],
) -> Result<bool, sqlx::Error> {
    let mut conn = db.write().await?;
    Ok(sqlx::query(
        "update secrets.secrets set wrapped_dek = $4, kek_id = $5 \
          where path = $1 and version = $2 and kek_id = $3",
    )
    .bind(path)
    .bind(version)
    .bind(old_kek_id)
    .bind(wrapped_dek)
    .bind(kek_id)
    .execute(&mut *conn)
    .await?
    .rows_affected()
        == 1)
}

/// How many versions each KEK wraps.
pub async fn kek_counts(db: &Db) -> Result<Vec<(Vec<u8>, i64)>, sqlx::Error> {
    let mut conn = db.read().await?;
    sqlx::query_as("select kek_id, count(*) from secrets.secrets group by kek_id order by 1")
        .fetch_all(&mut *conn)
        .await
}

/// Record a finished rekey (§8.3): every version's DEK is under `kek_id`.
pub async fn record_rekey(
    db: &Db,
    kek_id: &str,
    rewrapped: u64,
    by: &str,
) -> Result<(), sqlx::Error> {
    let mut conn = db.write().await?;
    emit_event(
        &mut *conn,
        "secret.rekeyed",
        "secret:*",
        json!({ "kek": kek_id, "rewrapped": rewrapped, "by": by }),
    )
    .await?;
    Ok(())
}
