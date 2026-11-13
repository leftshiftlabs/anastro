//! DWFS operations for cluster operators (§13.12, §13.14).

use crate::auth::{Principal, resource::Resource};
use anastro_api_types::Problem;
use anastro_api_types::dwfs::{FsStatus, Reindex};
use axum::extract::Path;
use axum::extract::State;
use axum::http::StatusCode;
use axum::{Extension, Json};
use dwfs_control::restore;
use utoipa_axum::{router::OpenApiRouter, routes};

use super::db;
use crate::{ApiError, AppState};

pub fn router() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(fs_status))
        .routes(routes!(fs_reindex))
        .routes(routes!(fs_gc))
        .routes(routes!(fs_rekey))
        .routes(routes!(fs_org_shred))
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

fn keyd() -> anastro_keyd::client::Admin {
    anastro_keyd::client::Admin::new(
        std::env::var_os("ANASTRO_KEYD_ADMIN_SOCKET")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| "/run/anastro-keyd/admin.sock".into()),
    )
}

/// Rewrap org KEKs with this node's DWFS root. The previous root must be supplied during a rolling rotation.
#[utoipa::path(post, path = "/v1/fs/rekey", tag = "fs", operation_id = "fs_rekey",
    extensions(("x-roles" = json!(["cluster:admin"]))),
    responses((status = 200, body = anastro_api_types::secrets::RekeyStatus), (status = 503, body = Problem)))]
async fn fs_rekey() -> Result<Json<anastro_api_types::secrets::RekeyStatus>, ApiError> {
    keyd()
        .rekey()
        .await
        .map(Json)
        .map_err(|e| ApiError::new(StatusCode::SERVICE_UNAVAILABLE, format!("keyd: {e:#}")))
}

/// Permanently destroy the org's workspace KEK. Backups retain old copies until backup retention expires.
#[utoipa::path(post, path = "/v1/fs/orgs/{org}/shred", tag = "fs", operation_id = "fs_org_shred",
    extensions(("x-roles" = json!(["org:owner"])), ("x-resource" = json!({"kind":"org", "path":"org"}))),
    params(("org" = String, Path)), request_body = anastro_api_types::dwfs::ShredOrg,
    responses((status = 204), (status = 400, body = Problem), (status = 503, body = Problem)))]
async fn fs_org_shred(
    State(state): State<AppState>,
    Extension(resource): Extension<Resource>,
    Extension(p): Extension<Principal>,
    Path(_org): Path<String>,
    Json(req): Json<anastro_api_types::dwfs::ShredOrg>,
) -> Result<StatusCode, ApiError> {
    if p.user().is_none() || p.api_token().is_some() {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "only an org's human owner can shred its workspace keys",
        ));
    }
    if req.confirmation != format!("shred {}", resource.org) {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "confirmation must be 'shred <org UUID>'",
        ));
    }
    keyd()
        .shred(resource.org)
        .await
        .map_err(|e| ApiError::new(StatusCode::SERVICE_UNAVAILABLE, format!("keyd: {e:#}")))?;
    anastro_db::emit_event(
        &mut *db(&state)?.write().await?,
        "fs.org_shredded",
        &format!("org:{}", resource.org),
        serde_json::json!({"by":p.subject()}),
    )
    .await?;
    Ok(StatusCode::NO_CONTENT)
}
