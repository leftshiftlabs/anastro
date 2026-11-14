//! Durable per-org byte accounting for Garage-backed DWFS objects.

use std::time::Duration;

use thiserror::Error;
use time::OffsetDateTime;
use uuid::Uuid;

use crate::Db;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ObjectKind {
    Pack,
    Snapshot,
}

impl ObjectKind {
    fn as_str(self) -> &'static str {
        match self {
            Self::Pack => "pack",
            Self::Snapshot => "snapshot",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reservation {
    pub org: Uuid,
    pub key: String,
    pub lease: Uuid,
    pub bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reserved {
    New(Reservation),
    AlreadyCommitted,
}

#[derive(Debug, Error)]
pub enum Error {
    #[error("the organization object quota is exhausted")]
    QuotaExceeded,
    #[error("another uploader holds this object's reservation")]
    Busy,
    #[error("the upload reservation is stale")]
    Stale,
    #[error("the object accounting request is invalid: {0}")]
    Invalid(&'static str),
    #[error(transparent)]
    Database(#[from] sqlx::Error),
}

fn amount(bytes: u64) -> Result<i64, Error> {
    i64::try_from(bytes).map_err(|_| Error::Invalid("byte count exceeds PostgreSQL bigint"))
}

fn lease_seconds(lease: Duration) -> Result<i64, Error> {
    i64::try_from(lease.as_secs())
        .ok()
        .filter(|seconds| *seconds > 0)
        .ok_or(Error::Invalid(
            "lease must be between 1 second and i64::MAX seconds",
        ))
}

/// Set the configured limit on existing org rows. New orgs receive the same
/// limit lazily on their first reservation or adoption.
pub async fn configure(db: &Db, quota: u64) -> Result<(), Error> {
    let quota = amount(quota)?;
    if quota == 0 {
        return Err(Error::Invalid("quota must be greater than zero"));
    }
    let mut conn = db.write().await?;
    sqlx::query("update dwfs.object_quotas set quota_bytes = $1")
        .bind(quota)
        .execute(&mut *conn)
        .await?;
    Ok(())
}

async fn lock_quota(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    org: Uuid,
    quota: i64,
) -> Result<(i64, i64), Error> {
    sqlx::query(
        "insert into dwfs.object_quotas (org_id, quota_bytes) values ($1, $2) \
         on conflict (org_id) do update set quota_bytes = excluded.quota_bytes",
    )
    .bind(org)
    .bind(quota)
    .execute(&mut **tx)
    .await?;
    Ok(sqlx::query_as(
        "select reserved_bytes, committed_bytes from dwfs.object_quotas \
         where org_id = $1 for update",
    )
    .bind(org)
    .fetch_one(&mut **tx)
    .await?)
}

fn fits(reserved: i64, committed: i64, add: i64, quota: i64) -> bool {
    reserved
        .checked_add(committed)
        .and_then(|used| used.checked_add(add))
        .is_some_and(|used| used <= quota)
}

async fn reclaim_expired(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    org: Uuid,
    reserved: i64,
) -> Result<i64, Error> {
    let expired: Vec<(i64,)> = sqlx::query_as(
        "select size_bytes from dwfs.object_accounting \
         where org_id = $1 and state = 'reserved' and lease_expires_at <= now() for update",
    )
    .bind(org)
    .fetch_all(&mut **tx)
    .await?;
    if expired.is_empty() {
        return Ok(reserved);
    }
    let bytes = expired.into_iter().try_fold(0i64, |total, (bytes,)| {
        total
            .checked_add(bytes)
            .ok_or(Error::Invalid("expired reservation byte counter overflow"))
    })?;
    let reserved = reserved
        .checked_sub(bytes)
        .ok_or(Error::Invalid("reserved byte counter underflow"))?;
    sqlx::query(
        "update dwfs.object_accounting set state = 'released', size_bytes = 0, \
           lease_id = null, lease_expires_at = null, released_at = now(), updated_at = now() \
         where org_id = $1 and state = 'reserved' and lease_expires_at <= now()",
    )
    .bind(org)
    .execute(&mut **tx)
    .await?;
    sqlx::query("update dwfs.object_quotas set reserved_bytes = $2 where org_id = $1")
        .bind(org)
        .bind(reserved)
        .execute(&mut **tx)
        .await?;
    Ok(reserved)
}

/// Reserve bytes before the gateway reads or publishes an object. The org
/// quota row is the serialization point shared by every gateway.
pub async fn reserve(
    db: &Db,
    org: Uuid,
    key: &str,
    kind: ObjectKind,
    bytes: u64,
    quota: u64,
    lease_for: Duration,
) -> Result<Reserved, Error> {
    reserve_inner(db, org, key, kind, bytes, quota, lease_for, false).await
}

/// Replace an uploader's live lease after the caller has acquired the
/// immutable put-once fence for this key. The fence proves no prior uploader
/// can still publish; the new lease token prevents its stale cleanup from
/// releasing this reservation.
pub async fn reserve_fenced(
    db: &Db,
    org: Uuid,
    key: &str,
    kind: ObjectKind,
    bytes: u64,
    quota: u64,
    lease_for: Duration,
) -> Result<Reserved, Error> {
    reserve_inner(db, org, key, kind, bytes, quota, lease_for, true).await
}

#[allow(clippy::too_many_arguments)]
async fn reserve_inner(
    db: &Db,
    org: Uuid,
    key: &str,
    kind: ObjectKind,
    bytes: u64,
    quota: u64,
    lease_for: Duration,
    fenced: bool,
) -> Result<Reserved, Error> {
    let (bytes, quota, lease_for) = (amount(bytes)?, amount(quota)?, lease_seconds(lease_for)?);
    if quota == 0 {
        return Err(Error::Invalid("quota must be greater than zero"));
    }
    let mut conn = db.write().await?;
    let mut tx = conn.begin().await?;
    let (reserved, committed) = lock_quota(&mut tx, org, quota).await?;
    let mut reserved = reclaim_expired(&mut tx, org, reserved).await?;
    let current: Option<(Uuid, String, Option<Uuid>, bool, i64)> = sqlx::query_as(
        "select org_id, state, lease_id, \
                lease_expires_at is not null and lease_expires_at > now() \
                , size_bytes \
         from dwfs.object_accounting where object_key = $1 for update",
    )
    .bind(key)
    .fetch_optional(&mut *tx)
    .await?;
    if let Some((owner, state, _, live, current_bytes)) = &current {
        if *owner != org {
            return Err(Error::Invalid(
                "an object key cannot move between organizations",
            ));
        }
        if state == "committed" {
            tx.commit().await?;
            return Ok(Reserved::AlreadyCommitted);
        }
        if state == "reserved" && *live && !fenced {
            tx.commit().await?;
            return Err(Error::Busy);
        }
        if state == "reserved" && *live {
            reserved = reserved
                .checked_sub(*current_bytes)
                .ok_or(Error::Invalid("reserved byte counter underflow"))?;
        } else if state == "reserved" {
            return Err(Error::Invalid("expired reservation was not reclaimed"));
        }
    }
    if !fits(reserved, committed, bytes, quota) {
        tx.commit().await?;
        return Err(Error::QuotaExceeded);
    }
    let lease = Uuid::now_v7();
    sqlx::query("update dwfs.object_quotas set reserved_bytes = $2 where org_id = $1")
        .bind(org)
        .bind(reserved + bytes)
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "insert into dwfs.object_accounting \
           (object_key, org_id, kind, state, size_bytes, lease_id, lease_expires_at) \
         values ($1, $2, $3, 'reserved', $4, $5, now() + make_interval(secs => $6)) \
         on conflict (object_key) do update set \
           kind = excluded.kind, state = 'reserved', size_bytes = excluded.size_bytes, \
           lease_id = excluded.lease_id, lease_expires_at = excluded.lease_expires_at, \
           committed_at = null, released_at = null, updated_at = now()",
    )
    .bind(key)
    .bind(org)
    .bind(kind.as_str())
    .bind(bytes)
    .bind(lease)
    .bind(lease_for)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(Reserved::New(Reservation {
        org,
        key: key.to_owned(),
        lease,
        bytes: bytes as u64,
    }))
}

/// Reconcile a declared or maximum reservation with the bytes the gateway
/// actually accepted. Growing remains subject to the quota.
pub async fn resize(db: &Db, reservation: &mut Reservation, actual: u64) -> Result<(), Error> {
    let actual = amount(actual)?;
    let mut conn = db.write().await?;
    let mut tx = conn.begin().await?;
    let (reserved, committed, quota): (i64, i64, i64) = sqlx::query_as(
        "select q.reserved_bytes, q.committed_bytes, q.quota_bytes \
         from dwfs.object_quotas q where q.org_id = $1 for update",
    )
    .bind(reservation.org)
    .fetch_one(&mut *tx)
    .await?;
    let old: Option<(i64,)> = sqlx::query_as(
        "select size_bytes from dwfs.object_accounting \
         where object_key = $1 and org_id = $2 and state = 'reserved' and lease_id = $3 \
           and lease_expires_at > now() for update",
    )
    .bind(&reservation.key)
    .bind(reservation.org)
    .bind(reservation.lease)
    .fetch_optional(&mut *tx)
    .await?;
    let Some((old,)) = old else {
        return Err(Error::Stale);
    };
    let without_old = reserved
        .checked_sub(old)
        .ok_or(Error::Invalid("reserved byte counter underflow"))?;
    if !fits(without_old, committed, actual, quota) {
        return Err(Error::QuotaExceeded);
    }
    sqlx::query("update dwfs.object_quotas set reserved_bytes = $2 where org_id = $1")
        .bind(reservation.org)
        .bind(without_old + actual)
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "update dwfs.object_accounting set size_bytes = $2, updated_at = now() \
         where object_key = $1 and lease_id = $3",
    )
    .bind(&reservation.key)
    .bind(actual)
    .bind(reservation.lease)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    reservation.bytes = actual as u64;
    Ok(())
}

pub async fn renew(db: &Db, reservation: &Reservation, lease_for: Duration) -> Result<(), Error> {
    let seconds = lease_seconds(lease_for)?;
    let mut conn = db.write().await?;
    let changed = sqlx::query(
        "update dwfs.object_accounting \
         set lease_expires_at = now() + make_interval(secs => $4), updated_at = now() \
         where object_key = $1 and org_id = $2 and state = 'reserved' and lease_id = $3 \
           and lease_expires_at > now()",
    )
    .bind(&reservation.key)
    .bind(reservation.org)
    .bind(reservation.lease)
    .bind(seconds)
    .execute(&mut *conn)
    .await?;
    if changed.rows_affected() == 1 {
        Ok(())
    } else {
        Err(Error::Stale)
    }
}

/// Move a live reservation to committed. Replays with the same token are
/// harmless and never double-charge the org.
pub async fn commit(db: &Db, reservation: &Reservation) -> Result<(), Error> {
    let mut conn = db.write().await?;
    let mut tx = conn.begin().await?;
    commit_in(&mut tx, reservation).await?;
    tx.commit().await?;
    Ok(())
}

/// Commit a reservation inside the caller's transaction. This lets the
/// gateway publish its immutable-key ledger and quota charge atomically.
pub async fn commit_in(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    reservation: &Reservation,
) -> Result<(), Error> {
    let (reserved, committed): (i64, i64) = sqlx::query_as(
        "select reserved_bytes, committed_bytes from dwfs.object_quotas \
         where org_id = $1 for update",
    )
    .bind(reservation.org)
    .fetch_one(&mut **tx)
    .await?;
    let row: Option<(String, i64, Option<Uuid>)> = sqlx::query_as(
        "select state, size_bytes, lease_id from dwfs.object_accounting \
         where object_key = $1 and org_id = $2 for update",
    )
    .bind(&reservation.key)
    .bind(reservation.org)
    .fetch_optional(&mut **tx)
    .await?;
    let Some((state, bytes, lease)) = row else {
        return Err(Error::Stale);
    };
    if state == "committed" && lease.is_none() {
        return Ok(());
    }
    if state != "reserved" || lease != Some(reservation.lease) {
        return Err(Error::Stale);
    }
    let reserved = reserved
        .checked_sub(bytes)
        .ok_or(Error::Invalid("reserved byte counter underflow"))?;
    let committed = committed
        .checked_add(bytes)
        .ok_or(Error::Invalid("committed byte counter overflow"))?;
    sqlx::query(
        "update dwfs.object_quotas set reserved_bytes = $2, committed_bytes = $3 \
         where org_id = $1",
    )
    .bind(reservation.org)
    .bind(reserved)
    .bind(committed)
    .execute(&mut **tx)
    .await?;
    sqlx::query(
        "update dwfs.object_accounting set state = 'committed', lease_id = null, \
           lease_expires_at = null, committed_at = now(), updated_at = now() \
         where object_key = $1",
    )
    .bind(&reservation.key)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// Release only this lease. A stale uploader cannot release its successor's
/// reservation, and a repeated release changes no counters.
pub async fn release_reservation(db: &Db, reservation: &Reservation) -> Result<bool, Error> {
    let mut conn = db.write().await?;
    let mut tx = conn.begin().await?;
    let (reserved,): (i64,) = sqlx::query_as(
        "select reserved_bytes from dwfs.object_quotas where org_id = $1 for update",
    )
    .bind(reservation.org)
    .fetch_one(&mut *tx)
    .await?;
    let row: Option<(i64,)> = sqlx::query_as(
        "select size_bytes from dwfs.object_accounting \
         where object_key = $1 and org_id = $2 and state = 'reserved' and lease_id = $3 for update",
    )
    .bind(&reservation.key)
    .bind(reservation.org)
    .bind(reservation.lease)
    .fetch_optional(&mut *tx)
    .await?;
    let Some((bytes,)) = row else {
        tx.commit().await?;
        return Ok(false);
    };
    let reserved = reserved
        .checked_sub(bytes)
        .ok_or(Error::Invalid("reserved byte counter underflow"))?;
    sqlx::query("update dwfs.object_quotas set reserved_bytes = $2 where org_id = $1")
        .bind(reservation.org)
        .bind(reserved)
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "update dwfs.object_accounting set state = 'released', size_bytes = 0, \
           lease_id = null, lease_expires_at = null, released_at = now(), updated_at = now() \
         where object_key = $1",
    )
    .bind(&reservation.key)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(true)
}

/// Release a committed object after Garage has deleted it.
pub async fn release_object(db: &Db, org: Uuid, key: &str) -> Result<bool, Error> {
    let mut conn = db.write().await?;
    let mut tx = conn.begin().await?;
    let (committed,): (i64,) = sqlx::query_as(
        "select committed_bytes from dwfs.object_quotas where org_id = $1 for update",
    )
    .bind(org)
    .fetch_one(&mut *tx)
    .await?;
    let row: Option<(i64,)> = sqlx::query_as(
        "select size_bytes from dwfs.object_accounting \
         where object_key = $1 and org_id = $2 and state = 'committed' for update",
    )
    .bind(key)
    .bind(org)
    .fetch_optional(&mut *tx)
    .await?;
    let Some((bytes,)) = row else {
        tx.commit().await?;
        return Ok(false);
    };
    let committed = committed
        .checked_sub(bytes)
        .ok_or(Error::Invalid("committed byte counter underflow"))?;
    sqlx::query("update dwfs.object_quotas set committed_bytes = $2 where org_id = $1")
        .bind(org)
        .bind(committed)
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "update dwfs.object_accounting set state = 'released', size_bytes = 0, \
           released_at = now(), updated_at = now() where object_key = $1",
    )
    .bind(key)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(true)
}

/// Count an object discovered in Garage. This converts an uploader that
/// crashed after PUT into committed and may put an org over quota, but never
/// hides bytes that already exist.
pub async fn adopt(
    db: &Db,
    org: Uuid,
    key: &str,
    kind: ObjectKind,
    bytes: u64,
    quota: u64,
) -> Result<(), Error> {
    let (bytes, quota) = (amount(bytes)?, amount(quota)?);
    let mut conn = db.write().await?;
    let mut tx = conn.begin().await?;
    let (mut reserved, mut committed) = lock_quota(&mut tx, org, quota).await?;
    let row: Option<(Uuid, String, i64)> = sqlx::query_as(
        "select org_id, state, size_bytes from dwfs.object_accounting \
         where object_key = $1 for update",
    )
    .bind(key)
    .fetch_optional(&mut *tx)
    .await?;
    if let Some((owner, state, old)) = row {
        if owner != org {
            return Err(Error::Invalid(
                "an object key cannot move between organizations",
            ));
        }
        match state.as_str() {
            "reserved" => {
                reserved = reserved
                    .checked_sub(old)
                    .ok_or(Error::Invalid("reserved byte counter underflow"))?;
            }
            "committed" => {
                committed = committed
                    .checked_sub(old)
                    .ok_or(Error::Invalid("committed byte counter underflow"))?;
            }
            "released" => {}
            _ => return Err(Error::Invalid("unknown object state")),
        }
    }
    committed = committed
        .checked_add(bytes)
        .ok_or(Error::Invalid("committed byte counter overflow"))?;
    sqlx::query(
        "update dwfs.object_quotas set reserved_bytes = $2, committed_bytes = $3 \
         where org_id = $1",
    )
    .bind(org)
    .bind(reserved)
    .bind(committed)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "insert into dwfs.object_accounting \
           (object_key, org_id, kind, state, size_bytes, committed_at, last_seen_at) \
         values ($1, $2, $3, 'committed', $4, now(), now()) \
         on conflict (object_key) do update set kind = excluded.kind, state = 'committed', \
           size_bytes = excluded.size_bytes, lease_id = null, lease_expires_at = null, \
           committed_at = coalesce(dwfs.object_accounting.committed_at, now()), \
           released_at = null, last_seen_at = now(), updated_at = now()",
    )
    .bind(key)
    .bind(org)
    .bind(kind.as_str())
    .bind(bytes)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(())
}

/// The database clock used to fence objects committed while a Garage listing
/// is in progress.
pub async fn reconciliation_started(db: &Db) -> Result<OffsetDateTime, Error> {
    let mut conn = db.read().await?;
    Ok(sqlx::query_scalar("select now()")
        .fetch_one(&mut *conn)
        .await?)
}

/// Release committed rows that predate a complete listing and were absent
/// from it. New commits are not mistaken for missing objects.
pub async fn release_unseen(db: &Db, started: OffsetDateTime) -> Result<u64, Error> {
    let orgs: Vec<Uuid> = sqlx::query_scalar(
        "select distinct org_id from dwfs.object_accounting \
         where state = 'committed' and committed_at < $1 \
           and (last_seen_at is null or last_seen_at < $1)",
    )
    .bind(started)
    .fetch_all(db.pool())
    .await?;
    let mut released = 0;
    for org in orgs {
        let mut conn = db.write().await?;
        let mut tx = conn.begin().await?;
        let (committed,): (i64,) = sqlx::query_as(
            "select committed_bytes from dwfs.object_quotas where org_id = $1 for update",
        )
        .bind(org)
        .fetch_one(&mut *tx)
        .await?;
        let rows: Vec<(String, i64)> = sqlx::query_as(
            "select object_key, size_bytes from dwfs.object_accounting \
             where org_id = $1 and state = 'committed' and committed_at < $2 \
               and (last_seen_at is null or last_seen_at < $2) for update",
        )
        .bind(org)
        .bind(started)
        .fetch_all(&mut *tx)
        .await?;
        let bytes = rows.iter().try_fold(0i64, |total, (_, bytes)| {
            total.checked_add(*bytes).ok_or(Error::Invalid(
                "committed reconciliation byte counter overflow",
            ))
        })?;
        let committed = committed
            .checked_sub(bytes)
            .ok_or(Error::Invalid("committed byte counter underflow"))?;
        sqlx::query("update dwfs.object_quotas set committed_bytes = $2 where org_id = $1")
            .bind(org)
            .bind(committed)
            .execute(&mut *tx)
            .await?;
        sqlx::query(
            "update dwfs.object_accounting set state = 'released', size_bytes = 0, \
             released_at = now(), updated_at = now() \
             where org_id = $1 and state = 'committed' and committed_at < $2 \
               and (last_seen_at is null or last_seen_at < $2)",
        )
        .bind(org)
        .bind(started)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        released += rows.len() as u64;
    }
    Ok(released)
}
