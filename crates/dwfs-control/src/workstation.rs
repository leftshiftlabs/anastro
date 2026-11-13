//! Short-lived workstation reservations, independent of a host's workspace grants.
use crate::catalog::{Error, Result};
use sqlx::PgConnection;
use time::OffsetDateTime;
use uuid::Uuid;

/// Current project edit permission, checked for every lease operation as well as renewal.
/// A reservation never confers access after the acting user's membership is revoked.
pub async fn expiry(conn: &mut PgConnection, id: Uuid, runner: &str) -> Result<OffsetDateTime> {
    sqlx::query_scalar(
        "select r.expires_at from dwfs.workstation_mounts r \
         join machines.machines m on m.id=r.machine_id and m.branch_id=r.branch_id \
         join auth.projects p on p.id=m.project_id join auth.users u on u.id=r.user_id \
         join auth.devices d on d.user_id=u.id and d.endpoint_id=r.runner \
         where r.id=$1 and r.runner=$2 and r.expires_at>now() and u.disabled_at is null \
           and d.revoked_at is null and (d.expires_at is null or d.expires_at>now()) and not d.pairing \
           and m.desired_state='stopped' and m.state <> 'destroyed' \
           and (exists(select from auth.org_members o where o.org_id=p.org_id and o.user_id=u.id and o.role in ('owner','admin')) \
             or exists(select from auth.project_members pm where pm.project_id=p.id and pm.user_id=u.id and pm.role in ('owner','editor')))"
    ).bind(id).bind(runner).fetch_optional(conn).await?
     .ok_or_else(|| Error::Forbidden("workstation reservation expired or access was revoked".into()))
}

/// A live reservation excludes all other runners, including a previously assigned host.
/// Caller holds the branch lock, shared with machine state transitions.
pub async fn acquire(
    conn: &mut PgConnection,
    branch: Uuid,
    runner: &str,
) -> Result<Option<(Uuid, OffsetDateTime)>> {
    let row: Option<(Uuid, String, String)> = sqlx::query_as(
        "select r.id,r.runner,m.state from dwfs.workstation_mounts r \
         join machines.machines m on m.id=r.machine_id and m.branch_id=r.branch_id \
         where r.branch_id=$1 and (r.expires_at>now() or (r.closed_at is null and exists(select from dwfs.leases where workstation_mount_id=r.id)))",
    )
    .bind(branch)
    .fetch_optional(&mut *conn)
    .await?;
    let Some((id, owner, state)) = row else {
        return Ok(None);
    };
    if owner != runner {
        return Err(Error::Conflict(
            "workspace is reserved by a workstation".into(),
        ));
    }
    if state != "stopped" {
        return Err(Error::Conflict("waiting for the machine to stop".into()));
    }
    let durable: bool = sqlx::query_scalar(
        "select b.head is null or s.portable_at is not null or coalesce((select runner from dwfs.leases where branch_id=b.id and mode='rw' order by epoch desc limit 1)=$2,false) from dwfs.branches b left join dwfs.snapshots s on s.id=b.head where b.id=$1"
    ).bind(branch).bind(runner).fetch_one(&mut *conn).await?;
    if !durable {
        return Err(Error::Conflict(
            "waiting for the previous writer's head to become Portable".into(),
        ));
    }
    Ok(Some((id, expiry(conn, id, runner).await?)))
}

pub async fn lease_expiry(
    conn: &mut PgConnection,
    lease: Uuid,
    runner: &str,
) -> Result<Option<OffsetDateTime>> {
    let id: Option<Uuid> =
        sqlx::query_scalar("select workstation_mount_id from dwfs.leases where id=$1")
            .bind(lease)
            .fetch_one(&mut *conn)
            .await?;
    match id {
        Some(id) => expiry(conn, id, runner).await.map(Some),
        None => Ok(None),
    }
}
