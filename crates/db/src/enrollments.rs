//! Invites and recovery links (§18.3): single-use, expiring links whose
//! holder registers a passkey as a user, and is signed in. An invite makes
//! the user when it's accepted; a recovery link is for one who exists.

use serde_json::json;
use sqlx::{Postgres, Transaction};
use time::{Duration, OffsetDateTime};
use uuid::Uuid;

use crate::sessions::{hash, random};
use crate::{Db, emit_event};

pub const INVITE_TTL: Duration = Duration::days(7);
pub const RECOVERY_TTL: Duration = Duration::hours(24);
/// Links start with this, so they're recognisable in a leaked log.
pub const TOKEN_PREFIX: &str = "anastro_en_";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Issued {
    pub id: Uuid,
    /// The link's secret: shown once.
    pub token: String,
    pub expires_at: OffsetDateTime,
}

#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct Enrollment {
    pub id: Uuid,
    /// `invite` or `recovery`.
    pub kind: String,
    pub user_id: Uuid,
    pub email: Option<String>,
    pub org_id: Option<Uuid>,
    pub org_name: Option<String>,
    pub org_role: Option<String>,
    pub project_id: Option<Uuid>,
    pub project_name: Option<String>,
    pub project_role: Option<String>,
    /// A recovery link's user's name.
    pub user_name: Option<String>,
    /// A recovery link's user issuer, if that user still exists.
    pub issued_by: Option<Uuid>,
    pub created_at: OffsetDateTime,
    pub expires_at: OffsetDateTime,
}

const SELECT: &str = "select e.id, e.kind, e.user_id, e.email, e.org_id, o.name as org_name, e.org_role, \
       e.project_id, p.name as project_name, e.project_role, u.name as user_name, e.issued_by, e.created_at, e.expires_at \
     from auth.enrollments e left join auth.orgs o on o.id = e.org_id \
       left join auth.projects p on p.id = e.project_id left join auth.users u on u.id = e.user_id";

/// Invite `email` to `org` with `org_role`, and to one of its projects.
pub async fn invite(
    db: &Db,
    org: Uuid,
    email: &str,
    org_role: &str,
    project: Option<(Uuid, &str)>,
    by: Uuid,
) -> Result<Issued, sqlx::Error> {
    let mut conn = db.write().await?;
    let mut tx = conn.begin().await?;
    let issued = insert(
        &mut tx,
        Uuid::now_v7(),
        "invite",
        Uuid::now_v7(),
        Some(email),
        Some((org, org_role)),
        project,
        Some(by),
        INVITE_TTL,
    )
    .await?;
    emit_event(
        &mut *tx,
        "org.invite.created",
        &format!("org:{org}"),
        json!({ "org": org, "invite": issued.id, "email": email, "role": org_role,
                "project": project.map(|p| p.0), "project_role": project.map(|p| p.1), "by": by }),
    )
    .await?;
    tx.commit().await?;
    Ok(issued)
}

/// A recovery link for `user`.
pub async fn recovery(db: &Db, user: Uuid, by: Uuid) -> Result<Issued, sqlx::Error> {
    Ok(recovery_link(db, Uuid::now_v7(), user, Some(by), None)
        .await?
        .expect("a new ID"))
}

/// A recovery link `id` for `user`, issued by a user, or `via` something
/// else (`operator_bundle` for `anastroctl cluster recover`). None if `id` was
/// issued before: one request, one link.
pub async fn recovery_link(
    db: &Db,
    id: Uuid,
    user: Uuid,
    issuer: Option<Uuid>,
    via: Option<&str>,
) -> Result<Option<Issued>, sqlx::Error> {
    let mut conn = db.write().await?;
    let mut tx = conn.begin().await?;
    let (taken,): (bool,) =
        sqlx::query_as("select exists (select 1 from auth.enrollments where id = $1)")
            .bind(id)
            .fetch_one(&mut *tx)
            .await?;
    if taken {
        return Ok(None);
    }
    let issued = insert(
        &mut tx,
        id,
        "recovery",
        user,
        None,
        None,
        None,
        issuer,
        RECOVERY_TTL,
    )
    .await?;
    emit_event(
        &mut *tx,
        "user.recovery_link_created",
        &format!("user:{user}"),
        json!({ "link": issued.id, "by": issuer, "via": via }),
    )
    .await?;
    tx.commit().await?;
    Ok(Some(issued))
}

/// An enabled user's cluster role.
pub async fn cluster_role(db: &Db, user: Uuid) -> Result<Option<String>, sqlx::Error> {
    let mut conn = db.read().await?;
    let role: Option<Option<String>> = sqlx::query_scalar(
        "select cluster_role from auth.users where id = $1 and disabled_at is null",
    )
    .bind(user)
    .fetch_optional(&mut *conn)
    .await?;
    Ok(role.flatten())
}

/// The cluster's first admin: the earliest enabled user with `cluster:admin`.
pub async fn first_admin(db: &Db) -> Result<Option<(Uuid, String)>, sqlx::Error> {
    let mut conn = db.read().await?;
    sqlx::query_as(
        "select id, name from auth.users where cluster_role = 'cluster:admin' and disabled_at is null \
         order by created_at, id limit 1",
    )
    .fetch_optional(&mut *conn)
    .await
}

#[allow(clippy::too_many_arguments)]
async fn insert(
    tx: &mut Transaction<'_, Postgres>,
    id: Uuid,
    kind: &str,
    user: Uuid,
    email: Option<&str>,
    org: Option<(Uuid, &str)>,
    project: Option<(Uuid, &str)>,
    by: Option<Uuid>,
    ttl: Duration,
) -> Result<Issued, sqlx::Error> {
    let issued = Issued {
        id,
        token: random(TOKEN_PREFIX),
        expires_at: OffsetDateTime::now_utc() + ttl,
    };
    sqlx::query(
        "insert into auth.enrollments (id, token_hash, kind, user_id, email, org_id, org_role, \
           project_id, project_role, issued_by, expires_at) \
         values ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11)",
    )
    .bind(issued.id)
    .bind(hash(&issued.token))
    .bind(kind)
    .bind(user)
    .bind(email)
    .bind(org.map(|o| o.0))
    .bind(org.map(|o| o.1))
    .bind(project.map(|p| p.0))
    .bind(project.map(|p| p.1))
    .bind(by)
    .bind(issued.expires_at)
    .execute(&mut **tx)
    .await?;
    Ok(issued)
}

/// The live (unused, unexpired) link `token` is.
pub async fn find(db: &Db, token: &str) -> Result<Option<Enrollment>, sqlx::Error> {
    if !token.starts_with(TOKEN_PREFIX) {
        return Ok(None);
    }
    let mut conn = db.read().await?;
    sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "{SELECT} where e.token_hash = $1 and e.used_at is null and e.expires_at > now()"
    )))
    .bind(hash(token))
    .fetch_optional(&mut *conn)
    .await
}

/// `org`'s pending invites, newest first.
pub async fn invites(db: &Db, org: Uuid) -> Result<Vec<Enrollment>, sqlx::Error> {
    let mut conn = db.read().await?;
    sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "{SELECT} where e.kind = 'invite' and e.org_id = $1 and e.used_at is null and e.expires_at > now() \
         order by e.created_at desc"
    )))
    .bind(org)
    .fetch_all(&mut *conn)
    .await
}

/// Withdraw one of `org`'s pending invites.
pub async fn revoke_invite(db: &Db, org: Uuid, id: Uuid, by: &str) -> Result<bool, sqlx::Error> {
    let mut conn = db.write().await?;
    let mut tx = conn.begin().await?;
    let gone = sqlx::query(
        "delete from auth.enrollments where id = $1 and org_id = $2 and kind = 'invite' and used_at is null",
    )
    .bind(id)
    .bind(org)
    .execute(&mut *tx)
    .await?
    .rows_affected()
        == 1;
    if gone {
        emit_event(
            &mut *tx,
            "org.invite.revoked",
            &format!("org:{org}"),
            json!({ "org": org, "invite": id, "by": by }),
        )
        .await?;
    }
    tx.commit().await?;
    Ok(gone)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Use {
    /// The user to register the passkey for and sign in.
    User(Uuid),
    /// Used, expired, or its user gone or disabled.
    Gone,
    /// An invite's new user's name is someone's.
    NameTaken,
    /// An invite's email is someone's.
    EmailTaken,
}

/// Use link `id`, once: a recovery link's user, or an invite's new user,
/// made now with `name` (else the email), in the invite's org and project.
pub async fn use_link(
    tx: &mut Transaction<'_, Postgres>,
    id: Uuid,
    name: Option<&str>,
) -> Result<Use, sqlx::Error> {
    let e: Option<Enrollment> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "{SELECT} where e.id = $1 and e.used_at is null and e.expires_at > now() for update of e"
    )))
    .bind(id)
    .fetch_optional(&mut **tx)
    .await?;
    let Some(e) = e else {
        return Ok(Use::Gone);
    };
    if e.kind == "recovery" {
        let authorized = match e.issued_by {
            Some(issuer) => sqlx::query_scalar::<_, Uuid>(
                "select id from auth.users where id = $1 and cluster_role = 'cluster:admin' \
                 and disabled_at is null for share",
            )
            .bind(issuer)
            .fetch_optional(&mut **tx)
            .await?
            .is_some(),
            None => sqlx::query_scalar(
                "select exists (select 1 from core.events where type = 'user.recovery_link_created' \
                 and subject = $1 and payload->>'link' = $2 and payload->>'via' = 'operator_bundle')",
            )
            .bind(format!("user:{}", e.user_id))
            .bind(e.id.to_string())
            .fetch_one(&mut **tx)
            .await?,
        };
        if !authorized || !crate::sessions::enabled(tx, e.user_id).await? {
            return Ok(Use::Gone);
        }
    } else {
        let email = e.email.clone().unwrap_or_default();
        let name = name.unwrap_or(&email);
        let (name_taken, email_taken): (bool, bool) = sqlx::query_as(
            "select exists (select 1 from auth.users where name = $1), \
                    exists (select 1 from auth.users where lower(email) = lower($2))",
        )
        .bind(name)
        .bind(&email)
        .fetch_one(&mut **tx)
        .await?;
        if name_taken {
            return Ok(Use::NameTaken);
        }
        if email_taken {
            return Ok(Use::EmailTaken);
        }
        crate::auth::create_user_with_id(tx, e.user_id, name, None).await?;
        sqlx::query("update auth.users set email = $2 where id = $1")
            .bind(e.user_id)
            .bind(&email)
            .execute(&mut **tx)
            .await?;
        if let (Some(org), Some(role)) = (e.org_id, &e.org_role) {
            crate::orgs::add_org_member(tx, org, e.user_id, role).await?;
            emit_event(
                &mut **tx,
                "org.member.added",
                &format!("org:{org}"),
                json!({ "org": org, "user": e.user_id, "role": role, "by": format!("invite:{}", e.id) }),
            )
            .await?;
        }
        if let (Some(project), Some(role)) = (e.project_id, &e.project_role) {
            sqlx::query(
                "insert into auth.project_members (project_id, user_id, role) values ($1, $2, $3)",
            )
            .bind(project)
            .bind(e.user_id)
            .bind(role)
            .execute(&mut **tx)
            .await?;
            emit_event(
                &mut **tx,
                "project.member.added",
                &format!("project:{project}"),
                json!({ "project": project, "user": e.user_id, "role": role, "by": format!("invite:{}", e.id) }),
            )
            .await?;
        }
    }
    sqlx::query("update auth.enrollments set used_at = now() where id = $1")
        .bind(id)
        .execute(&mut **tx)
        .await?;
    emit_event(
        &mut **tx,
        if e.kind == "recovery" {
            "user.recovered"
        } else {
            "org.invite.accepted"
        },
        &format!("user:{}", e.user_id),
        json!({ "link": e.id, "org": e.org_id }),
    )
    .await?;
    Ok(Use::User(e.user_id))
}

/// Whether `by` may issue a recovery link. Only cluster admins may recover
/// accounts; shared organization membership does not imply trust over a
/// user's credentials.
pub async fn may_recover(db: &Db, by: Uuid) -> Result<bool, sqlx::Error> {
    let mut conn = db.read().await?;
    sqlx::query_scalar(
        "select exists (select 1 from auth.users where id = $1 and cluster_role = 'cluster:admin' and disabled_at is null)",
    )
    .bind(by)
    .fetch_one(&mut *conn)
    .await
}

/// A project of `org`, by ID or name.
pub async fn project_in_org(db: &Db, org: Uuid, key: &str) -> Result<Option<Uuid>, sqlx::Error> {
    let mut conn = db.read().await?;
    sqlx::query_scalar(
        "select id from auth.projects where org_id = $1 and (id::text = $2 or name = $2)",
    )
    .bind(org)
    .bind(key)
    .fetch_optional(&mut *conn)
    .await
}

/// Whether a user has `email`.
pub async fn email_taken(db: &Db, email: &str) -> Result<bool, sqlx::Error> {
    let mut conn = db.read().await?;
    sqlx::query_scalar("select exists (select 1 from auth.users where lower(email) = lower($1))")
        .bind(email)
        .fetch_one(&mut *conn)
        .await
}
