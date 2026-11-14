//! The DWFS control API for runners (`dwfs/1`, `api/openapi/dwfs.json`,
//! §13.10), served by `apid` over iroh only. Every enrolled peer is a
//! [`Principal::Runner`]; what it may touch is decided by its grants and
//! leases (`dwfs_control::catalog`), not by roles.

use std::sync::Arc;

use anastro_api_types::Problem;
use anastro_api_types::dwfs::{
    AcquireLease, AdoptOrphan, AdoptResult, Branch, CheckpointLink, CommitResult, CommitSnapshot,
    CreateBranch, Lease, LeaseMode, Location, Locations, LookupLocations, Pin, PresignPuts,
    PresignedPut, PutRetainSet, RegisterLocations, Snapshot, Usage, WithLease,
};
use anastro_db::Db;
use anastro_iroh_transport::Peer;
use axum::extract::{MatchedPath, Path, Query, Request, State};
use axum::http::StatusCode;
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::{Extension, Json};
use dwfs_control::catalog::{self, Error, LeaseTiming, LinkWriter, Target};
use dwfs_control::ids::{ObjectId, PackId, SnapshotId, pack_key, snapshot_key};
use dwfs_control::restore;
use dwfs_control::store::{Credentials, ObjectStore};
use dwfs_control::token::LeaseSigner;
use serde::Deserialize;
use time::OffsetDateTime;
use utoipa::{IntoParams, OpenApi};
use utoipa_axum::{router::OpenApiRouter, routes};
use uuid::Uuid;

use crate::ApiError;
use crate::auth::{Policies, Principal};

/// How long a presigned PUT stays valid (§12.3: a few minutes).
const PRESIGN_TTL: time::Duration = time::Duration::minutes(5);
const MAX_PRESIGN: usize = 1000;

#[derive(OpenApi)]
#[openapi(
    info(title = "Anastro dwfs/1", description = "DWFS control API for runners, served by apid over iroh (dwfs/1, §13.10)."),
    tags(
        (name = "leases", description = "Leases, epochs and store access (§13.7, §12.3)"),
        (name = "snapshots", description = "Branches, the head CAS and snapshot state"),
        (name = "locations", description = "The location index (§13.8)"),
        (name = "retention", description = "Pins, retain sets and usage (§13.11, §13.12)"),
    ),
    components(schemas(Problem))
)]
struct DwfsDoc;

#[derive(Clone)]
pub struct DwfsState {
    pub db: Db,
    /// `dwfs/lease_signing_key`; without it no lease is granted.
    pub signer: Option<Arc<LeaseSigner>>,
    pub timing: LeaseTiming,
    /// Mints runners' store access; without it leases carry none and
    /// `presign_puts` is unavailable.
    pub credentials: Option<Arc<dyn Credentials>>,
    /// Read access to the workspaces store, to check uploads and adopt
    /// orphans.
    pub store: Option<Arc<dyn ObjectStore>>,
    /// Writes thread checkpoint links in the head CAS's transaction (§14.5).
    pub links: Option<Arc<dyn LinkWriter>>,
}

/// Checkpoint links into `threads.checkpoint_links` (§14.5), in the head
/// CAS's transaction. A link's `entry` is `<conversation>/<task>`, as the
/// tool call sent it in `X-Anastro-Thread-Entry`.
pub struct ThreadLinks;

impl LinkWriter for ThreadLinks {
    fn write<'a>(
        &'a self,
        conn: &'a mut sqlx::PgConnection,
        snapshot: &'a SnapshotId,
        link: &'a CheckpointLink,
    ) -> futures::future::BoxFuture<'a, Result<(), sqlx::Error>> {
        Box::pin(async move {
            let (conversation, entry) =
                anastro_db::threads::parse_entry(&link.entry).ok_or_else(|| {
                    sqlx::Error::Decode(format!("checkpoint link entry {:?}", link.entry).into())
                })?;
            anastro_db::threads::link_checkpoint(
                conn,
                link.thread,
                conversation,
                entry,
                link.machine,
                snapshot.as_str(),
            )
            .await
        })
    }
}

pub fn router() -> OpenApiRouter<DwfsState> {
    OpenApiRouter::with_openapi(DwfsDoc::openapi())
        .routes(routes!(acquire_lease))
        .routes(routes!(authorize_peer))
        .routes(routes!(peer_routes))
        .routes(routes!(transfer_lease))
        .routes(routes!(handoff_target))
        .routes(routes!(renew_lease))
        .routes(routes!(release_lease))
        .routes(routes!(presign_puts))
        .routes(routes!(create_branch))
        .routes(routes!(commit_snapshot))
        .routes(routes!(adopt_orphan))
        .routes(routes!(register_locations))
        .routes(routes!(lookup_locations))
        .routes(routes!(get_snapshot))
        .routes(routes!(mark_portable))
        .routes(routes!(report_provider))
        .routes(routes!(pin, unpin))
        .routes(routes!(put_retain_set))
        .routes(routes!(usage))
}

/// Every iroh peer is a runner; requests without one (there is no TCP
/// listener for dwfs/1) are refused. No audit events: the catalog records
/// what leases did, and renewals every few seconds would flood the log.
pub(crate) async fn gate(
    State(policies): State<Arc<Policies>>,
    matched: Option<MatchedPath>,
    mut req: Request,
    next: Next,
) -> Response {
    let Some(operation) = matched
        .as_ref()
        .and_then(|p| policies.operation(req.method(), p.as_str()))
        .map(str::to_owned)
    else {
        return ApiError::new(StatusCode::FORBIDDEN, "no such operation").into_response();
    };
    let Some(Peer(id)) = req.extensions().get::<Peer>().copied() else {
        return ApiError::new(StatusCode::UNAUTHORIZED, "dwfs/1 is served over iroh only")
            .into_response();
    };
    let principal = Principal::Runner {
        endpoint: id.to_string(),
    };
    if !policies.allows(&principal, &operation) {
        return ApiError::new(StatusCode::FORBIDDEN, "not allowed").into_response();
    }
    req.extensions_mut().insert(principal);
    next.run(req).await
}

fn runner(p: &Principal) -> Result<&str, ApiError> {
    match p {
        Principal::Runner { endpoint } => Ok(endpoint),
        _ => Err(ApiError::new(StatusCode::FORBIDDEN, "runners only")),
    }
}

impl From<Error> for ApiError {
    fn from(e: Error) -> Self {
        let status = match &e {
            Error::NotFound(_) => StatusCode::NOT_FOUND,
            Error::Invalid(_) => StatusCode::BAD_REQUEST,
            Error::Forbidden(_) => StatusCode::FORBIDDEN,
            Error::Conflict(_) | Error::LeaseHeld { .. } | Error::Fenced => StatusCode::CONFLICT,
            Error::Unavailable(_) => StatusCode::SERVICE_UNAVAILABLE,
            Error::Db(e) => {
                tracing::error!(error = %e, "database");
                return ApiError::new(StatusCode::SERVICE_UNAVAILABLE, "database unavailable");
            }
            Error::Store(e) => {
                tracing::warn!(error = %e, "workspaces store");
                StatusCode::BAD_GATEWAY
            }
        };
        ApiError::new(status, e.to_string())
    }
}

fn bad(e: impl std::fmt::Display) -> ApiError {
    ApiError::new(StatusCode::BAD_REQUEST, e.to_string())
}

fn snapshot_id(s: &str) -> Result<SnapshotId, ApiError> {
    s.parse().map_err(bad)
}

fn object_ids(ids: &[String]) -> Result<Vec<ObjectId>, ApiError> {
    ids.iter().map(|i| i.parse().map_err(bad)).collect()
}

fn unavailable(what: &str) -> ApiError {
    ApiError::new(
        StatusCode::SERVICE_UNAVAILABLE,
        format!("this apid has no {what}"),
    )
}

/// Wrapped keys, base64, for `AcquireLease`: an RO lease gets no OCK.
type Wrapped = (Option<String>, Option<String>);

async fn lease_response(
    state: &DwfsState,
    l: catalog::Lease,
    providers: Vec<String>,
    (wrapped_lmk, wrapped_ock): Wrapped,
) -> Result<Lease, ApiError> {
    let signer = state
        .signer
        .as_ref()
        .ok_or_else(|| unavailable("lease-signing key (dwfs/lease_signing_key)"))?;
    let now = OffsetDateTime::now_utc();
    if l.expires_at <= now {
        return Err(Error::Conflict("the lease expired".into()).into());
    }
    let credentials = match &state.credentials {
        Some(c) => {
            let credentials = c.read_only(l.org, l.expires_at).await.map_err(|e| {
                tracing::warn!(error = %e, "minting store credentials");
                ApiError::new(StatusCode::BAD_GATEWAY, "couldn't mint store credentials")
            })?;
            if credentials.expires_at > l.expires_at {
                tracing::error!(
                    lease = %l.id,
                    lease_expires_at = %l.expires_at,
                    credentials_expires_at = %credentials.expires_at,
                    "credential issuer exceeded the lease expiry"
                );
                return Err(ApiError::new(
                    StatusCode::BAD_GATEWAY,
                    "credential issuer exceeded the lease expiry",
                ));
            }
            Some(credentials)
        }
        None => None,
    };
    if l.mode == LeaseMode::Ro {
        let mut conn = state.db.read().await?;
        let current = catalog::held_lease(&mut conn, &l.runner, l.id, false).await?;
        if current.grant_generation != l.grant_generation {
            return Err(Error::Fenced.into());
        }
    }
    Ok(Lease {
        token: signer.sign(&l.claims(now)),
        token_key: signer.public().to_string(),
        id: l.id,
        mode: l.mode,
        epoch: l.epoch,
        org: l.org,
        workspace: l.workspace,
        lineage: l.lineage,
        branch: l.branch,
        snapshot: l.snapshot.map(String::from),
        expires_at: l.expires_at,
        credentials,
        providers,
        renew_every_secs: state.timing.renew_every.as_secs(),
        pause_after_secs: state.timing.pause_after.as_secs(),
        wrapped_lmk,
        wrapped_ock,
    })
}

/// Lease a branch read-write or a Portable snapshot read-only, under a grant.
/// RW bumps the branch's epoch, fencing whoever held it.
#[utoipa::path(
    post,
    path = "/v1/leases",
    tag = "leases",
    operation_id = "acquire_lease",
    extensions(("x-roles" = json!(["runner"]))),
    request_body = AcquireLease,
    responses(
        (status = 201, body = Lease),
        (status = 403, description = "No grant for this runner", body = Problem),
        (status = 404, body = Problem),
        (status = 409, description = "Another runner holds the branch, or the snapshot isn't Portable", body = Problem),
        (status = 503, description = "No lease-signing key", body = Problem),
    )
)]
async fn acquire_lease(
    State(state): State<DwfsState>,
    Extension(p): Extension<Principal>,
    Json(req): Json<AcquireLease>,
) -> Result<(StatusCode, Json<Lease>), ApiError> {
    let runner = runner(&p)?;
    if state.signer.is_none() {
        return Err(unavailable("lease-signing key (dwfs/lease_signing_key)"));
    }
    let target = match (req.branch, req.snapshot.as_deref()) {
        (Some(b), None) => Target::Branch(b),
        (None, Some(s)) => Target::Snapshot(snapshot_id(s)?),
        _ => return Err(bad("give one of branch and snapshot")),
    };
    let mut conn = state.db.write().await?;
    let l = catalog::acquire_lease(&mut conn, runner, &target, req.mode, state.timing).await?;
    let providers = match &l.snapshot {
        Some(s) => catalog::providers(&mut conn, s, runner).await?,
        None => Vec::new(),
    };
    let (lmk, ock) = catalog::wrapped_keys(&mut conn, l.lineage).await?;
    let b64 = |k: Vec<u8>| data_encoding::BASE64.encode(&k);
    let wrapped = (
        lmk.map(b64),
        ock.filter(|_| l.mode == LeaseMode::Rw).map(b64),
    );
    drop(conn);
    Ok((
        StatusCode::CREATED,
        Json(lease_response(&state, l, providers, wrapped).await?),
    ))
}

/// Extend a lease by the TTL, with a fresh token and credentials.
#[utoipa::path(
    post,
    path = "/v1/leases/{id}/renew",
    tag = "leases",
    operation_id = "renew_lease",
    extensions(("x-roles" = json!(["runner"]))),
    params(("id" = Uuid, Path)),
    responses(
        (status = 200, body = Lease),
        (status = 403, description = "The read-only grant expired or was revoked", body = Problem),
        (status = 404, body = Problem),
        (status = 409, description = "Expired, released, or fenced by a newer lease", body = Problem),
    )
)]
async fn renew_lease(
    State(state): State<DwfsState>,
    Extension(p): Extension<Principal>,
    Path(id): Path<Uuid>,
) -> Result<Json<Lease>, ApiError> {
    let runner = runner(&p)?;
    let mut conn = state.db.write().await?;
    let l = catalog::renew_lease(&mut conn, runner, id, state.timing).await?;
    drop(conn);
    Ok(Json(
        lease_response(&state, l, Vec::new(), (None, None)).await?,
    ))
}

#[utoipa::path(
    delete,
    path = "/v1/leases/{id}",
    tag = "leases",
    operation_id = "release_lease",
    extensions(("x-roles" = json!(["runner"]))),
    params(("id" = Uuid, Path)),
    responses((status = 204, description = "Released"), (status = 404, body = Problem))
)]
async fn release_lease(
    State(state): State<DwfsState>,
    Extension(p): Extension<Principal>,
    Path(id): Path<Uuid>,
) -> Result<StatusCode, ApiError> {
    let runner = runner(&p)?;
    let mut conn = state.db.write().await?;
    catalog::release_lease(&mut conn, runner, id).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// One presigned PUT URL per pack (and snapshot object) the RW lease uploads
/// (§12.3). Runners never get credentials that can delete or overwrite.
#[utoipa::path(
    post,
    path = "/v1/leases/{id}/presign",
    tag = "leases",
    operation_id = "presign_puts",
    extensions(("x-roles" = json!(["runner"]))),
    params(("id" = Uuid, Path)),
    request_body = PresignPuts,
    responses(
        (status = 200, body = Vec<PresignedPut>),
        (status = 403, description = "Not an RW lease", body = Problem),
        (status = 409, description = "Fenced, or a pack is being deleted", body = Problem),
        (status = 503, description = "No credential issuer for the store", body = Problem),
    )
)]
async fn presign_puts(
    State(state): State<DwfsState>,
    Extension(p): Extension<Principal>,
    Path(id): Path<Uuid>,
    Json(req): Json<PresignPuts>,
) -> Result<Json<Vec<PresignedPut>>, ApiError> {
    let runner = runner(&p)?;
    if req.packs.len() + req.snapshots.len() > MAX_PRESIGN {
        return Err(bad(format!("at most {MAX_PRESIGN} objects per request")));
    }
    let packs: Vec<PackId> = req
        .packs
        .iter()
        .map(|p| p.parse().map_err(bad))
        .collect::<Result<_, _>>()?;
    let snapshots: Vec<SnapshotId> = req
        .snapshots
        .iter()
        .map(|s| snapshot_id(s))
        .collect::<Result<_, _>>()?;
    let creds = state
        .credentials
        .clone()
        .ok_or_else(|| unavailable("credential issuer for the workspaces store"))?;
    let mut conn = state.db.write().await?;
    let l = catalog::held_lease(&mut conn, runner, id, true).await?;
    if !catalog::current(&mut conn, &l).await? {
        return Err(Error::Fenced.into());
    }
    catalog::touch_packs(&mut conn, l.org, &packs).await?;
    drop(conn);
    let expires_at = std::cmp::min(OffsetDateTime::now_utc() + PRESIGN_TTL, l.expires_at);
    let keys = packs
        .iter()
        .map(|p| pack_key(l.org, p))
        .chain(snapshots.iter().map(|s| snapshot_key(l.org, s)));
    let mut out = Vec::new();
    for key in keys {
        let p = creds.presign_put(&key, expires_at).await.map_err(|e| {
            tracing::warn!(error = %e, key, "presigning");
            ApiError::new(StatusCode::BAD_GATEWAY, "couldn't presign the upload")
        })?;
        out.push(PresignedPut {
            key,
            url: p.url,
            headers: p.headers,
            expires_at,
        });
    }
    Ok(Json(out))
}

fn branch(b: catalog::Branch) -> Branch {
    Branch {
        id: b.id,
        workspace: b.workspace,
        lineage: b.lineage,
        head: b.head.map(String::from),
        epoch: b.epoch,
        forked_from: b.forked_from.map(String::from),
    }
}

/// A new branch whose head is the snapshot: time travel, rollback and fork
/// (§13.7). Needs an RW grant on the workspace.
#[utoipa::path(
    post,
    path = "/v1/branches",
    tag = "snapshots",
    operation_id = "create_branch",
    extensions(("x-roles" = json!(["runner"]))),
    request_body = CreateBranch,
    responses(
        (status = 201, body = Branch),
        (status = 403, body = Problem),
        (status = 404, body = Problem),
        (status = 409, description = "The snapshot is no longer retained", body = Problem),
    )
)]
async fn create_branch(
    State(state): State<DwfsState>,
    Extension(p): Extension<Principal>,
    Json(req): Json<CreateBranch>,
) -> Result<(StatusCode, Json<Branch>), ApiError> {
    let runner = runner(&p)?;
    let from = snapshot_id(&req.from_snapshot)?;
    let mut conn = state.db.write().await?;
    let snap = catalog::get_snapshot(&mut conn, &from).await?;
    let workspace = req.workspace.unwrap_or(snap.workspace);
    catalog::check_grant(&mut conn, workspace, runner, LeaseMode::Rw).await?;
    let b = catalog::create_branch(&mut conn, &from, Some(workspace)).await?;
    Ok((StatusCode::CREATED, Json(branch(b))))
}

/// The head CAS (§13.9): `ok`, `conflict` or `fenced`, in one transaction with
/// the lease check and the checkpoint link. A conflicting or fenced snapshot
/// is kept as Orphaned.
#[utoipa::path(
    post,
    path = "/v1/branches/{id}/commit",
    tag = "snapshots",
    operation_id = "commit_snapshot",
    extensions(("x-roles" = json!(["runner"]))),
    params(("id" = Uuid, Path, description = "The branch")),
    request_body = CommitSnapshot,
    responses(
        (status = 200, body = CommitResult),
        (status = 400, body = Problem),
        (status = 403, body = Problem),
        (status = 404, body = Problem),
        (status = 503, description = "Checkpoint links aren't available", body = Problem),
    )
)]
async fn commit_snapshot(
    State(state): State<DwfsState>,
    Extension(p): Extension<Principal>,
    Path(id): Path<Uuid>,
    Json(req): Json<CommitSnapshot>,
) -> Result<Json<CommitResult>, ApiError> {
    let runner = runner(&p)?;
    let store = state
        .store
        .clone()
        .ok_or_else(|| unavailable("workspaces store verification"))?;
    let commit = catalog::Commit {
        lease: req.lease,
        expected_parent: req
            .expected_parent
            .as_deref()
            .map(snapshot_id)
            .transpose()?,
        epoch: req.epoch,
        snapshot: snapshot_id(&req.snapshot)?,
        manifest_key: req.manifest_key,
        format_version: req
            .format_version
            .unwrap_or_else(|| dwfs_control::format::FORMAT_VERSION.into()),
    };
    let link = match (&req.checkpoint_link, &state.links) {
        (Some(link), Some(writer)) => Some((writer.as_ref(), link)),
        (Some(_), None) => return Err(unavailable("checkpoint-link writer")),
        (None, _) => None,
    };
    let mut conn = state.db.write().await?;
    if let Some(link) = &req.checkpoint_link {
        if anastro_db::threads::parse_entry(&link.entry).is_none() {
            return Err(bad("a checkpoint link's entry is <conversation>/<task>"));
        }
        let thread: Option<(i32,)> = sqlx::query_as("select 1 from threads.threads where id = $1")
            .bind(link.thread)
            .fetch_optional(&mut *conn)
            .await
            .map_err(Error::from)?;
        if thread.is_none() {
            return Err(ApiError::new(StatusCode::NOT_FOUND, "no such thread"));
        }
    }
    let l = catalog::get_lease(&mut conn, runner, req.lease).await?;
    if l.branch != Some(id) {
        return Err(bad("the lease isn't on this branch"));
    }
    let r = catalog::commit_snapshot(&mut conn, runner, &commit, store.as_ref(), link).await?;
    Ok(Json(CommitResult {
        outcome: r.outcome,
        head: r.head.map(String::from),
        epoch: r.epoch,
    }))
}

/// Move the branch head to an Orphaned snapshot, once every pack it reaches is
/// verified to exist (§13.14). A snapshot the catalog lacks is read from the
/// store.
#[utoipa::path(
    post,
    path = "/v1/branches/{id}/adopt",
    tag = "snapshots",
    operation_id = "adopt_orphan",
    extensions(("x-roles" = json!(["runner"]))),
    params(("id" = Uuid, Path, description = "The branch")),
    request_body = AdoptOrphan,
    responses(
        (status = 200, body = AdoptResult),
        (status = 404, body = Problem),
        (status = 409, description = "Fenced, or a manifest isn't in the store", body = Problem),
        (status = 503, description = "No store access", body = Problem),
    )
)]
async fn adopt_orphan(
    State(state): State<DwfsState>,
    Extension(p): Extension<Principal>,
    Path(id): Path<Uuid>,
    Json(req): Json<AdoptOrphan>,
) -> Result<Json<AdoptResult>, ApiError> {
    let runner = runner(&p)?;
    let snapshot = snapshot_id(&req.snapshot)?;
    let store = state
        .store
        .clone()
        .ok_or_else(|| unavailable("access to the workspaces store"))?;
    {
        let mut conn = state.db.read().await?;
        if catalog::get_lease(&mut conn, runner, req.lease)
            .await?
            .branch
            != Some(id)
        {
            return Err(bad("the lease isn't on this branch"));
        }
    }
    let r = restore::adopt_orphan(&state.db, store.as_ref(), runner, req.lease, &snapshot).await?;
    Ok(Json(AdoptResult {
        outcome: r.outcome,
        missing_objects: r.missing_objects,
        missing_packs: r.missing_packs,
    }))
}

#[utoipa::path(
    post,
    path = "/v1/locations",
    tag = "locations",
    operation_id = "register_locations",
    extensions(("x-roles" = json!(["runner"]))),
    request_body = RegisterLocations,
    responses(
        (status = 204, description = "Registered"),
        (status = 400, body = Problem),
        (status = 409, description = "A pack is being deleted: upload it again shortly", body = Problem),
        (status = 503, description = "No store access", body = Problem),
    )
)]
async fn register_locations(
    State(state): State<DwfsState>,
    Extension(p): Extension<Principal>,
    Json(req): Json<RegisterLocations>,
) -> Result<StatusCode, ApiError> {
    let runner = runner(&p)?;
    if req.locations.len() > catalog::MAX_REGISTER_LOCATIONS {
        return Err(bad(format!(
            "at most {} locations per registration",
            catalog::MAX_REGISTER_LOCATIONS
        )));
    }
    let locations: Vec<catalog::Location> = req
        .locations
        .iter()
        .map(|l| {
            Ok(catalog::Location {
                id: l.id.parse().map_err(bad)?,
                pack: l.pack.parse().map_err(bad)?,
                offset: l.offset,
                len: l.len,
            })
        })
        .collect::<Result<_, ApiError>>()?;
    let store = state
        .store
        .clone()
        .ok_or_else(|| unavailable("access to the workspaces store"))?;
    let mut conn = state.db.write().await?;
    catalog::register_locations(&mut conn, store.as_ref(), runner, req.lease, &locations).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// For dedup and stale `pack_hint`s: only IDs whose pack is live.
#[utoipa::path(
    post,
    path = "/v1/locations/lookup",
    tag = "locations",
    operation_id = "lookup_locations",
    extensions(("x-roles" = json!(["runner"]))),
    request_body = LookupLocations,
    responses((status = 200, body = Locations), (status = 400, body = Problem))
)]
async fn lookup_locations(
    State(state): State<DwfsState>,
    Extension(p): Extension<Principal>,
    Json(req): Json<LookupLocations>,
) -> Result<Json<Locations>, ApiError> {
    let runner = runner(&p)?;
    let ids = object_ids(&req.ids)?;
    let mut conn = state.db.read().await?;
    let found = catalog::lookup_locations(&mut conn, runner, req.lease, &ids).await?;
    Ok(Json(Locations {
        locations: found
            .into_iter()
            .map(|l| Location {
                id: l.id.to_string(),
                pack: l.pack.to_string(),
                offset: l.offset,
                len: l.len,
            })
            .collect(),
    }))
}

/// A snapshot's public fields, state and provider hints, for runners with a
/// grant or lease in its lineage.
#[utoipa::path(
    get,
    path = "/v1/snapshots/{id}",
    tag = "snapshots",
    operation_id = "get_snapshot",
    extensions(("x-roles" = json!(["runner"]))),
    params(("id" = String, Path)),
    responses((status = 200, body = Snapshot), (status = 404, body = Problem))
)]
async fn get_snapshot(
    State(state): State<DwfsState>,
    Extension(p): Extension<Principal>,
    Path(id): Path<String>,
) -> Result<Json<Snapshot>, ApiError> {
    let runner = runner(&p)?;
    let id = snapshot_id(&id)?;
    let mut conn = state.db.read().await?;
    let s = catalog::get_snapshot(&mut conn, &id).await?;
    if !catalog::may_read(&mut conn, runner, s.lineage).await? {
        return Err(Error::NotFound("snapshot").into());
    }
    let providers = catalog::providers(&mut conn, &id, runner).await?;
    Ok(Json(Snapshot {
        id: s.id.into(),
        parent: s.parent.map(String::from),
        epoch: s.epoch,
        state: s.state,
        format_version: s.format_version,
        manifest_key: s.manifest_key,
        org: s.org,
        workspace: s.workspace,
        lineage: s.lineage,
        branch: s.branch,
        created_at: s.created_at,
        committed_at: s.committed_at,
        portable: s.portable,
        providers,
    }))
}

/// Its packs, ref manifest and object are in the store. Never before its
/// parent; emits `snapshot.portable`.
#[utoipa::path(
    post,
    path = "/v1/snapshots/{id}/portable",
    tag = "snapshots",
    operation_id = "mark_portable",
    extensions(("x-roles" = json!(["runner"]))),
    params(("id" = String, Path)),
    request_body = WithLease,
    responses(
        (status = 204, description = "Portable"),
        (status = 409, description = "Its parent isn't Portable, or its object isn't uploaded", body = Problem),
    )
)]
async fn mark_portable(
    State(state): State<DwfsState>,
    Extension(p): Extension<Principal>,
    Path(id): Path<String>,
    Json(req): Json<WithLease>,
) -> Result<StatusCode, ApiError> {
    let runner = runner(&p)?;
    let id = snapshot_id(&id)?;
    let store = state
        .store
        .as_deref()
        .ok_or_else(|| unavailable("workspaces store verification"))?;
    let mut conn = state.db.write().await?;
    catalog::mark_portable(&mut conn, runner, req.lease, &id, store).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// "I hold these packs", for peer fetches (§13.8).
#[utoipa::path(
    post,
    path = "/v1/snapshots/{id}/providers",
    tag = "snapshots",
    operation_id = "report_provider",
    extensions(("x-roles" = json!(["runner"]))),
    params(("id" = String, Path)),
    request_body = WithLease,
    responses((status = 204, description = "Recorded"), (status = 404, body = Problem))
)]
async fn report_provider(
    State(state): State<DwfsState>,
    Extension(p): Extension<Principal>,
    Path(id): Path<String>,
    Json(req): Json<WithLease>,
) -> Result<StatusCode, ApiError> {
    let runner = runner(&p)?;
    let id = snapshot_id(&id)?;
    let mut conn = state.db.write().await?;
    catalog::report_provider(&mut conn, runner, req.lease, &id).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn lease_lineage(
    state: &DwfsState,
    runner: &str,
    lease: Uuid,
    snapshot: &SnapshotId,
) -> Result<(), ApiError> {
    let mut conn = state.db.read().await?;
    let l = catalog::held_lease(&mut conn, runner, lease, false).await?;
    if catalog::get_snapshot(&mut conn, snapshot).await?.lineage != l.lineage {
        return Err(
            Error::Forbidden("the snapshot is in another lineage than the lease".into()).into(),
        );
    }
    Ok(())
}

/// Pin a snapshot as this runner (`runner:<endpoint>`), a retention root
/// until unpinned (§13.11).
#[utoipa::path(
    put,
    path = "/v1/snapshots/{id}/pin",
    tag = "retention",
    operation_id = "pin",
    extensions(("x-roles" = json!(["runner"]))),
    params(("id" = String, Path)),
    request_body = Pin,
    responses(
        (status = 204, description = "Pinned"),
        (status = 409, description = "No longer retained", body = Problem),
    )
)]
async fn pin(
    State(state): State<DwfsState>,
    Extension(p): Extension<Principal>,
    Path(id): Path<String>,
    Json(req): Json<Pin>,
) -> Result<StatusCode, ApiError> {
    let runner = runner(&p)?;
    let id = snapshot_id(&id)?;
    lease_lineage(&state, runner, req.lease, &id).await?;
    let mut conn = state.db.write().await?;
    catalog::pin(&mut conn, &id, &p.subject(), req.note.as_deref()).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[utoipa::path(
    delete,
    path = "/v1/snapshots/{id}/pin",
    tag = "retention",
    operation_id = "unpin",
    extensions(("x-roles" = json!(["runner"]))),
    params(("id" = String, Path)),
    responses((status = 204, description = "Unpinned"), (status = 404, body = Problem))
)]
async fn unpin(
    State(state): State<DwfsState>,
    Extension(p): Extension<Principal>,
    Path(id): Path<String>,
) -> Result<StatusCode, ApiError> {
    runner(&p)?;
    let id = snapshot_id(&id)?;
    let mut conn = state.db.write().await?;
    if catalog::unpin(&mut conn, &id, &p.subject()).await? {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(Error::NotFound("pin").into())
    }
}

/// Retain sets from Pi Durable deployments outside Anastro (§13.11). A
/// publication at or below the stored `seq` is rejected.
#[utoipa::path(
    put,
    path = "/v1/workspaces/{id}/retain-sets/{publisher}",
    tag = "retention",
    operation_id = "put_retain_set",
    extensions(("x-roles" = json!(["runner"]))),
    params(("id" = Uuid, Path, description = "The workspace"), ("publisher" = String, Path)),
    request_body = PutRetainSet,
    responses(
        (status = 204, description = "Stored"),
        (status = 403, body = Problem),
        (status = 409, description = "`seq` isn't above the stored one", body = Problem),
    )
)]
async fn put_retain_set(
    State(state): State<DwfsState>,
    Extension(p): Extension<Principal>,
    Path((workspace, publisher)): Path<(Uuid, String)>,
    Json(req): Json<PutRetainSet>,
) -> Result<StatusCode, ApiError> {
    let runner = runner(&p)?;
    if publisher.is_empty() || publisher.len() > 128 {
        return Err(bad("publisher must be 1-128 characters"));
    }
    let ids: Vec<SnapshotId> = req
        .snapshots
        .iter()
        .map(|s| snapshot_id(s))
        .collect::<Result<_, _>>()?;
    let mut conn = state.db.write().await?;
    catalog::require_grant(&mut conn, workspace, runner).await?;
    catalog::put_retain_set(&mut conn, workspace, &publisher, req.seq, &ids).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
struct UsageQuery {
    /// A workspace this runner has a grant on.
    workspace: Option<Uuid>,
}

/// Referenced, exclusive and tombstoned bytes as of the last GC pass
/// (§13.12). Org-wide usage is on the cluster API.
#[utoipa::path(
    get,
    path = "/v1/usage",
    tag = "retention",
    operation_id = "usage",
    extensions(("x-roles" = json!(["runner"]))),
    params(UsageQuery),
    responses(
        (status = 200, body = Usage),
        (status = 404, description = "Not computed yet", body = Problem),
    )
)]
async fn usage(
    State(state): State<DwfsState>,
    Extension(p): Extension<Principal>,
    Query(q): Query<UsageQuery>,
) -> Result<Json<Usage>, ApiError> {
    let runner = runner(&p)?;
    let workspace = q.workspace.ok_or_else(|| bad("give workspace"))?;
    let mut conn = state.db.read().await?;
    catalog::require_grant(&mut conn, workspace, runner).await?;
    let (org, _) = catalog::workspace_org(&mut conn, workspace).await?;
    let u = catalog::usage(&mut conn, org, Some(workspace))
        .await?
        .ok_or(Error::NotFound("usage"))?;
    Ok(Json(Usage {
        org: u.org,
        workspace: u.workspace,
        referenced_bytes: u.referenced_bytes,
        exclusive_bytes: u.exclusive_bytes,
        tombstoned_bytes: u.tombstoned_bytes,
        computed_at: u.computed_at,
    }))
}

/// Check both runners' live grants and the requesting peer's signed lease before serving ciphertext.
#[utoipa::path(post, path = "/v1/leases/authorize-peer", tag = "leases", operation_id = "authorize_peer",
    extensions(("x-roles" = json!(["runner"]))), request_body = anastro_api_types::dwfs::PeerAuthorization,
    responses((status = 204), (status = 403, body = Problem)))]
async fn authorize_peer(
    State(state): State<DwfsState>,
    Extension(p): Extension<Principal>,
    Json(req): Json<anastro_api_types::dwfs::PeerAuthorization>,
) -> Result<StatusCode, ApiError> {
    let claims = dwfs_control::token::verify(
        &state
            .signer
            .as_ref()
            .ok_or_else(|| unavailable("lease signing key"))?
            .public(),
        &req.token,
        OffsetDateTime::now_utc(),
    )
    .map_err(|_| ApiError::new(StatusCode::FORBIDDEN, "invalid lease token"))?;
    if claims.runner != req.peer || claims.org != req.org {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "peer or org does not match lease",
        ));
    }
    let mut conn = state.db.read().await?;
    let held = catalog::held_lease(&mut conn, &req.peer, claims.lease, false).await?;
    if held.org != req.org
        || held.workspace != claims.workspace
        || held.lineage != claims.lineage
        || held.epoch != claims.epoch
        || held.grant_generation != claims.grant_generation
    {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "lease no longer authorized",
        ));
    }
    catalog::require_grant(&mut conn, held.workspace, &req.peer).await?;
    if let Some(branch) = held.branch {
        let epoch: i64 = sqlx::query_scalar("select epoch from dwfs.branches where id=$1")
            .bind(branch)
            .fetch_one(&mut *conn)
            .await?;
        if epoch != held.epoch {
            return Err(ApiError::new(StatusCode::FORBIDDEN, "writer is fenced"));
        }
    }
    let owns: bool=sqlx::query_scalar("select exists(select from dwfs.grants g join dwfs.workspaces w on w.id=g.workspace_id where w.org_id=$1 and g.runner=$2 and g.revoked_at is null and (g.expires_at is null or g.expires_at>now()))").bind(req.org).bind(runner(&p)?).fetch_one(&mut *conn).await?;
    if !owns {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "serving runner has no grant in this org",
        ));
    }
    Ok(StatusCode::NO_CONTENT)
}

#[utoipa::path(post, path="/v1/leases/transfer", tag="leases", operation_id="transfer_lease", extensions(("x-roles"=json!(["runner"]))),request_body=anastro_api_types::dwfs::TransferLease,responses((status=200,body=Lease),(status=403,body=Problem)))]
async fn transfer_lease(
    State(state): State<DwfsState>,
    Extension(p): Extension<Principal>,
    Json(req): Json<anastro_api_types::dwfs::TransferLease>,
) -> Result<Json<Lease>, ApiError> {
    let claims = dwfs_control::token::verify(
        &state
            .signer
            .as_ref()
            .ok_or_else(|| unavailable("signer"))?
            .public(),
        &req.source_token,
        OffsetDateTime::now_utc(),
    )
    .map_err(bad)?;
    if claims.runner != req.source_peer {
        return Err(bad("source token belongs to another peer"));
    }
    let mut conn = state.db.write().await?;
    let source = catalog::held_lease(&mut conn, &claims.runner, claims.lease, true).await?;
    let snapshot = snapshot_id(&req.snapshot)?;
    let l =
        catalog::acquire_transfer_reader(&mut conn, runner(&p)?, &source, &snapshot, state.timing)
            .await?;
    let (lmk, _) = catalog::wrapped_keys(&mut conn, l.lineage).await?;
    drop(conn);
    Ok(Json(
        lease_response(
            &state,
            l,
            vec![claims.runner],
            (lmk.map(|k| data_encoding::BASE64.encode(&k)), None),
        )
        .await?,
    ))
}

/// The scheduler's target, only for the current writer of this branch.
#[utoipa::path(get,path="/v1/leases/{id}/handoff-target",tag="leases",operation_id="handoff_target",extensions(("x-roles"=json!(["runner"]))),params(("id"=Uuid,Path)),responses((status=200,body=Option<String>)))]
async fn handoff_target(
    State(state): State<DwfsState>,
    Extension(p): Extension<Principal>,
    Path(id): Path<Uuid>,
) -> Result<Json<Option<String>>, ApiError> {
    let mut conn = state.db.read().await?;
    let lease = catalog::held_lease(&mut conn, runner(&p)?, id, true).await?;
    let target:Option<(String,serde_json::Value)>=sqlx::query_as("select h.endpoint_id,h.inventory from machines.machines m join machines.hosts h on h.id=m.move_to where m.branch_id=$1 and m.workspace_id=$2 and h.state='ready'").bind(lease.branch).bind(lease.workspace).fetch_optional(&mut *conn).await?;
    Ok(Json(target.map(|(endpoint, inventory)| {
        format!(
            "{}@{}",
            endpoint,
            inventory["addrs"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|a| a
                    .as_str()
                    .filter(|s| s.parse::<std::net::SocketAddr>().is_ok()))
                .collect::<Vec<_>>()
                .join(",")
        )
    })))
}

#[utoipa::path(post,path="/v1/peers",tag="leases",operation_id="peer_routes",extensions(("x-roles"=json!(["runner"]))),request_body=anastro_api_types::dwfs::PeerRoutes,responses((status=200,body=[anastro_api_types::dwfs::PeerRoute])))]
async fn peer_routes(
    State(state): State<DwfsState>,
    Extension(p): Extension<Principal>,
    Json(req): Json<anastro_api_types::dwfs::PeerRoutes>,
) -> Result<Json<Vec<anastro_api_types::dwfs::PeerRoute>>, ApiError> {
    if req.providers.len() > 16 {
        return Err(bad("at most 16 provider hints"));
    }
    let mut conn = state.db.read().await?;
    let l = catalog::held_lease(&mut conn, runner(&p)?, req.lease, false).await?;
    let own: Option<serde_json::Value> =
        sqlx::query_scalar("select inventory from machines.hosts where endpoint_id=$1")
            .bind(runner(&p)?)
            .fetch_optional(&mut *conn)
            .await?;
    let addrs = |inventory: &serde_json::Value| -> Vec<std::net::SocketAddr> {
        inventory["addrs"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|s| s.as_str()?.parse().ok())
            .collect()
    };
    let local = own.as_ref().map(addrs).unwrap_or_default();
    let rows:Vec<(String,serde_json::Value)>=sqlx::query_as("select h.endpoint_id,h.inventory from machines.hosts h where h.endpoint_id=any($1) and h.state='ready' and exists(select from dwfs.grants g join dwfs.workspaces w on w.id=g.workspace_id where w.org_id=$2 and g.runner=h.endpoint_id and g.revoked_at is null and (g.expires_at is null or g.expires_at>now()))").bind(&req.providers).bind(l.org).fetch_all(&mut *conn).await?;
    Ok(Json(
        rows.into_iter()
            .map(|(endpoint, inventory)| {
                let addresses = addrs(&inventory);
                let lan = addresses
                    .iter()
                    .any(|b| local.iter().any(|a| same_lan(a.ip(), b.ip())));
                let ticket = format!(
                    "{}@{}",
                    endpoint,
                    addresses
                        .iter()
                        .map(ToString::to_string)
                        .collect::<Vec<_>>()
                        .join(",")
                );
                anastro_api_types::dwfs::PeerRoute {
                    endpoint,
                    ticket,
                    lan,
                }
            })
            .collect(),
    ))
}
fn same_lan(a: std::net::IpAddr, b: std::net::IpAddr) -> bool {
    match (a, b) {
        (std::net::IpAddr::V4(a), std::net::IpAddr::V4(b)) => {
            a.is_private() && b.is_private() && a.octets()[..3] == b.octets()[..3]
        }
        (std::net::IpAddr::V6(a), std::net::IpAddr::V6(b)) => {
            a.is_unique_local() && b.is_unique_local() && a.octets()[..8] == b.octets()[..8]
        }
        _ => false,
    }
}
