//! Issue sources (docs/board-automation.md §8): a board's GitHub and Linear
//! sources, the issues its cards are, and the comments written back on them.

use time::OffsetDateTime;
use uuid::Uuid;

use crate::Db;
use crate::boards::Card;

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct Source {
    pub id: Uuid,
    pub board_id: Uuid,
    pub kind: String,
    pub filter: serde_json::Value,
    pub column_id: Option<Uuid>,
    pub max_in_flight: i32,
    pub access: String,
    pub enabled: bool,
    pub created_by: Option<Uuid>,
    pub created_at: OffsetDateTime,
    pub cursor: Option<OffsetDateTime>,
    pub synced_at: Option<OffsetDateTime>,
    pub sync_due: OffsetDateTime,
    pub error: Option<String>,
    pub failures: i32,
}

const SOURCE: &str = "select * from boards.sources";

pub async fn list(db: &Db, board: Uuid) -> Result<Vec<Source>, sqlx::Error> {
    let mut conn = db.read().await?;
    sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "{SOURCE} where board_id = $1 order by created_at"
    )))
    .bind(board)
    .fetch_all(&mut *conn)
    .await
}

pub async fn get(db: &Db, board: Uuid, id: Uuid) -> Result<Option<Source>, sqlx::Error> {
    let mut conn = db.read().await?;
    sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "{SOURCE} where board_id = $1 and id = $2"
    )))
    .bind(board)
    .bind(id)
    .fetch_optional(&mut *conn)
    .await
}

pub struct NewSource<'a> {
    pub board: Uuid,
    pub kind: &'a str,
    pub filter: &'a serde_json::Value,
    pub column: Option<Uuid>,
    pub max_in_flight: i32,
    pub access: &'a str,
    pub by: Uuid,
}

pub async fn create(db: &Db, s: NewSource<'_>) -> Result<Source, sqlx::Error> {
    let mut conn = db.write().await?;
    sqlx::query_as(
        "insert into boards.sources (id, board_id, kind, filter, column_id, max_in_flight, access, created_by) \
         values ($1, $2, $3, $4, $5, $6, $7, $8) returning *",
    )
    .bind(Uuid::now_v7())
    .bind(s.board)
    .bind(s.kind)
    .bind(s.filter)
    .bind(s.column)
    .bind(s.max_in_flight)
    .bind(s.access)
    .bind(s.by)
    .fetch_one(&mut *conn)
    .await
}

/// What a source change sets; what's left out stays.
#[derive(Debug, Clone, Default)]
pub struct SourceChange {
    pub filter: Option<serde_json::Value>,
    /// `Some(None)`: the board's first column.
    pub column: Option<Option<Uuid>>,
    pub max_in_flight: Option<i32>,
    pub access: Option<String>,
    pub enabled: Option<bool>,
}

pub async fn update(db: &Db, board: Uuid, id: Uuid, c: &SourceChange) -> Result<bool, sqlx::Error> {
    let mut conn = db.write().await?;
    Ok(sqlx::query(
        "update boards.sources set filter = coalesce($3, filter), \
           column_id = case when $4 then $5 else column_id end, \
           max_in_flight = coalesce($6, max_in_flight), access = coalesce($7, access), \
           enabled = coalesce($8, enabled), \
           cursor = case when $3::jsonb is null then cursor end, sync_due = now(), error = null, failures = 0 \
         where board_id = $1 and id = $2",
    )
    .bind(board)
    .bind(id)
    .bind(c.filter.as_ref())
    .bind(c.column.is_some())
    .bind(c.column.flatten())
    .bind(c.max_in_flight)
    .bind(c.access.as_deref())
    .bind(c.enabled)
    .execute(&mut *conn)
    .await?
    .rows_affected()
        > 0)
}

pub async fn delete(db: &Db, board: Uuid, id: Uuid) -> Result<bool, sqlx::Error> {
    let mut conn = db.write().await?;
    Ok(
        sqlx::query("delete from boards.sources where board_id = $1 and id = $2")
            .bind(board)
            .bind(id)
            .execute(&mut *conn)
            .await?
            .rows_affected()
            > 0,
    )
}

/// Sync it now: Sync now, or a webhook naming what it reads.
pub async fn sync_soon(db: &Db, id: Uuid) -> Result<(), sqlx::Error> {
    let mut conn = db.write().await?;
    sqlx::query("update boards.sources set sync_due = now() where id = $1")
        .bind(id)
        .execute(&mut *conn)
        .await?;
    sqlx::query("select pg_notify('anastro_boards', '')")
        .execute(&mut *conn)
        .await?;
    Ok(())
}

/// Every enabled GitHub source reading `repo` syncs now (an `issues` webhook).
pub async fn github_repo_changed(db: &Db, repo: &str) -> Result<(), sqlx::Error> {
    let mut conn = db.write().await?;
    let n = sqlx::query(
        "update boards.sources set sync_due = now() where kind = 'github' and enabled \
           and lower(filter ->> 'repo') = lower($1)",
    )
    .bind(repo)
    .execute(&mut *conn)
    .await?
    .rows_affected();
    if n > 0 {
        sqlx::query("select pg_notify('anastro_boards', '')")
            .execute(&mut *conn)
            .await?;
    }
    Ok(())
}

/// Take enabled sources that are due, in projects with boards on: each is
/// pushed `hold` into the future so another worker doesn't take it too.
pub async fn take_due(
    db: &Db,
    kind: &str,
    hold: time::Duration,
    limit: i64,
) -> Result<Vec<Source>, sqlx::Error> {
    let mut conn = db.write().await?;
    sqlx::query_as(
        "update boards.sources s set sync_due = now() + $2 \
         where s.id in (select s2.id from boards.sources s2 join boards.boards b on b.id = s2.board_id \
             join auth.projects p on p.id = b.project_id and p.boards \
             where s2.enabled and s2.kind = $1 and s2.sync_due <= now() \
             order by s2.sync_due limit $3 for update of s2 skip locked) \
         returning s.*",
    )
    .bind(kind)
    .bind(hold)
    .bind(limit)
    .fetch_all(&mut *conn)
    .await
}

/// A sync went well: the newest update it read, and when to sync next.
pub async fn synced(
    db: &Db,
    id: Uuid,
    cursor: Option<OffsetDateTime>,
    next: time::Duration,
) -> Result<(), sqlx::Error> {
    let mut conn = db.write().await?;
    sqlx::query(
        "update boards.sources set cursor = coalesce($2, cursor), synced_at = now(), \
           sync_due = now() + $3, error = null, failures = 0 where id = $1",
    )
    .bind(id)
    .bind(cursor)
    .bind(next)
    .execute(&mut *conn)
    .await?;
    Ok(())
}

/// A sync failed: the error, and a retry backed off up to an hour. Whether
/// this is the first failure in a row, to tell its creator once.
pub async fn failed(db: &Db, id: Uuid, error: &str) -> Result<bool, sqlx::Error> {
    let mut conn = db.write().await?;
    let (failures,): (i32,) = sqlx::query_as(
        "update boards.sources set error = $2, failures = failures + 1, \
           sync_due = now() + least(interval '1 hour', interval '1 minute' * power(2, failures)) \
         where id = $1 returning failures",
    )
    .bind(id)
    .bind(error)
    .fetch_one(&mut *conn)
    .await?;
    Ok(failures == 1)
}

/// A card's issue.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct CardIssue {
    pub card_id: Uuid,
    pub board_id: Uuid,
    pub source_id: Option<Uuid>,
    pub kind: String,
    pub external_id: String,
    pub key: String,
    pub url: String,
    pub title: String,
    pub state: String,
    pub closed: bool,
    pub updated_at: OffsetDateTime,
}

const ISSUE: &str = "select card_id, board_id, source_id, kind, external_id, key, url, title, state, closed, updated_at \
     from boards.card_issues";

pub async fn card_issues(db: &Db, cards: &[Uuid]) -> Result<Vec<CardIssue>, sqlx::Error> {
    let mut conn = db.read().await?;
    sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "{ISSUE} where card_id = any($1)"
    )))
    .bind(cards)
    .fetch_all(&mut *conn)
    .await
}

pub async fn issue_on_board(
    db: &Db,
    board: Uuid,
    kind: &str,
    external: &str,
) -> Result<Option<CardIssue>, sqlx::Error> {
    let mut conn = db.read().await?;
    sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "{ISSUE} where board_id = $1 and kind = $2 and external_id = $3"
    )))
    .bind(board)
    .bind(kind)
    .bind(external)
    .fetch_optional(&mut *conn)
    .await
}

/// An issue as a source or a person reads it.
pub struct IssueNow<'a> {
    pub kind: &'a str,
    pub external_id: &'a str,
    pub key: &'a str,
    pub url: &'a str,
    pub title: &'a str,
    pub state: &'a str,
    pub closed: bool,
    pub updated_at: OffsetDateTime,
}

/// Link a new card to its issue; false if the board has the issue already.
pub async fn link(
    db: &Db,
    card: &Card,
    source: Option<Uuid>,
    i: &IssueNow<'_>,
) -> Result<bool, sqlx::Error> {
    let mut conn = db.write().await?;
    Ok(sqlx::query(
        "insert into boards.card_issues (card_id, board_id, source_id, kind, external_id, key, url, title, state, closed, updated_at) \
         values ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11) on conflict do nothing",
    )
    .bind(card.id)
    .bind(card.board_id)
    .bind(source)
    .bind(i.kind)
    .bind(i.external_id)
    .bind(i.key)
    .bind(i.url)
    .bind(i.title)
    .bind(i.state)
    .bind(i.closed)
    .bind(i.updated_at)
    .execute(&mut *conn)
    .await?
    .rows_affected()
        > 0)
}

/// Keep what an issue is now on its card.
pub async fn refresh(db: &Db, card: Uuid, i: &IssueNow<'_>) -> Result<(), sqlx::Error> {
    let mut conn = db.write().await?;
    sqlx::query(
        "update boards.card_issues set title = $2, state = $3, closed = $4, updated_at = $5, url = $6 \
         where card_id = $1 and (title, state, closed, updated_at, url) is distinct from ($2, $3, $4, $5, $6)",
    )
    .bind(card)
    .bind(i.title)
    .bind(i.state)
    .bind(i.closed)
    .bind(i.updated_at)
    .bind(i.url)
    .execute(&mut *conn)
    .await?;
    Ok(())
}

pub async fn set_queued(db: &Db, card: Uuid, queued: bool) -> Result<(), sqlx::Error> {
    let mut conn = db.write().await?;
    sqlx::query("update boards.cards set queued = $2, updated_at = now() where id = $1")
        .bind(card)
        .bind(queued)
        .execute(&mut *conn)
        .await?;
    Ok(())
}

/// How many of a source's cards are at work: their step under way, or
/// their thread running or waiting.
pub async fn in_flight(db: &Db, source: Uuid) -> Result<i64, sqlx::Error> {
    let mut conn = db.read().await?;
    let (n,): (i64,) = sqlx::query_as(
        "select count(*) from boards.card_issues i join boards.cards c on c.id = i.card_id \
         where i.source_id = $1 and (c.step in ('sent', 'running') or exists ( \
           select from pi.threads p where p.thread_id = c.thread_id and p.status in ('running', 'waiting')))",
    )
    .bind(source)
    .fetch_one(&mut *conn)
    .await?;
    Ok(n)
}

/// A source's queued cards, oldest first.
pub async fn queued(db: &Db, source: Uuid, limit: i64) -> Result<Vec<Uuid>, sqlx::Error> {
    let mut conn = db.read().await?;
    let rows: Vec<(Uuid,)> = sqlx::query_as(
        "select c.id from boards.cards c join boards.card_issues i on i.card_id = c.id \
         where i.source_id = $1 and c.queued order by c.created_at limit $2",
    )
    .bind(source)
    .bind(limit)
    .fetch_all(&mut *conn)
    .await?;
    Ok(rows.into_iter().map(|r| r.0).collect())
}

/// Sources with queued cards, in projects with boards on.
pub async fn with_queue(db: &Db) -> Result<Vec<Source>, sqlx::Error> {
    let mut conn = db.read().await?;
    sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "{SOURCE} where enabled and id in (select i.source_id from boards.card_issues i \
           join boards.cards c on c.id = i.card_id where c.queued) \
         and board_id in (select b.id from boards.boards b join auth.projects p on p.id = b.project_id and p.boards)"
    )))
    .fetch_all(&mut *conn)
    .await
}

/// Claim a comment on a card's issue for `event`: false if it was made, or
/// is being made, already.
pub async fn claim_comment(db: &Db, card: Uuid, event: &str) -> Result<bool, sqlx::Error> {
    let mut conn = db.write().await?;
    Ok(sqlx::query(
        "insert into boards.issue_comments (card_id, event) values ($1, $2) on conflict do nothing",
    )
    .bind(card)
    .bind(event)
    .execute(&mut *conn)
    .await?
    .rows_affected()
        > 0)
}

pub async fn commented(db: &Db, card: Uuid, event: &str, comment: &str) -> Result<(), sqlx::Error> {
    let mut conn = db.write().await?;
    sqlx::query(
        "update boards.issue_comments set comment_id = $3 where card_id = $1 and event = $2",
    )
    .bind(card)
    .bind(event)
    .bind(comment)
    .execute(&mut *conn)
    .await?;
    Ok(())
}

/// The comment couldn't be made: let a later pass try again.
pub async fn unclaim_comment(db: &Db, card: Uuid, event: &str) -> Result<(), sqlx::Error> {
    let mut conn = db.write().await?;
    sqlx::query("delete from boards.issue_comments where card_id = $1 and event = $2 and comment_id is null")
        .bind(card)
        .bind(event)
        .execute(&mut *conn)
        .await?;
    Ok(())
}

/// Cards with issues of `kind`, in projects with boards on, with what's
/// worth saying on their issue: whether they started, their linked pull
/// requests, their review, and whether they're in their board's last column.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct WriteBack {
    pub card_id: Uuid,
    pub project_id: Uuid,
    pub external_id: String,
    /// `acme/api#12`, `ENG-42`.
    pub key: String,
    pub thread_id: Option<Uuid>,
    pub thread_title: Option<String>,
    pub column_name: String,
    pub review: Option<String>,
    pub review_round: i32,
    pub last_column: bool,
    pub pulls: Vec<String>,
}

pub async fn write_backs(db: &Db, kind: &str) -> Result<Vec<WriteBack>, sqlx::Error> {
    let mut conn = db.read().await?;
    sqlx::query_as(
        "select c.id as card_id, b.project_id, i.external_id, i.key, c.thread_id, t.title as thread_title, \
           k.name as column_name, c.review, c.review_round, \
           k.id = (select k2.id from boards.columns k2 where k2.board_id = c.board_id order by k2.position desc limit 1) as last_column, \
           coalesce((select array_agg(p.repo || '#' || p.number order by p.repo, p.number) \
             from threads.pull_requests p where p.thread_id = c.thread_id), '{}') as pulls \
         from boards.card_issues i join boards.cards c on c.id = i.card_id \
         join boards.boards b on b.id = c.board_id join auth.projects project on project.id = b.project_id and project.boards \
         join boards.columns k on k.id = c.column_id \
         left join threads.threads t on t.id = c.thread_id \
         where i.kind = $1 and c.thread_id is not null \
         order by c.updated_at desc limit 200",
    )
    .bind(kind)
    .fetch_all(&mut *conn)
    .await
}

/// The events already commented for these cards.
pub async fn comments_made(db: &Db, cards: &[Uuid]) -> Result<Vec<(Uuid, String)>, sqlx::Error> {
    let mut conn = db.read().await?;
    sqlx::query_as("select card_id, event from boards.issue_comments where card_id = any($1)")
        .bind(cards)
        .fetch_all(&mut *conn)
        .await
}

/// Remove a draft whose issue closed upstream; false if it has a thread now.
pub async fn drop_draft(db: &Db, card: &Card) -> Result<bool, sqlx::Error> {
    if card.thread_id.is_some() {
        return Ok(false);
    }
    crate::boards::delete_card(db, card.board_id, card.id).await
}
