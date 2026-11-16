//! Invites and recovery links (§18.3): single-use, expiring links that carry
//! a key, whose public half is kept here. The key reaches the cluster like a
//! device's, only to redeem itself: enrolling the holder's own device key as
//! the user. An invite makes the user then; a recovery link is for one who
//! exists.

use serde_json::json;
use sqlx::{Postgres, Transaction};
use time::{Duration, OffsetDateTime};
use uuid::Uuid;

use crate::{Db, emit_event};

pub const INVITE_TTL: Duration = Duration::days(7);
pub const RECOVERY_TTL: Duration = Duration::hours(24);
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Issued {
    pub id: Uuid,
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
/// None if `key` is a device's, a node's or another link's.
pub async fn invite(
    db: &Db,
    org: Uuid,
    email: &str,
    org_role: &str,
    project: Option<(Uuid, &str)>,
    by: Uuid,
    key: &str,
) -> Result<Option<Issued>, sqlx::Error> {
    let mut conn = db.write().await?;
    let mut tx = conn.begin().await?;
    let Some(issued) = insert(
        &mut tx,
        Uuid::now_v7(),
        "invite",
        Uuid::now_v7(),
        Some(email),
        Some((org, org_role)),
        project,
        Some(by),
        INVITE_TTL,
        key,
    )
    .await?
    else {
        return Ok(None);
    };
    emit_event(
        &mut *tx,
        "org.invite.created",
        &format!("org:{org}"),
        json!({ "org": org, "invite": issued.id, "email": email, "role": org_role,
                "project": project.map(|p| p.0), "project_role": project.map(|p| p.1), "by": by }),
    )
    .await?;
    tx.commit().await?;
    Ok(Some(issued))
}

/// A recovery link for `user`, issued by a cluster admin. None if `key` is
/// taken.
pub async fn recovery(
    db: &Db,
    user: Uuid,
    by: Uuid,
    key: &str,
) -> Result<Option<Issued>, sqlx::Error> {
    let mut conn = db.write().await?;
    let mut tx = conn.begin().await?;
    let Some(issued) = insert(
        &mut tx,
        Uuid::now_v7(),
        "recovery",
        user,
        None,
        None,
        None,
        Some(by),
        RECOVERY_TTL,
        key,
    )
    .await?
    else {
        return Ok(None);
    };
    emit_event(
        &mut *tx,
        "user.recovery_link_created",
        &format!("user:{user}"),
        json!({ "link": issued.id, "by": by }),
    )
    .await?;
    tx.commit().await?;
    Ok(Some(issued))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OperatorRecovery {
    Enrolled,
    /// That request's nonce was used.
    Used,
    /// The device key is someone's already.
    KeyTaken,
}

/// Recover `user` with the operator bundle (§18.3): enroll the device that
/// asked, once per request (`nonce`), recorded like a used recovery link.
pub async fn operator_recovery(
    db: &Db,
    nonce: Uuid,
    user: Uuid,
    device: &str,
    name: &str,
) -> Result<OperatorRecovery, sqlx::Error> {
    let mut conn = db.write().await?;
    let mut tx = conn.begin().await?;
    let used = sqlx::query(
        "insert into auth.enrollments (id, kind, user_id, expires_at, used_at) \
         values ($1, 'recovery', $2, now(), now()) on conflict (id) do nothing",
    )
    .bind(nonce)
    .bind(user)
    .execute(&mut *tx)
    .await?
    .rows_affected()
        == 0;
    if used {
        return Ok(OperatorRecovery::Used);
    }
    if key_taken(&mut tx, device).await?
        || !crate::auth::add_device_with_info(&mut tx, user, device, name, &json!({})).await?
    {
        return Ok(OperatorRecovery::KeyTaken);
    }
    emit_event(
        &mut *tx,
        "user.recovered",
        &format!("user:{user}"),
        json!({ "link": nonce, "via": "operator_bundle", "device": device, "name": name }),
    )
    .await?;
    tx.commit().await?;
    Ok(OperatorRecovery::Enrolled)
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
    key: &str,
) -> Result<Option<Issued>, sqlx::Error> {
    if key_taken(tx, key).await? {
        return Ok(None);
    }
    let issued = Issued {
        id,
        expires_at: OffsetDateTime::now_utc() + ttl,
    };
    sqlx::query(
        "insert into auth.enrollments (id, endpoint_id, kind, user_id, email, org_id, org_role, \
           project_id, project_role, issued_by, expires_at) \
         values ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11)",
    )
    .bind(issued.id)
    .bind(key)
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
    Ok(Some(issued))
}

/// Whether `key` is a device's, a node's or a link's, so it can't be another.
async fn key_taken(tx: &mut Transaction<'_, Postgres>, key: &str) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar(
        "select exists (select 1 from auth.devices where endpoint_id = $1) \
             or exists (select 1 from auth.nodes where endpoint_id = $1) \
             or exists (select 1 from auth.enrollments where endpoint_id = $1)",
    )
    .bind(key)
    .fetch_one(&mut **tx)
    .await
}

/// Link `id`, while it's live (unused, unexpired).
pub async fn get(db: &Db, id: Uuid) -> Result<Option<Enrollment>, sqlx::Error> {
    let mut conn = db.read().await?;
    sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "{SELECT} where e.id = $1 and e.used_at is null and e.expires_at > now()"
    )))
    .bind(id)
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
    /// The user, whose device the link enrolled.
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
async fn use_link(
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
        // Still a cluster admin's to give, when it's used.
        let authorized = match e.issued_by {
            Some(issuer) => sqlx::query_scalar::<_, Uuid>(
                "select id from auth.users where id = $1 and cluster_role = 'cluster:admin' \
                 and disabled_at is null for share",
            )
            .bind(issuer)
            .fetch_optional(&mut **tx)
            .await?
            .is_some(),
            None => false,
        };
        if !authorized || !crate::auth::enabled(tx, e.user_id).await? {
            return Ok(Use::Gone);
        }
    } else {
        // Still its issuer's to give, as a recovery link is: an admin removed
        // or demoted since can't come back through invites they kept.
        let authorized = match (e.issued_by, e.org_id) {
            (Some(issuer), Some(org)) => sqlx::query_scalar::<_, bool>(
                "select exists (select 1 from auth.users u where u.id = $1 and u.disabled_at is null                  and (u.cluster_role = 'cluster:admin' or exists (select 1 from auth.org_members m                  where m.org_id = $2 and m.user_id = u.id                  and (m.role = 'owner' or (m.role = 'admin' and $3 is distinct from 'owner')))))",
            )
            .bind(issuer)
            .bind(org)
            .bind(e.org_role.as_deref())
            .fetch_one(&mut **tx)
            .await?,
            _ => false,
        };
        if !authorized {
            return Ok(Use::Gone);
        }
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

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Redeem {
    /// The device is the user's now.
    Enrolled(Uuid),
    Gone,
    NameTaken,
    EmailTaken,
    /// The device key is someone's already.
    KeyTaken,
}

/// Redeem link `id` once: an invite's user made (named `user_name`, else the
/// email), or a recovery link's user, with `device` enrolled as theirs.
pub async fn redeem(
    db: &Db,
    id: Uuid,
    device: &str,
    name: &str,
    info: &serde_json::Value,
    user_name: Option<&str>,
) -> Result<Redeem, sqlx::Error> {
    let mut conn = db.write().await?;
    let mut tx = conn.begin().await?;
    if key_taken(&mut tx, device).await? {
        return Ok(Redeem::KeyTaken);
    }
    let user = match use_link(&mut tx, id, user_name).await? {
        Use::User(u) => u,
        Use::Gone => return Ok(Redeem::Gone),
        Use::NameTaken => return Ok(Redeem::NameTaken),
        Use::EmailTaken => return Ok(Redeem::EmailTaken),
    };
    if !crate::auth::add_device_with_info(&mut tx, user, device, name, info).await? {
        return Ok(Redeem::KeyTaken);
    }
    emit_event(
        &mut *tx,
        "device.approved",
        &format!("user:{user}"),
        json!({ "device": device, "name": name, "via": format!("link:{id}") }),
    )
    .await?;
    tx.commit().await?;
    Ok(Redeem::Enrolled(user))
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
