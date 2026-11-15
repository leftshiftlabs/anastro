//! Cluster API (`anastro/api/1`, `api/openapi/cluster.json`).

mod access;
pub mod activity;
mod auth;
mod browse;
mod browser;
mod enrollments;
mod exec;
mod fs;
mod hardware;
mod hosts;
pub mod inference;
pub mod integrations;
pub mod limit_recovery;
mod machines;
mod nodes;
mod notes_doc;
pub mod notes_live;
mod oidc;
mod operations;
mod orgs;
mod passkeys;
mod save;
mod secret_store;
mod sessions;
mod subagents;
mod system;
mod terminal;
pub mod threads;
mod tokens;

use anastro_db::Db;
use axum::http::StatusCode;
use utoipa::OpenApi;
use utoipa_axum::router::OpenApiRouter;

use crate::{ApiError, AppState};

#[derive(OpenApi)]
#[openapi(
    info(title = "Anastro cluster API", description = "Cluster API served by apid over iroh and HTTPS."),
    tags(
        (name = "system", description = "Health and version"),
        (name = "auth", description = "Who you are, and your devices"),
        (name = "cluster", description = "Control-plane nodes"),
        (name = "orgs", description = "Orgs, their members and audit log"),
        (name = "projects", description = "Projects and their members"),
        (name = "service-accounts", description = "Service accounts and their tokens"),
        (name = "inference", description = "Inference accounts and the model gateway (§17)"),
        (name = "fs", description = "Workspace filesystem GC and restores (§13)"),
        (name = "machines", description = "Machines: sandboxes with their own workspace (§14)"),
        (name = "hosts", description = "Worker hosts machines run on"),
        (name = "threads", description = "Threads: conversations run by the agents sidecar (§14)"),
        (name = "integrations", description = "The GitHub App, repositories and git settings (§19.1, §19.2)"),
        (name = "secrets", description = "Secrets from 1Password: connections, bindings, approvals, saves (§19.4–§19.7)"),
        (name = "cluster-secrets", description = "The cluster's own secret store, served by secretd (§8.2, §8.3)"),
        (name = "mcp", description = "Remote MCP servers, users' connections to them, and threads' MCP tools (§19.9)"),
    ),
    components(schemas(anastro_api_types::Problem))
)]
struct ClusterDoc;

pub fn router() -> OpenApiRouter<AppState> {
    OpenApiRouter::with_openapi(ClusterDoc::openapi())
        .merge(system::router())
        .merge(auth::router())
        .merge(access::router())
        .merge(sessions::router())
        .merge(passkeys::router())
        .merge(oidc::router())
        .merge(enrollments::router())
        .merge(tokens::router())
        .merge(crate::mcp_server::oauth_router())
        .merge(nodes::router())
        .merge(hardware::router())
        .merge(operations::router())
        .merge(orgs::router())
        .merge(inference::router())
        .merge(fs::router())
        .merge(machines::router())
        .merge(threads::router())
        .merge(subagents::router())
        .merge(notes_live::router())
        .merge(integrations::router())
        .merge(secret_store::router())
}

pub(crate) fn db(state: &AppState) -> Result<&Db, ApiError> {
    state
        .db
        .as_ref()
        .ok_or_else(|| ApiError::new(StatusCode::SERVICE_UNAVAILABLE, "no database configured"))
}
