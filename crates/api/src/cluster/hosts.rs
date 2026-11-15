//! Worker hosts (§2.3, §9.6): what the scheduler places machines on.

use anastro_api_types::Problem;
use anastro_api_types::machines::{
    DrainHost, Host, HostDrain, HostInventory, HostRebalance, HostState, MachineResources,
    RebalanceHosts, RebalanceMove, Unmovable,
};
use anastro_db::Db;
use anastro_db::machines as db;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::{Extension, Json};
use utoipa_axum::{router::OpenApiRouter, routes};
use uuid::Uuid;

use super::db as database;
use crate::auth::Principal;
use crate::{ApiError, AppState};

pub fn router() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(list_hosts))
        .routes(routes!(get_host))
        .routes(routes!(remove_host))
        .routes(routes!(admit_host))
        .routes(routes!(cordon_host))
        .routes(routes!(uncordon_host))
        .routes(routes!(drain_host))
        .routes(routes!(rebalance_hosts))
        .routes(routes!(get_rebalance))
}

pub(super) fn host(h: db::Host, converged_only: bool) -> Host {
    let inventory = h.inventory().map(|i| HostInventory {
        capabilities: i.capabilities,
        arch: i.arch,
        cpus: i.cpus,
        memory_bytes: i.memory_bytes,
        disk_bytes: i.disk_bytes,
        migration_group: i.migration_group,
        hypervisor: i.hypervisor,
        environments: i.environments,
    });
    let free = serde_json::from_value::<anastro_agent_proto::Resources>(h.free.clone())
        .ok()
        .map(|r| MachineResources {
            cpus: r.cpus,
            memory_bytes: r.memory_bytes,
            disk_bytes: r.disk_bytes,
        });
    Host {
        taints: h.effective_taints(converged_only),
        id: h.id,
        node: h.node,
        endpoint_id: h.endpoint_id,
        state: match h.state.as_str() {
            "ready" => HostState::Ready,
            "unreachable" => HostState::Unreachable,
            _ => HostState::Lost,
        },
        cordoned: h.cordoned,
        converged: h.controlplane,
        inventory,
        allocated: MachineResources {
            cpus: h.used_cpus as u32,
            memory_bytes: h.used_memory_bytes as u64,
            disk_bytes: h.used_disk_bytes as u64,
        },
        free,
        machines: h.machines as u32,
        hardware: None,
        last_heartbeat: h.last_heartbeat,
        registered_at: h.registered_at,
    }
}

/// A host by ID or by its node's name.
pub(super) async fn find(db: &Db, host: &str) -> Result<db::Host, ApiError> {
    let found = match host.parse::<Uuid>() {
        Ok(id) => db::get_host(db, id).await?,
        Err(_) => db::host_by_node(db, host).await?,
    };
    found.ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, format!("no host {host:?}")))
}

/// Every registered host agent, with what its machines take, and its
/// node's hardware in short: health and benchmark scores (§2.4).
#[utoipa::path(
    get,
    path = "/v1/hosts",
    tag = "hosts",
    operation_id = "list_hosts",
    extensions(("x-roles" = json!(["cluster:viewer"]))),
    responses((status = 200, body = Vec<Host>))
)]
async fn list_hosts(State(state): State<AppState>) -> Result<Json<Vec<Host>>, ApiError> {
    let db = database(&state)?;
    let single = db::converged_only(db).await?;
    let mut hardware = super::hardware::summaries(db).await?;
    Ok(Json(
        db::list_hosts(db)
            .await?
            .into_iter()
            .map(|h| {
                let mut h = host(h, single);
                h.hardware = hardware.remove(&h.node);
                h
            })
            .collect(),
    ))
}

#[utoipa::path(
    get,
    path = "/v1/hosts/{host}",
    tag = "hosts",
    operation_id = "get_host",
    extensions(("x-roles" = json!(["cluster:viewer"]))),
    params(("host" = String, Path, description = "Host ID or node name")),
    responses((status = 200, body = Host), (status = 404, body = Problem))
)]
async fn get_host(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<Host>, ApiError> {
    let db = database(&state)?;
    let mut h = host(find(db, &id).await?, db::converged_only(db).await?);
    h.hardware = super::hardware::summaries(db).await?.remove(&h.node);
    Ok(Json(h))
}

/// Cordon a host: it carries `draining:NoSchedule`, so no new machine lands
/// on it and no stopped one resumes on it (§9.6). Its running machines stay.
#[utoipa::path(
    post,
    path = "/v1/hosts/{host}/cordon",
    tag = "hosts",
    operation_id = "cordon_host",
    extensions(("x-roles" = json!(["cluster:operator"]))),
    params(("host" = String, Path, description = "Host ID or node name")),
    responses((status = 200, body = Host), (status = 404, body = Problem))
)]
async fn cordon_host(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Path(id): Path<String>,
) -> Result<Json<Host>, ApiError> {
    set_cordon(&state, &principal, &id, true).await
}

#[utoipa::path(
    post,
    path = "/v1/hosts/{host}/uncordon",
    tag = "hosts",
    operation_id = "uncordon_host",
    extensions(("x-roles" = json!(["cluster:operator"]))),
    params(("host" = String, Path, description = "Host ID or node name")),
    responses((status = 200, body = Host), (status = 404, body = Problem))
)]
async fn uncordon_host(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Path(id): Path<String>,
) -> Result<Json<Host>, ApiError> {
    set_cordon(&state, &principal, &id, false).await
}

/// Drain a host (§9.6): cordon it, and move each machine it runs to another
/// host: live (each keeps running until a host in its migration group has
/// room for it, `parallel` at a time, and carries on there), or with
/// `graceful`, checkpointed and booted there from its head (§13.7). A live
/// move that fails twice holds the drain, as does a machine without a
/// workspace; nothing is stopped unless `allow_stop` (or `on_no_capacity =
/// "stop"`) says so: then it moves gracefully, or is stopped if no host has
/// room for it. Idempotent: ask again to see how far it got; the host is
/// drained when nothing is left in either list.
#[utoipa::path(
    post,
    path = "/v1/hosts/{host}/drain",
    tag = "hosts",
    operation_id = "drain_host",
    extensions(("x-roles" = json!(["cluster:operator"]))),
    params(("host" = String, Path, description = "Host ID or node name")),
    request_body(content = Option<DrainHost>, description = "Default: live, stopping nothing"),
    responses((status = 200, body = HostDrain), (status = 404, body = Problem))
)]
async fn drain_host(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Path(id): Path<String>,
    body: Option<Json<DrainHost>>,
) -> Result<Json<HostDrain>, ApiError> {
    let db = database(&state)?;
    let h = find(db, &id).await?;
    let req = body.map(|Json(b)| b).unwrap_or_default();
    let opts = db::MoveOptions {
        to: None,
        graceful: req.graceful,
        allow_stop: req.allow_stop,
    };
    let (moving, stuck) = db::drain(db, h.id, opts, &principal.subject()).await?;
    Ok(Json(HostDrain {
        host: host(
            find(db, &h.id.to_string()).await?,
            db::converged_only(db).await?,
        ),
        moving: moving.into_iter().map(super::machines::machine).collect(),
        unmovable: stuck
            .into_iter()
            .map(|u| Unmovable {
                machine: u.machine.id,
                name: u.machine.name,
                reason: u.why,
            })
            .collect(),
    }))
}

/// Rebalance the hosts (§9.6): `schedd` live-moves machines, `parallel` at
/// a time per host, until no host's load (the memory of the machines it
/// runs, as a share of its own) is more than one machine's share above its
/// migration group's mean. Only machines with a workspace and no bash call
/// under way move, each at most once, within the rules of any live move.
/// One rebalance at a time: asking while one is under way reports on it.
#[utoipa::path(
    post,
    path = "/v1/hosts/rebalance",
    tag = "hosts",
    operation_id = "rebalance_hosts",
    extensions(("x-roles" = json!(["cluster:operator"]))),
    request_body(content = Option<RebalanceHosts>, description = "Default: an operator's, which always runs"),
    responses((status = 200, body = HostRebalance))
)]
async fn rebalance_hosts(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    body: Option<Json<RebalanceHosts>>,
) -> Result<Json<HostRebalance>, ApiError> {
    let db = database(&state)?;
    let req = body.map(|Json(b)| b).unwrap_or_default();
    let r = db::request_rebalance(db, req.after_rollout, &principal.subject()).await?;
    Ok(Json(rebalance(db, r).await?))
}

/// How far a rebalance got.
#[utoipa::path(
    get,
    path = "/v1/hosts/rebalance/{id}",
    tag = "hosts",
    operation_id = "get_rebalance",
    extensions(("x-roles" = json!(["cluster:viewer"]))),
    params(("id" = Uuid, Path, description = "The rebalance's ID")),
    responses((status = 200, body = HostRebalance), (status = 404, body = Problem))
)]
async fn get_rebalance(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
) -> Result<Json<HostRebalance>, ApiError> {
    let db = database(&state)?;
    let r = db::get_rebalance(db, id)
        .await?
        .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, format!("no rebalance {id}")))?;
    Ok(Json(rebalance(db, r).await?))
}

async fn rebalance(db: &Db, r: db::Rebalance) -> Result<HostRebalance, ApiError> {
    #[derive(serde::Deserialize)]
    struct Planned {
        machine: Uuid,
        name: String,
        from_node: String,
        to_node: String,
        memory_bytes: i64,
    }
    let planned = serde_json::from_value::<Vec<Planned>>(r.planned)
        .unwrap_or_default()
        .into_iter()
        .map(|p| RebalanceMove {
            machine: p.machine,
            name: p.name,
            from: p.from_node,
            to: p.to_node,
            memory_bytes: p.memory_bytes.max(0) as u64,
            reason: None,
        })
        .collect();
    let (mut moving, mut moved, mut skipped) = (Vec::new(), Vec::new(), Vec::new());
    for m in db::rebalance_moves(db, r.id).await? {
        let out = match m.state.as_str() {
            "moving" => &mut moving,
            "moved" => &mut moved,
            _ => &mut skipped,
        };
        out.push(RebalanceMove {
            machine: m.machine_id,
            name: m.name,
            from: m.from_node,
            to: m.to_node,
            memory_bytes: m.memory_bytes.max(0) as u64,
            reason: m.why,
        });
    }
    Ok(HostRebalance {
        id: r.id,
        after_rollout: r.after_rollout,
        requested_at: r.requested_at,
        finished_at: r.finished_at,
        note: r.note,
        planned,
        moving,
        moved,
        skipped,
    })
}

async fn set_cordon(
    state: &AppState,
    principal: &Principal,
    id: &str,
    cordoned: bool,
) -> Result<Json<Host>, ApiError> {
    let db = database(state)?;
    let h = find(db, id).await?;
    db::cordon(db, h.id, cordoned, &principal.subject()).await?;
    Ok(Json(host(
        find(db, &h.id.to_string()).await?,
        db::converged_only(db).await?,
    )))
}

/// Remove a drained worker and revoke its agent enrollment. Does not remove a
/// control-plane node from etcd, Patroni or the cluster config.
#[utoipa::path(delete, path = "/v1/hosts/{host}", tag = "hosts", operation_id = "remove_host",
    extensions(("x-roles" = json!(["cluster:admin"]))),
    params(("host" = String, Path)), request_body = Option<anastro_api_types::machines::RemoveHost>,
    responses((status = 204), (status = 409, body = Problem), (status = 404, body = Problem)))]
async fn remove_host(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Path(id): Path<String>,
    body: Option<Json<anastro_api_types::machines::RemoveHost>>,
) -> Result<StatusCode, ApiError> {
    let db = database(&state)?;
    let h = find(db, &id).await?;
    db::remove_host(
        db,
        h.id,
        body.map(|b| b.0.detach_stopped).unwrap_or(false),
        &principal.subject(),
    )
    .await?
    .map_err(|why| ApiError::new(StatusCode::CONFLICT, why))?;
    Ok(StatusCode::NO_CONTENT)
}

/// Allow a previously removed worker to register from its configured node again.
#[utoipa::path(post, path = "/v1/hosts/enrollments/{node}", tag = "hosts", operation_id = "admit_host",
    extensions(("x-roles" = json!(["cluster:admin"]))), params(("node" = String, Path)),
    responses((status = 204), (status = 404, body = Problem)))]
async fn admit_host(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Path(node): Path<String>,
) -> Result<StatusCode, ApiError> {
    if !db::admit_host(database(&state)?, &node, &principal.subject()).await? {
        return Err(ApiError::new(
            StatusCode::NOT_FOUND,
            "no removed worker with that node name",
        ));
    }
    Ok(StatusCode::NO_CONTENT)
}
