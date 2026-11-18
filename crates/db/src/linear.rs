//! Linear (docs/board-automation.md §10.2): an org's connected workspaces
//! and the teams its projects use.

use time::OffsetDateTime;
use uuid::Uuid;

use crate::Db;

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct Workspace {
    pub id: Uuid,
    pub org_id: Uuid,
    pub linear_id: String,
    pub name: String,
    pub url_key: String,
    pub client_id: String,
    pub wrapped_dek: Vec<u8>,
    pub ciphertext: Vec<u8>,
    pub token_expires_at: Option<OffsetDateTime>,
    pub webhook: String,
    pub webhook_id: Option<String>,
    pub connected_by: Option<Uuid>,
    pub connected_at: OffsetDateTime,
}

pub async fn workspaces(db: &Db, org: Uuid) -> Result<Vec<Workspace>, sqlx::Error> {
    let mut conn = db.read().await?;
    sqlx::query_as("select * from integrations.linear_workspaces where org_id = $1 order by name")
        .bind(org)
        .fetch_all(&mut *conn)
        .await
}

pub async fn workspace(db: &Db, id: Uuid) -> Result<Option<Workspace>, sqlx::Error> {
    let mut conn = db.read().await?;
    sqlx::query_as("select * from integrations.linear_workspaces where id = $1")
        .bind(id)
        .fetch_optional(&mut *conn)
        .await
}

/// Workspaces connected to this Linear organization, in any org.
pub async fn by_linear_id(db: &Db, linear_id: &str) -> Result<Vec<Workspace>, sqlx::Error> {
    let mut conn = db.read().await?;
    sqlx::query_as("select * from integrations.linear_workspaces where linear_id = $1")
        .bind(linear_id)
        .fetch_all(&mut *conn)
        .await
}

pub struct NewWorkspace<'a> {
    pub id: Uuid,
    pub org: Uuid,
    pub linear_id: &'a str,
    pub name: &'a str,
    pub url_key: &'a str,
    pub client_id: &'a str,
    pub sealed: (Vec<u8>, Vec<u8>),
    pub token_expires_at: Option<OffsetDateTime>,
    pub by: Uuid,
}

/// Connect a workspace, or connect it again (new credentials): the row.
pub async fn connect(db: &Db, w: NewWorkspace<'_>) -> Result<Workspace, sqlx::Error> {
    let mut tx = db.write().await?;
    let row: Workspace = sqlx::query_as(
        "insert into integrations.linear_workspaces \
           (id, org_id, linear_id, name, url_key, client_id, wrapped_dek, ciphertext, token_expires_at, connected_by) \
         values ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10) \
         on conflict (org_id, linear_id) do update set name = excluded.name, url_key = excluded.url_key, \
           client_id = excluded.client_id, wrapped_dek = excluded.wrapped_dek, ciphertext = excluded.ciphertext, \
           token_expires_at = excluded.token_expires_at, connected_by = excluded.connected_by, connected_at = now() \
         returning *",
    )
    .bind(w.id)
    .bind(w.org)
    .bind(w.linear_id)
    .bind(w.name)
    .bind(w.url_key)
    .bind(w.client_id)
    .bind(&w.sealed.0)
    .bind(&w.sealed.1)
    .bind(w.token_expires_at)
    .bind(w.by)
    .fetch_one(&mut *tx)
    .await?;
    crate::emit_event(
        &mut *tx,
        "org.linear_connected",
        &format!("org:{}", w.org),
        serde_json::json!({ "org": w.org, "workspace": row.id, "linear": w.linear_id, "name": w.name, "by": w.by }),
    )
    .await?;
    Ok(row)
}

/// New secrets (a refreshed token, a webhook's secret).
pub async fn set_secrets(
    db: &Db,
    id: Uuid,
    sealed: &(Vec<u8>, Vec<u8>),
    token_expires_at: Option<OffsetDateTime>,
) -> Result<(), sqlx::Error> {
    let mut conn = db.write().await?;
    sqlx::query(
        "update integrations.linear_workspaces set wrapped_dek = $2, ciphertext = $3, token_expires_at = $4 where id = $1",
    )
    .bind(id)
    .bind(&sealed.0)
    .bind(&sealed.1)
    .bind(token_expires_at)
    .execute(&mut *conn)
    .await?;
    Ok(())
}

pub async fn set_webhook(
    db: &Db,
    id: Uuid,
    kind: &str,
    webhook_id: Option<&str>,
) -> Result<(), sqlx::Error> {
    let mut conn = db.write().await?;
    sqlx::query(
        "update integrations.linear_workspaces set webhook = $2, webhook_id = $3 where id = $1",
    )
    .bind(id)
    .bind(kind)
    .bind(webhook_id)
    .execute(&mut *conn)
    .await?;
    Ok(())
}

/// Disconnect a workspace: its projects' teams go; boards' cards and sources stay.
pub async fn disconnect(db: &Db, org: Uuid, id: Uuid, by: Uuid) -> Result<bool, sqlx::Error> {
    let mut tx = db.write().await?;
    let gone: Option<(String, String)> = sqlx::query_as(
        "delete from integrations.linear_workspaces where org_id = $1 and id = $2 returning linear_id, name",
    )
    .bind(org)
    .bind(id)
    .fetch_optional(&mut *tx)
    .await?;
    let Some((linear, name)) = gone else {
        return Ok(false);
    };
    crate::emit_event(
        &mut *tx,
        "org.linear_disconnected",
        &format!("org:{org}"),
        serde_json::json!({ "org": org, "workspace": id, "linear": linear, "name": name, "by": by }),
    )
    .await?;
    Ok(true)
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct ProjectTeam {
    pub project_id: Uuid,
    pub workspace_id: Uuid,
    pub team_id: String,
    pub key: String,
    pub name: String,
    pub added_at: OffsetDateTime,
}

pub async fn project_teams(db: &Db, project: Uuid) -> Result<Vec<ProjectTeam>, sqlx::Error> {
    let mut conn = db.read().await?;
    sqlx::query_as(
        "select project_id, workspace_id, team_id, key, name, added_at from integrations.project_linear_teams \
         where project_id = $1 order by key",
    )
    .bind(project)
    .fetch_all(&mut *conn)
    .await
}

/// One of the project's teams, by its ID or key (`ENG`).
pub async fn project_team(
    db: &Db,
    project: Uuid,
    team: &str,
) -> Result<Option<ProjectTeam>, sqlx::Error> {
    let mut conn = db.read().await?;
    sqlx::query_as(
        "select project_id, workspace_id, team_id, key, name, added_at from integrations.project_linear_teams \
         where project_id = $1 and (team_id = $2 or lower(key) = lower($2))",
    )
    .bind(project)
    .bind(team)
    .fetch_optional(&mut *conn)
    .await
}

pub struct NewTeam<'a> {
    pub project: Uuid,
    pub workspace: Uuid,
    pub team_id: &'a str,
    pub key: &'a str,
    pub name: &'a str,
    pub by: Uuid,
}

/// Whether it's new to the project.
pub async fn add_team(db: &Db, t: NewTeam<'_>) -> Result<bool, sqlx::Error> {
    let mut conn = db.write().await?;
    Ok(sqlx::query(
        "insert into integrations.project_linear_teams (project_id, workspace_id, team_id, key, name, added_by) \
         values ($1, $2, $3, $4, $5, $6) on conflict do nothing",
    )
    .bind(t.project)
    .bind(t.workspace)
    .bind(t.team_id)
    .bind(t.key)
    .bind(t.name)
    .bind(t.by)
    .execute(&mut *conn)
    .await?
    .rows_affected()
        > 0)
}

pub async fn remove_team(db: &Db, project: Uuid, team: &str) -> Result<bool, sqlx::Error> {
    let mut conn = db.write().await?;
    Ok(sqlx::query(
        "delete from integrations.project_linear_teams where project_id = $1 and (team_id = $2 or lower(key) = lower($2))",
    )
    .bind(project)
    .bind(team)
    .execute(&mut *conn)
    .await?
    .rows_affected()
        > 0)
}

/// A Linear team's issues changed: the sources reading it sync now.
pub async fn team_changed(db: &Db, team: &str) -> Result<(), sqlx::Error> {
    let mut conn = db.write().await?;
    let n = sqlx::query(
        "update boards.sources set sync_due = now() where kind = 'linear' and enabled and filter ->> 'team' = $1",
    )
    .bind(team)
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
