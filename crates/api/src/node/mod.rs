//! Node API (`anastro/node/1`, `api/openapi/node.json`, §5.4), served by
//! `machined` on each node. Unlike the cluster API it needs neither Postgres nor
//! `apid`: it's how you look at a node whose cluster services are down.

mod postgres;
mod system;

use utoipa::OpenApi;
use utoipa_axum::router::OpenApiRouter;

pub use postgres::Postgres;

#[derive(OpenApi)]
#[openapi(
    info(title = "Anastro node API", description = "Node operations served by machined over iroh (anastro/node/1)."),
    tags(
        (name = "system", description = "Version, health, services and logs"),
        (name = "postgres", description = "This node's view of the database cluster"),
    ),
    components(schemas(anastro_api_types::Problem))
)]
struct NodeDoc;

#[derive(Clone)]
pub struct NodeState {
    /// This node's name (`nodes/<name>.toml`).
    pub node: String,
    /// The units this node runs, by the name the API uses (`apid` →
    /// `anastro-apid.service`). Nothing else can be inspected or restarted.
    pub services: Vec<(String, String)>,
    pub postgres: Postgres,
}

impl NodeState {
    fn unit(&self, name: &str) -> Option<&str> {
        self.services
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, unit)| unit.as_str())
    }
}

pub fn router() -> OpenApiRouter<NodeState> {
    OpenApiRouter::with_openapi(NodeDoc::openapi())
        .merge(system::router())
        .merge(postgres::router())
}
