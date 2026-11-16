//! API tokens (§18.2, §18.4): personal ones, which a user makes for
//! themselves, and a service account's, made by whoever manages it. Each is
//! narrowed to projects and operations and expires; it is shown once.

use std::collections::BTreeSet;
use std::sync::OnceLock;

use anastro_api_types::Problem;
use anastro_api_types::credentials::{ApiToken, CreateApiToken};
use anastro_db::api_tokens::{self, NewToken, Owner};
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::{Extension, Json};
use utoipa_axum::{router::OpenApiRouter, routes};
use uuid::Uuid;

use super::db;
use crate::auth::resource::{self, Kind};
use crate::auth::{Access, Principal, Resource, token};
use crate::{ApiError, AppState};

pub fn router() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(list_api_tokens, create_api_token))
        .routes(routes!(revoke_api_token))
        .routes(routes!(
            list_service_account_api_tokens,
            create_service_account_api_token
        ))
        .routes(routes!(revoke_service_account_api_token))
}

/// Every operation ID on the cluster API, for checking scopes.
fn operations() -> &'static BTreeSet<String> {
    static OPS: OnceLock<BTreeSet<String>> = OnceLock::new();
    OPS.get_or_init(|| {
        crate::cluster_openapi()
            .paths
            .paths
            .values()
            .flat_map(|item| {
                [
                    &item.get,
                    &item.put,
                    &item.post,
                    &item.delete,
                    &item.patch,
                    &item.head,
                    &item.options,
                ]
                .into_iter()
                .flatten()
                .filter_map(|op| op.operation_id.clone())
                .collect::<Vec<_>>()
            })
            .collect()
    })
}

fn body(t: api_tokens::ApiToken, token: Option<String>) -> ApiToken {
    ApiToken {
        prefix: api_tokens::display_prefix(t.id),
        id: t.id,
        name: t.name,
        projects: t.projects,
        scopes: t.scopes,
        created_at: t.created_at,
        expires_at: t.expires_at,
        last_used_at: t.last_used_at,
        token,
    }
}

/// Check a request for a token whose bearer will be `owner`: a name, an
/// expiry within `[auth] api_token_max_ttl`, known operations, and only
/// projects `owner` reaches.
async fn new_token(
    state: &AppState,
    owner: &Principal,
    req: &CreateApiToken,
) -> Result<(String, time::OffsetDateTime, Vec<String>), ApiError> {
    let name = req.name.as_deref().map(str::trim).unwrap_or("token");
    if name.is_empty() || name.chars().count() > 64 || name.chars().any(char::is_control) {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "name must be 1-64 printable characters",
        ));
    }
    let max = state.auth.api_token_max.as_secs();
    if req.ttl_seconds < 60 || req.ttl_seconds > max {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            format!("ttl_seconds must be between 60 and {max} ([auth] api_token_max_ttl)"),
        ));
    }
    let expires_at = time::OffsetDateTime::now_utc()
        + time::Duration::seconds(i64::try_from(req.ttl_seconds).unwrap_or(i64::MAX));
    let mut scopes: Vec<String> = req.scopes.clone().unwrap_or_default();
    scopes.sort();
    scopes.dedup();
    if let Some(bad) = scopes
        .iter()
        .find(|s| *s != token::READ_SCOPE && !operations().contains(*s))
    {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            format!("{bad:?} is no operation: scopes are operation IDs, or `read`"),
        ));
    }
    if let Some(projects) = &req.projects {
        if projects.is_empty() {
            return Err(ApiError::new(
                StatusCode::BAD_REQUEST,
                "projects is empty: leave it out for wherever the owner reaches",
            ));
        }
        let db = db(state)?;
        for p in projects {
            resource::require(db, owner, Kind::Project, &p.to_string(), "project:viewer").await?;
        }
    }
    Ok((name.to_owned(), expires_at, scopes))
}

/// Your API tokens.
#[utoipa::path(
    get,
    path = "/v1/auth/tokens",
    tag = "auth",
    operation_id = "list_api_tokens",
    extensions(("x-roles" = json!(["authenticated"]))),
    responses((status = 200, body = Vec<ApiToken>))
)]
async fn list_api_tokens(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
) -> Result<Json<Vec<ApiToken>>, ApiError> {
    let user = user(&principal)?;
    let list = api_tokens::list(db(&state)?, Owner::User(user)).await?;
    Ok(Json(list.into_iter().map(|t| body(t, None)).collect()))
}

fn user(principal: &Principal) -> Result<Uuid, ApiError> {
    principal
        .user()
        .ok_or_else(|| ApiError::new(StatusCode::FORBIDDEN, "only users have personal tokens"))
}

/// Make yourself an API token, for a script or CI: it acts as you, within
/// its projects and scopes, until it expires. Shown once. A token can't make
/// another.
#[utoipa::path(
    post,
    path = "/v1/auth/tokens",
    tag = "auth",
    operation_id = "create_api_token",
    extensions(("x-roles" = json!(["authenticated"]))),
    request_body = CreateApiToken,
    responses(
        (status = 201, body = ApiToken),
        (status = 400, body = Problem),
        (status = 403, body = Problem),
    )
)]
async fn create_api_token(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Json(req): Json<CreateApiToken>,
) -> Result<(StatusCode, Json<ApiToken>), ApiError> {
    let user = user(&principal)?;
    let (name, expires_at, scopes) = new_token(&state, &principal, &req).await?;
    let db = db(&state)?;
    let issued = api_tokens::create(
        db,
        &NewToken {
            owner: Owner::User(user),
            name: &name,
            projects: req.projects.as_deref(),
            scopes: &scopes,
            expires_at,
            created_by: Some(user),
            org: None,
        },
    )
    .await?;
    created(db, Owner::User(user), issued).await
}

async fn created(
    db: &anastro_db::Db,
    owner: Owner,
    issued: api_tokens::Issued,
) -> Result<(StatusCode, Json<ApiToken>), ApiError> {
    let t = api_tokens::list(db, owner)
        .await?
        .into_iter()
        .find(|t| t.id == issued.id)
        .ok_or_else(|| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, "the token vanished"))?;
    Ok((StatusCode::CREATED, Json(body(t, Some(issued.token)))))
}

/// Revoke one of your API tokens.
#[utoipa::path(
    delete,
    path = "/v1/auth/tokens/{id}",
    tag = "auth",
    operation_id = "revoke_api_token",
    extensions(("x-roles" = json!(["authenticated"]))),
    params(("id" = Uuid, Path)),
    responses(
        (status = 204, description = "Revoked"),
        (status = 404, description = "Not one of yours", body = Problem),
    )
)]
async fn revoke_api_token(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Path(id): Path<Uuid>,
) -> Result<StatusCode, ApiError> {
    let user = user(&principal)?;
    if api_tokens::revoke(
        db(&state)?,
        Owner::User(user),
        id,
        None,
        &principal.subject(),
    )
    .await?
    {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(ApiError::new(
            StatusCode::NOT_FOUND,
            "not one of your tokens",
        ))
    }
}

async fn service_account(
    state: &AppState,
    resource: &Resource,
) -> Result<anastro_db::orgs::ServiceAccount, ApiError> {
    anastro_db::orgs::get_service_account(db(state)?, resource.id)
        .await?
        .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "no such service account"))
}

/// A service account's API tokens.
#[utoipa::path(
    get,
    path = "/v1/service-accounts/{service_account}/api-tokens",
    tag = "service-accounts",
    operation_id = "list_service_account_api_tokens",
    extensions(
        ("x-roles" = json!(["org:admin", "project:owner"])),
        ("x-resource" = json!({ "kind": "service_account", "path": "service_account" })),
    ),
    params(("service_account" = Uuid, Path)),
    responses((status = 200, body = Vec<ApiToken>), (status = 404, body = Problem))
)]
async fn list_service_account_api_tokens(
    State(state): State<AppState>,
    Extension(resource): Extension<Resource>,
) -> Result<Json<Vec<ApiToken>>, ApiError> {
    let list = api_tokens::list(db(&state)?, Owner::ServiceAccount(resource.id)).await?;
    Ok(Json(list.into_iter().map(|t| body(t, None)).collect()))
}

/// Make a service account an API token: longer-lived than its short tokens
/// (up to `[auth] api_token_max_ttl`), narrowed to projects and scopes it
/// reaches. Shown once.
#[utoipa::path(
    post,
    path = "/v1/service-accounts/{service_account}/api-tokens",
    tag = "service-accounts",
    operation_id = "create_service_account_api_token",
    extensions(
        ("x-roles" = json!(["org:admin", "project:owner"])),
        ("x-resource" = json!({ "kind": "service_account", "path": "service_account" })),
    ),
    params(("service_account" = Uuid, Path)),
    request_body = CreateApiToken,
    responses(
        (status = 201, body = ApiToken),
        (status = 400, body = Problem),
        (status = 404, body = Problem),
    )
)]
async fn create_service_account_api_token(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Extension(resource): Extension<Resource>,
    Extension(access): Extension<Access>,
    Json(req): Json<CreateApiToken>,
) -> Result<(StatusCode, Json<ApiToken>), ApiError> {
    let sa = service_account(&state, &resource).await?;
    super::orgs::require_service_account_credential_access(&access, &sa)?;
    let (name, expires_at, scopes) = new_token(&state, &Principal::from(sa.clone()), &req).await?;
    let db = db(&state)?;
    let owner = Owner::ServiceAccount(sa.id);
    let issued = api_tokens::create(
        db,
        &NewToken {
            owner,
            name: &name,
            projects: req.projects.as_deref(),
            scopes: &scopes,
            expires_at,
            created_by: principal.user(),
            org: Some(sa.org_id),
        },
    )
    .await?;
    created(db, owner, issued).await
}

/// Revoke one of a service account's API tokens.
#[utoipa::path(
    delete,
    path = "/v1/service-accounts/{service_account}/api-tokens/{id}",
    tag = "service-accounts",
    operation_id = "revoke_service_account_api_token",
    extensions(
        ("x-roles" = json!(["org:admin", "project:owner"])),
        ("x-resource" = json!({ "kind": "service_account", "path": "service_account" })),
    ),
    params(("service_account" = Uuid, Path), ("id" = Uuid, Path)),
    responses(
        (status = 204, description = "Revoked"),
        (status = 404, body = Problem),
    )
)]
async fn revoke_service_account_api_token(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Extension(resource): Extension<Resource>,
    Extension(access): Extension<Access>,
    Path((_service_account, id)): Path<(Uuid, Uuid)>,
) -> Result<StatusCode, ApiError> {
    let sa = service_account(&state, &resource).await?;
    super::orgs::require_service_account_credential_access(&access, &sa)?;
    if api_tokens::revoke(
        db(&state)?,
        Owner::ServiceAccount(sa.id),
        id,
        Some(sa.org_id),
        &principal.subject(),
    )
    .await?
    {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(ApiError::new(StatusCode::NOT_FOUND, "no such token"))
    }
}
