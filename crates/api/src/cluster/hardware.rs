//! Every node's hardware, health and benchmark scores (§2.4).

use std::collections::BTreeMap;

use anastro_api_types::Problem;
use anastro_api_types::hardware::{
    BenchmarkRequest, HardwareListQuery, HardwareReport, HardwareSummary, NodeHardware,
};
use anastro_db::hardware as db;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::{Extension, Json};
use utoipa_axum::{router::OpenApiRouter, routes};

use super::db as database;
use crate::auth::Principal;
use crate::{ApiError, AppState};

pub fn router() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(list_node_hardware))
        .routes(routes!(get_node_hardware))
        .routes(routes!(benchmark_node))
}

/// Each row's report, summary and scores against the cluster's median.
fn convert(rows: Vec<db::NodeHardware>, details: bool) -> Vec<NodeHardware> {
    let parsed: Vec<(db::NodeHardware, HardwareReport)> = rows
        .into_iter()
        .filter_map(|r| {
            let report = serde_json::from_value(r.report.clone())
                .inspect_err(
                    |e| tracing::warn!(node = r.node, error = %e, "a node's hardware report"),
                )
                .ok()?;
            Some((r, report))
        })
        .collect();
    let mut scores = anastro_hardware::scores(&parsed.iter().map(|(_, r)| r).collect::<Vec<_>>());
    parsed
        .into_iter()
        .map(|(row, report)| NodeHardware {
            summary: anastro_hardware::summary(
                &report,
                scores.remove(&report.node).unwrap_or_default(),
            ),
            node: row.node,
            reported_at: row.reported_at,
            report: details.then_some(report),
            benchmark_requested_at: row.benchmark_requested_at,
        })
        .collect()
}

/// Every node's summary, by node name, for the hosts list.
pub(super) async fn summaries(
    db: &anastro_db::Db,
) -> Result<BTreeMap<String, HardwareSummary>, ApiError> {
    Ok(convert(db::list(db).await?, false)
        .into_iter()
        .map(|n| (n.node, n.summary))
        .collect())
}

/// Every node's hardware: CPU, memory, disks and GPUs in short, health, and
/// benchmark scores against the cluster's median (higher is better). With
/// `details`, each node's full report too.
#[utoipa::path(
    get,
    path = "/v1/cluster/hardware",
    tag = "cluster",
    operation_id = "list_node_hardware",
    extensions(("x-roles" = json!(["cluster:viewer"]))),
    params(HardwareListQuery),
    responses((status = 200, body = Vec<NodeHardware>))
)]
async fn list_node_hardware(
    State(state): State<AppState>,
    Query(q): Query<HardwareListQuery>,
) -> Result<Json<Vec<NodeHardware>>, ApiError> {
    Ok(Json(convert(db::list(database(&state)?).await?, q.details)))
}

/// One node's hardware report in full: facts, disk health (SMART), memory
/// errors, the last benchmark and its scores.
#[utoipa::path(
    get,
    path = "/v1/cluster/nodes/{node}/hardware",
    tag = "cluster",
    operation_id = "get_node_hardware",
    extensions(("x-roles" = json!(["cluster:viewer"]))),
    params(("node" = String, Path, description = "The node's name")),
    responses((status = 200, body = NodeHardware), (status = 404, body = Problem))
)]
async fn get_node_hardware(
    State(state): State<AppState>,
    Path(node): Path<String>,
) -> Result<Json<NodeHardware>, ApiError> {
    one(&state, &node).await.map(Json)
}

async fn one(state: &AppState, node: &str) -> Result<NodeHardware, ApiError> {
    convert(db::list(database(state)?).await?, true)
        .into_iter()
        .find(|n| n.node == node)
        .ok_or_else(|| {
            ApiError::new(
                StatusCode::NOT_FOUND,
                format!("node {node:?} hasn't reported its hardware"),
            )
        })
}

/// Ask a node to benchmark its CPU, memory and volumes (a minute or two; its
/// `benchmark_status` follows it). A node running machines refuses unless
/// `force`: the benchmark slows them, and they skew it.
#[utoipa::path(
    post,
    path = "/v1/cluster/nodes/{node}/hardware/benchmark",
    tag = "cluster",
    operation_id = "benchmark_node",
    extensions(("x-roles" = json!(["cluster:operator"]))),
    params(("node" = String, Path, description = "The node's name"), BenchmarkRequest),
    responses(
        (status = 202, description = "Asked; the node takes it within half a minute", body = NodeHardware),
        (status = 404, body = Problem),
    )
)]
async fn benchmark_node(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Path(node): Path<String>,
    Query(req): Query<BenchmarkRequest>,
) -> Result<(StatusCode, Json<NodeHardware>), ApiError> {
    let db = database(&state)?;
    if db::request_benchmark(db, &node, req.force, &principal.subject())
        .await?
        .is_none()
    {
        return Err(ApiError::new(
            StatusCode::NOT_FOUND,
            format!("node {node:?} hasn't reported its hardware"),
        ));
    }
    Ok((StatusCode::ACCEPTED, Json(one(&state, &node).await?)))
}
