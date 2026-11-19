use anastro_api_types::{ComponentStatus, Health, HealthStatus, VersionInfo};
use axum::{Json, extract::State, http::StatusCode};
use utoipa_axum::{router::OpenApiRouter, routes};

use crate::AppState;

pub fn router() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(healthz))
        .routes(routes!(livez))
        .routes(routes!(version))
}

/// Process liveness for supervisors. Readiness is `/healthz`.
#[utoipa::path(get, path = "/livez", tag = "system", operation_id = "liveness",
    extensions(("x-roles" = json!(["public"]))), responses((status = 200, body = String)))]
async fn livez() -> &'static str {
    "ok"
}

/// Local health, used by the cloudflared watchdog (§2.1).
#[utoipa::path(
    get,
    path = "/healthz",
    tag = "system",
    operation_id = "health",
    extensions(("x-roles" = json!(["public"]))),
    responses(
        (status = 200, description = "Healthy", body = Health),
        (status = 503, description = "Degraded", body = Health),
    )
)]
async fn healthz(State(state): State<AppState>) -> (StatusCode, Json<Health>) {
    let database = match &state.db {
        None => ComponentStatus::Disabled,
        Some(pool) if anastro_db::ping(pool).await => ComponentStatus::Ok,
        Some(_) => ComponentStatus::Down,
    };
    let node_ready = state.readiness_file.as_deref().and_then(|path| {
        crate::node::services::readiness_failure_at(path, std::time::Duration::from_secs(30))
    });
    let status = if database == ComponentStatus::Down || node_ready.is_some() {
        HealthStatus::Degraded
    } else {
        HealthStatus::Ok
    };
    let code = match status {
        HealthStatus::Ok => StatusCode::OK,
        HealthStatus::Degraded => StatusCode::SERVICE_UNAVAILABLE,
    };
    (code, Json(Health { status, database }))
}

#[utoipa::path(
    get,
    path = "/v1/version",
    tag = "system",
    operation_id = "version",
    extensions(("x-roles" = json!(["public"]))),
    responses((status = 200, body = VersionInfo))
)]
async fn version() -> Json<VersionInfo> {
    Json(VersionInfo {
        version: env!("CARGO_PKG_VERSION").into(),
        git_sha: option_env!("ANASTRO_GIT_SHA").map(Into::into),
        image_version: anastro_hardware::image_version(),
        client_protocol: anastro_api_types::CLIENT_PROTOCOL,
    })
}
