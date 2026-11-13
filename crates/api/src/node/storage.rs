//! `anastroctl cluster storage test` and `storage migrate` (§12.4), run on a node:
//! the one with the store's root credentials, and for a `local` store, its
//! directory.

use anastro_api_types::Problem;
use anastro_api_types::storage::{StoreMigrate, StoreMigrateRequest, StoreTest};
use anastro_objstore::{Minter, Root};
use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use utoipa_axum::{router::OpenApiRouter, routes};

use super::NodeState;
use crate::ApiError;

pub fn router() -> OpenApiRouter<NodeState> {
    OpenApiRouter::new()
        .routes(routes!(test_store))
        .routes(routes!(migrate_store))
}

fn root(state: &NodeState, name: &str) -> Result<Root, ApiError> {
    let layout = state.layout.as_ref().ok_or_else(|| {
        ApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "this node doesn't manage its services",
        )
    })?;
    let cfg = state.config.config().ok_or_else(super::config::no_config)?;
    if !cfg.storage.contains_key(name) {
        return Err(ApiError::new(
            StatusCode::NOT_FOUND,
            format!("the node's config has no [storage.{name}]"),
        ));
    }
    Root::from_config(&cfg, name, &layout.secrets_dir)
        .map_err(|e| ApiError::new(StatusCode::CONFLICT, format!("{e:#}")))
}

/// Put, get, range-get, list and delete a probe object, and check the
/// store's clock. For the workspaces store (`filesystem.store`), also mint
/// runners' read-only credentials and a presigned PUT, and prove neither
/// can overwrite, delete or leave the org's prefix (§12.3).
#[utoipa::path(
    post,
    path = "/v1/storage/{store}/test",
    tag = "storage",
    operation_id = "test_store",
    params(("store" = String, Path, description = "A `[storage.<name>]`")),
    extensions(("x-roles" = json!(["cluster:operator"]))),
    responses(
        (status = 200, body = StoreTest),
        (status = 404, description = "No such store in the node's config", body = Problem),
        (status = 409, description = "The node lacks the store's credentials", body = Problem),
    )
)]
pub(super) async fn test_store(
    State(state): State<NodeState>,
    Path(store): Path<String>,
) -> Result<Json<StoreTest>, ApiError> {
    let root = root(&state, &store)?;
    let cfg = state.config.config().ok_or_else(super::config::no_config)?;
    let layout = state.layout.as_ref().expect("checked");
    let minter = match cfg.filesystem.store.as_deref() == Some(store.as_str()) {
        true => Some(
            Minter::new(root.clone(), &layout.secrets_dir)
                .map_err(|e| ApiError::new(StatusCode::CONFLICT, format!("{e:#}")))?,
        ),
        false => None,
    };
    let checks = anastro_objstore::test_store(&root, minter.as_ref()).await;
    Ok(Json(StoreTest {
        node: state.node.clone(),
        store,
        checks,
    }))
}

/// Copy every object of a store to another (§12.4), each read back and
/// compared by BLAKE3. Objects already there are left. Safe to run again;
/// `anastroctl cluster storage migrate` then points the config at the new store.
#[utoipa::path(
    post,
    path = "/v1/storage/{store}/migrate",
    tag = "storage",
    operation_id = "migrate_store",
    params(("store" = String, Path, description = "The store to copy from")),
    extensions(("x-roles" = json!(["cluster:admin"]))),
    request_body = StoreMigrateRequest,
    responses(
        (status = 200, body = StoreMigrate),
        (status = 404, description = "No such store in the node's config", body = Problem),
        (status = 409, description = "The node lacks a store's credentials, or the target is read-only", body = Problem),
        (status = 502, description = "Copying failed", body = Problem),
    )
)]
async fn migrate_store(
    State(state): State<NodeState>,
    Path(store): Path<String>,
    Json(req): Json<StoreMigrateRequest>,
) -> Result<Json<StoreMigrate>, ApiError> {
    if req.to == store {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "a store can't migrate to itself",
        ));
    }
    let from = root(&state, &store)?;
    let to = root(&state, &req.to)?;
    if to.config.read_only {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            format!("storage.{} is read-only", req.to),
        ));
    }
    let done = anastro_objstore::migrate(&from, &to)
        .await
        .map_err(|e| ApiError::new(StatusCode::BAD_GATEWAY, format!("{e:#}")))?;
    tracing::warn!(
        from = store,
        to = req.to,
        copied = done.copied,
        present = done.present,
        bytes = done.bytes,
        "migrated a store"
    );
    Ok(Json(StoreMigrate {
        node: state.node.clone(),
        from: store,
        to: req.to,
        copied: done.copied,
        present: done.present,
        bytes: done.bytes,
    }))
}
