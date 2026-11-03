//! Cluster API (`anastro/api/1`, `api/openapi/cluster.json`).

mod system;

use utoipa::OpenApi;
use utoipa_axum::router::OpenApiRouter;

use crate::AppState;

#[derive(OpenApi)]
#[openapi(
    info(title = "Anastro cluster API", description = "Cluster API served by apid over iroh and HTTPS."),
    tags((name = "system", description = "Health and version")),
    components(schemas(anastro_api_types::Problem))
)]
struct ClusterDoc;

pub fn router() -> OpenApiRouter<AppState> {
    OpenApiRouter::with_openapi(ClusterDoc::openapi()).merge(system::router())
}
