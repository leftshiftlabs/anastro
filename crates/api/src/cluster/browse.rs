//! `Fs.Diff` and the file browser (§13.11, §15.3): both need the lineage's
//! key, which the control plane never holds, so `apid` asks a worker host:
//! the machine's own while it runs (its `dwfsd` reads with the mounted
//! volume), else the host it last ran on, else any ready host. A host that
//! has no grant on a snapshot's workspace gets an RO one for a few minutes,
//! enough for the read-only leases its `dwfsd` takes; `schedd` leaves it
//! until it expires.

use anastro_agent_proto::dwfsd::{DiffRequest, Grep, ReadRequest};
use anastro_api_types::Problem;
use anastro_api_types::machines::{DiffQuery, FilesQuery, FsDiff, FsEntry, FsGrep, GrepQuery};
use anastro_db::Db;
use anastro_db::machines as db;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::{Extension, Json};
use dwfs_control::SnapshotId;
use dwfs_control::catalog;
use time::OffsetDateTime;
use utoipa_axum::{router::OpenApiRouter, routes};
use uuid::Uuid;

use super::db as database;
use super::exec::Host;
use crate::auth::Principal;
use crate::auth::resource::{self, Kind};
use crate::{ApiError, AppState};

/// How long a reading host's RO grant lasts.
const GRANT: time::Duration = time::Duration::minutes(10);
const READ_DEFAULT: u64 = 1 << 20;
const READ_MAX: u64 = 16 << 20;

pub fn router() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(machine_diff))
        .routes(routes!(machine_files))
        .routes(routes!(machine_grep))
        .routes(routes!(mount_snapshot))
        .routes(routes!(pin_snapshot, unpin_snapshot))
        .routes(routes!(list_snapshot_pins))
}

fn bad(detail: impl Into<String>) -> ApiError {
    ApiError::new(StatusCode::BAD_REQUEST, detail)
}

/// The machine, if it has a workspace; a thread reads any machine in its
/// project, as `history` does.
async fn machine(db: &Db, id: Uuid) -> Result<(db::Machine, Uuid), ApiError> {
    let m = db::get(db, id)
        .await?
        .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "no such machine"))?;
    let ws = m.workspace_id.ok_or_else(|| {
        ApiError::new(
            StatusCode::CONFLICT,
            "the machine has no workspace: the cluster's filesystem was off when it was made",
        )
    })?;
    Ok((m, ws))
}

/// A snapshot the caller may read beside the machine: one of its own
/// workspace's, or of another workspace in its lineage (a machine it was
/// made from, or made from it) in a project the caller can see. Its
/// workspace.
pub(super) async fn snapshot(
    db: &Db,
    principal: &Principal,
    workspace: Uuid,
    fs_id: &str,
) -> Result<(SnapshotId, Uuid), ApiError> {
    let id: SnapshotId = fs_id.parse().map_err(|e| bad(format!("{fs_id:?}: {e}")))?;
    let unknown = || {
        ApiError::new(
            StatusCode::NOT_FOUND,
            format!("no snapshot {fs_id} in this machine's lineage that you can see"),
        )
    };
    let (w, _, projects) = db::snapshot_workspace(db, id.as_str())
        .await?
        .ok_or_else(unknown)?;
    if w == workspace {
        return Ok((id, w));
    }
    let lineage = |w| async move {
        let mut conn = db.read().await?;
        Ok::<_, ApiError>(catalog::workspace_org(&mut conn, w).await?.1)
    };
    if lineage(w).await? != lineage(workspace).await? {
        return Err(unknown());
    }
    for p in projects {
        if resource::require(
            db,
            principal,
            Kind::Project,
            &p.to_string(),
            "project:viewer",
        )
        .await
        .is_ok()
        {
            return Ok((id, w));
        }
    }
    Err(unknown())
}

/// The host to read on, granted RO leases on `workspaces`.
async fn reader(app: &AppState, m: &db::Machine, workspaces: &[Uuid]) -> Result<Host, ApiError> {
    let db = database(app)?;
    let own = match m.host_id {
        Some(h) => db::get_host(db, h).await?,
        None => None,
    };
    let host = match own {
        Some(h) if m.state == "running" || h.state == "ready" => h,
        _ => db::list_hosts(db)
            .await?
            .into_iter()
            .filter(|h| h.state == "ready")
            .max_by_key(|h| h.last_heartbeat)
            .ok_or_else(|| {
                ApiError::new(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "no worker host is ready to read the snapshots on",
                )
            })?,
    };
    let until = OffsetDateTime::now_utc() + GRANT;
    let mut conn = db.write().await?;
    for w in workspaces {
        catalog::grant_ro(&mut conn, *w, &host.endpoint_id, until).await?;
    }
    drop(conn);
    Host::from_row(app, host)
}

/// What changed between two snapshots of the machine's workspace (or its
/// lineage), computed on a worker host (§13.11): by path, and as a unified
/// diff of the text files. `to` defaults to the head. A snapshot just
/// committed reads at once on the machine's host while it runs; elsewhere it
/// has to be Portable (409 until it is).
#[utoipa::path(
    get,
    path = "/v1/machines/{id}/diff",
    tag = "machines",
    operation_id = "machine_diff",
    extensions(
        ("x-roles" = json!(["project:viewer", "thread"])),
        ("x-resource" = json!({ "kind": "machine", "path": "id" })),
    ),
    params(("id" = Uuid, Path), DiffQuery),
    responses(
        (status = 200, body = FsDiff),
        (status = 400, body = Problem),
        (status = 404, description = "No such machine, or a snapshot you can't see", body = Problem),
        (status = 409, description = "No workspace, or a snapshot that isn't Portable yet", body = Problem),
        (status = 503, description = "No host could read the snapshots", body = Problem),
    )
)]
async fn machine_diff(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Path(id): Path<Uuid>,
    Query(q): Query<DiffQuery>,
) -> Result<Json<FsDiff>, ApiError> {
    let db = database(&state)?;
    let (m, ws) = machine(db, id).await?;
    let to = match q.to.clone().or_else(|| m.head.clone()) {
        Some(t) => t,
        None => {
            return Err(ApiError::new(
                StatusCode::CONFLICT,
                "the machine has no snapshot yet",
            ));
        }
    };
    let (from, wa) = snapshot(db, &principal, ws, &q.from).await?;
    let (to, wb) = snapshot(db, &principal, ws, &to).await?;
    let host = reader(&state, &m, &[wa, wb]).await?;
    let d = host
        .diff(&DiffRequest {
            from: from.to_string(),
            to: to.to_string(),
            machine: Some(id),
            patch: q.patch.unwrap_or(true),
            ignore_whitespace: q.ignore_whitespace.unwrap_or(false),
            path: q.path.clone(),
        })
        .await?;
    Ok(Json(d))
}

/// A file (its contents, base64, up to `limit`) or a directory (its
/// entries) at a snapshot of the machine's workspace, read on a worker host
/// as `diff` is. `fs_id` defaults to the head.
#[utoipa::path(
    get,
    path = "/v1/machines/{id}/files",
    tag = "machines",
    operation_id = "machine_files",
    extensions(
        ("x-roles" = json!(["project:viewer", "thread"])),
        ("x-resource" = json!({ "kind": "machine", "path": "id" })),
    ),
    params(("id" = Uuid, Path), FilesQuery),
    responses(
        (status = 200, body = FsEntry),
        (status = 400, body = Problem),
        (status = 404, description = "No such machine, snapshot or file", body = Problem),
        (status = 409, description = "No workspace, or a snapshot that isn't Portable yet", body = Problem),
        (status = 503, description = "No host could read the snapshot", body = Problem),
    )
)]
async fn machine_files(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Path(id): Path<Uuid>,
    Query(q): Query<FilesQuery>,
) -> Result<Json<FsEntry>, ApiError> {
    let db = database(&state)?;
    let (m, ws) = machine(db, id).await?;
    let fs_id = match q.fs_id.clone().or_else(|| m.head.clone()) {
        Some(f) => f,
        None => {
            return Err(ApiError::new(
                StatusCode::CONFLICT,
                "the machine has no snapshot yet",
            ));
        }
    };
    let (fs_id, w) = snapshot(db, &principal, ws, &fs_id).await?;
    let path = q.path.clone().unwrap_or_default();
    if path.split('/').any(|p| p == "..") {
        return Err(bad("a path is relative to the workspace root, without .."));
    }
    let host = reader(&state, &m, &[w]).await?;
    let e = host
        .read(&ReadRequest {
            fs_id: fs_id.to_string(),
            path,
            machine: Some(id),
            limit: q.limit.unwrap_or(READ_DEFAULT).min(READ_MAX),
            search: q.search.clone().filter(|s| !s.is_empty()),
            grep: None,
        })
        .await?;
    Ok(Json(e))
}

/// The lines of the text files at a snapshot of the machine's workspace
/// that contain `q` (T3 Code's project content search), searched on a
/// worker host as `files` reads: files up to 1 MiB, at most 500 lines, for
/// at most 10 seconds; what tools make (`.git`, `node_modules`, `target`,
/// …) left out. `fs_id` defaults to the head.
#[utoipa::path(
    get,
    path = "/v1/machines/{id}/files/grep",
    tag = "machines",
    operation_id = "machine_grep",
    extensions(
        ("x-roles" = json!(["project:viewer", "thread"])),
        ("x-resource" = json!({ "kind": "machine", "path": "id" })),
    ),
    params(("id" = Uuid, Path), GrepQuery),
    responses(
        (status = 200, body = FsGrep),
        (status = 400, description = "Too short or long, or not a regular expression", body = Problem),
        (status = 404, description = "No such machine or snapshot", body = Problem),
        (status = 409, description = "No workspace, or a snapshot that isn't Portable yet", body = Problem),
        (status = 503, description = "No host could read the snapshot", body = Problem),
    )
)]
async fn machine_grep(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Path(id): Path<Uuid>,
    Query(q): Query<GrepQuery>,
) -> Result<Json<FsGrep>, ApiError> {
    let n = q.q.chars().count();
    if !(1..=256).contains(&n) {
        return Err(bad("search for 1 to 256 characters"));
    }
    let db = database(&state)?;
    let (m, ws) = machine(db, id).await?;
    let fs_id = match q.fs_id.clone().or_else(|| m.head.clone()) {
        Some(f) => f,
        None => {
            return Err(ApiError::new(
                StatusCode::CONFLICT,
                "the machine has no snapshot yet",
            ));
        }
    };
    let (fs_id, w) = snapshot(db, &principal, ws, &fs_id).await?;
    let host = reader(&state, &m, &[w]).await?;
    let g = host
        .grep(&ReadRequest {
            fs_id: fs_id.to_string(),
            path: String::new(),
            machine: Some(id),
            limit: 0,
            search: None,
            grep: Some(Grep {
                pattern: q.q,
                case_sensitive: q.case_sensitive.unwrap_or(false),
                whole_word: q.whole_word.unwrap_or(false),
                regex: q.regex.unwrap_or(false),
            }),
        })
        .await?;
    Ok(Json(g))
}

/// Keep a snapshot until this user removes their pin.
#[utoipa::path(
    put, path = "/v1/machines/{id}/pins/{fs_id}", tag = "fs", operation_id = "pin_snapshot",
    extensions(("x-roles" = json!(["project:viewer"])), ("x-resource" = json!({"kind":"machine", "path":"id"}))),
    params(("id" = Uuid, Path), ("fs_id" = String, Path)),
    request_body = anastro_api_types::dwfs::UserPin,
    responses((status = 204), (status = 404, body = Problem), (status = 409, body = Problem))
)]
async fn pin_snapshot(
    State(state): State<AppState>,
    Extension(p): Extension<Principal>,
    Path((id, fs_id)): Path<(Uuid, String)>,
    Json(req): Json<anastro_api_types::dwfs::UserPin>,
) -> Result<StatusCode, ApiError> {
    if p.user().is_none() {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "pins belong to people",
        ));
    }
    if req.note.as_ref().is_some_and(|n| n.len() > 4096) {
        return Err(bad("pin note exceeds 4096 bytes"));
    }
    let db = database(&state)?;
    let (_, ws) = machine(db, id).await?;
    let (snapshot, _) = snapshot(db, &p, ws, &fs_id).await?;
    catalog::pin(
        &mut *db.write().await?,
        &snapshot,
        &p.subject(),
        req.note.as_deref(),
    )
    .await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Remove only the caller's pin. Other people's pins remain retention roots.
#[utoipa::path(
    delete, path = "/v1/machines/{id}/pins/{fs_id}", tag = "fs", operation_id = "unpin_snapshot",
    extensions(("x-roles" = json!(["project:viewer"])), ("x-resource" = json!({"kind":"machine", "path":"id"}))),
    params(("id" = Uuid, Path), ("fs_id" = String, Path)), responses((status = 204), (status = 404, body = Problem))
)]
async fn unpin_snapshot(
    State(state): State<AppState>,
    Extension(p): Extension<Principal>,
    Path((id, fs_id)): Path<(Uuid, String)>,
) -> Result<StatusCode, ApiError> {
    if p.user().is_none() {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "pins belong to people",
        ));
    }
    let db = database(&state)?;
    let (_, ws) = machine(db, id).await?;
    let (snapshot, _) = snapshot(db, &p, ws, &fs_id).await?;
    if !catalog::unpin(&mut *db.write().await?, &snapshot, &p.subject()).await? {
        return Err(ApiError::new(
            StatusCode::NOT_FOUND,
            "no pin of yours on this snapshot",
        ));
    }
    Ok(StatusCode::NO_CONTENT)
}

/// List the caller's pins in this machine's workspace.
#[utoipa::path(
    get, path = "/v1/machines/{id}/pins", tag = "fs", operation_id = "list_snapshot_pins",
    extensions(("x-roles" = json!(["project:viewer"])), ("x-resource" = json!({"kind":"machine", "path":"id"}))),
    params(("id" = Uuid, Path)), responses((status = 200, body = [anastro_api_types::dwfs::SnapshotPin]))
)]
async fn list_snapshot_pins(
    State(state): State<AppState>,
    Extension(p): Extension<Principal>,
    Path(id): Path<Uuid>,
) -> Result<Json<Vec<anastro_api_types::dwfs::SnapshotPin>>, ApiError> {
    if p.user().is_none() {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "pins belong to people",
        ));
    }
    let db = database(&state)?;
    let (_, ws) = machine(db, id).await?;
    let rows: Vec<(String, Option<String>)> = sqlx::query_as("select p.snapshot_id, p.note from dwfs.pins p join dwfs.snapshots s on s.id = p.snapshot_id where s.workspace_id = $1 and p.owner = $2 order by p.snapshot_id")
        .bind(ws).bind(p.subject()).fetch_all(&mut *db.read().await?).await?;
    Ok(Json(
        rows.into_iter()
            .map(|(snapshot, note)| anastro_api_types::dwfs::SnapshotPin { snapshot, note })
            .collect(),
    ))
}

/// Authorize this enrolled workstation to mount a retained Portable snapshot read-only.
/// The grant expires quickly and the workstation must renew it through this authenticated API.
#[utoipa::path(post, path = "/v1/machines/{id}/mount", tag = "fs", operation_id = "mount_snapshot",
    extensions(("x-roles" = json!(["project:viewer"])), ("x-resource" = json!({"kind":"machine", "path":"id"}))),
    params(("id" = Uuid, Path)), request_body = anastro_api_types::dwfs::MountSnapshot,
    responses((status = 204), (status = 404, body = Problem)))]
async fn mount_snapshot(
    State(state): State<AppState>,
    Extension(p): Extension<Principal>,
    Extension(anastro_iroh_transport::Peer(peer)): Extension<anastro_iroh_transport::Peer>,
    Path(id): Path<Uuid>,
    Json(req): Json<anastro_api_types::dwfs::MountSnapshot>,
) -> Result<StatusCode, ApiError> {
    if p.user().is_none() {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "workstation mounts require a user device",
        ));
    }
    let db = database(&state)?;
    let (_, ws) = machine(db, id).await?;
    let (snapshot, workspace) = snapshot(db, &p, ws, &req.snapshot).await?;
    let mut conn = db.write().await?;
    let snap = catalog::get_snapshot(&mut conn, &snapshot).await?;
    if !snap.portable {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "snapshot is not Portable",
        ));
    }
    catalog::grant_ro(
        &mut conn,
        workspace,
        &peer.to_string(),
        OffsetDateTime::now_utc() + time::Duration::minutes(2),
    )
    .await?;
    Ok(StatusCode::NO_CONTENT)
}
