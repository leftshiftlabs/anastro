//! Machines (§14.1–§14.4, §14.8, §15.5): create, list, spin down, resume,
//! destroy, attach and detach. `apid` records what's asked for; `schedd`
//! places machines and the host agents converge on it (§6.6).

use anastro_agent_proto as proto;
use anastro_api_types::Problem;
use anastro_api_types::machines::{
    AttachMachine, CreateMachine, Creator, CreatorKind, DesiredMachineState, Environment, Machine,
    MachineQuery, MachineResources, MachineState,
};
use anastro_db::Db;
use anastro_db::machines::{self as db, Created, Filter, NewMachine, Request, Transition};
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::{Extension, Json};
use utoipa_axum::{router::OpenApiRouter, routes};
use uuid::Uuid;

use super::access::{self, ProjectRole};
use super::db as database;
use crate::auth::Principal;
use crate::{ApiError, AppState};

const GIB: u64 = 1 << 30;
const DEFAULT_CPUS: u32 = 2;
const DEFAULT_MEMORY: u64 = 4 * GIB;
const DEFAULT_DISK: u64 = 20 * GIB;

pub fn router() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(create_machine, list_machines))
        .routes(routes!(get_machine, destroy_machine))
        .routes(routes!(spin_down_machine))
        .routes(routes!(resume_machine))
        .routes(routes!(attach_machine))
        .routes(routes!(detach_machine))
        .merge(super::exec::router())
        .merge(super::terminal::router())
        .merge(super::hosts::router())
}

pub(super) fn machine(m: db::Machine) -> Machine {
    let environment = match serde_json::from_value(m.environment) {
        Ok(proto::Environment::Nix { flake }) => Environment::Nix { flake },
        _ => Environment::Base,
    };
    Machine {
        id: m.id,
        project: m.project_id,
        name: m.name,
        state: state(&m.state),
        desired_state: match m.desired_state.as_str() {
            "running" => DesiredMachineState::Running,
            "stopped" => DesiredMachineState::Stopped,
            _ => DesiredMachineState::Destroyed,
        },
        generation: m.generation as u64,
        host: m.host_id,
        node: m.host_node,
        environment,
        resources: MachineResources {
            cpus: m.cpus as u32,
            memory_bytes: m.memory_bytes as u64,
            disk_bytes: m.disk_bytes as u64,
        },
        thread: m.thread_id,
        owner: m.owner_id,
        created_by: Creator {
            kind: match m.creator_kind.as_str() {
                "thread" => CreatorKind::Thread,
                "service_account" => CreatorKind::ServiceAccount,
                _ => CreatorKind::User,
            },
            id: m.creator_id,
        },
        ip: m.ip,
        error: m.error,
        last_activity: m.last_activity,
        running_since: m.running_since,
        created_at: m.created_at,
        updated_at: m.updated_at,
    }
}

pub(super) fn state(s: &str) -> MachineState {
    match s {
        "pending" => MachineState::Pending,
        "starting" => MachineState::Starting,
        "running" => MachineState::Running,
        "stopping" => MachineState::Stopping,
        "stopped" => MachineState::Stopped,
        "failed" => MachineState::Failed,
        "destroying" => MachineState::Destroying,
        _ => MachineState::Destroyed,
    }
}

fn state_name(s: MachineState) -> &'static str {
    match s {
        MachineState::Pending => "pending",
        MachineState::Starting => "starting",
        MachineState::Running => "running",
        MachineState::Stopping => "stopping",
        MachineState::Stopped => "stopped",
        MachineState::Failed => "failed",
        MachineState::Destroying => "destroying",
        MachineState::Destroyed => "destroyed",
    }
}

/// The machine, if the caller holds at least `min` in its project.
pub(super) async fn authorized(
    db: &Db,
    principal: &Principal,
    id: Uuid,
    min: ProjectRole,
    what: &str,
) -> Result<(db::Machine, ProjectRole), ApiError> {
    let not_found = || ApiError::new(StatusCode::NOT_FOUND, "no such machine");
    let m = db::get(db, id).await?.ok_or_else(not_found)?;
    let role = access::require(db, principal, m.project_id, min, what).await?;
    Ok((m, role))
}

fn valid_name(name: &str) -> bool {
    let b = name.as_bytes();
    (1..=63).contains(&b.len())
        && b.iter()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'-')
        && b[0] != b'-'
        && b[b.len() - 1] != b'-'
}

fn bad(detail: impl Into<String>) -> ApiError {
    ApiError::new(StatusCode::BAD_REQUEST, detail)
}

fn transition(t: Transition) -> Result<Json<Machine>, ApiError> {
    match t {
        Transition::Changed(m) | Transition::Unchanged(m) => Ok(Json(machine(*m))),
        Transition::Conflict(why) => Err(ApiError::new(StatusCode::CONFLICT, why)),
        Transition::NotFound => Err(ApiError::new(StatusCode::NOT_FOUND, "no such machine")),
    }
}

/// Create a machine in a project, running, and optionally attached to a
/// thread. It starts once `schedd` places it on a host.
#[utoipa::path(
    post,
    path = "/v1/machines",
    tag = "machines",
    operation_id = "create_machine",
    extensions(("x-roles" = json!(["authenticated"]))),
    request_body = CreateMachine,
    responses(
        (status = 201, body = Machine),
        (status = 400, body = Problem),
        (status = 404, description = "No such project, or not yours", body = Problem),
        (status = 409, description = "The name is taken in the project", body = Problem),
    )
)]
async fn create_machine(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Json(req): Json<CreateMachine>,
) -> Result<(StatusCode, Json<Machine>), ApiError> {
    let db = database(&state)?;
    access::require(
        db,
        &principal,
        req.project,
        ProjectRole::Editor,
        "create machines",
    )
    .await?;
    let Principal::User { id: user, .. } = &principal else {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "only users create machines",
        ));
    };
    if let Some(name) = &req.name
        && !valid_name(name)
    {
        return Err(bad(
            "name must be 1-63 lowercase letters, digits and dashes, not starting or ending with a dash",
        ));
    }
    let cpus = req.cpus.unwrap_or(DEFAULT_CPUS);
    let memory_bytes = req.memory_bytes.unwrap_or(DEFAULT_MEMORY);
    let disk_bytes = req.disk_bytes.unwrap_or(DEFAULT_DISK);
    if !(1..=256).contains(&cpus) {
        return Err(bad("cpus must be 1-256"));
    }
    if memory_bytes < 256 << 20 || memory_bytes > (i64::MAX as u64) {
        return Err(bad("memory_bytes must be at least 256 MiB"));
    }
    if disk_bytes < GIB || disk_bytes > (i64::MAX as u64) {
        return Err(bad("disk_bytes must be at least 1 GiB"));
    }
    let environment = match req.environment.unwrap_or(Environment::Base) {
        Environment::Base => proto::Environment::Base,
        Environment::Nix { flake } if !flake.trim().is_empty() => proto::Environment::Nix { flake },
        Environment::Nix { .. } => return Err(bad("a nix environment needs a flake")),
    };
    let created = db::create(
        db,
        NewMachine {
            project_id: req.project,
            name: req.name,
            owner_id: *user,
            creator_kind: "user",
            creator_id: *user,
            thread_id: req.thread,
            environment,
            cpus,
            memory_bytes,
            disk_bytes,
            env: req.env,
            tolerations: req.tolerations,
        },
        &principal.subject(),
    )
    .await?;
    match created {
        Created::Created(m) => Ok((StatusCode::CREATED, Json(machine(*m)))),
        Created::NameTaken => Err(ApiError::new(
            StatusCode::CONFLICT,
            "a machine with that name exists in the project",
        )),
    }
}

/// Machines in the projects you can see (§14.4), oldest first.
#[utoipa::path(
    get,
    path = "/v1/machines",
    tag = "machines",
    operation_id = "list_machines",
    extensions(("x-roles" = json!(["authenticated"]))),
    params(MachineQuery),
    responses((status = 200, body = Vec<Machine>), (status = 404, body = Problem))
)]
async fn list_machines(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Query(q): Query<MachineQuery>,
) -> Result<Json<Vec<Machine>>, ApiError> {
    let db = database(&state)?;
    let projects = match q.project {
        Some(p) => {
            access::require(db, &principal, p, ProjectRole::Viewer, "list its machines").await?;
            vec![p]
        }
        None => access::visible_projects(db, &principal).await?,
    };
    let filter = Filter {
        projects,
        state: q.state.map(|s| state_name(s).to_owned()),
        attached: q.attached,
        thread: q.thread,
        destroyed: q.state == Some(MachineState::Destroyed),
    };
    Ok(Json(
        db::list(db, &filter)
            .await?
            .into_iter()
            .map(machine)
            .collect(),
    ))
}

#[utoipa::path(
    get,
    path = "/v1/machines/{id}",
    tag = "machines",
    operation_id = "get_machine",
    extensions(("x-roles" = json!(["authenticated"]))),
    params(("id" = Uuid, Path)),
    responses((status = 200, body = Machine), (status = 404, body = Problem))
)]
async fn get_machine(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Path(id): Path<Uuid>,
) -> Result<Json<Machine>, ApiError> {
    let db = database(&state)?;
    let (m, _) = authorized(db, &principal, id, ProjectRole::Viewer, "see it").await?;
    Ok(Json(machine(m)))
}

/// Destroy a machine and its disk. Its host tears it down at its next
/// heartbeat. TODO(§14.2): take a final checkpoint first.
#[utoipa::path(
    delete,
    path = "/v1/machines/{id}",
    tag = "machines",
    operation_id = "destroy_machine",
    extensions(("x-roles" = json!(["authenticated"]))),
    params(("id" = Uuid, Path)),
    responses((status = 200, body = Machine), (status = 404, body = Problem))
)]
async fn destroy_machine(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Path(id): Path<Uuid>,
) -> Result<Json<Machine>, ApiError> {
    lifecycle(&state, &principal, id, Request::Destroy, "destroy it").await
}

/// Stop a machine and release its compute; it stays attached and resumes on
/// next use (§14.2). Until checkpoints exist its disk stays on its host, so
/// it resumes there.
#[utoipa::path(
    post,
    path = "/v1/machines/{id}/spin-down",
    tag = "machines",
    operation_id = "spin_down_machine",
    extensions(("x-roles" = json!(["authenticated"]))),
    params(("id" = Uuid, Path)),
    responses((status = 200, body = Machine), (status = 404, body = Problem), (status = 409, body = Problem))
)]
async fn spin_down_machine(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Path(id): Path<Uuid>,
) -> Result<Json<Machine>, ApiError> {
    lifecycle(&state, &principal, id, Request::SpinDown, "spin it down").await
}

/// Start a stopped or failed machine again.
#[utoipa::path(
    post,
    path = "/v1/machines/{id}/resume",
    tag = "machines",
    operation_id = "resume_machine",
    extensions(("x-roles" = json!(["authenticated"]))),
    params(("id" = Uuid, Path)),
    responses((status = 200, body = Machine), (status = 404, body = Problem), (status = 409, body = Problem))
)]
async fn resume_machine(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Path(id): Path<Uuid>,
) -> Result<Json<Machine>, ApiError> {
    lifecycle(&state, &principal, id, Request::Resume, "resume it").await
}

async fn lifecycle(
    state: &AppState,
    principal: &Principal,
    id: Uuid,
    req: Request,
    what: &str,
) -> Result<Json<Machine>, ApiError> {
    let db = database(state)?;
    authorized(db, principal, id, ProjectRole::Editor, what).await?;
    transition(db::request(db, id, req, &principal.subject()).await?)
}

/// Hand a machine to a thread (§14.3). One held by another thread moves only
/// with `force`, by a project owner.
#[utoipa::path(
    post,
    path = "/v1/machines/{id}/attach",
    tag = "machines",
    operation_id = "attach_machine",
    extensions(("x-roles" = json!(["authenticated"]))),
    params(("id" = Uuid, Path)),
    request_body = AttachMachine,
    responses((status = 200, body = Machine), (status = 404, body = Problem), (status = 409, body = Problem))
)]
async fn attach_machine(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Path(id): Path<Uuid>,
    Json(req): Json<AttachMachine>,
) -> Result<Json<Machine>, ApiError> {
    let db = database(&state)?;
    let (_, role) = authorized(db, &principal, id, ProjectRole::Editor, "attach it").await?;
    if req.force && role < ProjectRole::Owner {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "only project owners take a machine from another thread",
        ));
    }
    transition(db::attach(db, id, req.thread, req.force, &principal.subject()).await?)
}

/// Let go of a machine; it keeps running until it's spun down (§14.2).
#[utoipa::path(
    post,
    path = "/v1/machines/{id}/detach",
    tag = "machines",
    operation_id = "detach_machine",
    extensions(("x-roles" = json!(["authenticated"]))),
    params(("id" = Uuid, Path)),
    responses((status = 200, body = Machine), (status = 404, body = Problem))
)]
async fn detach_machine(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Path(id): Path<Uuid>,
) -> Result<Json<Machine>, ApiError> {
    let db = database(&state)?;
    authorized(db, &principal, id, ProjectRole::Editor, "detach it").await?;
    transition(db::detach(db, id, &principal.subject()).await?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names() {
        for ok in ["a", "auth-repro", "m1", &"a".repeat(63)] {
            assert!(valid_name(ok), "{ok}");
        }
        for bad in ["", "-a", "a-", "A", "a_b", "a b", &"a".repeat(64)] {
            assert!(!valid_name(bad), "{bad}");
        }
    }
}
