//! A project's shared notes (§15.3): one document per project, saved whole,
//! each save from the version it was edited from.

use time::OffsetDateTime;
use uuid::Uuid;

use crate::Db;

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct Notes {
    pub content: serde_json::Value,
    pub version: i64,
    pub updated_by: Option<String>,
    pub updated_at: OffsetDateTime,
}

/// How a save went.
#[derive(Debug, Clone)]
pub enum Saved {
    Saved(Notes),
    /// Someone saved since `version`: what's there now.
    Changed(Option<Notes>),
}

const SELECT: &str = "select n.content, n.version, u.name as updated_by, n.updated_at \
     from notes.project_notes n left join auth.users u on u.id = n.updated_by \
     where n.project_id = $1";

/// The project's notes; none until the first save.
pub async fn get(db: &Db, project: Uuid) -> Result<Option<Notes>, sqlx::Error> {
    let mut conn = db.read().await?;
    sqlx::query_as(SELECT)
        .bind(project)
        .fetch_optional(&mut *conn)
        .await
}

/// Save `content` over `version` (0: the project has none yet), as `by`.
pub async fn save(
    db: &Db,
    project: Uuid,
    content: &serde_json::Value,
    version: i64,
    by: Option<Uuid>,
) -> Result<Saved, sqlx::Error> {
    let mut conn = db.write().await?;
    let done = sqlx::query(
        "insert into notes.project_notes (project_id, content, version, updated_by) \
         values ($1, $2, 1, $4) \
         on conflict (project_id) do update \
            set content = excluded.content, version = notes.project_notes.version + 1, \
                updated_by = excluded.updated_by, updated_at = now() \
          where notes.project_notes.version = $3",
    )
    .bind(project)
    .bind(content)
    .bind(version)
    .bind(by)
    .execute(&mut *conn)
    .await?;
    let now: Option<Notes> = sqlx::query_as(SELECT)
        .bind(project)
        .fetch_optional(&mut *conn)
        .await?;
    // A first save (0) over notes someone made meanwhile changes nothing, as a stale one doesn't.
    Ok(match now {
        Some(n) if done.rows_affected() > 0 => Saved::Saved(n),
        other => Saved::Changed(other),
    })
}
