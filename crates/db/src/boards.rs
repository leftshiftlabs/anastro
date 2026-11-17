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
    pub id: Uuid,
    pub board_id: Uuid,
    pub name: String,
    pub position: i32,
    pub prompt: Option<String>,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub access: Option<String>,
    pub advance: String,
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
    NotFound,
}

pub enum Added {
    Added(Card),
    /// The thread is on the board already, as this card.
    OnBoard(Uuid),
    /// No such column on the board, or thread in the project.
    NotFound,
}

const BOARD: &str = "select id, project_id, name, created_at, updated_at from boards.boards";
const COLUMN: &str = "select c.id, c.board_id, c.name, c.position, c.prompt, c.model, c.effort, c.access, c.advance, \
     (select count(*) from boards.cards k where k.column_id = c.id) as cards from boards.columns c";
const CARD_COLUMNS: &str = "id, board_id, column_id, position, title, description, thread_id, step, moved_by, created_at, updated_at";
const CARD: &str = "select id, board_id, column_id, position, title, description, thread_id, step, moved_by, created_at, updated_at \
     from boards.cards";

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

/// The project's board, by ID or name.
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
                "{BOARD} where project_id = $1 and name = $2"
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
        "insert into boards.columns (id, board_id, name, position, prompt, model, effort, access, advance) \
         values ($1, $2, $3, $4, $5, $6, $7, $8, coalesce($9, 'manual'))",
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
    pub name: Option<String>,
    pub position: Option<i32>,
    /// `Some(None)` removes the step.
    pub step: Option<Option<Step>>,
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
        "insert into boards.cards (id, board_id, column_id, position, title, description, thread_id, moved_by, created_by) \
         values ($1, $2, $3, $4, $5, $6, $7, $8, $8)",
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
    Ok(Added::Added(card))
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
        "update boards.cards c set updated_at = now(), step = \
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
    sqlx::query("update boards.cards set step = 'running', updated_at = now() where id = $1")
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
