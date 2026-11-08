//! Cluster API (`anastro/api/1`, `api/openapi/cluster.json`).

pub mod access;
mod auth;
mod exec;
mod hosts;
mod machines;
mod nodes;
mod system;
mod terminal;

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
        (name = "machines", description = "Machines: sandboxes with their own workspace (§14)"),
        (name = "hosts", description = "Worker hosts machines run on"),
    ),
    components(schemas(anastro_api_types::Problem))
)]
struct ClusterDoc;

pub fn router() -> OpenApiRouter<AppState> {
    OpenApiRouter::with_openapi(ClusterDoc::openapi())
        .merge(system::router())
        .merge(auth::router())
        .merge(nodes::router())
        .merge(machines::router())
}

pub(crate) fn db(state: &AppState) -> Result<&Db, ApiError> {
    state
        .db
        .as_ref()
        .ok_or_else(|| ApiError::new(StatusCode::SERVICE_UNAVAILABLE, "no database configured"))
}
