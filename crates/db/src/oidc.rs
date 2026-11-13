//! OIDC identities and sign-ins in progress (§18.2, §18.3). An identity is
//! an issuer and subject; it signs in as the user it's linked to. `apid`
//! verifies ID tokens; this decides who they are.

use serde_json::json;
use sqlx::{Postgres, Transaction};
use time::{Duration, OffsetDateTime};
use uuid::Uuid;

use crate::admission::Source;
use crate::sessions::{hash, random};
use crate::{Db, emit_event};

/// How long the browser has at the provider.
pub const LOGIN_TTL: Duration = Duration::minutes(10);
/// At most this many unfinished sign-ins, since starting one needs no credentials.
pub const MAX_PENDING_LOGINS: i64 = 1000;
/// Public sign-ins leave this many slots for reauthentication and enrollment.
pub const RESERVED_PENDING_LOGINS: i64 = 200;
pub const MAX_PENDING_LOGINS_PER_SOURCE: i64 = 8;
pub const MAX_RESERVED_LOGINS_PER_SOURCE: i64 = 16;
pub const MAX_PENDING_LOGINS_PER_ACCOUNT: i64 = 16;
pub const MAX_PENDING_LOGINS_PER_ENROLLMENT: i64 = 4;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Purpose {
    SignIn,
    /// Step-up for the web session that started it.
    Reauth,
    /// Link the identity to the user who started it.
    Link,
    /// Accept an invite: the identity's user is made from it.
    Enroll,
}

impl Purpose {
    fn as_str(self) -> &'static str {
        match self {
            Self::SignIn => "sign_in",
            Self::Reauth => "reauth",
            Self::Link => "link",
            Self::Enroll => "enroll",
        }
    }

    fn parse(s: &str) -> Self {
        match s {
            "reauth" => Self::Reauth,
            "link" => Self::Link,
            "enroll" => Self::Enroll,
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
    /// The invite being accepted.
    pub enrollment_id: Option<Uuid>,
    /// The name its new user asked for.
    pub user_name: Option<String>,
}

/// A started sign-in's `state` (for the provider's redirect) and binding
/// secret (for the browser's cookie). Both are needed to finish it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Started {
    pub state: String,
    pub binding: String,
}

/// Keep a sign-in in progress. None when too many are pending.
pub async fn start(db: &Db, login: &Login, source: Source) -> Result<Option<Started>, sqlx::Error> {
    let mut conn = db.write().await?;
    let mut tx = conn.begin().await?;
    sqlx::query("select pg_advisory_xact_lock(hashtext('auth.oidc_logins'))")
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "delete from auth.oidc_logins where state_hash in (\
           select state_hash from auth.oidc_logins where expires_at <= now() limit 100\
         )",
    )
    .execute(&mut *tx)
    .await?;
    let public = login.purpose == Purpose::SignIn;
    let (pending, public_pending, source_pending, account_pending, enrollment_pending): (
        i64,
        i64,
        i64,
        i64,
        i64,
    ) = sqlx::query_as(
        "select count(*) filter (where expires_at > now()), \
                count(*) filter (where expires_at > now() and purpose = 'sign_in'), \
                count(*) filter (where expires_at > now() and source_hash = $1 and \
                    (($4 and purpose = 'sign_in') or (not $4 and purpose <> 'sign_in'))), \
                count(*) filter (where expires_at > now() and user_id = $2), \
                count(*) filter (where expires_at > now() and enrollment_id = $3) \
         from auth.oidc_logins",
    )
    .bind(source.bytes())
    .bind(login.user_id)
    .bind(login.enrollment_id)
    .bind(public)
    .fetch_one(&mut *tx)
    .await?;
    let source_limit = if public {
        MAX_PENDING_LOGINS_PER_SOURCE
    } else {
        MAX_RESERVED_LOGINS_PER_SOURCE
    };
    let rejected = if pending >= MAX_PENDING_LOGINS {
        Some("global")
    } else if public && public_pending >= MAX_PENDING_LOGINS - RESERVED_PENDING_LOGINS {
        Some("public")
    } else if source_pending >= source_limit {
        Some("source")
    } else if login.user_id.is_some() && account_pending >= MAX_PENDING_LOGINS_PER_ACCOUNT {
        Some("account")
    } else if login.enrollment_id.is_some()
        && enrollment_pending >= MAX_PENDING_LOGINS_PER_ENROLLMENT
    {
        Some("identifier")
    } else {
        None
    };
    if let Some(limit) = rejected {
        tracing::warn!(
            flow = "oidc",
            purpose = login.purpose.as_str(),
            limit,
            source = source.tag(),
            "authentication flow admission refused"
        );
        return Ok(None);
    }
    let started = Started {
        state: random(""),
        binding: random(""),
    };
    sqlx::query(
        "insert into auth.oidc_logins (state_hash, binding_hash, provider, purpose, user_id, session_id, \
           nonce, pkce_verifier, redirect_uri, name, return_to, expires_at, enrollment_id, user_name, source_hash) \
         values ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15)",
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
    .bind(login.enrollment_id)
    .bind(&login.user_name)
    .bind(source.bytes())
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
        Option<Uuid>,
        Option<String>,
    );
    let row: Option<Row> = sqlx::query_as(
        "delete from auth.oidc_logins where state_hash = $1 and expires_at > now() \
         returning binding_hash, provider, purpose, user_id, session_id, nonce, pkce_verifier, redirect_uri, name, return_to, \
           enrollment_id, user_name",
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
        enrollment_id,
        user_name,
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
        enrollment_id,
        user_name,
    }))
}

/// How long a verified sign-in waits for the browser's finish.
pub const HANDOFF_TTL: Duration = Duration::minutes(2);

/// A verified sign-in, waiting for the browser to finish it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Handoff {
    pub user_id: Uuid,
    pub provider: String,
    pub name: String,
    pub return_to: String,
}

/// Keep a verified sign-in for the browser's finish; its secret, for the
/// browser's cookie.
pub async fn hand_off(
    tx: &mut Transaction<'_, Postgres>,
    h: &Handoff,
) -> Result<String, sqlx::Error> {
    sqlx::query("delete from auth.oidc_handoffs where expires_at <= now()")
        .execute(&mut **tx)
        .await?;
    let secret = random("");
    sqlx::query(
        "insert into auth.oidc_handoffs (secret_hash, user_id, provider, name, return_to, expires_at) \
         values ($1, $2, $3, $4, $5, $6)",
    )
    .bind(hash(&secret))
    .bind(h.user_id)
    .bind(&h.provider)
    .bind(&h.name)
    .bind(&h.return_to)
    .bind(OffsetDateTime::now_utc() + HANDOFF_TTL)
    .execute(&mut **tx)
    .await?;
    Ok(secret)
}

/// Take the live sign-in `secret` hands off, once.
pub async fn take_handoff(
    tx: &mut Transaction<'_, Postgres>,
    secret: &str,
) -> Result<Option<Handoff>, sqlx::Error> {
    let row: Option<(Uuid, String, String, String)> = sqlx::query_as(
        "delete from auth.oidc_handoffs where secret_hash = $1 and expires_at > now() \
         returning user_id, provider, name, return_to",
    )
    .bind(hash(secret))
    .fetch_optional(&mut **tx)
    .await?;
    Ok(row.map(|(user_id, provider, name, return_to)| Handoff {
        user_id,
        provider,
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

/// Give `user` the roles their provider maps their groups to now
/// (`org:<role>` in the org named `org`, `cluster:<role>`), and take back
/// what its mappings gave at an earlier sign-in that their groups no longer
/// do, down to what they had before. A role someone has changed since is
/// theirs to keep, and the last owner or cluster admin keeps theirs.
pub async fn apply_roles(
    tx: &mut Transaction<'_, Postgres>,
    user: Uuid,
    provider: &str,
    org: Option<&str>,
    roles: &[String],
    by: &str,
) -> Result<(), sqlx::Error> {
    let cluster_rank = |r: &str| {
        crate::auth::CLUSTER_ROLES.len()
            - crate::auth::CLUSTER_ROLES
                .iter()
                .position(|c| *c == r)
                .unwrap_or(crate::auth::CLUSTER_ROLES.len())
    };
    let mapped = roles
        .iter()
        .filter(|r| r.starts_with("cluster:"))
        .max_by_key(|r| cluster_rank(r))
        .cloned();
    let current: Option<String> =
        sqlx::query_scalar("select cluster_role from auth.users where id = $1 for update")
            .bind(user)
            .fetch_one(&mut **tx)
            .await?;
    let given = grant(tx, user, provider, "cluster").await?;
    let plan = Plan::new(current, given, mapped, cluster_rank);
    if let Some(target) = plan.change() {
        let admins: i64 = sqlx::query_scalar(
            "select count(*) from auth.users where cluster_role = 'cluster:admin' and disabled_at is null",
        )
        .fetch_one(&mut **tx)
        .await?;
        let last_admin = plan.current.as_deref() == Some("cluster:admin") && admins <= 1;
        if !last_admin {
            sqlx::query("update auth.users set cluster_role = $2 where id = $1")
                .bind(user)
                .bind(target)
                .execute(&mut **tx)
                .await?;
            emit_event(
                &mut **tx,
                "user.cluster_role_changed",
                &format!("user:{user}"),
                json!({ "role": target, "from": plan.current, "by": by }),
            )
            .await?;
            record(tx, user, provider, "cluster", None, &plan).await?;
        }
    } else {
        record(tx, user, provider, "cluster", None, &plan).await?;
    }

    let Some(org) = org else {
        return Ok(());
    };
    let found: Option<(Uuid, bool)> = sqlx::query_as(
        "select id, personal_of is not null from auth.orgs where name = $1 for update",
    )
    .bind(org)
    .fetch_optional(&mut **tx)
    .await?;
    let Some((org, false)) = found else {
        if roles.iter().any(|r| r.starts_with("org:")) {
            tracing::warn!(org, "OIDC users' org doesn't exist or is personal");
        }
        return Ok(());
    };
    let mapped = roles
        .iter()
        .filter_map(|r| r.strip_prefix("org:"))
        .max_by_key(|r| crate::orgs::org_rank(r))
        .map(str::to_owned);
    let current: Option<String> =
        sqlx::query_scalar("select role from auth.org_members where org_id = $1 and user_id = $2")
            .bind(org)
            .bind(user)
            .fetch_optional(&mut **tx)
            .await?;
    let scope = format!("org:{org}");
    let given = grant(tx, user, provider, &scope).await?;
    let plan = Plan::new(current, given, mapped, crate::orgs::org_rank);
    let Some(target) = plan.change() else {
        return record(tx, user, provider, &scope, Some(org), &plan).await;
    };
    if plan.current.as_deref() == Some("owner") {
        let owners: i64 = sqlx::query_scalar(
            "select count(*) from auth.org_members where org_id = $1 and role = 'owner'",
        )
        .bind(org)
        .fetch_one(&mut **tx)
        .await?;
        if owners <= 1 {
            return Ok(());
        }
    }
    match (&plan.current, target) {
        (None, Some(role)) => {
            crate::orgs::add_org_member(tx, org, user, role).await?;
            emit_event(
                &mut **tx,
                "org.member.added",
                &format!("org:{org}"),
                json!({ "org": org, "user": user, "role": role, "by": by }),
            )
            .await?;
        }
        (Some(from), Some(role)) => {
            sqlx::query("update auth.org_members set role = $3 where org_id = $1 and user_id = $2")
                .bind(org)
                .bind(user)
                .bind(role)
                .execute(&mut **tx)
                .await?;
            emit_event(
                &mut **tx,
                "org.member.role_changed",
                &format!("org:{org}"),
                json!({ "org": org, "user": user, "role": role, "from": from, "by": by }),
            )
            .await?;
        }
        (Some(from), None) => {
            sqlx::query(
                "delete from auth.project_members where user_id = $2 \
                 and project_id in (select id from auth.projects where org_id = $1)",
            )
            .bind(org)
            .bind(user)
            .execute(&mut **tx)
            .await?;
            sqlx::query("delete from auth.org_members where org_id = $1 and user_id = $2")
                .bind(org)
                .bind(user)
                .execute(&mut **tx)
                .await?;
            emit_event(
                &mut **tx,
                "org.member.removed",
                &format!("org:{org}"),
                json!({ "org": org, "user": user, "role": from, "by": by }),
            )
            .await?;
        }
        (None, None) => {}
    }
    record(tx, user, provider, &scope, Some(org), &plan).await
}

/// What a provider's mappings gave in one scope: the role, and what the
/// user had before.
type Grant = (String, Option<String>);

async fn grant(
    tx: &mut Transaction<'_, Postgres>,
    user: Uuid,
    provider: &str,
    scope: &str,
) -> Result<Option<Grant>, sqlx::Error> {
    sqlx::query_as(
        "select role, prior_role from auth.oidc_role_grants \
         where user_id = $1 and provider = $2 and scope = $3",
    )
    .bind(user)
    .bind(provider)
    .bind(scope)
    .fetch_optional(&mut **tx)
    .await
}

/// A sign-in's roles in one scope: what the user has, what they had before
/// the provider's mappings raised it (if the role is still the mappings'),
/// what the mappings give now, and so what they should have.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Plan {
    current: Option<String>,
    baseline: Option<String>,
    mapped: Option<String>,
    target: Option<String>,
}

impl Plan {
    fn new(
        current: Option<String>,
        grant: Option<Grant>,
        mapped: Option<String>,
        rank: impl Fn(&str) -> usize,
    ) -> Self {
        let baseline = match grant {
            Some((role, prior)) if current.as_deref() == Some(role.as_str()) => prior,
            _ => current.clone(),
        };
        let r = |o: &Option<String>| o.as_deref().map_or(0, &rank);
        let target = if r(&mapped) > r(&baseline) {
            mapped.clone()
        } else {
            baseline.clone()
        };
        let mapped = mapped.filter(|_| r(&target) > r(&baseline));
        Self {
            current,
            baseline,
            mapped,
            target,
        }
    }

    /// The role to change to, if it changes.
    fn change(&self) -> Option<Option<&str>> {
        (self.target != self.current).then_some(self.target.as_deref())
    }
}

/// Remember what the mappings gave, or forget it once they give nothing.
async fn record(
    tx: &mut Transaction<'_, Postgres>,
    user: Uuid,
    provider: &str,
    scope: &str,
    org: Option<Uuid>,
    plan: &Plan,
) -> Result<(), sqlx::Error> {
    match (&plan.mapped, &plan.target) {
        (Some(_), Some(role)) => {
            sqlx::query(
                "insert into auth.oidc_role_grants (user_id, provider, scope, org_id, role, prior_role) \
                 values ($1, $2, $3, $4, $5, $6) \
                 on conflict (user_id, provider, scope) do update set role = $5, prior_role = $6",
            )
            .bind(user)
            .bind(provider)
            .bind(scope)
            .bind(org)
            .bind(role)
            .bind(&plan.baseline)
            .execute(&mut **tx)
            .await?;
        }
        _ => {
            sqlx::query(
                "delete from auth.oidc_role_grants where user_id = $1 and provider = $2 and scope = $3",
            )
            .bind(user)
            .bind(provider)
            .bind(scope)
            .execute(&mut **tx)
            .await?;
        }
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

#[cfg(test)]
mod tests {
    use super::*;

    fn plan(
        current: Option<&str>,
        grant: Option<(&str, Option<&str>)>,
        mapped: Option<&str>,
    ) -> Plan {
        Plan::new(
            current.map(Into::into),
            grant.map(|(r, p)| (r.into(), p.map(Into::into))),
            mapped.map(Into::into),
            crate::orgs::org_rank,
        )
    }

    #[test]
    fn mappings_raise_and_take_back_what_they_gave() {
        let p = plan(Some("viewer"), None, Some("admin"));
        assert_eq!(p.change(), Some(Some("admin")));
        assert_eq!(p.mapped.as_deref(), Some("admin"));
        // The group gone, back to what they had.
        let p = plan(Some("admin"), Some(("admin", Some("viewer"))), None);
        assert_eq!(p.change(), Some(Some("viewer")));
        assert_eq!(p.mapped, None);
        // Added by the mapping, removed with it.
        assert_eq!(
            plan(Some("admin"), Some(("admin", None)), None).change(),
            Some(None)
        );
        // Someone made them owner since: theirs to keep.
        assert_eq!(
            plan(Some("owner"), Some(("admin", Some("viewer"))), None).change(),
            None
        );
        // A mapping below what they have changes nothing, and records nothing.
        let p = plan(Some("admin"), None, Some("member"));
        assert_eq!((p.change(), p.mapped.as_deref()), (None, None));
    }
}
