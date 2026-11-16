//! Service accounts (§18.1): non-human principals for automation, owned by an
//! org or a project, that authenticate only with API keys (§18.4).
//! Org admins manage the org's; project owners (and so org admins) a
//! project's.

use anastro_api_types::Problem;
use anastro_api_types::orgs::ServiceAccount;
use anastro_db::orgs;
use axum::extract::State;
use axum::http::StatusCode;
use axum::{Extension, Json};
use utoipa_axum::{router::OpenApiRouter, routes};

use super::{require_service_account_credential_access, service_account_body};
use crate::auth::{Access, Principal, Resource};
use crate::cluster::db;
use crate::{ApiError, AppState};

pub fn router() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(get_service_account, delete_service_account))
        .routes(routes!(revoke_service_account_keys))
}

async fn load(state: &AppState, resource: &Resource) -> Result<orgs::ServiceAccount, ApiError> {
    orgs::get_service_account(db(state)?, resource.id)
        .await?
        .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "no such service account"))
}

#[utoipa::path(
    get,
    path = "/v1/service-accounts/{service_account}",
    tag = "service-accounts",
    operation_id = "get_service_account",
    extensions(
        ("x-roles" = json!(["org:admin", "project:viewer"])),
        ("x-resource" = json!({ "kind": "service_account", "path": "service_account" })),
    ),
    params(("service_account" = uuid::Uuid, Path)),
    responses((status = 200, body = ServiceAccount), (status = 404, body = Problem))
)]
async fn get_service_account(
    State(state): State<AppState>,
    Extension(resource): Extension<Resource>,
) -> Result<Json<ServiceAccount>, ApiError> {
    Ok(Json(service_account_body(load(&state, &resource).await?)))
}

/// Delete a service account. Its tokens stop working at once.
#[utoipa::path(
    delete,
    path = "/v1/service-accounts/{service_account}",
    tag = "service-accounts",
    operation_id = "delete_service_account",
    extensions(
        ("x-roles" = json!(["org:admin", "project:owner"])),
        ("x-resource" = json!({ "kind": "service_account", "path": "service_account" })),
    ),
    params(("service_account" = uuid::Uuid, Path)),
    responses((status = 204, description = "Deleted"), (status = 404, body = Problem))
)]
async fn delete_service_account(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Extension(resource): Extension<Resource>,
) -> Result<StatusCode, ApiError> {
    if orgs::delete_service_account(db(&state)?, resource.id, &principal.subject()).await? {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(ApiError::new(
            StatusCode::NOT_FOUND,
            "no such service account",
        ))
    }
}

/// Make every API key the service account was given so far stop working.
#[utoipa::path(
    post,
    path = "/v1/service-accounts/{service_account}/revoke-keys",
    tag = "service-accounts",
    operation_id = "revoke_service_account_keys",
    extensions(
        ("x-roles" = json!(["org:admin", "project:owner"])),
        ("x-resource" = json!({ "kind": "service_account", "path": "service_account" })),
    ),
    params(("service_account" = uuid::Uuid, Path)),
    responses((status = 204, description = "Revoked"), (status = 404, body = Problem))
)]
async fn revoke_service_account_keys(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Extension(resource): Extension<Resource>,
    Extension(access): Extension<Access>,
) -> Result<StatusCode, ApiError> {
    let sa = load(&state, &resource).await?;
    require_service_account_credential_access(&access, &sa)?;
    if orgs::revoke_service_account_keys(db(&state)?, sa.id, &principal.subject()).await? {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(ApiError::new(
            StatusCode::NOT_FOUND,
            "no such service account",
        ))
    }
}
