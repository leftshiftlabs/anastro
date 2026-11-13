//! A thread's pull requests (`threads.pull_requests`, §19.1): which belong to
//! it and how they came to. Linking and unlinking are events (§6.7).

use serde_json::{Value, json};
use time::OffsetDateTime;
use uuid::Uuid;

use crate::{Db, emit_event};

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct Link {
    pub thread_id: Uuid,
    pub repo: String,
    pub number: i64,
    /// `manual`, `agent` or `created`.
    pub source: String,
    pub linked_by: Option<Uuid>,
    pub linked_at: OffsetDateTime,
    pub guide: Option<Value>,
    pub depends_on: Option<i64>,
}

macro_rules! select {
    ($rest:literal) => {
        concat!(
            "select thread_id, repo, number, source, linked_by, linked_at, guide, depends_on \
             from threads.pull_requests ",
            $rest
        )
    };
}

pub async fn list(db: &Db, thread: Uuid) -> Result<Vec<Link>, sqlx::Error> {
    let mut conn = db.read().await?;
    sqlx::query_as(select!(
        "where thread_id = $1 order by linked_at desc, repo, number"
    ))
    .bind(thread)
    .fetch_all(&mut *conn)
    .await
}

pub async fn get(
    db: &Db,
    thread: Uuid,
    repo: &str,
    number: i64,
) -> Result<Option<Link>, sqlx::Error> {
    let mut conn = db.read().await?;
    sqlx::query_as(select!(
        "where thread_id = $1 and repo = $2 and number = $3"
    ))
    .bind(thread)
    .bind(repo)
    .bind(number)
    .fetch_optional(&mut *conn)
    .await
}

/// Link a pull request to the thread; one linked already keeps how it was,
/// except that one the agent opened says so. Whether it's new.
pub async fn link(
    db: &Db,
    org: Uuid,
    thread: Uuid,
    repo: &str,
    number: i64,
    source: &str,
    by: Option<Uuid>,
) -> Result<bool, sqlx::Error> {
    let mut conn = db.write().await?;
    let mut tx = sqlx::Acquire::begin(&mut *conn).await?;
    let inserted: Option<bool> = sqlx::query_scalar(
        "insert into threads.pull_requests (thread_id, repo, number, source, linked_by) \
         values ($1, $2, $3, $4, $5) \
         on conflict (thread_id, repo, number) do update set source = excluded.source \
         where excluded.source = 'created' \
         returning (xmax = 0)",
    )
    .bind(thread)
    .bind(repo)
    .bind(number)
    .bind(source)
    .bind(by)
    .fetch_optional(&mut *tx)
    .await?;
    let new = inserted == Some(true);
    if new {
        emit_event(
            &mut *tx,
            "thread.pull_request_linked",
            &format!("thread:{thread}"),
            json!({ "org": org, "thread": thread, "repo": repo, "number": number, "source": source, "by": by }),
        )
        .await?;
    }
    tx.commit().await?;
    Ok(new)
}

pub async fn unlink(
    db: &Db,
    org: Uuid,
    thread: Uuid,
    repo: &str,
    number: i64,
    by: Option<Uuid>,
) -> Result<bool, sqlx::Error> {
    let mut conn = db.write().await?;
    let mut tx = sqlx::Acquire::begin(&mut *conn).await?;
    let gone = sqlx::query(
        "delete from threads.pull_requests where thread_id = $1 and repo = $2 and number = $3",
    )
    .bind(thread)
    .bind(repo)
    .bind(number)
    .execute(&mut *tx)
    .await?
    .rows_affected()
        > 0;
    if gone {
        emit_event(
            &mut *tx,
            "thread.pull_request_unlinked",
            &format!("thread:{thread}"),
            json!({ "org": org, "thread": thread, "repo": repo, "number": number, "by": by }),
        )
        .await?;
    }
    tx.commit().await?;
    Ok(gone)
}

pub async fn set_guide(
    db: &Db,
    thread: Uuid,
    repo: &str,
    number: i64,
    guide: &Value,
) -> Result<bool, sqlx::Error> {
    let mut conn = db.write().await?;
    Ok(sqlx::query(
        "update threads.pull_requests set guide = $4 \
         where thread_id = $1 and repo = $2 and number = $3",
    )
    .bind(thread)
    .bind(repo)
    .bind(number)
    .bind(guide)
    .execute(&mut *conn)
    .await?
    .rows_affected()
        > 0)
}

/// Something done to a pull request through Anastro (§18.7): who, as whom
/// on GitHub, and what.
#[allow(clippy::too_many_arguments)]
pub async fn record_action(
    db: &Db,
    org: Uuid,
    thread: Uuid,
    repo: &str,
    number: i64,
    action: &str,
    by: Uuid,
    github_as: &str,
) -> Result<(), sqlx::Error> {
    let mut conn = db.write().await?;
    emit_event(
        &mut *conn,
        "github.pull_request_action",
        &format!("github_repo:{repo}"),
        json!({
            "org": org, "thread": thread, "repo": repo, "number": number,
            "action": action, "by": by, "github_as": github_as,
        }),
    )
    .await
    .map(drop)
}

/// Serialize stack changes with links/unlinks and replace the whole repository's chain.
pub async fn set_stack(
    db: &Db,
    thread: Uuid,
    repo: &str,
    numbers: &[i64],
) -> Result<bool, sqlx::Error> {
    let mut conn = db.write().await?;
    let mut tx = sqlx::Acquire::begin(&mut *conn).await?;
    sqlx::query("select id from threads.threads where id = $1 for update")
        .bind(thread)
        .execute(&mut *tx)
        .await?;
    let linked: Vec<i64> = sqlx::query_scalar(
        "select number from threads.pull_requests where thread_id = $1 and repo = $2 for update",
    )
    .bind(thread)
    .bind(repo)
    .fetch_all(&mut *tx)
    .await?;
    if numbers.iter().any(|n| !linked.contains(n)) {
        return Ok(false);
    }
    sqlx::query(
        "update threads.pull_requests set depends_on = null where thread_id = $1 and repo = $2",
    )
    .bind(thread)
    .bind(repo)
    .execute(&mut *tx)
    .await?;
    for pair in numbers.windows(2) {
        sqlx::query("update threads.pull_requests set depends_on = $4 where thread_id = $1 and repo = $2 and number = $3")
            .bind(thread).bind(repo).bind(pair[1]).bind(pair[0]).execute(&mut *tx).await?;
    }
    emit_event(
        &mut *tx,
        "thread.pull_request_stack_changed",
        &format!("thread:{thread}"),
        json!({"thread":thread,"repo":repo,"numbers":numbers}),
    )
    .await?;
    tx.commit().await?;
    Ok(true)
}

/// Signed deliveries affect only repositories of the installation's Anastro org.
/// Check/status events may omit PR numbers; refresh all linked PRs of that repo.
pub async fn webhook_update(
    db: &Db,
    installation: i64,
    repo: &str,
    number: Option<i64>,
) -> Result<(), sqlx::Error> {
    let mut conn = db.write().await?;
    sqlx::query("update threads.pull_requests p set revision = revision + 1 from threads.threads t, auth.projects project, integrations.github_installations i where p.thread_id = t.id and t.project_id = project.id and project.org_id = i.org_id and i.id = $1 and p.repo = $2 and ($3::bigint is null or p.number = $3)")
        .bind(installation).bind(repo).bind(number).execute(&mut *conn).await?;
    Ok(())
}

pub async fn revision(db: &Db, thread: Uuid) -> Result<String, sqlx::Error> {
    let mut conn = db.read().await?;
    let value: String = sqlx::query_scalar("select coalesce(string_agg(repo || '#' || number || ':' || revision || ':' || coalesce(depends_on::text, ''), ',' order by repo, number), '') from threads.pull_requests where thread_id = $1")
        .bind(thread).fetch_one(&mut *conn).await?;
    Ok(value)
}
