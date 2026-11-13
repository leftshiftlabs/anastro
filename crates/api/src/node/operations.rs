//! Narrow local bridge for apid's browser operations. The socket is accessible
//! only to root and apid's group. Cluster authorization and audit happen in apid.
use super::NodeState;
use crate::ApiError;
use anastro_api_types::storage::OperationalStore;
use axum::{
    Json, Router,
    extract::State,
    routing::{get, post},
};

pub fn app(state: NodeState) -> Router {
    Router::new()
        .route(
            "/backups",
            get(super::backup::backup_status).post(super::backup::backup_now),
        )
        .route("/postgres", get(super::pg_upgrade::upgrade_status))
        .route("/version", get(super::system::version))
        .route("/stores", get(stores))
        .route("/stores/{store}/test", post(super::storage::test_store))
        .with_state(state)
}

async fn stores(State(state): State<NodeState>) -> Result<Json<Vec<OperationalStore>>, ApiError> {
    let cfg = state.config.config().ok_or_else(super::config::no_config)?;
    Ok(Json(
        cfg.storage
            .iter()
            .map(|(name, store)| OperationalStore {
                name: name.clone(),
                provider: format!("{:?}", store.provider).to_ascii_lowercase(),
                read_only: store.read_only,
                workspaces: cfg.filesystem.store.as_ref() == Some(name),
                backups: cfg.backup.store.as_ref() == Some(name),
            })
            .collect(),
    ))
}
