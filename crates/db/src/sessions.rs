//! Web sessions and the sign-ins that start them (§18.2, §18.3).
//!
//! A browser signs in the way a new device does, the other way round: it asks
//! for a code, a signed-in device approves it, and the browser's next poll
//! turns the approval into a session. Session tokens and the browser's polling
//! secret are random and stored as SHA-256 hashes.

use sha2::{Digest, Sha256};
use sqlx::{Postgres, Transaction};
use time::{Duration, OffsetDateTime};
use uuid::Uuid;

use crate::auth::{LOGIN_TTL, MAX_PENDING_LOGINS, display_code, new_code, normalize_code};
use crate::{Db, emit_event};

/// Session tokens start with this, so they're recognisable in a leaked log.
pub const TOKEN_PREFIX: &str = "anastro_ws_";
/// `[auth] session_idle`'s default (§18.9).
pub const IDLE: Duration = Duration::hours(2);
/// `[auth] session_max`'s default (§18.9).
pub const MAX_AGE: Duration = Duration::days(7);
/// How stale `last_seen_at` may get before a request refreshes it, so a busy
/// session isn't a write per request.
const TOUCH_EVERY: Duration = Duration::minutes(1);

/// `[auth] session_idle` and `session_max`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Lifetimes {
    pub idle: Duration,
    pub max: Duration,
}

impl Default for Lifetimes {
    fn default() -> Self {
        Self {
            idle: IDLE,
            max: MAX_AGE,
        }
    }
}

/// How a session last proved its user (§18.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuthMethod {
    /// A code a signed-in device approved.
    DeviceCode,
    Passkey,
    Oidc,
    /// A Cloudflare Access assertion (§18.2): not strong enough for step-up.
    CloudflareAccess,
}

impl AuthMethod {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::DeviceCode => "device_code",
            Self::Passkey => "passkey",
            Self::Oidc => "oidc",
            Self::CloudflareAccess => "cloudflare_access",
        }
    }

    fn parse(s: &str) -> Self {
        match s {
            "passkey" => Self::Passkey,
            "oidc" => Self::Oidc,
            "cloudflare_access" => Self::CloudflareAccess,
            _ => Self::DeviceCode,
        }
    }
}

pub(crate) fn hash(token: &str) -> Vec<u8> {
    Sha256::digest(token.as_bytes()).to_vec()
}

pub(crate) fn random(prefix: &str) -> String {
    format!(
        "{prefix}{}{}",
        Uuid::new_v4().simple(),
        Uuid::new_v4().simple()
    )
}

/// A new session's ID, cookie token and end.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewSession {
    pub id: Uuid,
    pub token: String,
    pub expires_at: OffsetDateTime,
}

/// Start a session for `user`, signed in by `method`. `approved_by` says what
/// vouched for it: the approving device, `passkey:<name>`, `oidc:<provider>`.
pub async fn create(
    tx: &mut Transaction<'_, Postgres>,
    user: Uuid,
    name: &str,
    approved_by: &str,
    method: AuthMethod,
    lifetimes: Lifetimes,
) -> Result<NewSession, sqlx::Error> {
    let id = Uuid::now_v7();
    let token = random(TOKEN_PREFIX);
    let expires_at = OffsetDateTime::now_utc() + lifetimes.max;
    sqlx::query(
        "insert into auth.web_sessions (id, user_id, token_hash, name, approved_by, expires_at, auth_method, auth_at) \
         values ($1, $2, $3, $4, $5, $6, $7, now())",
    )
    .bind(id)
    .bind(user)
    .bind(hash(&token))
    .bind(name)
    .bind(approved_by)
    .bind(expires_at)
    .bind(method.as_str())
    .execute(&mut **tx)
    .await?;
    emit_event(
        &mut **tx,
        "web_session.created",
        &format!("user:{user}"),
        serde_json::json!({ "session": id, "name": name, "device": approved_by, "method": method.as_str() }),
    )
    .await?;
    Ok(NewSession {
        id,
        token,
        expires_at,
    })
}

/// Record a fresh sign-in on `user`'s live session `id` (step-up, §18.2).
/// False if it isn't theirs or has ended.
pub async fn reauthenticate(
    tx: &mut Transaction<'_, Postgres>,
    user: Uuid,
    id: Uuid,
    method: AuthMethod,
) -> Result<bool, sqlx::Error> {
    let done = sqlx::query(
        "update auth.web_sessions set auth_method = $3, auth_at = now(), last_seen_at = now() \
         where id = $1 and user_id = $2 and revoked_at is null and expires_at > now()",
    )
    .bind(id)
    .bind(user)
    .bind(method.as_str())
    .execute(&mut **tx)
    .await?
    .rows_affected()
        == 1;
    if done {
        emit_event(
            &mut **tx,
            "web_session.reauthenticated",
            &format!("user:{user}"),
            serde_json::json!({ "session": id, "method": method.as_str() }),
        )
        .await?;
    }
    Ok(done)
}

/// The enabled user with `email` (verified: users have no other kind).
pub async fn user_by_email(
    tx: &mut Transaction<'_, Postgres>,
    email: &str,
) -> Result<Option<Uuid>, sqlx::Error> {
    sqlx::query_scalar(
        "select id from auth.users where lower(email) = lower($1) and disabled_at is null",
    )
    .bind(email)
    .fetch_optional(&mut **tx)
    .await
}

/// Whether `user` exists and isn't disabled.
pub async fn enabled(tx: &mut Transaction<'_, Postgres>, user: Uuid) -> Result<bool, sqlx::Error> {
    let (enabled,): (bool,) = sqlx::query_as(
        "select exists (select 1 from auth.users where id = $1 and disabled_at is null)",
    )
    .bind(user)
    .fetch_one(&mut **tx)
    .await?;
    Ok(enabled)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StartWebLogin {
    Started {
        /// What the browser polls with; nobody else sees it.
        secret: String,
        code: String,
        expires_at: OffsetDateTime,
    },
    TooMany,
}

/// A browser asks to sign in. Anyone may: it grants nothing until a signed-in
/// device approves the code.
pub async fn start_web_login(db: &Db, name: &str) -> Result<StartWebLogin, sqlx::Error> {
    let mut conn = db.write().await?;
    let mut tx = conn.begin().await?;
    sqlx::query("select pg_advisory_xact_lock(hashtext('auth.web_logins'))")
        .execute(&mut *tx)
        .await?;
    sqlx::query("delete from auth.web_logins where expires_at <= now()")
        .execute(&mut *tx)
        .await?;
    let (pending,): (i64,) =
        sqlx::query_as("select count(*) from auth.web_logins where approved_at is null")
            .fetch_one(&mut *tx)
            .await?;
    if pending >= MAX_PENDING_LOGINS {
        return Ok(StartWebLogin::TooMany);
    }
    let secret = random("anastro_wl_");
    let expires_at = OffsetDateTime::now_utc() + LOGIN_TTL;
    for _ in 0..8 {
        let code = new_code();
        let inserted = sqlx::query(
            "insert into auth.web_logins (id, code, secret_hash, name, expires_at) \
             values ($1, $2, $3, $4, $5) on conflict (code) do nothing",
        )
        .bind(Uuid::now_v7())
        .bind(&code)
        .bind(hash(&secret))
        .bind(name)
        .bind(expires_at)
        .execute(&mut *tx)
        .await?
        .rows_affected();
        if inserted == 1 {
            tx.commit().await?;
            return Ok(StartWebLogin::Started {
                secret,
                code: display_code(&code),
                expires_at,
            });
        }
    }
    Err(sqlx::Error::Protocol("no free web login code".into()))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ApproveWebLogin {
    /// `name` is the browser's own description of itself.
    Approved {
        name: String,
    },
    NotFound,
}

/// Approve a pending web sign-in by its code, for `user_id`, from `device`.
pub async fn approve_web_login(
    db: &Db,
    code: &str,
    user_id: Uuid,
    device: &str,
) -> Result<ApproveWebLogin, sqlx::Error> {
    let Some(code) = normalize_code(code) else {
        return Ok(ApproveWebLogin::NotFound);
    };
    let mut conn = db.write().await?;
    let mut tx = conn.begin().await?;
    let row: Option<(String,)> = sqlx::query_as(
        "update auth.web_logins set approved_by = $2, approved_via = $3, approved_at = now() \
         where code = $1 and approved_at is null and expires_at > now() returning name",
    )
    .bind(&code)
    .bind(user_id)
    .bind(device)
    .fetch_optional(&mut *tx)
    .await?;
    let Some((name,)) = row else {
        return Ok(ApproveWebLogin::NotFound);
    };
    emit_event(
        &mut *tx,
        "web_login.approved",
        &format!("user:{user_id}"),
        serde_json::json!({ "name": name, "device": device }),
    )
    .await?;
    tx.commit().await?;
    Ok(ApproveWebLogin::Approved { name })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CompleteWebLogin {
    Pending,
    /// Unknown, expired, or already turned into a session.
    Expired,
    /// The new session's token, for the cookie.
    Session {
        id: Uuid,
        token: String,
        expires_at: OffsetDateTime,
    },
}

/// The browser's poll: once its sign-in is approved, the session it starts.
/// Only the first poll after approval gets one.
pub async fn complete_web_login(
    db: &Db,
    secret: &str,
    lifetimes: Lifetimes,
) -> Result<CompleteWebLogin, sqlx::Error> {
    let mut conn = db.write().await?;
    let mut tx = conn.begin().await?;
    #[derive(sqlx::FromRow)]
    struct Login {
        id: Uuid,
        name: String,
        approved_by: Option<Uuid>,
        approved_via: Option<String>,
        live: bool,
    }
    let row: Option<Login> = sqlx::query_as(
        "select id, name, approved_by, approved_via, expires_at > now() as live \
         from auth.web_logins where secret_hash = $1 for update",
    )
    .bind(hash(secret))
    .fetch_optional(&mut *tx)
    .await?;
    let (login, name, user, device) = match row {
        Some(Login {
            id,
            name,
            approved_by: Some(user),
            approved_via: Some(device),
            live: true,
        }) => (id, name, user, device),
        Some(Login { live: true, .. }) => return Ok(CompleteWebLogin::Pending),
        _ => return Ok(CompleteWebLogin::Expired),
    };
    sqlx::query("delete from auth.web_logins where id = $1")
        .bind(login)
        .execute(&mut *tx)
        .await?;
    if !enabled(&mut tx, user).await? {
        tx.commit().await?;
        return Ok(CompleteWebLogin::Expired);
    }
    let s = create(
        &mut tx,
        user,
        &name,
        &device,
        AuthMethod::DeviceCode,
        lifetimes,
    )
    .await?;
    tx.commit().await?;
    Ok(CompleteWebLogin::Session {
        id: s.id,
        token: s.token,
        expires_at: s.expires_at,
    })
}

/// Who a session cookie signs in as, and how and when it last proved it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionUser {
    pub session: Uuid,
    pub user: Uuid,
    pub name: String,
    pub cluster_role: Option<String>,
    pub auth_method: AuthMethod,
    pub auth_at: OffsetDateTime,
}

/// The live session `token` belongs to: not revoked, within its lifetime and
/// idle timeout, its user enabled. Refreshes its last use now and then.
pub async fn identify(
    db: &Db,
    token: &str,
    lifetimes: Lifetimes,
) -> Result<Option<SessionUser>, sqlx::Error> {
    if !token.starts_with(TOKEN_PREFIX) {
        return Ok(None);
    }
    type Row = (
        Uuid,
        Uuid,
        String,
        Option<String>,
        bool,
        String,
        OffsetDateTime,
    );
    let row: Option<Row> = {
        let mut conn = db.read().await?;
        sqlx::query_as(
            "select s.id, u.id, u.name, u.cluster_role, s.last_seen_at < now() - make_interval(secs => $2), \
               s.auth_method, s.auth_at \
             from auth.web_sessions s join auth.users u on u.id = s.user_id \
             where s.token_hash = $1 and s.revoked_at is null and s.expires_at > now() \
               and s.last_seen_at > now() - make_interval(secs => $3) and u.disabled_at is null",
        )
        .bind(hash(token))
        .bind(TOUCH_EVERY.as_seconds_f64())
        .bind(lifetimes.idle.as_seconds_f64())
        .fetch_optional(&mut *conn)
        .await?
    };
    let Some((session, user, name, cluster_role, stale, method, auth_at)) = row else {
        return Ok(None);
    };
    if stale {
        // Best effort: a read-only database (§6.5) shouldn't sign anyone out.
        let touched = async {
            let mut conn = db.write().await?;
            sqlx::query("update auth.web_sessions set last_seen_at = now() where id = $1")
                .bind(session)
                .execute(&mut *conn)
                .await
        };
        if let Err(e) = touched.await {
            tracing::warn!(error = %e, "refreshing a web session");
        }
    }
    Ok(Some(SessionUser {
        session,
        user,
        name,
        cluster_role,
        auth_method: AuthMethod::parse(&method),
        auth_at,
    }))
}

/// Whether an established connection's session is still live for `user`.
/// Unlike [`identify`], this does not need the cookie secret again: the
/// connection already proved it during its handshake.
pub async fn is_live(
    db: &Db,
    session: Uuid,
    user: Uuid,
    lifetimes: Lifetimes,
) -> Result<bool, sqlx::Error> {
    let row: Option<bool> = {
        let mut conn = db.read().await?;
        sqlx::query_scalar(
            "select s.last_seen_at < now() - make_interval(secs => $4) \
             from auth.web_sessions s join auth.users u on u.id = s.user_id \
         where s.id = $1 and s.user_id = $2 and s.revoked_at is null and s.expires_at > now() \
               and s.last_seen_at > now() - make_interval(secs => $3) and u.disabled_at is null",
        )
        .bind(session)
        .bind(user)
        .bind(lifetimes.idle.as_seconds_f64())
        .bind(TOUCH_EVERY.as_seconds_f64())
        .fetch_optional(&mut *conn)
        .await?
    };
    let Some(stale) = row else {
        return Ok(false);
    };
    if stale {
        let mut conn = db.write().await?;
        sqlx::query("update auth.web_sessions set last_seen_at = now() where id = $1")
            .bind(session)
            .execute(&mut *conn)
            .await?;
    }
    Ok(true)
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct Session {
    pub id: Uuid,
    pub name: String,
    pub approved_by: String,
    pub auth_method: String,
    pub auth_at: OffsetDateTime,
    pub created_at: OffsetDateTime,
    pub last_seen_at: OffsetDateTime,
    pub expires_at: OffsetDateTime,
}

/// `user_id`'s live sessions, newest first.
pub async fn list(
    db: &Db,
    user_id: Uuid,
    lifetimes: Lifetimes,
) -> Result<Vec<Session>, sqlx::Error> {
    let mut conn = db.read().await?;
    sqlx::query_as(
        "select id, name, approved_by, auth_method, auth_at, created_at, last_seen_at, expires_at from auth.web_sessions \
         where user_id = $1 and revoked_at is null and expires_at > now() and last_seen_at > now() - make_interval(secs => $2) \
         order by created_at desc",
    )
    .bind(user_id)
    .bind(lifetimes.idle.as_seconds_f64())
    .fetch_all(&mut *conn)
    .await
}

/// Revoke one of `user_id`'s sessions. False if it isn't theirs or is already revoked.
pub async fn revoke(db: &Db, user_id: Uuid, id: Uuid) -> Result<bool, sqlx::Error> {
    let mut conn = db.write().await?;
    let mut tx = conn.begin().await?;
    let revoked = sqlx::query(
        "update auth.web_sessions set revoked_at = now() \
         where id = $1 and user_id = $2 and revoked_at is null",
    )
    .bind(id)
    .bind(user_id)
    .execute(&mut *tx)
    .await?
    .rows_affected()
        == 1;
    if revoked {
        emit_event(
            &mut *tx,
            "web_session.revoked",
            &format!("user:{user_id}"),
            serde_json::json!({ "session": id }),
        )
        .await?;
    }
    tx.commit().await?;
    Ok(revoked)
}
