//! Projects and their members (§18.1): the unit threads, machines and
//! workspaces are shared by.

use anastro_api_types::Problem;
use anastro_api_types::orgs::{
    CreateProject, CreateProjectServiceAccount, Member, NotesSettings, Project, ProjectInference,
    ProjectInferenceSettings, ProjectNotes, ProjectSettings, RenameProject, ServiceAccount,
    SetProjectRole,
};
use anastro_db::orgs::{self, Created, Delete, Remove, Rename, SetMember};
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::{Extension, Json};
use serde::Deserialize;
use utoipa::IntoParams;
use utoipa_axum::{router::OpenApiRouter, routes};

use super::{
    find_user, member_body, name_taken, service_account_body, set_member_error, valid_name,
};
use crate::auth::{Principal, Resource, resource};
use crate::cluster::db;
use crate::{ApiError, AppState};

pub fn router() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(list_projects, create_project))
        .routes(routes!(one_off_project))
        .routes(routes!(get_project, rename_project, delete_project))
        .routes(routes!(revoke_project_tokens))
        .routes(routes!(update_project_settings))
        .routes(routes!(get_project_notes, update_project_notes))
        .routes(routes!(get_project_inference, update_project_inference))
        .routes(routes!(get_machine_defaults, set_machine_defaults))
        .routes(routes!(list_project_members))
        .routes(routes!(set_project_member, remove_project_member))
        .routes(routes!(
            list_project_service_accounts,
            create_project_service_account
        ))
}

fn project_body(p: orgs::Project) -> Project {
    let name = if p.one_off_for.is_some() {
        "One-off threads".to_string()
    } else {
        p.name
    };
    Project {
        id: p.id,
        org_id: p.org_id,
        display_name: p.display_name.unwrap_or_else(|| name.clone()),
        name,
        one_off_for: p.one_off_for,
        created_at: p.created_at,
        boards: p.boards,
    }
}

/// Resolve the caller's one-off scope without asking them to create a project.
#[utoipa::path(
    post,
    path = "/v1/orgs/{org}/one-off-project",
    tag = "projects",
    operation_id = "one_off_project",
    extensions(
        ("x-roles" = json!(["org:member"])),
        ("x-resource" = json!({ "kind": "org", "path": "org" })),
    ),
    params(("org" = String, Path)),
    responses((status = 200, body = Project), (status = 403, body = Problem))
)]
async fn one_off_project(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Extension(org): Extension<Resource>,
) -> Result<Json<Project>, ApiError> {
    let user = principal
        .user()
        .ok_or_else(|| ApiError::new(StatusCode::FORBIDDEN, "one-off threads need a user"))?;
    Ok(Json(project_body(
        orgs::one_off_project(db(&state)?, org.id, user, &principal.subject()).await?,
    )))
}

#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
struct ListProjects {
    /// Only this org's projects: its ID or name.
    org: Option<String>,
}

/// The projects you can see: those you're a member of, and every project of
/// an org you own or administer.
#[utoipa::path(
    get,
    path = "/v1/projects",
    tag = "projects",
    operation_id = "list_projects",
    extensions(("x-roles" = json!(["authenticated"]))),
    params(ListProjects),
    responses((status = 200, body = Vec<Project>), (status = 404, body = Problem))
)]
async fn list_projects(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Query(q): Query<ListProjects>,
) -> Result<Json<Vec<Project>>, ApiError> {
    let db = db(&state)?;
    let org = match q.org {
        Some(key) => Some(
            orgs::find_org(db, &key)
                .await?
                .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "no such org"))?
                .id,
        ),
        None => None,
    };
    let projects = resource::visible_projects(db, &principal, org).await?;
    Ok(Json(projects.into_iter().map(project_body).collect()))
}

/// Create a project in an org you're a member of; you own it.
#[utoipa::path(
    post,
    path = "/v1/projects",
    tag = "projects",
    operation_id = "create_project",
    extensions(
        ("x-roles" = json!(["org:member"])),
        ("x-resource" = json!({ "kind": "org", "body": "org" })),
    ),
    request_body = CreateProject,
    responses(
        (status = 201, body = Project),
        (status = 400, body = Problem),
        (status = 409, description = "The org has a project by that name", body = Problem),
    )
)]
async fn create_project(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Extension(org): Extension<Resource>,
    Json(req): Json<CreateProject>,
) -> Result<(StatusCode, Json<Project>), ApiError> {
    let name = valid_name(&req.name)?;
    let display_name = display_name(name, req.display_name.as_deref())?;
    let created = orgs::create_project(
        db(&state)?,
        org.id,
        name,
        display_name,
        principal.user(),
        &principal.subject(),
    )
    .await?;
    match created {
        Created::Created(p) => Ok((StatusCode::CREATED, Json(project_body(p)))),
        Created::NameTaken => Err(name_taken("project")),
    }
}

/// A display name to store: trimmed, and none when it says only `name`.
fn display_name<'a>(name: &str, display: Option<&'a str>) -> Result<Option<&'a str>, ApiError> {
    let Some(display) = display.map(str::trim).filter(|d| !d.is_empty()) else {
        return Ok(None);
    };
    if display.chars().count() > 80 || display.chars().any(char::is_control) {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "display names are at most 80 characters, without control characters",
        ));
    }
    Ok((display != name).then_some(display))
}

#[utoipa::path(
    get,
    path = "/v1/projects/{project}",
    tag = "projects",
    operation_id = "get_project",
    extensions(("x-mcp" = json!(true)),
        ("x-roles" = json!(["project:viewer"])),
        ("x-resource" = json!({ "kind": "project", "path": "project" })),
    ),
    params(("project" = uuid::Uuid, Path)),
    responses((status = 200, body = Project), (status = 404, body = Problem))
)]
async fn get_project(
    State(state): State<AppState>,
    Extension(resource): Extension<Resource>,
) -> Result<Json<Project>, ApiError> {
    orgs::get_project(db(&state)?, resource.id)
        .await?
        .map(|p| Json(project_body(p)))
        .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "no such project"))
}

#[utoipa::path(
    patch,
    path = "/v1/projects/{project}",
    tag = "projects",
    operation_id = "rename_project",
    extensions(
        ("x-roles" = json!(["project:owner"])),
        ("x-resource" = json!({ "kind": "project", "path": "project" })),
    ),
    params(("project" = uuid::Uuid, Path)),
    request_body = RenameProject,
    responses(
        (status = 200, body = Project),
        (status = 409, description = "The org has a project by that name", body = Problem),
    )
)]
async fn rename_project(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Extension(resource): Extension<Resource>,
    Json(req): Json<RenameProject>,
) -> Result<Json<Project>, ApiError> {
    let db = db(&state)?;
    let name = valid_name(&req.name)?;
    let display_name = display_name(name, req.display_name.as_deref())?;
    match orgs::rename_project(db, resource.id, name, display_name, &principal.subject()).await? {
        Rename::Renamed => {}
        Rename::NameTaken => return Err(name_taken("project")),
        Rename::NotFound => {
            return Err(ApiError::new(StatusCode::NOT_FOUND, "no such project"));
        }
    }
    get_project(State(state), Extension(resource)).await
}

/// Change the project's settings: turn boards on or off (docs/boards.md §2).
/// Turned off, its boards stay as they are, hidden, and their steps wait.
#[utoipa::path(
    patch,
    path = "/v1/projects/{project}/settings",
    tag = "projects",
    operation_id = "update_project_settings",
    extensions(
        ("x-mcp" = json!(true)),
        ("x-roles" = json!(["project:owner"])),
        ("x-resource" = json!({ "kind": "project", "path": "project" })),
    ),
    params(("project" = uuid::Uuid, Path)),
    request_body = ProjectSettings,
    responses((status = 200, body = Project), (status = 404, body = Problem))
)]
async fn update_project_settings(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Extension(resource): Extension<Resource>,
    Json(req): Json<ProjectSettings>,
) -> Result<Json<Project>, ApiError> {
    if let Some(on) = req.boards
        && !orgs::set_project_boards(db(&state)?, resource.id, on, &principal.subject()).await?
    {
        return Err(ApiError::new(StatusCode::NOT_FOUND, "no such project"));
    }
    get_project(State(state), Extension(resource)).await
}

/// Delete a project with its threads, boards and memberships. Refused while
/// it has machines that aren't destroyed.
#[utoipa::path(
    delete,
    path = "/v1/projects/{project}",
    tag = "projects",
    operation_id = "delete_project",
    extensions(
        ("x-roles" = json!(["project:owner"])),
        ("x-resource" = json!({ "kind": "project", "path": "project" })),
    ),
    params(("project" = uuid::Uuid, Path)),
    responses(
        (status = 204, description = "Deleted"),
        (status = 409, description = "Still in use", body = Problem),
    )
)]
async fn delete_project(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Extension(resource): Extension<Resource>,
) -> Result<StatusCode, ApiError> {
    match orgs::delete_project(db(&state)?, resource.id, &principal.subject()).await? {
        Delete::Deleted => Ok(StatusCode::NO_CONTENT),
        Delete::NotFound | Delete::Personal => {
            Err(ApiError::new(StatusCode::NOT_FOUND, "no such project"))
        }
        Delete::InUse => Err(ApiError::new(
            StatusCode::CONFLICT,
            "the project still has machines; destroy them first",
        )),
        Delete::Changed => Err(ApiError::new(
            StatusCode::CONFLICT,
            "the project changed while it was being deleted; try again",
        )),
    }
}

/// Make every token about the project issued so far stop working: its
/// threads' and machines' (which get new ones) and gateway tokens for it.
#[utoipa::path(
    post,
    path = "/v1/projects/{project}/revoke-tokens",
    tag = "projects",
    operation_id = "revoke_project_tokens",
    extensions(
        ("x-roles" = json!(["project:owner"])),
        ("x-resource" = json!({ "kind": "project", "path": "project" })),
    ),
    params(("project" = uuid::Uuid, Path)),
    responses((status = 204, description = "Revoked"), (status = 404, body = Problem))
)]
async fn revoke_project_tokens(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Extension(resource): Extension<Resource>,
) -> Result<StatusCode, ApiError> {
    if orgs::revoke_project_tokens(db(&state)?, resource.id, &principal.subject()).await? {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(ApiError::new(StatusCode::NOT_FOUND, "no such project"))
    }
}

/// The project's members. Owners and admins of its org also act as its
/// owners without being listed.
/// The project's shared notes as Markdown (§15.3), and whether its agents
/// may read them. A thread's agent reads them only when they may.
#[utoipa::path(
    get,
    path = "/v1/projects/{project}/notes",
    tag = "projects",
    operation_id = "get_project_notes",
    extensions(
        ("x-roles" = json!(["project:viewer", "thread"])),
        ("x-resource" = json!({ "kind": "project", "path": "project" })),
    ),
    params(("project" = uuid::Uuid, Path)),
    responses(
        (status = 200, body = ProjectNotes),
        (status = 403, description = "A thread's agent, while the project keeps its notes from agents", body = Problem),
        (status = 404, body = Problem),
    )
)]
async fn get_project_notes(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Extension(access): Extension<crate::auth::Access>,
    Extension(resource): Extension<Resource>,
) -> Result<Json<ProjectNotes>, ApiError> {
    let stored = anastro_db::notes::load(db(&state)?, resource.id).await?;
    if matches!(principal, Principal::Thread { .. }) && !stored.agent_access {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "the project's notes are off for agents: a person can turn them on in the Notes tab",
        ));
    }
    let doc = crate::cluster::notes_live::document(&stored);
    Ok(Json(ProjectNotes {
        text: crate::cluster::notes_doc::to_markdown(&doc),
        agent_access: stored.agent_access,
        can_edit: !matches!(principal, Principal::Thread { .. }) && access.has("project:editor"),
        updated_by: stored.updated_by,
        updated_at: stored.updated_at,
    }))
}

/// Let the project's agents read its notes, or not.
#[utoipa::path(
    patch,
    path = "/v1/projects/{project}/notes",
    tag = "projects",
    operation_id = "update_project_notes",
    extensions(
        ("x-roles" = json!(["project:editor"])),
        ("x-resource" = json!({ "kind": "project", "path": "project" })),
    ),
    params(("project" = uuid::Uuid, Path)),
    request_body = NotesSettings,
    responses((status = 200, body = NotesSettings), (status = 404, body = Problem))
)]
async fn update_project_notes(
    State(state): State<AppState>,
    Extension(resource): Extension<Resource>,
    Json(req): Json<NotesSettings>,
) -> Result<Json<NotesSettings>, ApiError> {
    anastro_db::notes::set_agent_access(db(&state)?, resource.id, req.agent_access).await?;
    Ok(Json(req))
}

/// Whether agents inside the project's machines may use the inference
/// gateway (§17.4), and whether the cluster allows it at all.
#[utoipa::path(
    get,
    path = "/v1/projects/{project}/inference",
    tag = "projects",
    operation_id = "get_project_inference",
    extensions(
        ("x-roles" = json!(["project:viewer"])),
        ("x-resource" = json!({ "kind": "project", "path": "project" })),
    ),
    params(("project" = uuid::Uuid, Path)),
    responses((status = 200, body = ProjectInference), (status = 404, body = Problem))
)]
async fn get_project_inference(
    State(state): State<AppState>,
    Extension(access): Extension<crate::auth::Access>,
    Extension(resource): Extension<Resource>,
) -> Result<Json<ProjectInference>, ApiError> {
    let on = anastro_db::inference::project_machine_tokens(db(&state)?, resource.id)
        .await?
        .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "no such project"))?;
    Ok(Json(ProjectInference {
        machine_tokens: on,
        cluster_allows: cluster_allows(&state),
        can_edit: access.has("project:owner"),
    }))
}

fn cluster_allows(state: &AppState) -> bool {
    state
        .inference
        .as_ref()
        .is_some_and(|i| i.machine_tokens_allowed())
}

/// Let agents inside the project's machines use the inference gateway with a
/// machine token, or not. On, a machine gets one at its next start or
/// within minutes; off, they stop working at their next request. Machine
/// tokens also need the cluster's `inference.policy.allow_machine_tokens`.
#[utoipa::path(
    patch,
    path = "/v1/projects/{project}/inference",
    tag = "projects",
    operation_id = "update_project_inference",
    extensions(
        ("x-roles" = json!(["project:owner"])),
        ("x-resource" = json!({ "kind": "project", "path": "project" })),
    ),
    params(("project" = uuid::Uuid, Path)),
    request_body = ProjectInferenceSettings,
    responses((status = 200, body = ProjectInference), (status = 404, body = Problem))
)]
async fn update_project_inference(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Extension(resource): Extension<Resource>,
    Json(req): Json<ProjectInferenceSettings>,
) -> Result<Json<ProjectInference>, ApiError> {
    let set = anastro_db::inference::set_project_machine_tokens(
        db(&state)?,
        resource.id,
        req.machine_tokens,
        &principal.subject(),
    )
    .await?;
    if !set {
        return Err(ApiError::new(StatusCode::NOT_FOUND, "no such project"));
    }
    Ok(Json(ProjectInference {
        machine_tokens: req.machine_tokens,
        cluster_allows: cluster_allows(&state),
        can_edit: true,
    }))
}

#[utoipa::path(
    get,
    path = "/v1/projects/{project}/members",
    tag = "projects",
    operation_id = "list_project_members",
    extensions(
        ("x-roles" = json!(["project:viewer"])),
        ("x-resource" = json!({ "kind": "project", "path": "project" })),
    ),
    params(("project" = uuid::Uuid, Path)),
    responses((status = 200, body = Vec<Member>))
)]
async fn list_project_members(
    State(state): State<AppState>,
    Extension(resource): Extension<Resource>,
) -> Result<Json<Vec<Member>>, ApiError> {
    let members = orgs::project_members(db(&state)?, resource.id).await?;
    Ok(Json(members.into_iter().map(member_body).collect()))
}

/// Add a member of the project's org to the project, or change their role.
#[utoipa::path(
    put,
    path = "/v1/projects/{project}/members/{user}",
    tag = "projects",
    operation_id = "set_project_member",
    extensions(
        ("x-roles" = json!(["project:owner"])),
        ("x-resource" = json!({ "kind": "project", "path": "project" })),
    ),
    params(
        ("project" = uuid::Uuid, Path),
        ("user" = String, Path, description = "The user's ID or name"),
    ),
    request_body = SetProjectRole,
    responses(
        (status = 200, body = Vec<Member>),
        (status = 404, body = Problem),
        (status = 409, description = "Not a member of the org", body = Problem),
    )
)]
async fn set_project_member(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Extension(resource): Extension<Resource>,
    Path((_scope, user)): Path<(String, String)>,
    Json(req): Json<SetProjectRole>,
) -> Result<Json<Vec<Member>>, ApiError> {
    let db = db(&state)?;
    let user = find_user(&state, &user).await?;
    let outcome = orgs::set_project_member(
        db,
        resource.id,
        user,
        req.role.as_str(),
        &principal.subject(),
    )
    .await?;
    match outcome {
        SetMember::Added | SetMember::Changed { .. } | SetMember::Unchanged => {}
        other => return Err(set_member_error(other)),
    }
    let members = orgs::project_members(db, resource.id).await?;
    Ok(Json(members.into_iter().map(member_body).collect()))
}

#[utoipa::path(
    delete,
    path = "/v1/projects/{project}/members/{user}",
    tag = "projects",
    operation_id = "remove_project_member",
    extensions(
        ("x-roles" = json!(["project:owner"])),
        ("x-resource" = json!({ "kind": "project", "path": "project" })),
    ),
    params(
        ("project" = uuid::Uuid, Path),
        ("user" = String, Path, description = "The user's ID or name"),
    ),
    responses((status = 204, description = "Removed"), (status = 404, body = Problem))
)]
async fn remove_project_member(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Extension(resource): Extension<Resource>,
    Path((_scope, user)): Path<(String, String)>,
) -> Result<StatusCode, ApiError> {
    let user = find_user(&state, &user).await?;
    match orgs::remove_project_member(db(&state)?, resource.id, user, &principal.subject()).await? {
        Remove::Removed => Ok(StatusCode::NO_CONTENT),
        Remove::NotMember | Remove::LastOwner => Err(ApiError::new(
            StatusCode::NOT_FOUND,
            "not a member of this project",
        )),
    }
}

#[utoipa::path(
    get,
    path = "/v1/projects/{project}/service-accounts",
    tag = "projects",
    operation_id = "list_project_service_accounts",
    extensions(
        ("x-roles" = json!(["project:viewer"])),
        ("x-resource" = json!({ "kind": "project", "path": "project" })),
    ),
    params(("project" = uuid::Uuid, Path)),
    responses((status = 200, body = Vec<ServiceAccount>))
)]
async fn list_project_service_accounts(
    State(state): State<AppState>,
    Extension(resource): Extension<Resource>,
) -> Result<Json<Vec<ServiceAccount>>, ApiError> {
    let sas = orgs::list_service_accounts(db(&state)?, resource.org, Some(resource.id)).await?;
    Ok(Json(sas.into_iter().map(service_account_body).collect()))
}

/// A service account with a role in this project only.
#[utoipa::path(
    post,
    path = "/v1/projects/{project}/service-accounts",
    tag = "projects",
    operation_id = "create_project_service_account",
    extensions(
        ("x-roles" = json!(["project:owner"])),
        ("x-resource" = json!({ "kind": "project", "path": "project" })),
    ),
    params(("project" = uuid::Uuid, Path)),
    request_body = CreateProjectServiceAccount,
    responses(
        (status = 201, body = ServiceAccount),
        (status = 409, description = "The name is taken", body = Problem),
    )
)]
async fn create_project_service_account(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Extension(resource): Extension<Resource>,
    Json(req): Json<CreateProjectServiceAccount>,
) -> Result<(StatusCode, Json<ServiceAccount>), ApiError> {
    let name = valid_name(&req.name)?;
    let created = orgs::create_service_account(
        db(&state)?,
        resource.org,
        Some(resource.id),
        name,
        req.role.as_str(),
        principal.user(),
        &principal.subject(),
    )
    .await?;
    match created {
        Created::Created(sa) => Ok((StatusCode::CREATED, Json(service_account_body(sa)))),
        Created::NameTaken => Err(name_taken("service account")),
    }
}

#[utoipa::path(
    get, path = "/v1/projects/{project}/machine-defaults", tag = "projects",
    operation_id = "get_machine_defaults",
    extensions(("x-roles" = json!(["project:viewer"])), ("x-resource" = json!({"kind": "project", "path": "project"}))),
    params(("project" = uuid::Uuid, Path)),
    responses((status = 200, body = anastro_api_types::machines::MachineDefaults))
)]
async fn get_machine_defaults(
    State(state): State<AppState>,
    Extension(project): Extension<Resource>,
) -> Result<Json<anastro_api_types::machines::MachineDefaults>, ApiError> {
    let value = orgs::machine_defaults(db(&state)?, project.id).await?;
    Ok(Json(serde_json::from_value(value).map_err(|e| {
        ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, e.to_string())
    })?))
}

#[utoipa::path(
    put, path = "/v1/projects/{project}/machine-defaults", tag = "projects",
    operation_id = "set_machine_defaults",
    extensions(("x-roles" = json!(["project:owner"])), ("x-resource" = json!({"kind": "project", "path": "project"}))),
    params(("project" = uuid::Uuid, Path)), request_body = anastro_api_types::machines::MachineDefaults,
    responses((status = 200, body = anastro_api_types::machines::MachineDefaults), (status = 400, body = Problem))
)]
async fn set_machine_defaults(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Extension(project): Extension<Resource>,
    Json(req): Json<anastro_api_types::machines::MachineDefaults>,
) -> Result<Json<anastro_api_types::machines::MachineDefaults>, ApiError> {
    super::super::machines::validate_capabilities(req.capabilities.as_deref().unwrap_or_default())?;
    if let Some(anastro_api_types::machines::Environment::Nix { flake }) = &req.environment
        && (flake.trim().is_empty() || super::super::machines::nixpkgs(flake))
    {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "a Nix environment must name a guest image flake, not a nixpkgs package",
        ));
    }
    orgs::set_machine_defaults(
        db(&state)?,
        project.id,
        &serde_json::to_value(&req).expect("defaults serialize"),
        &principal.subject(),
    )
    .await?;
    Ok(Json(req))
}
