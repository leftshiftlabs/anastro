//! Git credentials and secrets for machines on `anastro/agent/1` (§19.3,
//! §19.6, §19.7), for host agents (the `agent` role). Only the host agent of
//! the host a machine is placed on may ask for it: the iroh peer must be
//! that host's endpoint.

use anastro_agent_proto::secrets::{
    GitCredential, GitCredentialRequest, MachineSecrets, SaveSecret, SecretSaved, SecretsRequest,
};
use anastro_api_types::Problem;
use anastro_db::integrations::{self as store, MachineContext};
use anastro_iroh_transport::Peer;
use axum::extract::{DefaultBodyLimit, Path, Request, State};
use axum::handler::Handler;
use axum::http::StatusCode;
use axum::response::Response;
use axum::{Extension, Json};
use utoipa_axum::{router::OpenApiRouter, routes};
use uuid::Uuid;

use super::{github, integrations, secrets};
use crate::{ApiError, AppState};

pub fn router() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(git_credential))
        .routes(routes!(machine_secrets))
        .routes(routes!(save_secret))
        .merge(
            OpenApiRouter::new()
                .routes(routes!(git_commit))
                .layer(DefaultBodyLimit::max(8 << 20)),
        )
        .merge(
            OpenApiRouter::new()
                .routes(routes!(git_refs, git_push))
                .layer(DefaultBodyLimit::max(64 << 20)),
        )
        .merge(
            OpenApiRouter::new()
                .routes(routes!(
                    github_get,
                    github_post,
                    github_patch,
                    github_put,
                    github_delete
                ))
                .layer(DefaultBodyLimit::max(8 << 20)),
        )
}

crate::agent::agent_operation!(
    git_refs,
    get,
    "/v1/agent/machines/{id}/git/{owner}/{repo}/{*operation}",
    "agent_git_refs",
    super::git::proxy
);
crate::agent::agent_operation!(
    git_push,
    post,
    "/v1/agent/machines/{id}/git/{owner}/{repo}/{*operation}",
    "agent_git_push",
    super::git::proxy
);
crate::agent::agent_operation!(
    github_get,
    get,
    "/v1/agent/machines/{id}/github/{*path}",
    "agent_github_get",
    super::gh::proxy
);
crate::agent::agent_operation!(
    github_post,
    post,
    "/v1/agent/machines/{id}/github/{*path}",
    "agent_github_post",
    super::gh::proxy
);
crate::agent::agent_operation!(
    github_patch,
    patch,
    "/v1/agent/machines/{id}/github/{*path}",
    "agent_github_patch",
    super::gh::proxy
);
crate::agent::agent_operation!(
    github_put,
    put,
    "/v1/agent/machines/{id}/github/{*path}",
    "agent_github_put",
    super::gh::proxy
);
crate::agent::agent_operation!(
    github_delete,
    delete,
    "/v1/agent/machines/{id}/github/{*path}",
    "agent_github_delete",
    super::gh::proxy
);

/// A signed commit of the machine's changes (§19.3).
#[utoipa::path(
    post,
    path = "/v1/agent/machines/{id}/git-commit",
    tag = "agent",
    operation_id = "agent_git_commit",
    extensions(("x-roles" = json!(["agent"]))),
    responses((status = 200, description = "Committed"), (status = 404, body = Problem))
)]
async fn git_commit(State(state): State<AppState>, req: Request) -> Response {
    Handler::call(super::git::commit, req, state).await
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

/// A git credential for one of the machine's project's repositories.
#[utoipa::path(
    post,
    path = "/v1/agent/machines/{id}/git-credential",
    tag = "agent",
    operation_id = "agent_git_credential",
    request_body(content_type = "application/json", description = "agent-proto's `secrets::GitCredentialRequest`"),
    extensions(("x-roles" = json!(["agent"]))),
    responses((status = 200, description = "The credential"), (status = 404, body = Problem))
)]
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

/// The machine's secrets, for its workspace's declarations (§19.6).
#[utoipa::path(
    post,
    path = "/v1/agent/machines/{id}/secrets",
    tag = "agent",
    operation_id = "agent_machine_secrets",
    request_body(content_type = "application/json", description = "agent-proto's `secrets::SecretsRequest`"),
    extensions(("x-roles" = json!(["agent"]))),
    responses((status = 200, description = "The secrets"), (status = 404, body = Problem))
)]
async fn machine_secrets(
    State(state): State<AppState>,
    Extension(principal): Extension<crate::auth::Principal>,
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
    let out = secrets::machine_secrets(i, db, &m, &req, env).await?;
    // The host asks every few seconds; a delivery of values is the event,
    // with their names, never the values (§18.7). While an approval is
    // pending every answer is a new `incomplete:` version with the same
    // values, so only the first of those is one.
    let repeat = |v: &str| v.starts_with("incomplete:");
    if !out.unchanged
        && !out.secrets.is_empty()
        && !(req.have.as_deref().is_some_and(repeat) && repeat(&out.version))
    {
        let mut conn = db.write().await?;
        anastro_db::emit_event(
            &mut *conn,
            "machine.secrets_delivered",
            &format!("machine:{id}"),
            serde_json::json!({
                "org": m.org_id,
                "project": m.project_id,
                "machine": id,
                "thread": m.thread_id,
                "acting_as": m.acting_as,
                "version": out.version,
                "secrets": out.secrets.iter().map(|s| &s.name).collect::<Vec<_>>(),
                "by": principal.subject(),
            }),
        )
        .await?;
    }
    Ok(Json(out))
}

/// A secret the machine asks to save, for a person to approve (§19.7).
#[utoipa::path(
    post,
    path = "/v1/agent/machines/{id}/secrets/save",
    tag = "agent",
    operation_id = "agent_save_secret",
    request_body(content_type = "application/json", description = "agent-proto's `secrets::SaveSecret`"),
    extensions(("x-roles" = json!(["agent"]))),
    responses((status = 200, description = "Saved or held"), (status = 404, body = Problem))
)]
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
