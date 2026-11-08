//! OIDC identities and sign-ins in progress (§18.2, §18.3). An identity is
//! an issuer and subject; it signs in as the user it's linked to. `apid`
//! verifies ID tokens; this decides who they are.

use serde_json::json;
use sqlx::{Postgres, Transaction};
use time::{Duration, OffsetDateTime};
use uuid::Uuid;

use crate::sessions::{hash, random};
use crate::{Db, emit_event};

/// How long the browser has at the provider.
pub const LOGIN_TTL: Duration = Duration::minutes(10);
/// At most this many unfinished sign-ins, since starting one needs no credentials.
pub const MAX_PENDING_LOGINS: i64 = 1000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Purpose {
    SignIn,
    /// Step-up for the web session that started it.
    Reauth,
    /// Link the identity to the user who started it.
    Link,
}

impl Purpose {
    fn as_str(self) -> &'static str {
        match self {
            Self::SignIn => "sign_in",
            Self::Reauth => "reauth",
            Self::Link => "link",
        }
    }

    fn parse(s: &str) -> Self {
        match s {
            "reauth" => Self::Reauth,
            "link" => Self::Link,
            _ => Self::SignIn,
        }
    }
}

/// What the callback needs from the request that started a sign-in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Login {
    pub provider: String,
    pub purpose: Purpose,
    pub user_id: Option<Uuid>,
    pub session_id: Option<Uuid>,
    pub nonce: String,
    pub pkce_verifier: String,
    pub redirect_uri: String,
    pub name: String,
    pub return_to: String,
}

/// A started sign-in's `state` (for the provider's redirect) and binding
/// secret (for the browser's cookie). Both are needed to finish it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Started {
    pub state: String,
    pub binding: String,
}

/// Keep a sign-in in progress. None when too many are pending.
pub async fn start(db: &Db, login: &Login) -> Result<Option<Started>, sqlx::Error> {
    let mut conn = db.write().await?;
    let mut tx = conn.begin().await?;
    sqlx::query("delete from auth.oidc_logins where expires_at <= now()")
        .execute(&mut *tx)
        .await?;
    let (pending,): (i64,) = sqlx::query_as("select count(*) from auth.oidc_logins")
        .fetch_one(&mut *tx)
        .await?;
    if pending >= MAX_PENDING_LOGINS {
        return Ok(None);
    }
    let started = Started {
        state: random(""),
        binding: random(""),
    };
    sqlx::query(
        "insert into auth.oidc_logins (state_hash, binding_hash, provider, purpose, user_id, session_id, \
           nonce, pkce_verifier, redirect_uri, name, return_to, expires_at) \
         values ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12)",
    )
    .bind(hash(&started.state))
    .bind(hash(&started.binding))
    .bind(&login.provider)
    .bind(login.purpose.as_str())
    .bind(login.user_id)
    .bind(login.session_id)
    .bind(&login.nonce)
    .bind(&login.pkce_verifier)
    .bind(&login.redirect_uri)
    .bind(&login.name)
    .bind(&login.return_to)
    .bind(OffsetDateTime::now_utc() + LOGIN_TTL)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(Some(started))
}

/// Take the live sign-in `state` names, once, if `binding` is the browser's
/// that started it. A wrong binding uses it up too: a callback carried to
/// another browser fails there and can't be retried.
pub async fn take(db: &Db, state: &str, binding: &str) -> Result<Option<Login>, sqlx::Error> {
    let mut conn = db.write().await?;
    type Row = (
        Vec<u8>,
        String,
        String,
        Option<Uuid>,
        Option<Uuid>,
        String,
        String,
        String,
        String,
        String,
    );
    let row: Option<Row> = sqlx::query_as(
        "delete from auth.oidc_logins where state_hash = $1 and expires_at > now() \
         returning binding_hash, provider, purpose, user_id, session_id, nonce, pkce_verifier, redirect_uri, name, return_to",
    )
    .bind(hash(state))
    .fetch_optional(&mut *conn)
    .await?;
    let Some((
        binding_hash,
        provider,
        purpose,
        user_id,
        session_id,
        nonce,
        pkce_verifier,
        redirect_uri,
        name,
        return_to,
    )) = row
    else {
        return Ok(None);
    };
    // Both are SHA-256 of secrets; compare without an early exit anyway.
    let given = hash(binding);
    let same = given.len() == binding_hash.len()
        && given
            .iter()
            .zip(&binding_hash)
            .fold(0u8, |acc, (a, b)| acc | (a ^ b))
            == 0;
    if !same {
        return Ok(None);
    }
    Ok(Some(Login {
        provider,
        purpose: Purpose::parse(&purpose),
        user_id,
        session_id,
        nonce,
        pkce_verifier,
        redirect_uri,
        name,
        return_to,
    }))
}

/// A verified ID token's identity.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Identity<'a> {
    pub provider: &'a str,
    pub issuer: &'a str,
    pub subject: &'a str,
    /// Lowercase, and only if the provider says it's verified.
    pub email: Option<&'a str>,
    /// The `name` claim, for a provisioned user.
    pub name: Option<&'a str>,
}

/// What the provider's settings allow for an identity nobody has linked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Unlinked<'a> {
    /// Its verified email is in an allowed domain: it may link to the user
    /// with that email, or be provisioned.
    pub email_allowed: bool,
    /// Provision a user, joining this org (by name) with this role.
    pub provision: Option<(Option<&'a str>, &'a str)>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SignIn {
    User {
        id: Uuid,
        provisioned: bool,
    },
    /// Nobody to sign in as, and nobody to provision.
    NoUser,
    Disabled,
}

async fn user_enabled(tx: &mut Transaction<'_, Postgres>, user: Uuid) -> Result<bool, sqlx::Error> {
    crate::sessions::enabled(tx, user).await
}

/// Who `identity` signs in as: its linked user; else the user with its
/// verified email, if its domain is allowed (linking it); else a new user,
/// if the provider provisions.
pub async fn sign_in(
    tx: &mut Transaction<'_, Postgres>,
    identity: &Identity<'_>,
    unlinked: Unlinked<'_>,
) -> Result<SignIn, sqlx::Error> {
    let linked: Option<Uuid> = sqlx::query_scalar(
        "update auth.oidc_identities set last_used_at = now(), email = coalesce($3, email) \
         where issuer = $1 and subject = $2 returning user_id",
    )
    .bind(identity.issuer)
    .bind(identity.subject)
    .bind(identity.email)
    .fetch_optional(&mut **tx)
    .await?;
    if let Some(user) = linked {
        return Ok(if user_enabled(tx, user).await? {
            SignIn::User {
                id: user,
                provisioned: false,
            }
        } else {
            SignIn::Disabled
        });
    }
    let Some(email) = identity.email.filter(|_| unlinked.email_allowed) else {
        return Ok(SignIn::NoUser);
    };
    let by_email: Option<Uuid> =
        sqlx::query_scalar("select id from auth.users where lower(email) = lower($1)")
            .bind(email)
            .fetch_optional(&mut **tx)
            .await?;
    if let Some(user) = by_email {
        if !user_enabled(tx, user).await? {
            return Ok(SignIn::Disabled);
        }
        insert_identity(tx, user, identity).await?;
        return Ok(SignIn::User {
            id: user,
            provisioned: false,
        });
    }
    let Some((org, role)) = unlinked.provision else {
        return Ok(SignIn::NoUser);
    };
    let user = provision(tx, identity, email).await?;
    if let Some(org) = org {
        join_org(tx, user, org, role, &format!("oidc:{}", identity.provider)).await?;
    }
    Ok(SignIn::User {
        id: user,
        provisioned: true,
    })
}

async fn insert_identity(
    tx: &mut Transaction<'_, Postgres>,
    user: Uuid,
    identity: &Identity<'_>,
) -> Result<(), sqlx::Error> {
    let id = Uuid::now_v7();
    sqlx::query(
        "insert into auth.oidc_identities (id, user_id, provider, issuer, subject, email, last_used_at) \
         values ($1, $2, $3, $4, $5, $6, now())",
    )
    .bind(id)
    .bind(user)
    .bind(identity.provider)
    .bind(identity.issuer)
    .bind(identity.subject)
    .bind(identity.email)
    .execute(&mut **tx)
    .await?;
    emit_event(
        &mut **tx,
        "oidc.identity_linked",
        &format!("user:{user}"),
        json!({ "identity": id, "provider": identity.provider, "subject": identity.subject, "email": identity.email }),
    )
    .await?;
    Ok(())
}

/// A new user for a verified email, named by the token's `name` if that's
/// free, else by the email.
async fn provision(
    tx: &mut Transaction<'_, Postgres>,
    identity: &Identity<'_>,
    email: &str,
) -> Result<Uuid, sqlx::Error> {
    let wanted = identity
        .name
        .map(str::trim)
        .filter(|n| !n.is_empty() && n.chars().count() <= 64 && !n.chars().any(char::is_control));
    let mut name = email.to_owned();
    if let Some(wanted) = wanted {
        let (taken,): (bool,) =
            sqlx::query_as("select exists (select 1 from auth.users where name = $1)")
                .bind(wanted)
                .fetch_one(&mut **tx)
                .await?;
        if !taken {
            name = wanted.to_owned();
        }
    }
    let user = crate::auth::create_user(tx, &name, None).await?;
    sqlx::query("update auth.users set email = $2 where id = $1")
        .bind(user)
        .bind(email)
        .execute(&mut **tx)
        .await?;
    insert_identity(tx, user, identity).await?;
    emit_event(
        &mut **tx,
        "user.provisioned",
        &format!("user:{user}"),
        json!({ "name": name, "email": email, "provider": identity.provider }),
    )
    .await?;
    Ok(user)
}

/// Add `user` to the org named `org` with `role`, or raise them to it.
/// Never lowers a role. An org that doesn't exist is skipped.
async fn join_org(
    tx: &mut Transaction<'_, Postgres>,
    user: Uuid,
    org: &str,
    role: &str,
    by: &str,
) -> Result<(), sqlx::Error> {
    let found: Option<(Uuid, bool)> = sqlx::query_as(
        "select id, personal_of is not null from auth.orgs where name = $1 for update",
    )
    .bind(org)
    .fetch_optional(&mut **tx)
    .await?;
    let Some((org, false)) = found else {
        tracing::warn!(org, "OIDC users' org doesn't exist or is personal");
        return Ok(());
    };
    let current: Option<String> =
        sqlx::query_scalar("select role from auth.org_members where org_id = $1 and user_id = $2")
            .bind(org)
            .bind(user)
            .fetch_optional(&mut **tx)
            .await?;
    let from = match current {
        None => {
            crate::orgs::add_org_member(tx, org, user, role).await?;
            None
        }
        Some(from) if crate::orgs::org_rank(&from) < crate::orgs::org_rank(role) => {
            sqlx::query("update auth.org_members set role = $3 where org_id = $1 and user_id = $2")
                .bind(org)
                .bind(user)
                .bind(role)
                .execute(&mut **tx)
                .await?;
            Some(from)
        }
        Some(_) => return Ok(()),
    };
    emit_event(
        &mut **tx,
        if from.is_some() {
            "org.member.role_changed"
        } else {
            "org.member.added"
        },
        &format!("org:{org}"),
        json!({ "org": org, "user": user, "role": role, "from": from, "by": by }),
    )
    .await?;
    Ok(())
}

/// Give `user` the roles their provider maps their groups to: `org:<role>`
/// in the org named `org`, `cluster:<role>`. Raises, never lowers.
pub async fn apply_roles(
    tx: &mut Transaction<'_, Postgres>,
    user: Uuid,
    org: Option<&str>,
    roles: &[String],
    by: &str,
) -> Result<(), sqlx::Error> {
    let rank = |r: &str| {
        crate::auth::CLUSTER_ROLES.len()
            - crate::auth::CLUSTER_ROLES
                .iter()
                .position(|c| *c == r)
                .unwrap_or(crate::auth::CLUSTER_ROLES.len())
    };
    let cluster = roles
        .iter()
        .filter(|r| r.starts_with("cluster:"))
        .max_by_key(|r| rank(r));
    if let Some(role) = cluster {
        let current: Option<String> =
            sqlx::query_scalar("select cluster_role from auth.users where id = $1 for update")
                .bind(user)
                .fetch_one(&mut **tx)
                .await?;
        if current.as_deref().map_or(0, rank) < rank(role) {
            sqlx::query("update auth.users set cluster_role = $2 where id = $1")
                .bind(user)
                .bind(role)
                .execute(&mut **tx)
                .await?;
            emit_event(
                &mut **tx,
                "user.cluster_role_changed",
                &format!("user:{user}"),
                json!({ "role": role, "from": current, "by": by }),
            )
            .await?;
        }
    }
    let in_org = roles
        .iter()
        .filter_map(|r| r.strip_prefix("org:"))
        .max_by_key(|r| crate::orgs::org_rank(r));
    if let (Some(org), Some(role)) = (org, in_org) {
        join_org(tx, user, org, role, by).await?;
    }
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Link {
    Linked,
    /// Linked to this user already.
    Already,
    /// Linked to someone else.
    Taken,
}

/// Link `identity` to `user`, who signed in some other way. Its verified
/// email becomes theirs if they have none and nobody else does.
pub async fn link(
    tx: &mut Transaction<'_, Postgres>,
    user: Uuid,
    identity: &Identity<'_>,
) -> Result<Link, sqlx::Error> {
    let linked: Option<Uuid> = sqlx::query_scalar(
        "select user_id from auth.oidc_identities where issuer = $1 and subject = $2",
    )
    .bind(identity.issuer)
    .bind(identity.subject)
    .fetch_optional(&mut **tx)
    .await?;
    match linked {
        Some(u) if u == user => return Ok(Link::Already),
        Some(_) => return Ok(Link::Taken),
        None => {}
    }
    insert_identity(tx, user, identity).await?;
    if let Some(email) = identity.email {
        sqlx::query(
            "update auth.users set email = $2 where id = $1 and email is null \
             and not exists (select 1 from auth.users where lower(email) = lower($2))",
        )
        .bind(user)
        .bind(email)
        .execute(&mut **tx)
        .await?;
    }
    Ok(Link::Linked)
}

/// The user an identity is linked to.
pub async fn linked_user(
    tx: &mut Transaction<'_, Postgres>,
    issuer: &str,
    subject: &str,
) -> Result<Option<Uuid>, sqlx::Error> {
    sqlx::query_scalar(
        "select user_id from auth.oidc_identities where issuer = $1 and subject = $2",
    )
    .bind(issuer)
    .bind(subject)
    .fetch_optional(&mut **tx)
    .await
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct LinkedIdentity {
    pub id: Uuid,
    pub provider: String,
    pub subject: String,
    pub email: Option<String>,
    pub created_at: OffsetDateTime,
    pub last_used_at: Option<OffsetDateTime>,
}

pub async fn list(db: &Db, user: Uuid) -> Result<Vec<LinkedIdentity>, sqlx::Error> {
    let mut conn = db.read().await?;
    sqlx::query_as(
        "select id, provider, subject, email, created_at, last_used_at from auth.oidc_identities \
         where user_id = $1 order by created_at, id",
    )
    .bind(user)
    .fetch_all(&mut *conn)
    .await
}

/// Unlink one of `user`'s identities. False if it isn't theirs.
pub async fn unlink(db: &Db, user: Uuid, id: Uuid) -> Result<bool, sqlx::Error> {
    let mut conn = db.write().await?;
    let mut tx = conn.begin().await?;
    let provider: Option<String> = sqlx::query_scalar(
        "delete from auth.oidc_identities where id = $1 and user_id = $2 returning provider",
    )
    .bind(id)
    .bind(user)
    .fetch_optional(&mut *tx)
    .await?;
    let Some(provider) = provider else {
        return Ok(false);
    };
    emit_event(
        &mut *tx,
        "oidc.identity_unlinked",
        &format!("user:{user}"),
        json!({ "identity": id, "provider": provider }),
    )
    .await?;
    tx.commit().await?;
    Ok(true)
}
