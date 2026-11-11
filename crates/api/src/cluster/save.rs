//! Saving a file edited in the web UI (§13.11, §15.3). The file browser
//! reads snapshots, but a save goes to the running machine's live workspace:
//! its host agent asks the guest agent to replace the file in `/workspace`,
//! so the write reaches `dwfsd`'s mount through `virtiofsd` as a command's
//! does (writing the volume on the host would leave the guest's page cache
//! stale). `expected_sha256`, the hash of what the edit started from, makes
//! a file a command or terminal changed meanwhile a 409 rather than lost
//! work. The save is then checkpointed, so it's in the machine's history and
//! diffs at once, and the thread the machine is attached to gets an entry
//! saying so, linked to the checkpoint (§14.5, [`super::activity`]).

use anastro_agent_proto::{FileWritten, WriteFile};
use anastro_api_types::Problem;
use anastro_api_types::machines::{SaveFile, SaveFileQuery, SavedFile};
use anastro_db::machines as db;
use anastro_iroh_transport::Method;
use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, Path, Query, State};
use axum::http::StatusCode;
use axum::{Extension, Json};
use data_encoding::BASE64;
use http_body_util::BodyExt;
use utoipa_axum::{router::OpenApiRouter, routes};
use uuid::Uuid;

use super::activity::{self, Action, Change};
use super::db as database;
use super::exec::Host;
use super::machines::machine_for;
use crate::auth::Principal;
use crate::{ApiError, AppState};

/// The largest file saved: the editor opens files of up to 1 MiB, and the
/// guest's frames hold 16 MiB.
const SAVE_MAX: usize = 8 << 20;

/// The problem type of a save refused because the file changed since
/// `expected_sha256`: the UI offers to overwrite it or reload.
pub const FILE_CHANGED: &str = "urn:anastro:problem:file-changed";

pub fn router() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(save_file))
        .layer(DefaultBodyLimit::max(SAVE_MAX / 3 * 4 + (64 << 10)))
}

fn bad(detail: impl Into<String>) -> ApiError {
    ApiError::new(StatusCode::BAD_REQUEST, detail)
}

/// Replace a file in the running machine's workspace (`/workspace` in it),
/// then checkpoint so the save is the new head. With `expected_sha256`, a
/// file that changed since the edit began is refused with 409. A stopped
/// machine is a 409 too: resume it first.
#[utoipa::path(
    put,
    path = "/v1/machines/{id}/files",
    tag = "machines",
    operation_id = "save_machine_file",
    extensions(
        ("x-roles" = json!(["project:editor"])),
        ("x-resource" = json!({ "kind": "machine", "path": "id" })),
    ),
    params(("id" = Uuid, Path), SaveFileQuery),
    request_body = SaveFile,
    responses(
        (status = 200, body = SavedFile),
        (status = 400, body = Problem),
        (status = 404, body = Problem),
        (status = 409, description = "No workspace, the machine isn't running, or the file changed since `expected_sha256`", body = Problem),
        (status = 413, description = "Larger than 8 MiB", body = Problem),
        (status = 503, description = "Its host can't be reached", body = Problem),
    )
)]
async fn save_file(
    State(app): State<AppState>,
    Extension(principal): Extension<Principal>,
    Path(id): Path<Uuid>,
    Query(q): Query<SaveFileQuery>,
    Json(req): Json<SaveFile>,
) -> Result<Json<SavedFile>, ApiError> {
    let db = database(&app)?;
    let m = machine_for(db, &principal, id).await?;
    let path = q.path.trim_matches('/').to_owned();
    if path.is_empty()
        || path
            .split('/')
            .any(|p| p.is_empty() || p == "." || p == "..")
    {
        return Err(bad(
            "a file's path is relative to the workspace root, without . or ..",
        ));
    }
    let size = BASE64
        .decode_len(req.content.len())
        .map_err(|e| bad(format!("the contents aren't base64: {e}")))?;
    if size > SAVE_MAX {
        return Err(ApiError::new(
            StatusCode::PAYLOAD_TOO_LARGE,
            "a saved file is at most 8 MiB",
        ));
    }
    BASE64
        .decode(req.content.as_bytes())
        .map_err(|e| bad(format!("the contents aren't base64: {e}")))?;
    if m.workspace_id.is_none() {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "the machine has no workspace: the cluster's filesystem was off when it was made",
        ));
    }
    if m.state != "running" || m.desired_state != "running" {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            format!("the machine is {}: resume it to save files", m.state),
        ));
    }
    let host = Host::of(&app, &m).await?;
    let written = write(
        &host,
        id,
        &WriteFile {
            path: path.clone(),
            content: req.content,
            expected_sha256: req.expected_sha256,
        },
    )
    .await?;
    db::touch(db, id).await?;
    let checkpointed = host.checkpoint(id, None).await;
    // The thread it's attached to reads that a person saved it (§14.5).
    let changed = match &checkpointed {
        Ok(c) => Change::of(c).map(Some),
        Err(_) => Some(None),
    };
    if let (Some(thread), Some(change)) = (m.thread_id, changed) {
        let saved = Action::Saved { path: &path };
        activity::record(&app, &principal, &m, thread, saved, change).await;
    }
    let (fs_id, checkpoint_error) = match checkpointed {
        Ok(c) => (Some(c.snapshot), None),
        Err(e) => (None, Some(e.to_string())),
    };
    Ok(Json(SavedFile {
        path,
        sha256: written.sha256,
        fs_id,
        checkpoint_error,
    }))
}

/// `PUT /v1/machines/{id}/files` on the host's `anastro/host/1`; its 400
/// and 409 pass on as they are, and its 412 is a 409 of [`FILE_CHANGED`].
async fn write(host: &Host, machine: Uuid, req: &WriteFile) -> Result<FileWritten, ApiError> {
    let unavailable = |detail: String| ApiError::new(StatusCode::SERVICE_UNAVAILABLE, detail);
    let body = serde_json::to_vec(req).expect("serializes");
    let resp = host
        .call(
            Method::PUT,
            &format!("/v1/machines/{machine}/files"),
            Some(body),
        )
        .await
        .map_err(|e| unavailable(format!("saving: reaching the host: {e:#}")))?;
    let status = resp.status();
    let bytes: Bytes = resp
        .into_body()
        .collect()
        .await
        .map(|b| b.to_bytes())
        .map_err(|e| unavailable(format!("saving: the host's answer broke: {e}")))?;
    if !status.is_success() {
        let detail = serde_json::from_slice::<Problem>(&bytes)
            .ok()
            .and_then(|p| p.detail)
            .unwrap_or_else(|| String::from_utf8_lossy(&bytes).trim().to_owned());
        return Err(match status {
            StatusCode::PRECONDITION_FAILED => ApiError {
                type_: Some(FILE_CHANGED),
                ..ApiError::new(StatusCode::CONFLICT, detail)
            },
            StatusCode::BAD_REQUEST | StatusCode::CONFLICT => ApiError::new(status, detail),
            _ => unavailable(format!("saving: {detail}")),
        });
    }
    serde_json::from_slice(&bytes)
        .map_err(|e| unavailable(format!("saving: the host's answer: {e}")))
}
