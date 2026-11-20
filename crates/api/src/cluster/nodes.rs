//! Control-plane nodes.

use anastro_api_types::NodeInfo;
use axum::Json;
use axum::extract::State;
use utoipa_axum::{router::OpenApiRouter, routes};

use super::db;
use crate::{ApiError, AppState};

pub fn router() -> OpenApiRouter<AppState> {
    OpenApiRouter::new().routes(routes!(list_nodes))
}

/// Registered control-plane nodes, their endpoint IDs, and the release
/// each last reported running.
#[utoipa::path(
    get,
    path = "/v1/cluster/nodes",
    tag = "cluster",
    operation_id = "list_nodes",
    extensions(("x-roles" = json!(["cluster:viewer"]))),
    responses((status = 200, body = Vec<NodeInfo>))
)]
async fn list_nodes(State(state): State<AppState>) -> Result<Json<Vec<NodeInfo>>, ApiError> {
    let db = db(&state)?;
    let nodes = anastro_db::auth::list_nodes(db).await?;
    let mut hardware = super::hardware::summaries(db).await?;
    Ok(Json(
        nodes
            .into_iter()
            .map(|n| {
                let hw = hardware.remove(&n.name);
                NodeInfo {
                    image_version: hw.as_ref().and_then(|h| h.image_version.clone()),
                    git_sha: hw.and_then(|h| h.git_sha),
                    name: n.name,
                    endpoint_id: n.endpoint_id,
                    registered_at: n.registered_at,
                }
            })
            .collect(),
    ))
}
