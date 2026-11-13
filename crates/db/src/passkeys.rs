//! Passkeys (§18.2): WebAuthn credentials, and the ceremonies that register
//! and use them. What a credential holds (`passkey`, webauthn-rs's `Passkey`)
//! is opaque here; `apid` verifies with it and writes back its counter.

use sqlx::{Postgres, Transaction};
use time::{Duration, OffsetDateTime};
use uuid::Uuid;

use crate::admission::Source;
use crate::{Db, emit_event};

/// How long a ceremony may take, from the challenge to the browser's answer.
pub const CHALLENGE_TTL: Duration = Duration::minutes(5);
/// At most this many unfinished ceremonies, since starting a sign-in needs no
/// credentials.
pub const MAX_PENDING_CHALLENGES: i64 = 1000;
/// Public sign-ins leave these slots for registration, reauth, and recovery.
pub const RESERVED_PENDING_CHALLENGES: i64 = 200;
pub const MAX_PENDING_CHALLENGES_PER_SOURCE: i64 = 8;
pub const MAX_RESERVED_CHALLENGES_PER_SOURCE: i64 = 16;
pub const MAX_PENDING_CHALLENGES_PER_ACCOUNT: i64 = 16;
pub const MAX_PENDING_CHALLENGES_PER_ENROLLMENT: i64 = 4;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ceremony {
    Register,
    SignIn,
    Reauth,
    /// Registering with an invite or recovery link (§18.3).
    Enroll,
}

impl Ceremony {
    fn as_str(self) -> &'static str {
        match self {
            Self::Register => "register",
            Self::SignIn => "sign_in",
            Self::Reauth => "reauth",
            Self::Enroll => "enroll",
        }
    }
}

/// The server's half of a ceremony.
#[derive(Debug, Clone, PartialEq, sqlx::FromRow)]
pub struct Challenge {
    pub user_id: Option<Uuid>,
    pub session_id: Option<Uuid>,
    pub enrollment_id: Option<Uuid>,
    pub rp_id: String,
    pub state: serde_json::Value,
}

/// Keep a ceremony's state; its ID is what the browser answers with. None
/// when too many are pending.
pub async fn put_challenge(
    db: &Db,
    kind: Ceremony,
    user: Option<Uuid>,
    session: Option<Uuid>,
    rp_id: &str,
    state: serde_json::Value,
    source: Source,
) -> Result<Option<Uuid>, sqlx::Error> {
    put(
        db,
        Reservation {
            kind,
            user,
            session,
            enrollment: None,
            rp_id,
            source,
        },
        state,
    )
    .await
}

/// A registration for whoever holds invite or recovery link `enrollment`.
pub async fn put_enroll_challenge(
    db: &Db,
    enrollment: Uuid,
    rp_id: &str,
    state: serde_json::Value,
    source: Source,
) -> Result<Option<Uuid>, sqlx::Error> {
    put(
        db,
        Reservation {
            kind: Ceremony::Enroll,
            user: None,
            session: None,
            enrollment: Some(enrollment),
            rp_id,
            source,
        },
        state,
    )
    .await
}

/// Reserve a public sign-in slot before generating WebAuthn state.
pub async fn reserve_sign_in(
    db: &Db,
    rp_id: &str,
    source: Source,
) -> Result<Option<Uuid>, sqlx::Error> {
    reserve(
        db,
        Reservation {
            kind: Ceremony::SignIn,
            user: None,
            session: None,
            enrollment: None,
            rp_id,
            source,
        },
    )
    .await
}

/// Fill a reserved challenge with the WebAuthn state sent to the browser.
pub async fn finish_reservation(
    db: &Db,
    id: Uuid,
    state: serde_json::Value,
) -> Result<bool, sqlx::Error> {
    let mut conn = db.write().await?;
    Ok(sqlx::query(
        "update auth.webauthn_challenges set state = $2 where id = $1 and expires_at > now()",
    )
    .bind(id)
    .bind(state)
    .execute(&mut *conn)
    .await?
    .rows_affected()
        == 1)
}

/// Release a reservation when local WebAuthn setup fails.
pub async fn cancel_reservation(db: &Db, id: Uuid) -> Result<(), sqlx::Error> {
    let mut conn = db.write().await?;
    sqlx::query("delete from auth.webauthn_challenges where id = $1 and state = '{}'::jsonb")
        .bind(id)
        .execute(&mut *conn)
        .await?;
    Ok(())
}

#[derive(Clone, Copy)]
struct Reservation<'a> {
    kind: Ceremony,
    user: Option<Uuid>,
    session: Option<Uuid>,
    enrollment: Option<Uuid>,
    rp_id: &'a str,
    source: Source,
}

async fn put(
    db: &Db,
    reservation: Reservation<'_>,
    state: serde_json::Value,
) -> Result<Option<Uuid>, sqlx::Error> {
    let Some(id) = reserve(db, reservation).await? else {
        return Ok(None);
    };
    if finish_reservation(db, id, state).await? {
        Ok(Some(id))
    } else {
        Ok(None)
    }
}

async fn reserve(db: &Db, reservation: Reservation<'_>) -> Result<Option<Uuid>, sqlx::Error> {
    let Reservation {
        kind,
        user,
        session,
        enrollment,
        rp_id,
        source,
    } = reservation;
    let mut conn = db.write().await?;
    let mut tx = conn.begin().await?;
    sqlx::query("select pg_advisory_xact_lock(hashtext('auth.webauthn_challenges'))")
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "delete from auth.webauthn_challenges where id in (\
           select id from auth.webauthn_challenges where expires_at <= now() limit 100\
         )",
    )
    .execute(&mut *tx)
    .await?;
    let public = kind == Ceremony::SignIn;
    let (pending, public_pending, source_pending, account_pending, enrollment_pending): (
        i64,
        i64,
        i64,
        i64,
        i64,
    ) = sqlx::query_as(
        "select count(*) filter (where expires_at > now()), \
                count(*) filter (where expires_at > now() and kind = 'sign_in'), \
                count(*) filter (where expires_at > now() and source_hash = $1 and \
                    (($4 and kind = 'sign_in') or (not $4 and kind <> 'sign_in'))), \
                count(*) filter (where expires_at > now() and user_id = $2), \
                count(*) filter (where expires_at > now() and enrollment_id = $3) \
         from auth.webauthn_challenges",
    )
    .bind(source.bytes())
    .bind(user)
    .bind(enrollment)
    .bind(public)
    .fetch_one(&mut *tx)
    .await?;
    let source_limit = if public {
        MAX_PENDING_CHALLENGES_PER_SOURCE
    } else {
        MAX_RESERVED_CHALLENGES_PER_SOURCE
    };
    let rejected = if pending >= MAX_PENDING_CHALLENGES {
        Some("global")
    } else if public && public_pending >= MAX_PENDING_CHALLENGES - RESERVED_PENDING_CHALLENGES {
        Some("public")
    } else if source_pending >= source_limit {
        Some("source")
    } else if user.is_some() && account_pending >= MAX_PENDING_CHALLENGES_PER_ACCOUNT {
        Some("account")
    } else if enrollment.is_some() && enrollment_pending >= MAX_PENDING_CHALLENGES_PER_ENROLLMENT {
        Some("identifier")
    } else {
        None
    };
    if let Some(limit) = rejected {
        tracing::warn!(
            flow = "passkey",
            ceremony = kind.as_str(),
            limit,
            source = source.tag(),
            "authentication flow admission refused"
        );
        return Ok(None);
    }
    let id = Uuid::new_v4();
    sqlx::query(
        "insert into auth.webauthn_challenges (id, kind, user_id, session_id, enrollment_id, rp_id, state, expires_at, source_hash) \
         values ($1, $2, $3, $4, $5, $6, '{}'::jsonb, $7, $8)",
    )
    .bind(id)
    .bind(kind.as_str())
    .bind(user)
    .bind(session)
    .bind(enrollment)
    .bind(rp_id)
    .bind(OffsetDateTime::now_utc() + CHALLENGE_TTL)
    .bind(source.bytes())
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(Some(id))
}

/// Take a live ceremony of `kind`, once: whoever answers it first uses it up.
pub async fn take_challenge(
    db: &Db,
    id: Uuid,
    kind: Ceremony,
) -> Result<Option<Challenge>, sqlx::Error> {
    let mut conn = db.write().await?;
    sqlx::query_as(
        "delete from auth.webauthn_challenges where id = $1 and kind = $2 and expires_at > now() \
         returning user_id, session_id, enrollment_id, rp_id, state",
    )
    .bind(id)
    .bind(kind.as_str())
    .fetch_optional(&mut *conn)
    .await
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct Passkey {
    pub id: Uuid,
    pub user_id: Uuid,
    pub name: String,
    pub rp_id: String,
    pub created_at: OffsetDateTime,
    pub last_used_at: Option<OffsetDateTime>,
    pub passkey: serde_json::Value,
}

/// `user`'s passkeys, oldest first; for `rp_id` only, with one.
pub async fn list(db: &Db, user: Uuid, rp_id: Option<&str>) -> Result<Vec<Passkey>, sqlx::Error> {
    let mut conn = db.read().await?;
    sqlx::query_as(
        "select id, user_id, name, rp_id, created_at, last_used_at, passkey from auth.passkeys \
         where user_id = $1 and ($2::text is null or rp_id = $2) order by created_at, id",
    )
    .bind(user)
    .bind(rp_id)
    .fetch_all(&mut *conn)
    .await
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Add {
    Added(Uuid),
    /// That credential is registered already.
    Duplicate,
    UserGone,
}

/// Register a passkey for `user`.
pub async fn add(
    db: &Db,
    user: Uuid,
    rp_id: &str,
    name: &str,
    credential_id: &[u8],
    passkey: serde_json::Value,
) -> Result<Add, sqlx::Error> {
    let mut conn = db.write().await?;
    let mut tx = conn.begin().await?;
    let added = add_in(&mut tx, user, rp_id, name, credential_id, passkey).await?;
    if matches!(added, Add::Added(_)) {
        tx.commit().await?;
    }
    Ok(added)
}

/// [`add`], in `tx`.
pub async fn add_in(
    tx: &mut Transaction<'_, Postgres>,
    user: Uuid,
    rp_id: &str,
    name: &str,
    credential_id: &[u8],
    passkey: serde_json::Value,
) -> Result<Add, sqlx::Error> {
    if !crate::sessions::enabled(tx, user).await? {
        return Ok(Add::UserGone);
    }
    let id = Uuid::now_v7();
    let added = sqlx::query(
        "insert into auth.passkeys (id, user_id, credential_id, rp_id, name, passkey) \
         values ($1, $2, $3, $4, $5, $6) on conflict (credential_id) do nothing",
    )
    .bind(id)
    .bind(user)
    .bind(credential_id)
    .bind(rp_id)
    .bind(name)
    .bind(passkey)
    .execute(&mut **tx)
    .await?
    .rows_affected();
    if added == 0 {
        return Ok(Add::Duplicate);
    }
    emit_event(
        &mut **tx,
        "passkey.registered",
        &format!("user:{user}"),
        serde_json::json!({ "passkey": id, "name": name, "rp_id": rp_id }),
    )
    .await?;
    Ok(Add::Added(id))
}

/// The passkey with this credential ID, locked until `tx` ends so two
/// sign-ins with it can't both pass the counter check.
pub async fn lock_by_credential(
    tx: &mut Transaction<'_, Postgres>,
    credential_id: &[u8],
) -> Result<Option<Passkey>, sqlx::Error> {
    sqlx::query_as(
        "select id, user_id, name, rp_id, created_at, last_used_at, passkey from auth.passkeys \
         where credential_id = $1 for update",
    )
    .bind(credential_id)
    .fetch_optional(&mut **tx)
    .await
}

/// Record a use, with the credential's new state (its counter).
pub async fn used(
    tx: &mut Transaction<'_, Postgres>,
    id: Uuid,
    passkey: Option<serde_json::Value>,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "update auth.passkeys set last_used_at = now(), passkey = coalesce($2, passkey) where id = $1",
    )
    .bind(id)
    .bind(passkey)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// Rename one of `user`'s passkeys. False if it isn't theirs.
pub async fn rename(db: &Db, user: Uuid, id: Uuid, name: &str) -> Result<bool, sqlx::Error> {
    let mut conn = db.write().await?;
    Ok(
        sqlx::query("update auth.passkeys set name = $3 where id = $1 and user_id = $2")
            .bind(id)
            .bind(user)
            .bind(name)
            .execute(&mut *conn)
            .await?
            .rows_affected()
            == 1,
    )
}

/// Remove one of `user`'s passkeys. False if it isn't theirs.
pub async fn remove(db: &Db, user: Uuid, id: Uuid) -> Result<bool, sqlx::Error> {
    let mut conn = db.write().await?;
    let mut tx = conn.begin().await?;
    let name: Option<String> = sqlx::query_scalar(
        "delete from auth.passkeys where id = $1 and user_id = $2 returning name",
    )
    .bind(id)
    .bind(user)
    .fetch_optional(&mut *tx)
    .await?;
    let Some(name) = name else {
        return Ok(false);
    };
    emit_event(
        &mut *tx,
        "passkey.removed",
        &format!("user:{user}"),
        serde_json::json!({ "passkey": id, "name": name }),
    )
    .await?;
    tx.commit().await?;
    Ok(true)
}
