//! Node API (`anastro/node/1`, `api/openapi/node.json`, §5.4), served by
//! `machined` on each node. Unlike the cluster API it needs neither Postgres nor
//! `apid`: it's how you look at a node whose cluster services are down.

mod admin;
mod alerts;
mod backup;
mod config;
mod etcd;
mod hardware;
pub mod install;
pub mod maintenance;
pub mod operations;
mod otlp;
mod pg_upgrade;
mod postgres;
mod reset;
mod restore;
mod secrets;
pub mod services;
mod storage;
mod store_consumers;
mod system;
pub mod unseal;
mod upgrade;
mod verify;

use std::sync::Arc;

use utoipa::OpenApi;
use utoipa_axum::router::OpenApiRouter;

pub use alerts::spawn_alerts;
pub use backup::{Backups, spawn_scheduler};
pub use config::ConfigStore;
pub use pg_upgrade::resume as resume_pg_upgrade;
pub use postgres::Postgres;
pub use reset::Reset;
pub use secrets::{Secrets, at_rest as secrets_at_rest};
pub use services::spawn_converge;
pub use system::boot_blessed;
pub use upgrade::bless_release;

#[derive(OpenApi)]
#[openapi(
    info(title = "Anastro node API", description = "Node operations served by machined over iroh (anastro/node/1)."),
    tags(
        (name = "system", description = "Version, health, services and logs"),
        (name = "config", description = "The node's signed config (§4.4, §4.5)"),
        (name = "backups", description = "Postgres backups with WAL-G (§7)"),
        (name = "secrets", description = "The secrets a node holds (§8)"),
        (name = "postgres", description = "This node's view of the database cluster"),
        (name = "storage", description = "Object stores: checks and migration (§12)"),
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
    pub config: Arc<ConfigStore>,
    /// `None` where WAL-G isn't installed, e.g. in development.
    pub backups: Option<Arc<Backups>>,
    /// Set when `machined` manages the node's services (§3).
    pub layout: Option<Arc<services::Layout>>,
    /// Set when `machined` manages the node's secrets (§8).
    pub secrets: Option<Arc<Secrets>>,
    /// What `POST /v1/reset` erases; set when `machined` manages the node.
    pub reset: Option<Arc<Reset>>,
    /// apid's bootstrap-admin file (§18.3); set when `machined` manages the node.
    pub bootstrap_admin: Option<std::path::PathBuf>,
    /// What `spawn_alerts` last found.
    pub alerts: Arc<std::sync::Mutex<Vec<anastro_api_types::Alert>>>,
    /// The node's hardware report (§2.4); set when `machined` manages the
    /// node.
    pub hardware: Option<Arc<anastro_hardware::Collector>>,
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
        .merge(hardware::router())
        .merge(config::router())
        .merge(etcd::router())
        .merge(backup::router())
        .merge(secrets::router())
        .merge(upgrade::router())
        .merge(reset::router())
        .merge(postgres::router())
        .merge(storage::router())
        .merge(admin::router())
}
