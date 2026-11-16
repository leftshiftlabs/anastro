//! Push notifications (§15.7): phones' APNs device tokens, kept under their
//! device keys, and the outbox of thread changes to tell their people about,
//! which a trigger on `pi.threads` fills (migration 0097).

use time::OffsetDateTime;
use uuid::Uuid;

use crate::Db;

/// An active device key of the user's, not a pairing key.
const ACTIVE: &str =
    "not d.pairing and d.revoked_at is null and (d.expires_at is null or d.expires_at > now())";

/// The user can see the project: a member of it, or an owner or admin of its org.
const SEES: &str = "u.disabled_at is null and (\
     exists (select from auth.project_members pm where pm.project_id = t.project_id and pm.user_id = u.id) \
     or exists (select from auth.projects pj join auth.org_members om on om.org_id = pj.org_id \
                 where pj.id = t.project_id and om.user_id = u.id and om.role in ('owner', 'admin')))";

/// Keep `token` for the user's device key `endpoint_id`, replacing the one it
/// had; a token another key had (the app reinstalled, its key replaced) moves
/// here. False when the key isn't one of the user's active devices.
pub async fn set_token(
    db: &Db,
    user: Uuid,
    endpoint_id: &str,
    token: &str,
    sandbox: bool,
) -> Result<bool, sqlx::Error> {
    let mut conn = db.write().await?;
    let mut tx = conn.begin().await?;
    sqlx::query("delete from auth.push_tokens where token = $1 and endpoint_id <> $2")
        .bind(token)
        .bind(endpoint_id)
        .execute(&mut *tx)
        .await?;
    let set = sqlx::query(sqlx::AssertSqlSafe(format!(
        "insert into auth.push_tokens (endpoint_id, token, sandbox) \
         select d.endpoint_id, $3, $4 from auth.devices d \
          where d.user_id = $1 and d.endpoint_id = $2 and {ACTIVE} \
         on conflict (endpoint_id) do update \
            set token = excluded.token, sandbox = excluded.sandbox, updated_at = now()"
    )))
    .bind(user)
    .bind(endpoint_id)
    .bind(token)
    .bind(sandbox)
    .execute(&mut *tx)
    .await?
    .rows_affected();
    tx.commit().await?;
    Ok(set == 1)
}

/// Stop pushing to the user's device key. Whether it had a token.
pub async fn clear_token(db: &Db, user: Uuid, endpoint_id: &str) -> Result<bool, sqlx::Error> {
    let mut conn = db.write().await?;
    let gone = sqlx::query(
        "delete from auth.push_tokens p using auth.devices d \
          where p.endpoint_id = $2 and d.endpoint_id = p.endpoint_id and d.user_id = $1",
    )
    .bind(user)
    .bind(endpoint_id)
    .execute(&mut *conn)
    .await?
    .rows_affected();
    Ok(gone > 0)
}

/// APNs says the token is no longer good: the app was removed, say.
pub async fn drop_token(db: &Db, token: &str) -> Result<(), sqlx::Error> {
    let mut conn = db.write().await?;
    sqlx::query("delete from auth.push_tokens where token = $1")
        .bind(token)
        .execute(&mut *conn)
        .await?;
    Ok(())
}

/// A phone to tell.
#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct Recipient {
    pub user_id: Uuid,
    pub endpoint_id: String,
    pub name: String,
    pub token: String,
    pub sandbox: bool,
}

/// The phones of a thread's people, its creator and who it acts as, who can
/// still see its project. A side chat or sub-agent has none: its thread's
/// people hear of it there.
pub async fn recipients(db: &Db, thread: Uuid) -> Result<Vec<Recipient>, sqlx::Error> {
    let mut conn = db.read().await?;
    sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "select d.user_id, d.endpoint_id, d.name, p.token, p.sandbox \
           from threads.threads t \
           join auth.users u on u.id in (t.created_by, t.acting_as) \
           join auth.devices d on d.user_id = u.id \
           join auth.push_tokens p on p.endpoint_id = d.endpoint_id \
          where t.id = $1 and t.side_of is null and t.spawned_by is null and {ACTIVE} and {SEES} \
          order by d.user_id, d.endpoint_id"
    )))
    .bind(thread)
    .fetch_all(&mut *conn)
    .await
}

/// The user's own phones.
pub async fn devices(db: &Db, user: Uuid) -> Result<Vec<Recipient>, sqlx::Error> {
    let mut conn = db.read().await?;
    sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "select d.user_id, d.endpoint_id, d.name, p.token, p.sandbox \
           from auth.devices d join auth.push_tokens p on p.endpoint_id = d.endpoint_id \
          where d.user_id = $1 and {ACTIVE} order by d.endpoint_id"
    )))
    .bind(user)
    .fetch_all(&mut *conn)
    .await
}

/// How many threads wait on someone in the projects the user sees, as the
/// web UI's title counts them: the app's badge.
pub async fn waiting(db: &Db, user: Uuid) -> Result<i64, sqlx::Error> {
    let mut conn = db.read().await?;
    let (n,): (i64,) = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "select count(*) from threads.threads t \
           join pi.threads w on w.thread_id = t.id and w.status = 'waiting' \
           join auth.users u on u.id = $1 \
          where t.archived_at is null and t.side_of is null and t.spawned_by is null and t.kind = 'thread' and {SEES}"
    )))
    .bind(user)
    .fetch_one(&mut *conn)
    .await?;
    Ok(n)
}

/// A change to tell a thread's people about.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct Due {
    pub id: i64,
    pub thread_id: Uuid,
    pub previous: String,
    pub status: String,
    pub attempts: i32,
    pub created_at: OffsetDateTime,
}

/// Take changes due to be sent, oldest first, at most `limit`: each is held
/// for a minute, so another `apid` leaves it while this one sends.
pub async fn due(db: &Db, limit: i64) -> Result<Vec<Due>, sqlx::Error> {
    let mut conn = db.write().await?;
    let mut rows: Vec<Due> = sqlx::query_as(
        "update threads.push_outbox o set next_at = now() + interval '1 minute' \
           from (select id from threads.push_outbox where next_at <= now() \
                  order by id for update skip locked limit $1) due \
          where o.id = due.id \
         returning o.id, o.thread_id, o.previous, o.status, o.attempts, o.created_at",
    )
    .bind(limit)
    .fetch_all(&mut *conn)
    .await?;
    rows.sort_by_key(|r| r.id);
    Ok(rows)
}

/// Sent, or never will be.
pub async fn done(db: &Db, id: i64) -> Result<(), sqlx::Error> {
    let mut conn = db.write().await?;
    sqlx::query("delete from threads.push_outbox where id = $1")
        .bind(id)
        .execute(&mut *conn)
        .await?;
    Ok(())
}

/// Sending failed: try again after a backoff (2, 4, … seconds, at most a
/// minute), unless it's an hour old, when it's news no longer. Whether it
/// will be tried again.
pub async fn failed(db: &Db, id: i64) -> Result<bool, sqlx::Error> {
    let mut conn = db.write().await?;
    let kept = sqlx::query(
        "update threads.push_outbox set attempts = attempts + 1, \
                next_at = now() + least(power(2, attempts + 1), 60) * interval '1 second' \
          where id = $1 and created_at > now() - interval '1 hour'",
    )
    .bind(id)
    .execute(&mut *conn)
    .await?
    .rows_affected()
        > 0;
    if !kept {
        done(db, id).await?;
    }
    Ok(kept)
}

/// Drop changes older than `age` that nothing sent: an `apid` without APNs
/// keeps the outbox from growing.
pub async fn drop_older(db: &Db, age: std::time::Duration) -> Result<u64, sqlx::Error> {
    let mut conn = db.write().await?;
    Ok(sqlx::query(
        "delete from threads.push_outbox where created_at < now() - $1 * interval '1 second'",
    )
    .bind(age.as_secs_f64())
    .execute(&mut *conn)
    .await?
    .rows_affected())
}
