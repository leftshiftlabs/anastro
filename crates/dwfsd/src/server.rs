//! The host agent's API ([`anastro_agent_proto::dwfsd`]), on a root-only
//! Unix socket.

use std::sync::Arc;

use anastro_agent_proto::Checkpointed;
use anastro_agent_proto::dwfsd::{
    CheckpointMount, DiffRequest, HandedOver, Handover, Mount, MountRequest, ReadRequest,
};
use anastro_api_types::machines::{FsDiff, FsEntry};
use axum::extract::{Path, Query, State};
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Deserialize;
use uuid::Uuid;

use crate::runner::{RunError, Runner};

pub fn router(runner: Arc<Runner>) -> Router {
    Router::new()
        .route("/v1/mounts", get(list))
        .route("/v1/mounts/{machine}", get(one).put(mount).delete(unmount))
        .route("/v1/mounts/{machine}/checkpoint", post(checkpoint))
        .route("/v1/mounts/{machine}/handover", post(handover))
        .route("/v1/diff", post(diff))
        .route("/v1/read", post(read))
        .with_state(runner)
}

impl IntoResponse for RunError {
    fn into_response(self) -> Response {
        if self.status.is_server_error() {
            tracing::warn!(status = %self.status, detail = self.detail, "dwfsd");
        }
        let body = serde_json::json!({
            "type": "about:blank",
            "title": self.status.canonical_reason().unwrap_or(""),
            "status": self.status.as_u16(),
            "detail": self.detail,
        });
        (
            self.status,
            [(header::CONTENT_TYPE, "application/problem+json")],
            body.to_string(),
        )
            .into_response()
    }
}

async fn list(State(r): State<Arc<Runner>>) -> Json<Vec<Mount>> {
    Json(r.list())
}

async fn one(State(r): State<Arc<Runner>>, Path(machine): Path<Uuid>) -> Response {
    match r.get(machine) {
        Some(m) => Json(m).into_response(),
        None => RunError {
            status: StatusCode::NOT_FOUND,
            detail: format!("no mount for {machine}"),
        }
        .into_response(),
    }
}

async fn mount(
    State(r): State<Arc<Runner>>,
    Path(machine): Path<Uuid>,
    Json(req): Json<MountRequest>,
) -> Result<Json<Mount>, RunError> {
    r.mount(machine, req).await.map(Json)
}

async fn diff(
    State(r): State<Arc<Runner>>,
    Json(req): Json<DiffRequest>,
) -> Result<Json<FsDiff>, RunError> {
    r.diff(req).await.map(Json)
}

async fn read(
    State(r): State<Arc<Runner>>,
    Json(req): Json<ReadRequest>,
) -> Result<Response, RunError> {
    if req.grep.is_some() {
        return r.grep(req).await.map(|g| Json(g).into_response());
    }
    r.read(req).await.map(|e: FsEntry| Json(e).into_response())
}

async fn checkpoint(
    State(r): State<Arc<Runner>>,
    Path(machine): Path<Uuid>,
    Json(req): Json<CheckpointMount>,
) -> Result<Json<Checkpointed>, RunError> {
    r.checkpoint(machine, req.link).await.map(Json)
}

async fn handover(
    State(r): State<Arc<Runner>>,
    Path(machine): Path<Uuid>,
    Json(req): Json<Handover>,
) -> Result<Json<HandedOver>, RunError> {
    r.handover(machine, req.release).await.map(Json)
}

#[derive(Deserialize)]
struct Unmount {
    #[serde(default = "yes")]
    checkpoint: bool,
}

fn yes() -> bool {
    true
}

async fn unmount(
    State(r): State<Arc<Runner>>,
    Path(machine): Path<Uuid>,
    Query(q): Query<Unmount>,
) -> Result<Response, RunError> {
    Ok(match r.unmount(machine, q.checkpoint).await? {
        Some(c) => Json(c).into_response(),
        None => StatusCode::NO_CONTENT.into_response(),
    })
}
