//! Service accounts (§18.1): non-human principals for automation, owned by an
//! org or a project, that authenticate only with short-lived tokens (§18.4).
//! Org admins manage the org's; project owners (and so org admins) a
//! project's.

use anastro_api_types::Problem;
use anastro_api_types::orgs::{CreateServiceAccountToken, ServiceAccount, ServiceAccountToken};
use anastro_db::orgs;
use axum::extract::State;
use axum::http::StatusCode;
use axum::{Extension, Json};
use utoipa_axum::{router::OpenApiRouter, routes};

use super::{require_service_account_credential_access, service_account_body};
use crate::auth::{Access, Principal, Resource, token};
use crate::cluster::db;
use crate::{ApiError, AppState};

pub fn router() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(get_service_account, delete_service_account))
        .routes(routes!(create_service_account_token))
        .routes(routes!(revoke_service_account_tokens))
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

/// Issue a short-lived token for a service account, for CI or a scheduled
/// job. Shown once. A service account can't mint its own.
#[utoipa::path(
    post,
    path = "/v1/service-accounts/{service_account}/tokens",
    tag = "service-accounts",
    operation_id = "create_service_account_token",
    extensions(
        ("x-roles" = json!(["org:admin", "project:owner"])),
        ("x-resource" = json!({ "kind": "service_account", "path": "service_account" })),
    ),
    params(("service_account" = uuid::Uuid, Path)),
    request_body = CreateServiceAccountToken,
    responses(
        (status = 201, body = ServiceAccountToken),
        (status = 400, description = "ttl_seconds out of range", body = Problem),
    )
)]
async fn create_service_account_token(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Extension(resource): Extension<Resource>,
    Extension(access): Extension<Access>,
    Json(req): Json<CreateServiceAccountToken>,
) -> Result<(StatusCode, Json<ServiceAccountToken>), ApiError> {
    let ttl = req
        .ttl_seconds
        .map_or(token::DEFAULT_TTL, |s| time::Duration::seconds(s.into()));
    if ttl < time::Duration::minutes(1) || ttl > token::MAX_TTL {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            format!(
                "ttl_seconds must be between 60 and {}",
                token::MAX_TTL.whole_seconds()
            ),
        ));
    }
    let sa = load(&state, &resource).await?;
    require_service_account_credential_access(&access, &sa)?;
    let secret = token::generate();
    let expires_at = time::OffsetDateTime::now_utc() + ttl;
    orgs::add_service_account_token(
        db(&state)?,
        &sa,
        &token::hash(&secret),
        expires_at,
        principal.user(),
        &principal.subject(),
    )
    .await?;
    Ok((
        StatusCode::CREATED,
        Json(ServiceAccountToken {
            token: secret,
            expires_at,
        }),
    ))
}

/// Make every token issued to the service account so far stop working.
#[utoipa::path(
    post,
    path = "/v1/service-accounts/{service_account}/revoke-tokens",
    tag = "service-accounts",
    operation_id = "revoke_service_account_tokens",
    extensions(
        ("x-roles" = json!(["org:admin", "project:owner"])),
        ("x-resource" = json!({ "kind": "service_account", "path": "service_account" })),
    ),
    params(("service_account" = uuid::Uuid, Path)),
    responses((status = 204, description = "Revoked"), (status = 404, body = Problem))
)]
async fn revoke_service_account_tokens(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Extension(resource): Extension<Resource>,
    Extension(access): Extension<Access>,
) -> Result<StatusCode, ApiError> {
    let sa = load(&state, &resource).await?;
    require_service_account_credential_access(&access, &sa)?;
    if orgs::revoke_service_account_tokens(db(&state)?, sa.id, &principal.subject()).await? {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(ApiError::new(
            StatusCode::NOT_FOUND,
            "no such service account",
        ))
    }
}
