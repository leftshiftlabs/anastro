//! API keys (§18.2, §18.4): personal ones, which a user makes for
//! themselves, and a service account's, made by whoever manages it. Each is
//! narrowed to projects and operations and expires. The client makes the key
//! pair; only the public key comes here, and the secret never does.

use std::collections::BTreeSet;
use std::sync::OnceLock;

use anastro_api_types::Problem;
use anastro_api_types::credentials::{ApiKey, CreateApiKey};
use anastro_db::api_keys::{self, CreateError, NewKey, Owner};
use anastro_iroh_transport::EndpointId;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::{Extension, Json};
use utoipa_axum::{router::OpenApiRouter, routes};
use uuid::Uuid;

use super::db;
use crate::auth::resource::{self, Kind};
use crate::auth::{Access, Principal, Resource, key};
use crate::{ApiError, AppState};

pub fn router() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(list_api_keys, create_api_key))
        .routes(routes!(revoke_api_key))
        .routes(routes!(
            list_service_account_api_keys,
            create_service_account_api_key
        ))
        .routes(routes!(revoke_service_account_api_key))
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

fn body(k: api_keys::ApiKey) -> ApiKey {
    ApiKey {
        id: k.id,
        name: k.name,
        endpoint_id: k.endpoint_id,
        projects: k.projects,
        scopes: k.scopes,
        created_at: k.created_at,
        expires_at: k.expires_at,
        last_used_at: k.last_used_at,
    }
}

/// A checked request for a key whose holder will be `owner`.
struct Checked {
    name: String,
    endpoint_id: String,
    expires_at: time::OffsetDateTime,
    scopes: Vec<String>,
}

/// Check a request for a key whose holder will be `owner`: a name, a
/// public key, an expiry within `[auth] api_key_max_ttl`, known operations,
/// and only projects `owner` reaches.
async fn check(
    state: &AppState,
    owner: &Principal,
    req: &CreateApiKey,
) -> Result<Checked, ApiError> {
    let bad = |m: String| ApiError::new(StatusCode::BAD_REQUEST, m);
    let name = req.name.as_deref().map(str::trim).unwrap_or("key");
    if name.is_empty() || name.chars().count() > 64 || name.chars().any(char::is_control) {
        return Err(bad("name must be 1-64 printable characters".into()));
    }
    let endpoint_id = req
        .endpoint_id
        .trim()
        .parse::<EndpointId>()
        .map_err(|_| bad("endpoint_id must be an iroh endpoint ID (the key's public half)".into()))?
        .to_string();
    let max = state.auth.api_key_max.as_secs();
    if req.ttl_seconds < 60 || req.ttl_seconds > max {
        return Err(bad(format!(
            "ttl_seconds must be between 60 and {max} ([auth] api_key_max_ttl)"
        )));
    }
    let expires_at = time::OffsetDateTime::now_utc()
        + time::Duration::seconds(i64::try_from(req.ttl_seconds).unwrap_or(i64::MAX));
    let mut scopes: Vec<String> = req.scopes.clone().unwrap_or_default();
    scopes.sort();
    scopes.dedup();
    if let Some(s) = scopes
        .iter()
        .find(|s| *s != key::READ_SCOPE && !operations().contains(*s))
    {
        return Err(bad(format!(
            "{s:?} is no operation: scopes are operation IDs, or `read`"
        )));
    }
    if let Some(projects) = &req.projects {
        if projects.is_empty() {
            return Err(bad(
                "projects is empty: leave it out for wherever the owner reaches".into(),
            ));
        }
        let db = db(state)?;
        for p in projects {
            resource::require(db, owner, Kind::Project, &p.to_string(), "project:viewer").await?;
        }
    }
    Ok(Checked {
        name: name.to_owned(),
        endpoint_id,
        expires_at,
        scopes,
    })
}

/// Register a checked key and answer with it.
async fn register(
    db: &anastro_db::Db,
    owner: Owner,
    c: Checked,
    projects: Option<&[Uuid]>,
    created_by: Option<Uuid>,
    org: Option<Uuid>,
) -> Result<(StatusCode, Json<ApiKey>), ApiError> {
    let id = api_keys::create(
        db,
        &NewKey {
            owner,
            name: &c.name,
            endpoint_id: &c.endpoint_id,
            projects,
            scopes: &c.scopes,
            expires_at: c.expires_at,
            created_by,
            org,
        },
    )
    .await
    .map_err(|e| match e {
        CreateError::Taken => ApiError::new(
            StatusCode::CONFLICT,
            "that public key is already in use: make a new key pair",
        ),
        CreateError::Db(e) => e.into(),
    })?;
    let k = api_keys::list(db, owner)
        .await?
        .into_iter()
        .find(|k| k.id == id)
        .ok_or_else(|| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, "the key vanished"))?;
    Ok((StatusCode::CREATED, Json(body(k))))
}

fn user(principal: &Principal) -> Result<Uuid, ApiError> {
    principal
        .user()
        .ok_or_else(|| ApiError::new(StatusCode::FORBIDDEN, "only users have personal keys"))
}

/// Your API keys.
#[utoipa::path(
    get,
    path = "/v1/auth/keys",
    tag = "auth",
    operation_id = "list_api_keys",
    extensions(("x-roles" = json!(["authenticated"]))),
    responses((status = 200, body = Vec<ApiKey>))
)]
async fn list_api_keys(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
) -> Result<Json<Vec<ApiKey>>, ApiError> {
    let user = user(&principal)?;
    let list = api_keys::list(db(&state)?, Owner::User(user)).await?;
    Ok(Json(list.into_iter().map(body).collect()))
}

/// Register an API key for yourself, for a script or CI: its client made
/// the key pair, and it acts as you, within its projects and scopes, until
/// it expires. A key can't make another.
#[utoipa::path(
    post,
    path = "/v1/auth/keys",
    tag = "auth",
    operation_id = "create_api_key",
    extensions(("x-roles" = json!(["authenticated"]))),
    request_body = CreateApiKey,
    responses(
        (status = 201, body = ApiKey),
        (status = 400, body = Problem),
        (status = 403, body = Problem),
        (status = 409, description = "The public key is already in use", body = Problem),
    )
)]
async fn create_api_key(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Json(req): Json<CreateApiKey>,
) -> Result<(StatusCode, Json<ApiKey>), ApiError> {
    let user = user(&principal)?;
    let c = check(&state, &principal, &req).await?;
    register(
        db(&state)?,
        Owner::User(user),
        c,
        req.projects.as_deref(),
        Some(user),
        None,
    )
    .await
}

/// Revoke one of your API keys.
#[utoipa::path(
    delete,
    path = "/v1/auth/keys/{id}",
    tag = "auth",
    operation_id = "revoke_api_key",
    extensions(("x-roles" = json!(["authenticated"]))),
    params(("id" = Uuid, Path)),
    responses(
        (status = 204, description = "Revoked"),
        (status = 404, description = "Not one of yours", body = Problem),
    )
)]
async fn revoke_api_key(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Path(id): Path<Uuid>,
) -> Result<StatusCode, ApiError> {
    let user = user(&principal)?;
    if api_keys::revoke(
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
        Err(ApiError::new(StatusCode::NOT_FOUND, "not one of your keys"))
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

/// A service account's API keys.
#[utoipa::path(
    get,
    path = "/v1/service-accounts/{service_account}/api-keys",
    tag = "service-accounts",
    operation_id = "list_service_account_api_keys",
    extensions(
        ("x-roles" = json!(["org:admin", "project:owner"])),
        ("x-resource" = json!({ "kind": "service_account", "path": "service_account" })),
    ),
    params(("service_account" = Uuid, Path)),
    responses((status = 200, body = Vec<ApiKey>), (status = 404, body = Problem))
)]
async fn list_service_account_api_keys(
    State(state): State<AppState>,
    Extension(resource): Extension<Resource>,
) -> Result<Json<Vec<ApiKey>>, ApiError> {
    let list = api_keys::list(db(&state)?, Owner::ServiceAccount(resource.id)).await?;
    Ok(Json(list.into_iter().map(body).collect()))
}

/// Register an API key for a service account, narrowed to projects and
/// scopes it reaches, up to `[auth] api_key_max_ttl`.
#[utoipa::path(
    post,
    path = "/v1/service-accounts/{service_account}/api-keys",
    tag = "service-accounts",
    operation_id = "create_service_account_api_key",
    extensions(
        ("x-roles" = json!(["org:admin", "project:owner"])),
        ("x-resource" = json!({ "kind": "service_account", "path": "service_account" })),
    ),
    params(("service_account" = Uuid, Path)),
    request_body = CreateApiKey,
    responses(
        (status = 201, body = ApiKey),
        (status = 400, body = Problem),
        (status = 404, body = Problem),
        (status = 409, description = "The public key is already in use", body = Problem),
    )
)]
async fn create_service_account_api_key(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Extension(resource): Extension<Resource>,
    Extension(access): Extension<Access>,
    Json(req): Json<CreateApiKey>,
) -> Result<(StatusCode, Json<ApiKey>), ApiError> {
    let sa = service_account(&state, &resource).await?;
    super::orgs::require_service_account_credential_access(&access, &sa)?;
    let c = check(&state, &Principal::from(sa.clone()), &req).await?;
    register(
        db(&state)?,
        Owner::ServiceAccount(sa.id),
        c,
        req.projects.as_deref(),
        principal.user(),
        Some(sa.org_id),
    )
    .await
}

/// Revoke one of a service account's API keys.
#[utoipa::path(
    delete,
    path = "/v1/service-accounts/{service_account}/api-keys/{id}",
    tag = "service-accounts",
    operation_id = "revoke_service_account_api_key",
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
async fn revoke_service_account_api_key(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Extension(resource): Extension<Resource>,
    Extension(access): Extension<Access>,
    Path((_service_account, id)): Path<(Uuid, Uuid)>,
) -> Result<StatusCode, ApiError> {
    let sa = service_account(&state, &resource).await?;
    super::orgs::require_service_account_credential_access(&access, &sa)?;
    if api_keys::revoke(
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
        Err(ApiError::new(StatusCode::NOT_FOUND, "no such key"))
    }
}
