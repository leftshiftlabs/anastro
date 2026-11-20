//! A project's boards (docs/boards.md): columns in order, cards in each, a
//! card a thread or a draft of one. Moves lock the board, so two at once
//! leave its columns numbered 0, 1, 2… either way.

use serde_json::json;
use sqlx::{PgConnection, Postgres, Transaction};
use time::OffsetDateTime;
use uuid::Uuid;

use crate::{Db, emit_event};

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct Board {
    pub id: Uuid,
    pub project_id: Uuid,
    pub name: String,
    pub created_at: OffsetDateTime,
    pub updated_at: OffsetDateTime,
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct Column {
    pub events: Option<serde_json::Value>,
    pub id: Uuid,
    pub board_id: Uuid,
    pub name: String,
    pub position: i32,
    pub prompt: Option<String>,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub access: Option<String>,
    pub advance: String,
    /// Its gate, as stored (migration 0109); none without one.
    pub gate: Option<serde_json::Value>,
    pub on_merged: Option<Uuid>,
    pub on_closed: Option<Uuid>,
    /// {Linear team ID: state ID} (migration 0113).
    pub linear_states: serde_json::Value,
    /// How many cards it has.
    pub cards: i64,
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct Card {
    pub id: Uuid,
    pub board_id: Uuid,
    pub column_id: Uuid,
    pub position: i32,
    pub title: String,
    pub description: String,
    pub thread_id: Option<Uuid>,
    pub step: Option<String>,
    pub moved_by: Option<Uuid>,
    pub step_summary: Option<String>,
    pub blocked_reason: Option<String>,
    pub review: Option<String>,
    pub review_round: i32,
    pub reviewer_thread: Option<Uuid>,
    pub entered_by: Option<Uuid>,
    pub forced_by: Option<Uuid>,
    pub created_by: Option<Uuid>,
    pub step_waiting: bool,
    pub rule_moved: bool,
    pub queued: bool,
    pub created_at: OffsetDateTime,
    pub updated_at: OffsetDateTime,
}

/// A column's step, as it's stored: none without a prompt.
#[derive(Debug, Clone, Default)]
pub struct Step {
    pub prompt: String,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub access: Option<String>,
    /// `manual` or `when_done`.
    pub advance: String,
}

#[derive(Debug, Clone)]
pub struct NewColumn {
    pub events: Option<serde_json::Value>,
    pub name: String,
    pub step: Option<Step>,
}

pub enum Created<T> {
    Created(T),
    NameTaken,
}

pub enum Changed<T> {
    Changed(T),
    NameTaken,
    NotFound,
}

pub enum Removed {
    Removed,
    HasCards,
    Referenced,
    NotFound,
}

pub enum Added {
    Added(Box<Card>),
    /// The thread is on the board already, as this card.
    OnBoard(Uuid),
    /// No such column on the board, or thread in the project.
    NotFound,
}

const BOARD: &str = "select id, project_id, name, created_at, updated_at from boards.boards";
const COLUMN: &str = "select c.id, c.board_id, c.name, c.position, c.prompt, c.model, c.effort, c.access, c.advance, c.events, c.gate, c.on_merged, c.on_closed, c.linear_states, \
     (select count(*) from boards.cards k where k.column_id = c.id) as cards from boards.columns c";
const CARD_COLUMNS: &str = "id, board_id, column_id, position, title, description, thread_id, step, moved_by, \
     step_summary, blocked_reason, review, review_round, reviewer_thread, entered_by, forced_by, created_by, \
     step_waiting, rule_moved, queued, created_at, updated_at";
const CARD: &str = "select id, board_id, column_id, position, title, description, thread_id, step, moved_by, \
     step_summary, blocked_reason, review, review_round, reviewer_thread, entered_by, forced_by, created_by, \
     step_waiting, rule_moved, queued, created_at, updated_at from boards.cards";

fn unique_violation(e: &sqlx::Error) -> bool {
    matches!(e, sqlx::Error::Database(d) if d.code().as_deref() == Some("23505"))
}

/// The project's boards, by name.
pub async fn list(db: &Db, project: Uuid) -> Result<Vec<Board>, sqlx::Error> {
    let mut conn = db.read().await?;
    sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "{BOARD} where project_id = $1 order by lower(name), id"
    )))
    .bind(project)
    .fetch_all(&mut *conn)
    .await
}

/// The project's board, by ID or name: exactly, else in any case.
pub async fn find(db: &Db, project: Uuid, key: &str) -> Result<Option<Board>, sqlx::Error> {
    let mut conn = db.read().await?;
    match key.parse::<Uuid>() {
        Ok(id) => {
            sqlx::query_as(sqlx::AssertSqlSafe(format!(
                "{BOARD} where project_id = $1 and id = $2"
            )))
            .bind(project)
            .bind(id)
            .fetch_optional(&mut *conn)
            .await
        }
        Err(_) => {
            sqlx::query_as(sqlx::AssertSqlSafe(format!(
                "{BOARD} where project_id = $1 and lower(name) = lower($2) order by name = $2 desc limit 1"
            )))
            .bind(project)
            .bind(key)
            .fetch_optional(&mut *conn)
            .await
        }
    }
}

/// The columns of these boards, each board's in order.
pub async fn columns(db: &Db, boards: &[Uuid]) -> Result<Vec<Column>, sqlx::Error> {
    let mut conn = db.read().await?;
    sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "{COLUMN} where c.board_id = any($1) order by c.board_id, c.position"
    )))
    .bind(boards)
    .fetch_all(&mut *conn)
    .await
}

pub async fn column(db: &Db, board: Uuid, column: Uuid) -> Result<Option<Column>, sqlx::Error> {
    let mut conn = db.read().await?;
    sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "{COLUMN} where c.board_id = $1 and c.id = $2"
    )))
    .bind(board)
    .bind(column)
    .fetch_optional(&mut *conn)
    .await
}

/// The board's cards, each column's in order.
pub async fn cards(db: &Db, board: Uuid) -> Result<Vec<Card>, sqlx::Error> {
    let mut conn = db.read().await?;
    sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "{CARD} where board_id = $1 order by column_id, position"
    )))
    .bind(board)
    .fetch_all(&mut *conn)
    .await
}

pub async fn card(db: &Db, board: Uuid, card: Uuid) -> Result<Option<Card>, sqlx::Error> {
    let mut conn = db.read().await?;
    sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "{CARD} where board_id = $1 and id = $2"
    )))
    .bind(board)
    .bind(card)
    .fetch_optional(&mut *conn)
    .await
}

/// The pull requests linked to these threads (§19.1): thread, `owner/name`, number.
pub async fn pull_requests(
    db: &Db,
    threads: &[Uuid],
) -> Result<Vec<(Uuid, String, i64)>, sqlx::Error> {
    let mut conn = db.read().await?;
    sqlx::query_as(
        "select thread_id, repo, number from threads.pull_requests \
         where thread_id = any($1) order by thread_id, linked_at",
    )
    .bind(threads)
    .fetch_all(&mut *conn)
    .await
}

async fn insert_column(
    tx: &mut Transaction<'_, Postgres>,
    board: Uuid,
    position: i32,
    c: &NewColumn,
) -> Result<Uuid, sqlx::Error> {
    let id = Uuid::now_v7();
    let step = c.step.as_ref();
    sqlx::query(
        "insert into boards.columns (id, board_id, name, position, prompt, model, effort, access, advance, events) \
         values ($1, $2, $3, $4, $5, $6, $7, $8, coalesce($9, 'manual'), $10)",
    )
    .bind(id)
    .bind(board)
    .bind(&c.name)
    .bind(position)
    .bind(step.map(|s| s.prompt.as_str()))
    .bind(step.and_then(|s| s.model.as_deref()))
    .bind(step.and_then(|s| s.effort.as_deref()))
    .bind(step.and_then(|s| s.access.as_deref()))
    .bind(step.map(|s| s.advance.as_str()))
    .bind(&c.events)
    .execute(&mut **tx)
    .await?;
    Ok(id)
}

/// A board with these columns, in this order.
pub async fn create(
    db: &Db,
    project: Uuid,
    name: &str,
    columns: &[NewColumn],
    by: Uuid,
) -> Result<Created<Board>, sqlx::Error> {
    let mut conn = db.write().await?;
    let mut tx = conn.begin().await?;
    let board: Option<Board> = sqlx::query_as(
        "insert into boards.boards (id, project_id, name, created_by) values ($1, $2, $3, $4) \
         on conflict (project_id, name) do nothing \
         returning id, project_id, name, created_at, updated_at",
    )
    .bind(Uuid::now_v7())
    .bind(project)
    .bind(name)
    .bind(by)
    .fetch_optional(&mut *tx)
    .await?;
    let Some(board) = board else {
        return Ok(Created::NameTaken);
    };
    for (i, c) in columns.iter().enumerate() {
        match insert_column(&mut tx, board.id, i as i32, c).await {
            Ok(_) => {}
            Err(e) if unique_violation(&e) => return Ok(Created::NameTaken),
            Err(e) => return Err(e),
        }
    }
    emit_event(
        &mut *tx,
        "board.created",
        &format!("board:{}", board.id),
        json!({ "project": project, "name": name, "by": format!("user:{by}") }),
    )
    .await?;
    tx.commit().await?;
    Ok(Created::Created(board))
}

pub async fn rename(
    db: &Db,
    project: Uuid,
    board: Uuid,
    name: &str,
) -> Result<Changed<()>, sqlx::Error> {
    let mut conn = db.write().await?;
    let done = sqlx::query(
        "update boards.boards set name = $3, updated_at = now() where project_id = $1 and id = $2",
    )
    .bind(project)
    .bind(board)
    .bind(name)
    .execute(&mut *conn)
    .await;
    match done {
        Ok(r) if r.rows_affected() == 0 => Ok(Changed::NotFound),
        Ok(_) => Ok(Changed::Changed(())),
        Err(e) if unique_violation(&e) => Ok(Changed::NameTaken),
        Err(e) => Err(e),
    }
}

/// Delete a board and its cards; their threads stay.
pub async fn delete(db: &Db, project: Uuid, board: Uuid, by: Uuid) -> Result<bool, sqlx::Error> {
    let mut conn = db.write().await?;
    let mut tx = conn.begin().await?;
    let done = sqlx::query("delete from boards.boards where project_id = $1 and id = $2")
        .bind(project)
        .bind(board)
        .execute(&mut *tx)
        .await?
        .rows_affected()
        > 0;
    if done {
        emit_event(
            &mut *tx,
            "board.deleted",
            &format!("board:{board}"),
            json!({ "project": project, "by": format!("user:{by}") }),
        )
        .await?;
    }
    tx.commit().await?;
    Ok(done)
}

/// Hold the board for a change to its order; false if it's gone.
async fn lock(tx: &mut Transaction<'_, Postgres>, board: Uuid) -> Result<bool, sqlx::Error> {
    let found: Option<(Uuid,)> =
        sqlx::query_as("select id from boards.boards where id = $1 for update")
            .bind(board)
            .fetch_optional(&mut **tx)
            .await?;
    if found.is_some() {
        sqlx::query("update boards.boards set updated_at = now() where id = $1")
            .bind(board)
            .execute(&mut **tx)
            .await?;
    }
    Ok(found.is_some())
}

/// Number these 0, 1, 2… in this order.
async fn renumber(conn: &mut PgConnection, table: &str, ids: &[Uuid]) -> Result<(), sqlx::Error> {
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "update boards.{table} t set position = o.n - 1 \
         from unnest($1::uuid[]) with ordinality as o (id, n) where t.id = o.id and t.position <> o.n - 1"
    )))
    .bind(ids)
    .execute(conn)
    .await?;
    Ok(())
}

async fn column_ids(conn: &mut PgConnection, board: Uuid) -> Result<Vec<Uuid>, sqlx::Error> {
    let rows: Vec<(Uuid,)> =
        sqlx::query_as("select id from boards.columns where board_id = $1 order by position, id")
            .bind(board)
            .fetch_all(conn)
            .await?;
    Ok(rows.into_iter().map(|r| r.0).collect())
}

async fn card_ids(conn: &mut PgConnection, column: Uuid) -> Result<Vec<Uuid>, sqlx::Error> {
    let rows: Vec<(Uuid,)> = sqlx::query_as(
        "select id from boards.cards where column_id = $1 order by position, created_at, id",
    )
    .bind(column)
    .fetch_all(conn)
    .await?;
    Ok(rows.into_iter().map(|r| r.0).collect())
}

/// Put `id` at `position` (the end without one) among `ids`.
fn place(ids: &mut Vec<Uuid>, id: Uuid, position: Option<i32>) {
    ids.retain(|i| *i != id);
    let at = position.map_or(ids.len(), |p| (p.max(0) as usize).min(ids.len()));
    ids.insert(at, id);
}

/// A column on the board, at `position` (the end without one).
pub async fn add_column(
    db: &Db,
    board: Uuid,
    c: &NewColumn,
    position: Option<i32>,
) -> Result<Changed<Uuid>, sqlx::Error> {
    let mut conn = db.write().await?;
    let mut tx = conn.begin().await?;
    if !lock(&mut tx, board).await? {
        return Ok(Changed::NotFound);
    }
    let mut ids = column_ids(&mut tx, board).await?;
    if c.events
        .as_ref()
        .is_some_and(|e| !workflow_targets_valid(e, &ids, None))
    {
        return Ok(Changed::NotFound);
    }
    let id = match insert_column(&mut tx, board, i32::MAX, c).await {
        Ok(id) => id,
        Err(e) if unique_violation(&e) => return Ok(Changed::NameTaken),
        Err(e) => return Err(e),
    };
    place(&mut ids, id, position);
    renumber(&mut tx, "columns", &ids).await?;
    tx.commit().await?;
    Ok(Changed::Changed(id))
}

/// What a column change sets; what's left out stays.
#[derive(Debug, Clone, Default)]
pub struct ColumnChange {
    pub events: Option<Option<serde_json::Value>>,
    pub name: Option<String>,
    pub position: Option<i32>,
    /// `Some(None)` removes the step.
    pub step: Option<Option<Step>>,
    /// `Some(None)` removes the gate.
    pub gate: Option<Option<serde_json::Value>>,
    /// `Some(None)` removes the rule.
    pub on_merged: Option<Option<Uuid>>,
    pub on_closed: Option<Option<Uuid>>,
    /// Replaces its Linear states.
    pub linear_states: Option<serde_json::Value>,
}

pub async fn update_column(
    db: &Db,
    board: Uuid,
    column: Uuid,
    change: &ColumnChange,
) -> Result<Changed<()>, sqlx::Error> {
    let mut conn = db.write().await?;
    let mut tx = conn.begin().await?;
    if !lock(&mut tx, board).await? {
        return Ok(Changed::NotFound);
    }
    let mut ids = column_ids(&mut tx, board).await?;
    if !ids.contains(&column) {
        return Ok(Changed::NotFound);
    }
    if let Some(name) = &change.name {
        let done = sqlx::query("update boards.columns set name = $2 where id = $1")
            .bind(column)
            .bind(name)
            .execute(&mut *tx)
            .await;
        match done {
            Ok(_) => {}
            Err(e) if unique_violation(&e) => return Ok(Changed::NameTaken),
            Err(e) => return Err(e),
        }
    }
    if let Some(step) = &change.step {
        let step = step.as_ref();
        sqlx::query(
            "update boards.columns set prompt = $2, model = $3, effort = $4, access = $5, \
             advance = coalesce($6, 'manual') where id = $1",
        )
        .bind(column)
        .bind(step.map(|s| s.prompt.as_str()))
        .bind(step.and_then(|s| s.model.as_deref()))
        .bind(step.and_then(|s| s.effort.as_deref()))
        .bind(step.and_then(|s| s.access.as_deref()))
        .bind(step.map(|s| s.advance.as_str()))
        .execute(&mut *tx)
        .await?;
    }
    if let Some(events) = &change.events {
        if events
            .as_ref()
            .is_some_and(|e| !workflow_targets_valid(e, &ids, Some(column)))
        {
            return Ok(Changed::NotFound);
        }
        sqlx::query("update boards.columns set events = $2 where id = $1")
            .bind(column)
            .bind(events)
            .execute(&mut *tx)
            .await?;
    }
    if let Some(states) = &change.linear_states {
        sqlx::query("update boards.columns set linear_states = $2 where id = $1")
            .bind(column)
            .bind(states)
            .execute(&mut *tx)
            .await?;
    }
    if let Some(gate) = &change.gate {
        sqlx::query("update boards.columns set gate = $2 where id = $1")
            .bind(column)
            .bind(gate)
            .execute(&mut *tx)
            .await?;
        // Without a gate, nothing waits on one.
        if gate.is_none() {
            sqlx::query(
                "update boards.cards set review = null, reviewer_thread = null, updated_at = now() \
                 where column_id = $1 and review is not null",
            )
            .bind(column)
            .execute(&mut *tx)
            .await?;
        }
    }
    for (field, to) in [
        ("on_merged", &change.on_merged),
        ("on_closed", &change.on_closed),
    ] {
        let Some(to) = to else {
            continue;
        };
        if to.is_some_and(|t| t == column || !ids.contains(&t)) {
            return Ok(Changed::NotFound);
        }
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "update boards.columns set {field} = $2 where id = $1"
        )))
        .bind(column)
        .bind(to)
        .execute(&mut *tx)
        .await?;
    }
    if change.position.is_some() {
        place(&mut ids, column, change.position);
        renumber(&mut tx, "columns", &ids).await?;
    }
    tx.commit().await?;
    Ok(Changed::Changed(()))
}

/// Delete an empty column.
pub async fn delete_column(db: &Db, board: Uuid, column: Uuid) -> Result<Removed, sqlx::Error> {
    let mut conn = db.write().await?;
    let mut tx = conn.begin().await?;
    if !lock(&mut tx, board).await? {
        return Ok(Removed::NotFound);
    }
    let mut ids = column_ids(&mut tx, board).await?;
    if !ids.contains(&column) {
        return Ok(Removed::NotFound);
    }
    if !card_ids(&mut tx, column).await?.is_empty() {
        return Ok(Removed::HasCards);
    }
    let referenced: bool = sqlx::query_scalar(
        "select exists(select 1 from boards.columns c, jsonb_each(coalesce(c.events, '{}'::jsonb)) e, jsonb_array_elements(e.value) a where c.board_id=$1 and a->>'column'=$2)"
    ).bind(board).bind(column.to_string()).fetch_one(&mut *tx).await?;
    if referenced {
        return Ok(Removed::Referenced);
    }
    sqlx::query("delete from boards.columns where id = $1")
        .bind(column)
        .execute(&mut *tx)
        .await?;
    ids.retain(|i| *i != column);
    renumber(&mut tx, "columns", &ids).await?;
    tx.commit().await?;
    Ok(Removed::Removed)
}

pub struct NewCard<'a> {
    pub column: Uuid,
    pub position: Option<i32>,
    pub title: &'a str,
    pub description: &'a str,
    pub thread: Option<Uuid>,
    pub by: Uuid,
}

/// A card, a draft without `thread`; at the end of its column unless placed.
pub async fn add_card(db: &Db, board: Uuid, new: NewCard<'_>) -> Result<Added, sqlx::Error> {
    let mut conn = db.write().await?;
    let mut tx = conn.begin().await?;
    if !lock(&mut tx, board).await? {
        return Ok(Added::NotFound);
    }
    if !column_ids(&mut tx, board).await?.contains(&new.column) {
        return Ok(Added::NotFound);
    }
    if let Some(thread) = new.thread {
        let on: Option<(Uuid,)> =
            sqlx::query_as("select id from boards.cards where board_id = $1 and thread_id = $2")
                .bind(board)
                .bind(thread)
                .fetch_optional(&mut *tx)
                .await?;
        if let Some((card,)) = on {
            return Ok(Added::OnBoard(card));
        }
        // Only the board's project's threads, and not side chats or sub-agents.
        let ours: Option<(Uuid,)> = sqlx::query_as(
            "select t.id from threads.threads t join boards.boards b on b.project_id = t.project_id \
             where b.id = $1 and t.id = $2 and t.side_of is null and t.spawned_by is null",
        )
        .bind(board)
        .bind(thread)
        .fetch_optional(&mut *tx)
        .await?;
        if ours.is_none() {
            return Ok(Added::NotFound);
        }
    }
    let mut ids = card_ids(&mut tx, new.column).await?;
    let id = Uuid::now_v7();
    sqlx::query(
        "insert into boards.cards (id, board_id, column_id, position, title, description, thread_id, moved_by, created_by, entered_by) \
         values ($1, $2, $3, $4, $5, $6, $7, $8, $8, $8)",
    )
    .bind(id)
    .bind(board)
    .bind(new.column)
    .bind(i32::MAX)
    .bind(new.title)
    .bind(new.description)
    .bind(new.thread)
    .bind(new.by)
    .execute(&mut *tx)
    .await?;
    place(&mut ids, id, new.position);
    renumber(&mut tx, "cards", &ids).await?;
    let card: Card = sqlx::query_as(sqlx::AssertSqlSafe(format!("{CARD} where id = $1")))
        .bind(id)
        .fetch_one(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(Added::Added(Box::new(card)))
}

/// Set a card's title or description.
pub async fn edit_card(
    db: &Db,
    board: Uuid,
    card: Uuid,
    title: Option<&str>,
    description: Option<&str>,
) -> Result<bool, sqlx::Error> {
    let mut conn = db.write().await?;
    Ok(sqlx::query(
        "update boards.cards set title = coalesce($3, title), description = coalesce($4, description), \
         updated_at = now() where board_id = $1 and id = $2",
    )
    .bind(board)
    .bind(card)
    .bind(title)
    .bind(description)
    .execute(&mut *conn)
    .await?
    .rows_affected()
        > 0)
}

/// Move a card to `column` at `position` (the end without one), as `by`,
/// dropping whatever step it had. None if the card or column isn't the board's.
pub async fn move_card(
    db: &Db,
    board: Uuid,
    card: Uuid,
    column: Uuid,
    position: Option<i32>,
    by: Uuid,
) -> Result<Option<Card>, sqlx::Error> {
    let mut conn = db.write().await?;
    let mut tx = conn.begin().await?;
    if !lock(&mut tx, board).await? {
        return Ok(None);
    }
    let from: Option<(Uuid,)> =
        sqlx::query_as("select column_id from boards.cards where board_id = $1 and id = $2")
            .bind(board)
            .bind(card)
            .fetch_optional(&mut *tx)
            .await?;
    let Some((from,)) = from else {
        return Ok(None);
    };
    if !column_ids(&mut tx, board).await?.contains(&column) {
        return Ok(None);
    }
    sqlx::query(
        "update boards.cards set column_id = $2, step = case when $2 = column_id then step end, \
         blocked_reason = case when $2 = column_id then blocked_reason end, \
         review = case when $2 = column_id then review end, \
         reviewer_thread = case when $2 = column_id then reviewer_thread end, \
         forced_by = case when $2 = column_id then forced_by end, \
         entered_by = case when $2 = column_id then entered_by else $3 end, \
         step_waiting = case when $2 = column_id then step_waiting else false end, \
         rule_moved = case when $2 = column_id then rule_moved else false end, \
         moved_by = $3, updated_at = now() where id = $1",
    )
    .bind(card)
    .bind(column)
    .bind(by)
    .execute(&mut *tx)
    .await?;
    let mut ids = card_ids(&mut tx, column).await?;
    place(&mut ids, card, position);
    renumber(&mut tx, "cards", &ids).await?;
    if from != column {
        let ids = card_ids(&mut tx, from).await?;
        renumber(&mut tx, "cards", &ids).await?;
    }
    let moved: Card = sqlx::query_as(sqlx::AssertSqlSafe(format!("{CARD} where id = $1")))
        .bind(card)
        .fetch_one(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(Some(moved))
}

/// Give a draft its thread. False if it has one already.
pub async fn set_thread(db: &Db, card: Uuid, thread: Uuid) -> Result<bool, sqlx::Error> {
    let mut conn = db.write().await?;
    Ok(sqlx::query(
        "update boards.cards set thread_id = $2, updated_at = now() where id = $1 and thread_id is null",
    )
    .bind(card)
    .bind(thread)
    .execute(&mut *conn)
    .await?
    .rows_affected()
        > 0)
}

/// Record that a card's step is about to be sent: `running` at once when its
/// thread is at work already (the queue runs into it), else `sent`.
pub async fn step_sent(db: &Db, card: Uuid) -> Result<(), sqlx::Error> {
    let mut conn = db.write().await?;
    sqlx::query(
        "update boards.cards c set updated_at = now(), blocked_reason = null, step = \
           case when exists (select from pi.threads p where p.thread_id = c.thread_id \
                              and p.status in ('running', 'waiting')) then 'running' else 'sent' end \
         where c.id = $1",
    )
    .bind(card)
    .execute(&mut *conn)
    .await?;
    Ok(())
}

/// Record that a card's new thread is working on its step.
pub async fn step_running(db: &Db, card: Uuid) -> Result<(), sqlx::Error> {
    let mut conn = db.write().await?;
    sqlx::query(
        "update boards.cards set step = 'running', blocked_reason = null, updated_at = now() where id = $1",
    )
        .bind(card)
        .execute(&mut *conn)
        .await?;
    Ok(())
}

/// Catch up on runs the trigger couldn't follow: a thread that went idle
/// after its card's step was marked running, before the card knew its thread.
pub async fn sweep(db: &Db) -> Result<u64, sqlx::Error> {
    let mut conn = db.write().await?;
    Ok(sqlx::query(
        "update boards.cards c set step = 'done', updated_at = now() from pi.threads p \
         where p.thread_id = c.thread_id and c.step = 'running' and p.status = 'idle' \
           and p.updated_at > c.updated_at",
    )
    .execute(&mut *conn)
    .await?
    .rows_affected())
}

/// Drop a card's step.
pub async fn clear_step(db: &Db, card: Uuid) -> Result<(), sqlx::Error> {
    let mut conn = db.write().await?;
    sqlx::query("update boards.cards set step = null, updated_at = now() where id = $1")
        .bind(card)
        .execute(&mut *conn)
        .await?;
    Ok(())
}

/// Drop the steps of a thread's cards: it was stopped.
pub async fn clear_thread_steps(db: &Db, thread: Uuid) -> Result<(), sqlx::Error> {
    let mut conn = db.write().await?;
    sqlx::query(
        "update boards.cards set step = null, updated_at = now() where thread_id = $1 and step is not null",
    )
    .bind(thread)
    .execute(&mut *conn)
    .await?;
    Ok(())
}

pub async fn delete_card(db: &Db, board: Uuid, card: Uuid) -> Result<bool, sqlx::Error> {
    let mut conn = db.write().await?;
    let mut tx = conn.begin().await?;
    if !lock(&mut tx, board).await? {
        return Ok(false);
    }
    let gone: Option<(Uuid,)> = sqlx::query_as(
        "delete from boards.cards where board_id = $1 and id = $2 returning column_id",
    )
    .bind(board)
    .bind(card)
    .fetch_optional(&mut *tx)
    .await?;
    if let Some((column,)) = gone {
        let ids = card_ids(&mut tx, column).await?;
        renumber(&mut tx, "cards", &ids).await?;
    }
    tx.commit().await?;
    Ok(gone.is_some())
}

/// Cards whose step's turn ended, for the step worker.
pub async fn done_steps(db: &Db, limit: i64) -> Result<Vec<Uuid>, sqlx::Error> {
    let mut conn = db.read().await?;
    let rows: Vec<(Uuid,)> = sqlx::query_as(
        "select c.id from boards.cards c join boards.boards b on b.id = c.board_id \
         join auth.projects p on p.id = b.project_id and p.boards \
         where c.step = 'done' order by c.updated_at limit $1",
    )
    .bind(limit)
    .fetch_all(&mut *conn)
    .await?;
    Ok(rows.into_iter().map(|r| r.0).collect())
}

/// Take a card whose step is done, so only one worker moves it on: the card,
/// as it is now. None if another took it.
pub async fn claim_done(db: &Db, card: Uuid) -> Result<Option<Card>, sqlx::Error> {
    let mut conn = db.write().await?;
    sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "update boards.cards set step = null, updated_at = now() where id = $1 and step = 'done' \
         returning {CARD_COLUMNS}"
    )))
    .bind(card)
    .fetch_optional(&mut *conn)
    .await
}

/// The project a board is in.
pub async fn project_of(db: &Db, board: Uuid) -> Result<Option<Uuid>, sqlx::Error> {
    let mut conn = db.read().await?;
    let row: Option<(Uuid,)> = sqlx::query_as("select project_id from boards.boards where id = $1")
        .bind(board)
        .fetch_optional(&mut *conn)
        .await?;
    Ok(row.map(|r| r.0))
}

/// A card of any of the project's boards, by its ID or the end of it (at
/// least 6 characters, as `anastroctl board show` prints them). None if
/// there's none, or more than one ends that way.
pub async fn find_card(db: &Db, project: Uuid, key: &str) -> Result<Option<Card>, sqlx::Error> {
    let mut conn = db.read().await?;
    if let Ok(id) = key.parse::<Uuid>() {
        return sqlx::query_as(sqlx::AssertSqlSafe(format!(
            "{CARD} where id = $1 and board_id in (select id from boards.boards where project_id = $2)"
        )))
        .bind(id)
        .bind(project)
        .fetch_optional(&mut *conn)
        .await;
    }
    let key = key.trim().to_ascii_lowercase();
    if key.len() < 6 || !key.chars().all(|c| c.is_ascii_hexdigit() || c == '-') {
        return Ok(None);
    }
    let mut found: Vec<Card> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "{CARD} where id::text like '%' || $1 \
           and board_id in (select id from boards.boards where project_id = $2) limit 2"
    )))
    .bind(&key)
    .bind(project)
    .fetch_all(&mut *conn)
    .await?;
    Ok(if found.len() == 1 { found.pop() } else { None })
}

/// The cards a thread is, with their board's and column's names.
pub async fn thread_cards(
    db: &Db,
    thread: Uuid,
) -> Result<Vec<(Card, String, String)>, sqlx::Error> {
    let mut conn = db.read().await?;
    let cards: Vec<Card> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "{CARD} where thread_id = $1 order by created_at"
    )))
    .bind(thread)
    .fetch_all(&mut *conn)
    .await?;
    let mut out = Vec::new();
    for c in cards {
        let names: (String, String) = sqlx::query_as(
            "select b.name, k.name from boards.boards b join boards.columns k on k.board_id = b.id \
             where b.id = $1 and k.id = $2",
        )
        .bind(c.board_id)
        .bind(c.column_id)
        .fetch_one(&mut *conn)
        .await?;
        out.push((c, names.0, names.1));
    }
    Ok(out)
}

/// A thread's agent said its step is done: its cards whose step is under
/// way are `done`, with the summary, and the step worker is woken.
pub async fn step_done(db: &Db, thread: Uuid, summary: &str) -> Result<Vec<Card>, sqlx::Error> {
    let mut conn = db.write().await?;
    let cards: Vec<Card> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "update boards.cards set step = 'done', step_summary = $2, updated_at = now() \
         where thread_id = $1 and step in ('sent', 'running') returning {CARD_COLUMNS}"
    )))
    .bind(thread)
    .bind(summary)
    .fetch_all(&mut *conn)
    .await?;
    if !cards.is_empty() {
        sqlx::query("select pg_notify('anastro_boards', '')")
            .execute(&mut *conn)
            .await?;
    }
    Ok(cards)
}

/// A thread's agent said it can't finish its step: the step is dropped and
/// its cards marked blocked with the reason.
pub async fn step_blocked(db: &Db, thread: Uuid, reason: &str) -> Result<Vec<Card>, sqlx::Error> {
    let mut conn = db.write().await?;
    sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "update boards.cards set step = null, step_summary = $2, blocked_reason = $2, updated_at = now() \
         where thread_id = $1 and step in ('sent', 'running') returning {CARD_COLUMNS}"
    )))
    .bind(thread)
    .bind(reason)
    .fetch_all(&mut *conn)
    .await
}

/// Count one of a thread's agent's board writes: false, and not counted,
/// once it has made `limit` in the last hour.
pub async fn agent_write(db: &Db, thread: Uuid, limit: i64) -> Result<bool, sqlx::Error> {
    let mut conn = db.write().await?;
    let mut tx = conn.begin().await?;
    // One thread's writes in turn, so two at once can't both take the last.
    sqlx::query("select pg_advisory_xact_lock(hashtextextended($1::text, 7))")
        .bind(thread)
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "delete from boards.agent_writes where thread_id = $1 and at < now() - interval '1 hour'",
    )
    .bind(thread)
    .execute(&mut *tx)
    .await?;
    let (made,): (i64,) =
        sqlx::query_as("select count(*) from boards.agent_writes where thread_id = $1")
            .bind(thread)
            .fetch_one(&mut *tx)
            .await?;
    if made >= limit {
        return Ok(false);
    }
    sqlx::query("insert into boards.agent_writes (thread_id) values ($1)")
        .bind(thread)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(true)
}

/// A thread's ancestors through `spawned_by` (its parent, theirs, …) and
/// its descendants (its sub-agents, theirs, …).
pub async fn thread_family(db: &Db, thread: Uuid) -> Result<Vec<Uuid>, sqlx::Error> {
    let mut conn = db.read().await?;
    let rows: Vec<(Uuid,)> = sqlx::query_as(
        "with recursive up(id) as ( \
             select spawned_by from threads.threads where id = $1 and spawned_by is not null \
             union select t.spawned_by from threads.threads t join up on t.id = up.id where t.spawned_by is not null), \
         down(id) as ( \
             select id from threads.threads where spawned_by = $1 \
             union select t.id from threads.threads t join down on t.spawned_by = down.id) \
         select id from up union select id from down",
    )
    .bind(thread)
    .fetch_all(&mut *conn)
    .await?;
    Ok(rows.into_iter().map(|r| r.0).collect())
}

/// A gate's decision on a card, in the round it was made.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct Review {
    pub card_id: Uuid,
    pub user_id: Option<Uuid>,
    pub name: Option<String>,
    pub reviewer_thread: Option<Uuid>,
    pub decision: String,
    pub comment: String,
    pub at: OffsetDateTime,
}

/// The decisions of these cards' current rounds, in the columns they're in, oldest first.
pub async fn reviews(db: &Db, cards: &[Uuid]) -> Result<Vec<Review>, sqlx::Error> {
    let mut conn = db.read().await?;
    sqlx::query_as(
        "select r.card_id, r.user_id, u.name, r.reviewer_thread, r.decision, r.comment, r.at \
         from boards.card_reviews r join boards.cards c on c.id = r.card_id \
           and c.column_id = r.column_id and c.review_round = r.round \
         left join auth.users u on u.id = r.user_id \
         where r.card_id = any($1) order by r.at, r.id",
    )
    .bind(cards)
    .fetch_all(&mut *conn)
    .await
}

/// A gate asks anew: a new round, waiting on `review` (`agent` or `pending`).
pub async fn gate_ask(
    db: &Db,
    card: Uuid,
    review: &str,
    reviewer: Option<Uuid>,
) -> Result<Option<Card>, sqlx::Error> {
    let mut conn = db.write().await?;
    sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "update boards.cards set review = $2, review_round = review_round + 1, reviewer_thread = $3, \
         forced_by = null, updated_at = now() where id = $1 returning {CARD_COLUMNS}"
    )))
    .bind(card)
    .bind(review)
    .bind(reviewer)
    .fetch_optional(&mut *conn)
    .await
}

/// Record a decision only while the card still matches the caller's snapshot.
/// A stale decision returns `None` without recording a review or audit event.
#[allow(clippy::too_many_arguments)]
pub async fn decide(
    db: &Db,
    card: &Card,
    user: Option<Uuid>,
    reviewer_thread: Option<Uuid>,
    decision: &str,
    comment: &str,
    review: &str,
) -> Result<Option<Card>, sqlx::Error> {
    let mut conn = db.write().await?;
    let mut tx = conn.begin().await?;
    let forced = if decision == "force" { user } else { None };
    // Multiple control planes can observe the same stopped reviewer. Claim
    // the decision before inserting it, and reject snapshots from an older
    // column, round, or concurrent decision. PostgreSQL rechecks this predicate
    // after waiting for another writer's row lock.
    let out: Option<Card> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "update boards.cards set review = $2, forced_by = coalesce($3, forced_by), \
         reviewer_thread = case when $2 = 'agent' then reviewer_thread end, updated_at = now() \
         where id = $1 and column_id = $4 and review_round = $5 and updated_at = $6 \
           and review is not distinct from $7 and reviewer_thread is not distinct from $8 \
         returning {CARD_COLUMNS}"
    )))
    .bind(card.id)
    .bind(review)
    .bind(forced)
    .bind(card.column_id)
    .bind(card.review_round)
    .bind(card.updated_at)
    .bind(&card.review)
    .bind(card.reviewer_thread)
    .fetch_optional(&mut *tx)
    .await?;
    let Some(out) = out else {
        return Ok(None);
    };
    sqlx::query(
        "insert into boards.card_reviews (card_id, column_id, round, user_id, reviewer_thread, decision, comment) \
         values ($1, $2, $3, $4, $5, $6, $7)",
    )
    .bind(card.id)
    .bind(card.column_id)
    .bind(card.review_round)
    .bind(user)
    .bind(reviewer_thread)
    .bind(decision)
    .bind(comment)
    .execute(&mut *tx)
    .await?;
    if forced.is_some() {
        let (project, org): (Uuid, Uuid) = sqlx::query_as(
            "select b.project_id, p.org_id from boards.boards b join auth.projects p on p.id = b.project_id where b.id = $1",
        )
        .bind(card.board_id)
        .fetch_one(&mut *tx)
        .await?;
        crate::emit_event(
            &mut *tx,
            "board.card_forced",
            &format!("project:{project}"),
            serde_json::json!({ "org": org, "project": project, "board": card.board_id, "card": card.id, "column": card.column_id, "by": user }),
        )
        .await?;
    }
    tx.commit().await?;
    Ok(Some(out))
}

/// Cards an agent reviewer is reviewing for, by its thread.
pub async fn reviewing(db: &Db, reviewer: Uuid) -> Result<Vec<Card>, sqlx::Error> {
    let mut conn = db.read().await?;
    sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "{CARD} where reviewer_thread = $1 and review = 'agent'"
    )))
    .bind(reviewer)
    .fetch_all(&mut *conn)
    .await
}

/// Cards whose agent reviewer stopped without a verdict: its thread is
/// idle, failed, archived or gone, in projects with boards on.
pub async fn silent_reviewers(db: &Db) -> Result<Vec<Card>, sqlx::Error> {
    let mut conn = db.read().await?;
    sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "{CARD} where review = 'agent' and board_id in (select b.id from boards.boards b \
           join auth.projects p on p.id = b.project_id and p.boards) \
         and (reviewer_thread is null or exists (select from pi.threads t where t.thread_id = reviewer_thread \
              and t.status in ('idle', 'failed', 'archived') and t.updated_at > boards.cards.updated_at))"
    )))
    .fetch_all(&mut *conn)
    .await
}

/// Mark a card's step to run again (`sent`) after changes were asked for.
pub async fn step_again(db: &Db, card: Uuid) -> Result<(), sqlx::Error> {
    step_sent(db, card).await
}

/// A person's name.
pub async fn user_name(db: &Db, user: Uuid) -> Result<Option<String>, sqlx::Error> {
    let mut conn = db.read().await?;
    sqlx::query_scalar("select name from auth.users where id = $1")
        .bind(user)
        .fetch_optional(&mut *conn)
        .await
}

/// One of a card's dependencies: the card it waits for, and whether that's
/// done (in its own board's last column).
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct Dependency {
    pub card_id: Uuid,
    pub depends_on: Uuid,
    pub board_id: Uuid,
    pub title: String,
    pub done: bool,
}

/// The dependencies of these cards.
pub async fn dependencies(db: &Db, cards: &[Uuid]) -> Result<Vec<Dependency>, sqlx::Error> {
    let mut conn = db.read().await?;
    sqlx::query_as(
        "select d.card_id, d.depends_on, o.board_id, o.title, \
           o.column_id = (select k.id from boards.columns k where k.board_id = o.board_id \
                          order by k.position desc limit 1) as done \
         from boards.card_dependencies d join boards.cards o on o.id = d.depends_on \
         where d.card_id = any($1) order by d.created_at",
    )
    .bind(cards)
    .fetch_all(&mut *conn)
    .await
}

/// Whether a card waits on a dependency that isn't done.
pub async fn blocked(db: &Db, card: Uuid) -> Result<bool, sqlx::Error> {
    Ok(dependencies(db, &[card]).await?.iter().any(|d| !d.done))
}

pub enum Depended {
    Added,
    /// The other card isn't one of the project's.
    NotFound,
    /// It would wait on itself.
    Cycle,
}

/// Make `card` depend on `on`, both of the project's boards, unless `on`
/// already waits on `card` (directly or through others).
pub async fn add_dependency(
    db: &Db,
    project: Uuid,
    card: Uuid,
    on: Uuid,
    by: Uuid,
) -> Result<Depended, sqlx::Error> {
    if card == on {
        return Ok(Depended::Cycle);
    }
    let mut conn = db.write().await?;
    let mut tx = conn.begin().await?;
    // Dependencies of a project change one at a time, so two can't make a cycle together.
    sqlx::query("select pg_advisory_xact_lock(hashtextextended($1::text, 11))")
        .bind(project)
        .execute(&mut *tx)
        .await?;
    let (ours,): (i64,) = sqlx::query_as(
        "select count(*) from boards.cards c join boards.boards b on b.id = c.board_id \
         where b.project_id = $1 and c.id = any($2)",
    )
    .bind(project)
    .bind(vec![card, on])
    .fetch_one(&mut *tx)
    .await?;
    if ours != 2 {
        return Ok(Depended::NotFound);
    }
    let (cycle,): (bool,) = sqlx::query_as(
        "with recursive up(id) as (select depends_on from boards.card_dependencies where card_id = $2 \
             union select d.depends_on from boards.card_dependencies d join up on d.card_id = up.id) \
         select exists (select from up where id = $1)",
    )
    .bind(card)
    .bind(on)
    .fetch_one(&mut *tx)
    .await?;
    if cycle {
        return Ok(Depended::Cycle);
    }
    sqlx::query(
        "insert into boards.card_dependencies (card_id, depends_on, created_by) values ($1, $2, $3) \
         on conflict do nothing",
    )
    .bind(card)
    .bind(on)
    .bind(by)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(Depended::Added)
}

/// Drop a dependency; false if there was none.
pub async fn remove_dependency(db: &Db, card: Uuid, on: Uuid) -> Result<bool, sqlx::Error> {
    let mut conn = db.write().await?;
    Ok(
        sqlx::query("delete from boards.card_dependencies where card_id = $1 and depends_on = $2")
            .bind(card)
            .bind(on)
            .execute(&mut *conn)
            .await?
            .rows_affected()
            > 0,
    )
}

pub async fn set_step_waiting(db: &Db, card: Uuid, waiting: bool) -> Result<(), sqlx::Error> {
    let mut conn = db.write().await?;
    sqlx::query("update boards.cards set step_waiting = $2, updated_at = now() where id = $1")
        .bind(card)
        .bind(waiting)
        .execute(&mut *conn)
        .await?;
    Ok(())
}

/// Cards whose step waited for their dependencies, which are all done now,
/// in projects with boards on. Each is taken (its flag cleared) so only one
/// worker runs its step.
pub async fn unblocked(db: &Db) -> Result<Vec<Card>, sqlx::Error> {
    let mut conn = db.write().await?;
    sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "update boards.cards c set step_waiting = false, updated_at = now() \
         where c.step_waiting and c.board_id in (select b.id from boards.boards b \
           join auth.projects p on p.id = b.project_id and p.boards) \
         and not exists (select from boards.card_dependencies d join boards.cards o on o.id = d.depends_on \
           where d.card_id = c.id and o.column_id <> (select k.id from boards.columns k \
             where k.board_id = o.board_id order by k.position desc limit 1)) \
         returning {CARD_COLUMNS}"
    )))
    .fetch_all(&mut *conn)
    .await
}

pub async fn set_rule_moved(db: &Db, card: Uuid) -> Result<(), sqlx::Error> {
    let mut conn = db.write().await?;
    sqlx::query("update boards.cards set rule_moved = true where id = $1")
        .bind(card)
        .execute(&mut *conn)
        .await?;
    Ok(())
}

/// A linked pull request of a card's thread, and what GitHub last said of it.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct CardPull {
    pub thread_id: Uuid,
    pub project_id: Uuid,
    pub repo: String,
    pub number: i64,
    pub state: Option<String>,
    pub checks: Option<String>,
    pub revision: i64,
}

/// Card threads' pull requests to read from GitHub again: never read, marked
/// by a webhook since, or open and read more than `stale` ago. Merged and
/// closed ones are read again only when marked.
pub async fn pulls_to_read(
    db: &Db,
    stale: time::Duration,
    limit: i64,
) -> Result<Vec<CardPull>, sqlx::Error> {
    let mut conn = db.read().await?;
    sqlx::query_as(
        "select p.thread_id, t.project_id, p.repo, p.number, p.state, p.checks, p.revision \
         from threads.pull_requests p join threads.threads t on t.id = p.thread_id \
         join auth.projects project on project.id = t.project_id and project.boards \
         where exists (select from boards.cards c where c.thread_id = p.thread_id) \
           and (p.state_revision is distinct from p.revision \
                or ((p.state is null or p.state in ('draft', 'open')) \
                    and (p.state_at is null or p.state_at < now() - $1))) \
         order by p.state_at nulls first limit $2",
    )
    .bind(stale)
    .bind(limit)
    .fetch_all(&mut *conn)
    .await
}

/// Keep what GitHub said of a pull request, as of the revision it was read at.
pub async fn set_pull_state(
    db: &Db,
    pull: &CardPull,
    state: &str,
    checks: Option<&str>,
) -> Result<(), sqlx::Error> {
    let mut conn = db.write().await?;
    sqlx::query(
        "update threads.pull_requests set state = $4, checks = $5, state_at = now(), state_revision = $6 \
         where thread_id = $1 and repo = $2 and number = $3",
    )
    .bind(pull.thread_id)
    .bind(&pull.repo)
    .bind(pull.number)
    .bind(state)
    .bind(checks)
    .bind(pull.revision)
    .execute(&mut *conn)
    .await?;
    Ok(())
}

/// GitHub couldn't be read for a pull request: try again once it's stale.
pub async fn pull_read_failed(db: &Db, pull: &CardPull) -> Result<(), sqlx::Error> {
    let mut conn = db.write().await?;
    sqlx::query(
        "update threads.pull_requests set state_at = now(), state_revision = $4 \
         where thread_id = $1 and repo = $2 and number = $3",
    )
    .bind(pull.thread_id)
    .bind(&pull.repo)
    .bind(pull.number)
    .bind(pull.revision)
    .execute(&mut *conn)
    .await?;
    Ok(())
}

/// A card thread's linked pull request and its state, for the card.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct PullState {
    pub thread_id: Uuid,
    pub repo: String,
    pub number: i64,
    pub state: Option<String>,
    pub checks: Option<String>,
}

/// Each card thread's linked pull requests' states, for the cards.
pub async fn pull_states(db: &Db, threads: &[Uuid]) -> Result<Vec<PullState>, sqlx::Error> {
    let mut conn = db.read().await?;
    sqlx::query_as(
        "select thread_id, repo, number, state, checks from threads.pull_requests \
         where thread_id = any($1) order by repo, number",
    )
    .bind(threads)
    .fetch_all(&mut *conn)
    .await
}

/// Cards in columns with a pull request rule whose thread's pull requests
/// are all merged or closed now, and that no rule moved there: each with
/// where its rule sends it.
pub async fn rule_cards(db: &Db) -> Result<Vec<(Card, Uuid, &'static str)>, sqlx::Error> {
    let mut conn = db.read().await?;
    #[derive(sqlx::FromRow)]
    struct Row {
        id: Uuid,
        on_merged: Option<Uuid>,
        on_closed: Option<Uuid>,
        any_merged: bool,
        all_final: bool,
    }
    let rows: Vec<Row> = sqlx::query_as(
        "select c.id, k.on_merged, k.on_closed, \
           coalesce(bool_or(p.state = 'merged'), false) as any_merged, \
           coalesce(bool_and(p.state in ('merged', 'closed')), false) as all_final \
         from boards.cards c join boards.columns k on k.id = c.column_id \
         join boards.boards b on b.id = c.board_id join auth.projects project on project.id = b.project_id and project.boards \
         join threads.pull_requests p on p.thread_id = c.thread_id \
         where (k.on_merged is not null or k.on_closed is not null) and not c.rule_moved \
         group by c.id, k.on_merged, k.on_closed",
    )
    .fetch_all(&mut *conn)
    .await?;
    let mut out = Vec::new();
    for r in rows {
        if !r.all_final {
            continue;
        }
        let (to, why) = if r.any_merged {
            (r.on_merged, "merged")
        } else {
            (r.on_closed, "closed")
        };
        let id = r.id;
        let Some(to) = to else {
            continue;
        };
        let card: Card = sqlx::query_as(sqlx::AssertSqlSafe(format!("{CARD} where id = $1")))
            .bind(id)
            .fetch_one(&mut *conn)
            .await?;
        out.push((card, to, why));
    }
    Ok(out)
}

/// Pending turn controls and their revisions; acknowledgment never clears a newer entry.
pub async fn workflow_controls(
    db: &Db,
    thread: Uuid,
) -> Result<Vec<(Uuid, i64, serde_json::Value)>, sqlx::Error> {
    let mut conn = db.write().await?;
    sqlx::query_as("select c.id, c.workflow_revision, c.workflow from boards.cards c join boards.boards b on b.id=c.board_id join auth.projects p on p.id=b.project_id where c.thread_id=$1 and p.boards and c.workflow <> '{}'::jsonb order by c.id")
        .bind(thread).fetch_all(&mut *conn).await
}

pub async fn completion_controls(
    db: &Db,
    card: Uuid,
    actions: &serde_json::Value,
) -> Result<(), sqlx::Error> {
    let mut conn = db.write().await?;
    sqlx::query("update boards.cards set workflow=workflow || boards.workflow_controls($2), workflow_revision=workflow_revision+1 where id=$1 and boards.workflow_controls($2) <> '{}'::jsonb")
        .bind(card).bind(actions).execute(&mut *conn).await?;
    Ok(())
}

pub async fn has_workflow(db: &Db, card: Uuid) -> Result<bool, sqlx::Error> {
    let mut conn = db.read().await?;
    sqlx::query_scalar("select workflow <> '{}'::jsonb from boards.cards where id=$1")
        .bind(card)
        .fetch_one(&mut *conn)
        .await
}

fn workflow_targets_valid(events: &serde_json::Value, ids: &[Uuid], source: Option<Uuid>) -> bool {
    ["on_turn_start", "on_turn_complete"].iter().all(|event| {
        events[*event]
            .as_array()
            .into_iter()
            .flatten()
            .all(|action| {
                action["type"] != "move_to_step"
                    || action["column"]
                        .as_str()
                        .and_then(|s| s.parse::<Uuid>().ok())
                        .is_some_and(|id| Some(id) != source && ids.contains(&id))
            })
    })
}
