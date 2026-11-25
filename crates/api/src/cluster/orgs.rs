//! Orgs and their members, service accounts and audit log (§18.1, §18.7,
//! §18.8). Projects and service accounts themselves are in the submodules.

mod projects;
mod service_accounts;

use anastro_api_types::Problem;
use anastro_api_types::orgs::{
    AuditEvent, CreateOrg, CreateOrgServiceAccount, Member, Org, RenameOrg, ServiceAccount,
    SetOrgRole,
};
use anastro_db::orgs::{self, AuditFilter, Created, Delete, Remove, Rename, SetMember};
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::{Extension, Json};
use serde::Deserialize;
use utoipa::IntoParams;
use utoipa_axum::{router::OpenApiRouter, routes};
use uuid::Uuid;

use super::db;
use crate::auth::{Access, Principal, Resource};
use crate::{ApiError, AppState};

pub fn router() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(list_orgs, create_org))
        .routes(routes!(get_org, rename_org, delete_org))
        .routes(routes!(list_org_members))
        .routes(routes!(set_org_member, remove_org_member))
        .routes(routes!(leave_org))
        .routes(routes!(
            list_org_service_accounts,
            create_org_service_account
        ))
        .routes(routes!(org_audit))
        .routes(routes!(list_all_orgs))
        .routes(routes!(cluster_audit))
        .merge(projects::router())
        .merge(service_accounts::router())
}

/// Org, project and service-account names: what URLs and the CLI show.
/// Lowercase letters, digits and inner dashes, 1-40 long, and never an ID,
/// since paths take either.
pub(crate) fn valid_name(name: &str) -> Result<&str, ApiError> {
    let ok = !name.is_empty()
        && name.len() <= 40
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        && !name.starts_with('-')
        && !name.ends_with('-')
        && name.parse::<Uuid>().is_err();
    if ok {
        Ok(name)
    } else {
        Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "names are 1-40 lowercase letters, digits and dashes, not starting or ending with a dash",
        ))
    }
}

pub(crate) fn org_body(org: orgs::Org, role: Option<String>) -> Org {
    Org {
        id: org.id,
        name: org.name,
        personal: org.personal_of.is_some(),
        created_at: org.created_at,
        role,
    }
}

pub(crate) fn member_body(m: orgs::Member) -> Member {
    Member {
        user_id: m.user_id,
        name: m.name,
        role: m.role,
        created_at: m.created_at,
    }
}

pub(crate) fn service_account_body(sa: orgs::ServiceAccount) -> ServiceAccount {
    ServiceAccount {
        id: sa.id,
        org_id: sa.org_id,
        project_id: sa.project_id,
        name: sa.name,
        role: sa.role,
        created_at: sa.created_at,
    }
}

/// Require a credential manager to hold at least the service account's role
/// in the scope where that account lives. Org admins count as project owners,
/// as they do everywhere else. Cluster roles grant no org access (§18.8).
pub(crate) fn require_service_account_credential_access(
    access: &Access,
    sa: &orgs::ServiceAccount,
) -> Result<(), ApiError> {
    let required = match sa.project_id {
        Some(_) => format!("project:{}", sa.role),
        None => format!("org:{}", sa.role),
    };
    if access.has(&required) {
        Ok(())
    } else {
        Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "cannot manage credentials above your effective role",
        ))
    }
}

pub(crate) fn name_taken(what: &str) -> ApiError {
    ApiError::new(StatusCode::CONFLICT, format!("that {what} name is taken"))
}

/// A user named in a path, by ID or name.
pub(crate) async fn find_user(state: &AppState, key: &str) -> Result<Uuid, ApiError> {
    orgs::find_user(db(state)?, key)
        .await?
        .map(|(id, _)| id)
        .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "no such user"))
}

pub(crate) fn set_member_error(outcome: SetMember) -> ApiError {
    match outcome {
        SetMember::NotFound => ApiError::new(StatusCode::NOT_FOUND, "no such user"),
        SetMember::Personal => ApiError::new(
            StatusCode::CONFLICT,
            "a personal org has only its owner; create a shared org to work with others",
        ),
        SetMember::LastOwner => ApiError::new(
            StatusCode::CONFLICT,
            "that would leave the org without an owner",
        ),
        SetMember::NotInOrg => {
            ApiError::new(StatusCode::CONFLICT, "add them to the project's org first")
        }
        SetMember::Added | SetMember::Changed { .. } | SetMember::Unchanged => {
            unreachable!("not an error")
        }
    }
}

/// The orgs you belong to, your personal org first, with your role in each.
#[utoipa::path(
    get,
    path = "/v1/orgs",
    tag = "orgs",
    operation_id = "list_orgs",
    extensions(("x-roles" = json!(["authenticated"]))),
    responses((status = 200, body = Vec<Org>))
)]
async fn list_orgs(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
) -> Result<Json<Vec<Org>>, ApiError> {
    let db = db(&state)?;
    let out = match &principal {
        Principal::User { id, .. } => orgs::user_orgs(db, *id)
            .await?
            .into_iter()
            .map(|(org, role)| org_body(org, Some(role)))
            .collect(),
        Principal::ServiceAccount {
            org, project, role, ..
        } => orgs::find_org(db, &org.to_string())
            .await?
            .into_iter()
            .map(|o| org_body(o, project.is_none().then(|| role.clone())))
            .collect(),
        _ => Vec::new(),
    };
    Ok(Json(out))
}

/// Create a shared org, which you own.
#[utoipa::path(
    post,
    path = "/v1/orgs",
    tag = "orgs",
    operation_id = "create_org",
    extensions(("x-roles" = json!(["authenticated"]))),
    request_body = CreateOrg,
    responses(
        (status = 201, body = Org),
        (status = 400, body = Problem),
        (status = 409, description = "The name is taken", body = Problem),
    )
)]
async fn create_org(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Json(req): Json<CreateOrg>,
) -> Result<(StatusCode, Json<Org>), ApiError> {
    let Some(user) = principal.user() else {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "only users create orgs",
        ));
    };
    let name = valid_name(&req.name)?;
    match orgs::create_org(db(&state)?, name, user).await? {
        Created::Created(org) => Ok((
            StatusCode::CREATED,
            Json(org_body(org, Some("owner".into()))),
        )),
        Created::NameTaken => Err(name_taken("org")),
    }
}

#[utoipa::path(
    get,
    path = "/v1/orgs/{org}",
    tag = "orgs",
    operation_id = "get_org",
    extensions(
        ("x-roles" = json!(["org:viewer", "cluster:admin"])),
        ("x-resource" = json!({ "kind": "org", "path": "org" })),
    ),
    params(("org" = String, Path, description = "The org's ID or name")),
    responses((status = 200, body = Org), (status = 404, body = Problem))
)]
async fn get_org(
    State(state): State<AppState>,
    Extension(resource): Extension<Resource>,
    Extension(access): Extension<Access>,
) -> Result<Json<Org>, ApiError> {
    let org = orgs::find_org(db(&state)?, &resource.id.to_string())
        .await?
        .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "no such org"))?;
    Ok(Json(org_body(org, access.org)))
}

#[utoipa::path(
    patch,
    path = "/v1/orgs/{org}",
    tag = "orgs",
    operation_id = "rename_org",
    extensions(
        ("x-roles" = json!(["org:owner"])),
        ("x-resource" = json!({ "kind": "org", "path": "org" })),
    ),
    params(("org" = String, Path, description = "The org's ID or name")),
    request_body = RenameOrg,
    responses(
        (status = 200, body = Org),
        (status = 400, body = Problem),
        (status = 409, description = "The name is taken", body = Problem),
    )
)]
async fn rename_org(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Extension(resource): Extension<Resource>,
    Extension(access): Extension<Access>,
    Json(req): Json<RenameOrg>,
) -> Result<Json<Org>, ApiError> {
    let db = db(&state)?;
    let name = valid_name(&req.name)?;
    match orgs::rename_org(db, resource.id, name, &principal.subject()).await? {
        Rename::Renamed => {}
        Rename::NameTaken => return Err(name_taken("org")),
        Rename::NotFound => return Err(ApiError::new(StatusCode::NOT_FOUND, "no such org")),
    }
    let org = orgs::find_org(db, &resource.id.to_string())
        .await?
        .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "no such org"))?;
    Ok(Json(org_body(org, access.org)))
}

/// Delete a shared org with its projects, members and workspaces. Its
/// workspace KEK is shredded at once, so no key to its files is unwrapped
/// again (a reader already holding keys or temporary store credentials keeps
/// them until they expire, and a restore of the database to before the
/// delete brings the KEK back); GC deletes their objects once the backup
/// window has passed. Refused while a machine not yet destroyed still
/// belongs to it. Needs a person's device.
#[utoipa::path(
    delete,
    path = "/v1/orgs/{org}",
    tag = "orgs",
    operation_id = "delete_org",
    extensions(
        ("x-roles" = json!(["org:owner"])),
        ("x-resource" = json!({ "kind": "org", "path": "org" })),
    ),
    params(("org" = String, Path, description = "The org's ID or name")),
    responses(
        (status = 204, description = "Deleted"),
        (status = 409, description = "A personal org, one still in use, or one that changed while it was being deleted", body = Problem),
    )
)]
async fn delete_org(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Extension(resource): Extension<Resource>,
) -> Result<StatusCode, ApiError> {
    match orgs::delete_org(db(&state)?, resource.id, &principal.subject()).await? {
        Delete::Deleted => Ok(StatusCode::NO_CONTENT),
        Delete::NotFound => Err(ApiError::new(StatusCode::NOT_FOUND, "no such org")),
        Delete::Personal => Err(ApiError::new(
            StatusCode::CONFLICT,
            "a personal org goes with its user",
        )),
        Delete::InUse => Err(ApiError::new(
            StatusCode::CONFLICT,
            "the org still has machines; destroy them first",
        )),
        Delete::Changed => Err(ApiError::new(
            StatusCode::CONFLICT,
            "the org changed while it was being deleted; try again",
        )),
    }
}

#[utoipa::path(
    get,
    path = "/v1/orgs/{org}/members",
    tag = "orgs",
    operation_id = "list_org_members",
    extensions(
        ("x-roles" = json!(["org:viewer"])),
        ("x-resource" = json!({ "kind": "org", "path": "org" })),
    ),
    params(("org" = String, Path, description = "The org's ID or name")),
    responses((status = 200, body = Vec<Member>))
)]
async fn list_org_members(
    State(state): State<AppState>,
    Extension(resource): Extension<Resource>,
) -> Result<Json<Vec<Member>>, ApiError> {
    let members = orgs::org_members(db(&state)?, resource.id).await?;
    Ok(Json(members.into_iter().map(member_body).collect()))
}

/// Add a user to the org, or change their role. Only owners make or unmake
/// owners, and an org always keeps one.
#[utoipa::path(
    put,
    path = "/v1/orgs/{org}/members/{user}",
    tag = "orgs",
    operation_id = "set_org_member",
    extensions(
        ("x-roles" = json!(["org:admin"])),
        ("x-resource" = json!({ "kind": "org", "path": "org" })),
    ),
    params(
        ("org" = String, Path, description = "The org's ID or name"),
        ("user" = String, Path, description = "The user's ID or name"),
    ),
    request_body = SetOrgRole,
    responses(
        (status = 200, body = Vec<Member>),
        (status = 403, body = Problem),
        (status = 404, body = Problem),
        (status = 409, body = Problem),
    )
)]
async fn set_org_member(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Extension(resource): Extension<Resource>,
    Extension(access): Extension<Access>,
    Path((_scope, user)): Path<(String, String)>,
    Json(req): Json<SetOrgRole>,
) -> Result<Json<Vec<Member>>, ApiError> {
    let db = db(&state)?;
    let user = find_user(&state, &user).await?;
    let current = orgs::org_role(db, resource.id, user).await?;
    let role = req.role.as_str();
    if (role == "owner" || current.as_deref() == Some("owner")) && !access.has("org:owner") {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "only owners make or change owners",
        ));
    }
    match orgs::set_org_member(db, resource.id, user, role, &principal.subject()).await? {
        SetMember::Added | SetMember::Changed { .. } | SetMember::Unchanged => {}
        other => return Err(set_member_error(other)),
    }
    let members = orgs::org_members(db, resource.id).await?;
    Ok(Json(members.into_iter().map(member_body).collect()))
}

/// Remove a user from the org and its projects.
#[utoipa::path(
    delete,
    path = "/v1/orgs/{org}/members/{user}",
    tag = "orgs",
    operation_id = "remove_org_member",
    extensions(
        ("x-roles" = json!(["org:admin"])),
        ("x-resource" = json!({ "kind": "org", "path": "org" })),
    ),
    params(
        ("org" = String, Path, description = "The org's ID or name"),
        ("user" = String, Path, description = "The user's ID or name"),
    ),
    responses(
        (status = 204, description = "Removed"),
        (status = 404, body = Problem),
        (status = 409, description = "They're the last owner", body = Problem),
    )
)]
async fn remove_org_member(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Extension(resource): Extension<Resource>,
    Extension(access): Extension<Access>,
    Path((_scope, user)): Path<(String, String)>,
) -> Result<StatusCode, ApiError> {
    let db = db(&state)?;
    let user = find_user(&state, &user).await?;
    if orgs::org_role(db, resource.id, user).await?.as_deref() == Some("owner")
        && !access.has("org:owner")
    {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "only owners remove owners",
        ));
    }
    remove(db, resource.id, user, &principal).await
}

/// Leave the org and its projects.
#[utoipa::path(
    post,
    path = "/v1/orgs/{org}/leave",
    tag = "orgs",
    operation_id = "leave_org",
    extensions(
        ("x-roles" = json!(["org:viewer"])),
        ("x-resource" = json!({ "kind": "org", "path": "org" })),
    ),
    params(("org" = String, Path, description = "The org's ID or name")),
    responses(
        (status = 204, description = "Left"),
        (status = 409, description = "You're the last owner", body = Problem),
    )
)]
async fn leave_org(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Extension(resource): Extension<Resource>,
) -> Result<StatusCode, ApiError> {
    let Some(user) = principal.user() else {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "only users leave orgs",
        ));
    };
    remove(db(&state)?, resource.id, user, &principal).await
}

async fn remove(
    db: &anastro_db::Db,
    org: Uuid,
    user: Uuid,
    principal: &Principal,
) -> Result<StatusCode, ApiError> {
    match orgs::remove_org_member(db, org, user, &principal.subject()).await? {
        Remove::Removed => Ok(StatusCode::NO_CONTENT),
        Remove::NotMember => Err(ApiError::new(
            StatusCode::NOT_FOUND,
            "not a member of this org",
        )),
        Remove::LastOwner => Err(ApiError::new(
            StatusCode::CONFLICT,
            "the org's last owner can't leave it; make someone else an owner first",
        )),
    }
}

/// The org's service accounts, its projects' included.
#[utoipa::path(
    get,
    path = "/v1/orgs/{org}/service-accounts",
    tag = "orgs",
    operation_id = "list_org_service_accounts",
    extensions(
        ("x-roles" = json!(["org:admin"])),
        ("x-resource" = json!({ "kind": "org", "path": "org" })),
    ),
    params(("org" = String, Path, description = "The org's ID or name")),
    responses((status = 200, body = Vec<ServiceAccount>))
)]
async fn list_org_service_accounts(
    State(state): State<AppState>,
    Extension(resource): Extension<Resource>,
) -> Result<Json<Vec<ServiceAccount>>, ApiError> {
    let sas = orgs::list_service_accounts(db(&state)?, resource.id, None).await?;
    Ok(Json(sas.into_iter().map(service_account_body).collect()))
}

/// A service account with a role in the whole org. Only owners make owners.
#[utoipa::path(
    post,
    path = "/v1/orgs/{org}/service-accounts",
    tag = "orgs",
    operation_id = "create_org_service_account",
    extensions(
        ("x-roles" = json!(["org:admin"])),
        ("x-resource" = json!({ "kind": "org", "path": "org" })),
    ),
    params(("org" = String, Path, description = "The org's ID or name")),
    request_body = CreateOrgServiceAccount,
    responses(
        (status = 201, body = ServiceAccount),
        (status = 409, description = "The name is taken", body = Problem),
    )
)]
async fn create_org_service_account(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Extension(resource): Extension<Resource>,
    Extension(access): Extension<Access>,
    Json(req): Json<CreateOrgServiceAccount>,
) -> Result<(StatusCode, Json<ServiceAccount>), ApiError> {
    let name = valid_name(&req.name)?;
    let role = req.role.as_str();
    if role == "owner" && !access.has("org:owner") {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "only owners make owners",
        ));
    }
    let created = orgs::create_service_account(
        db(&state)?,
        resource.id,
        None,
        name,
        role,
        principal.user(),
        &principal.subject(),
    )
    .await?;
    match created {
        Created::Created(sa) => Ok((StatusCode::CREATED, Json(service_account_body(sa)))),
        Created::NameTaken => Err(name_taken("service account")),
    }
}

#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub(crate) struct AuditQuery {
    /// Only this project's records.
    project: Option<Uuid>,
    /// Who acted: `user:<id>`, `service_account:<id>`, ...
    actor: Option<String>,
    /// An operation ID (`create_project`) or event type (`org.member.added`).
    action: Option<String>,
    /// Only what was done on this user's behalf: by their threads, or by a
    /// model through `/mcp`.
    acting_as: Option<Uuid>,
    /// `allow` or `deny`, for requests.
    decision: Option<String>,
    /// Only records from this moment on (RFC 3339).
    #[serde(default, with = "time::serde::rfc3339::option")]
    #[param(value_type = Option<String>)]
    since: Option<time::OffsetDateTime>,
    /// Only records before this moment (RFC 3339).
    #[serde(default, with = "time::serde::rfc3339::option")]
    #[param(value_type = Option<String>)]
    until: Option<time::OffsetDateTime>,
    /// Only records older than this ID, to page back.
    before: Option<i64>,
    /// At most this many, newest first (default 100, at most 1000).
    limit: Option<u16>,
}

impl AuditQuery {
    fn filter(self, org: Option<Uuid>) -> AuditFilter {
        AuditFilter {
            org,
            project: self.project,
            actor: self.actor,
            action: self.action,
            acting_as: self.acting_as,
            decision: self.decision,
            since: self.since,
            until: self.until,
            before: self.before,
            limit: self.limit.unwrap_or(100).clamp(1, 1000).into(),
        }
    }
}

fn audit_body(e: orgs::Event) -> AuditEvent {
    AuditEvent {
        id: e.id,
        type_: e.type_,
        subject: e.subject,
        payload: e.payload,
        created_at: e.created_at,
    }
}

/// The org's audit log (§18.7): requests on its resources, and changes to its
/// members, projects and service accounts.
#[utoipa::path(
    get,
    path = "/v1/orgs/{org}/audit",
    tag = "orgs",
    operation_id = "org_audit",
    extensions(
        ("x-roles" = json!(["org:admin"])),
        ("x-resource" = json!({ "kind": "org", "path": "org" })),
    ),
    params(("org" = String, Path, description = "The org's ID or name"), AuditQuery),
    responses((status = 200, body = Vec<AuditEvent>))
)]
async fn org_audit(
    State(state): State<AppState>,
    Extension(resource): Extension<Resource>,
    Query(q): Query<AuditQuery>,
) -> Result<Json<Vec<AuditEvent>>, ApiError> {
    let events = orgs::audit_events(db(&state)?, &q.filter(Some(resource.id))).await?;
    Ok(Json(events.into_iter().map(audit_body).collect()))
}

/// Every org in the cluster: metadata only. Cluster roles grant nothing
/// inside an org (§18.8).
#[utoipa::path(
    get,
    path = "/v1/cluster/orgs",
    tag = "cluster",
    operation_id = "list_all_orgs",
    extensions(("x-roles" = json!(["cluster:admin"]))),
    responses((status = 200, body = Vec<Org>))
)]
async fn list_all_orgs(State(state): State<AppState>) -> Result<Json<Vec<Org>>, ApiError> {
    let all = orgs::list_orgs(db(&state)?).await?;
    Ok(Json(all.into_iter().map(|o| org_body(o, None)).collect()))
}

/// The whole cluster's audit log (§18.7).
#[utoipa::path(
    get,
    path = "/v1/cluster/audit",
    tag = "cluster",
    operation_id = "cluster_audit",
    extensions(("x-roles" = json!(["cluster:admin"]))),
    params(AuditQuery),
    responses((status = 200, body = Vec<AuditEvent>))
)]
async fn cluster_audit(
    State(state): State<AppState>,
    Query(q): Query<AuditQuery>,
) -> Result<Json<Vec<AuditEvent>>, ApiError> {
    let events = orgs::audit_events(db(&state)?, &q.filter(None)).await?;
    Ok(Json(events.into_iter().map(audit_body).collect()))
}
