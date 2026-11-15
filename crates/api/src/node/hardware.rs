//! The node's hardware, health and benchmarks (§2.4), as `machined`
//! collects them.

use std::sync::Arc;

use anastro_api_types::Problem;
use anastro_api_types::hardware::{BenchmarkRequest, HardwareReport};
use anastro_hardware::Collector;
use axum::Json;
use axum::extract::{Query, State};
use axum::http::StatusCode;
use utoipa_axum::{router::OpenApiRouter, routes};

use super::NodeState;
use crate::ApiError;

pub fn router() -> OpenApiRouter<NodeState> {
    OpenApiRouter::new()
        .routes(routes!(hardware))
        .routes(routes!(benchmark))
}

fn collector(state: &NodeState) -> Result<Arc<Collector>, ApiError> {
    state.hardware.clone().ok_or_else(|| {
        ApiError::new(
            StatusCode::NOT_FOUND,
            "this node doesn't collect its hardware (machined doesn't manage it)",
        )
    })
}

/// What the node's hardware is, how healthy, and how fast it last measured.
#[utoipa::path(
    get,
    path = "/v1/hardware",
    tag = "system",
    operation_id = "node_hardware",
    extensions(("x-roles" = json!(["cluster:viewer"]))),
    responses((status = 200, body = HardwareReport), (status = 404, body = Problem))
)]
async fn hardware(State(state): State<NodeState>) -> Result<Json<HardwareReport>, ApiError> {
    Ok(Json(collector(&state)?.report()))
}

/// Benchmark the node's CPU, memory and volumes now, in the background (a
/// minute or two). Refused while machines run here, unless forced.
#[utoipa::path(
    post,
    path = "/v1/hardware/benchmark",
    tag = "system",
    operation_id = "node_benchmark",
    extensions(("x-roles" = json!(["cluster:operator"]))),
    params(BenchmarkRequest),
    responses(
        (status = 202, description = "Started; the report's `benchmark_status` follows it", body = HardwareReport),
        (status = 404, body = Problem),
        (status = 409, description = "A benchmark is already running", body = Problem),
    )
)]
async fn benchmark(
    State(state): State<NodeState>,
    Query(req): Query<BenchmarkRequest>,
) -> Result<(StatusCode, Json<HardwareReport>), ApiError> {
    let c = collector(&state)?;
    if !c.start(req.force, Some(time::OffsetDateTime::now_utc())) {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "a benchmark is already running here",
        ));
    }
    // Let it mark itself running (or refused) before answering.
    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    Ok((StatusCode::ACCEPTED, Json(c.report())))
}
