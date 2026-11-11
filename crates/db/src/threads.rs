//! Threads (`threads` schema, §6.6, §14): metadata, thread tokens, checkpoint
//! links, and the project roles that decide who may do what with them. Live
//! run state comes from the sidecar's `pi.threads`, which apid only reads.

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use sqlx::{PgConnection, Postgres, Transaction};
use time::OffsetDateTime;
use uuid::Uuid;

use crate::{Db, emit_event};

/// A user's role on a project (§18.5), highest first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ProjectRole {
    Viewer,
    Editor,
    Owner,
}

/// The user's role on the project: their project membership, or owner for the
/// org's owners and admins (they manage its projects, §18.5).
pub async fn project_role(
    db: &Db,
    user: Uuid,
    project: Uuid,
) -> Result<Option<ProjectRole>, sqlx::Error> {
    let mut conn = db.read().await?;
    role_on(&mut conn, user, project).await
}

async fn role_on(
    conn: &mut PgConnection,
    user: Uuid,
    project: Uuid,
) -> Result<Option<ProjectRole>, sqlx::Error> {
    let row: Option<(Option<String>, Option<String>)> = sqlx::query_as(
        "select pm.role, om.role from auth.projects p \
         join auth.users u on u.id = $1 and u.disabled_at is null \
         left join auth.project_members pm on pm.project_id = p.id and pm.user_id = u.id \
         left join auth.org_members om on om.org_id = p.org_id and om.user_id = u.id \
         where p.id = $2",
    )
    .bind(user)
    .bind(project)
    .fetch_optional(conn)
    .await?;
    let Some((project_role, org_role)) = row else {
        return Ok(None);
    };
    if matches!(org_role.as_deref(), Some("owner" | "admin")) {
        return Ok(Some(ProjectRole::Owner));
    }
    Ok(match project_role.as_deref() {
        Some("owner") => Some(ProjectRole::Owner),
        Some("editor") => Some(ProjectRole::Editor),
        Some("viewer") => Some(ProjectRole::Viewer),
        _ => None,
    })
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct Thread {
    pub id: Uuid,
    pub project_id: Uuid,
    pub title: String,
    pub acting_as: Uuid,
    pub created_by: Uuid,
    pub access: String,
    pub model: Option<String>,
    pub forked_from: Option<Uuid>,
    pub forked_at_entry: Option<i64>,
    pub created_at: OffsetDateTime,
    pub archived_at: Option<OffsetDateTime>,
    /// The sidecar's run state (`pi.threads.status`); absent until it has the thread.
    pub status: Option<String>,
    /// `plan` or `build` (`pi.threads.mode`, §14.11); absent until the sidecar has the thread.
    pub mode: Option<String>,
    pub session_id: Option<Uuid>,
    pub conversation_id: Option<i64>,
    /// The sidecar's: its effort and fast mode (`pi.threads`).
    pub effort: Option<String>,
    pub fast: Option<bool>,
}

const SELECT: &str = "select t.id, t.project_id, t.title, t.acting_as, t.created_by, t.access, t.model, \
     t.forked_from, t.forked_at_entry, t.created_at, t.archived_at, p.status, p.mode, p.session_id, p.conversation_id, \
     p.effort, p.fast from threads.threads t left join pi.threads p on p.thread_id = t.id";

pub struct NewThread<'a> {
    pub project_id: Uuid,
    pub title: &'a str,
    pub user: Uuid,
    pub access: &'a str,
    pub model: Option<&'a str>,
    pub forked_from: Option<(Uuid, i64)>,
}

pub async fn create(db: &Db, new: NewThread<'_>) -> Result<Thread, sqlx::Error> {
    let id = Uuid::now_v7();
    let mut conn = db.write().await?;
    let mut tx = conn.begin().await?;
    sqlx::query(
        "insert into threads.threads (id, project_id, title, acting_as, created_by, access, model, forked_from, forked_at_entry) \
         values ($1, $2, $3, $4, $4, $5, $6, $7, $8)",
    )
    .bind(id)
    .bind(new.project_id)
    .bind(new.title)
    .bind(new.user)
    .bind(new.access)
    .bind(new.model)
    .bind(new.forked_from.map(|f| f.0))
    .bind(new.forked_from.map(|f| f.1))
    .execute(&mut *tx)
    .await?;
    emit_event(
        &mut *tx,
        "thread.created",
        &format!("thread:{id}"),
        serde_json::json!({ "project": new.project_id, "by": new.user, "forked_from": new.forked_from.map(|f| f.0) }),
    )
    .await?;
    let thread = fetch(&mut tx, id).await?.expect("just inserted");
    tx.commit().await?;
    Ok(thread)
}

/// Undo a create the sidecar refused, so no thread exists that it never heard of.
pub async fn forget(db: &Db, id: Uuid) -> Result<(), sqlx::Error> {
    let mut conn = db.write().await?;
    sqlx::query("delete from threads.threads where id = $1")
        .bind(id)
        .execute(&mut *conn)
        .await?;
    Ok(())
}

async fn fetch(conn: &mut PgConnection, id: Uuid) -> Result<Option<Thread>, sqlx::Error> {
    sqlx::query_as(sqlx::AssertSqlSafe(format!("{SELECT} where t.id = $1")))
        .bind(id)
        .fetch_optional(conn)
        .await
}

pub async fn get(db: &Db, id: Uuid) -> Result<Option<Thread>, sqlx::Error> {
    let mut conn = db.read().await?;
    fetch(&mut conn, id).await
}

/// A project's threads, newest first; archived ones only with `archived`.
pub async fn list(
    db: &Db,
    project: Uuid,
    archived: bool,
    limit: i64,
) -> Result<Vec<Thread>, sqlx::Error> {
    let mut conn = db.read().await?;
    sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "{SELECT} where t.project_id = $1 and ($2 or t.archived_at is null) order by t.created_at desc limit $3"
    )))
    .bind(project)
    .bind(archived)
    .bind(limit)
    .fetch_all(&mut *conn)
    .await
}

/// Archive a thread and revoke its tokens (§18.4). False if it already was.
pub async fn archive(db: &Db, id: Uuid, by: Uuid) -> Result<bool, sqlx::Error> {
    let mut conn = db.write().await?;
    let mut tx = conn.begin().await?;
    let done = sqlx::query(
        "update threads.threads set archived_at = now() where id = $1 and archived_at is null",
    )
    .bind(id)
    .execute(&mut *tx)
    .await?
    .rows_affected()
        > 0;
    if done {
        revoke(&mut tx, id).await?;
        emit_event(
            &mut *tx,
            "thread.archived",
            &format!("thread:{id}"),
            serde_json::json!({ "by": by }),
        )
        .await?;
    }
    tx.commit().await?;
    Ok(done)
}

/// Delete a thread: its tokens and checkpoint links go with it, and threads
/// forked from it forget where they came from. The event keeps what it was.
pub async fn delete(db: &Db, id: Uuid, by: Uuid) -> Result<bool, sqlx::Error> {
    let mut conn = db.write().await?;
    let mut tx = conn.begin().await?;
    let row: Option<(Uuid, Uuid, String)> = sqlx::query_as(
        "delete from threads.threads t using auth.projects p \
         where t.id = $1 and p.id = t.project_id returning p.org_id, t.project_id, t.title",
    )
    .bind(id)
    .fetch_optional(&mut *tx)
    .await?;
    if let Some((org, project, title)) = &row {
        emit_event(
            &mut *tx,
            "thread.deleted",
            &format!("thread:{id}"),
            serde_json::json!({ "org": org, "project": project, "title": title, "by": by }),
        )
        .await?;
    }
    tx.commit().await?;
    Ok(row.is_some())
}

/// Rename a thread. False if it's archived (or gone).
pub async fn rename(db: &Db, id: Uuid, title: &str, by: Uuid) -> Result<bool, sqlx::Error> {
    let mut conn = db.write().await?;
    let mut tx = conn.begin().await?;
    let row: Option<(String, Uuid, Uuid)> = sqlx::query_as(
        "update threads.threads t set title = $2 \
         from threads.threads old join auth.projects p on p.id = old.project_id \
         where t.id = $1 and old.id = t.id and t.archived_at is null \
         returning old.title, t.project_id, p.org_id",
    )
    .bind(id)
    .bind(title)
    .fetch_optional(&mut *tx)
    .await?;
    let Some((previous, project, org)) = row else {
        return Ok(false);
    };
    if previous != title {
        emit_event(
            &mut *tx,
            "thread.renamed",
            &format!("thread:{id}"),
            serde_json::json!({ "org": org, "project": project, "by": by, "title": title, "previous": previous }),
        )
        .await?;
    }
    tx.commit().await?;
    Ok(true)
}

/// Switch a thread between `supervised` and `full` access (§15.3). False if
/// it's archived (or gone).
pub async fn set_access(db: &Db, id: Uuid, access: &str, by: Uuid) -> Result<bool, sqlx::Error> {
    let mut conn = db.write().await?;
    let mut tx = conn.begin().await?;
    let row: Option<(String, Uuid, Uuid)> = sqlx::query_as(
        "update threads.threads t set access = $2 \
         from threads.threads old join auth.projects p on p.id = old.project_id \
         where t.id = $1 and old.id = t.id and t.archived_at is null \
         returning old.access, t.project_id, p.org_id",
    )
    .bind(id)
    .bind(access)
    .fetch_optional(&mut *tx)
    .await?;
    let Some((previous, project, org)) = row else {
        return Ok(false);
    };
    if previous != access {
        emit_event(
            &mut *tx,
            "thread.access_changed",
            &format!("thread:{id}"),
            serde_json::json!({ "org": org, "project": project, "by": by, "access": access, "previous": previous }),
        )
        .await?;
    }
    tx.commit().await?;
    Ok(true)
}

/// The model the thread asks the gateway for from now on.
pub async fn set_model(db: &Db, id: Uuid, model: &str) -> Result<(), sqlx::Error> {
    let mut conn = db.write().await?;
    sqlx::query("update threads.threads set model = $2 where id = $1")
        .bind(id)
        .bind(model)
        .execute(&mut *conn)
        .await?;
    Ok(())
}

/// Another editor takes the thread over: from now on it acts as them
/// (§18.6). Its tokens are revoked, so the sidecar's next call fetches one
/// that carries the new user.
pub async fn take_over(db: &Db, id: Uuid, user: Uuid) -> Result<bool, sqlx::Error> {
    let mut conn = db.write().await?;
    let mut tx = conn.begin().await?;
    let previous: Option<(Uuid,)> = sqlx::query_as(
        "update threads.threads t set acting_as = $2 from threads.threads old \
         where t.id = $1 and old.id = t.id and t.archived_at is null returning old.acting_as",
    )
    .bind(id)
    .bind(user)
    .fetch_optional(&mut *tx)
    .await?;
    let Some((previous,)) = previous else {
        return Ok(false);
    };
    revoke(&mut tx, id).await?;
    emit_event(
        &mut *tx,
        "thread.taken_over",
        &format!("thread:{id}"),
        serde_json::json!({ "by": user, "previous": previous }),
    )
    .await?;
    tx.commit().await?;
    Ok(true)
}

async fn revoke(tx: &mut Transaction<'_, Postgres>, thread: Uuid) -> Result<(), sqlx::Error> {
    sqlx::query("delete from threads.tokens where thread_id = $1")
        .bind(thread)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

pub const TOKEN_PREFIX: &str = "anth_";
pub const TOKEN_TTL: time::Duration = time::Duration::hours(1);

fn hash(token: &str) -> Vec<u8> {
    Sha256::digest(token.as_bytes()).to_vec()
}

/// A new thread token (§17.4), or `None` for an archived or unknown thread.
pub async fn mint_token(
    db: &Db,
    thread: Uuid,
) -> Result<Option<(String, OffsetDateTime)>, sqlx::Error> {
    let token = format!(
        "{TOKEN_PREFIX}{}{}",
        Uuid::new_v4().simple(),
        Uuid::new_v4().simple()
    );
    let expires_at = OffsetDateTime::now_utc() + TOKEN_TTL;
    let mut conn = db.write().await?;
    let minted = sqlx::query(
        "insert into threads.tokens (hash, thread_id, expires_at) \
         select $1, id, $3 from threads.threads where id = $2 and archived_at is null",
    )
    .bind(hash(&token))
    .bind(thread)
    .bind(expires_at)
    .execute(&mut *conn)
    .await?
    .rows_affected()
        > 0;
    // Expired tokens go as new ones come.
    sqlx::query("delete from threads.tokens where expires_at < now() - interval '1 hour'")
        .execute(&mut *conn)
        .await?;
    Ok(minted.then_some((token, expires_at)))
}

/// Who a thread token is (§18.6): the thread, its project, and the user it
/// acts as, while that user may still edit the project.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThreadIdentity {
    pub thread: Uuid,
    pub project: Uuid,
    pub acting_as: Uuid,
}

pub async fn identify_token(db: &Db, token: &str) -> Result<Option<ThreadIdentity>, sqlx::Error> {
    if !token.starts_with(TOKEN_PREFIX) {
        return Ok(None);
    }
    let mut conn = db.read().await?;
    let row: Option<(Uuid, Uuid, Uuid)> = sqlx::query_as(
        "select t.id, t.project_id, t.acting_as from threads.tokens k \
         join threads.threads t on t.id = k.thread_id \
         where k.hash = $1 and k.expires_at > now() and t.archived_at is null",
    )
    .bind(hash(token))
    .fetch_optional(&mut *conn)
    .await?;
    let Some((thread, project, acting_as)) = row else {
        return Ok(None);
    };
    // Losing access to the project stops the thread's tokens at once.
    if role_on(&mut conn, acting_as, project)
        .await?
        .is_none_or(|r| r < ProjectRole::Editor)
    {
        return Ok(None);
    }
    Ok(Some(ThreadIdentity {
        thread,
        project,
        acting_as,
    }))
}

/// When a thread token was issued, and the org of its thread's project: what
/// the inference gateway checks revocations against (§17.4).
pub async fn token_grant(
    db: &Db,
    token: &str,
) -> Result<Option<(OffsetDateTime, Uuid)>, sqlx::Error> {
    let mut conn = db.read().await?;
    sqlx::query_as(
        "select k.issued_at, p.org_id from threads.tokens k \
         join threads.threads t on t.id = k.thread_id \
         join auth.projects p on p.id = t.project_id where k.hash = $1",
    )
    .bind(hash(token))
    .fetch_optional(&mut *conn)
    .await
}

/// Record a checkpoint link (§14.5). Call it in the transaction of the
/// machine's head CAS, with the `(conversation, entry)` the tool call names
/// (`X-Anastro-Thread-Entry`). Retries of the same call are no-ops.
pub async fn link_checkpoint(
    conn: &mut PgConnection,
    thread: Uuid,
    conversation: i64,
    entry: i64,
    machine: Uuid,
    snapshot: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "insert into threads.checkpoint_links (thread_id, entry_id, machine_id, conversation_id, snapshot_id) \
         values ($1, $2, $3, $4, $5) on conflict do nothing",
    )
    .bind(thread)
    .bind(entry)
    .bind(machine)
    .bind(conversation)
    .bind(snapshot)
    .execute(conn)
    .await?;
    Ok(())
}

/// The `(conversation, entry)` of an `X-Anastro-Thread-Entry` value,
/// `<conversation>/<task>`, as a checkpoint link names it.
pub fn parse_entry(s: &str) -> Option<(i64, i64)> {
    let (c, e) = s.split_once('/')?;
    Some((c.parse().ok()?, e.parse().ok()?))
}

/// DWFS retention roots from checkpoint links (§13.11): the snapshot of every
/// link whose tool call is still in its thread's Pi log, or whose thread the
/// sidecar hasn't placed in a session yet. A deleted thread takes its links
/// with it. For `dwfs_control::gc::GcOptions::extra_roots`: `$1` is the org.
pub const LINK_ROOTS: &str = "select l.snapshot_id from threads.checkpoint_links l \
      join dwfs.snapshots s on s.id = l.snapshot_id \
     where s.org_id = $1 \
       and (not exists (select from pi.threads p where p.thread_id = l.thread_id) \
            or exists (select from pi.threads p join pi.tasks t \
                         on t.session_id = p.session_id and t.id = l.entry_id \
                        where p.thread_id = l.thread_id))";

/// A machine's files as of an entry: its latest checkpoint link at or before it.
#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct MachineAt {
    pub machine_id: Uuid,
    pub snapshot_id: String,
    pub entry_id: i64,
}

/// What each of `thread`'s machines looked like at `entry` of
/// `conversation` (§14.7): the latest of the thread's links at or before it
/// along the conversation's fork chain in `session`. A thread forked from
/// another has links of its own for the machines it was given
/// ([`copy_links`]).
pub async fn machines_at(
    db: &Db,
    thread: Uuid,
    session: Uuid,
    conversation: i64,
    entry: i64,
) -> Result<Vec<MachineAt>, sqlx::Error> {
    let mut conn = db.read().await?;
    let (convs, uppers) = chain(&mut conn, session, conversation, entry).await?;
    sqlx::query_as(
        "select distinct on (l.machine_id) l.machine_id, l.snapshot_id, l.entry_id \
         from threads.checkpoint_links l \
         join unnest($2::bigint[], $3::bigint[]) as s (conversation_id, upper) \
           on l.conversation_id = s.conversation_id and l.entry_id <= s.upper \
         where l.thread_id = $1 \
         order by l.machine_id, l.entry_id desc",
    )
    .bind(thread)
    .bind(convs)
    .bind(uppers)
    .fetch_all(&mut *conn)
    .await
}

/// A fork's links (§14.7): each link of `from` at or before `entry` along
/// `conversation`'s chain, for the machine the fork got in its machine's
/// place (`machines`: original and copy), on the fork's conversation, so
/// the fork's rollbacks reach its own machines. Idempotent.
#[allow(clippy::too_many_arguments)]
pub async fn copy_links(
    db: &Db,
    from: Uuid,
    session: Uuid,
    conversation: i64,
    entry: i64,
    to: Uuid,
    to_conversation: i64,
    machines: &[(Uuid, Uuid)],
) -> Result<(), sqlx::Error> {
    let mut conn = db.write().await?;
    let (convs, uppers) = chain(&mut conn, session, conversation, entry).await?;
    let (originals, copies): (Vec<Uuid>, Vec<Uuid>) = machines.iter().copied().unzip();
    sqlx::query(
        "insert into threads.checkpoint_links (thread_id, entry_id, machine_id, conversation_id, snapshot_id) \
         select $4, l.entry_id, m.copy, $5, l.snapshot_id \
         from threads.checkpoint_links l \
         join unnest($2::bigint[], $3::bigint[]) as s (conversation_id, upper) \
           on l.conversation_id = s.conversation_id and l.entry_id <= s.upper \
         join unnest($6::uuid[], $7::uuid[]) as m (original, copy) on m.original = l.machine_id \
         where l.thread_id = $1 \
         on conflict do nothing",
    )
    .bind(from)
    .bind(convs)
    .bind(uppers)
    .bind(to)
    .bind(to_conversation)
    .bind(originals)
    .bind(copies)
    .execute(&mut *conn)
    .await?;
    Ok(())
}

/// The fork chain of `conversation` in `session`, from Pi's conversation
/// records: each conversation, and the last of its entries `entry` of the
/// first sees.
async fn chain(
    conn: &mut PgConnection,
    session: Uuid,
    conversation: i64,
    entry: i64,
) -> Result<(Vec<i64>, Vec<i64>), sqlx::Error> {
    let mut convs = Vec::new();
    let mut uppers = Vec::new();
    let (mut current, mut upper) = (conversation, entry);
    for _ in 0..1024 {
        convs.push(current);
        uppers.push(upper);
        let record: Option<(String,)> =
            sqlx::query_as("select record from pi.conversations where session_id = $1 and id = $2")
                .bind(session)
                .bind(current)
                .fetch_optional(&mut *conn)
                .await?;
        let parent = record
            .and_then(|(r,)| serde_json::from_str::<serde_json::Value>(&r).ok())
            .and_then(|r| {
                Some((
                    r["parent"]["conversationId"].as_i64()?,
                    r["parent"]["at"].as_i64()?,
                ))
            });
        let Some((parent, at)) = parent else { break };
        current = parent;
        upper = upper.min(at);
    }
    Ok((convs, uppers))
}

/// A project "always allow" rule (§15.3). Only project owners make them.
pub async fn add_allow_rule(
    db: &Db,
    project: Uuid,
    tool: &str,
    pattern: &str,
    by: Uuid,
) -> Result<(), sqlx::Error> {
    let mut conn = db.write().await?;
    let mut tx = conn.begin().await?;
    let added = sqlx::query(
        "insert into threads.allow_rules (project_id, tool, pattern, created_by) values ($1, $2, $3, $4) \
         on conflict do nothing",
    )
    .bind(project)
    .bind(tool)
    .bind(pattern)
    .bind(by)
    .execute(&mut *tx)
    .await?
    .rows_affected()
        > 0;
    if added {
        emit_event(
            &mut *tx,
            "project.allow_rule_added",
            &format!("project:{project}"),
            serde_json::json!({ "tool": tool, "pattern": pattern, "by": by }),
        )
        .await?;
    }
    tx.commit().await
}
