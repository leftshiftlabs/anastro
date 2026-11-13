//! The cluster's first admin (§18.3): while it has no users, `apid` makes the
//! device named in its bootstrap-admin file one. An installed node has no
//! shell to write that file from, so the operator names the device here
//! (`anastroctl cluster bootstrap` names its own); `apid` ignores the file once any
//! user exists.

use std::path::Path;

use anastro_api_types::{BootstrapAdmin, Problem};
use anastro_iroh_transport::EndpointId;
use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use utoipa_axum::{router::OpenApiRouter, routes};

use super::NodeState;
use crate::ApiError;

pub fn router() -> OpenApiRouter<NodeState> {
    OpenApiRouter::new().routes(routes!(put_bootstrap_admin))
}

/// Name the device that becomes the cluster's first admin, while it has no
/// users. Afterwards it changes nothing.
#[utoipa::path(
    put,
    path = "/v1/bootstrap-admin",
    tag = "system",
    operation_id = "put_bootstrap_admin",
    extensions(("x-roles" = json!(["cluster:admin"]))),
    request_body = BootstrapAdmin,
    responses(
        (status = 204, description = "Written"),
        (status = 422, description = "Not an endpoint ID", body = Problem),
        (status = 503, description = "This node keeps no bootstrap-admin file", body = Problem),
    )
)]
async fn put_bootstrap_admin(
    State(state): State<NodeState>,
    Json(body): Json<BootstrapAdmin>,
) -> Result<StatusCode, ApiError> {
    let file = state.bootstrap_admin.as_deref().ok_or_else(|| {
        ApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "this node keeps no bootstrap-admin file",
        )
    })?;
    let id: EndpointId = body.endpoint_id.trim().parse().map_err(|_| {
        ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            format!("{:?} is not an endpoint ID", body.endpoint_id),
        )
    })?;
    write(file, &id.to_string())
        .map_err(|e| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}")))?;
    tracing::info!(device = %id, "named the cluster's first admin");
    Ok(StatusCode::NO_CONTENT)
}

fn write(file: &Path, id: &str) -> std::io::Result<()> {
    if let Some(dir) = file.parent() {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::write(file, format!("{id}\n"))
}
