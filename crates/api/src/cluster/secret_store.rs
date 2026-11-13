//! The cluster secret store (§8.2, §8.3), for cluster admins: `apid` passes
//! each request to `secretd` on this node, which alone holds the KEK, and
//! tells it who's asking. Values go in, and come out only by a reveal, which
//! needs a recent strong sign-in (§18.2). `secretd` records every write,
//! reveal and removal as an event (§18.7); the gate records each request.

use anastro_api_types::Problem;
use anastro_api_types::secrets::{
    RekeyStatus, RevealSecret, RotateSecret, SecretPath, SecretValue, SetSecret, StoredSecret,
};
use anastro_secretd::client::Client;
use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::{Extension, Json};
use utoipa_axum::{router::OpenApiRouter, routes};

use crate::auth::Principal;
use crate::{ApiError, AppState};

pub fn router() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(
            list_cluster_secrets,
            set_cluster_secret,
            remove_cluster_secret
        ))
        .routes(routes!(rotate_cluster_secret))
        .routes(routes!(reveal_cluster_secret))
        .routes(routes!(rekey_cluster_secrets))
}

fn secretd(state: &AppState) -> Result<&Client, ApiError> {
    state.secrets.as_ref().ok_or_else(|| {
        ApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "the cluster secret store isn't on this node: it needs [secrets] store and secrets/kek (`anastroctl cluster bundle init`, then `anastroctl cluster unseal`)",
        )
    })
}

/// The store's secrets: paths, versions, consumers and when they were set
/// and rotated. Never values.
#[utoipa::path(
    get,
    path = "/v1/cluster/secrets",
    tag = "cluster-secrets",
    operation_id = "list_cluster_secrets",
    extensions(("x-roles" = json!(["cluster:admin"]))),
    responses(
        (status = 200, body = [StoredSecret]),
        (status = 503, description = "No secret store on this node", body = Problem),
    )
)]
async fn list_cluster_secrets(
    State(state): State<AppState>,
) -> Result<Json<Vec<StoredSecret>>, ApiError> {
    Ok(Json(secretd(&state)?.list().await?))
}

/// Set a secret: a new one, or a new version of one. The version before is
/// kept for consumers that haven't reloaded.
#[utoipa::path(
    put,
    path = "/v1/cluster/secrets",
    tag = "cluster-secrets",
    operation_id = "set_cluster_secret",
    extensions(("x-roles" = json!(["cluster:admin"]))),
    request_body = SetSecret,
    responses(
        (status = 200, body = StoredSecret),
        (status = 422, description = "An invalid path, value or consumer", body = Problem),
        (status = 503, description = "No secret store on this node", body = Problem),
    )
)]
async fn set_cluster_secret(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Json(req): Json<SetSecret>,
) -> Result<Json<StoredSecret>, ApiError> {
    Ok(Json(
        secretd(&state)?.set(&principal.subject(), &req).await?,
    ))
}

/// Remove a secret, every version of it.
#[utoipa::path(
    delete,
    path = "/v1/cluster/secrets",
    tag = "cluster-secrets",
    operation_id = "remove_cluster_secret",
    extensions(("x-roles" = json!(["cluster:admin"]))),
    params(SecretPath),
    responses(
        (status = 204, description = "Removed"),
        (status = 404, description = "No such secret", body = Problem),
        (status = 503, description = "No secret store on this node", body = Problem),
    )
)]
async fn remove_cluster_secret(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Query(q): Query<SecretPath>,
) -> Result<StatusCode, ApiError> {
    if !valid(&q.path) {
        return Err(ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            format!("invalid secret path {:?}", q.path),
        ));
    }
    secretd(&state)?
        .remove(&principal.subject(), &q.path)
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

/// A new version of a secret: the value given, or 32 random bytes (hex)
/// that `secretd` generates and no one sees unless it's revealed.
#[utoipa::path(
    post,
    path = "/v1/cluster/secrets/rotate",
    tag = "cluster-secrets",
    operation_id = "rotate_cluster_secret",
    extensions(("x-roles" = json!(["cluster:admin"]))),
    request_body = RotateSecret,
    responses(
        (status = 200, body = StoredSecret),
        (status = 404, description = "No such secret", body = Problem),
        (status = 503, description = "No secret store on this node", body = Problem),
    )
)]
async fn rotate_cluster_secret(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Json(req): Json<RotateSecret>,
) -> Result<Json<StoredSecret>, ApiError> {
    Ok(Json(
        secretd(&state)?.rotate(&principal.subject(), &req).await?,
    ))
}

/// A secret's value. Needs a device key, or a passkey or OIDC sign-in
/// within `[auth] step_up` (§18.2); recorded as `secret.revealed` before
/// it's sent.
#[utoipa::path(
    post,
    path = "/v1/cluster/secrets/reveal",
    tag = "cluster-secrets",
    operation_id = "reveal_cluster_secret",
    extensions(("x-roles" = json!(["cluster:admin"]))),
    request_body = RevealSecret,
    responses(
        (status = 200, body = SecretValue),
        (status = 403, description = "Not allowed, or a fresh sign-in is needed", body = Problem),
        (status = 404, description = "No such secret, or version", body = Problem),
        (status = 503, description = "No secret store on this node, or its KEK doesn't open it", body = Problem),
    )
)]
async fn reveal_cluster_secret(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Json(req): Json<RevealSecret>,
) -> Result<Json<SecretValue>, ApiError> {
    Ok(Json(
        secretd(&state)?.reveal(&principal.subject(), &req).await?,
    ))
}

/// Re-wrap every data key the previous KEK wrapped with this node's KEK
/// (§8.3), once `anastroctl cluster unseal` has given the node both. Safe to run
/// on every node at once; done when `remaining` is 0.
#[utoipa::path(
    post,
    path = "/v1/cluster/secrets/rekey",
    tag = "cluster-secrets",
    operation_id = "rekey_cluster_secrets",
    extensions(("x-roles" = json!(["cluster:admin"]))),
    responses(
        (status = 200, body = RekeyStatus),
        (status = 503, description = "No secret store on this node", body = Problem),
    )
)]
async fn rekey_cluster_secrets(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
) -> Result<Json<RekeyStatus>, ApiError> {
    Ok(Json(secretd(&state)?.rekey(&principal.subject()).await?))
}

/// What the query string can carry to `secretd` unescaped.
fn valid(path: &str) -> bool {
    !path.is_empty()
        && path
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"_-/".contains(&b))
}

impl From<anastro_secretd::client::Error> for ApiError {
    fn from(e: anastro_secretd::client::Error) -> Self {
        if e.status.is_server_error() {
            tracing::warn!(error = %e, "secretd");
        }
        Self::new(e.status, e.detail)
    }
}
