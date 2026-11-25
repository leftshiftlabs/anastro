//! Linear (docs/board-automation.md §10.2): an org admin connects a Linear
//! workspace through a Linear OAuth app made for it, with client credentials
//! on, so the app acts as itself. A project lists the teams it uses; board
//! sources read them, cards comment on and move their issues as the app,
//! and Linear's webhooks (`/hooks/linear`) make sources sync at once.

use anastro_api_types::Problem;
use anastro_api_types::linear::{
    AddLinearTeam, ConnectLinear, LinearState, LinearTeam, LinearWebhook, LinearWebhookSecret,
    LinearWorkspace,
};
use anastro_db::linear::{self as store, ProjectTeam, Workspace};
use anastro_integrations::linear::{Issue, LinearError};
use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::{Extension, Json};
use serde::{Deserialize, Serialize};
use time::OffsetDateTime;
use utoipa_axum::{router::OpenApiRouter, routes};
use uuid::Uuid;

use super::integrations;
use crate::auth::{Principal, Resource};
use crate::{ApiError, AppState};

pub fn router() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(list_linear_workspaces, connect_linear))
        .routes(routes!(disconnect_linear))
        .routes(routes!(set_linear_webhook_secret))
        .routes(routes!(list_linear_workspace_teams))
        .routes(routes!(list_project_linear_teams, add_project_linear_team))
        .routes(routes!(remove_project_linear_team))
        .routes(routes!(list_linear_team_states))
}

/// What's sealed of a workspace.
#[derive(Serialize, Deserialize)]
struct Secrets {
    client_secret: String,
    access_token: String,
    #[serde(default)]
    webhook_secret: Option<String>,
}

fn context(id: Uuid) -> String {
    format!("linear_workspace:{id}")
}

/// A token this close to expiring is renewed first.
const RENEW: time::Duration = time::Duration::days(1);
/// How far a webhook's `webhookTimestamp` may be from now.
const WEBHOOK_SKEW: i64 = 60_000;

fn bad(detail: impl Into<String>) -> ApiError {
    ApiError::new(StatusCode::BAD_REQUEST, detail)
}

fn not_found(what: &str) -> ApiError {
    ApiError::new(StatusCode::NOT_FOUND, format!("no such {what}"))
}

pub(crate) fn linear_error(e: LinearError) -> ApiError {
    let status = match &e {
        LinearError::Unauthorized(_) => StatusCode::BAD_GATEWAY,
        LinearError::Api(m) if m.to_ascii_lowercase().contains("not found") => {
            StatusCode::NOT_FOUND
        }
        _ => StatusCode::BAD_GATEWAY,
    };
    ApiError::new(status, e.to_string())
}

fn webhook_url(state: &AppState) -> Option<String> {
    state
        .integrations
        .as_ref()
        .and_then(|i| i.public_url())
        .map(|u| format!("{u}/hooks/linear"))
}

async fn body(state: &AppState, w: &Workspace) -> Result<LinearWorkspace, ApiError> {
    let (_, db) = integrations(state)?;
    let connected_by = match w.connected_by {
        Some(u) => anastro_db::boards::user_name(db, u).await?,
        None => None,
    };
    Ok(LinearWorkspace {
        id: w.id,
        name: w.name.clone(),
        url_key: w.url_key.clone(),
        client_id: w.client_id.clone(),
        webhook: match w.webhook.as_str() {
            "registered" => LinearWebhook::Registered,
            "manual" => LinearWebhook::Manual,
            _ => LinearWebhook::None,
        },
        webhook_url: webhook_url(state),
        connected_by,
        connected_at: w.connected_at,
    })
}

fn secrets(state: &AppState, w: &Workspace) -> Result<Secrets, ApiError> {
    let (i, _) = integrations(state)?;
    i.open(w.org_id, &context(w.id), &w.wrapped_dek, &w.ciphertext)
}

fn seal(
    state: &AppState,
    org: Uuid,
    id: Uuid,
    s: &Secrets,
) -> Result<(Vec<u8>, Vec<u8>), ApiError> {
    let (i, _) = integrations(state)?;
    let row = i.seal(org, &context(id), s);
    Ok((row.wrapped_dek, row.ciphertext))
}

/// The workspace's app token, renewed by the client credentials grant when it's near expiry.
pub(crate) async fn token(state: &AppState, w: &Workspace) -> Result<String, ApiError> {
    let (i, db) = integrations(state)?;
    let mut s = secrets(state, w)?;
    let fresh = w
        .token_expires_at
        .is_none_or(|at| at - RENEW > OffsetDateTime::now_utc());
    if fresh {
        return Ok(s.access_token);
    }
    let t = i
        .linear
        .app_token(&w.client_id, &s.client_secret, false)
        .await
        .map_err(linear_error)?;
    s.access_token = t.access_token.clone();
    store::set_secrets(db, w.id, &seal(state, w.org_id, w.id, &s)?, t.expires_at).await?;
    Ok(t.access_token)
}

/// The project's team (by ID or key) and its workspace's token.
pub(crate) async fn team_token(
    state: &AppState,
    project: Uuid,
    team: &str,
) -> Result<(ProjectTeam, String), ApiError> {
    let (_, db) = integrations(state)?;
    let t = store::project_team(db, project, team)
        .await?
        .ok_or_else(|| {
            not_found("Linear team in the project (`anastroctl project linear-team add`)")
        })?;
    let w = store::workspace(db, t.workspace_id)
        .await?
        .ok_or_else(|| not_found("Linear workspace"))?;
    let token = token(state, &w).await?;
    Ok((t, token))
}

fn api(state: &AppState) -> Result<&anastro_integrations::linear::Linear, ApiError> {
    let (i, _) = integrations(state)?;
    Ok(&i.linear)
}

/// A team's issues updated since `since`.
pub(crate) async fn issues(
    state: &AppState,
    project: Uuid,
    team: &str,
    since: Option<OffsetDateTime>,
) -> Result<Vec<Issue>, ApiError> {
    let (t, token) = team_token(state, project, team).await?;
    api(state)?
        .issues(&token, &t.team_id, since)
        .await
        .map_err(linear_error)
}

/// A project team's workflow states, in order.
pub(crate) async fn states(
    state: &AppState,
    project: Uuid,
    team: &str,
) -> Result<Vec<anastro_integrations::linear::State>, ApiError> {
    let (t, token) = team_token(state, project, team).await?;
    api(state)?
        .states(&token, &t.team_id)
        .await
        .map_err(linear_error)
}

/// An issue by its identifier (`ENG-42`), of one of the project's teams.
pub(crate) async fn issue(
    state: &AppState,
    project: Uuid,
    identifier: &str,
) -> Result<Option<Issue>, ApiError> {
    let key = identifier.split_once('-').map_or(identifier, |(k, _)| k);
    let (t, token) = team_token(state, project, key).await?;
    let i = api(state)?
        .issue(&token, identifier)
        .await
        .map_err(linear_error)?;
    Ok(i.filter(|i| i.team.id == t.team_id))
}

/// Open issues of the project's teams whose title has `q`.
pub(crate) async fn search(
    state: &AppState,
    project: Uuid,
    q: &str,
) -> Result<Vec<Issue>, ApiError> {
    let (_, db) = integrations(state)?;
    let teams = store::project_teams(db, project).await?;
    let mut by_workspace: std::collections::BTreeMap<Uuid, Vec<String>> = Default::default();
    for t in teams {
        by_workspace
            .entry(t.workspace_id)
            .or_default()
            .push(t.team_id);
    }
    let mut out = Vec::new();
    for (w, teams) in by_workspace {
        let Some(w) = store::workspace(db, w).await? else {
            continue;
        };
        let token = token(state, &w).await?;
        out.extend(
            api(state)?
                .search(&token, &teams, q)
                .await
                .map_err(linear_error)?,
        );
    }
    Ok(out)
}

/// Comment on an issue of the team with this key, as the app.
pub(crate) async fn comment(
    state: &AppState,
    project: Uuid,
    team: &str,
    issue: &str,
    text: &str,
) -> Result<String, ApiError> {
    let (_, token) = team_token(state, project, team).await?;
    api(state)?
        .comment(&token, issue, text)
        .await
        .map_err(linear_error)
}

/// Move an issue of the team with this key to a state, as the app.
pub(crate) async fn set_state(
    state: &AppState,
    project: Uuid,
    team: &str,
    issue: &str,
    to: &str,
) -> Result<Issue, ApiError> {
    let (_, token) = team_token(state, project, team).await?;
    api(state)?
        .set_state(&token, issue, to)
        .await
        .map_err(linear_error)
}

/// The org's connected Linear workspaces.
#[utoipa::path(
    get,
    path = "/v1/orgs/{org}/linear",
    tag = "integrations",
    operation_id = "list_linear_workspaces",
    extensions(
        ("x-roles" = json!(["org:viewer"])),
        ("x-resource" = json!({ "kind": "org", "path": "org" })),
    ),
    params(("org" = String, Path, description = "Org ID or name")),
    responses((status = 200, body = Vec<LinearWorkspace>))
)]
async fn list_linear_workspaces(
    State(state): State<AppState>,
    Extension(org): Extension<Resource>,
) -> Result<Json<Vec<LinearWorkspace>>, ApiError> {
    let (_, db) = integrations(&state)?;
    let mut out = Vec::new();
    for w in store::workspaces(db, org.id).await? {
        out.push(body(&state, &w).await?);
    }
    Ok(Json(out))
}

/// Connect a Linear workspace through its Linear app (client credentials):
/// the app registers its webhook when it has `admin` and the tunnel is on.
/// Connecting it again takes new credentials. Recorded.
#[utoipa::path(
    post,
    path = "/v1/orgs/{org}/linear",
    tag = "integrations",
    operation_id = "connect_linear",
    extensions(
        ("x-roles" = json!(["org:admin"])),
        ("x-resource" = json!({ "kind": "org", "path": "org" })),
    ),
    params(("org" = String, Path, description = "Org ID or name")),
    request_body = ConnectLinear,
    responses((status = 201, body = LinearWorkspace), (status = 400, body = Problem), (status = 502, body = Problem))
)]
async fn connect_linear(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Extension(org): Extension<Resource>,
    Json(req): Json<ConnectLinear>,
) -> Result<(StatusCode, Json<LinearWorkspace>), ApiError> {
    let (i, db) = integrations(&state)?;
    let user = super::super::threads::person(&principal)?;
    let (client_id, client_secret) = (req.client_id.trim(), req.client_secret.trim());
    if client_id.is_empty() || client_secret.is_empty() {
        return Err(bad("the app's client ID and secret are both needed"));
    }
    let t = i
        .linear
        .app_token(client_id, client_secret, true)
        .await
        .map_err(|e| match e {
            LinearError::Unauthorized(why) => bad(format!(
                "Linear refused the app's credentials ({why}): check the client ID and secret, and that the app has client credentials turned on"
            )),
            e => linear_error(e),
        })?;
    let o = i
        .linear
        .organization(&t.access_token)
        .await
        .map_err(linear_error)?;
    let id = Uuid::now_v7();
    let mut s = Secrets {
        client_secret: client_secret.to_owned(),
        access_token: t.access_token.clone(),
        webhook_secret: None,
    };
    let w = store::connect(
        db,
        store::NewWorkspace {
            id,
            org: org.id,
            linear_id: &o.id,
            name: &o.name,
            url_key: &o.url_key,
            client_id,
            sealed: seal(&state, org.id, id, &s)?,
            token_expires_at: t.expires_at,
            by: user,
        },
    )
    .await?;
    // A row connected before keeps its ID: seal for it.
    if w.id != id {
        store::set_secrets(db, w.id, &seal(&state, w.org_id, w.id, &s)?, t.expires_at).await?;
    }
    if let Some(url) = webhook_url(&state)
        && w.webhook != "manual"
        && t.scopes.iter().any(|x| x == "admin")
    {
        match i.linear.create_webhook(&t.access_token, &url).await {
            Ok(h) => {
                s.webhook_secret = h.secret;
                store::set_secrets(db, w.id, &seal(&state, w.org_id, w.id, &s)?, t.expires_at)
                    .await?;
                store::set_webhook(db, w.id, "registered", Some(&h.id)).await?;
            }
            Err(e) => tracing::info!(workspace = %w.id, error = %e, "registering a Linear webhook"),
        }
    }
    let w = store::workspace(db, w.id)
        .await?
        .ok_or_else(|| not_found("Linear workspace"))?;
    Ok((StatusCode::CREATED, Json(body(&state, &w).await?)))
}

/// Disconnect a workspace: its webhook goes, and projects' teams of it.
/// Cards and sources stay, and stop syncing. Recorded.
#[utoipa::path(
    delete,
    path = "/v1/orgs/{org}/linear/{workspace}",
    tag = "integrations",
    operation_id = "disconnect_linear",
    extensions(
        ("x-roles" = json!(["org:admin"])),
        ("x-resource" = json!({ "kind": "org", "path": "org" })),
    ),
    params(("org" = String, Path, description = "Org ID or name"), ("workspace" = Uuid, Path)),
    responses((status = 204), (status = 404, body = Problem))
)]
async fn disconnect_linear(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Extension(org): Extension<Resource>,
    Path((_org, workspace)): Path<(String, Uuid)>,
) -> Result<StatusCode, ApiError> {
    let (i, db) = integrations(&state)?;
    let user = super::super::threads::person(&principal)?;
    let w = store::workspace(db, workspace)
        .await?
        .filter(|w| w.org_id == org.id)
        .ok_or_else(|| not_found("Linear workspace"))?;
    if let (Some(hook), Ok(token)) = (&w.webhook_id, token(&state, &w).await)
        && let Err(e) = i.linear.delete_webhook(&token, hook).await
    {
        tracing::info!(workspace = %w.id, error = %e, "removing a Linear webhook");
    }
    store::disconnect(db, org.id, w.id, user).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// A webhook added in Linear by hand (the app lacked `admin`): its signing secret.
#[utoipa::path(
    put,
    path = "/v1/orgs/{org}/linear/{workspace}/webhook",
    tag = "integrations",
    operation_id = "set_linear_webhook_secret",
    extensions(
        ("x-roles" = json!(["org:admin"])),
        ("x-resource" = json!({ "kind": "org", "path": "org" })),
    ),
    params(("org" = String, Path, description = "Org ID or name"), ("workspace" = Uuid, Path)),
    request_body = LinearWebhookSecret,
    responses((status = 200, body = LinearWorkspace), (status = 404, body = Problem))
)]
async fn set_linear_webhook_secret(
    State(state): State<AppState>,
    Extension(org): Extension<Resource>,
    Path((_org, workspace)): Path<(String, Uuid)>,
    Json(req): Json<LinearWebhookSecret>,
) -> Result<Json<LinearWorkspace>, ApiError> {
    let (_, db) = integrations(&state)?;
    let w = store::workspace(db, workspace)
        .await?
        .filter(|w| w.org_id == org.id)
        .ok_or_else(|| not_found("Linear workspace"))?;
    let secret = req.secret.trim();
    let mut s = secrets(&state, &w)?;
    s.webhook_secret = (!secret.is_empty()).then(|| secret.to_owned());
    store::set_secrets(
        db,
        w.id,
        &seal(&state, w.org_id, w.id, &s)?,
        w.token_expires_at,
    )
    .await?;
    store::set_webhook(
        db,
        w.id,
        if secret.is_empty() { "none" } else { "manual" },
        None,
    )
    .await?;
    let w = store::workspace(db, w.id)
        .await?
        .ok_or_else(|| not_found("Linear workspace"))?;
    Ok(Json(body(&state, &w).await?))
}

/// A workspace's teams, as Linear has them now, for projects to add.
#[utoipa::path(
    get,
    path = "/v1/orgs/{org}/linear/{workspace}/teams",
    tag = "integrations",
    operation_id = "list_linear_workspace_teams",
    extensions(
        ("x-roles" = json!(["org:member"])),
        ("x-resource" = json!({ "kind": "org", "path": "org" })),
    ),
    params(("org" = String, Path, description = "Org ID or name"), ("workspace" = Uuid, Path)),
    responses((status = 200, body = Vec<LinearTeam>), (status = 404, body = Problem), (status = 502, body = Problem))
)]
async fn list_linear_workspace_teams(
    State(state): State<AppState>,
    Extension(org): Extension<Resource>,
    Path((_org, workspace)): Path<(String, Uuid)>,
) -> Result<Json<Vec<LinearTeam>>, ApiError> {
    let (i, db) = integrations(&state)?;
    let w = store::workspace(db, workspace)
        .await?
        .filter(|w| w.org_id == org.id)
        .ok_or_else(|| not_found("Linear workspace"))?;
    let token = token(&state, &w).await?;
    let teams = i.linear.teams(&token).await.map_err(linear_error)?;
    Ok(Json(
        teams
            .into_iter()
            .map(|t| LinearTeam {
                id: t.id,
                key: t.key,
                name: t.name,
                workspace: w.id,
            })
            .collect(),
    ))
}

fn team_body(t: ProjectTeam) -> LinearTeam {
    LinearTeam {
        id: t.team_id,
        key: t.key,
        name: t.name,
        workspace: t.workspace_id,
    }
}

/// The Linear teams the project uses: its sources and Add from an issue offer only these.
#[utoipa::path(
    get,
    path = "/v1/projects/{project}/linear-teams",
    tag = "integrations",
    operation_id = "list_project_linear_teams",
    extensions(
        ("x-roles" = json!(["project:viewer"])),
        ("x-resource" = json!({ "kind": "project", "path": "project" })),
    ),
    params(("project" = Uuid, Path)),
    responses((status = 200, body = Vec<LinearTeam>))
)]
async fn list_project_linear_teams(
    State(state): State<AppState>,
    Extension(project): Extension<Resource>,
) -> Result<Json<Vec<LinearTeam>>, ApiError> {
    let (_, db) = integrations(&state)?;
    Ok(Json(
        store::project_teams(db, project.id)
            .await?
            .into_iter()
            .map(team_body)
            .collect(),
    ))
}

/// Add one of a connected workspace's teams to the project.
#[utoipa::path(
    post,
    path = "/v1/projects/{project}/linear-teams",
    tag = "integrations",
    operation_id = "add_project_linear_team",
    extensions(
        ("x-roles" = json!(["project:owner"])),
        ("x-resource" = json!({ "kind": "project", "path": "project" })),
    ),
    params(("project" = Uuid, Path)),
    request_body = AddLinearTeam,
    responses((status = 201, body = LinearTeam), (status = 404, body = Problem), (status = 409, body = Problem))
)]
async fn add_project_linear_team(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Extension(project): Extension<Resource>,
    Json(req): Json<AddLinearTeam>,
) -> Result<(StatusCode, Json<LinearTeam>), ApiError> {
    let (i, db) = integrations(&state)?;
    let user = super::super::threads::person(&principal)?;
    let w = store::workspace(db, req.workspace)
        .await?
        .filter(|w| w.org_id == project.org)
        .ok_or_else(|| not_found("Linear workspace in the project's org"))?;
    let token = token(&state, &w).await?;
    let key = req.team.trim();
    let t = i
        .linear
        .teams(&token)
        .await
        .map_err(linear_error)?
        .into_iter()
        .find(|t| t.id == key || t.key.eq_ignore_ascii_case(key))
        .ok_or_else(|| not_found("team in the workspace"))?;
    if !store::add_team(
        db,
        store::NewTeam {
            project: project.id,
            workspace: w.id,
            team_id: &t.id,
            key: &t.key,
            name: &t.name,
            by: user,
        },
    )
    .await?
    {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            format!("the project has {} already", t.key),
        ));
    }
    Ok((
        StatusCode::CREATED,
        Json(LinearTeam {
            id: t.id,
            key: t.key,
            name: t.name,
            workspace: w.id,
        }),
    ))
}

#[utoipa::path(
    delete,
    path = "/v1/projects/{project}/linear-teams/{team}",
    tag = "integrations",
    operation_id = "remove_project_linear_team",
    extensions(
        ("x-roles" = json!(["project:owner"])),
        ("x-resource" = json!({ "kind": "project", "path": "project" })),
    ),
    params(("project" = Uuid, Path), ("team" = String, Path, description = "Its ID or key")),
    responses((status = 204), (status = 404, body = Problem))
)]
async fn remove_project_linear_team(
    State(state): State<AppState>,
    Extension(project): Extension<Resource>,
    Path((_project, team)): Path<(Uuid, String)>,
) -> Result<StatusCode, ApiError> {
    let (_, db) = integrations(&state)?;
    if !store::remove_team(db, project.id, &team).await? {
        return Err(not_found("Linear team in the project"));
    }
    Ok(StatusCode::NO_CONTENT)
}

/// A project team's workflow states, in order: for a card's Issue state and a column's Linear states.
#[utoipa::path(
    get,
    path = "/v1/projects/{project}/linear-teams/{team}/states",
    tag = "integrations",
    operation_id = "list_linear_team_states",
    extensions(
        ("x-roles" = json!(["project:viewer"])),
        ("x-resource" = json!({ "kind": "project", "path": "project" })),
    ),
    params(("project" = Uuid, Path), ("team" = String, Path, description = "Its ID or key")),
    responses((status = 200, body = Vec<LinearState>), (status = 404, body = Problem))
)]
async fn list_linear_team_states(
    State(state): State<AppState>,
    Extension(project): Extension<Resource>,
    Path((_project, team)): Path<(Uuid, String)>,
) -> Result<Json<Vec<LinearState>>, ApiError> {
    let states = states(&state, project.id, &team).await?;
    Ok(Json(
        states
            .into_iter()
            .map(|s| LinearState {
                id: s.id,
                name: s.name,
                kind: s.kind,
            })
            .collect(),
    ))
}

/// `POST /hooks/linear` on the hooks hostname: checked by `Linear-Signature`
/// against each workspace connected to the payload's organization, and a
/// `webhookTimestamp` within a minute. A hint: the sources reading the
/// issue's team sync now, from Linear.
pub(crate) async fn webhook(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> StatusCode {
    let Ok((_, db)) = integrations(&state) else {
        return StatusCode::SERVICE_UNAVAILABLE;
    };
    let Ok(v) = serde_json::from_slice::<serde_json::Value>(&body) else {
        return StatusCode::BAD_REQUEST;
    };
    let Some(org) = v["organizationId"].as_str() else {
        return StatusCode::BAD_REQUEST;
    };
    let signature = headers
        .get("linear-signature")
        .and_then(|h| h.to_str().ok())
        .unwrap_or("");
    let workspaces = match store::by_linear_id(db, org).await {
        Ok(w) => w,
        Err(e) => {
            tracing::warn!(error = %e, "a Linear webhook");
            return StatusCode::INTERNAL_SERVER_ERROR;
        }
    };
    let signed = workspaces.iter().any(|w| {
        secrets(&state, w)
            .ok()
            .and_then(|s| s.webhook_secret)
            .is_some_and(|s| anastro_integrations::linear::verify_webhook(&s, &body, signature))
    });
    if !signed {
        return StatusCode::UNAUTHORIZED;
    }
    let now = OffsetDateTime::now_utc().unix_timestamp_nanos() / 1_000_000;
    let at = v["webhookTimestamp"].as_i64().unwrap_or(0) as i128;
    if (now - at).abs() > i128::from(WEBHOOK_SKEW) {
        return StatusCode::UNAUTHORIZED;
    }
    if v["type"] == "Issue"
        && let Some(team) = v["data"]["teamId"]
            .as_str()
            .or(v["data"]["team"]["id"].as_str())
        && let Err(e) = store::team_changed(db, team).await
    {
        tracing::warn!(error = %e, "a Linear webhook");
        return StatusCode::INTERNAL_SERVER_ERROR;
    }
    StatusCode::OK
}
