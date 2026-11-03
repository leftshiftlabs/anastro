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

/// Registered control-plane nodes and their endpoint IDs.
#[utoipa::path(
    get,
    path = "/v1/cluster/nodes",
    tag = "cluster",
    operation_id = "list_nodes",
    extensions(("x-roles" = json!(["cluster:viewer"]))),
    responses((status = 200, body = Vec<NodeInfo>))
)]
async fn list_nodes(State(state): State<AppState>) -> Result<Json<Vec<NodeInfo>>, ApiError> {
    let nodes = anastro_db::auth::list_nodes(db(&state)?).await?;
    Ok(Json(
        nodes
            .into_iter()
            .map(|n| NodeInfo {
                name: n.name,
                endpoint_id: n.endpoint_id,
                registered_at: n.registered_at,
            })
            .collect(),
    ))
}
