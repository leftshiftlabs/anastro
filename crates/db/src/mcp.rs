//! Remote MCP servers (`integrations.mcp_*`, §19.9): the org's servers, the
//! OAuth clients registered for them, users' connections and authorizations
//! in progress. Credentials arrive here sealed. Every change people make is
//! an event (§6.7) carrying its org.

use serde_json::json;
use sqlx::PgConnection;
use time::OffsetDateTime;
use uuid::Uuid;

use crate::integrations::SealedRow;
use crate::{Db, emit_event};

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct Server {
    pub id: Uuid,
    pub org_id: Uuid,
    pub name: String,
    pub url: String,
    pub auth: String,
    pub projects: Vec<Uuid>,
    pub wrapped_dek: Vec<u8>,
    pub ciphertext: Vec<u8>,
    pub probe: serde_json::Value,
    pub created_by: Option<Uuid>,
    pub created_at: OffsetDateTime,
}

macro_rules! server {
    () => {
        "select id, org_id, name, url, auth, projects, wrapped_dek, ciphertext, probe, \
         created_by, created_at from integrations.mcp_servers"
    };
}

pub async fn servers(db: &Db, org: Uuid) -> Result<Vec<Server>, sqlx::Error> {
    let mut conn = db.read().await?;
    sqlx::query_as(concat!(server!(), " where org_id = $1 order by name"))
        .bind(org)
        .fetch_all(&mut *conn)
        .await
}

/// The servers a project may use: the org's unrestricted ones and those
/// that name it.
pub async fn project_servers(db: &Db, project: Uuid) -> Result<Vec<Server>, sqlx::Error> {
    let mut conn = db.read().await?;
    sqlx::query_as(concat!(
        server!(),
        " where org_id = (select org_id from auth.projects where id = $1) \
         and (projects = '{}' or $1 = any(projects)) order by name"
    ))
    .bind(project)
    .fetch_all(&mut *conn)
    .await
}

pub async fn server(db: &Db, id: Uuid) -> Result<Option<Server>, sqlx::Error> {
    let mut conn = db.read().await?;
    sqlx::query_as(concat!(server!(), " where id = $1"))
        .bind(id)
        .fetch_optional(&mut *conn)
        .await
}

/// Add a server, returning it as stored; `None` if the org already has one by that name.
pub async fn add_server(db: &Db, s: &Server) -> Result<Option<Server>, sqlx::Error> {
    let mut conn = db.write().await?;
    let mut tx = conn.begin().await?;
    let added: Option<Server> = sqlx::query_as(
        "insert into integrations.mcp_servers (id, org_id, name, url, auth, projects, wrapped_dek, \
         ciphertext, probe, created_by, created_at) values ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11) \
         on conflict (org_id, name) do nothing returning id, org_id, name, url, auth, projects, \
         wrapped_dek, ciphertext, probe, created_by, created_at",
    )
    .bind(s.id)
    .bind(s.org_id)
    .bind(&s.name)
    .bind(&s.url)
    .bind(&s.auth)
    .bind(&s.projects)
    .bind(&s.wrapped_dek)
    .bind(&s.ciphertext)
    .bind(&s.probe)
    .bind(s.created_by)
    .bind(s.created_at)
    .fetch_optional(&mut *tx)
    .await?;
    if added.is_some() {
        emit_event(
            &mut *tx,
            "mcp.server_added",
            &format!("mcp_server:{}", s.id),
            json!({ "org": s.org_id, "server": s.id, "name": s.name, "url": s.url, "auth": s.auth, "by": s.created_by }),
        )
        .await?;
    }
    tx.commit().await?;
    Ok(added)
}

/// Remove a server, its clients and everyone's connections to it.
pub async fn remove_server(
    db: &Db,
    id: Uuid,
    by: Option<Uuid>,
) -> Result<Vec<Connection>, sqlx::Error> {
    let mut conn = db.write().await?;
    let mut tx = conn.begin().await?;
    sqlx::query("select id from integrations.mcp_servers where id=$1 for update")
        .bind(id)
        .execute(&mut *tx)
        .await?;
    let grants = sqlx::query_as("delete from integrations.mcp_connections where server_id=$1 returning server_id,user_id,status,status_detail,wrapped_dek,ciphertext,expires_at,scope,connected_at,updated_at")
        .bind(id).fetch_all(&mut *tx).await?;
    let row: Option<(Uuid, String)> =
        sqlx::query_as("delete from integrations.mcp_servers where id = $1 returning org_id, name")
            .bind(id)
            .fetch_optional(&mut *tx)
            .await?;
    if let Some((org, name)) = &row {
        emit_event(
            &mut *tx,
            "mcp.server_removed",
            &format!("mcp_server:{id}"),
            json!({ "org": org, "server": id, "name": name, "by": by }),
        )
        .await?;
    }
    tx.commit().await?;
    Ok(grants)
}

/// A client registered for a server at a redirect URI, and the issuer it's
/// registered with.
pub async fn oauth_client(
    db: &Db,
    server: Uuid,
    redirect_uri: &str,
) -> Result<Option<(String, SealedRow)>, sqlx::Error> {
    let mut conn = db.read().await?;
    let row: Option<(String, Vec<u8>, Vec<u8>)> = sqlx::query_as(
        "select issuer, wrapped_dek, ciphertext from integrations.mcp_oauth_clients \
         where server_id = $1 and redirect_uri = $2",
    )
    .bind(server)
    .bind(redirect_uri)
    .fetch_optional(&mut *conn)
    .await?;
    Ok(row.map(|(issuer, wrapped_dek, ciphertext)| {
        (
            issuer,
            SealedRow {
                wrapped_dek,
                ciphertext,
            },
        )
    }))
}

pub async fn save_oauth_client(
    db: &Db,
    server: Uuid,
    redirect_uri: &str,
    issuer: &str,
    sealed: &SealedRow,
) -> Result<(), sqlx::Error> {
    let mut conn = db.write().await?;
    sqlx::query(
        "insert into integrations.mcp_oauth_clients (server_id, redirect_uri, issuer, wrapped_dek, \
         ciphertext) values ($1, $2, $3, $4, $5) on conflict (server_id, redirect_uri) do update \
         set issuer = $3, wrapped_dek = $4, ciphertext = $5, created_at = now()",
    )
    .bind(server)
    .bind(redirect_uri)
    .bind(issuer)
    .bind(&sealed.wrapped_dek)
    .bind(&sealed.ciphertext)
    .execute(&mut *conn)
    .await
    .map(drop)
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct Connection {
    pub server_id: Uuid,
    pub user_id: Uuid,
    pub status: String,
    pub status_detail: Option<String>,
    pub wrapped_dek: Vec<u8>,
    pub ciphertext: Vec<u8>,
    pub expires_at: Option<OffsetDateTime>,
    pub scope: Option<String>,
    pub connected_at: OffsetDateTime,
    pub updated_at: OffsetDateTime,
}

macro_rules! connection {
    () => {
        "select server_id, user_id, status, status_detail, wrapped_dek, ciphertext, expires_at, \
         scope, connected_at, updated_at from integrations.mcp_connections"
    };
}

/// A user's connections, to any of `servers`.
pub async fn connections(
    db: &Db,
    user: Uuid,
    servers: &[Uuid],
) -> Result<Vec<Connection>, sqlx::Error> {
    let mut conn = db.read().await?;
    sqlx::query_as(concat!(
        connection!(),
        " where user_id = $1 and server_id = any($2)"
    ))
    .bind(user)
    .bind(servers)
    .fetch_all(&mut *conn)
    .await
}

pub async fn connection(
    db: &Db,
    server: Uuid,
    user: Uuid,
) -> Result<Option<Connection>, sqlx::Error> {
    let mut conn = db.read().await?;
    connection_in(&mut conn, server, user).await
}

pub async fn connection_in(
    conn: &mut PgConnection,
    server: Uuid,
    user: Uuid,
) -> Result<Option<Connection>, sqlx::Error> {
    sqlx::query_as(concat!(
        connection!(),
        " where server_id = $1 and user_id = $2"
    ))
    .bind(server)
    .bind(user)
    .fetch_optional(conn)
    .await
}

/// Read a grant and its server identity in one snapshot. An old request must
/// never attach credentials saved for a replacement URL to the original URL.
pub async fn connection_for_server(
    db: &Db,
    s: &Server,
    user: Uuid,
) -> Result<Option<Connection>, sqlx::Error> {
    let mut conn = db.read().await?;
    sqlx::query_as(concat!(connection!(), " where server_id=$1 and user_id=$2 and exists(select from integrations.mcp_servers where id=$1 and ciphertext=$3)"))
        .bind(s.id).bind(user).bind(&s.ciphertext).fetch_optional(&mut *conn).await
}

/// Serialize refreshes of one connection across nodes, for the rest of the
/// transaction: refresh tokens may rotate.
pub async fn lock_connection(
    conn: &mut PgConnection,
    server: Uuid,
    user: Uuid,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "select pg_advisory_xact_lock(hashtextextended('mcp.connection:' || $1::text || ':' || $2::text, 0))",
    )
    .bind(server)
    .bind(user)
    .execute(conn)
    .await
    .map(drop)
}

/// New tokens for a connection: from an authorization (`connected`, an
/// event) or a refresh.
pub async fn save_tokens(
    conn: &mut PgConnection,
    c: &Connection,
    org: Uuid,
    authorized: bool,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "insert into integrations.mcp_connections (server_id, user_id, status, wrapped_dek, \
         ciphertext, expires_at, scope) values ($1, $2, 'connected', $3, $4, $5, $6) \
         on conflict (server_id, user_id) do update set status = 'connected', status_detail = null, \
         wrapped_dek = $3, ciphertext = $4, expires_at = $5, scope = $6, updated_at = now(), \
         connected_at = case when $7 then now() else integrations.mcp_connections.connected_at end",
    )
    .bind(c.server_id)
    .bind(c.user_id)
    .bind(&c.wrapped_dek)
    .bind(&c.ciphertext)
    .bind(c.expires_at)
    .bind(&c.scope)
    .bind(authorized)
    .execute(&mut *conn)
    .await?;
    if authorized {
        emit_event(
            &mut *conn,
            "mcp.connected",
            &format!("user:{}", c.user_id),
            json!({ "org": org, "server": c.server_id, "user": c.user_id }),
        )
        .await?;
    }
    Ok(())
}

/// The server refused the connection's tokens and a refresh didn't help.
pub async fn needs_auth(
    conn: &mut PgConnection,
    server: Uuid,
    user: Uuid,
    org: Uuid,
    detail: &str,
) -> Result<(), sqlx::Error> {
    let changed = sqlx::query(
        "update integrations.mcp_connections set status = 'needs_auth', status_detail = $3, \
         updated_at = now() where server_id = $1 and user_id = $2 and status <> 'needs_auth'",
    )
    .bind(server)
    .bind(user)
    .bind(detail)
    .execute(&mut *conn)
    .await?
    .rows_affected();
    if changed > 0 {
        emit_event(
            &mut *conn,
            "mcp.needs_auth",
            &format!("user:{user}"),
            json!({ "org": org, "server": server, "user": user, "detail": detail }),
        )
        .await?;
    }
    Ok(())
}

pub async fn connection_epoch(db: &Db, server: Uuid, user: Uuid) -> Result<i64, sqlx::Error> {
    let mut conn = db.read().await?;
    epoch_in(&mut conn, server, user).await
}

async fn epoch_in(conn: &mut PgConnection, server: Uuid, user: Uuid) -> Result<i64, sqlx::Error> {
    Ok(sqlx::query_scalar(
        "select epoch from integrations.mcp_connection_epochs where server_id=$1 and user_id=$2",
    )
    .bind(server)
    .bind(user)
    .fetch_optional(conn)
    .await?
    .unwrap_or(0))
}

/// Return the grant actually removed, after any rotating refresh has finished.
pub async fn remove_connection(
    db: &Db,
    server: Uuid,
    user: Uuid,
    org: Uuid,
) -> Result<Option<Connection>, sqlx::Error> {
    let mut conn = db.write().await?;
    let mut tx = conn.begin().await?;
    // Server locks precede connection locks in every writer.
    sqlx::query("select id from integrations.mcp_servers where id=$1 for share")
        .bind(server)
        .execute(&mut *tx)
        .await?;
    lock_connection(&mut tx, server, user).await?;
    sqlx::query("insert into integrations.mcp_connection_epochs(server_id,user_id,epoch) values($1,$2,1) on conflict(server_id,user_id) do update set epoch=integrations.mcp_connection_epochs.epoch+1")
        .bind(server).bind(user).execute(&mut *tx).await?;
    sqlx::query("delete from integrations.mcp_oauth_states where server_id=$1 and user_id=$2")
        .bind(server)
        .bind(user)
        .execute(&mut *tx)
        .await?;
    sqlx::query("delete from integrations.mcp_interactions where server_id=$1 and user_id=$2")
        .bind(server)
        .bind(user)
        .execute(&mut *tx)
        .await?;
    let removed = sqlx::query_as("delete from integrations.mcp_connections where server_id=$1 and user_id=$2 returning server_id,user_id,status,status_detail,wrapped_dek,ciphertext,expires_at,scope,connected_at,updated_at")
        .bind(server).bind(user).fetch_optional(&mut *tx).await?;
    emit_event(
        &mut *tx,
        "mcp.disconnected",
        &format!("user:{user}"),
        json!({ "org": org, "server": server, "user": user }),
    )
    .await?;
    tx.commit().await?;
    Ok(removed)
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct State {
    pub server_id: Uuid,
    pub user_id: Uuid,
    pub binding_hash: Option<Vec<u8>>,
    pub return_to: Option<String>,
    pub wrapped_dek: Vec<u8>,
    pub ciphertext: Vec<u8>,
}

pub async fn create_state(
    db: &Db,
    hash: &[u8],
    s: &State,
    ttl: time::Duration,
) -> Result<(), sqlx::Error> {
    let mut conn = db.write().await?;
    sqlx::query("delete from integrations.mcp_oauth_states where expires_at < now()")
        .execute(&mut *conn)
        .await?;
    sqlx::query(
        "insert into integrations.mcp_oauth_states (state_hash, server_id, user_id, binding_hash, \
         return_to, wrapped_dek, ciphertext, expires_at) values ($1, $2, $3, $4, $5, $6, $7, now() + $8)",
    )
    .bind(hash)
    .bind(s.server_id)
    .bind(s.user_id)
    .bind(&s.binding_hash)
    .bind(&s.return_to)
    .bind(&s.wrapped_dek)
    .bind(&s.ciphertext)
    .bind(ttl)
    .execute(&mut *conn)
    .await?;
    Ok(())
}

/// Use up a state that hasn't expired.
pub async fn take_state(db: &Db, hash: &[u8]) -> Result<Option<State>, sqlx::Error> {
    let mut conn = db.write().await?;
    sqlx::query_as(
        "delete from integrations.mcp_oauth_states where state_hash = $1 and expires_at > now() \
         returning server_id, user_id, binding_hash, return_to, wrapped_dek, ciphertext",
    )
    .bind(hash)
    .fetch_optional(&mut *conn)
    .await
}

/// A tool call a thread made (§18.7): who, where and how it went, never the
/// arguments or the result.
pub async fn record_call(
    db: &Db,
    server: &Server,
    tool: &str,
    thread: Uuid,
    acting_as: Uuid,
    outcome: &str,
) -> Result<(), sqlx::Error> {
    let mut conn = db.write().await?;
    emit_event(
        &mut *conn,
        "mcp.tool_called",
        &format!("thread:{thread}"),
        json!({
            "org": server.org_id,
            "server": server.id,
            "server_name": server.name,
            "tool": tool,
            "thread": thread,
            "acting_as": acting_as,
            "outcome": outcome,
        }),
    )
    .await
    .map(drop)
}

/// A project of `org`, by ID or name.
pub async fn org_project(db: &Db, org: Uuid, key: &str) -> Result<Option<Uuid>, sqlx::Error> {
    let mut conn = db.read().await?;
    sqlx::query_scalar(
        "select id from auth.projects where org_id = $1 and (id::text = $2 or name = $2)",
    )
    .bind(org)
    .bind(key)
    .fetch_optional(&mut *conn)
    .await
}

/// Compare-and-swap an edit so a concurrent administrator cannot overwrite credentials.
pub async fn update_server(
    db: &Db,
    old: &Server,
    s: &Server,
    reset: bool,
    by: Option<Uuid>,
) -> Result<Option<Vec<Connection>>, sqlx::Error> {
    let mut conn = db.write().await?;
    let mut tx = conn.begin().await?;
    let changed = sqlx::query("update integrations.mcp_servers set name=$2, url=$3, auth=$4, projects=$5, wrapped_dek=$6, ciphertext=$7, probe=$8 where id=$1 and ciphertext=$9 and name=$10 and projects=$11")
        .bind(s.id).bind(&s.name).bind(&s.url).bind(&s.auth).bind(&s.projects)
        .bind(&s.wrapped_dek).bind(&s.ciphertext).bind(&s.probe).bind(&old.ciphertext)
        .bind(&old.name).bind(&old.projects).execute(&mut *tx).await?.rows_affected() == 1;
    let mut grants = Vec::new();
    if changed {
        if reset {
            grants=sqlx::query_as("delete from integrations.mcp_connections where server_id=$1 returning server_id,user_id,status,status_detail,wrapped_dek,ciphertext,expires_at,scope,connected_at,updated_at")
                .bind(s.id).fetch_all(&mut *tx).await?;
            for statement in [
                "delete from integrations.mcp_oauth_clients where server_id=$1",
                "delete from integrations.mcp_oauth_states where server_id=$1",
                "delete from integrations.mcp_interactions where server_id=$1",
            ] {
                sqlx::query(statement).bind(s.id).execute(&mut *tx).await?;
            }
        }
        emit_event(
            &mut *tx,
            "mcp.server_updated",
            &format!("mcp_server:{}", s.id),
            json!({"org":s.org_id,"server":s.id,"name":s.name,"by":by,"connections_reset":reset}),
        )
        .await?;
    }
    tx.commit().await?;
    Ok(changed.then_some(grants))
}

/// Prevent an authorization or header probe in flight from restoring a grant
/// after an administrator changes or removes the server.
pub async fn save_connection(
    db: &Db,
    s: &Server,
    c: &Connection,
    epoch: i64,
) -> Result<bool, sqlx::Error> {
    let mut conn = db.write().await?;
    let mut tx = conn.begin().await?;
    let current: Option<Vec<u8>> =
        sqlx::query_scalar("select ciphertext from integrations.mcp_servers where id=$1 for share")
            .bind(s.id)
            .fetch_optional(&mut *tx)
            .await?;
    if current.as_deref() != Some(s.ciphertext.as_slice()) {
        return Ok(false);
    }
    lock_connection(&mut tx, s.id, c.user_id).await?;
    if epoch_in(&mut tx, s.id, c.user_id).await? != epoch {
        return Ok(false);
    }
    save_tokens(&mut tx, c, s.org_id, true).await?;
    tx.commit().await?;
    Ok(true)
}

/// Source keys come only from the transport admission middleware, never a
/// client-supplied forwarding header. Serialize the global storage bound too.
pub async fn admit_public_flow(
    db: &Db,
    source: crate::admission::Source,
    flow: &str,
    limit: i32,
) -> Result<bool, sqlx::Error> {
    let mut conn = db.write().await?;
    let mut tx = conn.begin().await?;
    sqlx::query("select pg_advisory_xact_lock(hashtextextended('mcp.public-admission',0))")
        .execute(&mut *tx)
        .await?;
    sqlx::query("delete from auth.mcp_public_admission where expires_at<=now()")
        .execute(&mut *tx)
        .await?;
    let existing: Option<i32> = sqlx::query_scalar(
        "select attempts from auth.mcp_public_admission where source_hash=$1 and flow=$2",
    )
    .bind(source.bytes())
    .bind(flow)
    .fetch_optional(&mut *tx)
    .await?;
    if existing.is_some_and(|n| n >= limit) {
        return Ok(false);
    }
    if existing.is_none() {
        let count: i64 = sqlx::query_scalar("select count(*) from auth.mcp_public_admission")
            .fetch_one(&mut *tx)
            .await?;
        if count >= 10_000 {
            return Ok(false);
        }
    }
    sqlx::query("insert into auth.mcp_public_admission(source_hash,flow,attempts,expires_at) values($1,$2,1,now()+interval '10 minutes') on conflict(source_hash,flow) do update set attempts=auth.mcp_public_admission.attempts+1")
        .bind(source.bytes()).bind(flow).execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(true)
}
