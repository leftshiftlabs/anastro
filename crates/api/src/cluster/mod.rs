//! Cluster API (`anastro/api/1`, `api/openapi/cluster.json`).

mod auth;
mod nodes;
mod system;
pub mod threads;

use anastro_db::Db;
use axum::http::StatusCode;
use utoipa::OpenApi;
use utoipa_axum::router::OpenApiRouter;

use crate::{ApiError, AppState};

#[derive(OpenApi)]
#[openapi(
    info(title = "Anastro cluster API", description = "Cluster API served by apid over iroh and HTTPS."),
    tags(
        (name = "system", description = "Health and version"),
        (name = "auth", description = "Who you are, and your devices"),
        (name = "cluster", description = "Control-plane nodes"),
        (name = "threads", description = "Threads: conversations run by the agents sidecar (§14)"),
    ),
    components(schemas(anastro_api_types::Problem))
)]
struct ClusterDoc;

pub fn router() -> OpenApiRouter<AppState> {
    OpenApiRouter::with_openapi(ClusterDoc::openapi())
        .merge(system::router())
        .merge(auth::router())
        .merge(nodes::router())
        .merge(threads::router())
}

fn db(state: &AppState) -> Result<&Db, ApiError> {
    state
        .db
        .as_ref()
        .ok_or_else(|| ApiError::new(StatusCode::SERVICE_UNAVAILABLE, "no database configured"))
}
