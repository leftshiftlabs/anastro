//! Git credentials and secrets for machines on `anastro/agent/1` (§19.3,
//! §19.6, §19.7). Only the host agent of the host a machine is placed on may
//! ask for it: the iroh peer must be that host's endpoint.

use anastro_agent_proto::secrets::{
    GitCredential, GitCredentialRequest, MachineSecrets, SaveSecret, SecretSaved, SecretsRequest,
};
use anastro_db::integrations::{self as store, MachineContext};
use anastro_iroh_transport::Peer;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::routing::{get, post};
use axum::{Extension, Json, Router};
use uuid::Uuid;

use super::{github, integrations, secrets};
use crate::{ApiError, AppState};

pub fn router() -> Router<AppState> {
    Router::new()
        .route(
            "/v1/agent/machines/{id}/git-credential",
            post(git_credential),
        )
        .route(
            "/v1/agent/machines/{id}/git-commit",
            post(super::git::commit).layer(axum::extract::DefaultBodyLimit::max(8 << 20)),
        )
        .route(
            "/v1/agent/machines/{id}/git/{owner}/{repo}/{*operation}",
            get(super::git::proxy)
                .post(super::git::proxy)
                .layer(axum::extract::DefaultBodyLimit::max(64 << 20)),
        )
        .route(
            "/v1/agent/machines/{id}/github/{*path}",
            axum::routing::any(super::gh::proxy)
                .layer(axum::extract::DefaultBodyLimit::max(8 << 20)),
        )
        .route("/v1/agent/machines/{id}/secrets", post(machine_secrets))
        .route("/v1/agent/machines/{id}/secrets/save", post(save_secret))
}

/// The machine, if the caller is the host agent it runs on.
pub(crate) async fn placed(
    state: &AppState,
    peer: Option<Extension<Peer>>,
    id: Uuid,
) -> Result<MachineContext, ApiError> {
    let peer = peer
        .map(|Extension(Peer(p))| p.to_string())
        .ok_or_else(|| ApiError::new(StatusCode::UNAUTHORIZED, "host agents connect over iroh"))?;
    let db = crate::cluster::db(state)?;
    let m = store::machine_context(db, id)
        .await?
        .filter(|m| m.host_endpoint.as_deref() == Some(peer.as_str()))
        .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "no such machine on this host"))?;
    if matches!(m.state.as_str(), "destroying" | "destroyed") {
        return Err(ApiError::new(
            StatusCode::GONE,
            "the machine is being destroyed",
        ));
    }
    Ok(m)
}

async fn git_credential(
    State(state): State<AppState>,
    peer: Option<Extension<Peer>>,
    Path(id): Path<Uuid>,
    Json(req): Json<GitCredentialRequest>,
) -> Result<Json<GitCredential>, ApiError> {
    let m = placed(&state, peer, id).await?;
    let (i, db) = integrations(&state)?;
    if req.protocol != "https" {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "only https remotes get credentials",
        ));
    }
    match github::mint(
        i,
        db,
        &m,
        &req.host,
        req.path.as_deref(),
        github::Holder::Guest,
    )
    .await
    {
        Ok(c) => Ok(Json(c)),
        Err(e) => {
            tracing::info!(machine = %m.id, host = req.host, path = ?req.path, error = %e, "refused a git credential");
            Err(e)
        }
    }
}

async fn machine_secrets(
    State(state): State<AppState>,
    peer: Option<Extension<Peer>>,
    Path(id): Path<Uuid>,
    Json(req): Json<SecretsRequest>,
) -> Result<Json<MachineSecrets>, ApiError> {
    let m = placed(&state, peer, id).await?;
    let (i, db) = integrations(&state)?;
    let env = github::git_env(i, db, &m).await?;
    if i.opd.is_none() {
        return Ok(Json(MachineSecrets {
            version: String::new(),
            unchanged: false,
            env,
            secrets: Vec::new(),
            withheld: Vec::new(),
            recheck_secs: 300,
        }));
    }
    Ok(Json(secrets::machine_secrets(i, db, &m, &req, env).await?))
}

async fn save_secret(
    State(state): State<AppState>,
    peer: Option<Extension<Peer>>,
    Path(id): Path<Uuid>,
    Json(req): Json<SaveSecret>,
) -> Result<Json<SecretSaved>, ApiError> {
    let m = placed(&state, peer, id).await?;
    let (i, db) = integrations(&state)?;
    Ok(Json(secrets::save(i, db, &m, req).await?))
}
