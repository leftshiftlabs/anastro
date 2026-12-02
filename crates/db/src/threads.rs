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
    /// The thread it's a side chat of (§14.14).
    pub side_of: Option<Uuid>,
    /// The thread whose agent started it, as a sub-agent (§14.16).
    pub spawned_by: Option<Uuid>,
    /// `thread`, or an assistant's `assistant_home` or `assistant_run`.
    pub kind: String,
    pub created_at: OffsetDateTime,
    pub archived_at: Option<OffsetDateTime>,
    /// The sidecar's run state (`pi.threads.status`); absent until it has the thread.
    pub status: Option<String>,
    pub session_id: Option<Uuid>,
    pub conversation_id: Option<i64>,
    /// The sidecar's: its effort and fast mode (`pi.threads`).
    pub effort: Option<String>,
    pub fast: Option<bool>,
    /// The sidecar's: what a waiting thread waits on, `approval` or `question`.
    pub waiting_on: Option<String>,
    /// When its run state last changed (it started or stopped working), or
    /// when it was created.
    pub last_activity_at: OffsetDateTime,
    /// The newest entry on its current branch.
    pub latest_entry: Option<i64>,
    /// A `/clear` waits for the next message (`pi.threads.clear_pending`, §14.13).
    pub clear_pending: Option<bool>,
    /// What one of its sub-agents, at any depth, waits on a person for (§14.16).
    pub subagent_waiting_on: Option<String>,
    pub usage_limit: Option<serde_json::Value>,
}

const SELECT: &str = "select t.id, t.project_id, t.title, t.acting_as, t.created_by, t.access, coalesce(p.model, t.model) as model, \
     t.forked_from, t.forked_at_entry, t.side_of, t.spawned_by, t.kind, t.created_at, t.archived_at, p.status, p.session_id, p.conversation_id, \
     p.effort, p.fast, p.waiting_on, p.clear_pending, greatest(t.created_at, p.updated_at) as last_activity_at, \
     (select jsonb_build_object('id', r.id, 'account', r.account, 'reset_at', r.reset_at, 'auto_resume', r.auto_resume, \
          'resume_at', case when r.auto_resume then greatest(r.reset_at, \
             (select s.snoozed_until from threads.thread_user_state s where s.thread_id = r.thread_id and s.user_id = r.armed_by)) end) \
        from threads.limit_recovery r where r.thread_id = t.id and p.status = 'failed' \
          and r.conversation_id = p.conversation_id and r.model = p.model) as usage_limit, \
     (select max(e.id) from pi.entries e where e.session_id = p.session_id and e.conversation_id = p.conversation_id) as latest_entry, \
     (with recursive d (id) as (select c.id from threads.threads c where c.spawned_by = t.id \
        union all select c.id from threads.threads c join d on c.spawned_by = d.id) \
      select w.waiting_on from d join pi.threads w on w.thread_id = d.id \
       where w.status = 'waiting' and w.waiting_on is not null \
       order by w.waiting_on limit 1) as subagent_waiting_on \
     from threads.threads t left join pi.threads p on p.thread_id = t.id";

pub struct NewThread<'a> {
    pub project_id: Uuid,
    pub title: &'a str,
    pub user: Uuid,
    pub access: &'a str,
    pub model: Option<&'a str>,
    /// The thread it's forked from, and the entry when it's known yet.
    pub forked_from: Option<(Uuid, Option<i64>)>,
    /// The thread it's a side chat of (§14.14).
    pub side_of: Option<Uuid>,
}

pub async fn create(db: &Db, new: NewThread<'_>) -> Result<Thread, sqlx::Error> {
    let id = Uuid::now_v7();
    let mut conn = db.write().await?;
    let mut tx = conn.begin().await?;
    sqlx::query(
        "insert into threads.threads (id, project_id, title, acting_as, created_by, access, model, forked_from, forked_at_entry, side_of) \
         values ($1, $2, $3, $4, $4, $5, $6, $7, $8, $9)",
    )
    .bind(id)
    .bind(new.project_id)
    .bind(new.title)
    .bind(new.user)
    .bind(new.access)
    .bind(new.model)
    .bind(new.forked_from.map(|f| f.0))
    .bind(new.forked_from.and_then(|f| f.1))
    .bind(new.side_of)
    .execute(&mut *tx)
    .await?;
    emit_event(
        &mut *tx,
        "thread.created",
        &format!("thread:{id}"),
        serde_json::json!({
            "project": new.project_id,
            "by": new.user,
            "forked_from": new.forked_from.map(|f| f.0),
            "side_of": new.side_of,
        }),
    )
    .await?;
    let thread = fetch(&mut tx, id).await?.expect("just inserted");
    tx.commit().await?;
    Ok(thread)
}

/// Make a new thread an assistant's (docs/assistant.md): its home thread,
/// or one of its runs, a child of the home thread. Before the sidecar has it.
pub async fn set_kind(
    db: &Db,
    id: Uuid,
    kind: &str,
    spawned_by: Option<(Uuid, &str)>,
) -> Result<(), sqlx::Error> {
    let mut conn = db.write().await?;
    sqlx::query(
        "update threads.threads set kind = $2, spawned_by = $3, spawned_call = $4 where id = $1",
    )
    .bind(id)
    .bind(kind)
    .bind(spawned_by.map(|s| s.0))
    .bind(spawned_by.map(|s| s.1))
    .execute(&mut *conn)
    .await?;
    Ok(())
}

/// Where a fork was made, once the sidecar has picked the entry.
pub async fn set_forked_at(db: &Db, id: Uuid, entry: i64) -> Result<(), sqlx::Error> {
    let mut conn = db.write().await?;
    sqlx::query("update threads.threads set forked_at_entry = $2 where id = $1")
        .bind(id)
        .bind(entry)
        .execute(&mut *conn)
        .await?;
    Ok(())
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

/// Which of a project's threads [`list`] lists.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Listed {
    Active,
    All,
    Archived,
}

/// A project's threads, newest first. Side chats are listed under their
/// thread instead (`side_chats`).
pub async fn list(
    db: &Db,
    project: Uuid,
    listed: Listed,
    limit: i64,
) -> Result<Vec<Thread>, sqlx::Error> {
    let mut conn = db.read().await?;
    let filter = match listed {
        Listed::Active => " and t.archived_at is null",
        Listed::All => "",
        Listed::Archived => " and t.archived_at is not null",
    };
    sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "{SELECT} where t.project_id = $1{filter} and t.side_of is null and t.spawned_by is null and t.kind = 'thread' order by t.created_at desc limit $2"
    )))
    .bind(project)
    .bind(limit)
    .fetch_all(&mut *conn)
    .await
}

/// These threads, as `list` has them, in no order.
pub async fn get_many(db: &Db, ids: &[Uuid]) -> Result<Vec<Thread>, sqlx::Error> {
    let mut conn = db.read().await?;
    sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "{SELECT} where t.id = any($1)"
    )))
    .bind(ids)
    .fetch_all(&mut *conn)
    .await
}

/// A thread's side chats (§14.14), newest first.
pub async fn side_chats(db: &Db, parent: Uuid) -> Result<Vec<Thread>, sqlx::Error> {
    let mut conn = db.read().await?;
    sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "{SELECT} where t.side_of = $1 order by t.created_at desc"
    )))
    .bind(parent)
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
        crate::machines::archive_thread_machines(&mut tx, id, &format!("user:{by}")).await?;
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

/// Archive one top-level thread that isn't working and that everyone who has
/// it in their sidebar has had settled for `after` (§14.13): settled by hand
/// that long ago, or left to auto-settle and inactive that long. Pinning,
/// snoozing or un-settling keeps it. Its machines are detached and spun down,
/// as archiving by hand does. None when no thread is due.
pub async fn archive_settled(
    db: &Db,
    after: std::time::Duration,
) -> Result<Option<Uuid>, sqlx::Error> {
    let mut conn = db.write().await?;
    let mut tx = conn.begin().await?;
    let id: Option<Uuid> = sqlx::query_scalar(
        "select t.id from threads.threads t left join pi.threads p on p.thread_id = t.id \
         cross join lateral (select greatest(t.created_at, p.updated_at) as active, \
           now() - make_interval(secs => $1) as cutoff) a \
         where t.archived_at is null and t.spawned_by is null and t.side_of is null and t.kind = 'thread' \
           and coalesce(p.status, 'idle') in ('idle', 'failed') and a.active < a.cutoff \
           and not exists (select from threads.thread_user_state s \
             join auth.users u on u.id = s.user_id and u.disabled_at is null \
             join auth.projects pr on pr.id = t.project_id \
             where s.thread_id = t.id \
               and (exists (select from auth.project_members pm where pm.project_id = pr.id and pm.user_id = u.id) \
                 or exists (select from auth.org_members om where om.org_id = pr.org_id and om.user_id = u.id)) \
               and not coalesce((s.snoozed_until is null or s.snoozed_until < a.cutoff) \
                 and ((s.settled_at >= a.active and s.settled_at < a.cutoff) \
                   or (s.auto_settle and s.pinned_at is null \
                     and (s.unsettled_at is null or s.unsettled_at < a.active))), false)) \
         order by a.active limit 1 for update of t skip locked",
    )
    .bind(after.as_secs_f64())
    .fetch_optional(&mut *tx)
    .await?;
    let Some(id) = id else {
        return Ok(None);
    };
    sqlx::query("update threads.threads set archived_at = now() where id = $1")
        .bind(id)
        .execute(&mut *tx)
        .await?;
    revoke(&mut tx, id).await?;
    crate::machines::archive_thread_machines(&mut tx, id, "apid:settled").await?;
    emit_event(
        &mut *tx,
        "thread.archived",
        &format!("thread:{id}"),
        serde_json::json!({ "by": null, "settled_for_secs": after.as_secs() }),
    )
    .await?;
    tx.commit().await?;
    Ok(Some(id))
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

/// Take a thread out of the archive. False if it wasn't archived (or is gone).
pub async fn unarchive(db: &Db, id: Uuid, by: Uuid) -> Result<bool, sqlx::Error> {
    let mut conn = db.write().await?;
    let mut tx = conn.begin().await?;
    let done = sqlx::query(
        "update threads.threads set archived_at = null where id = $1 and archived_at is not null",
    )
    .bind(id)
    .execute(&mut *tx)
    .await?
    .rows_affected()
        > 0;
    if done {
        emit_event(
            &mut *tx,
            "thread.unarchived",
            &format!("thread:{id}"),
            serde_json::json!({ "by": by }),
        )
        .await?;
    }
    tx.commit().await?;
    Ok(done)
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
        "update threads.threads t set acting_as = $2, access_revoked_at = null from threads.threads old \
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
         select $1, id, $3 from threads.threads where id = $2 and archived_at is null and access_revoked_at is null",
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
    /// The stored digest of the exact token used for this request.
    pub token_hash: Vec<u8>,
}

pub async fn identify_token(db: &Db, token: &str) -> Result<Option<ThreadIdentity>, sqlx::Error> {
    if !token.starts_with(TOKEN_PREFIX) {
        return Ok(None);
    }
    let mut conn = db.read().await?;
    let row: Option<(Uuid, Uuid, Uuid, Vec<u8>)> = sqlx::query_as(
        "select t.id, t.project_id, t.acting_as, k.hash from threads.tokens k \
         join threads.threads t on t.id = k.thread_id \
         where k.hash = $1 and k.expires_at > now() and t.archived_at is null and t.access_revoked_at is null \
         and not exists (select from auth.users u where u.id = t.acting_as and u.revoked_before > k.issued_at) \
         and not exists (select from auth.projects p where p.id = t.project_id and p.revoked_before > k.issued_at)",
    )
    .bind(hash(token))
    .fetch_optional(&mut *conn)
    .await?;
    let Some((thread, project, acting_as, token_hash)) = row else {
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
        token_hash,
    }))
}

/// Whether the exact thread token that opened an established connection is
/// still live. Revocation deletes its row, and expiry fails the time check.
pub async fn token_is_live(db: &Db, thread: Uuid, token_hash: &[u8]) -> Result<bool, sqlx::Error> {
    let mut conn = db.read().await?;
    sqlx::query_scalar(
        "select exists (select from threads.tokens k join threads.threads t on t.id = k.thread_id \
         where k.thread_id = $1 and k.hash = $2 and k.expires_at > now() \
         and not exists (select from auth.users u where u.id = t.acting_as and u.revoked_before > k.issued_at) \
         and not exists (select from auth.projects p where p.id = t.project_id and p.revoked_before > k.issued_at))",
    )
    .bind(thread)
    .bind(token_hash)
    .fetch_one(&mut *conn)
    .await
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

/// Make `child` a sub-agent of `parent`, started by its tool call `call`
/// (§14.16). False when that call already started one.
pub async fn link_subagent(
    db: &Db,
    child: Uuid,
    parent: Uuid,
    call: &str,
) -> Result<bool, sqlx::Error> {
    let mut conn = db.write().await?;
    let linked = sqlx::query(
        "update threads.threads set spawned_by = $2, spawned_call = $3 where id = $1 \
           and not exists (select from threads.threads where spawned_by = $2 and spawned_call = $3)",
    )
    .bind(child)
    .bind(parent)
    .bind(call)
    .execute(&mut *conn)
    .await?;
    Ok(linked.rows_affected() > 0)
}

/// The sub-agent `parent`'s tool call `call` started, if one did.
pub async fn subagent_by_call(
    db: &Db,
    parent: Uuid,
    call: &str,
) -> Result<Option<Uuid>, sqlx::Error> {
    let mut conn = db.read().await?;
    sqlx::query_scalar("select id from threads.threads where spawned_by = $1 and spawned_call = $2")
        .bind(parent)
        .bind(call)
        .fetch_optional(&mut *conn)
        .await
}

/// `parent`'s sub-agents, oldest first.
pub async fn subagents(db: &Db, parent: Uuid) -> Result<Vec<Thread>, sqlx::Error> {
    let mut conn = db.read().await?;
    sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "{SELECT} where t.spawned_by = $1 order by t.created_at, t.id"
    )))
    .bind(parent)
    .fetch_all(&mut *conn)
    .await
}

/// How many sub-agents up `thread` is: 0 for one a person started.
pub async fn subagent_depth(db: &Db, thread: Uuid) -> Result<i64, sqlx::Error> {
    let mut conn = db.read().await?;
    sqlx::query_scalar(
        "with recursive up(id, parent, depth) as ( \
             select id, spawned_by, 0 from threads.threads where id = $1 \
             union all \
             select t.id, t.spawned_by, up.depth + 1 from threads.threads t join up on t.id = up.parent \
              where up.depth < 32) \
         select max(depth)::bigint from up",
    )
    .bind(thread)
    .fetch_one(&mut *conn)
    .await
    .map(|d: Option<i64>| d.unwrap_or(0))
}

/// Record that `lender` lent `machine` to its sub-agent `thread`.
pub async fn lend_machine(
    db: &Db,
    thread: Uuid,
    machine: Uuid,
    lender: Uuid,
) -> Result<(), sqlx::Error> {
    let mut conn = db.write().await?;
    sqlx::query(
        "insert into threads.lent_machines (thread_id, machine_id, lender) values ($1, $2, $3) \
         on conflict (thread_id, machine_id) do update set lender = excluded.lender, returned_at = null, lent_at = now()",
    )
    .bind(thread)
    .bind(machine)
    .bind(lender)
    .execute(&mut *conn)
    .await?;
    Ok(())
}

/// The machines `thread` was lent and hasn't given back: `(machine, lender)`.
pub async fn lent_to(db: &Db, thread: Uuid) -> Result<Vec<(Uuid, Uuid)>, sqlx::Error> {
    let mut conn = db.read().await?;
    sqlx::query_as(
        "select machine_id, lender from threads.lent_machines where thread_id = $1 and returned_at is null \
         order by lent_at",
    )
    .bind(thread)
    .fetch_all(&mut *conn)
    .await
}

/// `machine`, lent to `thread`, is back with its lender.
pub async fn lent_returned(db: &Db, thread: Uuid, machine: Uuid) -> Result<(), sqlx::Error> {
    let mut conn = db.write().await?;
    sqlx::query("update threads.lent_machines set returned_at = now() where thread_id = $1 and machine_id = $2")
        .bind(thread)
        .bind(machine)
        .execute(&mut *conn)
        .await?;
    Ok(())
}

/// A person's action waiting to reach its thread's log (§14.5).
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct PendingActivity {
    pub id: Uuid,
    pub thread_id: Uuid,
    pub machine_id: Uuid,
    pub body: serde_json::Value,
    pub snapshot_id: Option<String>,
    pub attempts: i32,
    pub created_at: OffsetDateTime,
}

/// Queue a person's action for its thread's log; `id` is the sidecar's
/// request ID. Whether the thread already had actions waiting: then this one
/// waits behind them, due now, to reach the log in order; otherwise it's
/// held for a minute, for the caller to deliver it at once.
pub async fn queue_activity(
    db: &Db,
    id: Uuid,
    thread: Uuid,
    machine: Uuid,
    body: &serde_json::Value,
    snapshot: Option<&str>,
) -> Result<bool, sqlx::Error> {
    let mut conn = db.write().await?;
    let (behind,): (bool,) = sqlx::query_as(
        "with behind as (select exists (select from threads.activity_outbox where thread_id = $2) as b), \
              queued as (insert into threads.activity_outbox (id, thread_id, machine_id, body, snapshot_id, next_at) \
                         select $1, $2, $3, $4, $5, case when b then now() else now() + interval '1 minute' end \
                           from behind) \
         select b from behind",
    )
    .bind(id)
    .bind(thread)
    .bind(machine)
    .bind(body)
    .bind(snapshot)
    .fetch_one(&mut *conn)
    .await?;
    Ok(behind)
}

/// Take actions due for another try, oldest first, at most `limit`: each is
/// held for a minute, so another `apid` leaves it while this one tries. One
/// waits while an older action of its thread does (in flight, or backing
/// off), so a thread's actions reach its log in order.
pub async fn due_activity(db: &Db, limit: i64) -> Result<Vec<PendingActivity>, sqlx::Error> {
    let mut conn = db.write().await?;
    sqlx::query_as(
        "update threads.activity_outbox o set next_at = now() + interval '1 minute' \
           from (select id from threads.activity_outbox d where next_at <= now() \
                    and not exists (select from threads.activity_outbox e \
                                     where e.thread_id = d.thread_id and e.next_at > now() \
                                       and (e.created_at, e.id) < (d.created_at, d.id)) \
                  order by created_at, id for update skip locked limit $1) due \
          where o.id = due.id \
         returning o.id, o.thread_id, o.machine_id, o.body, o.snapshot_id, o.attempts, o.created_at",
    )
    .bind(limit)
    .fetch_all(&mut *conn)
    .await
    .map(|mut rows: Vec<PendingActivity>| {
        rows.sort_by_key(|r| (r.created_at, r.id));
        rows
    })
}

/// Let another try take it now: it waited behind one that failed.
pub async fn activity_release(db: &Db, id: Uuid) -> Result<(), sqlx::Error> {
    let mut conn = db.write().await?;
    sqlx::query("update threads.activity_outbox set next_at = now() where id = $1")
        .bind(id)
        .execute(&mut *conn)
        .await?;
    Ok(())
}

/// It's in the log, or it never will be.
pub async fn activity_done(db: &Db, id: Uuid) -> Result<(), sqlx::Error> {
    let mut conn = db.write().await?;
    sqlx::query("delete from threads.activity_outbox where id = $1")
        .bind(id)
        .execute(&mut *conn)
        .await?;
    Ok(())
}

/// A try failed: try again after a backoff (2, 4, … seconds, at most five
/// minutes), unless it has waited a day. Whether it will be tried again.
pub async fn activity_failed(db: &Db, id: Uuid, error: &str) -> Result<bool, sqlx::Error> {
    let mut conn = db.write().await?;
    let kept = sqlx::query(
        "update threads.activity_outbox set attempts = attempts + 1, last_error = $2, \
                next_at = now() + least(power(2, attempts + 1), 300) * interval '1 second' \
          where id = $1 and created_at > now() - interval '1 day'",
    )
    .bind(id)
    .bind(error)
    .execute(&mut *conn)
    .await?
    .rows_affected()
        > 0;
    if !kept {
        sqlx::query("delete from threads.activity_outbox where id = $1")
            .bind(id)
            .execute(&mut *conn)
            .await?;
    }
    Ok(kept)
}

/// Link a person's change to a thread's machine (§14.5) at `at`, its place
/// in the thread's log (an activity entry, or the submission that will place
/// it), if `snapshot` is still the machine's head and no committing command
/// is running in it. A head that moved on means a tool call checkpointed
/// after the change, and its own link covers it; a command running began
/// before `at`, so its link would order before this one while its checkpoint
/// holds the change and what it did after. Whether it linked; idempotent.
pub async fn link_activity(
    db: &Db,
    thread: Uuid,
    conversation: i64,
    at: i64,
    machine: Uuid,
    snapshot: &str,
) -> Result<bool, sqlx::Error> {
    let mut conn = db.write().await?;
    let done = sqlx::query(
        "insert into threads.checkpoint_links (thread_id, entry_id, machine_id, conversation_id, snapshot_id) \
         select $1, $2, m.id, $4, b.head from machines.machines m join dwfs.branches b on b.id = m.branch_id \
          where m.id = $3 and b.head = $5 \
            and not exists (select from machines.bash_runs r \
                             where r.machine_id = m.id and r.status = 'running' and r.commit) \
         on conflict do nothing",
    )
    .bind(thread)
    .bind(at)
    .bind(machine)
    .bind(conversation)
    .bind(snapshot)
    .execute(&mut *conn)
    .await?;
    Ok(done.rows_affected() > 0)
}

/// The `(conversation, entry)` of an `X-Anastro-Thread-Entry` value,
/// `<conversation>/<task>`, as a checkpoint link names it.
pub fn parse_entry(s: &str) -> Option<(i64, i64)> {
    let (c, e) = s.split_once('/')?;
    Some((c.parse().ok()?, e.parse().ok()?))
}

/// DWFS retention roots from checkpoint links (§13.11): the snapshot of every
/// link whose tool call, or person's activity (its entry or submission), is
/// still in its thread's Pi log, or whose thread the sidecar hasn't placed
/// in a session yet. A deleted thread takes its links with it. For
/// `dwfs_control::gc::GcOptions::extra_roots`: `$1` is the org.
pub const LINK_ROOTS: &str = "select l.snapshot_id from threads.checkpoint_links l \
      join dwfs.snapshots s on s.id = l.snapshot_id \
     where s.org_id = $1 \
       and (not exists (select from pi.threads p where p.thread_id = l.thread_id) \
            or exists (select from pi.threads p join pi.tasks t \
                         on t.session_id = p.session_id and t.id = l.entry_id \
                        where p.thread_id = l.thread_id) \
            or exists (select from pi.threads p join pi.entries e \
                         on e.session_id = p.session_id and e.id = l.entry_id \
                        where p.thread_id = l.thread_id) \
            or exists (select from pi.threads p join pi.submissions u \
                         on u.session_id = p.session_id and u.id = l.entry_id \
                        where p.thread_id = l.thread_id))";

/// Record a successful deletion at its tool call or activity entry. Keep the
/// checkpoint links: rolling back to before this entry can still restore them.
pub async fn link_machine_deletion(
    conn: &mut PgConnection,
    thread: Uuid,
    conversation: i64,
    entry: i64,
    machine: Uuid,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "insert into threads.machine_deletions (thread_id, conversation_id, entry_id, machine_id) \
         values ($1, $2, $3, $4) on conflict do nothing",
    )
    .bind(thread)
    .bind(conversation)
    .bind(entry)
    .bind(machine)
    .execute(conn)
    .await?;
    Ok(())
}

/// A machine's files as of an entry: its latest checkpoint link at or before it.
#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct MachineAt {
    pub machine_id: Uuid,
    pub snapshot_id: String,
    pub entry_id: i64,
}

/// What each of `thread`'s machines looked like at `entry` of
/// `conversation` (§14.7): the latest of the thread's links at or before it
/// along the conversation's fork chain in `session`, excluding machines
/// already deleted on that chain at the entry. A thread forked from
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
           and not exists (select from threads.machine_deletions d \
                           join unnest($2::bigint[], $3::bigint[]) as s (conversation_id, upper) \
                             on d.conversation_id = s.conversation_id and d.entry_id <= s.upper \
                           where d.thread_id = l.thread_id and d.machine_id = l.machine_id) \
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

/// How a project "always allow" rule matches a tool call (§15.3).
pub enum AllowRuleMatch {
    /// Match the stored subject byte for byte.
    Exact,
    /// Match every call to an MCP tool.
    Tool,
}

impl AllowRuleMatch {
    fn as_str(&self) -> &'static str {
        match self {
            Self::Exact => "exact",
            Self::Tool => "tool",
        }
    }
}

/// Add a remembered rule with an explicit matching policy.
pub async fn add_allow_rule(
    db: &Db,
    project: Uuid,
    tool: &str,
    pattern: &str,
    match_kind: AllowRuleMatch,
    by: Uuid,
) -> Result<(), sqlx::Error> {
    let mut conn = db.write().await?;
    let mut tx = conn.begin().await?;
    let added = sqlx::query(
        "insert into threads.allow_rules (project_id, tool, pattern, kind, created_by) values ($1, $2, $3, $4, $5) \
         on conflict do nothing",
    )
    .bind(project)
    .bind(tool)
    .bind(pattern)
    .bind(match_kind.as_str())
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
            serde_json::json!({ "tool": tool, "pattern": pattern, "kind": match_kind.as_str(), "by": by }),
        )
        .await?;
    }
    tx.commit().await
}

/// A person's own state of a thread (§14.13): their row of
/// `threads.thread_user_state`, or [`UserState::none`] without one.
#[derive(Debug, Clone, Default, PartialEq, Eq, sqlx::FromRow)]
pub struct UserState {
    pub thread_id: Uuid,
    pub pinned_at: Option<OffsetDateTime>,
    pub pin_order: Option<i64>,
    pub active_order: Option<i64>,
    pub settled_at: Option<OffsetDateTime>,
    pub unsettled_at: Option<OffsetDateTime>,
    pub snoozed_until: Option<OffsetDateTime>,
    pub auto_settle: bool,
    pub last_seen_entry: Option<i64>,
}

impl UserState {
    pub fn none(thread: Uuid) -> Self {
        Self {
            thread_id: thread,
            auto_settle: true,
            ..Default::default()
        }
    }
}

const USER_STATE: &str = "thread_id, pinned_at, pin_order, active_order, settled_at, unsettled_at, snoozed_until, auto_settle, last_seen_entry";

/// `user`'s state of those of `threads` that have one.
pub async fn user_states(
    db: &Db,
    user: Uuid,
    threads: &[Uuid],
) -> Result<Vec<UserState>, sqlx::Error> {
    let mut conn = db.read().await?;
    sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "select {USER_STATE} from threads.thread_user_state where user_id = $1 and thread_id = any($2)"
    )))
    .bind(user)
    .bind(threads)
    .fetch_all(&mut *conn)
    .await
}

/// A change to a person's state of a thread; what's `None` stays as it is.
#[derive(Debug, Clone, Default)]
pub struct StateChange {
    /// Pin it (after their other pins, unless `pin_order` says where), or unpin it.
    pub pinned: Option<bool>,
    pub pin_order: Option<i64>,
    /// Where among their active threads, lowest first.
    pub active_order: Option<i64>,
    /// Settle it, which wakes it; or un-settle it, which keeps it from
    /// settling by itself until its next activity.
    pub settled: Option<bool>,
    /// Snooze it until then, which un-settles it; `Some(None)` wakes it.
    pub snoozed_until: Option<Option<OffsetDateTime>>,
    pub auto_settle: Option<bool>,
    /// Seen up to its newest entry, which ends a passed snooze's "woke"; or
    /// unread again.
    pub seen: Option<bool>,
}

/// Change `user`'s state of `thread`, and return it.
pub async fn set_user_state(
    db: &Db,
    user: Uuid,
    thread: Uuid,
    change: &StateChange,
) -> Result<UserState, sqlx::Error> {
    let mut conn = db.write().await?;
    let mut tx = conn.begin().await?;
    sqlx::query(
        "insert into threads.thread_user_state (user_id, thread_id) values ($1, $2) on conflict do nothing",
    )
    .bind(user)
    .bind(thread)
    .execute(&mut *tx)
    .await?;
    let state = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "update threads.thread_user_state s set \
           pinned_at = case when $3::boolean is null then s.pinned_at when $3 then coalesce(s.pinned_at, now()) end, \
           pin_order = case \
             when $3 = false then null \
             when $4::bigint is not null then $4 \
             when $3 and s.pinned_at is null then (select coalesce(max(o.pin_order), 0) + 1 \
               from threads.thread_user_state o where o.user_id = $1 and o.pinned_at is not null) \
             else s.pin_order end, \
           active_order = coalesce($10::bigint, s.active_order), \
           settled_at = case when $5::boolean then now() when not $5 or $6::timestamptz is not null then null \
             else s.settled_at end, \
           unsettled_at = case when $5 then null when not $5 then now() else s.unsettled_at end, \
           snoozed_until = case \
             when $5 then null \
             when $7::boolean then $6 \
             when $9::boolean and s.snoozed_until <= now() then null \
             else s.snoozed_until end, \
           auto_settle = coalesce($8::boolean, s.auto_settle), \
           last_seen_entry = case \
             when $9 is null then s.last_seen_entry \
             else coalesce((select max(e.id) from pi.threads p join pi.entries e \
                 on e.session_id = p.session_id and e.conversation_id = p.conversation_id \
               where p.thread_id = s.thread_id), 0) - case when $9 then 0 else 1 end end \
         where s.user_id = $1 and s.thread_id = $2 \
         returning {USER_STATE}"
    )))
    .bind(user)
    .bind(thread)
    .bind(change.pinned)
    .bind(change.pin_order)
    .bind(change.settled)
    .bind(change.snoozed_until.flatten())
    .bind(change.snoozed_until.is_some())
    .bind(change.auto_settle)
    .bind(change.seen)
    .bind(change.active_order)
    .fetch_one(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(state)
}

/// Where a search found its words in a thread: the title, or an entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Found {
    pub thread: Uuid,
    /// The entry's ID and record; none for the title.
    pub entry: Option<(i64, String)>,
}

/// The most entries a search reads.
pub const SEARCH_ENTRIES: i64 = 400;

/// `q` as an `ilike` pattern (escaped with `\`) for text that contains it.
fn contains(q: &str) -> String {
    let q = q
        .replace('\\', "\\\\")
        .replace('%', "\\%")
        .replace('_', "\\_");
    format!("%{q}%")
}

/// Search a project's threads that aren't archived (§15.5): their titles,
/// newest thread first, then the messages on their current branches, newest
/// first. Entries are matched on their stored records, at most
/// [`SEARCH_ENTRIES`] of them; the caller finds the words in their text.
pub async fn search(db: &Db, project: Uuid, q: &str) -> Result<Vec<Found>, sqlx::Error> {
    let mut conn = db.read().await?;
    let pattern = contains(q);
    let titles: Vec<(Uuid,)> = sqlx::query_as(
        "select id from threads.threads where project_id = $1 and archived_at is null and side_of is null \
         and title ilike $2 escape '\\' order by created_at desc limit 100",
    )
    .bind(project)
    .bind(&pattern)
    .fetch_all(&mut *conn)
    .await?;
    // Each thread's branch, back along the conversations it was forked or
    // rolled back from, as the sidecar reads its log.
    let entries: Vec<(Uuid, i64, String)> = sqlx::query_as(
        "with recursive chain (thread_id, session_id, conversation_id, upper, depth) as ( \
           select p.thread_id, p.session_id, p.conversation_id, null::bigint, 0 \
           from threads.threads t join pi.threads p on p.thread_id = t.id \
           where t.project_id = $1 and t.archived_at is null and t.side_of is null \
           union all \
           select c.thread_id, c.session_id, (r.record::jsonb #>> '{parent,conversationId}')::bigint, \
                  least(c.upper, (r.record::jsonb #>> '{parent,at}')::bigint), c.depth + 1 \
           from chain c join pi.conversations r on r.session_id = c.session_id and r.id = c.conversation_id \
           where r.record::jsonb #> '{parent,conversationId}' is not null and c.depth < 64 \
         ) \
         select c.thread_id, e.id, e.record from chain c \
         join pi.entries e on e.session_id = c.session_id and e.conversation_id = c.conversation_id \
           and (c.upper is null or e.id <= c.upper) \
         where e.record ilike $2 escape '\\' \
           and e.record::jsonb ->> 'kind' in ('pi.user', 'pi.assistant') \
         order by e.id desc limit $3",
    )
    .bind(project)
    .bind(&pattern)
    .bind(SEARCH_ENTRIES)
    .fetch_all(&mut *conn)
    .await?;
    Ok(titles
        .into_iter()
        .map(|(thread,)| Found {
            thread,
            entry: None,
        })
        .chain(entries.into_iter().map(|(thread, id, record)| Found {
            thread,
            entry: Some((id, record)),
        }))
        .collect())
}

/// The records of the first `limit` messages on a thread's current branch,
/// yours and the agent's, oldest first, back through the conversations it
/// was forked or rolled back from as [`search`] reads them.
pub async fn first_messages(db: &Db, thread: Uuid, limit: i64) -> Result<Vec<String>, sqlx::Error> {
    let mut conn = db.read().await?;
    sqlx::query_scalar(
        "with recursive chain (session_id, conversation_id, upper, depth) as ( \
           select session_id, conversation_id, null::bigint, 0 from pi.threads where thread_id = $1 \
           union all \
           select c.session_id, (r.record::jsonb #>> '{parent,conversationId}')::bigint, \
                  least(c.upper, (r.record::jsonb #>> '{parent,at}')::bigint), c.depth + 1 \
           from chain c join pi.conversations r on r.session_id = c.session_id and r.id = c.conversation_id \
           where r.record::jsonb #> '{parent,conversationId}' is not null and c.depth < 64 \
         ) \
         select e.record from chain c \
         join pi.entries e on e.session_id = c.session_id and e.conversation_id = c.conversation_id \
           and (c.upper is null or e.id <= c.upper) \
         where e.record::jsonb ->> 'kind' in ('pi.user', 'pi.assistant') \
         order by e.id limit $2",
    )
    .bind(thread)
    .bind(limit)
    .fetch_all(&mut *conn)
    .await
}
