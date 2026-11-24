//! API keys (§18.2, §18.4): personal or service-account keys for scripts and
//! CI, narrowed to projects and operations, with a required expiry. A key is
//! an Ed25519 key pair its client makes; only the public key, its endpoint
//! ID, is stored. A live key is in the enrolled set (§11.4), so it reaches the
//! cluster over iroh like a device, and proves itself on every connection.

use serde_json::json;
use time::{Duration, OffsetDateTime};
use uuid::Uuid;

use crate::orgs::ServiceAccount;
use crate::{Db, emit_event};

/// How stale `last_used_at` may get before a request refreshes it.
const TOUCH_EVERY: Duration = Duration::minutes(1);

/// The conditions under which key `k` is live: unexpired, and its user
/// enabled, or its service account enabled, and neither revoked since.
macro_rules! live_key {
    () => {
        "k.expires_at > now() \
         and (k.user_id is null or (u.id is not null and u.disabled_at is null \
           and (u.revoked_before is null or u.revoked_before < k.created_at))) \
         and (k.service_account_id is null or (s.id is not null and s.disabled_at is null \
           and (s.revoked_before is null or s.revoked_before < k.created_at)))"
    };
}

macro_rules! key_owners {
    () => {
        "auth.api_keys k left join auth.users u on u.id = k.user_id \
         left join auth.service_accounts s on s.id = k.service_account_id"
    };
}

/// Whose key it is.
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

    fn split(self) -> (Option<Uuid>, Option<Uuid>) {
        match self {
            Self::User(u) => (Some(u), None),
            Self::ServiceAccount(s) => (None, Some(s)),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewKey<'a> {
    pub owner: Owner,
    pub name: &'a str,
    /// Its public key.
    pub endpoint_id: &'a str,
    /// Only these projects; None: wherever the owner reaches.
    pub projects: Option<&'a [Uuid]>,
    /// Only these operations (IDs, or `read`); empty: every operation.
    pub scopes: &'a [String],
    pub expires_at: OffsetDateTime,
    pub created_by: Option<Uuid>,
    /// The org of a service account's key, for its audit log.
    pub org: Option<Uuid>,
}

/// Why a key couldn't be registered.
#[derive(Debug, thiserror::Error)]
pub enum CreateError {
    #[error("that public key is already in use")]
    Taken,
    #[error(transparent)]
    Db(#[from] sqlx::Error),
}

/// Register a key. Its endpoint ID mustn't already be a device, node, host,
/// link or key.
pub async fn create(db: &Db, k: &NewKey<'_>) -> Result<Uuid, CreateError> {
    let id = Uuid::new_v4();
    let (user, sa) = k.owner.split();
    let mut conn = db.write().await?;
    let mut tx = conn.begin().await?;
    sqlx::query("delete from auth.api_keys where expires_at <= now()")
        .execute(&mut *tx)
        .await?;
    let taken: bool = sqlx::query_scalar(
        "select exists (select from auth.devices where endpoint_id = $1) \
             or exists (select from auth.nodes where endpoint_id = $1) \
             or exists (select from auth.enrollments where endpoint_id = $1) \
             or exists (select from auth.api_keys where endpoint_id = $1) \
             or exists (select from machines.hosts where endpoint_id = $1)",
    )
    .bind(k.endpoint_id)
    .fetch_one(&mut *tx)
    .await?;
    if taken {
        return Err(CreateError::Taken);
    }
    sqlx::query(
        "insert into auth.api_keys (id, name, user_id, service_account_id, endpoint_id, projects, scopes, created_by, expires_at) \
         values ($1, $2, $3, $4, $5, $6, $7, $8, $9)",
    )
    .bind(id)
    .bind(k.name)
    .bind(user)
    .bind(sa)
    .bind(k.endpoint_id)
    .bind(k.projects)
    .bind(k.scopes)
    .bind(k.created_by)
    .bind(k.expires_at)
    .execute(&mut *tx)
    .await?;
    emit_event(
        &mut *tx,
        "api_key.created",
        &k.owner.subject(),
        json!({ "key": id, "endpoint_id": k.endpoint_id, "name": k.name, "org": k.org,
                "service_account": sa, "projects": k.projects, "scopes": k.scopes,
                "expires_at": k.expires_at, "by": k.created_by }),
    )
    .await?;
    tx.commit().await?;
    Ok(id)
}

#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct ApiKey {
    pub id: Uuid,
    pub name: String,
    pub endpoint_id: String,
    pub projects: Option<Vec<Uuid>>,
    pub scopes: Vec<String>,
    pub created_at: OffsetDateTime,
    pub expires_at: OffsetDateTime,
    pub last_used_at: Option<OffsetDateTime>,
}

/// `owner`'s unexpired keys, newest first.
pub async fn list(db: &Db, owner: Owner) -> Result<Vec<ApiKey>, sqlx::Error> {
    let (user, sa) = owner.split();
    let mut conn = db.read().await?;
    sqlx::query_as(
        "select id, name, endpoint_id, projects, scopes, created_at, expires_at, last_used_at from auth.api_keys \
         where (user_id = $1 or service_account_id = $2) and expires_at > now() \
         order by created_at desc, id",
    )
    .bind(user)
    .bind(sa)
    .fetch_all(&mut *conn)
    .await
}

/// Revoke one of `owner`'s keys. False if it isn't theirs. It leaves the
/// enrolled set at the next publish, and its connections are closed.
pub async fn revoke(
    db: &Db,
    owner: Owner,
    id: Uuid,
    org: Option<Uuid>,
    by: &str,
) -> Result<bool, sqlx::Error> {
    let (user, sa) = owner.split();
    let mut conn = db.write().await?;
    let mut tx = conn.begin().await?;
    let gone = sqlx::query(
        "delete from auth.api_keys where id = $1 and (user_id = $2 or service_account_id = $3)",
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
            "api_key.revoked",
            &owner.subject(),
            json!({ "key": id, "org": org, "service_account": sa, "by": by }),
        )
        .await?;
    }
    tx.commit().await?;
    Ok(gone)
}

/// The endpoint IDs of every live key and their key IDs, for the enrolled set.
pub async fn live_endpoints(
    conn: &mut sqlx::PgConnection,
) -> Result<Vec<(String, Uuid)>, sqlx::Error> {
    sqlx::query_as(concat!(
        "select k.endpoint_id, k.id from ",
        key_owners!(),
        " where ",
        live_key!()
    ))
    .fetch_all(&mut *conn)
    .await
}

/// The live key with endpoint ID `endpoint_id`, if there is one.
pub async fn by_endpoint(
    conn: &mut sqlx::PgConnection,
    endpoint_id: &str,
) -> Result<Option<Uuid>, sqlx::Error> {
    sqlx::query_scalar(concat!(
        "select k.id from ",
        key_owners!(),
        " where k.endpoint_id = $1 and ",
        live_key!()
    ))
    .bind(endpoint_id)
    .fetch_optional(&mut *conn)
    .await
}

/// Who a live key is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Holder {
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
    pub endpoint_id: String,
    pub holder: Holder,
    pub projects: Option<Vec<Uuid>>,
    pub scopes: Vec<String>,
    pub created_at: OffsetDateTime,
}

/// The live key `id` is: unexpired, its user enabled, or its service account
/// enabled and not revoked since. Refreshes its last use now and then.
pub async fn identify(db: &Db, id: Uuid) -> Result<Option<Identified>, sqlx::Error> {
    type Row = (
        String,
        Option<Uuid>,
        Option<Uuid>,
        Option<Vec<Uuid>>,
        Vec<String>,
        OffsetDateTime,
        bool,
    );
    let row: Option<Row> = {
        let mut conn = db.read().await?;
        sqlx::query_as(concat!(
            "select k.endpoint_id, k.user_id, k.service_account_id, k.projects, k.scopes, k.created_at, \
               coalesce(k.last_used_at < now() - make_interval(secs => $2), true) from ",
            key_owners!(),
            " where k.id = $1 and ",
            live_key!()
        ))
        .bind(id)
        .bind(TOUCH_EVERY.as_seconds_f64())
        .fetch_optional(&mut *conn)
        .await?
    };
    let Some((endpoint_id, user, sa, projects, scopes, created_at, stale)) = row else {
        return Ok(None);
    };
    let holder = {
        let mut conn = db.read().await?;
        match (user, sa) {
            (Some(user), _) => {
                let row: Option<(String, Option<String>)> =
                    sqlx::query_as("select name, cluster_role from auth.users where id = $1")
                        .bind(user)
                        .fetch_optional(&mut *conn)
                        .await?;
                let Some((name, cluster_role)) = row else {
                    return Ok(None);
                };
                Holder::User {
                    id: user,
                    name,
                    cluster_role,
                }
            }
            (None, Some(sa)) => {
                let found: Option<ServiceAccount> = sqlx::query_as(
                    "select id, org_id, project_id, name, role, created_at, disabled_at \
                     from auth.service_accounts where id = $1",
                )
                .bind(sa)
                .fetch_optional(&mut *conn)
                .await?;
                let Some(found) = found else {
                    return Ok(None);
                };
                Holder::ServiceAccount(found)
            }
            (None, None) => return Ok(None),
        }
    };
    if stale {
        let touched = async {
            let mut conn = db.write().await?;
            sqlx::query("update auth.api_keys set last_used_at = now() where id = $1")
                .bind(id)
                .execute(&mut *conn)
                .await
        };
        if let Err(e) = touched.await {
            tracing::warn!(error = %e, "recording an API key's use");
        }
    }
    Ok(Some(Identified {
        id,
        endpoint_id,
        holder,
        projects,
        scopes,
        created_at,
    }))
}

/// Whether an established connection's API key is still live and still
/// belongs to `owner`.
pub async fn is_live(db: &Db, id: Uuid, owner: Owner) -> Result<bool, sqlx::Error> {
    let (user, service_account) = owner.split();
    let mut conn = db.read().await?;
    sqlx::query_scalar(concat!(
        "select exists (select from ",
        key_owners!(),
        " where k.id = $1 and k.user_id is not distinct from $2 \
           and k.service_account_id is not distinct from $3 and ",
        live_key!(),
        ")"
    ))
    .bind(id)
    .bind(user)
    .bind(service_account)
    .fetch_one(&mut *conn)
    .await
}
