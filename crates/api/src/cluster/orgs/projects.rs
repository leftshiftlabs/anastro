//! Projects and their members (§18.1): the unit threads, machines and
//! workspaces are shared by.

use anastro_api_types::Problem;
use anastro_api_types::orgs::{
    CreateProject, CreateProjectServiceAccount, Member, Project, ProjectNotes, RenameProject,
    SaveProjectNotes, ServiceAccount, SetProjectRole,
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
        .routes(routes!(get_project, rename_project, delete_project))
        .routes(routes!(get_project_notes, save_project_notes))
        .routes(routes!(list_project_members))
        .routes(routes!(set_project_member, remove_project_member))
        .routes(routes!(
            list_project_service_accounts,
            create_project_service_account
        ))
}

fn project_body(p: orgs::Project) -> Project {
    Project {
        id: p.id,
        org_id: p.org_id,
        name: p.name,
        created_at: p.created_at,
    }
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
    let created = orgs::create_project(
        db(&state)?,
        org.id,
        name,
        principal.user(),
        &principal.subject(),
    )
    .await?;
    match created {
        Created::Created(p) => Ok((StatusCode::CREATED, Json(project_body(p)))),
        Created::NameTaken => Err(name_taken("project")),
    }
}

#[utoipa::path(
    get,
    path = "/v1/projects/{project}",
    tag = "projects",
    operation_id = "get_project",
    extensions(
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
    match orgs::rename_project(db, resource.id, name, &principal.subject()).await? {
        Rename::Renamed => {}
        Rename::NameTaken => return Err(name_taken("project")),
        Rename::NotFound => {
            return Err(ApiError::new(StatusCode::NOT_FOUND, "no such project"));
        }
    }
    get_project(State(state), Extension(resource)).await
}

/// Delete a project and its memberships. Refused while anything else
/// (machines, threads, ...) still belongs to it.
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
            "the project still has resources; remove them first",
        )),
    }
}

/// The project's members. Owners and admins of its org also act as its
/// owners without being listed.
/// The largest notes saved, as JSON.
const NOTES_MAX: usize = 1 << 20;

/// The problem type of a save over notes someone saved since: the UI takes
/// theirs and keeps your edit to save again.
pub const NOTES_CHANGED: &str = "urn:anastro:problem:notes-changed";

fn notes_body(n: Option<anastro_db::notes::Notes>) -> ProjectNotes {
    match n {
        Some(n) => ProjectNotes {
            content: n.content,
            version: n.version,
            updated_by: n.updated_by,
            updated_at: Some(n.updated_at),
        },
        None => ProjectNotes {
            content: serde_json::json!({ "type": "doc", "content": [] }),
            version: 0,
            updated_by: None,
            updated_at: None,
        },
    }
}

/// The project's shared notes (§15.3): one document its members keep.
#[utoipa::path(
    get,
    path = "/v1/projects/{project}/notes",
    tag = "projects",
    operation_id = "get_project_notes",
    extensions(
        ("x-roles" = json!(["project:viewer"])),
        ("x-resource" = json!({ "kind": "project", "path": "project" })),
    ),
    params(("project" = uuid::Uuid, Path)),
    responses((status = 200, body = ProjectNotes), (status = 404, body = Problem))
)]
async fn get_project_notes(
    State(state): State<AppState>,
    Extension(resource): Extension<Resource>,
) -> Result<Json<ProjectNotes>, ApiError> {
    let notes = anastro_db::notes::get(db(&state)?, resource.id).await?;
    Ok(Json(notes_body(notes)))
}

/// Save the project's notes over `version`, the one they were edited from.
/// A save over notes someone saved since is a 409 of [`NOTES_CHANGED`].
#[utoipa::path(
    put,
    path = "/v1/projects/{project}/notes",
    tag = "projects",
    operation_id = "save_project_notes",
    extensions(
        ("x-roles" = json!(["project:editor"])),
        ("x-resource" = json!({ "kind": "project", "path": "project" })),
    ),
    params(("project" = uuid::Uuid, Path)),
    request_body = SaveProjectNotes,
    responses(
        (status = 200, body = ProjectNotes),
        (status = 400, body = Problem),
        (status = 404, body = Problem),
        (status = 409, description = "Someone saved since `version`", body = Problem),
        (status = 413, description = "Larger than 1 MiB", body = Problem),
    )
)]
async fn save_project_notes(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Extension(resource): Extension<Resource>,
    Json(req): Json<SaveProjectNotes>,
) -> Result<Json<ProjectNotes>, ApiError> {
    if req.content.get("type").and_then(|t| t.as_str()) != Some("doc") || req.version < 0 {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "notes are a document (`type: doc`), saved over a version of 0 or more",
        ));
    }
    if serde_json::to_vec(&req.content).map_or(usize::MAX, |b| b.len()) > NOTES_MAX {
        return Err(ApiError::new(
            StatusCode::PAYLOAD_TOO_LARGE,
            "notes are at most 1 MiB",
        ));
    }
    let saved = anastro_db::notes::save(
        db(&state)?,
        resource.id,
        &req.content,
        req.version,
        principal.user(),
    )
    .await?;
    match saved {
        anastro_db::notes::Saved::Saved(n) => Ok(Json(notes_body(Some(n)))),
        anastro_db::notes::Saved::Changed(n) => Err(ApiError {
            type_: Some(NOTES_CHANGED),
            ..ApiError::new(
                StatusCode::CONFLICT,
                format!(
                    "{} saved the notes since: version {}",
                    n.as_ref()
                        .and_then(|n| n.updated_by.clone())
                        .unwrap_or_else(|| "someone".into()),
                    n.as_ref().map_or(0, |n| n.version)
                ),
            )
        }),
    }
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
