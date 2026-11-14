//! Users, devices and node identities (`auth` schema, §18).

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use sqlx::{Postgres, Transaction};
use time::OffsetDateTime;
use uuid::Uuid;

use crate::admission::Source;
use crate::{Db, emit_event};

pub const CLUSTER_ROLES: [&str; 3] = ["cluster:admin", "cluster:operator", "cluster:viewer"];
pub const LOGIN_TTL: time::Duration = time::Duration::minutes(10);
/// Device logins are unauthenticated, so the number waiting at once is capped.
pub const MAX_PENDING_LOGINS: i64 = 100;
/// One network source cannot occupy more than this many pending device slots.
pub const MAX_PENDING_LOGINS_PER_SOURCE: i64 = 8;
/// Repeating one endpoint ID cannot create an unbounded number of rows.
pub const MAX_PENDING_LOGINS_PER_ENDPOINT: i64 = 2;

/// Who an iroh endpoint authenticates as.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Identity {
    User {
        id: Uuid,
        name: String,
        cluster_role: Option<String>,
        device: String,
    },
    Node {
        name: String,
    },
    /// An enrolled host agent (§11.4): it reaches `anastro/agent/1` and
    /// `dwfs/1`, and has no role on the node or cluster API.
    Host {
        id: Uuid,
        node: String,
    },
}

macro_rules! active_device {
    () => {
        "d.revoked_at is null and (d.expires_at is null or d.expires_at > now()) and u.disabled_at is null"
    };
}

/// A user's device as principals name it: its endpoint ID, or
/// `pairing:<endpoint ID>` for a pairing key, which may only replace itself.
fn device_name_for(endpoint_id: &str, pairing: bool) -> String {
    if pairing {
        format!("{PAIRING}{endpoint_id}")
    } else {
        endpoint_id.to_owned()
    }
}

/// The prefix of a pairing key's device in an [`Identity::User`].
pub const PAIRING: &str = "pairing:";

pub async fn identify(db: &Db, endpoint_id: &str) -> Result<Option<Identity>, sqlx::Error> {
    let mut conn = db.read().await?;
    let node: Option<(String,)> =
        sqlx::query_as("select name from auth.nodes where endpoint_id = $1")
            .bind(endpoint_id)
            .fetch_optional(&mut *conn)
            .await?;
    if let Some((name,)) = node {
        return Ok(Some(Identity::Node { name }));
    }
    let user: Option<(Uuid, String, Option<String>, bool)> = sqlx::query_as(concat!(
        "select u.id, u.name, u.cluster_role, d.pairing from auth.devices d join auth.users u on u.id = d.user_id \
         where d.endpoint_id = $1 and ",
        active_device!()
    ))
    .bind(endpoint_id)
    .fetch_optional(&mut *conn)
    .await?;
    Ok(
        user.map(|(id, name, cluster_role, pairing)| Identity::User {
            id,
            name,
            cluster_role,
            device: device_name_for(endpoint_id, pairing),
        }),
    )
}

/// Every endpoint allowed past the iroh handshake and the relays, and who it
/// is (§11.4): nodes, active devices and registered host agents.
pub async fn identities(db: &Db) -> Result<BTreeMap<String, Identity>, sqlx::Error> {
    let mut conn = db.read().await?;
    let devices: Vec<(String, Uuid, String, Option<String>, bool)> = sqlx::query_as(concat!(
        "select d.endpoint_id, u.id, u.name, u.cluster_role, d.pairing from auth.devices d \
         join auth.users u on u.id = d.user_id where ",
        active_device!()
    ))
    .fetch_all(&mut *conn)
    .await?;
    let nodes: Vec<(String, String)> = sqlx::query_as("select endpoint_id, name from auth.nodes")
        .fetch_all(&mut *conn)
        .await?;
    let hosts = crate::machines::host_endpoints(&mut conn).await?;
    let mut out = BTreeMap::new();
    for (endpoint_id, id, node) in hosts {
        out.insert(endpoint_id, Identity::Host { id, node });
    }
    for (device, id, name, cluster_role, pairing) in devices {
        let user = Identity::User {
            id,
            name,
            cluster_role,
            device: device_name_for(&device, pairing),
        };
        out.insert(device, user);
    }
    // A node key is never also a device (`add_device`), but if it were, it's the node.
    for (endpoint_id, name) in nodes {
        out.insert(endpoint_id, Identity::Node { name });
    }
    Ok(out)
}

pub async fn register_node(db: &Db, name: &str, endpoint_id: &str) -> Result<(), sqlx::Error> {
    let mut conn = db.write().await?;
    let mut tx = conn.begin().await?;
    let previous: Option<(String,)> =
        sqlx::query_as("select endpoint_id from auth.nodes where name = $1")
            .bind(name)
            .fetch_optional(&mut *tx)
            .await?;
    if previous.as_ref().map(|(id,)| id.as_str()) == Some(endpoint_id) {
        return Ok(());
    }
    sqlx::query(
        "insert into auth.nodes (name, endpoint_id) values ($1, $2) \
         on conflict (name) do update set endpoint_id = excluded.endpoint_id, registered_at = now()",
    )
    .bind(name)
    .bind(endpoint_id)
    .execute(&mut *tx)
    .await?;
    emit_event(
        &mut *tx,
        "node.registered",
        &format!("node:{name}"),
        serde_json::json!({ "endpoint_id": endpoint_id, "previous": previous.map(|(id,)| id) }),
    )
    .await?;
    tx.commit().await
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct Node {
    pub name: String,
    pub endpoint_id: String,
    pub registered_at: OffsetDateTime,
}

pub async fn list_nodes(db: &Db) -> Result<Vec<Node>, sqlx::Error> {
    let mut conn = db.read().await?;
    sqlx::query_as("select name, endpoint_id, registered_at from auth.nodes order by name")
        .fetch_all(&mut *conn)
        .await
}

/// Create the first user, a cluster admin, with `endpoint_id` as their first device
/// (§18.3). Does nothing once any user exists; returns whether it created one.
pub async fn bootstrap_admin(db: &Db, name: &str, endpoint_id: &str) -> Result<bool, sqlx::Error> {
    let mut conn = db.write().await?;
    let mut tx = conn.begin().await?;
    sqlx::query("select pg_advisory_xact_lock(hashtext('auth.bootstrap_admin'))")
        .execute(&mut *tx)
        .await?;
    let (any,): (bool,) = sqlx::query_as("select exists (select 1 from auth.users)")
        .fetch_one(&mut *tx)
        .await?;
    if any {
        return Ok(false);
    }
    let id = create_user(&mut tx, name, Some("cluster:admin")).await?;
    if !add_device(&mut tx, id, endpoint_id, "bootstrap", None).await? {
        return Ok(false);
    }
    emit_event(
        &mut *tx,
        "user.bootstrapped",
        &format!("user:{id}"),
        serde_json::json!({ "name": name, "device": endpoint_id }),
    )
    .await?;
    tx.commit().await?;
    Ok(true)
}

/// Create a user, and the personal org they own (§18.8). Every way a user
/// comes to exist goes through here.
pub async fn create_user(
    tx: &mut Transaction<'_, Postgres>,
    name: &str,
    cluster_role: Option<&str>,
) -> Result<Uuid, sqlx::Error> {
    create_user_with_id(tx, Uuid::now_v7(), name, cluster_role).await
}

/// [`create_user`], with the ID it gets (an invite's, §18.3).
pub async fn create_user_with_id(
    tx: &mut Transaction<'_, Postgres>,
    id: Uuid,
    name: &str,
    cluster_role: Option<&str>,
) -> Result<Uuid, sqlx::Error> {
    sqlx::query("insert into auth.users (id, name, cluster_role) values ($1, $2, $3)")
        .bind(id)
        .bind(name)
        .bind(cluster_role)
        .execute(&mut **tx)
        .await?;
    crate::orgs::create_personal_org(tx, id, name).await?;
    Ok(id)
}

/// Link a device key to a user. False if the key is already a device or a node.
pub async fn add_device(
    tx: &mut Transaction<'_, Postgres>,
    user_id: Uuid,
    endpoint_id: &str,
    name: &str,
    expires_at: Option<OffsetDateTime>,
) -> Result<bool, sqlx::Error> {
    add_device_as(
        tx,
        user_id,
        endpoint_id,
        name,
        expires_at,
        false,
        &no_info(),
    )
    .await
}

fn no_info() -> serde_json::Value {
    serde_json::json!({})
}

async fn add_device_as(
    tx: &mut Transaction<'_, Postgres>,
    user_id: Uuid,
    endpoint_id: &str,
    name: &str,
    expires_at: Option<OffsetDateTime>,
    pairing: bool,
    info: &serde_json::Value,
) -> Result<bool, sqlx::Error> {
    let (node,): (bool,) =
        sqlx::query_as("select exists (select 1 from auth.nodes where endpoint_id = $1)")
            .bind(endpoint_id)
            .fetch_one(&mut **tx)
            .await?;
    if node {
        return Ok(false);
    }
    let added = sqlx::query(
        "insert into auth.devices (endpoint_id, user_id, name, expires_at, pairing, info) \
         values ($1, $2, $3, $4, $5, $6) on conflict do nothing",
    )
    .bind(endpoint_id)
    .bind(user_id)
    .bind(name)
    .bind(expires_at)
    .bind(pairing)
    .bind(info)
    .execute(&mut **tx)
    .await?
    .rows_affected();
    Ok(added == 1)
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct Device {
    pub endpoint_id: String,
    pub name: String,
    pub approved_at: OffsetDateTime,
    pub expires_at: Option<OffsetDateTime>,
    pub revoked_at: Option<OffsetDateTime>,
    /// What the device says about itself: `anastro_api_types::DeviceInfo`.
    pub info: serde_json::Value,
}

pub async fn list_devices(db: &Db, user_id: Uuid) -> Result<Vec<Device>, sqlx::Error> {
    let mut conn = db.read().await?;
    sqlx::query_as(
        "select endpoint_id, name, approved_at, expires_at, revoked_at, info from auth.devices \
         where user_id = $1 order by approved_at",
    )
    .bind(user_id)
    .fetch_all(&mut *conn)
    .await
}

/// Revoke one of `user_id`'s devices. False if it isn't theirs or is already revoked.
pub async fn revoke_device(db: &Db, user_id: Uuid, endpoint_id: &str) -> Result<bool, sqlx::Error> {
    let mut conn = db.write().await?;
    let mut tx = conn.begin().await?;
    let revoked = sqlx::query(
        "update auth.devices set revoked_at = now() \
         where user_id = $1 and endpoint_id = $2 and revoked_at is null",
    )
    .bind(user_id)
    .bind(endpoint_id)
    .execute(&mut *tx)
    .await?
    .rows_affected()
        == 1;
    if revoked {
        emit_event(
            &mut *tx,
            "device.revoked",
            &format!("user:{user_id}"),
            serde_json::json!({ "device": endpoint_id }),
        )
        .await?;
    }
    tx.commit().await?;
    Ok(revoked)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Replace {
    /// The new key is enrolled, by the old one's name, and the old one revoked.
    Replaced {
        name: String,
        expires_at: Option<OffsetDateTime>,
        info: serde_json::Value,
    },
    /// `old` isn't one of the user's active devices.
    NotFound,
    /// `new` is already a device's or a node's.
    Taken,
}

/// Swap one of `user_id`'s devices for a new key: a phone's own key for the
/// pairing key its QR code carried, or a rotated one. A pairing key's
/// replacement doesn't expire; another keeps its old one's expiry. Without
/// `info`, the new key keeps the old one's.
pub async fn replace_device(
    db: &Db,
    user_id: Uuid,
    old: &str,
    new: &str,
    info: Option<&serde_json::Value>,
) -> Result<Replace, sqlx::Error> {
    let mut conn = db.write().await?;
    let mut tx = conn.begin().await?;
    let row: Option<(String, Option<OffsetDateTime>, bool, serde_json::Value)> = sqlx::query_as(
        "select name, expires_at, pairing, info from auth.devices d \
         where d.user_id = $1 and d.endpoint_id = $2 and d.revoked_at is null \
         and (d.expires_at is null or d.expires_at > now()) for update",
    )
    .bind(user_id)
    .bind(old)
    .fetch_optional(&mut *tx)
    .await?;
    let Some((name, expires_at, pairing, old_info)) = row else {
        return Ok(Replace::NotFound);
    };
    let expires_at = if pairing { None } else { expires_at };
    let info = info.cloned().unwrap_or(old_info);
    if !add_device_as(&mut tx, user_id, new, &name, expires_at, false, &info).await? {
        return Ok(Replace::Taken);
    }
    sqlx::query("update auth.devices set revoked_at = now() where endpoint_id = $1")
        .bind(old)
        .execute(&mut *tx)
        .await?;
    emit_event(
        &mut *tx,
        "device.approved",
        &format!("user:{user_id}"),
        serde_json::json!({ "device": new, "name": name, "replaces": old }),
    )
    .await?;
    emit_event(
        &mut *tx,
        "device.revoked",
        &format!("user:{user_id}"),
        serde_json::json!({ "device": old, "replaced_by": new }),
    )
    .await?;
    tx.commit().await?;
    Ok(Replace::Replaced {
        name,
        expires_at,
        info,
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StartLogin {
    Started {
        id: Uuid,
        code: String,
        expires_at: OffsetDateTime,
    },
    AlreadyEnrolled,
    TooMany,
}

/// Record a device's request to be approved (§18.3). Anyone may call this: the
/// request grants nothing until a signed-in user approves its code.
pub async fn start_device_login(
    db: &Db,
    endpoint_id: &str,
    name: &str,
    info: &serde_json::Value,
    source: Source,
) -> Result<StartLogin, sqlx::Error> {
    let mut conn = db.write().await?;
    let mut tx = conn.begin().await?;
    sqlx::query("select pg_advisory_xact_lock(hashtext('auth.device_logins'))")
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "delete from auth.device_logins where id in (\
           select id from auth.device_logins where expires_at <= now() limit 100\
         )",
    )
    .execute(&mut *tx)
    .await?;
    let (enrolled,): (bool,) = sqlx::query_as(
        "select exists (select 1 from auth.devices where endpoint_id = $1) \
             or exists (select 1 from auth.nodes where endpoint_id = $1)",
    )
    .bind(endpoint_id)
    .fetch_one(&mut *tx)
    .await?;
    if enrolled {
        return Ok(StartLogin::AlreadyEnrolled);
    }
    let (pending, source_pending, endpoint_pending): (i64, i64, i64) = sqlx::query_as(
        "select count(*) filter (where approved_at is null and expires_at > now()), \
                count(*) filter (where approved_at is null and expires_at > now() and source_hash = $1), \
                count(*) filter (where approved_at is null and expires_at > now() and endpoint_id = $2) \
         from auth.device_logins",
    )
    .bind(source.bytes())
    .bind(endpoint_id)
    .fetch_one(&mut *tx)
    .await?;
    let rejected = if pending >= MAX_PENDING_LOGINS {
        Some("global")
    } else if source_pending >= MAX_PENDING_LOGINS_PER_SOURCE {
        Some("source")
    } else if endpoint_pending >= MAX_PENDING_LOGINS_PER_ENDPOINT {
        Some("identifier")
    } else {
        None
    };
    if let Some(limit) = rejected {
        tracing::warn!(
            flow = "device_login",
            limit,
            source = source.tag(),
            "authentication flow admission refused"
        );
        return Ok(StartLogin::TooMany);
    }
    let id = Uuid::new_v4();
    let expires_at = OffsetDateTime::now_utc() + LOGIN_TTL;
    // Codes are unique among live logins; retry the rare collision.
    for _ in 0..8 {
        let code = new_code();
        let inserted = sqlx::query(
            "insert into auth.device_logins (id, code, endpoint_id, name, expires_at, source_hash, info) \
             values ($1, $2, $3, $4, $5, $6, $7) on conflict (code) do nothing",
        )
        .bind(id)
        .bind(&code)
        .bind(endpoint_id)
        .bind(name)
        .bind(expires_at)
        .bind(source.bytes())
        .bind(info)
        .execute(&mut *tx)
        .await?
        .rows_affected();
        if inserted == 1 {
            tx.commit().await?;
            return Ok(StartLogin::Started {
                id,
                code: display_code(&code),
                expires_at,
            });
        }
    }
    Err(sqlx::Error::Protocol("no free device login code".into()))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoginStatus {
    Pending,
    Approved,
    Expired,
}

pub async fn device_login_status(db: &Db, id: Uuid) -> Result<LoginStatus, sqlx::Error> {
    let mut conn = db.read().await?;
    let row: Option<(bool, bool)> = sqlx::query_as(
        "select approved_at is not null, expires_at > now() from auth.device_logins where id = $1",
    )
    .bind(id)
    .fetch_optional(&mut *conn)
    .await?;
    Ok(match row {
        Some((true, _)) => LoginStatus::Approved,
        Some((false, true)) => LoginStatus::Pending,
        _ => LoginStatus::Expired,
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Approve {
    Approved {
        endpoint_id: String,
        name: String,
        info: serde_json::Value,
    },
    NotFound,
    AlreadyEnrolled,
}

/// Approve a pending login as a device of `user_id`.
pub async fn approve_device_login(
    db: &Db,
    code: &str,
    user_id: Uuid,
    expires_at: Option<OffsetDateTime>,
) -> Result<Approve, sqlx::Error> {
    let Some(code) = normalize_code(code) else {
        return Ok(Approve::NotFound);
    };
    let mut conn = db.write().await?;
    let mut tx = conn.begin().await?;
    let row: Option<(Uuid, String, String, serde_json::Value)> = sqlx::query_as(
        "select id, endpoint_id, name, info from auth.device_logins \
         where code = $1 and approved_at is null and expires_at > now() for update",
    )
    .bind(&code)
    .fetch_optional(&mut *tx)
    .await?;
    let Some((id, endpoint_id, name, info)) = row else {
        return Ok(Approve::NotFound);
    };
    if !add_device_as(
        &mut tx,
        user_id,
        &endpoint_id,
        &name,
        expires_at,
        false,
        &info,
    )
    .await?
    {
        return Ok(Approve::AlreadyEnrolled);
    }
    sqlx::query(
        "update auth.device_logins set approved_by = $2, approved_at = now() where id = $1",
    )
    .bind(id)
    .bind(user_id)
    .execute(&mut *tx)
    .await?;
    emit_event(
        &mut *tx,
        "device.approved",
        &format!("user:{user_id}"),
        serde_json::json!({ "device": endpoint_id, "name": name }),
    )
    .await?;
    tx.commit().await?;
    Ok(Approve::Approved {
        endpoint_id,
        name,
        info,
    })
}

/// Enroll `endpoint_id` as a device of `user_id` outright, as a signed-in
/// browser does for the phone it shows a QR code to (a `pairing` key, §15.7).
/// False when the key is already a device's or a node's.
pub async fn enroll_device(
    db: &Db,
    user_id: Uuid,
    endpoint_id: &str,
    name: &str,
    expires_at: Option<OffsetDateTime>,
    pairing: bool,
    info: &serde_json::Value,
) -> Result<bool, sqlx::Error> {
    let mut conn = db.write().await?;
    let mut tx = conn.begin().await?;
    if !add_device_as(
        &mut tx,
        user_id,
        endpoint_id,
        name,
        expires_at,
        pairing,
        info,
    )
    .await?
    {
        return Ok(false);
    }
    emit_event(
        &mut *tx,
        "device.approved",
        &format!("user:{user_id}"),
        serde_json::json!({ "device": endpoint_id, "name": name }),
    )
    .await?;
    tx.commit().await?;
    Ok(true)
}

/// Record what one of `user_id`'s active devices now says about itself.
/// False if it isn't theirs, or is revoked or expired.
pub async fn update_device_info(
    db: &Db,
    user_id: Uuid,
    endpoint_id: &str,
    info: &serde_json::Value,
) -> Result<bool, sqlx::Error> {
    let mut conn = db.write().await?;
    let updated = sqlx::query(
        "update auth.devices d set info = $3 \
         where d.user_id = $1 and d.endpoint_id = $2 and not d.pairing and d.revoked_at is null \
         and (d.expires_at is null or d.expires_at > now())",
    )
    .bind(user_id)
    .bind(endpoint_id)
    .bind(info)
    .execute(&mut *conn)
    .await?
    .rows_affected();
    Ok(updated == 1)
}

/// Crockford base32 without I, L, O and U, so codes read aloud unambiguously.
const ALPHABET: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";
const CODE_LEN: usize = 6;

pub(crate) fn new_code() -> String {
    let bytes = Uuid::new_v4().into_bytes();
    bytes[..CODE_LEN]
        .iter()
        .map(|b| ALPHABET[(b & 31) as usize] as char)
        .collect()
}

pub(crate) fn display_code(code: &str) -> String {
    format!("{}-{}", &code[..3], &code[3..])
}

/// Accepts what people type: any case, dashes or spaces, and O/I/L for 0/1/1.
pub fn normalize_code(input: &str) -> Option<String> {
    let code: String = input
        .chars()
        .filter(|c| !matches!(c, '-' | ' '))
        .map(|c| match c.to_ascii_uppercase() {
            'O' => '0',
            'I' | 'L' => '1',
            c => c,
        })
        .collect();
    (code.len() == CODE_LEN && code.bytes().all(|b| ALPHABET.contains(&b))).then_some(code)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codes_survive_how_people_type_them() {
        for _ in 0..100 {
            let code = new_code();
            assert_eq!(
                normalize_code(&display_code(&code)).as_deref(),
                Some(code.as_str())
            );
            assert_eq!(
                normalize_code(&display_code(&code).to_lowercase()).as_deref(),
                Some(code.as_str())
            );
        }
        assert_eq!(normalize_code("kq7-4mz").as_deref(), Some("KQ74MZ"));
        assert_eq!(normalize_code("0Il-ABC").as_deref(), Some("011ABC"));
        assert_eq!(normalize_code("KQ7-4M"), None);
        assert_eq!(normalize_code("KQ7-4MU"), None);
    }
}
