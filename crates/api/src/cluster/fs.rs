//! DWFS operations for cluster operators (§13.12, §13.14).

use anastro_api_types::Problem;
use anastro_api_types::dwfs::{FsStatus, Reindex};
use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use dwfs_control::restore;
use utoipa_axum::{router::OpenApiRouter, routes};

use super::db;
use crate::{ApiError, AppState};

pub fn router() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(fs_status))
        .routes(routes!(fs_reindex))
        .routes(routes!(fs_gc))
}

async fn status(state: &AppState) -> Result<FsStatus, ApiError> {
    let mut conn = db(state)?.read().await?;
    let st = restore::state(&mut conn).await?;
    Ok(FsStatus {
        restore_target: st.restore_target,
        reindex_since: st.reindex_since,
        last_gc_at: st.last_gc_at,
        gc_requested_at: st.gc_requested_at,
        last_gc: restore::last_gc(&mut conn).await?,
    })
}

/// Whether GC waits for a reindex after a restore, and its last pass.
#[utoipa::path(
    get,
    path = "/v1/fs/status",
    tag = "fs",
    operation_id = "fs_status",
    extensions(("x-roles" = json!(["cluster:viewer"]))),
    responses((status = 200, body = FsStatus), (status = 503, body = Problem))
)]
async fn fs_status(State(state): State<AppState>) -> Result<Json<FsStatus>, ApiError> {
    Ok(Json(status(&state).await?))
}

/// Rebuild the location index from the pack indexes in the workspaces store,
/// for objects written since `since` (§13.14). GC pauses, and runs the
/// reindex first on its next pass.
#[utoipa::path(
    post,
    path = "/v1/fs/reindex",
    tag = "fs",
    operation_id = "fs_reindex",
    extensions(("x-roles" = json!(["cluster:admin"]))),
    request_body = Reindex,
    responses((status = 202, body = FsStatus), (status = 503, body = Problem))
)]
async fn fs_reindex(
    State(state): State<AppState>,
    Json(req): Json<Reindex>,
) -> Result<(StatusCode, Json<FsStatus>), ApiError> {
    {
        let mut conn = db(&state)?.write().await?;
        restore::request_reindex(&mut conn, req.since).await?;
    }
    Ok((StatusCode::ACCEPTED, Json(status(&state).await?)))
}

/// Run a GC pass now rather than on `[filesystem.gc] schedule` (§13.12): the
/// `schedd` leader starts one within seconds, unless a failed pass holds it
/// off. `gc_requested_at` is this request's time; the first pass whose
/// `last_gc.started_at` is later serves it.
#[utoipa::path(
    post,
    path = "/v1/fs/gc",
    tag = "fs",
    operation_id = "fs_gc",
    extensions(("x-roles" = json!(["cluster:operator"]))),
    responses((status = 202, body = FsStatus), (status = 503, body = Problem))
)]
async fn fs_gc(State(state): State<AppState>) -> Result<(StatusCode, Json<FsStatus>), ApiError> {
    let at = {
        let mut conn = db(&state)?.write().await?;
        restore::request_gc(&mut conn).await?
    };
    let mut st = status(&state).await?;
    st.gc_requested_at = Some(at);
    Ok((StatusCode::ACCEPTED, Json(st)))
}
