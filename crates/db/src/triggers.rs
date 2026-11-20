//! Triggers (docs/board-automation.md §9): a project's schedules, webhooks
//! and GitHub events, and what each firing did.

use time::OffsetDateTime;
use uuid::Uuid;

use crate::Db;

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct Trigger {
    pub id: Uuid,
    pub project_id: Uuid,
    pub name: String,
    pub fires_on: serde_json::Value,
    pub action: serde_json::Value,
    pub max_running: i32,
    pub enabled: bool,
    pub created_by: Option<Uuid>,
    pub created_at: OffsetDateTime,
    pub updated_at: OffsetDateTime,
    pub secret_dek: Option<Vec<u8>>,
    pub secret: Option<Vec<u8>>,
    pub next_at: Option<OffsetDateTime>,
    pub seen: serde_json::Value,
    pub failures: i32,
    pub skips: i32,
}

fn unique_violation(e: &sqlx::Error) -> bool {
    matches!(e, sqlx::Error::Database(d) if d.code().as_deref() == Some("23505"))
}

pub async fn list(db: &Db, project: Uuid) -> Result<Vec<Trigger>, sqlx::Error> {
    let mut conn = db.read().await?;
    sqlx::query_as("select * from boards.triggers where project_id = $1 order by name")
        .bind(project)
        .fetch_all(&mut *conn)
        .await
}

/// By its ID, or its name in the project.
pub async fn find(db: &Db, project: Uuid, key: &str) -> Result<Option<Trigger>, sqlx::Error> {
    let mut conn = db.read().await?;
    match key.parse::<Uuid>() {
        Ok(id) => {
            sqlx::query_as("select * from boards.triggers where project_id = $1 and id = $2")
                .bind(project)
                .bind(id)
                .fetch_optional(&mut *conn)
                .await
        }
        Err(_) => {
            sqlx::query_as("select * from boards.triggers where project_id = $1 and name = $2")
                .bind(project)
                .bind(key)
                .fetch_optional(&mut *conn)
                .await
        }
    }
}

pub async fn get(db: &Db, id: Uuid) -> Result<Option<Trigger>, sqlx::Error> {
    let mut conn = db.read().await?;
    sqlx::query_as("select * from boards.triggers where id = $1")
        .bind(id)
        .fetch_optional(&mut *conn)
        .await
}

pub struct NewTrigger<'a> {
    pub id: Uuid,
    pub project: Uuid,
    pub name: &'a str,
    pub fires_on: &'a serde_json::Value,
    pub action: &'a serde_json::Value,
    pub max_running: i32,
    pub by: Uuid,
    pub secret: Option<(Vec<u8>, Vec<u8>)>,
    pub next_at: Option<OffsetDateTime>,
}

/// None if the project has a trigger of that name.
pub async fn create(db: &Db, t: NewTrigger<'_>) -> Result<Option<Trigger>, sqlx::Error> {
    let mut conn = db.write().await?;
    let made = sqlx::query_as(
        "insert into boards.triggers (id, project_id, name, fires_on, action, max_running, created_by, secret_dek, secret, next_at) \
         values ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10) returning *",
    )
    .bind(t.id)
    .bind(t.project)
    .bind(t.name)
    .bind(t.fires_on)
    .bind(t.action)
    .bind(t.max_running)
    .bind(t.by)
    .bind(t.secret.as_ref().map(|s| &s.0))
    .bind(t.secret.as_ref().map(|s| &s.1))
    .bind(t.next_at)
    .fetch_one(&mut *conn)
    .await;
    match made {
        Ok(t) => Ok(Some(t)),
        Err(e) if unique_violation(&e) => Ok(None),
        Err(e) => Err(e),
    }
}

/// What a change sets; what's left out stays.
#[derive(Debug, Clone, Default)]
pub struct TriggerChange {
    pub name: Option<String>,
    pub fires_on: Option<serde_json::Value>,
    pub action: Option<serde_json::Value>,
    pub max_running: Option<i32>,
    pub enabled: Option<bool>,
    /// `Some(None)`: no schedule.
    pub next_at: Option<Option<OffsetDateTime>>,
    /// Takes it over: its threads act as this person now.
    pub take_over: Option<Uuid>,
}

pub enum Updated {
    Updated(Box<Trigger>),
    NameTaken,
    NotFound,
}

pub async fn update(
    db: &Db,
    project: Uuid,
    id: Uuid,
    c: &TriggerChange,
) -> Result<Updated, sqlx::Error> {
    let mut conn = db.write().await?;
    let done = sqlx::query_as(
        "update boards.triggers set name = coalesce($3, name), fires_on = coalesce($4, fires_on), \
           action = coalesce($5, action), max_running = coalesce($6, max_running), \
           enabled = coalesce($7, enabled), next_at = case when $8 then $9 else next_at end, \
           created_by = coalesce($10, created_by), \
           failures = case when $7 then 0 else failures end, skips = case when $7 then 0 else skips end, \
           seen = case when $4::jsonb is null then seen else '{}' end, updated_at = now() \
         where project_id = $1 and id = $2 returning *",
    )
    .bind(project)
    .bind(id)
    .bind(c.name.as_deref())
    .bind(c.fires_on.as_ref())
    .bind(c.action.as_ref())
    .bind(c.max_running)
    .bind(c.enabled)
    .bind(c.next_at.is_some())
    .bind(c.next_at.flatten())
    .bind(c.take_over)
    .fetch_optional(&mut *conn)
    .await;
    match done {
        Ok(Some(t)) => Ok(Updated::Updated(Box::new(t))),
        Ok(None) => Ok(Updated::NotFound),
        Err(e) if unique_violation(&e) => Ok(Updated::NameTaken),
        Err(e) => Err(e),
    }
}

pub async fn set_secret(db: &Db, id: Uuid, dek: &[u8], secret: &[u8]) -> Result<(), sqlx::Error> {
    let mut conn = db.write().await?;
    sqlx::query(
        "update boards.triggers set secret_dek = $2, secret = $3, updated_at = now() where id = $1",
    )
    .bind(id)
    .bind(dek)
    .bind(secret)
    .execute(&mut *conn)
    .await?;
    Ok(())
}

pub async fn delete(db: &Db, project: Uuid, id: Uuid) -> Result<bool, sqlx::Error> {
    let mut conn = db.write().await?;
    Ok(
        sqlx::query("delete from boards.triggers where project_id = $1 and id = $2")
            .bind(project)
            .bind(id)
            .execute(&mut *conn)
            .await?
            .rows_affected()
            > 0,
    )
}

/// Enabled schedules that are due, in projects with boards on; `claim`
/// takes one.
pub async fn due(db: &Db, limit: i64) -> Result<Vec<Trigger>, sqlx::Error> {
    let mut conn = db.read().await?;
    sqlx::query_as(
        "select t.* from boards.triggers t join auth.projects p on p.id = t.project_id and p.boards \
         where t.enabled and t.next_at <= now() order by t.next_at limit $1",
    )
    .bind(limit)
    .fetch_all(&mut *conn)
    .await
}

/// Claim a due schedule's run: move it on to `next`. False if another
/// worker claimed it.
pub async fn claim(
    db: &Db,
    id: Uuid,
    was: OffsetDateTime,
    next: Option<OffsetDateTime>,
) -> Result<bool, sqlx::Error> {
    let mut conn = db.write().await?;
    Ok(
        sqlx::query("update boards.triggers set next_at = $3 where id = $1 and next_at = $2")
            .bind(id)
            .bind(was)
            .bind(next)
            .execute(&mut *conn)
            .await?
            .rows_affected()
            > 0,
    )
}

/// Enabled triggers of projects with boards on firing on `kind`.
pub async fn on(db: &Db, kind: &str) -> Result<Vec<Trigger>, sqlx::Error> {
    let mut conn = db.read().await?;
    sqlx::query_as(
        "select t.* from boards.triggers t join auth.projects p on p.id = t.project_id and p.boards \
         where t.enabled and t.fires_on ->> 'kind' = $1",
    )
    .bind(kind)
    .fetch_all(&mut *conn)
    .await
}

/// Enabled GitHub triggers of projects with boards on that use `repo`.
pub async fn on_repo(db: &Db, repo: &str) -> Result<Vec<Trigger>, sqlx::Error> {
    let mut conn = db.read().await?;
    sqlx::query_as(
        "select t.* from boards.triggers t join auth.projects p on p.id = t.project_id and p.boards \
         where t.enabled and t.fires_on ->> 'kind' = 'github' \
           and exists (select from integrations.project_repos r where r.project_id = t.project_id and r.repo = lower($1)) \
           and (t.fires_on ->> 'repo' is null or lower(t.fires_on ->> 'repo') = lower($1))",
    )
    .bind(repo)
    .fetch_all(&mut *conn)
    .await
}

pub async fn set_seen(db: &Db, id: Uuid, seen: &serde_json::Value) -> Result<(), sqlx::Error> {
    let mut conn = db.write().await?;
    sqlx::query("update boards.triggers set seen = $2 where id = $1")
        .bind(id)
        .bind(seen)
        .execute(&mut *conn)
        .await?;
    Ok(())
}

/// How many of its runs are at work: a thread starting, running or
/// waiting, or a card whose step is under way.
pub async fn running(db: &Db, trigger: Uuid) -> Result<i64, sqlx::Error> {
    let mut conn = db.read().await?;
    let (n,): (i64,) = sqlx::query_as(
        "select count(*) from boards.trigger_runs r \
         left join boards.cards c on c.id = r.card_id \
         where r.trigger_id = $1 and r.outcome = 'started' and r.at > now() - interval '1 day' \
           and (c.step in ('sent', 'running') \
                or exists (select from pi.threads p where p.thread_id = coalesce(r.thread_id, c.thread_id) \
                           and p.status in ('running', 'waiting')) \
                or (r.thread_id is not null and r.at > now() - interval '1 minute' \
                    and not exists (select from pi.threads p where p.thread_id = r.thread_id)))",
    )
    .bind(trigger)
    .fetch_one(&mut *conn)
    .await?;
    Ok(n)
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct Run {
    pub id: Uuid,
    pub trigger_id: Uuid,
    pub at: OffsetDateTime,
    pub fired_by: String,
    pub outcome: String,
    pub card_id: Option<Uuid>,
    pub thread_id: Option<Uuid>,
    pub error: Option<String>,
}

pub struct NewRun<'a> {
    pub trigger: Uuid,
    pub fired_by: &'a str,
    pub outcome: &'a str,
    pub card: Option<Uuid>,
    pub thread: Option<Uuid>,
    pub error: Option<&'a str>,
}

/// Record a firing, keep its trigger's counts of failures and skips in a
/// row, and drop runs older than 30 days. The trigger's counts after it.
pub async fn record(db: &Db, r: NewRun<'_>) -> Result<(Run, i32, i32), sqlx::Error> {
    let mut conn = db.write().await?;
    let run: Run = sqlx::query_as(
        "insert into boards.trigger_runs (id, trigger_id, fired_by, outcome, card_id, thread_id, error) \
         values ($1, $2, $3, $4, $5, $6, $7) returning *",
    )
    .bind(Uuid::now_v7())
    .bind(r.trigger)
    .bind(r.fired_by)
    .bind(r.outcome)
    .bind(r.card)
    .bind(r.thread)
    .bind(r.error)
    .fetch_one(&mut *conn)
    .await?;
    let (failures, skips): (i32, i32) = sqlx::query_as(
        "update boards.triggers set \
           failures = case $2 when 'failed' then failures + 1 when 'started' then 0 else failures end, \
           skips = case $2 when 'skipped' then skips + 1 when 'started' then 0 else skips end \
         where id = $1 returning failures, skips",
    )
    .bind(r.trigger)
    .bind(r.outcome)
    .fetch_one(&mut *conn)
    .await?;
    sqlx::query(
        "delete from boards.trigger_runs where trigger_id = $1 and at < now() - interval '30 days'",
    )
    .bind(r.trigger)
    .execute(&mut *conn)
    .await?;
    Ok((run, failures, skips))
}

pub async fn runs(db: &Db, trigger: Uuid, limit: i64) -> Result<Vec<Run>, sqlx::Error> {
    let mut conn = db.read().await?;
    sqlx::query_as(
        "select * from boards.trigger_runs where trigger_id = $1 order by at desc limit $2",
    )
    .bind(trigger)
    .bind(limit)
    .fetch_all(&mut *conn)
    .await
}

/// How many webhook deliveries it took in the last minute.
pub async fn recent_deliveries(db: &Db, trigger: Uuid) -> Result<i64, sqlx::Error> {
    let mut conn = db.read().await?;
    let (n,): (i64,) = sqlx::query_as(
        "select count(*) from boards.trigger_runs where trigger_id = $1 and fired_by = 'webhook' \
           and at > now() - interval '1 minute'",
    )
    .bind(trigger)
    .fetch_one(&mut *conn)
    .await?;
    Ok(n)
}

/// Note a delivery ID: false if it came within the last day already.
pub async fn new_delivery(db: &Db, trigger: Uuid, delivery: &str) -> Result<bool, sqlx::Error> {
    let mut conn = db.write().await?;
    sqlx::query("delete from boards.webhook_deliveries where at < now() - interval '1 day'")
        .execute(&mut *conn)
        .await?;
    Ok(sqlx::query(
        "insert into boards.webhook_deliveries (trigger_id, delivery) values ($1, $2) on conflict do nothing",
    )
    .bind(trigger)
    .bind(delivery)
    .execute(&mut *conn)
    .await?
    .rows_affected()
        > 0)
}

/// Turn a trigger off (its creator lost access three times in a row).
pub async fn disable(db: &Db, id: Uuid) -> Result<(), sqlx::Error> {
    let mut conn = db.write().await?;
    sqlx::query("update boards.triggers set enabled = false, updated_at = now() where id = $1")
        .bind(id)
        .execute(&mut *conn)
        .await?;
    Ok(())
}

/// Poll these GitHub triggers now (a webhook said something changed).
pub async fn poll_soon(db: &Db, ids: &[Uuid]) -> Result<(), sqlx::Error> {
    if ids.is_empty() {
        return Ok(());
    }
    let mut conn = db.write().await?;
    sqlx::query("update boards.triggers set next_at = now() where id = any($1) and enabled")
        .bind(ids)
        .execute(&mut *conn)
        .await?;
    sqlx::query("select pg_notify('anastro_boards', '')")
        .execute(&mut *conn)
        .await?;
    Ok(())
}

/// The project's thread a pull request was linked to last, if one was.
pub async fn pull_thread(
    db: &Db,
    project: Uuid,
    repo: &str,
    number: i64,
) -> Result<Option<Uuid>, sqlx::Error> {
    let mut conn = db.read().await?;
    sqlx::query_scalar(
        "select l.thread_id from threads.pull_requests l join threads.threads t on t.id = l.thread_id \
         where t.project_id = $1 and t.archived_at is null and l.repo = lower($2) and l.number = $3 \
         order by l.linked_at desc limit 1",
    )
    .bind(project)
    .bind(repo)
    .bind(number)
    .fetch_optional(&mut *conn)
    .await
}

/// Whether one of Anastro's threads opened the pull request.
pub async fn opened_by_anastro(db: &Db, repo: &str, number: i64) -> Result<bool, sqlx::Error> {
    let mut conn = db.read().await?;
    sqlx::query_scalar(
        "select exists (select from threads.pull_requests where repo = lower($1) and number = $2 and source = 'created')",
    )
    .bind(repo)
    .bind(number)
    .fetch_one(&mut *conn)
    .await
}

/// The pull requests of `repo` linked to the project's threads.
pub async fn linked_pulls(db: &Db, project: Uuid, repo: &str) -> Result<Vec<i64>, sqlx::Error> {
    let mut conn = db.read().await?;
    sqlx::query_scalar(
        "select distinct l.number from threads.pull_requests l join threads.threads t on t.id = l.thread_id \
         where t.project_id = $1 and l.repo = lower($2) and coalesce(l.state, 'open') in ('open', 'draft')",
    )
    .bind(project)
    .bind(repo)
    .fetch_all(&mut *conn)
    .await
}

/// Whether a thread is the project's.
pub async fn thread_in(db: &Db, project: Uuid, thread: Uuid) -> Result<bool, sqlx::Error> {
    let mut conn = db.read().await?;
    sqlx::query_scalar(
        "select exists (select from threads.threads where id = $1 and project_id = $2 and archived_at is null)",
    )
    .bind(thread)
    .bind(project)
    .fetch_one(&mut *conn)
    .await
}

/// Record that `by` took a trigger over from its creator (an audit event).
pub async fn taken_over(db: &Db, t: &Trigger, by: Uuid) -> Result<(), sqlx::Error> {
    let mut conn = db.write().await?;
    let org: Uuid = sqlx::query_scalar("select org_id from auth.projects where id = $1")
        .bind(t.project_id)
        .fetch_one(&mut *conn)
        .await?;
    crate::emit_event(
        &mut *conn,
        "board.trigger_taken_over",
        &format!("project:{}", t.project_id),
        serde_json::json!({ "org": org, "project": t.project_id, "trigger": t.id, "name": t.name, "from": t.created_by, "by": by }),
    )
    .await?;
    Ok(())
}
