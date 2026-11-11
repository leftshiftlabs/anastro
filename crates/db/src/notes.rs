//! A project's shared notes (§15.3): one Yjs document per project, edited
//! live. Its compacted state and the edits since are kept here; apid
//! merges them (it has the CRDT), and every apid hears of each edit on
//! [`CHANNEL`].

use sqlx::{PgConnection, Postgres, Transaction};
use time::OffsetDateTime;
use uuid::Uuid;

use crate::Db;

/// Where each edit is announced: `{"project": …, "id": …, "origin": …}`;
/// and an awareness update (who's there, their cursors) on
/// [`AWARENESS_CHANNEL`] as `{"project": …, "origin": …, "update": base64}`.
pub const CHANNEL: &str = "anastro_notes";
pub const AWARENESS_CHANNEL: &str = "anastro_notes_awareness";

/// What's stored of a project's notes.
#[derive(Debug, Clone, Default)]
pub struct Stored {
    /// The compacted Yjs state, if any yet.
    pub state: Option<Vec<u8>>,
    /// The JSON the notes were saved as before they were live, to start from.
    pub legacy: Option<serde_json::Value>,
    /// Edits since `state`, oldest first: `(id, update)`.
    pub updates: Vec<(i64, Vec<u8>)>,
    /// The newest edit `state` holds.
    pub compacted_through: i64,
    pub agent_access: bool,
    /// Who edited last, by name, and when.
    pub updated_by: Option<String>,
    pub updated_at: Option<OffsetDateTime>,
}

/// Everything stored of `project`'s notes.
pub async fn load(db: &Db, project: Uuid) -> Result<Stored, sqlx::Error> {
    let mut conn = db.read().await?;
    load_in(&mut conn, project).await
}

/// A `notes.project_notes` row as `load_in` reads it.
type Row = (
    Option<Vec<u8>>,
    Option<serde_json::Value>,
    bool,
    Option<String>,
    OffsetDateTime,
    i64,
);

async fn load_in(conn: &mut PgConnection, project: Uuid) -> Result<Stored, sqlx::Error> {
    let row: Option<Row> = sqlx::query_as(
        "select n.state, n.content, n.agent_access, u.name, n.updated_at, n.compacted_through \
           from notes.project_notes n left join auth.users u on u.id = n.updated_by where n.project_id = $1",
    )
    .bind(project)
    .fetch_optional(&mut *conn)
    .await?;
    let updates: Vec<(i64, Vec<u8>)> = sqlx::query_as(
        r#"select id, "update" from notes.project_note_updates where project_id = $1 order by id"#,
    )
    .bind(project)
    .fetch_all(&mut *conn)
    .await?;
    let last: Option<(Option<String>, OffsetDateTime)> = sqlx::query_as(
        "select u.name, p.at from notes.project_note_updates p left join auth.users u on u.id = p.by_user \
          where p.project_id = $1 order by p.id desc limit 1",
    )
    .bind(project)
    .fetch_optional(&mut *conn)
    .await?;
    let mut s = Stored {
        updates,
        ..Default::default()
    };
    if let Some((state, legacy, agent_access, by, at, through)) = row {
        s.compacted_through = through;
        s.state = state;
        s.legacy = if s.state.is_none() { legacy } else { None };
        s.agent_access = agent_access;
        s.updated_by = by;
        s.updated_at = Some(at);
    }
    if let Some((by, at)) = last {
        s.updated_by = by;
        s.updated_at = Some(at);
    }
    Ok(s)
}

/// What an apid that has applied every edit through `seen` lacks: the
/// edits after it, and the compacted state too when it took edits after
/// `seen` that are gone.
pub async fn catch_up(
    db: &Db,
    project: Uuid,
    seen: i64,
) -> Result<(Option<Vec<u8>>, Vec<(i64, Vec<u8>)>), sqlx::Error> {
    let mut conn = db.read().await?;
    let state: Option<Vec<u8>> = sqlx::query_scalar(
        "select state from notes.project_notes where project_id = $1 and compacted_through > $2 and state is not null",
    )
    .bind(project)
    .bind(seen)
    .fetch_optional(&mut *conn)
    .await?
    .flatten();
    let updates = sqlx::query_as(r#"select id, "update" from notes.project_note_updates where project_id = $1 and id > $2 order by id"#)
        .bind(project)
        .bind(seen)
        .fetch_all(&mut *conn)
        .await?;
    Ok((state, updates))
}

/// Notes saved whole before they were live become the document's first
/// state, once: `convert` makes it from their JSON. Under the project's
/// lock, so every apid starts from the same one.
pub async fn convert_legacy(
    db: &Db,
    project: Uuid,
    convert: impl FnOnce(&serde_json::Value) -> Vec<u8>,
) -> Result<(), sqlx::Error> {
    let mut conn = db.write().await?;
    let mut tx = conn.begin().await?;
    lock(&mut tx, project).await?;
    let legacy: Option<serde_json::Value> =
        sqlx::query_scalar("select content from notes.project_notes where project_id = $1 and state is null and content is not null")
            .bind(project)
            .fetch_optional(&mut *tx)
            .await?
            .flatten();
    if let Some(legacy) = legacy {
        sqlx::query("update notes.project_notes set state = $2 where project_id = $1")
            .bind(project)
            .bind(convert(&legacy))
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await
}

async fn lock(tx: &mut Transaction<'_, Postgres>, project: Uuid) -> Result<(), sqlx::Error> {
    sqlx::query("select pg_advisory_xact_lock(hashtextextended('notes:' || $1::text, 0))")
        .bind(project)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

/// Keep an edit of `project`'s notes, by `by`, and announce it from
/// `origin` (the apid it came to). Edits of one project are kept in order:
/// their IDs commit as they're given.
pub async fn append(
    db: &Db,
    project: Uuid,
    update: &[u8],
    by: Option<Uuid>,
    origin: &str,
) -> Result<i64, sqlx::Error> {
    let mut conn = db.write().await?;
    let mut tx = conn.begin().await?;
    lock(&mut tx, project).await?;
    let (id,): (i64,) =
        sqlx::query_as(r#"insert into notes.project_note_updates (project_id, "update", by_user) values ($1, $2, $3) returning id"#)
            .bind(project)
            .bind(update)
            .bind(by)
            .fetch_one(&mut *tx)
            .await?;
    let payload = serde_json::json!({ "project": project, "id": id, "origin": origin }).to_string();
    sqlx::query("select pg_notify($1, $2)")
        .bind(CHANNEL)
        .bind(payload)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(id)
}

/// Announce an awareness update of `project`'s notes from `origin`.
pub async fn announce_awareness(
    db: &Db,
    project: Uuid,
    origin: &str,
    update_b64: &str,
) -> Result<(), sqlx::Error> {
    let payload = serde_json::json!({ "project": project, "origin": origin, "update": update_b64 })
        .to_string();
    // NOTIFY payloads are at most 8000 bytes: a larger one isn't shared.
    if payload.len() >= 8000 {
        return Ok(());
    }
    let mut conn = db.write().await?;
    sqlx::query("select pg_notify($1, $2)")
        .bind(AWARENESS_CHANNEL)
        .bind(payload)
        .execute(&mut *conn)
        .await?;
    Ok(())
}

/// Compact `project`'s notes: `merge` gets what's stored and returns the
/// state with every edit in it; the edits it took go. Under the project's
/// lock, so no edit lands in between.
pub async fn compact(
    db: &Db,
    project: Uuid,
    merge: impl FnOnce(&Stored) -> Option<Vec<u8>>,
) -> Result<(), sqlx::Error> {
    let mut conn = db.write().await?;
    let mut tx = conn.begin().await?;
    lock(&mut tx, project).await?;
    let stored = load_in(&mut tx, project).await?;
    let Some(last) = stored.updates.last().map(|u| u.0) else {
        return tx.commit().await;
    };
    let Some(state) = merge(&stored) else {
        return tx.commit().await;
    };
    let by: Option<Uuid> =
        sqlx::query_scalar("select by_user from notes.project_note_updates where project_id = $1 order by id desc limit 1")
            .bind(project)
            .fetch_one(&mut *tx)
            .await?;
    sqlx::query(
        "insert into notes.project_notes (project_id, state, updated_by, updated_at, compacted_through) \
         values ($1, $2, $3, now(), $4) \
         on conflict (project_id) do update set state = excluded.state, updated_by = excluded.updated_by, \
            updated_at = now(), compacted_through = excluded.compacted_through",
    )
    .bind(project)
    .bind(&state)
    .bind(by)
    .bind(last)
    .execute(&mut *tx)
    .await?;
    sqlx::query("delete from notes.project_note_updates where project_id = $1 and id <= $2")
        .bind(project)
        .bind(last)
        .execute(&mut *tx)
        .await?;
    tx.commit().await
}

/// Let the project's agents read its notes, or not.
pub async fn set_agent_access(db: &Db, project: Uuid, on: bool) -> Result<(), sqlx::Error> {
    let mut conn = db.write().await?;
    sqlx::query(
        "insert into notes.project_notes (project_id, agent_access) values ($1, $2) \
         on conflict (project_id) do update set agent_access = excluded.agent_access",
    )
    .bind(project)
    .bind(on)
    .execute(&mut *conn)
    .await?;
    Ok(())
}
