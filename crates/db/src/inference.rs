//! Inference accounts, their sealed credentials, gateway tokens and usage
//! (`inference` schema, §17). Credentials arrive here already sealed: this
//! crate never sees a key or a plaintext credential.

use serde::Serialize;
use sqlx::PgConnection;
use time::OffsetDateTime;
use uuid::Uuid;

use crate::{Db, emit_event};

#[derive(Debug, Clone, sqlx::FromRow, Serialize)]
pub struct Account {
    pub id: Uuid,
    pub org_id: Uuid,
    pub kind: String,
    pub label: String,
    pub status: String,
    pub status_detail: Option<String>,
    pub limited_until: Option<OffsetDateTime>,
    pub base_url: Option<String>,
    pub plan: Option<String>,
    pub provider_account: Option<String>,
    pub email: Option<String>,
    pub limits: serde_json::Value,
    pub credential_version: i64,
    pub is_default: bool,
    pub daily_token_budget: Option<i64>,
    pub linked_by: Option<Uuid>,
    pub linked_at: OffsetDateTime,
    pub last_refresh: Option<OffsetDateTime>,
    /// What the provider's usage endpoint last said (§17.3).
    pub usage: Option<serde_json::Value>,
}

macro_rules! account {
    () => {
        "id, org_id, kind, label, status, status_detail, limited_until, base_url, plan, \
     provider_account, email, limits, credential_version, is_default, daily_token_budget, linked_by, \
     linked_at, last_refresh, usage"
    };
}

/// A sealed credential (`anastro_inference::Sealed`, as bytes).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SealedRow {
    pub version: i64,
    pub wrapped_dek: Vec<u8>,
    pub ciphertext: Vec<u8>,
}

/// The caller's role in an org, or None when they aren't a member.
pub async fn org_role(db: &Db, org: Uuid, user: Uuid) -> Result<Option<String>, sqlx::Error> {
    let mut conn = db.read().await?;
    sqlx::query_scalar("select role from auth.org_members where org_id = $1 and user_id = $2")
        .bind(org)
        .bind(user)
        .fetch_optional(&mut *conn)
        .await
}

/// The org `user` means: `org` by ID or name, else their personal org, else
/// their only org. Returns the org and the user's role in it.
pub async fn resolve_org(
    db: &Db,
    user: Uuid,
    org: Option<&str>,
) -> Result<Option<(Uuid, String)>, sqlx::Error> {
    let mut conn = db.read().await?;
    let rows: Vec<(Uuid, String, Option<Uuid>)> = sqlx::query_as(
        "select o.id, m.role, o.personal_of from auth.orgs o \
         join auth.org_members m on m.org_id = o.id and m.user_id = $1 \
         where $2::text is null or o.id::text = $2 or o.name = $2 order by o.created_at",
    )
    .bind(user)
    .bind(org)
    .fetch_all(&mut *conn)
    .await?;
    if org.is_some() || rows.len() == 1 {
        return Ok(rows.into_iter().next().map(|(id, role, _)| (id, role)));
    }
    Ok(rows
        .into_iter()
        .find(|(_, _, personal)| *personal == Some(user))
        .map(|(id, role, _)| (id, role)))
}

/// The orgs `user` belongs to.
pub async fn user_orgs(db: &Db, user: Uuid) -> Result<Vec<Uuid>, sqlx::Error> {
    let mut conn = db.read().await?;
    sqlx::query_scalar("select org_id from auth.org_members where user_id = $1")
        .bind(user)
        .fetch_all(&mut *conn)
        .await
}

pub async fn list_accounts(db: &Db, orgs: &[Uuid]) -> Result<Vec<Account>, sqlx::Error> {
    let mut conn = db.read().await?;
    sqlx::query_as(concat!(
        "select ",
        account!(),
        " from inference.accounts where org_id = any($1) and removed_at is null \
         order by org_id, linked_at"
    ))
    .bind(orgs)
    .fetch_all(&mut *conn)
    .await
}

pub async fn get_account(db: &Db, id: Uuid) -> Result<Option<Account>, sqlx::Error> {
    let mut conn = db.read().await?;
    sqlx::query_as(concat!(
        "select ",
        account!(),
        " from inference.accounts where id = $1 and removed_at is null"
    ))
    .bind(id)
    .fetch_optional(&mut *conn)
    .await
}

#[derive(Debug, Clone, Default)]
pub struct NewAccount {
    pub org: Uuid,
    pub kind: String,
    pub label: String,
    pub base_url: Option<String>,
    pub plan: Option<String>,
    pub provider_account: Option<String>,
    pub email: Option<String>,
    pub daily_token_budget: Option<i64>,
    pub linked_by: Option<Uuid>,
}

/// Link an account with its first credential, sealed by `seal` for version
/// 1. The org's first account becomes its default.
pub async fn create_account(
    db: &Db,
    new: NewAccount,
    seal: impl FnOnce(Uuid, i64) -> SealedRow,
) -> Result<Account, sqlx::Error> {
    let id = Uuid::now_v7();
    let sealed = seal(id, 1);
    let mut conn = db.write().await?;
    let mut tx = conn.begin().await?;
    let account: Account = sqlx::query_as(concat!(
        "insert into inference.accounts (id, org_id, kind, label, base_url, plan, provider_account, \
         email, daily_token_budget, linked_by, last_refresh, is_default) \
         values ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, now(), not exists ( \
           select from inference.accounts where org_id = $2 and is_default and removed_at is null)) \
         returning ", account!(), ""
    ))
    .bind(id)
    .bind(new.org)
    .bind(&new.kind)
    .bind(&new.label)
    .bind(&new.base_url)
    .bind(&new.plan)
    .bind(&new.provider_account)
    .bind(&new.email)
    .bind(new.daily_token_budget)
    .bind(new.linked_by)
    .fetch_one(&mut *tx)
    .await?;
    store_credentials(&mut tx, id, &sealed).await?;
    emit_event(
        &mut *tx,
        "inference.account.linked",
        &format!("org:{}", new.org),
        serde_json::json!({ "account": id, "kind": new.kind, "label": new.label, "by": new.linked_by }),
    )
    .await?;
    tx.commit().await?;
    Ok(account)
}

/// What a new credential tells us about the account.
#[derive(Debug, Clone, Default)]
pub struct Profile {
    pub plan: Option<String>,
    pub provider_account: Option<String>,
    pub email: Option<String>,
}

/// Replace an account's credentials (re-authentication): bumps the version,
/// seals for it, and makes the account active again.
pub async fn reauth_account(
    db: &Db,
    id: Uuid,
    profile: Profile,
    by: Option<Uuid>,
    seal: impl FnOnce(i64) -> SealedRow,
) -> Result<Option<Account>, sqlx::Error> {
    let mut conn = db.write().await?;
    let mut tx = conn.begin().await?;
    lock_account(&mut tx, id).await?;
    let account: Option<Account> = sqlx::query_as(concat!(
        "update inference.accounts set credential_version = credential_version + 1, \
         status = 'active', status_detail = null, limited_until = null, last_refresh = now(), \
         usage = null, usage_probed_at = null, pending_reset = null, \
         plan = coalesce($2, plan), provider_account = coalesce($3, provider_account), \
         email = coalesce($4, email) \
         where id = $1 and removed_at is null returning ",
        account!(),
        ""
    ))
    .bind(id)
    .bind(&profile.plan)
    .bind(&profile.provider_account)
    .bind(&profile.email)
    .fetch_optional(&mut *tx)
    .await?;
    let Some(account) = account else {
        return Ok(None);
    };
    store_credentials(&mut tx, id, &seal(account.credential_version)).await?;
    emit_event(
        &mut *tx,
        "inference.account.reauthenticated",
        &format!("org:{}", account.org_id),
        serde_json::json!({ "account": id, "by": by }),
    )
    .await?;
    tx.commit().await?;
    Ok(Some(account))
}

/// Serialize refreshes of one account across nodes (§17.3), for the rest of
/// the transaction.
pub async fn lock_account(conn: &mut PgConnection, id: Uuid) -> Result<(), sqlx::Error> {
    sqlx::query(
        "select pg_advisory_xact_lock(hashtextextended('inference.account:' || $1::text, 0))",
    )
    .bind(id)
    .execute(conn)
    .await
    .map(drop)
}

pub async fn credentials(db: &Db, id: Uuid) -> Result<Option<SealedRow>, sqlx::Error> {
    let mut conn = db.read().await?;
    credentials_in(&mut conn, id).await
}

pub async fn credentials_in(
    conn: &mut PgConnection,
    id: Uuid,
) -> Result<Option<SealedRow>, sqlx::Error> {
    let row: Option<(i64, Vec<u8>, Vec<u8>)> = sqlx::query_as(
        "select version, wrapped_dek, ciphertext from inference.credentials where account_id = $1",
    )
    .bind(id)
    .fetch_optional(conn)
    .await?;
    Ok(row.map(|(version, wrapped_dek, ciphertext)| SealedRow {
        version,
        wrapped_dek,
        ciphertext,
    }))
}

async fn store_credentials(
    conn: &mut PgConnection,
    id: Uuid,
    sealed: &SealedRow,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "insert into inference.credentials (account_id, version, wrapped_dek, ciphertext) \
         values ($1, $2, $3, $4) on conflict (account_id) do update set version = excluded.version, \
         wrapped_dek = excluded.wrapped_dek, ciphertext = excluded.ciphertext, updated_at = now()",
    )
    .bind(id)
    .bind(sealed.version)
    .bind(&sealed.wrapped_dek)
    .bind(&sealed.ciphertext)
    .execute(conn)
    .await
    .map(drop)
}

/// Save refreshed credentials, under the lock taken by [`lock_account`]: the
/// new version and the credential in one transaction (§17.3).
pub async fn save_refreshed(
    conn: &mut PgConnection,
    id: Uuid,
    profile: &Profile,
    seal: impl FnOnce(i64) -> SealedRow,
) -> Result<i64, sqlx::Error> {
    let version: i64 = sqlx::query_scalar(
        "update inference.accounts set credential_version = credential_version + 1, \
         last_refresh = now(), plan = coalesce($2, plan), \
         provider_account = coalesce($3, provider_account), email = coalesce($4, email) \
         where id = $1 returning credential_version",
    )
    .bind(id)
    .bind(&profile.plan)
    .bind(&profile.provider_account)
    .bind(&profile.email)
    .fetch_one(&mut *conn)
    .await?;
    store_credentials(conn, id, &seal(version)).await?;
    Ok(version)
}

/// Remove an account: its credentials are deleted; the row stays, `revoked`,
/// for the usage that names it.
pub async fn remove_account(db: &Db, id: Uuid, by: Option<Uuid>) -> Result<bool, sqlx::Error> {
    let mut conn = db.write().await?;
    let mut tx = conn.begin().await?;
    let org: Option<Uuid> = sqlx::query_scalar(
        "update inference.accounts set removed_at = now(), status = 'revoked', is_default = false \
         where id = $1 and removed_at is null returning org_id",
    )
    .bind(id)
    .fetch_optional(&mut *tx)
    .await?;
    let Some(org) = org else {
        return Ok(false);
    };
    sqlx::query("delete from inference.credentials where account_id = $1")
        .bind(id)
        .execute(&mut *tx)
        .await?;
    emit_event(
        &mut *tx,
        "inference.account.removed",
        &format!("org:{org}"),
        serde_json::json!({ "account": id, "by": by }),
    )
    .await?;
    tx.commit().await?;
    Ok(true)
}

/// Make an account its org's default for new threads.
pub async fn set_default(db: &Db, id: Uuid) -> Result<Option<Account>, sqlx::Error> {
    let mut conn = db.write().await?;
    let mut tx = conn.begin().await?;
    sqlx::query(
        "update inference.accounts set is_default = false where is_default and org_id = \
         (select org_id from inference.accounts where id = $1 and removed_at is null)",
    )
    .bind(id)
    .execute(&mut *tx)
    .await?;
    let account = sqlx::query_as(concat!(
        "update inference.accounts set is_default = true where id = $1 and removed_at is null \
         returning ",
        account!(),
        ""
    ))
    .bind(id)
    .fetch_optional(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(account)
}

/// Change an account's label, or its daily token budget (`Some(None)` clears it).
pub async fn update_account(
    db: &Db,
    id: Uuid,
    label: Option<&str>,
    budget: Option<Option<i64>>,
) -> Result<Option<Account>, sqlx::Error> {
    let mut conn = db.write().await?;
    sqlx::query_as(concat!(
        "update inference.accounts set label = coalesce($2, label), \
         daily_token_budget = case when $3 then $4 else daily_token_budget end \
         where id = $1 and removed_at is null returning ",
        account!(),
        ""
    ))
    .bind(id)
    .bind(label)
    .bind(budget.is_some())
    .bind(budget.flatten())
    .fetch_optional(&mut *conn)
    .await
}

/// Mark an account `needs_reauth`, `limited` (until a time) or `not_eligible`,
/// or `active` again, and tell its org (§17.3).
pub async fn set_status(
    conn: &mut PgConnection,
    id: Uuid,
    status: &str,
    detail: Option<&str>,
    until: Option<OffsetDateTime>,
) -> Result<(), sqlx::Error> {
    let org: Option<Uuid> = sqlx::query_scalar(
        "update inference.accounts set status = $2, status_detail = $3, limited_until = $4 \
         where id = $1 and removed_at is null and \
         (status, status_detail, limited_until) is distinct from ($2, $3, $4) returning org_id",
    )
    .bind(id)
    .bind(status)
    .bind(detail)
    .bind(until)
    .fetch_optional(&mut *conn)
    .await?;
    if let Some(org) = org {
        emit_event(
            conn,
            &format!("inference.account.{status}"),
            &format!("org:{org}"),
            serde_json::json!({ "account": id, "detail": detail, "until": until }),
        )
        .await?;
    }
    Ok(())
}

pub async fn mark(
    db: &Db,
    id: Uuid,
    status: &str,
    detail: Option<&str>,
    until: Option<OffsetDateTime>,
) -> Result<(), sqlx::Error> {
    let mut conn = db.write().await?;
    let mut tx = conn.begin().await?;
    set_status(&mut tx, id, status, detail, until).await?;
    tx.commit().await
}

/// The usage windows a provider last reported (§17.3).
pub async fn record_limits(
    db: &Db,
    id: Uuid,
    limits: serde_json::Value,
) -> Result<(), sqlx::Error> {
    let mut conn = db.write().await?;
    sqlx::query("update inference.accounts set limits = $2 where id = $1")
        .bind(id)
        .bind(limits)
        .execute(&mut *conn)
        .await
        .map(drop)
}

/// Merge what Claude Code's rate-limit events said into `limits.claude`,
/// window by window.
pub async fn merge_claude_limits(
    db: &Db,
    id: Uuid,
    claude: serde_json::Value,
    observed_at: &str,
) -> Result<(), sqlx::Error> {
    let mut conn = db.write().await?;
    sqlx::query(
        "update inference.accounts set limits = jsonb_set( \
           limits || jsonb_build_object('observed_at', $3::text), '{claude}', \
           coalesce(limits -> 'claude', '{}'::jsonb) || $2) where id = $1",
    )
    .bind(id)
    .bind(claude)
    .bind(observed_at)
    .execute(&mut *conn)
    .await
    .map(drop)
}

/// Store what a usage probe read (or why it couldn't), and the plan it named.
pub async fn record_probe(
    db: &Db,
    id: Uuid,
    usage: serde_json::Value,
    plan: Option<&str>,
) -> Result<Option<Account>, sqlx::Error> {
    let mut conn = db.write().await?;
    sqlx::query_as(concat!(
        "update inference.accounts set usage = $2, usage_probed_at = now(), plan = coalesce($3, plan) \
         where id = $1 and removed_at is null returning ",
        account!()
    ))
    .bind(id)
    .bind(usage)
    .bind(plan)
    .fetch_optional(&mut *conn)
    .await
}

/// Claim up to `limit` accounts whose usage is due a probe: limited ones
/// after `limited_every`, others after `every`. Claiming stamps
/// `usage_probed_at`, so other nodes skip them.
pub async fn claim_probes(
    db: &Db,
    kinds: &[&str],
    every: time::Duration,
    limited_every: time::Duration,
    limit: i64,
) -> Result<Vec<Account>, sqlx::Error> {
    let mut conn = db.write().await?;
    let secs = |d: time::Duration| d.whole_seconds() as f64;
    sqlx::query_as(concat!(
        "update inference.accounts set usage_probed_at = now() where id in ( \
           select id from inference.accounts where removed_at is null and kind = any($1) \
             and status not in ('needs_reauth', 'not_eligible', 'revoked') \
             and (usage_probed_at is null or usage_probed_at < now() - make_interval(secs => \
               case when status = 'limited' then $3 else $2 end)) \
           order by usage_probed_at nulls first limit $4 for update skip locked) returning ",
        account!()
    ))
    .bind(kinds)
    .bind(secs(every))
    .bind(secs(limited_every))
    .bind(limit)
    .fetch_all(&mut *conn)
    .await
}

/// A limit that ended before its reset time (§17.3): the account is active
/// again, and threads it paused (only those on `model`, when given) are due
/// now, with their snoozes until the old reset. Returns the threads.
pub async fn clear_limit(db: &Db, id: Uuid, model: Option<&str>) -> Result<Vec<Uuid>, sqlx::Error> {
    let mut conn = db.write().await?;
    let mut tx = conn.begin().await?;
    let status: Option<String> =
        sqlx::query_scalar("select status from inference.accounts where id = $1 for update")
            .bind(id)
            .fetch_optional(&mut *tx)
            .await?;
    if status.as_deref() == Some("limited") {
        set_status(&mut tx, id, "active", None, None).await?;
    }
    let threads: Vec<Uuid> = sqlx::query_scalar(
        "with due as (select thread_id, reset_at from threads.limit_recovery \
            where account = $1 and reset_at > now() and ($2::text is null or model = $2) for update), \
         snoozes as (update threads.thread_user_state s set snoozed_until = now() from due \
            where s.thread_id = due.thread_id and s.snoozed_until = due.reset_at) \
         update threads.limit_recovery r set reset_at = now(), retry_after = now() from due \
           where r.thread_id = due.thread_id returning r.thread_id",
    )
    .bind(id)
    .bind(model)
    .fetch_all(&mut *tx)
    .await?;
    for thread in &threads {
        emit_event(
            &mut *tx,
            "thread.limit_recovery",
            &format!("thread:{thread}"),
            serde_json::json!({ "account": id, "cleared": true }),
        )
        .await?;
    }
    tx.commit().await?;
    Ok(threads)
}

/// Serializes reset redemptions on an account, for the transaction.
pub async fn lock_resets(conn: &mut PgConnection, id: Uuid) -> Result<(), sqlx::Error> {
    sqlx::query("select pg_advisory_xact_lock(hashtextextended('inference.reset:' || $1::text, 0))")
        .bind(id)
        .execute(conn)
        .await
        .map(drop)
}

/// The request ID for redeeming `credit`: the pending one when it's for the
/// same credit (a retry), else a new one, kept until the provider answers.
/// Committed at once, so a node that dies mid-redemption leaves it for the
/// retry; callers hold [`lock_resets`] on another connection.
pub async fn reset_request(db: &Db, id: Uuid, credit: &str) -> Result<String, sqlx::Error> {
    let mut conn = db.write().await?;
    let pending: Option<serde_json::Value> =
        sqlx::query_scalar("select pending_reset from inference.accounts where id = $1")
            .bind(id)
            .fetch_optional(&mut *conn)
            .await?
            .flatten();
    if let Some(p) = pending
        && p["credit"] == credit
        && let Some(request) = p["request"].as_str()
    {
        return Ok(request.to_owned());
    }
    let request = Uuid::new_v4().simple().to_string();
    sqlx::query("update inference.accounts set pending_reset = $2 where id = $1")
        .bind(id)
        .bind(serde_json::json!({ "credit": credit, "request": request }))
        .execute(&mut *conn)
        .await?;
    Ok(request)
}

/// The provider answered a redemption: the next one is a new request.
pub async fn settle_reset(db: &Db, id: Uuid) -> Result<(), sqlx::Error> {
    let mut conn = db.write().await?;
    sqlx::query("update inference.accounts set pending_reset = null where id = $1")
        .bind(id)
        .execute(&mut *conn)
        .await
        .map(drop)
}

#[derive(Debug, Clone, sqlx::FromRow, Serialize)]
pub struct Login {
    pub id: Uuid,
    pub org_id: Uuid,
    pub account_id: Option<Uuid>,
    pub kind: String,
    pub label: String,
    pub user_code: String,
    pub status: String,
    pub detail: Option<String>,
    pub started_by: Option<Uuid>,
    pub expires_at: OffsetDateTime,
    /// Where to sign in, when it isn't the kind's fixed page (Antigravity's Google link).
    pub verification_uri: Option<String>,
}

macro_rules! login {
    () => {
        "id, org_id, account_id, kind, label, user_code, status, detail, started_by, expires_at, \
         verification_uri"
    };
}

#[allow(clippy::too_many_arguments)]
pub async fn create_login(
    db: &Db,
    org: Uuid,
    account: Option<Uuid>,
    kind: &str,
    label: &str,
    user_code: &str,
    started_by: Uuid,
    expires_at: OffsetDateTime,
    verification_uri: Option<&str>,
) -> Result<Login, sqlx::Error> {
    let mut conn = db.write().await?;
    sqlx::query_as(concat!(
        "insert into inference.logins (id, org_id, account_id, kind, label, user_code, started_by, \
         expires_at, verification_uri) values ($1, $2, $3, $4, $5, $6, $7, $8, $9) returning ",
        login!(),
        ""
    ))
    .bind(Uuid::now_v7())
    .bind(org)
    .bind(account)
    .bind(kind)
    .bind(label)
    .bind(user_code)
    .bind(started_by)
    .bind(expires_at)
    .bind(verification_uri)
    .fetch_one(&mut *conn)
    .await
}

/// A login, `expired` once past its expiry whatever the polling node last
/// wrote: a node that restarted mid-login leaves it `pending`.
pub async fn get_login(db: &Db, id: Uuid) -> Result<Option<Login>, sqlx::Error> {
    let mut conn = db.read().await?;
    sqlx::query_as(
        "select id, org_id, account_id, kind, label, user_code, \
         case when status = 'pending' and expires_at <= now() then 'expired' else status end as status, \
         detail, started_by, expires_at, verification_uri from inference.logins where id = $1",
    )
    .bind(id)
    .fetch_optional(&mut *conn)
    .await
}

pub async fn finish_login(
    db: &Db,
    id: Uuid,
    status: &str,
    detail: Option<&str>,
    account: Option<Uuid>,
) -> Result<(), sqlx::Error> {
    let mut conn = db.write().await?;
    sqlx::query(
        "update inference.logins set status = $2, detail = $3, account_id = coalesce($4, account_id) \
         where id = $1",
    )
    .bind(id)
    .bind(status)
    .bind(detail)
    .bind(account)
    .execute(&mut *conn)
    .await
    .map(drop)
}

/// Leave the code a user pasted for a pending login, for the node holding it.
pub async fn set_login_code(db: &Db, id: Uuid, code: &str) -> Result<bool, sqlx::Error> {
    let mut conn = db.write().await?;
    let r = sqlx::query(
        "update inference.logins set code = $2 \
         where id = $1 and status = 'pending' and expires_at > now()",
    )
    .bind(id)
    .bind(code)
    .execute(&mut *conn)
    .await?;
    Ok(r.rows_affected() == 1)
}

/// Take a login's pasted code, once: it's cleared as it's read.
pub async fn take_login_code(db: &Db, id: Uuid) -> Result<Option<String>, sqlx::Error> {
    let mut conn = db.write().await?;
    sqlx::query_scalar(
        "with c as (select id, code from inference.logins where id = $1 and code is not null for update) \
         update inference.logins l set code = null from c where l.id = c.id returning c.code",
    )
    .bind(id)
    .fetch_optional(&mut *conn)
    .await
}

#[derive(Debug, Clone, sqlx::FromRow, Serialize)]
pub struct Token {
    pub id: Uuid,
    pub org_id: Uuid,
    pub issued_at: OffsetDateTime,
    pub expires_at: OffsetDateTime,
    pub revoked_at: Option<OffsetDateTime>,
}

pub async fn insert_token(
    db: &Db,
    id: Uuid,
    user: Uuid,
    org: Uuid,
    issued_at: OffsetDateTime,
    expires_at: OffsetDateTime,
) -> Result<(), sqlx::Error> {
    let mut conn = db.write().await?;
    let mut tx = conn.begin().await?;
    sqlx::query(
        "insert into inference.tokens (id, user_id, org_id, issued_at, expires_at) \
         values ($1, $2, $3, $4, $5)",
    )
    .bind(id)
    .bind(user)
    .bind(org)
    .bind(issued_at)
    .bind(expires_at)
    .execute(&mut *tx)
    .await?;
    emit_event(
        &mut *tx,
        "inference.token.created",
        &format!("user:{user}"),
        serde_json::json!({ "token": id, "org": org, "expires_at": expires_at }),
    )
    .await?;
    tx.commit().await
}

/// A user's personal tokens that haven't expired.
pub async fn list_tokens(db: &Db, user: Uuid) -> Result<Vec<Token>, sqlx::Error> {
    let mut conn = db.read().await?;
    sqlx::query_as(
        "select id, org_id, issued_at, expires_at, revoked_at from inference.tokens \
         where user_id = $1 and expires_at > now() order by issued_at",
    )
    .bind(user)
    .fetch_all(&mut *conn)
    .await
}

pub async fn revoke_token(db: &Db, user: Uuid, id: Uuid) -> Result<bool, sqlx::Error> {
    let mut conn = db.write().await?;
    let done = sqlx::query(
        "update inference.tokens set revoked_at = now() \
         where id = $1 and user_id = $2 and revoked_at is null",
    )
    .bind(id)
    .bind(user)
    .execute(&mut *conn)
    .await?;
    Ok(done.rows_affected() == 1)
}

/// Refuse every token about `subject` (`thread:<id>`, `machine:<id>`,
/// `user:<id>`, `project:<id>`, `service_account:<id>`) issued before `at`
/// (§18.4). Users, projects and service accounts keep theirs in their own
/// rows; threads and machines in `inference.revocations`.
pub async fn revoke_before(db: &Db, subject: &str, at: OffsetDateTime) -> Result<(), sqlx::Error> {
    let mut conn = db.write().await?;
    let row = subject.split_once(':').and_then(|(kind, id)| {
        let update = match kind {
            "user" => "update auth.users set revoked_before = greatest(revoked_before, $2) where id = $1",
            "project" => "update auth.projects set revoked_before = greatest(revoked_before, $2) where id = $1",
            "service_account" => "update auth.service_accounts set revoked_before = greatest(revoked_before, $2) where id = $1",
            _ => return None,
        };
        Some((update, id.parse::<Uuid>().ok()?))
    });
    match row {
        Some((update, id)) => sqlx::query(update)
        .bind(id)
        .bind(at)
        .execute(&mut *conn)
        .await
        .map(drop),
        None => sqlx::query(
            "insert into inference.revocations (subject, revoked_before) values ($1, $2) \
             on conflict (subject) do update \
             set revoked_before = greatest(inference.revocations.revoked_before, excluded.revoked_before)",
        )
        .bind(subject)
        .bind(at)
        .execute(&mut *conn)
        .await
        .map(drop),
    }
}

/// Postgres's clock, and `user`'s `revoked_before`: a personal token is
/// issued by the clock its revocations are set by, and after them.
pub async fn personal_token_clock(
    db: &Db,
    user: Uuid,
) -> Result<(OffsetDateTime, Option<OffsetDateTime>), sqlx::Error> {
    let mut conn = db.write().await?;
    sqlx::query_as(
        "select clock_timestamp(), (select revoked_before from auth.users where id = $1)",
    )
    .bind(user)
    .fetch_one(&mut *conn)
    .await
}

/// Why a token that verifies is still refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refusal {
    /// The acting-as user is disabled, no longer in the org, or no longer in
    /// the token's project (org owners and admins are in every project).
    NotMember,
    /// A subject's `revoked_before` is after the token was issued.
    Revoked,
}

/// Whether a token issued at `iat` for `user` in `org` (and `project`), about
/// `subjects`, still holds; for personal tokens, also that `personal` wasn't
/// revoked.
#[allow(clippy::too_many_arguments)]
pub async fn check_token(
    db: &Db,
    org: Uuid,
    project: Option<Uuid>,
    user: Uuid,
    subjects: &[String],
    iat: OffsetDateTime,
    personal: Option<Uuid>,
) -> Result<Result<(), Refusal>, sqlx::Error> {
    let mut conn = db.read().await?;
    let (member, revoked): (bool, bool) = sqlx::query_as(
        "select exists (select from auth.org_members m join auth.users u on u.id = m.user_id \
                        where m.org_id = $1 and m.user_id = $2 and u.disabled_at is null \
                        and ($6::uuid is null or m.role in ('owner', 'admin') or exists ( \
                            select from auth.project_members p \
                            where p.project_id = $6 and p.user_id = $2))), \
                exists (select from inference.revocations where subject = any($3) and revoked_before > $4) \
                or exists (select from auth.users where id = $2 and revoked_before > $4) \
                or exists (select from auth.projects where id = $6 and revoked_before > $4) \
                or ($5::uuid is not null and not exists ( \
                    select from inference.tokens where id = $5 and user_id = $2 and revoked_at is null))",
    )
    .bind(org)
    .bind(user)
    .bind(subjects)
    .bind(iat)
    .bind(personal)
    .bind(project)
    .fetch_one(&mut *conn)
    .await?;
    Ok(if !member {
        Err(Refusal::NotMember)
    } else if revoked {
        Err(Refusal::Revoked)
    } else {
        Ok(())
    })
}

#[derive(Debug, Clone, Default)]
pub struct UsageRecord {
    pub org: Uuid,
    pub account: Uuid,
    pub user: Option<Uuid>,
    pub principal: String,
    pub project: Option<Uuid>,
    pub thread: Option<Uuid>,
    pub machine: Option<Uuid>,
    pub model: String,
    pub input_tokens: i64,
    pub output_tokens: i64,
    pub cached_tokens: i64,
    /// `ok`, `error`, `cut_off` or `cancelled`.
    pub outcome: String,
}

pub async fn record_usage(db: &Db, u: &UsageRecord) -> Result<(), sqlx::Error> {
    let mut conn = db.write().await?;
    sqlx::query(
        "insert into inference.usage (id, org_id, account_id, user_id, principal, project_id, \
         thread_id, machine_id, model, input_tokens, output_tokens, cached_tokens, outcome) \
         values ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13)",
    )
    .bind(Uuid::now_v7())
    .bind(u.org)
    .bind(u.account)
    .bind(u.user)
    .bind(&u.principal)
    .bind(u.project)
    .bind(u.thread)
    .bind(u.machine)
    .bind(&u.model)
    .bind(u.input_tokens)
    .bind(u.output_tokens)
    .bind(u.cached_tokens)
    .bind(&u.outcome)
    .execute(&mut *conn)
    .await
    .map(drop)
}

/// Tokens an account used since midnight UTC, for its daily budget.
pub async fn tokens_today(db: &Db, account: Uuid) -> Result<i64, sqlx::Error> {
    let mut conn = db.read().await?;
    sqlx::query_scalar(
        "select coalesce(sum(input_tokens + output_tokens), 0)::bigint from inference.usage \
         where account_id = $1 and at >= date_trunc('day', now() at time zone 'utc') at time zone 'utc'",
    )
    .bind(account)
    .fetch_one(&mut *conn)
    .await
}

/// A thread's model calls in all: requests, input, output and cached tokens.
pub async fn thread_usage(db: &Db, thread: Uuid) -> Result<(i64, i64, i64, i64), sqlx::Error> {
    let mut conn = db.read().await?;
    sqlx::query_as(
        "select count(*), coalesce(sum(input_tokens), 0)::bigint, coalesce(sum(output_tokens), 0)::bigint, \
         coalesce(sum(cached_tokens), 0)::bigint from inference.usage where thread_id = $1",
    )
    .bind(thread)
    .fetch_one(&mut *conn)
    .await
}

#[derive(Debug, Clone, sqlx::FromRow, Serialize)]
pub struct UsageRow {
    pub day: time::Date,
    pub account_id: Uuid,
    pub user_id: Option<Uuid>,
    pub thread_id: Option<Uuid>,
    pub machine_id: Option<Uuid>,
    pub model: String,
    pub requests: i64,
    pub input_tokens: i64,
    pub output_tokens: i64,
    pub cached_tokens: i64,
}

/// Usage in an org since `since`, per day, account, user, thread, machine and
/// model; only `user`'s when given.
pub async fn usage(
    db: &Db,
    org: Uuid,
    user: Option<Uuid>,
    since: OffsetDateTime,
) -> Result<Vec<UsageRow>, sqlx::Error> {
    let mut conn = db.read().await?;
    sqlx::query_as(
        "select (at at time zone 'utc')::date as day, account_id, user_id, thread_id, machine_id, model, \
         count(*) as requests, sum(input_tokens)::bigint as input_tokens, \
         sum(output_tokens)::bigint as output_tokens, sum(cached_tokens)::bigint as cached_tokens \
         from inference.usage where org_id = $1 and at >= $2 and ($3::uuid is null or user_id = $3) \
         group by 1, 2, 3, 4, 5, 6 order by 1, 2, 3, 4, 5, 6",
    )
    .bind(org)
    .bind(since)
    .bind(user)
    .fetch_all(&mut *conn)
    .await
}

/// Whether `project` lets its machines have machine tokens (§17.4); `None`
/// for no such project.
pub async fn project_machine_tokens(db: &Db, project: Uuid) -> Result<Option<bool>, sqlx::Error> {
    let mut conn = db.read().await?;
    sqlx::query_scalar("select machine_tokens from auth.projects where id = $1")
        .bind(project)
        .fetch_optional(&mut *conn)
        .await
}

/// Turn machine tokens on or off for `project`; false for no such project.
/// Off takes effect on the next request: the gateway checks it on each.
pub async fn set_project_machine_tokens(
    db: &Db,
    project: Uuid,
    on: bool,
    by: &str,
) -> Result<bool, sqlx::Error> {
    let mut conn = db.write().await?;
    let mut tx = conn.begin().await?;
    let org: Option<Uuid> = sqlx::query_scalar(
        "update auth.projects set machine_tokens = $2 where id = $1 returning org_id",
    )
    .bind(project)
    .bind(on)
    .fetch_optional(&mut *tx)
    .await?;
    let Some(org) = org else {
        return Ok(false);
    };
    emit_event(
        &mut *tx,
        "project.machine_tokens",
        &format!("project:{project}"),
        serde_json::json!({ "org": org, "project": project, "on": on, "by": by }),
    )
    .await?;
    tx.commit().await?;
    Ok(true)
}

/// What a machine token for a machine would carry, read with the machine's
/// row (and its thread's) locked `for share`: a change being made to either
/// is committed first, and its revocation is in `revoked_before`.
#[derive(Debug, Clone)]
pub struct MachineTokenContext {
    pub org: Uuid,
    pub project: Uuid,
    pub thread: Option<Uuid>,
    /// The attached thread's acting-as user, else the owner (§18.6).
    pub acting_as: Uuid,
    /// `acting_as` is a user, not a service account.
    pub acting_as_user: bool,
    pub desired_state: String,
    /// The project lets its machines have tokens.
    pub opted_in: bool,
    /// Postgres's clock as it read this.
    pub now: OffsetDateTime,
    /// The latest `revoked_before` of the machine, its acting-as user and its
    /// project: a token must be issued after it.
    pub revoked_before: Option<OffsetDateTime>,
}

pub async fn machine_token_context(
    db: &Db,
    machine: Uuid,
) -> Result<Option<MachineTokenContext>, sqlx::Error> {
    let mut conn = db.write().await?;
    let mut tx = conn.begin().await?;
    let row: Option<(Uuid, Uuid, Option<Uuid>, Uuid, String, bool)> = sqlx::query_as(
        "select p.org_id, m.project_id, m.thread_id, m.owner_id, m.desired_state, p.machine_tokens \
         from machines.machines m join auth.projects p on p.id = m.project_id \
         where m.id = $1 for share of m",
    )
    .bind(machine)
    .fetch_optional(&mut *tx)
    .await?;
    let Some((org, project, thread, owner, desired_state, opted_in)) = row else {
        return Ok(None);
    };
    let acting_as = match thread {
        Some(t) => sqlx::query_scalar::<_, Uuid>(
            "select acting_as from threads.threads where id = $1 for share",
        )
        .bind(t)
        .fetch_optional(&mut *tx)
        .await?
        .unwrap_or(owner),
        None => owner,
    };
    let (acting_as_user, now, revoked_before): (bool, OffsetDateTime, Option<OffsetDateTime>) =
        sqlx::query_as(
            "select exists (select from auth.users where id = $1), clock_timestamp(), \
             greatest((select revoked_before from inference.revocations where subject = $2), \
                      (select revoked_before from auth.users where id = $1), \
                      (select revoked_before from auth.projects where id = $3))",
        )
        .bind(acting_as)
        .bind(format!("machine:{machine}"))
        .bind(project)
        .fetch_one(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(Some(MachineTokenContext {
        org,
        project,
        thread,
        acting_as,
        acting_as_user,
        desired_state,
        opted_in,
        now,
        revoked_before,
    }))
}
