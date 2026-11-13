//! Usage-limit pauses recorded by the inference gateway and resumed by apid.
use crate::Db;
use time::OffsetDateTime;
use uuid::Uuid;

#[derive(Debug, Clone, Copy, sqlx::FromRow)]
pub struct Context {
    pub conversation: i64,
    pub input: Option<i64>,
}

/// Capture before contacting the provider. A failure returned after a new
/// message, reset or rollback belongs to the old context.
pub async fn context(db: &Db, thread: Uuid) -> Result<Option<Context>, sqlx::Error> {
    let mut conn = db.read().await?;
    sqlx::query_as(
        "select p.conversation_id as conversation, (select max(e.id) from pi.entries e \
           where e.session_id = p.session_id and e.conversation_id = p.conversation_id \
             and e.record::jsonb ->> 'kind' in ('pi.user', 'pi.reset')) as input \
         from pi.threads p where p.thread_id = $1",
    )
    .bind(thread)
    .fetch_optional(&mut *conn)
    .await
}

/// Record only a model call made by the thread itself, while it still uses
/// this model. Tools using a thread-attributed token don't pause its agent.
pub async fn record(
    db: &Db,
    thread: Uuid,
    account: Uuid,
    model: &str,
    reset_at: OffsetDateTime,
    source: Context,
) -> Result<(), sqlx::Error> {
    let mut conn = db.write().await?;
    sqlx::query(
        "insert into threads.limit_recovery (thread_id, id, account, model, conversation_id, reset_at) \
         select p.thread_id, $2, $3, $4, p.conversation_id, $5 from pi.threads p \
         join threads.threads t on t.id = p.thread_id \
         where p.thread_id = $1 and p.model = $4 and t.archived_at is null \
           and p.conversation_id = $6 and not p.clear_pending \
           and (select max(e.id) from pi.entries e where e.session_id = p.session_id \
             and e.conversation_id = p.conversation_id and e.record::jsonb ->> 'kind' in ('pi.user', 'pi.reset')) \
             is not distinct from $7 \
         on conflict (thread_id) do update set id = excluded.id, account = excluded.account, \
           model = excluded.model, conversation_id = excluded.conversation_id, reset_at = excluded.reset_at, \
           detected_at = now(), auto_resume = false, armed_by = null, armed_entry = null, retry_after = now()",
    )
    .bind(thread)
    .bind(Uuid::now_v7())
    .bind(account)
    .bind(model)
    .bind(reset_at)
    .bind(source.conversation)
    .bind(source.input)
    .execute(&mut *conn)
    .await?;
    Ok(())
}

pub async fn cancel(db: &Db, thread: Uuid) -> Result<(), sqlx::Error> {
    let mut conn = db.write().await?;
    sqlx::query("delete from threads.limit_recovery where thread_id = $1")
        .bind(thread)
        .execute(&mut *conn)
        .await?;
    Ok(())
}

/// Stop a timer before admitting user input, retaining the warning if
/// admission fails. A new limit reported during admission has a different ID.
pub async fn disarm(db: &Db, thread: Uuid) -> Result<Option<Uuid>, sqlx::Error> {
    let mut conn = db.write().await?;
    sqlx::query_scalar(
        "update threads.limit_recovery set auto_resume = false where thread_id = $1 returning id",
    )
    .bind(thread)
    .fetch_optional(&mut *conn)
    .await
}

pub async fn dismiss(db: &Db, thread: Uuid, id: Option<Uuid>) -> Result<(), sqlx::Error> {
    let mut conn = db.write().await?;
    sqlx::query("delete from threads.limit_recovery where thread_id = $1 and id = $2")
        .bind(thread)
        .bind(id)
        .execute(&mut *conn)
        .await?;
    Ok(())
}
