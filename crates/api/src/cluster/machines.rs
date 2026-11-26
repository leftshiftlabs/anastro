//! Machines (§14.1–§14.4, §14.8, §15.5): create, list, spin down, resume,
//! destroy, attach and detach; checkpoints, history and restores of their
//! workspaces (§13.11). `apid` records what's asked for; `schedd` places
//! machines and the host agents converge on it (§6.6).
//!
//! A machine resolves to its project, whose roles decide (`x-resource`,
//! §18.5). Thread tokens act as their acting-as user in their own project
//! (§18.6), and only on machines attached to them, but for reading and
//! attaching.

use anastro_agent_proto as proto;
use anastro_api_types::Problem;
use anastro_api_types::machines::{
    AttachMachine, Checkpoint, CreateMachine, Creator, CreatorKind, DesiredMachineState,
    Environment, HistoryQuery, LastMove, Machine, MachineMove, MachineQuery, MachineResources,
    MachineSnapshot, MachineState, MoveMachine, RestoreMachine,
};
use anastro_db::Db;
use anastro_db::machines::{self as db, Created, Filter, NewMachine, Request, Transition};
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::{Extension, Json};
use dwfs_control::SnapshotId;
use dwfs_control::catalog;
use utoipa_axum::{router::OpenApiRouter, routes};
use uuid::Uuid;

use super::activity::{self, Action, Change};
use super::db as database;
use super::exec::{Host, IDEMPOTENCY_KEY, link};
use crate::auth::resource::{self, Kind};
use crate::auth::{Access, Principal, Resource};
use crate::{ApiError, AppState};

const GIB: u64 = 1 << 30;
const DEFAULT_CPUS: u32 = 2;
const DEFAULT_MEMORY: u64 = 4 * GIB;
const DEFAULT_DISK: u64 = 20 * GIB;

pub fn router() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(create_machine, list_machines))
        .routes(routes!(list_project_machines))
        .routes(routes!(get_machine, destroy_machine))
        .routes(routes!(set_machine_retention))
        .routes(routes!(spin_down_machine))
        .routes(routes!(resume_machine))
        .routes(routes!(attach_machine))
        .routes(routes!(detach_machine))
        .routes(routes!(checkpoint_machine))
        .routes(routes!(machine_history))
        .routes(routes!(restore_machine))
        .routes(routes!(move_machine))
        .merge(super::exec::router())
        .merge(super::browse::router())
        .merge(super::save::router())
        .merge(super::terminal::router())
        .merge(super::browser::router())
        .merge(super::hosts::router())
        .merge(super::firewall::router())
}

pub(super) fn machine(m: db::Machine) -> Machine {
    let live = m.live_move();
    let environment = match serde_json::from_value(m.environment) {
        Ok(proto::Environment::Nix { flake }) => Environment::Nix { flake },
        Ok(proto::Environment::Macos) => Environment::Macos,
        _ => Environment::Base,
    };
    Machine {
        capabilities: m.capabilities,
        retained: m.retained,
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
        workspace: m.workspace_id,
        branch: m.branch_id,
        head: m.head,
        moving: m.move_from_node.map(|from| MachineMove {
            from,
            to: m.move_to_node,
            waiting: m.move_waiting,
            live,
            attempting: m.move_attempt.is_some(),
            failures: m.move_failures.max(0) as u32,
            allow_stop: m.move_allow_stop,
        }),
        last_move: m.last_move.as_ref().and_then(last_move),
    }
}

fn last_move(v: &serde_json::Value) -> Option<LastMove> {
    Some(LastMove {
        live: v.get("live")?.as_bool()?,
        from: v.get("from").and_then(|f| f.as_str()).map(str::to_owned),
        to: v.get("to").and_then(|f| f.as_str()).map(str::to_owned),
        pause_ms: v.get("pause_ms").and_then(|p| p.as_u64()),
        max_pause_ms: v.get("max_pause_ms").and_then(|p| p.as_u64()),
        at: time::OffsetDateTime::from_unix_timestamp(v.get("at")?.as_i64()?).ok()?,
    })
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

fn not_found() -> ApiError {
    ApiError::new(StatusCode::NOT_FOUND, "no such machine")
}

fn forbidden(detail: &str) -> ApiError {
    ApiError::new(StatusCode::FORBIDDEN, detail)
}

/// The machine the gate resolved, for a caller allowed to act on it: a
/// thread only on a machine attached to it (§14.3: a machine has one writer).
pub(super) async fn machine_for(
    db: &Db,
    principal: &Principal,
    id: Uuid,
) -> Result<db::Machine, ApiError> {
    let m = db::get(db, id).await?.ok_or_else(not_found)?;
    if let Principal::Thread { id: thread, .. } = principal
        && m.thread_id != Some(*thread)
    {
        return Err(forbidden(
            "a thread works only on machines attached to it: attach it first",
        ));
    }
    Ok(m)
}

fn valid_name(name: &str) -> bool {
    let b = name.as_bytes();
    (1..=63).contains(&b.len())
        && b.iter()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'-')
        && b[0] != b'-'
        && b[b.len() - 1] != b'-'
}

/// A flake reference into nixpkgs, which has no guest images (§14.2).
pub(super) fn nixpkgs(flake: &str) -> bool {
    let source = flake
        .trim()
        .split('#')
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase();
    let source = source.split('?').next().unwrap_or_default();
    source == "nixpkgs"
        || source.starts_with("nixpkgs/")
        || source.starts_with("flake:nixpkgs")
        || source.starts_with("github:nixos/nixpkgs")
}

fn bad(detail: impl Into<String>) -> ApiError {
    ApiError::new(StatusCode::BAD_REQUEST, detail)
}

fn transition(t: Transition) -> Result<Json<Machine>, ApiError> {
    match t {
        Transition::Changed(m) | Transition::Unchanged(m) => Ok(Json(machine(*m))),
        Transition::Conflict(why) => Err(ApiError::new(StatusCode::CONFLICT, why)),
        Transition::NotFound => Err(not_found()),
    }
}

/// Who a new machine belongs to and who made it (§14.1, §18.6): a user owns
/// what they create; a thread's machines are owned by its acting-as user.
fn owner(principal: &Principal) -> Result<(Uuid, &'static str, Uuid), ApiError> {
    match principal {
        Principal::User { id, .. } => Ok((*id, "user", *id)),
        Principal::ServiceAccount { id, .. } => Ok((*id, "service_account", *id)),
        Principal::Thread { id, acting_as, .. } => Ok((*acting_as, "thread", *id)),
        _ => Err(forbidden(
            "machines are made by users, service accounts and threads",
        )),
    }
}

/// The snapshot to fork a new machine's workspace from (§13.11): one in the
/// org's workspaces, of a machine in a project the caller can see.
async fn fork_source(
    db: &Db,
    principal: &Principal,
    org: Uuid,
    fs_id: &str,
) -> Result<SnapshotId, ApiError> {
    let id: SnapshotId = fs_id.parse().map_err(|e| bad(format!("from: {e}")))?;
    let unknown = || {
        ApiError::new(
            StatusCode::NOT_FOUND,
            "no such snapshot in a project you can see",
        )
    };
    let (_, snapshot_org, projects) = db::snapshot_workspace(db, id.as_str())
        .await?
        .ok_or_else(unknown)?;
    if snapshot_org != org {
        return Err(unknown());
    }
    for p in projects {
        if resource::require(
            db,
            principal,
            Kind::Project,
            &p.to_string(),
            "project:viewer",
        )
        .await
        .is_ok()
        {
            return Ok(id);
        }
    }
    Err(unknown())
}

/// Create a machine in a project, running, and optionally attached to a
/// thread (a thread may attach it only to itself). With the filesystem on it
/// gets a workspace (§13.11): empty, or forked from the snapshot `from`. It
/// starts once `schedd` places it on a host. Retried with the same
/// `Idempotency-Key`, it makes no second one: the retry gets the first.
#[utoipa::path(
    post,
    path = "/v1/machines",
    tag = "machines",
    operation_id = "create_machine",
    extensions(
        ("x-mcp" = json!(true)),
        ("x-roles" = json!(["project:editor", "thread"])),
        ("x-resource" = json!({ "kind": "project", "body": "project" })),
    ),
    params(("Idempotency-Key" = Option<String>, Header, description = "A retry with the same key gets the machine the first call made")),
    request_body = CreateMachine,
    responses(
        (status = 201, body = Machine),
        (status = 200, description = "That call made it already", body = Machine),
        (status = 400, body = Problem),
        (status = 403, body = Problem),
        (status = 404, description = "No such project, thread or snapshot", body = Problem),
        (status = 409, description = "The name is taken in the project, or the key made a machine in another", body = Problem),
    )
)]
async fn create_machine(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Extension(project): Extension<Resource>,
    headers: HeaderMap,
    Json(req): Json<CreateMachine>,
) -> Result<(StatusCode, Json<Machine>), ApiError> {
    let db = database(&state)?;
    let (owner, creator_kind, creator) = owner(&principal)?;
    let call = headers
        .get(IDEMPOTENCY_KEY)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|k| !k.is_empty())
        .map(str::to_owned);
    let made = async |db: &Db| -> Result<Option<(StatusCode, Json<Machine>)>, ApiError> {
        let Some(call) = &call else { return Ok(None) };
        let Some(m) = db::by_call(db, creator_kind, creator, call).await? else {
            return Ok(None);
        };
        if m.project_id != project.id {
            return Err(ApiError::new(
                StatusCode::CONFLICT,
                "that Idempotency-Key made a machine in another project",
            ));
        }
        Ok(Some((StatusCode::OK, Json(machine(m)))))
    };
    if let Some(done) = made(db).await? {
        return Ok(done);
    }
    if let Some(name) = &req.name
        && !valid_name(name)
    {
        return Err(bad(
            "name must be 1-63 lowercase letters, digits and dashes, not starting or ending with a dash",
        ));
    }
    if let Some(thread) = req.thread {
        if let Principal::Thread { id, .. } = &principal
            && *id != thread
        {
            return Err(forbidden("a thread attaches machines only to itself"));
        }
        let (t, _) = resource::require(
            db,
            &principal,
            Kind::Thread,
            &thread.to_string(),
            "project:editor",
        )
        .await?;
        if t.project != Some(project.id) {
            return Err(bad("the thread is in another project"));
        }
    }
    let defaults = anastro_db::orgs::machine_defaults(db, project.id).await?;
    let defaults: anastro_api_types::machines::MachineDefaults =
        serde_json::from_value(defaults).map_err(|e| bad(e.to_string()))?;
    let capabilities = req
        .capabilities
        .or(defaults.capabilities)
        .unwrap_or_default();
    validate_capabilities(&capabilities)?;
    let requested_environment = req
        .environment
        .or(defaults.environment)
        .unwrap_or(Environment::Base);
    let macos = requested_environment == Environment::Macos;
    if capabilities.iter().any(|c| c.starts_with("gpu:"))
        && !matches!(requested_environment, Environment::Nix { .. })
    {
        return Err(bad(
            "GPU passthrough requires a Nix guest image with its GPU driver and firmware; the base image has no GPU drivers",
        ));
    }
    if macos
        && capabilities
            .iter()
            .any(|c| c.starts_with("gpu:") || c.starts_with("usb:"))
    {
        return Err(bad(
            "VFIO GPU/USB passthrough is supported on dedicated Linux workers only",
        ));
    }
    let cpus = req.cpus.unwrap_or(if macos { 4 } else { DEFAULT_CPUS });
    let memory_bytes = req
        .memory_bytes
        .unwrap_or(if macos { 8 * GIB } else { DEFAULT_MEMORY });
    let disk_bytes = req
        .disk_bytes
        .unwrap_or(if macos { 64 * GIB } else { DEFAULT_DISK });
    if macos && (cpus < 4 || memory_bytes < 4 * GIB || disk_bytes < 64 * GIB) {
        return Err(bad(
            "macOS needs at least 4 CPUs, 4 GiB memory and a 64 GiB disk",
        ));
    }
    if !(1..=256).contains(&cpus) {
        return Err(bad("cpus must be 1-256"));
    }
    if memory_bytes < 256 << 20 || memory_bytes > (i64::MAX as u64) {
        return Err(bad("memory_bytes must be at least 256 MiB"));
    }
    if disk_bytes < GIB || disk_bytes > (i64::MAX as u64) {
        return Err(bad("disk_bytes must be at least 1 GiB"));
    }
    let environment = match requested_environment {
        Environment::Base => proto::Environment::Base,
        Environment::Macos => proto::Environment::Macos,
        Environment::Nix { flake } if nixpkgs(&flake) => {
            return Err(bad(format!(
                "{flake} is a package, not a guest image. Leave the environment unset (every machine has Nix) \
                 and install it inside with `nix profile install {flake}`, or name a guest image made with \
                 anastro.lib.guestEnvironment"
            )));
        }
        Environment::Nix { flake } if !flake.trim().is_empty() => proto::Environment::Nix { flake },
        Environment::Nix { .. } => return Err(bad("a nix environment needs a flake")),
    };
    let from = match &req.from {
        Some(_) if !state.workspaces => {
            return Err(bad(
                "the cluster's filesystem is off: machines have no snapshots",
            ));
        }
        Some(fs_id) => Some(fork_source(db, &principal, project.org, fs_id).await?),
        None => None,
    };

    let id = Uuid::now_v7();
    let name = req.name.unwrap_or_else(|| db::default_name(id));
    let mut conn = db.write().await?;
    let mut tx = conn.begin().await?;
    let workspace = if state.workspaces {
        let ws_name = format!("machine:{id}");
        let ws = match &from {
            Some(snapshot) => catalog::fork_workspace(&mut tx, snapshot, &ws_name).await?,
            None => catalog::create_workspace(&mut tx, project.org, &ws_name).await?,
        };
        Some((ws.workspace, ws.branch))
    } else {
        None
    };
    let new = NewMachine {
        capabilities,
        id,
        project_id: project.id,
        name,
        owner_id: owner,
        creator_kind,
        creator_id: creator,
        thread_id: req.thread,
        environment,
        cpus,
        memory_bytes,
        disk_bytes,
        env: req.env,
        tolerations: req.tolerations,
        workspace,
        call: call.clone(),
    };
    match db::create_in(&mut tx, new, &principal.subject()).await? {
        Created::Created(m) => {
            tx.commit().await?;
            Ok((StatusCode::CREATED, Json(machine(*m))))
        }
        Created::NameTaken => {
            drop(tx);
            drop(conn);
            // A retry racing the first call loses on the key, not the name.
            if let Some(done) = made(db).await? {
                return Ok(done);
            }
            Err(ApiError::new(
                StatusCode::CONFLICT,
                "a machine with that name exists in the project",
            ))
        }
    }
}

/// Machines in the projects you can see (§14.4), oldest first. A thread
/// sees its own project's.
#[utoipa::path(
    get,
    path = "/v1/machines",
    tag = "machines",
    operation_id = "list_machines",
    extensions(("x-roles" = json!(["authenticated", "thread"]))),
    params(MachineQuery),
    responses((status = 200, body = Vec<Machine>), (status = 403, body = Problem), (status = 404, body = Problem))
)]
async fn list_machines(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Query(q): Query<MachineQuery>,
) -> Result<Json<Vec<Machine>>, ApiError> {
    let db = database(&state)?;
    let projects = match q.project {
        Some(p) => {
            resource::require(
                db,
                &principal,
                Kind::Project,
                &p.to_string(),
                "project:viewer",
            )
            .await?;
            vec![p]
        }
        None => resource::visible_projects(db, &principal, None)
            .await?
            .into_iter()
            .map(|p| p.id)
            .collect(),
    };
    let workspace = match &q.fs_id {
        Some(fs_id) => match db::snapshot_workspace(db, fs_id).await? {
            Some((w, ..)) => Some(w),
            None => return Ok(Json(Vec::new())),
        },
        None => None,
    };
    let filter = Filter {
        projects,
        state: q.state.map(|s| state_name(s).to_owned()),
        attached: q.attached,
        thread: q.thread,
        destroyed: q.state == Some(MachineState::Destroyed),
        workspace,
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
    extensions(
        ("x-mcp" = json!(true)),
        ("x-roles" = json!(["project:viewer", "thread"])),
        ("x-resource" = json!({ "kind": "machine", "path": "id" })),
    ),
    params(("id" = Uuid, Path)),
    responses((status = 200, body = Machine), (status = 404, body = Problem))
)]
async fn get_machine(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
) -> Result<Json<Machine>, ApiError> {
    let db = database(&state)?;
    Ok(Json(machine(db::get(db, id).await?.ok_or_else(not_found)?)))
}

/// Checkpoint a running machine with a workspace before it stops or goes, so
/// its head is what it last had (§13.11). Best effort: the host's `dwfsd`
/// checkpoints again as it unmounts.
pub(super) async fn final_checkpoint(
    state: &AppState,
    m: &db::Machine,
    link: Option<proto::CheckpointLink>,
) {
    if m.workspace_id.is_none() || m.state != "running" {
        return;
    }
    let done = async { Host::of(state, m).await?.checkpoint(m.id, link).await };
    if let Err(e) = done.await {
        tracing::warn!(machine = %m.id, error = %e, "checkpoint before stopping");
    }
}

/// Destroy a machine and its disk, after a last checkpoint (§14.2). Its host
/// tears it down at its next heartbeat; then `schedd` retires its workspace's
/// branches, and its snapshots follow the retention rules (§13.11).
#[utoipa::path(
    delete,
    path = "/v1/machines/{id}",
    tag = "machines",
    operation_id = "destroy_machine",
    extensions(
        ("x-roles" = json!(["project:editor", "thread"])),
        ("x-resource" = json!({ "kind": "machine", "path": "id" })),
    ),
    params(("id" = Uuid, Path)),
    responses((status = 200, body = Machine), (status = 403, body = Problem), (status = 404, body = Problem))
)]
async fn destroy_machine(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
) -> Result<Json<Machine>, ApiError> {
    lifecycle(&state, &principal, id, Request::Destroy, &headers).await
}

/// Checkpoint a machine and stop it, releasing its compute; it stays
/// attached and resumes on next use (§14.2), on any suitable host from its
/// head snapshot when it has a workspace.
#[utoipa::path(
    post,
    path = "/v1/machines/{id}/spin-down",
    tag = "machines",
    operation_id = "spin_down_machine",
    extensions(
        ("x-roles" = json!(["project:editor", "thread"])),
        ("x-resource" = json!({ "kind": "machine", "path": "id" })),
    ),
    params(("id" = Uuid, Path)),
    responses((status = 200, body = Machine), (status = 404, body = Problem), (status = 409, body = Problem))
)]
async fn spin_down_machine(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
) -> Result<Json<Machine>, ApiError> {
    lifecycle(&state, &principal, id, Request::SpinDown, &headers).await
}

/// Start a stopped or failed machine again.
#[utoipa::path(
    post,
    path = "/v1/machines/{id}/resume",
    tag = "machines",
    operation_id = "resume_machine",
    extensions(
        ("x-roles" = json!(["project:editor", "thread"])),
        ("x-resource" = json!({ "kind": "machine", "path": "id" })),
    ),
    params(("id" = Uuid, Path)),
    responses((status = 200, body = Machine), (status = 404, body = Problem), (status = 409, body = Problem))
)]
async fn resume_machine(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
) -> Result<Json<Machine>, ApiError> {
    lifecycle(&state, &principal, id, Request::Resume, &headers).await
}

async fn lifecycle(
    state: &AppState,
    principal: &Principal,
    id: Uuid,
    req: Request,
    headers: &HeaderMap,
) -> Result<Json<Machine>, ApiError> {
    let db = database(state)?;
    let m = machine_for(db, principal, id).await?;
    if matches!(req, Request::SpinDown | Request::Destroy) && m.desired_state == "running" {
        final_checkpoint(state, &m, link(principal, headers, id)).await;
    }
    let t = if req == Request::Destroy {
        // Commit the deletion and its place in the thread together, even when
        // the machine was stopped or its final checkpoint couldn't be made.
        let mut conn = db.write().await?;
        let mut tx = conn.begin().await?;
        let t = db::request_in(&mut tx, id, req, &principal.subject()).await?;
        if matches!(t, Transition::Changed(_) | Transition::Unchanged(_)) {
            if let Some(l) = link(principal, headers, id)
                && let Some((conversation, entry)) = anastro_db::threads::parse_entry(&l.entry)
            {
                anastro_db::threads::link_machine_deletion(
                    &mut tx,
                    l.thread,
                    conversation,
                    entry,
                    id,
                )
                .await?;
            }
            tx.commit().await?;
        }
        t
    } else {
        db::request(db, id, req, &principal.subject()).await?
    };
    if let (Transition::Changed(after), Some(thread)) = (&t, m.thread_id) {
        let action = match req {
            Request::SpinDown => Action::SpunDown,
            Request::Resume => Action::Resumed,
            Request::Destroy => Action::Destroyed,
        };
        activity::record(state, principal, after, thread, action, None).await;
    }
    transition(t)
}

/// Hand a machine to a thread (§14.3) in the machine's project. One held by
/// another thread moves only with `force`, by a project owner. A thread may
/// take only unattached machines, for itself.
#[utoipa::path(
    post,
    path = "/v1/machines/{id}/attach",
    tag = "machines",
    operation_id = "attach_machine",
    extensions(
        ("x-roles" = json!(["project:editor", "thread"])),
        ("x-resource" = json!({ "kind": "machine", "path": "id" })),
    ),
    params(("id" = Uuid, Path)),
    request_body = AttachMachine,
    responses((status = 200, body = Machine), (status = 403, body = Problem), (status = 404, body = Problem), (status = 409, body = Problem))
)]
async fn attach_machine(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Extension(access): Extension<Access>,
    Extension(m): Extension<Resource>,
    Path(id): Path<Uuid>,
    Json(req): Json<AttachMachine>,
) -> Result<Json<Machine>, ApiError> {
    let db = database(&state)?;
    if let Principal::Thread { id: me, .. } = &principal {
        if req.thread != *me {
            return Err(forbidden("a thread attaches machines only to itself"));
        }
        if req.force {
            return Err(forbidden("only people take a machine from another thread"));
        }
    }
    if req.force && !access.has("project:owner") {
        return Err(forbidden(
            "only project owners take a machine from another thread",
        ));
    }
    let (t, _) = resource::require(
        db,
        &principal,
        Kind::Thread,
        &req.thread.to_string(),
        "project:editor",
    )
    .await?;
    if t.project != m.project {
        return Err(bad("the thread is in another project"));
    }
    let before = db::get(db, id).await?.and_then(|m| m.thread_id);
    let t = db::attach(db, id, req.thread, req.force, &principal.subject()).await?;
    if let Transition::Changed(after) = &t {
        if let Some(from) = before.filter(|&b| b != req.thread) {
            activity::record(&state, &principal, after, from, Action::Taken, None).await;
        }
        activity::record(
            &state,
            &principal,
            after,
            req.thread,
            Action::Attached,
            None,
        )
        .await;
    }
    transition(t)
}

/// Let go of a machine; it keeps running until it's spun down (§14.2).
#[utoipa::path(
    post,
    path = "/v1/machines/{id}/detach",
    tag = "machines",
    operation_id = "detach_machine",
    extensions(
        ("x-roles" = json!(["project:editor", "thread"])),
        ("x-resource" = json!({ "kind": "machine", "path": "id" })),
    ),
    params(("id" = Uuid, Path)),
    responses((status = 200, body = Machine), (status = 403, body = Problem), (status = 404, body = Problem))
)]
async fn detach_machine(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Path(id): Path<Uuid>,
) -> Result<Json<Machine>, ApiError> {
    let db = database(&state)?;
    let m = machine_for(db, &principal, id).await?;
    let t = db::detach(db, id, &principal.subject()).await?;
    if let (Transition::Changed(after), Some(thread)) = (&t, m.thread_id) {
        activity::record(&state, &principal, after, thread, Action::Detached, None).await;
    }
    transition(t)
}

/// Snapshot the machine's workspace now, without running a command
/// (`Machine.Checkpoint`, §13.11). From a thread with
/// `X-Anastro-Thread-Entry`, the snapshot is linked to that entry (§14.5).
/// A stopped machine's head is its last checkpoint already.
#[utoipa::path(
    post,
    path = "/v1/machines/{id}/checkpoint",
    tag = "machines",
    operation_id = "checkpoint_machine",
    extensions(
        ("x-roles" = json!(["project:editor", "thread"])),
        ("x-resource" = json!({ "kind": "machine", "path": "id" })),
    ),
    params(
        ("id" = Uuid, Path),
        ("X-Anastro-Thread-Entry" = Option<String>, Header, description = "`<conversation>/<task>`: the thread entry the snapshot links (thread tokens only)"),
    ),
    responses(
        (status = 200, body = Checkpoint),
        (status = 403, body = Problem),
        (status = 404, body = Problem),
        (status = 409, description = "No workspace, the machine is starting or going, or its lease was fenced", body = Problem),
        (status = 503, description = "Its host can't be reached", body = Problem),
    )
)]
async fn checkpoint_machine(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
) -> Result<Json<Checkpoint>, ApiError> {
    let db = database(&state)?;
    let m = machine_for(db, &principal, id).await?;
    if m.workspace_id.is_none() {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "the machine has no workspace: the cluster's filesystem was off when it was made",
        ));
    }
    if m.state == "stopped" && m.desired_state == "stopped" {
        let head = m.head.ok_or_else(|| {
            ApiError::new(StatusCode::CONFLICT, "the machine has no snapshot yet")
        })?;
        return Ok(Json(Checkpoint {
            fs_id: head.clone(),
            fs_before: Some(head),
        }));
    }
    if m.state != "running" || m.desired_state != "running" {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            format!("the machine is {}: checkpoint it once it runs", m.state),
        ));
    }
    let c = Host::of(&state, &m)
        .await?
        .checkpoint(id, link(&principal, &headers, id))
        .await?;
    db::touch(db, id).await?;
    Ok(Json(Checkpoint {
        fs_id: c.snapshot,
        fs_before: c.parent,
    }))
}

/// The machine's snapshots, newest first (§14.8): every branch of its
/// workspace, so what a restore left is still listed.
#[utoipa::path(
    get,
    path = "/v1/machines/{id}/history",
    tag = "machines",
    operation_id = "machine_history",
    extensions(
        ("x-roles" = json!(["project:viewer", "thread"])),
        ("x-resource" = json!({ "kind": "machine", "path": "id" })),
    ),
    params(("id" = Uuid, Path), HistoryQuery),
    responses((status = 200, body = Vec<MachineSnapshot>), (status = 404, body = Problem))
)]
async fn machine_history(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    Query(q): Query<HistoryQuery>,
) -> Result<Json<Vec<MachineSnapshot>>, ApiError> {
    let db = database(&state)?;
    let m = db::get(db, id).await?.ok_or_else(not_found)?;
    let Some(workspace) = m.workspace_id else {
        return Ok(Json(Vec::new()));
    };
    let limit = q.limit.unwrap_or(50).clamp(1, 500);
    Ok(Json(
        db::history(db, workspace, limit)
            .await?
            .into_iter()
            .map(|s| MachineSnapshot {
                head: m.head.as_deref() == Some(s.id.as_str()),
                fs_id: s.id,
                parent: s.parent,
                branch: s.branch_id,
                state: s.state,
                committed_at: s.committed_at,
            })
            .collect(),
    ))
}

/// Remount an earlier snapshot (§14.8, `Machine.Restore`): a running machine
/// is checkpointed first, then moves to a new branch of its workspace from
/// `fs_id`, which its host mounts in place of the old one. The old branch
/// stays in its history, so a restore can be undone with another. From a
/// thread with `X-Anastro-Thread-Entry`, the restored snapshot is linked to
/// that entry.
#[utoipa::path(
    post,
    path = "/v1/machines/{id}/restore",
    tag = "machines",
    operation_id = "restore_machine",
    extensions(
        ("x-roles" = json!(["project:editor", "thread"])),
        ("x-resource" = json!({ "kind": "machine", "path": "id" })),
    ),
    params(("id" = Uuid, Path)),
    request_body = RestoreMachine,
    responses(
        (status = 200, body = Machine),
        (status = 400, description = "Not a snapshot of this machine's workspace", body = Problem),
        (status = 403, body = Problem),
        (status = 404, body = Problem),
        (status = 409, description = "No workspace, destroyed, or the snapshot is being collected", body = Problem),
        (status = 503, description = "The running machine couldn't be checkpointed first", body = Problem),
    )
)]
async fn restore_machine(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
    Json(req): Json<RestoreMachine>,
) -> Result<Json<Machine>, ApiError> {
    let db = database(&state)?;
    let m = machine_for(db, &principal, id).await?;
    let Some(workspace) = m.workspace_id else {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "the machine has no workspace to restore",
        ));
    };
    let fs_id: SnapshotId = req.fs_id.parse().map_err(|e| bad(format!("fs_id: {e}")))?;
    match db::snapshot_workspace(db, fs_id.as_str()).await? {
        Some((w, ..)) if w == workspace => {}
        _ => return Err(bad("that isn't a snapshot of this machine's workspace")),
    }
    let link = link(&principal, &headers, id);
    let t = restore_onto(&state, &m, &fs_id, link, &principal.subject()).await?;
    if let (Transition::Changed(after), Some(thread)) = (&t, m.thread_id) {
        let change = Change {
            before: m.head.as_deref(),
            after: fs_id.as_str(),
        };
        activity::record(
            &state,
            &principal,
            after,
            thread,
            Action::Restored,
            Some(change),
        )
        .await;
    }
    transition(t)
}

/// Move a machine onto a new branch of its workspace from `fs_id`, a
/// snapshot of its lineage, checkpointing it first if it runs; with `link`,
/// the restored snapshot is linked to that thread entry (§14.5).
pub(super) async fn restore_onto(
    state: &AppState,
    m: &db::Machine,
    fs_id: &SnapshotId,
    link: Option<proto::CheckpointLink>,
    actor: &str,
) -> Result<Transition, ApiError> {
    let db = database(state)?;
    let id = m.id;
    let Some(workspace) = m.workspace_id else {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "the machine has no workspace to restore",
        ));
    };
    if m.state == "running" && m.desired_state == "running" {
        Host::of(state, m).await?.checkpoint(id, None).await?;
    }
    let mut conn = db.write().await?;
    let mut tx = conn.begin().await?;
    let branch = catalog::create_branch(&mut tx, fs_id, Some(workspace)).await?;
    // The restored head is the machine's files from this entry on (§14.5).
    if let Some((thread, conversation, entry)) = link.as_ref().and_then(|l| {
        let (c, e) = l.entry.split_once('/')?;
        Some((l.thread, c.parse().ok()?, e.parse().ok()?))
    }) {
        anastro_db::threads::link_checkpoint(
            &mut tx,
            thread,
            conversation,
            entry,
            id,
            fs_id.as_str(),
        )
        .await?;
    }
    tx.commit().await?;
    drop(conn);
    Ok(db::set_branch(db, id, branch.id, actor).await?)
}

/// Move a running machine to another host (`Machine.Move`, §13.7): to the
/// host `selector` names, or wherever the scheduler finds room. It keeps
/// running where it is until a host has room for it. A live move (the
/// default, §9.6) then copies its memory and its own disk to the new host
/// while it runs, and in one pause hands over the rest and its workspace
/// (the lease is released, and the new host takes it under a new epoch):
/// its processes, open files and address carry on there. A move that fails
/// leaves it running where it was and is tried once more; then it waits,
/// unless `allow_stop` lets it move gracefully. A graceful move checkpoints
/// it, stops it and hands its workspace over, and it boots on the new host
/// from its head; its own disk stays behind and goes with the old host's
/// copy. `moving` says how far it got, `last_move` how it went. Asking again
/// while it waits names another host, or tries a live move that gave up.
#[utoipa::path(
    post,
    path = "/v1/machines/{id}/move",
    tag = "machines",
    operation_id = "move_machine",
    extensions(
        ("x-roles" = json!(["project:editor", "thread"])),
        ("x-resource" = json!({ "kind": "machine", "path": "id" })),
    ),
    params(("id" = Uuid, Path)),
    request_body = MoveMachine,
    responses(
        (status = 200, body = Machine),
        (status = 400, description = "The selector names no host", body = Problem),
        (status = 403, body = Problem),
        (status = 404, body = Problem),
        (status = 409, description = "Not running, no workspace (its files are only on its host), or already on that host", body = Problem),
    )
)]
async fn move_machine(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Path(id): Path<Uuid>,
    Json(req): Json<MoveMachine>,
) -> Result<Json<Machine>, ApiError> {
    let db = database(&state)?;
    let m = machine_for(db, &principal, id).await?;
    let to = match req.selector.as_deref().map(str::trim) {
        None | Some("") => None,
        Some(s) => Some(
            super::hosts::find(db, s)
                .await
                .map_err(|_| bad(format!("no host {s:?}: name a host by its node or ID")))?
                .id,
        ),
    };
    let opts = db::MoveOptions {
        to,
        graceful: req.graceful,
        allow_stop: req.allow_stop,
    };
    let t = db::request_move(db, id, opts, &principal.subject()).await?;
    if let (Transition::Changed(after), Some(thread)) = (&t, m.thread_id) {
        activity::record(&state, &principal, after, thread, Action::Moved, None).await;
    }
    transition(t)
}
/// A new machine for `thread` with `from`'s settings and `snapshot`'s files
/// (§14.7: a fork's copies, and a rollback's machines that went elsewhere):
/// owned by `owner`, the thread's acting-as user, and made by the thread.
/// It's stopped, to start when the thread uses it, unless `running`.
#[allow(clippy::too_many_arguments)]
pub(super) async fn copy_machine(
    state: &AppState,
    from: &db::Machine,
    snapshot: &SnapshotId,
    thread: Uuid,
    owner: Uuid,
    running: bool,
    actor: &str,
) -> Result<db::Machine, ApiError> {
    let db = database(state)?;
    if !state.workspaces {
        return Err(bad(
            "the cluster's filesystem is off: machines have no snapshots",
        ));
    }
    let id = Uuid::now_v7();
    let base: String = from.name.chars().take(56).collect();
    let name = format!("{base}-{}", &id.simple().to_string()[26..]);
    let mut conn = db.write().await?;
    let mut tx = conn.begin().await?;
    let ws = catalog::fork_workspace(&mut tx, snapshot, &format!("machine:{id}")).await?;
    let new = NewMachine {
        capabilities: from.capabilities.clone(),
        id,
        project_id: from.project_id,
        name,
        owner_id: owner,
        creator_kind: "thread",
        creator_id: thread,
        thread_id: Some(thread),
        environment: serde_json::from_value(from.environment.clone())
            .unwrap_or(proto::Environment::Base),
        cpus: from.cpus as u32,
        memory_bytes: from.memory_bytes as u64,
        disk_bytes: from.disk_bytes as u64,
        env: serde_json::from_value(from.env.clone()).unwrap_or_default(),
        tolerations: from.tolerations.clone(),
        workspace: Some((ws.workspace, ws.branch)),
        call: None,
    };
    if let Created::NameTaken = db::create_in(&mut tx, new, actor).await? {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "a machine with that name exists in the project",
        ));
    }
    if !running {
        db::request_in(&mut tx, id, Request::SpinDown, actor).await?;
    }
    tx.commit().await?;
    drop(conn);
    db::get(db, id).await?.ok_or_else(not_found)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nixpkgs_flakes_are_packages() {
        for pkg in [
            "nixpkgs#bash",
            "nixpkgs/nixos-unstable#hello",
            "github:NixOS/nixpkgs#python3",
            "flake:nixpkgs#jq",
        ] {
            assert!(nixpkgs(pkg), "{pkg}");
        }
        for image in ["github:acme/envs#node", ".#python", "path:/srv/envs#go"] {
            assert!(!nixpkgs(image), "{image}");
        }
    }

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

/// List machines in one project, for clients with project-limited credentials.
#[utoipa::path(get,path="/v1/projects/{project}/machines",tag="machines",operation_id="list_project_machines",
    extensions(("x-mcp"=json!(true)),("x-roles"=json!(["project:viewer"])),("x-resource"=json!({"kind":"project","path":"project"}))),
    params(("project"=Uuid,Path),MachineQuery),responses((status=200,body=Vec<Machine>)))]
async fn list_project_machines(
    state: State<AppState>,
    principal: Extension<Principal>,
    Path(project): Path<Uuid>,
    Query(mut q): Query<MachineQuery>,
) -> Result<Json<Vec<Machine>>, ApiError> {
    q.project = Some(project);
    list_machines(state, principal, Query(q)).await
}

pub(super) fn validate_capabilities(caps: &[String]) -> Result<(), ApiError> {
    if caps.len() > 64
        || caps.iter().any(|c| {
            c.is_empty()
                || c.len() > 128
                || !c
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-_:./".contains(&b))
        })
    {
        return Err(bad(
            "capabilities must be at most 64 names of 1-128 letters, digits, -, _, :, . or /",
        ));
    }
    Ok(())
}

#[utoipa::path(
    put, path = "/v1/machines/{id}/retention", tag = "machines", operation_id = "set_machine_retention",
    extensions(("x-roles" = json!(["project:editor"])), ("x-resource" = json!({"kind": "machine", "path": "id"}))),
    params(("id" = Uuid, Path)), request_body = anastro_api_types::machines::MachineRetention,
    responses((status = 200, body = Machine), (status = 409, body = Problem))
)]
async fn set_machine_retention(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Path(id): Path<Uuid>,
    Json(req): Json<anastro_api_types::machines::MachineRetention>,
) -> Result<Json<Machine>, ApiError> {
    if !db::retain(super::db(&state)?, id, req.retained, &principal.subject()).await? {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "the machine is destroyed",
        ));
    }
    Ok(Json(machine(
        db::get(super::db(&state)?, id)
            .await?
            .expect("retained machine"),
    )))
}
