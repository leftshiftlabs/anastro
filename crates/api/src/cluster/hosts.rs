//! Worker hosts (§2.3, §9.6): what the scheduler places machines on.

use anastro_api_types::Problem;
use anastro_api_types::machines::{
    DrainHost, Host, HostDrain, HostInventory, HostState, MachineResources, Unmovable,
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
        .routes(routes!(cordon_host))
        .routes(routes!(uncordon_host))
        .routes(routes!(drain_host))
}

pub(super) fn host(h: db::Host, single_node: bool) -> Host {
    let inventory = h.inventory().map(|i| HostInventory {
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
        taints: h.effective_taints(single_node),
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

/// Every registered host agent, with what its machines take.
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
    let single = db::single_node(db).await?;
    Ok(Json(
        db::list_hosts(db)
            .await?
            .into_iter()
            .map(|h| host(h, single))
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
    Ok(Json(host(find(db, &id).await?, db::single_node(db).await?)))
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
            db::single_node(db).await?,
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
        db::single_node(db).await?,
    )))
}
