//! Users, devices and node identities (`auth` schema, §18).

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use sqlx::{Postgres, Transaction};
use time::OffsetDateTime;
use uuid::Uuid;

use crate::{Db, emit_event};

pub const CLUSTER_ROLES: [&str; 3] = ["cluster:admin", "cluster:operator", "cluster:viewer"];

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
    /// An enrolled host agent (§11.4): the `agent` role on `anastro/agent/1`,
    /// a runner on `dwfs/1`, and no role on the node or cluster API.
    Host {
        id: Uuid,
        node: String,
    },
    /// An invite's or recovery link's key (§18.3), live until it's used or
    /// expires: it only redeems itself.
    Enrollment {
        id: Uuid,
    },
    /// A live API key (§18.4): who it acts as is looked up by its ID, with
    /// the projects and scopes that narrow it. It has no node API role.
    ApiKey {
        id: Uuid,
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
    let enrollment: Option<(Uuid,)> = sqlx::query_as(
        "select id from auth.enrollments where endpoint_id = $1 and used_at is null and expires_at > now()",
    )
    .bind(endpoint_id)
    .fetch_optional(&mut *conn)
    .await?;
    if let Some((id,)) = enrollment {
        return Ok(Some(Identity::Enrollment { id }));
    }
    if let Some(id) = crate::api_keys::by_endpoint(&mut conn, endpoint_id).await? {
        return Ok(Some(Identity::ApiKey { id }));
    }
    let user: Option<(Uuid, String, Option<String>, bool)> = sqlx::query_as(concat!(
        "select u.id, u.name, u.cluster_role, d.pairing from auth.devices d join auth.users u on u.id = d.user_id \
         where d.endpoint_id = $1 and ",
        active_device!()
    ))
    .bind(endpoint_id)
    .fetch_optional(&mut *conn)
    .await?;
    if let Some((id, name, cluster_role, pairing)) = user {
        return Ok(Some(Identity::User {
            id,
            name,
            cluster_role,
            device: device_name_for(endpoint_id, pairing),
        }));
    }
    let host: Option<(Uuid, String)> =
        sqlx::query_as("select id, node from machines.hosts where endpoint_id = $1")
            .bind(endpoint_id)
            .fetch_optional(&mut *conn)
            .await?;
    Ok(host.map(|(id, node)| Identity::Host { id, node }))
}

/// Every endpoint allowed past the iroh handshake and the relays, and who it
/// is (§11.4): nodes, active devices, registered host agents, live API keys,
/// and the keys of live invites and recovery links.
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
    let enrollments: Vec<(String, Uuid)> = sqlx::query_as(
        "select endpoint_id, id from auth.enrollments \
         where endpoint_id is not null and used_at is null and expires_at > now()",
    )
    .fetch_all(&mut *conn)
    .await?;
    let keys = crate::api_keys::live_endpoints(&mut conn).await?;
    let mut out = BTreeMap::new();
    for (endpoint_id, id) in keys {
        out.insert(endpoint_id, Identity::ApiKey { id });
    }
    for (endpoint_id, id) in enrollments {
        out.insert(endpoint_id, Identity::Enrollment { id });
    }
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
    // A new key is a reinstalled node, maybe of another release: it says
    // again what it reads once it's up (§18.8).
    sqlx::query("delete from integrations.seal_readers where node = $1")
        .bind(name)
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

/// [`add_device`], with what the device says about itself.
pub async fn add_device_with_info(
    tx: &mut Transaction<'_, Postgres>,
    user_id: Uuid,
    endpoint_id: &str,
    name: &str,
    info: &serde_json::Value,
) -> Result<bool, sqlx::Error> {
    add_device_as(tx, user_id, endpoint_id, name, None, false, info).await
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

/// Refuse every API key and token of `user`'s issued until now (§18.4):
/// their keys, personal inference tokens, and the thread and machine tokens
/// acting as them. Devices stay; whoever holds a token legitimately gets a
/// new one.
pub async fn revoke_user_tokens(db: &Db, user_id: Uuid, by: &str) -> Result<bool, sqlx::Error> {
    let mut conn = db.write().await?;
    let mut tx = conn.begin().await?;
    let revoked = sqlx::query(
        "update auth.users set revoked_before = greatest(revoked_before, now()) where id = $1",
    )
    .bind(user_id)
    .execute(&mut *tx)
    .await?
    .rows_affected()
        == 1;
    if revoked {
        emit_event(
            &mut *tx,
            "user.tokens_revoked",
            &format!("user:{user_id}"),
            serde_json::json!({ "user": user_id, "by": by }),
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

/// A user, as cluster admins see them (§18.1).
#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct User {
    pub id: Uuid,
    pub name: String,
    pub email: Option<String>,
    pub cluster_role: Option<String>,
    pub disabled_at: Option<OffsetDateTime>,
    pub created_at: OffsetDateTime,
}

macro_rules! user_cols {
    () => {
        "id, name, email, cluster_role, disabled_at, created_at"
    };
}

/// Every user, by name; with `disabled`, only the disabled or only the
/// enabled ones.
pub async fn list_users(db: &Db, disabled: Option<bool>) -> Result<Vec<User>, sqlx::Error> {
    let mut conn = db.read().await?;
    sqlx::query_as(concat!(
        "select ",
        user_cols!(),
        " from auth.users where $1::bool is null or (disabled_at is not null) = $1 order by name"
    ))
    .bind(disabled)
    .fetch_all(&mut *conn)
    .await
}

/// What disabling, enabling or changing a user's cluster role came to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UserChange {
    Changed(User),
    Unchanged(User),
    NotFound,
    /// Admins don't disable themselves.
    Yourself,
    /// The cluster would be left without an enabled `cluster:admin`.
    LastAdmin,
    /// Whoever asked is no longer an enabled cluster admin.
    NotAdmin,
}

/// Lock every enabled cluster admin, and the user being changed, so two
/// admins disabling or demoting each other at once can't leave the cluster
/// with none. The admins and the user, or None if `by` isn't an admin.
async fn lock_for_change(
    tx: &mut Transaction<'_, Postgres>,
    user: Uuid,
    by: Uuid,
) -> Result<Option<(Vec<Uuid>, Option<User>)>, sqlx::Error> {
    let admins: Vec<Uuid> = sqlx::query_scalar(
        "select id from auth.users where cluster_role = 'cluster:admin' and disabled_at is null \
         order by id for update",
    )
    .fetch_all(&mut **tx)
    .await?;
    if !admins.contains(&by) {
        return Ok(None);
    }
    let current = sqlx::query_as(concat!(
        "select ",
        user_cols!(),
        " from auth.users where id = $1 for update"
    ))
    .bind(user)
    .fetch_optional(&mut **tx)
    .await?;
    Ok(Some((admins, current)))
}

/// Disable `user`, or enable them again, as cluster admin `by`. A disabled
/// user keeps their history, devices and keys, but none of them
/// authenticates, and their threads are fenced (migration 0055).
pub async fn set_user_disabled(
    db: &Db,
    user: Uuid,
    disabled: bool,
    by: Uuid,
) -> Result<UserChange, sqlx::Error> {
    let mut conn = db.write().await?;
    let mut tx = conn.begin().await?;
    let Some((admins, current)) = lock_for_change(&mut tx, user, by).await? else {
        return Ok(UserChange::NotAdmin);
    };
    let Some(current) = current else {
        return Ok(UserChange::NotFound);
    };
    if current.disabled_at.is_some() == disabled {
        return Ok(UserChange::Unchanged(current));
    }
    if disabled && user == by {
        return Ok(UserChange::Yourself);
    }
    if disabled && admins == [user] {
        return Ok(UserChange::LastAdmin);
    }
    let changed: User = sqlx::query_as(concat!(
        "update auth.users set disabled_at = case when $2 then now() end where id = $1 returning ",
        user_cols!()
    ))
    .bind(user)
    .bind(disabled)
    .fetch_one(&mut *tx)
    .await?;
    emit_event(
        &mut *tx,
        if disabled {
            "user.disabled"
        } else {
            "user.enabled"
        },
        &format!("user:{user}"),
        serde_json::json!({ "user": user, "name": changed.name, "by": format!("user:{by}") }),
    )
    .await?;
    tx.commit().await?;
    Ok(UserChange::Changed(changed))
}

/// Give `user` a cluster role, or take theirs away (`None`), as cluster
/// admin `by`. The cluster keeps an enabled `cluster:admin`.
pub async fn set_cluster_role(
    db: &Db,
    user: Uuid,
    role: Option<&str>,
    by: Uuid,
) -> Result<UserChange, sqlx::Error> {
    let mut conn = db.write().await?;
    let mut tx = conn.begin().await?;
    let Some((admins, current)) = lock_for_change(&mut tx, user, by).await? else {
        return Ok(UserChange::NotAdmin);
    };
    let Some(current) = current else {
        return Ok(UserChange::NotFound);
    };
    if current.cluster_role.as_deref() == role {
        return Ok(UserChange::Unchanged(current));
    }
    if admins == [user] {
        return Ok(UserChange::LastAdmin);
    }
    let changed: User = sqlx::query_as(concat!(
        "update auth.users set cluster_role = $2 where id = $1 returning ",
        user_cols!()
    ))
    .bind(user)
    .bind(role)
    .fetch_one(&mut *tx)
    .await?;
    emit_event(
        &mut *tx,
        "user.cluster_role_changed",
        &format!("user:{user}"),
        serde_json::json!({
            "user": user,
            "name": changed.name,
            "role": role,
            "from": current.cluster_role,
            "by": format!("user:{by}"),
        }),
    )
    .await?;
    tx.commit().await?;
    Ok(UserChange::Changed(changed))
}
