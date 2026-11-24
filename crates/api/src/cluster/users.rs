//! The cluster's users, for cluster admins (§18.1, §18.9): who they are,
//! disabling and enabling them, and their cluster roles.

use anastro_api_types::Problem;
use anastro_api_types::orgs::{SetClusterRole, User};
use anastro_db::auth::{self, UserChange};
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::{Extension, Json};
use serde::Deserialize;
use utoipa::IntoParams;
use utoipa_axum::{router::OpenApiRouter, routes};

use super::db;
use super::orgs::find_user;
use crate::auth::Principal;
use crate::{ApiError, AppState};

pub fn router() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(list_users))
        .routes(routes!(disable_user))
        .routes(routes!(enable_user))
        .routes(routes!(set_cluster_role))
}

fn user_body(u: auth::User) -> User {
    User {
        id: u.id,
        name: u.name,
        email: u.email,
        cluster_role: u.cluster_role,
        disabled_at: u.disabled_at,
        created_at: u.created_at,
    }
}

fn changed(outcome: UserChange) -> Result<Json<User>, ApiError> {
    match outcome {
        UserChange::Changed(u) | UserChange::Unchanged(u) => Ok(Json(user_body(u))),
        UserChange::NotFound => Err(ApiError::new(StatusCode::NOT_FOUND, "no such user")),
        UserChange::Yourself => Err(ApiError::new(
            StatusCode::CONFLICT,
            "you can't disable yourself",
        )),
        UserChange::LastAdmin => Err(ApiError::new(
            StatusCode::CONFLICT,
            "that would leave the cluster without an enabled cluster admin",
        )),
        UserChange::NotAdmin => Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "only cluster admins change users",
        )),
    }
}

fn caller(principal: &Principal) -> Result<uuid::Uuid, ApiError> {
    principal
        .user()
        .ok_or_else(|| ApiError::new(StatusCode::FORBIDDEN, "only users change users"))
}

#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
struct UsersQuery {
    /// Only disabled users, or only enabled ones.
    disabled: Option<bool>,
}

/// Every user in the cluster, by name.
#[utoipa::path(
    get,
    path = "/v1/cluster/users",
    tag = "cluster",
    operation_id = "list_users",
    extensions(("x-roles" = json!(["cluster:admin"]))),
    params(UsersQuery),
    responses((status = 200, body = Vec<User>))
)]
async fn list_users(
    State(state): State<AppState>,
    Query(q): Query<UsersQuery>,
) -> Result<Json<Vec<User>>, ApiError> {
    let users = auth::list_users(db(&state)?, q.disabled).await?;
    Ok(Json(users.into_iter().map(user_body).collect()))
}

/// Disable a user: they keep their history, devices and keys, but can't
/// authenticate, and their threads stop. Not yourself, and not the last
/// enabled cluster admin. A sensitive action.
#[utoipa::path(
    post,
    path = "/v1/cluster/users/{user}/disable",
    tag = "cluster",
    operation_id = "disable_user",
    extensions(("x-roles" = json!(["cluster:admin"]))),
    params(("user" = String, Path, description = "The user's ID or name")),
    responses(
        (status = 200, body = User),
        (status = 404, body = Problem),
        (status = 409, description = "You, or the last enabled cluster admin", body = Problem),
    )
)]
async fn disable_user(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Path(user): Path<String>,
) -> Result<Json<User>, ApiError> {
    let by = caller(&principal)?;
    let user = find_user(&state, &user).await?;
    changed(auth::set_user_disabled(db(&state)?, user, true, by).await?)
}

/// Enable a disabled user again. A sensitive action.
#[utoipa::path(
    post,
    path = "/v1/cluster/users/{user}/enable",
    tag = "cluster",
    operation_id = "enable_user",
    extensions(("x-roles" = json!(["cluster:admin"]))),
    params(("user" = String, Path, description = "The user's ID or name")),
    responses((status = 200, body = User), (status = 404, body = Problem))
)]
async fn enable_user(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Path(user): Path<String>,
) -> Result<Json<User>, ApiError> {
    let by = caller(&principal)?;
    let user = find_user(&state, &user).await?;
    changed(auth::set_user_disabled(db(&state)?, user, false, by).await?)
}

/// Set a user's cluster role, or take it away. The cluster keeps an enabled
/// cluster admin. A sensitive action.
#[utoipa::path(
    put,
    path = "/v1/cluster/users/{user}/cluster-role",
    tag = "cluster",
    operation_id = "set_cluster_role",
    extensions(("x-roles" = json!(["cluster:admin"]))),
    params(("user" = String, Path, description = "The user's ID or name")),
    request_body = SetClusterRole,
    responses(
        (status = 200, body = User),
        (status = 404, body = Problem),
        (status = 409, description = "The last enabled cluster admin", body = Problem),
    )
)]
async fn set_cluster_role(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Path(user): Path<String>,
    Json(req): Json<SetClusterRole>,
) -> Result<Json<User>, ApiError> {
    let by = caller(&principal)?;
    let user = find_user(&state, &user).await?;
    let role = req.cluster_role.map(|r| r.as_str());
    changed(auth::set_cluster_role(db(&state)?, user, role, by).await?)
}
