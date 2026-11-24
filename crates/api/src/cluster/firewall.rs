//! What the package firewall refused for a machine
//! (`docs/package-firewall.md`): its host agent passes on what the egress
//! proxy told it, kept as the machine's `machine.package_refused` events,
//! and the machine's viewers read them.

use anastro_agent_proto::firewall::PackageRefusal as Reported;
use anastro_api_types::Problem;
use anastro_api_types::machines::{HistoryQuery, PackageRefusal};
use anastro_db::machines as db;
use anastro_iroh_transport::Peer;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::{Extension, Json};
use serde_json::json;
use utoipa_axum::{router::OpenApiRouter, routes};
use uuid::Uuid;

use super::db as database;
use crate::{ApiError, AppState};

/// On `anastro/agent/1`.
pub fn agent_router() -> OpenApiRouter<AppState> {
    OpenApiRouter::new().routes(routes!(package_refused))
}

pub fn router() -> OpenApiRouter<AppState> {
    OpenApiRouter::new().routes(routes!(package_refusals))
}

/// What the egress proxy refused for the machine.
#[utoipa::path(
    post,
    path = "/v1/agent/machines/{id}/package-refusals",
    tag = "agent",
    operation_id = "agent_package_refused",
    request_body(content_type = "application/json", description = "agent-proto's `firewall::PackageRefusal`"),
    extensions(("x-roles" = json!(["agent"]))),
    responses((status = 200, description = "Recorded"), (status = 404, body = Problem))
)]
async fn package_refused(
    State(state): State<AppState>,
    peer: Option<Extension<Peer>>,
    Path(id): Path<Uuid>,
    Json(r): Json<Reported>,
) -> Result<Json<serde_json::Value>, ApiError> {
    if r.machine != id {
        return Err(ApiError::new(StatusCode::BAD_REQUEST, "another machine's"));
    }
    let m = super::integrations::placed(&state, peer, id).await?;
    let db = database(&state)?;
    db::package_refused(
        db,
        id,
        m.project_id,
        json!({
            "ecosystem": r.ecosystem,
            "package": r.package,
            "version": r.version,
            "action": r.action,
            "reason": r.reason,
            "ids": r.ids,
            "at": r.at.format(&time::format_description::well_known::Rfc3339).ok(),
        }),
    )
    .await?;
    Ok(Json(json!({})))
}

/// What the package firewall refused for the machine, newest first: malware
/// downloads, malware versions left out of a package's metadata, and what
/// couldn't be checked because OSV was down.
#[utoipa::path(
    get,
    path = "/v1/machines/{id}/package-refusals",
    tag = "machines",
    operation_id = "machine_package_refusals",
    extensions(
        ("x-roles" = json!(["project:viewer", "thread"])),
        ("x-resource" = json!({ "kind": "machine", "path": "id" })),
    ),
    params(("id" = Uuid, Path), HistoryQuery),
    responses((status = 200, body = Vec<PackageRefusal>), (status = 404, body = Problem))
)]
async fn package_refusals(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    Query(q): Query<HistoryQuery>,
) -> Result<Json<Vec<PackageRefusal>>, ApiError> {
    let db = database(&state)?;
    db::get(db, id)
        .await?
        .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "no such machine"))?;
    let limit = q.limit.unwrap_or(50).clamp(1, 500);
    let rows = db::package_refusals(db, id, limit).await?;
    Ok(Json(
        rows.into_iter()
            .map(|(created, p)| {
                let s = |k: &str| p.get(k).and_then(|v| v.as_str()).map(str::to_owned);
                PackageRefusal {
                    ecosystem: s("ecosystem").unwrap_or_default(),
                    package: s("package").unwrap_or_default(),
                    version: s("version"),
                    action: s("action").unwrap_or_default(),
                    reason: s("reason").unwrap_or_default(),
                    ids: p
                        .get("ids")
                        .and_then(|v| v.as_array())
                        .map(|a| {
                            a.iter()
                                .filter_map(|i| i.as_str().map(str::to_owned))
                                .collect()
                        })
                        .unwrap_or_default(),
                    at: s("at")
                        .and_then(|t| {
                            time::OffsetDateTime::parse(
                                &t,
                                &time::format_description::well_known::Rfc3339,
                            )
                            .ok()
                        })
                        .unwrap_or(created),
                }
            })
            .collect(),
    ))
}
