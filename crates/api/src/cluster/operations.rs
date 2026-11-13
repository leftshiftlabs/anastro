//! Browser access to this API node's operational views. Deliberately not a
//! general node-API proxy: no restore, config, secrets or upgrade mutation.
use crate::{ApiError, AppState};
use anastro_api_types::storage::{OperationalStore, StoreTest};
use anastro_api_types::{BackupStatus, BaseBackup, NodeVersion, PgUpgradeStatus, Problem};
use axum::{
    Json,
    extract::{Path, State},
    http::{Method, StatusCode},
};
use serde::de::DeserializeOwned;
use utoipa_axum::{router::OpenApiRouter, routes};

pub fn router() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(backups, backup_now))
        .routes(routes!(postgres))
        .routes(routes!(version))
        .routes(routes!(stores))
        .routes(routes!(test_store))
}

async fn call<T: DeserializeOwned>(
    state: &AppState,
    method: Method,
    path: &str,
) -> Result<Json<T>, ApiError> {
    let socket = state.node_operations.as_ref().ok_or_else(|| {
        ApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "local node operations are unavailable",
        )
    })?;
    let http = reqwest::Client::builder()
        .unix_socket(socket.as_path())
        .timeout(std::time::Duration::from_secs(1800))
        .build()
        .map_err(|e| ApiError::new(StatusCode::BAD_GATEWAY, e.to_string()))?;
    let response = http
        .request(method, format!("http://localhost{path}"))
        .send()
        .await
        .map_err(|e| {
            ApiError::new(
                StatusCode::BAD_GATEWAY,
                format!("local node operations: {e}"),
            )
        })?;
    let status = response.status();
    if !status.is_success() {
        let problem = response.json::<Problem>().await.ok();
        return Err(ApiError::new(
            status,
            problem
                .and_then(|p| p.detail)
                .unwrap_or_else(|| "node operation failed".into()),
        ));
    }
    response
        .json()
        .await
        .map(Json)
        .map_err(|e| ApiError::new(StatusCode::BAD_GATEWAY, e.to_string()))
}

#[utoipa::path(get, path = "/v1/operations/backups", tag = "cluster", operation_id = "operations_backups",
    extensions(("x-roles" = json!(["cluster:viewer"]))), responses((status = 200, body = BackupStatus), (status = 503, body = Problem)))]
async fn backups(State(state): State<AppState>) -> Result<Json<BackupStatus>, ApiError> {
    call(&state, Method::GET, "/backups").await
}

#[utoipa::path(post, path = "/v1/operations/backups", tag = "cluster", operation_id = "operations_backup_now",
    extensions(("x-roles" = json!(["cluster:operator"]))), responses((status = 200, body = BaseBackup), (status = 409, body = Problem)))]
async fn backup_now(State(state): State<AppState>) -> Result<Json<BaseBackup>, ApiError> {
    call(&state, Method::POST, "/backups").await
}

#[utoipa::path(get, path = "/v1/operations/postgres", tag = "cluster", operation_id = "operations_postgres",
    extensions(("x-roles" = json!(["cluster:viewer"]))), responses((status = 200, body = PgUpgradeStatus)))]
async fn postgres(State(state): State<AppState>) -> Result<Json<PgUpgradeStatus>, ApiError> {
    call(&state, Method::GET, "/postgres").await
}

#[utoipa::path(get, path = "/v1/operations/version", tag = "cluster", operation_id = "operations_version",
    extensions(("x-roles" = json!(["cluster:viewer"]))), responses((status = 200, body = NodeVersion)))]
async fn version(State(state): State<AppState>) -> Result<Json<NodeVersion>, ApiError> {
    call(&state, Method::GET, "/version").await
}

#[utoipa::path(get, path = "/v1/operations/stores", tag = "cluster", operation_id = "operations_stores",
    extensions(("x-roles" = json!(["cluster:viewer"]))), responses((status = 200, body = Vec<OperationalStore>)))]
async fn stores(State(state): State<AppState>) -> Result<Json<Vec<OperationalStore>>, ApiError> {
    call(&state, Method::GET, "/stores").await
}

#[utoipa::path(post, path = "/v1/operations/stores/{store}/test", tag = "cluster", operation_id = "operations_test_store",
    params(("store" = String, Path)), extensions(("x-roles" = json!(["cluster:operator"]))), responses((status = 200, body = StoreTest)))]
async fn test_store(
    State(state): State<AppState>,
    Path(store): Path<String>,
) -> Result<Json<StoreTest>, ApiError> {
    if store.is_empty()
        || !store
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b))
    {
        return Err(ApiError::new(StatusCode::BAD_REQUEST, "invalid store name"));
    }
    call(&state, Method::POST, &format!("/stores/{store}/test")).await
}
