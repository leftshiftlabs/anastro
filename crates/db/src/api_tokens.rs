//! API tokens (§18.2, §18.4): personal or service-account bearer tokens for
//! scripts and CI, narrowed to projects and operations, with a required
//! expiry. A token is `anastro_at_<id><secret>`: the ID finds its row, and
//! only the secret's SHA-256 is stored, compared in constant time.

use serde_json::json;
use time::{Duration, OffsetDateTime};
use uuid::Uuid;

use crate::orgs::ServiceAccount;
use crate::sessions::hash;
use crate::{Db, emit_event};

/// Tokens start with this, so they're recognisable in a leaked log or file.
pub const PREFIX: &str = "anastro_at_";
/// How stale `last_used_at` may get before a request refreshes it.
const TOUCH_EVERY: Duration = Duration::minutes(1);

/// Whose token it is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Owner {
    User(Uuid),
    ServiceAccount(Uuid),
}

impl Owner {
    pub fn subject(self) -> String {
        match self {
            Self::User(id) => format!("user:{id}"),
            Self::ServiceAccount(id) => format!("service_account:{id}"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewToken<'a> {
    pub owner: Owner,
    pub name: &'a str,
    /// Only these projects; None: wherever the owner reaches.
    pub projects: Option<&'a [Uuid]>,
    /// Only these operations (IDs, or `read`); empty: every operation.
    pub scopes: &'a [String],
    pub expires_at: OffsetDateTime,
    pub created_by: Option<Uuid>,
    /// The org of a service account's token, for its audit log.
    pub org: Option<Uuid>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Issued {
    pub id: Uuid,
    /// Shown once.
    pub token: String,
}

/// `anastro_at_` and the start of the ID: enough to tell tokens apart in a
/// list, nothing of the secret.
pub fn display_prefix(id: Uuid) -> String {
    format!("{PREFIX}{}", &id.simple().to_string()[..8])
}

/// The ID and secret of a well-formed token.
fn parse(token: &str) -> Option<(Uuid, &str)> {
    let rest = token.strip_prefix(PREFIX)?;
    if rest.len() != 96 || !rest.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let (id, secret) = rest.split_at(32);
    Some((Uuid::parse_str(id).ok()?, secret))
}

pub async fn create(db: &Db, t: &NewToken<'_>) -> Result<Issued, sqlx::Error> {
    let id = Uuid::new_v4();
    let secret = format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
    let token = format!("{PREFIX}{}{secret}", id.simple());
    let (user, sa) = match t.owner {
        Owner::User(u) => (Some(u), None),
        Owner::ServiceAccount(s) => (None, Some(s)),
    };
    let mut conn = db.write().await?;
    let mut tx = conn.begin().await?;
    sqlx::query("delete from auth.api_tokens where expires_at <= now()")
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "insert into auth.api_tokens (id, name, user_id, service_account_id, secret_hash, projects, scopes, created_by, expires_at) \
         values ($1, $2, $3, $4, $5, $6, $7, $8, $9)",
    )
    .bind(id)
    .bind(t.name)
    .bind(user)
    .bind(sa)
    .bind(hash(&secret))
    .bind(t.projects)
    .bind(t.scopes)
    .bind(t.created_by)
    .bind(t.expires_at)
    .execute(&mut *tx)
    .await?;
    emit_event(
        &mut *tx,
        "api_token.created",
        &t.owner.subject(),
        json!({ "token": id, "name": t.name, "org": t.org, "service_account": sa, "projects": t.projects,
                "scopes": t.scopes, "expires_at": t.expires_at, "by": t.created_by }),
    )
    .await?;
    tx.commit().await?;
    Ok(Issued { id, token })
}

#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct ApiToken {
    pub id: Uuid,
    pub name: String,
    pub projects: Option<Vec<Uuid>>,
    pub scopes: Vec<String>,
    pub created_at: OffsetDateTime,
    pub expires_at: OffsetDateTime,
    pub last_used_at: Option<OffsetDateTime>,
}

/// `owner`'s live tokens, newest first.
pub async fn list(db: &Db, owner: Owner) -> Result<Vec<ApiToken>, sqlx::Error> {
    let (user, sa) = match owner {
        Owner::User(u) => (Some(u), None),
        Owner::ServiceAccount(s) => (None, Some(s)),
    };
    let mut conn = db.read().await?;
    sqlx::query_as(
        "select id, name, projects, scopes, created_at, expires_at, last_used_at from auth.api_tokens \
         where (user_id = $1 or service_account_id = $2) and expires_at > now() \
         order by created_at desc, id",
    )
    .bind(user)
    .bind(sa)
    .fetch_all(&mut *conn)
    .await
}

/// Revoke one of `owner`'s tokens. False if it isn't theirs.
pub async fn revoke(
    db: &Db,
    owner: Owner,
    id: Uuid,
    org: Option<Uuid>,
    by: &str,
) -> Result<bool, sqlx::Error> {
    let (user, sa) = match owner {
        Owner::User(u) => (Some(u), None),
        Owner::ServiceAccount(s) => (None, Some(s)),
    };
    let mut conn = db.write().await?;
    let mut tx = conn.begin().await?;
    let gone = sqlx::query(
        "delete from auth.api_tokens where id = $1 and (user_id = $2 or service_account_id = $3)",
    )
    .bind(id)
    .bind(user)
    .bind(sa)
    .execute(&mut *tx)
    .await?
    .rows_affected()
        == 1;
    if gone {
        emit_event(
            &mut *tx,
            "api_token.revoked",
            &owner.subject(),
            json!({ "token": id, "org": org, "service_account": sa, "by": by }),
        )
        .await?;
    }
    tx.commit().await?;
    Ok(gone)
}

/// Who a live token is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Bearer {
    User {
        id: Uuid,
        name: String,
        cluster_role: Option<String>,
    },
    ServiceAccount(ServiceAccount),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Identified {
    pub id: Uuid,
    pub bearer: Bearer,
    pub projects: Option<Vec<Uuid>>,
    pub scopes: Vec<String>,
    pub created_at: OffsetDateTime,
}

/// The live token `token` is: unexpired, its user enabled, or its service
/// account enabled and not revoked since. Refreshes its last use now and then.
pub async fn identify(db: &Db, token: &str) -> Result<Option<Identified>, sqlx::Error> {
    let Some((id, secret)) = parse(token) else {
        return Ok(None);
    };
    type Row = (
        Vec<u8>,
        Option<Uuid>,
        Option<Uuid>,
        Option<Vec<Uuid>>,
        Vec<String>,
        OffsetDateTime,
        bool,
    );
    let row: Option<Row> = {
        let mut conn = db.read().await?;
        sqlx::query_as(
            "select secret_hash, user_id, service_account_id, projects, scopes, created_at, \
               coalesce(last_used_at < now() - make_interval(secs => $2), true) \
             from auth.api_tokens where id = $1 and expires_at > now()",
        )
        .bind(id)
        .bind(TOUCH_EVERY.as_seconds_f64())
        .fetch_optional(&mut *conn)
        .await?
    };
    let Some((stored, user, sa, projects, scopes, created_at, stale)) = row else {
        return Ok(None);
    };
    let given = hash(secret);
    let same = given.len() == stored.len()
        && given
            .iter()
            .zip(&stored)
            .fold(0u8, |acc, (a, b)| acc | (a ^ b))
            == 0;
    if !same {
        return Ok(None);
    }
    let bearer = {
        let mut conn = db.read().await?;
        match (user, sa) {
            (Some(user), _) => {
                let row: Option<(String, Option<String>)> = sqlx::query_as(
                    "select name, cluster_role from auth.users where id = $1 and disabled_at is null",
                )
                .bind(user)
                .fetch_optional(&mut *conn)
                .await?;
                let Some((name, cluster_role)) = row else {
                    return Ok(None);
                };
                Bearer::User {
                    id: user,
                    name,
                    cluster_role,
                }
            }
            (None, Some(sa)) => {
                let found: Option<ServiceAccount> = sqlx::query_as(
                    "select id, org_id, project_id, name, role, created_at, disabled_at \
                     from auth.service_accounts where id = $1 and disabled_at is null \
                     and (revoked_before is null or revoked_before < $2)",
                )
                .bind(sa)
                .bind(created_at)
                .fetch_optional(&mut *conn)
                .await?;
                let Some(found) = found else {
                    return Ok(None);
                };
                Bearer::ServiceAccount(found)
            }
            (None, None) => return Ok(None),
        }
    };
    if stale {
        let touched = async {
            let mut conn = db.write().await?;
            sqlx::query("update auth.api_tokens set last_used_at = now() where id = $1")
                .bind(id)
                .execute(&mut *conn)
                .await
        };
        if let Err(e) = touched.await {
            tracing::warn!(error = %e, "recording an API token's use");
        }
    }
    Ok(Some(Identified {
        id,
        bearer,
        projects,
        scopes,
        created_at,
    }))
}

/// Whether an established connection's API token is still live and still
/// belongs to `owner`. The token secret was checked when the connection
/// opened; its row can be followed by ID after that.
pub async fn is_live(db: &Db, id: Uuid, owner: Owner) -> Result<bool, sqlx::Error> {
    let (user, service_account) = match owner {
        Owner::User(id) => (Some(id), None),
        Owner::ServiceAccount(id) => (None, Some(id)),
    };
    let mut conn = db.read().await?;
    sqlx::query_scalar(
        "select exists (select from auth.api_tokens t \
         left join auth.users u on u.id = t.user_id \
         left join auth.service_accounts s on s.id = t.service_account_id \
         where t.id = $1 and t.user_id is not distinct from $2 \
           and t.service_account_id is not distinct from $3 and t.expires_at > now() \
           and (t.user_id is null or (u.id is not null and u.disabled_at is null)) \
           and (t.service_account_id is null or (s.id is not null and s.disabled_at is null \
             and (s.revoked_before is null or s.revoked_before < t.created_at))))",
    )
    .bind(id)
    .bind(user)
    .bind(service_account)
    .fetch_one(&mut *conn)
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_only_well_formed_tokens() {
        let id = Uuid::new_v4();
        let token = format!("{PREFIX}{}{}", id.simple(), "ab".repeat(32));
        assert_eq!(parse(&token).map(|(i, _)| i), Some(id));
        assert!(parse(&token[..token.len() - 1]).is_none());
        assert!(parse(&token.replace(PREFIX, "anastro_sat_")).is_none());
        assert!(parse(&format!("{}zz", &token[..token.len() - 2])).is_none());
        assert_eq!(display_prefix(id).len(), PREFIX.len() + 8);
    }
}
