//! The GitHub App (§19.1), its installations, project repositories, users'
//! linked accounts, git settings (§19.2), and installation tokens minted for
//! machines (§19.3).

use std::collections::BTreeMap;
use std::sync::Arc;

use anastro_api_types::Problem;
use anastro_api_types::integrations::{
    AddRepo, AppConversion, AppManifest, AppManifestRequest, AuthorizeRequest, AuthorizeUrl,
    AvailableRepo, ClaimInstallations, ClaimedInstallations, CommitSigning, GitAuthor,
    GitCommitter, GitSettings, GithubApp, GithubCommitEmail, GithubInstallation, GithubUserLink,
    ImportApp, InstallUrl, LinkInstallation, LinkUser, ProjectRepo, UpdateGithubUser,
};
use anastro_db::Db;
use anastro_db::integrations::{self as store, MachineContext, Purpose};
use anastro_integrations::github::{
    self as gh, Access, AppKey, GithubError, GithubUser, Installation, UserToken,
};
use axum::body::Bytes;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::{Extension, Json};
use serde::Deserialize;
use sha2::Digest;
use utoipa::IntoParams;
use utoipa_axum::{router::OpenApiRouter, routes};
use uuid::Uuid;

use super::{
    APP_CONTEXT, AppSecrets, Integrations, LoadedApp, github_error, integrations, new_state, now,
    state_hash,
};
use crate::auth::{Principal, Resource};
use crate::{ApiError, AppState};

pub fn router() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(
            get_github_app,
            import_github_app,
            remove_github_app
        ))
        .routes(routes!(start_github_app_manifest))
        .routes(routes!(convert_github_app_manifest))
        .routes(routes!(list_github_installations))
        .routes(routes!(github_setup))
        .routes(routes!(github_webhook))
        .routes(routes!(
            list_org_github_installations,
            link_github_installation
        ))
        .routes(routes!(unlink_github_installation))
        .routes(routes!(claim_github_installations))
        .routes(routes!(install_github_app))
        .routes(routes!(list_project_repos, add_project_repo))
        .routes(routes!(list_available_repos))
        .routes(routes!(remove_project_repo))
        .routes(routes!(start_github_user_link))
        .routes(routes!(
            get_github_user,
            link_github_user,
            update_github_user,
            unlink_github_user
        ))
        .routes(routes!(list_github_user_emails))
        .routes(routes!(get_git_settings, put_git_settings))
}

fn cluster_admin(p: &Principal) -> bool {
    matches!(p, Principal::User { cluster_role: Some(r), .. } if r == "cluster:admin")
}

fn user(p: &Principal) -> Result<Uuid, ApiError> {
    p.user()
        .ok_or_else(|| ApiError::new(StatusCode::FORBIDDEN, "only users do this"))
}

fn app_body(app: &LoadedApp) -> GithubApp {
    GithubApp {
        app_id: app.row.app_id,
        slug: app.row.slug.clone(),
        name: app.row.name.clone(),
        owner: app.row.owner.clone(),
        html_url: app.row.html_url.clone(),
        bot: app.bot(),
        bot_email: app.bot_email(),
        user_authorization: app.row.client_id.is_some() && app.secrets.client_secret.is_some(),
        webhooks: app.secrets.webhook_secret.is_some(),
        created_at: app.row.created_at,
    }
}

/// The cluster's GitHub App, if it has one.
#[utoipa::path(
    get,
    path = "/v1/integrations/github/app",
    tag = "integrations",
    operation_id = "get_github_app",
    extensions(("x-roles" = json!(["authenticated"]))),
    responses((status = 200, body = GithubApp), (status = 409, body = Problem), (status = 503, body = Problem))
)]
async fn get_github_app(State(state): State<AppState>) -> Result<Json<GithubApp>, ApiError> {
    let (i, db) = integrations(&state)?;
    i.github()?;
    let app = i.app(db).await?;
    Ok(Json(app_body(&app)))
}

async fn store_app(
    i: &Integrations,
    db: &Db,
    key: &AppKey,
    secrets: AppSecrets,
    client_id: Option<String>,
    by: Option<Uuid>,
) -> Result<GithubApp, ApiError> {
    let api = &i.github()?.api;
    let info = api.app(key).await.map_err(github_error)?;
    let bot_user_id = api
        .bot_user_id(&info.slug)
        .await
        .map_err(github_error)?
        .map(|id| id as i64);
    let sealed = i.seal_cluster(APP_CONTEXT, &secrets);
    let row = store::App {
        app_id: info.id as i64,
        slug: info.slug,
        name: info.name,
        owner: info.owner.map(|o| o.login),
        client_id: client_id.or(info.client_id),
        html_url: info.html_url,
        bot_user_id,
        wrapped_dek: sealed.wrapped_dek,
        ciphertext: sealed.ciphertext,
        created_at: now(),
    };
    store::save_app(db, &row, by).await?;
    tracing::info!(
        app_id = row.app_id,
        slug = row.slug,
        "registered the GitHub App"
    );
    let app = i.app(db).await?;
    Ok(app_body(&app))
}

/// Forget the cluster's app, after it's deleted on GitHub or to make another:
/// its installations, the repositories projects have through them, linked
/// accounts and minted tokens go with it. The app itself stays on GitHub
/// until someone deletes it there.
#[utoipa::path(
    delete,
    path = "/v1/integrations/github/app",
    tag = "integrations",
    operation_id = "remove_github_app",
    extensions(("x-roles" = json!(["cluster:admin"]))),
    responses((status = 204), (status = 404, body = Problem))
)]
async fn remove_github_app(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
) -> Result<StatusCode, ApiError> {
    let (i, db) = integrations(&state)?;
    if !store::remove_app(db, principal.user()).await? {
        return Err(ApiError::new(
            StatusCode::NOT_FOUND,
            "this cluster has no GitHub App",
        ));
    }
    i.forget_app();
    tracing::info!("removed the GitHub App");
    Ok(StatusCode::NO_CONTENT)
}

/// Register an app made by hand: its ID and private key, and for user links
/// and webhooks its client ID, client secret and webhook secret.
#[utoipa::path(
    put,
    path = "/v1/integrations/github/app",
    tag = "integrations",
    operation_id = "import_github_app",
    extensions(("x-roles" = json!(["cluster:admin"]))),
    request_body = ImportApp,
    responses((status = 200, body = GithubApp), (status = 400, body = Problem), (status = 502, body = Problem))
)]
async fn import_github_app(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Json(req): Json<ImportApp>,
) -> Result<Json<GithubApp>, ApiError> {
    let (i, db) = integrations(&state)?;
    let key = AppKey::new(req.app_id as u64, &req.private_key)
        .map_err(|e| ApiError::new(StatusCode::BAD_REQUEST, e.to_string()))?;
    let secrets = AppSecrets {
        private_key: req.private_key,
        client_secret: req.client_secret,
        webhook_secret: req.webhook_secret,
    };
    Ok(Json(
        store_app(i, db, &key, secrets, req.client_id, principal.user()).await?,
    ))
}

/// Start GitHub's app-manifest flow (§19.1): post the manifest from a
/// browser, and GitHub sends it back to `redirect_url` with a code.
#[utoipa::path(
    post,
    path = "/v1/integrations/github/app/manifest",
    tag = "integrations",
    operation_id = "start_github_app_manifest",
    extensions(("x-roles" = json!(["cluster:admin"]))),
    request_body = AppManifestRequest,
    responses((status = 200, body = AppManifest), (status = 400, body = Problem), (status = 503, body = Problem))
)]
async fn start_github_app_manifest(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Json(req): Json<AppManifestRequest>,
) -> Result<Json<AppManifest>, ApiError> {
    let (i, db) = integrations(&state)?;
    if let Some(ui) = &req.ui_url
        && !url::Url::parse(ui).is_ok_and(|u| matches!(u.scheme(), "http" | "https"))
    {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "ui_url must be an http(s) URL",
        ));
    }
    let api = &i.github()?.api;
    let (state_text, hash) = new_state();
    store::create_state(
        db,
        &hash,
        Purpose::App,
        user(&principal)?,
        None,
        time::Duration::hours(1),
    )
    .await?;
    let name = req.name.unwrap_or_else(|| "Anastro".into());
    let url = i.public_url.clone().unwrap_or_else(|| api.web_url.clone());
    let manifest = gh::manifest(
        &name,
        &url,
        &req.redirect_url,
        i.public_url.as_deref(),
        req.ui_url.as_deref(),
        req.administration,
        req.public,
    );
    Ok(Json(AppManifest {
        post_url: api.new_app_url(req.github_org.as_deref(), &state_text),
        manifest,
        state: state_text,
    }))
}

/// Finish the manifest flow with GitHub's code: the new app's key and
/// secrets go into the cluster's store.
#[utoipa::path(
    post,
    path = "/v1/integrations/github/app/conversions",
    tag = "integrations",
    operation_id = "convert_github_app_manifest",
    extensions(("x-roles" = json!(["cluster:admin"]))),
    request_body = AppConversion,
    responses((status = 201, body = GithubApp), (status = 400, body = Problem), (status = 502, body = Problem))
)]
async fn convert_github_app_manifest(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Json(req): Json<AppConversion>,
) -> Result<(StatusCode, Json<GithubApp>), ApiError> {
    let (i, db) = integrations(&state)?;
    let me = user(&principal)?;
    match store::take_state(db, &state_hash(&req.state), Purpose::App).await? {
        Some((by, _)) if by == me => {}
        _ => {
            return Err(ApiError::new(
                StatusCode::BAD_REQUEST,
                "unknown or expired state: start again",
            ));
        }
    }
    let conv = i
        .github()?
        .api
        .convert_manifest(&req.code)
        .await
        .map_err(github_error)?;
    let key = AppKey::new(conv.id, &conv.pem)
        .map_err(|e| ApiError::new(StatusCode::BAD_GATEWAY, e.to_string()))?;
    let secrets = AppSecrets {
        private_key: conv.pem,
        client_secret: Some(conv.client_secret),
        webhook_secret: conv.webhook_secret,
    };
    let app = store_app(i, db, &key, secrets, Some(conv.client_id), Some(me)).await?;
    Ok((StatusCode::CREATED, Json(app)))
}

fn installation_body(row: store::Installation) -> GithubInstallation {
    GithubInstallation {
        id: row.id,
        account: row.account_login,
        account_type: row.account_type,
        repository_selection: row.repository_selection,
        org: row.org_id,
        suspended: row.suspended_at.is_some(),
        removed: row.removed_at.is_some(),
    }
}

async fn record_installation(db: &Db, inst: &Installation) -> Result<(), ApiError> {
    store::upsert_installation(
        db,
        inst.id as i64,
        &inst.account.login,
        &inst.account.kind,
        &inst.repository_selection,
        &inst.permissions,
        inst.suspended_at,
    )
    .await?;
    Ok(())
}

/// Every installation of the app, as GitHub reports them now, and the org
/// each belongs to.
#[utoipa::path(
    get,
    path = "/v1/integrations/github/installations",
    tag = "integrations",
    operation_id = "list_github_installations",
    extensions(("x-roles" = json!(["cluster:admin"]))),
    responses((status = 200, body = Vec<GithubInstallation>), (status = 502, body = Problem))
)]
async fn list_github_installations(
    State(state): State<AppState>,
) -> Result<Json<Vec<GithubInstallation>>, ApiError> {
    let (i, db) = integrations(&state)?;
    let app = i.app(db).await?;
    let live = i
        .github()?
        .api
        .installations(&app.key)
        .await
        .map_err(github_error)?;
    for inst in &live {
        record_installation(db, inst).await?;
    }
    let ids: Vec<i64> = live.iter().map(|i| i.id as i64).collect();
    for gone in store::installations(db, None)
        .await?
        .into_iter()
        .filter(|r| r.removed_at.is_none() && !ids.contains(&r.id))
    {
        store::remove_installation(db, gone.id).await?;
    }
    Ok(Json(
        store::installations(db, None)
            .await?
            .into_iter()
            .map(installation_body)
            .collect(),
    ))
}

/// The org's installations: its git access (§19.1).
#[utoipa::path(
    get,
    path = "/v1/orgs/{org}/github/installations",
    tag = "integrations",
    operation_id = "list_org_github_installations",
    extensions(
        ("x-roles" = json!(["org:viewer"])),
        ("x-resource" = json!({ "kind": "org", "path": "org" })),
    ),
    params(("org" = String, Path, description = "Org ID or name")),
    responses((status = 200, body = Vec<GithubInstallation>))
)]
async fn list_org_github_installations(
    State(state): State<AppState>,
    Extension(org): Extension<Resource>,
) -> Result<Json<Vec<GithubInstallation>>, ApiError> {
    let (_, db) = integrations(&state)?;
    Ok(Json(
        store::installations(db, Some(org.id))
            .await?
            .into_iter()
            .map(installation_body)
            .collect(),
    ))
}

/// Where an org admin installs the app for this org: GitHub returns to the
/// app's setup URL with the installation and the state, which links it.
#[utoipa::path(
    post,
    path = "/v1/orgs/{org}/github/install",
    tag = "integrations",
    operation_id = "install_github_app",
    extensions(
        ("x-roles" = json!(["org:admin"])),
        ("x-resource" = json!({ "kind": "org", "path": "org" })),
    ),
    params(("org" = String, Path, description = "Org ID or name")),
    responses((status = 200, body = InstallUrl), (status = 409, body = Problem))
)]
async fn install_github_app(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Extension(org): Extension<Resource>,
) -> Result<Json<InstallUrl>, ApiError> {
    let (i, db) = integrations(&state)?;
    let app = i.app(db).await?;
    let (state_text, hash) = new_state();
    store::create_state(
        db,
        &hash,
        Purpose::Install,
        user(&principal)?,
        Some(org.id),
        time::Duration::hours(1),
    )
    .await?;
    Ok(Json(InstallUrl {
        url: i.github()?.api.install_url(&app.row.slug, &state_text),
        state: state_text,
    }))
}

async fn link(
    i: &Integrations,
    db: &Db,
    installation: i64,
    org: Uuid,
    by: Uuid,
) -> Result<GithubInstallation, ApiError> {
    let app = i.app(db).await?;
    let inst = i
        .github()?
        .api
        .installation(&app.key, installation as u64)
        .await
        .map_err(github_error)?
        .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "the app has no such installation"))?;
    record_installation(db, &inst).await?;
    match store::link_installation(db, installation, org, Some(by)).await? {
        store::Link::Linked => {}
        store::Link::Taken => {
            return Err(ApiError::new(
                StatusCode::CONFLICT,
                "the installation belongs to another org",
            ));
        }
    }
    let row = store::installation(db, installation)
        .await?
        .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "no such installation"))?;
    Ok(installation_body(row))
}

/// Whether `user`'s own GitHub account reaches `installation`. An install's
/// state says which org it's for, but the installation ID beside it is only
/// the browser's word (§19.1).
async fn reaches(i: &Integrations, db: &Db, user: Uuid, installation: i64) -> Result<(), ApiError> {
    let app = i.app(db).await?;
    let Some((token, _)) = user_token_and_login(i, db, &app, user).await? else {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "link your GitHub account in Settings → Account so Anastro can check that you can reach the installation, then run `anastroctl apps github installation add`",
        ));
    };
    let reachable = i
        .github()?
        .api
        .user_installations(&token)
        .await
        .map_err(github_error)?;
    if reachable.iter().any(|r| r.id as i64 == installation) {
        Ok(())
    } else {
        Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "your GitHub account can't reach that installation",
        ))
    }
}

/// Link an installation to the org, with the state its install began with
/// and the caller's GitHub account reaching it; cluster admins may link any
/// installation that isn't another org's.
#[utoipa::path(
    post,
    path = "/v1/orgs/{org}/github/installations",
    tag = "integrations",
    operation_id = "link_github_installation",
    extensions(
        ("x-roles" = json!(["org:admin"])),
        ("x-resource" = json!({ "kind": "org", "path": "org" })),
    ),
    params(("org" = String, Path, description = "Org ID or name")),
    request_body = LinkInstallation,
    responses(
        (status = 200, body = GithubInstallation),
        (status = 403, body = Problem),
        (status = 409, description = "Another org has it", body = Problem),
    )
)]
async fn link_github_installation(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Extension(org): Extension<Resource>,
    Json(req): Json<LinkInstallation>,
) -> Result<Json<GithubInstallation>, ApiError> {
    let (i, db) = integrations(&state)?;
    let me = user(&principal)?;
    let state = req.state.as_deref().map(state_hash);
    let vouched = match &state {
        Some(hash) => matches!(
            store::peek_state(db, hash, Purpose::Install).await?,
            Some((by, Some(o), _)) if by == me && o == org.id
        ),
        None => cluster_admin(&principal),
    };
    if !vouched {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "link an installation with the state its install started with (`anastroctl apps github installation add`), or as a cluster admin",
        ));
    }
    if let Some(hash) = &state {
        reaches(i, db, me, req.installation_id).await?;
        store::take_state(db, hash, Purpose::Install).await?;
    }
    Ok(Json(link(i, db, req.installation_id, org.id, me).await?))
}

/// Finish an install whose redirect didn't come back (§19.1): GitHub sends
/// it to one fixed setup URL, which the desktop and phone apps and a local
/// `anastroctl ui` can't be. With the install's state, link the
/// installations made since it began that the caller's own GitHub account
/// can reach; their GitHub access, not the browser, vouches for them.
#[utoipa::path(
    post,
    path = "/v1/orgs/{org}/github/installations/claim",
    tag = "integrations",
    operation_id = "claim_github_installations",
    extensions(
        ("x-roles" = json!(["org:admin"])),
        ("x-resource" = json!({ "kind": "org", "path": "org" })),
    ),
    params(("org" = String, Path, description = "Org ID or name")),
    request_body = ClaimInstallations,
    responses(
        (status = 200, body = ClaimedInstallations),
        (status = 400, description = "Unknown or expired state", body = Problem),
        (status = 403, body = Problem),
        (status = 409, description = "No linked GitHub account", body = Problem),
    )
)]
async fn claim_github_installations(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Extension(org): Extension<Resource>,
    Json(req): Json<ClaimInstallations>,
) -> Result<Json<ClaimedInstallations>, ApiError> {
    let (i, db) = integrations(&state)?;
    let me = user(&principal)?;
    let hash = state_hash(&req.state);
    let Some((by, Some(for_org), began)) = store::peek_state(db, &hash, Purpose::Install).await?
    else {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "unknown or expired state: install again",
        ));
    };
    if by != me || for_org != org.id {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "that install was started by someone else or for another org",
        ));
    }
    let app = i.app(db).await?;
    let Some((token, _)) = user_token_and_login(i, db, &app, me).await? else {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "link your GitHub account in Settings → Account so Anastro can find the installation, or have a cluster admin link it",
        ));
    };
    let reachable = i
        .github()?
        .api
        .user_installations(&token)
        .await
        .map_err(github_error)?;
    // GitHub's clock and ours may differ a little.
    let since = began - time::Duration::minutes(5);
    let mut linked = Vec::new();
    for inst in reachable {
        let id = inst.id as i64;
        if !inst.created_at.is_some_and(|t| t >= since)
            || store::installation(db, id)
                .await?
                .is_some_and(|r| r.org_id.is_some())
        {
            continue;
        }
        linked.push(link(i, db, id, org.id, me).await?);
    }
    if !linked.is_empty() {
        store::take_state(db, &hash, Purpose::Install).await?;
    }
    Ok(Json(ClaimedInstallations { linked }))
}

/// Unlink an installation: the org's projects lose its repositories.
#[utoipa::path(
    delete,
    path = "/v1/orgs/{org}/github/installations/{installation}",
    tag = "integrations",
    operation_id = "unlink_github_installation",
    extensions(
        ("x-roles" = json!(["org:admin"])),
        ("x-resource" = json!({ "kind": "org", "path": "org" })),
    ),
    params(("org" = String, Path, description = "Org ID or name"), ("installation" = i64, Path)),
    responses((status = 204), (status = 404, body = Problem))
)]
async fn unlink_github_installation(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Extension(org): Extension<Resource>,
    Path((_scope, installation)): Path<(String, i64)>,
) -> Result<StatusCode, ApiError> {
    let (_, db) = integrations(&state)?;
    if store::unlink_installation(db, installation, org.id, principal.user()).await? {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(ApiError::new(
            StatusCode::NOT_FOUND,
            "the org has no such installation",
        ))
    }
}

#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub(crate) struct Setup {
    installation_id: Option<i64>,
    #[allow(dead_code)]
    setup_action: Option<String>,
    state: Option<String>,
}

/// GitHub's setup redirect after an install, carrying the state the install
/// started with: that state says which org it's for, and the installing
/// user's GitHub account must reach the installation the redirect names.
/// Without a linked account the state keeps, for `anastroctl apps github
/// installation add` once they've linked one.
#[utoipa::path(
    get,
    path = "/v1/integrations/github/setup",
    tag = "integrations",
    operation_id = "github_setup",
    extensions(("x-roles" = json!(["public"]))),
    params(Setup),
    responses((status = 200, description = "Linked", content_type = "text/plain", body = String), (status = 400, body = Problem))
)]
pub(crate) async fn github_setup(
    State(state): State<AppState>,
    Query(q): Query<Setup>,
) -> Result<String, ApiError> {
    let (i, db) = integrations(&state)?;
    let (Some(installation), Some(s)) = (q.installation_id, q.state) else {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "no installation or state",
        ));
    };
    let hash = state_hash(&s);
    let Some((by, Some(org), _)) = store::peek_state(db, &hash, Purpose::Install).await? else {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "unknown or expired state",
        ));
    };
    reaches(i, db, by, installation)
        .await
        .map_err(for_browser)?;
    if store::take_state(db, &hash, Purpose::Install)
        .await?
        .is_none()
    {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "unknown or expired state",
        ));
    }
    let linked = link(i, db, installation, org, by)
        .await
        .map_err(for_browser)?;
    Ok(format!(
        "Installed on {} and linked to the org. You can close this tab.\n",
        linked.account
    ))
}

/// The setup redirect is public: keep the answers written for the installing
/// user, and log the rest (GitHub's own errors) instead of showing them.
fn for_browser(e: ApiError) -> ApiError {
    if matches!(e.status, StatusCode::CONFLICT | StatusCode::FORBIDDEN) {
        return e;
    }
    tracing::warn!(status = %e.status, error = %e, "linking a GitHub installation from its setup redirect");
    ApiError::new(
        e.status,
        "couldn't link the installation: try `anastroctl apps github installation add`, or ask a cluster admin to check the API's logs",
    )
}

/// Webhooks from GitHub (§19.1), signed with the app's webhook secret:
/// installation changes, and pull request and check events, which become
/// events (§6.7). The signature covers the body but not when it was sent, so
/// a body seen before is ignored, and nothing is decided from a payload:
/// installations are re-read from GitHub, and pull request events only mark
/// what to fetch again.
#[utoipa::path(
    post,
    path = "/v1/integrations/github/webhook",
    tag = "integrations",
    operation_id = "github_webhook",
    extensions(("x-roles" = json!(["public"]))),
    request_body(content = String, content_type = "application/json"),
    responses((status = 204), (status = 401, body = Problem))
)]
pub(crate) async fn github_webhook(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<StatusCode, ApiError> {
    let (i, db) = integrations(&state)?;
    let app = i.app(db).await?;
    let header = |n: &str| headers.get(n).and_then(|v| v.to_str().ok()).unwrap_or("");
    let signed = app
        .secrets
        .webhook_secret
        .as_deref()
        .is_some_and(|s| gh::verify_webhook(s, &body, header("x-hub-signature-256")));
    if !signed {
        return Err(ApiError::new(StatusCode::UNAUTHORIZED, "bad signature"));
    }
    let v: serde_json::Value = serde_json::from_slice(&body)
        .map_err(|_| ApiError::new(StatusCode::BAD_REQUEST, "not JSON"))?;
    let event = header("x-github-event");
    let digest: [u8; 32] = sha2::Sha256::new()
        .chain_update(event)
        .chain_update(b"\n")
        .chain_update(&body)
        .finalize()
        .into();
    if store::delivery_seen(db, &digest).await? {
        return Ok(StatusCode::NO_CONTENT);
    }
    let action = v["action"].as_str().unwrap_or("");
    match event {
        "installation" | "installation_repositories" => {
            let id = v["installation"]["id"]
                .as_i64()
                .ok_or_else(|| ApiError::new(StatusCode::BAD_REQUEST, "no installation"))?;
            // What GitHub says now, whatever the payload's action.
            match i
                .github()?
                .api
                .installation(&app.key, id as u64)
                .await
                .map_err(github_error)?
            {
                Some(inst) => record_installation(db, &inst).await?,
                None => store::remove_installation(db, id).await?,
            }
        }
        "pull_request"
        | "pull_request_review"
        | "pull_request_review_comment"
        | "issue_comment"
        | "check_suite"
        | "check_run"
        | "status" => {
            if event == "issue_comment" && !v["issue"]["pull_request"].is_object() {
                return Ok(StatusCode::NO_CONTENT);
            }
            let number = v["pull_request"]["number"]
                .as_i64()
                .or_else(|| v["issue"]["number"].as_i64());
            let repo = v["repository"]["full_name"]
                .as_str()
                .unwrap_or("")
                .to_ascii_lowercase();
            if let Some(installation) = v["installation"]["id"].as_i64() {
                anastro_db::pull_requests::webhook_update(db, installation, &repo, number).await?;
            }
            let mut conn = db.write().await?;
            anastro_db::emit_event(
                &mut *conn,
                &format!("github.{event}"),
                &format!("github_repo:{repo}"),
                serde_json::json!({
                    "repo": repo, "action": action,
                    "number": number,
                    "state": v["pull_request"]["state"].as_str().or(v["state"].as_str()),
                    "merged": v["pull_request"]["merged"].as_bool(),
                    "conclusion": v["check_suite"]["conclusion"].as_str()
                        .or(v["check_run"]["conclusion"].as_str()),
                    "sha": v["pull_request"]["head"]["sha"].as_str().or(v["sha"].as_str()),
                    "delivery": header("x-github-delivery"),
                }),
            )
            .await?;
        }
        // Hints too: the sources reading the repository sync now, from GitHub.
        "issues" => {
            if let Some(repo) = v["repository"]["full_name"].as_str() {
                anastro_db::sources::github_repo_changed(db, repo).await?;
            }
        }
        _ => {}
    }
    // Triggers on GitHub events (docs/board-automation.md §9.2).
    if let Err(e) = crate::cluster::triggers::github_event(&state, event, &v).await {
        tracing::warn!(event, error = ?e.detail, "GitHub triggers");
    }
    store::record_delivery(db, &digest).await?;
    Ok(StatusCode::NO_CONTENT)
}

fn repo_body(r: store::Repo) -> ProjectRepo {
    ProjectRepo {
        repo: r.repo,
        installation_id: r.installation_id,
        write: r.write,
        added_at: r.added_at,
    }
}

/// The repositories the project uses.
#[utoipa::path(
    get,
    path = "/v1/projects/{project}/repos",
    tag = "integrations",
    operation_id = "list_project_repos",
    extensions(
        ("x-roles" = json!(["project:viewer"])),
        ("x-resource" = json!({ "kind": "project", "path": "project" })),
    ),
    params(("project" = Uuid, Path)),
    responses((status = 200, body = Vec<ProjectRepo>))
)]
async fn list_project_repos(
    State(state): State<AppState>,
    Extension(project): Extension<Resource>,
) -> Result<Json<Vec<ProjectRepo>>, ApiError> {
    let (_, db) = integrations(&state)?;
    Ok(Json(
        store::repos(db, project.id)
            .await?
            .into_iter()
            .map(repo_body)
            .collect(),
    ))
}

/// The repositories the org's installations cover, which the project can
/// add, as GitHub reports them now.
#[utoipa::path(
    get,
    path = "/v1/projects/{project}/repos/available",
    tag = "integrations",
    operation_id = "list_available_repos",
    extensions(
        ("x-roles" = json!(["project:owner"])),
        ("x-resource" = json!({ "kind": "project", "path": "project" })),
    ),
    params(("project" = Uuid, Path)),
    responses((status = 200, body = Vec<AvailableRepo>), (status = 502, body = Problem))
)]
async fn list_available_repos(
    State(state): State<AppState>,
    Extension(project): Extension<Resource>,
) -> Result<Json<Vec<AvailableRepo>>, ApiError> {
    let (i, db) = integrations(&state)?;
    let app = i.app(db).await?;
    let api = &i.github()?.api;
    let mut out = Vec::new();
    for inst in store::installations(db, Some(project.org))
        .await?
        .into_iter()
        .filter(|r| r.removed_at.is_none() && r.suspended_at.is_none())
    {
        let repos = api
            .installation_repos(&app.key, inst.id as u64)
            .await
            .map_err(github_error)?;
        out.extend(repos.into_iter().map(|r| AvailableRepo {
            repo: r.full_name,
            installation_id: inst.id,
            private: r.private,
        }));
    }
    out.sort_by_key(|r| r.repo.to_ascii_lowercase());
    Ok(Json(out))
}

/// Add a repository from the org's installations, read-only or read-write.
#[utoipa::path(
    post,
    path = "/v1/projects/{project}/repos",
    tag = "integrations",
    operation_id = "add_project_repo",
    extensions(
        ("x-roles" = json!(["project:owner"])),
        ("x-resource" = json!({ "kind": "project", "path": "project" })),
    ),
    params(("project" = Uuid, Path)),
    request_body = AddRepo,
    responses((status = 200, body = ProjectRepo), (status = 400, body = Problem), (status = 404, body = Problem))
)]
async fn add_project_repo(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Extension(project): Extension<Resource>,
    Json(req): Json<AddRepo>,
) -> Result<Json<ProjectRepo>, ApiError> {
    let (i, db) = integrations(&state)?;
    let (owner, name) = gh::parse_repo(&req.repo)
        .filter(|_| req.repo.trim_matches('/').split('/').count() == 2)
        .ok_or_else(|| ApiError::new(StatusCode::BAD_REQUEST, "repo must be owner/name"))?;
    let app = i.app(db).await?;
    let inst = i
        .github()?
        .api
        .repo_installation(&app.key, &owner, &name)
        .await
        .map_err(github_error)?;
    let ours = match &inst {
        Some(inst) => store::installation(db, inst.id as i64)
            .await?
            .filter(|r| r.org_id == Some(project.org) && r.removed_at.is_none()),
        None => None,
    };
    let Some(row) = ours else {
        return Err(ApiError::new(
            StatusCode::NOT_FOUND,
            format!("no installation of the app that this org has linked covers {owner}/{name}"),
        ));
    };
    let repo = store::add_repo(
        db,
        project.org,
        project.id,
        &format!("{owner}/{name}"),
        row.id,
        req.write,
        principal.user(),
    )
    .await?;
    Ok(Json(repo_body(repo)))
}

/// Remove a repository: machines' next git requests for it fail, and the
/// tokens they hold are revoked.
#[utoipa::path(
    delete,
    path = "/v1/projects/{project}/repos/{owner}/{name}",
    tag = "integrations",
    operation_id = "remove_project_repo",
    extensions(
        ("x-roles" = json!(["project:owner"])),
        ("x-resource" = json!({ "kind": "project", "path": "project" })),
    ),
    params(("project" = Uuid, Path), ("owner" = String, Path), ("name" = String, Path)),
    responses((status = 204), (status = 404, body = Problem))
)]
async fn remove_project_repo(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Extension(project): Extension<Resource>,
    Path((_scope, owner, name)): Path<(Uuid, String, String)>,
) -> Result<StatusCode, ApiError> {
    let (i, db) = integrations(&state)?;
    let repo = format!("{owner}/{name}").to_ascii_lowercase();
    if !store::remove_repo(db, project.org, project.id, &repo, principal.user()).await? {
        return Err(ApiError::new(
            StatusCode::NOT_FOUND,
            "the project has no such repository",
        ));
    }
    if i.github.is_some()
        && let Err(e) = revoke_lost(i, db).await
    {
        tracing::warn!(error = %e, "revoking git credentials");
    }
    Ok(StatusCode::NO_CONTENT)
}

fn link_body(u: store::GithubUser) -> GithubUserLink {
    GithubUserLink {
        email: u.commit_email().to_owned(),
        name: u.commit_name().to_owned(),
        profile_name: u.profile_name().to_owned(),
        login: u.login,
        github_id: u.github_id,
        noreply_email: u.email,
        linked_at: u.linked_at,
    }
}

fn user_context(user: Uuid) -> String {
    format!("github_user:{user}")
}

/// Start linking your GitHub account through the app's user authorization.
#[utoipa::path(
    post,
    path = "/v1/integrations/github/user/authorize",
    tag = "integrations",
    operation_id = "start_github_user_link",
    extensions(("x-roles" = json!(["authenticated"]))),
    request_body = AuthorizeRequest,
    responses((status = 200, body = AuthorizeUrl), (status = 409, body = Problem))
)]
async fn start_github_user_link(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Json(req): Json<AuthorizeRequest>,
) -> Result<Json<AuthorizeUrl>, ApiError> {
    let (i, db) = integrations(&state)?;
    let me = user(&principal)?;
    let app = i.app(db).await?;
    let client_id = app.row.client_id.clone().ok_or_else(|| {
        ApiError::new(
            StatusCode::CONFLICT,
            "the app has no client ID: users can't link accounts",
        )
    })?;
    let (state_text, hash) = new_state();
    store::create_state(
        db,
        &hash,
        Purpose::User,
        me,
        None,
        time::Duration::minutes(15),
    )
    .await?;
    // With the tunnel on, GitHub comes back to the hooks hostname, and the
    // client claims the code over iroh (§11.5).
    let (redirect_uri, claim) = match (
        req.client,
        super::redirects::redirect_uri(i.public_url.as_deref(), "github"),
    ) {
        (Some(client), Some(uri)) => (
            Some(uri),
            Some(super::redirects::start(db, "github", client, me, &hash).await?),
        ),
        _ => (req.redirect_uri, None),
    };
    Ok(Json(AuthorizeUrl {
        url: i
            .github()?
            .api
            .authorize_url(&client_id, &state_text, redirect_uri.as_deref()),
        state: state_text,
        claim,
    }))
}

/// Your linked GitHub account.
#[utoipa::path(
    get,
    path = "/v1/integrations/github/user",
    tag = "integrations",
    operation_id = "get_github_user",
    extensions(("x-roles" = json!(["authenticated"]))),
    responses((status = 200, body = GithubUserLink), (status = 404, body = Problem))
)]
async fn get_github_user(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
) -> Result<Json<GithubUserLink>, ApiError> {
    let (_, db) = integrations(&state)?;
    store::github_user(db, user(&principal)?)
        .await?
        .map(|u| Json(link_body(u)))
        .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "no GitHub account linked"))
}

/// Finish linking with GitHub's code and the state the link started with.
#[utoipa::path(
    post,
    path = "/v1/integrations/github/user",
    tag = "integrations",
    operation_id = "link_github_user",
    extensions(("x-roles" = json!(["authenticated"]))),
    request_body = LinkUser,
    responses((status = 200, body = GithubUserLink), (status = 400, body = Problem))
)]
async fn link_github_user(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Json(req): Json<LinkUser>,
) -> Result<Json<GithubUserLink>, ApiError> {
    let (i, db) = integrations(&state)?;
    let me = user(&principal)?;
    if store::take_state(db, &state_hash(&req.state), Purpose::User)
        .await?
        .map(|(u, _)| u)
        != Some(me)
    {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "unknown or expired state: start again",
        ));
    }
    let app = i.app(db).await?;
    let (Some(client_id), Some(secret)) = (&app.row.client_id, &app.secrets.client_secret) else {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "the app has no client secret",
        ));
    };
    let api = &i.github()?.api;
    let token = api
        .exchange_user_code(client_id, secret, &req.code)
        .await
        .map_err(github_error)?;
    let gh_user: GithubUser = api.user(&token.access_token).await.map_err(github_error)?;
    let sealed = i.seal_cluster(&user_context(me), &token);
    let row = store::GithubUser {
        user_id: me,
        github_id: gh_user.id as i64,
        email: gh_user.noreply_email(),
        login: gh_user.login,
        name: gh_user.name,
        commit_email: None,
        commit_name: None,
        wrapped_dek: sealed.wrapped_dek,
        ciphertext: sealed.ciphertext,
        linked_at: now(),
    };
    let (commit_email, commit_name) = store::save_github_user(db, &row).await?;
    Ok(Json(link_body(store::GithubUser {
        commit_email,
        commit_name,
        ..row
    })))
}

fn not_linked() -> ApiError {
    ApiError::new(StatusCode::NOT_FOUND, "no GitHub account linked")
}

/// The linked account's verified GitHub emails, primary first, from a fresh
/// user token.
async fn verified_emails(
    i: &Integrations,
    db: &Db,
    user: Uuid,
) -> Result<Vec<gh::GithubEmail>, ApiError> {
    let app = i.app(db).await?;
    let token = fresh_user_token(i, db, &app, user)
        .await?
        .ok_or_else(not_linked)?;
    let mut emails = match i.github()?.api.user_emails(&token).await {
        Ok(e) => e,
        Err(GithubError::Status {
            status: 403 | 404, ..
        }) => {
            return Err(ApiError::new(
                StatusCode::CONFLICT,
                "GitHub won't list your emails: the app needs the \"Email addresses: read\" \
                 account permission, and you may have to link your GitHub account again to \
                 accept it",
            ));
        }
        Err(e) => return Err(github_error(e)),
    };
    emails.retain(|e| e.verified);
    emails.sort_by_key(|e| !e.primary);
    Ok(emails)
}

/// The addresses your commits can use: the no-reply address first, then your
/// verified GitHub emails, primary first.
#[utoipa::path(
    get,
    path = "/v1/integrations/github/user/emails",
    tag = "integrations",
    operation_id = "list_github_user_emails",
    extensions(("x-roles" = json!(["authenticated"]))),
    responses(
        (status = 200, body = Vec<GithubCommitEmail>),
        (status = 404, body = Problem),
        (status = 409, description = "The app can't read emails", body = Problem)
    )
)]
async fn list_github_user_emails(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
) -> Result<Json<Vec<GithubCommitEmail>>, ApiError> {
    let (i, db) = integrations(&state)?;
    let me = user(&principal)?;
    let row = store::github_user(db, me).await?.ok_or_else(not_linked)?;
    let mut out = vec![GithubCommitEmail {
        email: row.email.clone(),
        noreply: true,
        primary: false,
    }];
    for e in verified_emails(i, db, me).await? {
        if !e.email.eq_ignore_ascii_case(&row.email) {
            out.push(GithubCommitEmail {
                email: e.email,
                noreply: false,
                primary: e.primary,
            });
        }
    }
    Ok(Json(out))
}

/// Choose what your commits use: the address, one of your verified GitHub
/// emails checked with GitHub now, or null for the no-reply address; and the
/// name, or null for your GitHub profile's. Fields left out stay.
#[utoipa::path(
    patch,
    path = "/v1/integrations/github/user",
    tag = "integrations",
    operation_id = "update_github_user",
    extensions(("x-roles" = json!(["authenticated"]))),
    request_body = UpdateGithubUser,
    responses(
        (status = 200, body = GithubUserLink),
        (status = 400, body = Problem),
        (status = 404, body = Problem),
        (status = 409, description = "The app can't read emails", body = Problem)
    )
)]
async fn update_github_user(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Json(req): Json<UpdateGithubUser>,
) -> Result<Json<GithubUserLink>, ApiError> {
    let (i, db) = integrations(&state)?;
    let me = user(&principal)?;
    let row = store::github_user(db, me).await?.ok_or_else(not_linked)?;
    let email = match req.commit_email {
        None => None,
        Some(e) => Some(match e.as_deref().map(str::trim) {
            None => None,
            Some(e) if e.eq_ignore_ascii_case(&row.email) => None,
            Some(e) => Some(
                verified_emails(i, db, me)
                    .await?
                    .into_iter()
                    .find(|v| v.email.eq_ignore_ascii_case(e))
                    .ok_or_else(|| {
                        ApiError::new(
                            StatusCode::BAD_REQUEST,
                            format!("{e} isn't one of your verified GitHub emails"),
                        )
                    })?
                    .email,
            ),
        }),
    };
    let name = req
        .commit_name
        .map(|n| commit_name(n.as_deref()))
        .transpose()?;
    if !store::set_github_commit(
        db,
        me,
        email.as_ref().map(Option::as_deref),
        name.as_ref().map(Option::as_deref),
    )
    .await?
    {
        return Err(not_linked());
    }
    Ok(Json(link_body(store::GithubUser {
        commit_email: email.unwrap_or(row.commit_email),
        commit_name: name.unwrap_or(row.commit_name),
        ..row
    })))
}

/// A name for commits: trimmed, None when blank, and one git takes (no angle
/// brackets, which delimit the email, and no control characters).
fn commit_name(name: Option<&str>) -> Result<Option<String>, ApiError> {
    let Some(name) = name.map(str::trim).filter(|n| !n.is_empty()) else {
        return Ok(None);
    };
    if name.chars().count() > 128 {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "a commit name is at most 128 characters",
        ));
    }
    if name.chars().any(|c| c.is_control() || c == '<' || c == '>') {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "a commit name can't have angle brackets or control characters",
        ));
    }
    Ok(Some(name.to_owned()))
}

#[utoipa::path(
    delete,
    path = "/v1/integrations/github/user",
    tag = "integrations",
    operation_id = "unlink_github_user",
    extensions(("x-roles" = json!(["authenticated"]))),
    responses((status = 204), (status = 404, body = Problem))
)]
async fn unlink_github_user(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
) -> Result<StatusCode, ApiError> {
    let (_, db) = integrations(&state)?;
    if store::unlink_github_user(db, user(&principal)?).await? {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(ApiError::new(
            StatusCode::NOT_FOUND,
            "no GitHub account linked",
        ))
    }
}

fn settings_body(s: store::GitSettings) -> GitSettings {
    GitSettings {
        author: match s.author.as_str() {
            "bot" => GitAuthor::Bot,
            "fixed" => GitAuthor::Fixed,
            _ => GitAuthor::User,
        },
        author_name: s.author_name,
        author_email: s.author_email,
        committer: if s.committer == "author" {
            GitCommitter::Author
        } else {
            GitCommitter::Bot
        },
        trailers: s.trailers,
        branch_prefix: s.branch_prefix,
        signing: if s.signing == "unsigned" {
            CommitSigning::Unsigned
        } else {
            CommitSigning::Verified
        },
    }
}

/// The org's git identity and branch policy (§19.2).
#[utoipa::path(
    get,
    path = "/v1/orgs/{org}/git",
    tag = "integrations",
    operation_id = "get_git_settings",
    extensions(
        ("x-roles" = json!(["org:viewer"])),
        ("x-resource" = json!({ "kind": "org", "path": "org" })),
    ),
    params(("org" = String, Path, description = "Org ID or name")),
    responses((status = 200, body = GitSettings))
)]
async fn get_git_settings(
    State(state): State<AppState>,
    Extension(org): Extension<Resource>,
) -> Result<Json<GitSettings>, ApiError> {
    let db = crate::cluster::db(&state)?;
    Ok(Json(settings_body(store::git_settings(db, org.id).await?)))
}

fn valid_prefix(p: &str) -> bool {
    !p.is_empty()
        && p.len() <= 64
        && !p.starts_with('/')
        && !p.contains("..")
        && !p.contains("//")
        && p.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '/' | '-' | '_' | '.'))
}

#[utoipa::path(
    put,
    path = "/v1/orgs/{org}/git",
    tag = "integrations",
    operation_id = "put_git_settings",
    extensions(
        ("x-roles" = json!(["org:admin"])),
        ("x-resource" = json!({ "kind": "org", "path": "org" })),
    ),
    params(("org" = String, Path, description = "Org ID or name")),
    request_body = GitSettings,
    responses((status = 200, body = GitSettings), (status = 400, body = Problem))
)]
async fn put_git_settings(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Extension(org): Extension<Resource>,
    Json(req): Json<GitSettings>,
) -> Result<Json<GitSettings>, ApiError> {
    let db = crate::cluster::db(&state)?;
    let bad = |m: &str| ApiError::new(StatusCode::BAD_REQUEST, m);
    if !valid_prefix(&req.branch_prefix) {
        return Err(bad("branch_prefix must be a ref prefix such as anastro/"));
    }
    let fixed = (req.author_name.as_deref(), req.author_email.as_deref());
    let (author_name, author_email) = match (req.author, fixed) {
        (GitAuthor::Fixed, (Some(n), Some(e))) if !n.trim().is_empty() && e.contains('@') => {
            (Some(n.trim().to_owned()), Some(e.trim().to_owned()))
        }
        (GitAuthor::Fixed, _) => {
            return Err(bad("author = fixed needs author_name and author_email"));
        }
        _ => (None, None),
    };
    if req
        .trailers
        .iter()
        .any(|t| t.contains('\n') || !t.contains(':'))
    {
        return Err(bad("each trailer is one `Key: value` line"));
    }
    let row = store::GitSettings {
        author: match req.author {
            GitAuthor::User => "user",
            GitAuthor::Bot => "bot",
            GitAuthor::Fixed => "fixed",
        }
        .into(),
        author_name,
        author_email,
        committer: match req.committer {
            GitCommitter::Bot => "bot",
            GitCommitter::Author => "author",
        }
        .into(),
        trailers: req.trailers,
        branch_prefix: req.branch_prefix,
        signing: match req.signing {
            CommitSigning::Verified => "verified",
            CommitSigning::Unsigned => "unsigned",
        }
        .into(),
    };
    store::put_git_settings(db, org.id, &row, principal.user()).await?;
    Ok(Json(settings_body(row)))
}

/// The environment a machine's processes get for git (§19.2): the org's
/// identity settings for its acting-as user, and the branch prefix.
pub(super) async fn git_env(
    i: &Integrations,
    db: &Db,
    m: &MachineContext,
) -> Result<BTreeMap<String, String>, ApiError> {
    let mut env = BTreeMap::new();
    if i.github.is_none() {
        return Ok(env);
    }
    let Some(app) = i.try_app(db).await? else {
        return Ok(env);
    };
    let settings = store::git_settings(db, m.org_id).await?;
    let bot = (
        app.bot(),
        app.bot_email()
            .unwrap_or_else(|| format!("{}@users.noreply.github.com", app.bot())),
    );
    let linked = store::github_user(db, m.acting_as).await?;
    let author = match settings.author.as_str() {
        "fixed" => (
            settings.author_name.clone().unwrap_or_default(),
            settings.author_email.clone().unwrap_or_default(),
        ),
        "user" => match &linked {
            Some(u) => (u.commit_name().to_owned(), u.commit_email().to_owned()),
            None => bot.clone(),
        },
        _ => bot.clone(),
    };
    let committer = if settings.committer == "author" {
        author.clone()
    } else {
        bot
    };
    let trailers: Vec<String> = settings
        .trailers
        .iter()
        .map(|t| {
            t.replace("{user.name}", &author.0)
                .replace(
                    "{user.github_email}",
                    linked.as_ref().map_or(&author.1[..], |u| u.commit_email()),
                )
                .replace("{machine.name}", &m.name)
                .replace(
                    "{thread.id}",
                    &m.thread_id.map(|t| t.to_string()).unwrap_or_default(),
                )
        })
        .collect();
    env.insert("GIT_AUTHOR_NAME".into(), author.0);
    env.insert("GIT_AUTHOR_EMAIL".into(), author.1);
    env.insert("GIT_COMMITTER_NAME".into(), committer.0);
    env.insert("GIT_COMMITTER_EMAIL".into(), committer.1);
    env.insert("ANASTRO_GIT_BRANCH_PREFIX".into(), settings.branch_prefix);
    env.insert("ANASTRO_GIT_SIGNING".into(), settings.signing);
    env.insert(
        "ANASTRO_GIT_SLUG".into(),
        m.thread_id
            .map(|id| id.to_string())
            .unwrap_or_else(|| m.id.to_string()),
    );
    env.insert(
        "ANASTRO_GIT_ENFORCE_BRANCH_PREFIX".into(),
        i.enforce_branch_prefix.to_string(),
    );
    if !trailers.is_empty() {
        env.insert("ANASTRO_GIT_TRAILERS".into(), trailers.join("\n"));
    }
    Ok(env)
}

/// The acting-as user's own access on GitHub (`require_user_access`), with
/// their token refreshed if it expired.
async fn user_access(
    i: &Integrations,
    db: &Db,
    app: &LoadedApp,
    user: Uuid,
    owner: &str,
    name: &str,
) -> Result<Option<gh::RepoPermissions>, ApiError> {
    let Some(token) = fresh_user_token(i, db, app, user).await? else {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "this cluster checks your own GitHub access before minting: link your GitHub account",
        ));
    };
    i.github()?
        .api
        .repo_permissions(&token, owner, name)
        .await
        .map_err(github_error)
}

/// A user's own GitHub token and login, refreshed if it expired; None when
/// they haven't linked an account.
pub(super) async fn user_token_and_login(
    i: &Integrations,
    db: &Db,
    app: &LoadedApp,
    user: Uuid,
) -> Result<Option<(String, String)>, ApiError> {
    let Some(row) = store::github_user(db, user).await? else {
        return Ok(None);
    };
    Ok(fresh_user_token(i, db, app, user)
        .await?
        .map(|t| (t, row.login)))
}

async fn fresh_user_token(
    i: &Integrations,
    db: &Db,
    app: &LoadedApp,
    user: Uuid,
) -> Result<Option<String>, ApiError> {
    let forbidden = |m: &str| ApiError::new(StatusCode::FORBIDDEN, m);
    let Some(row) = store::github_user(db, user).await? else {
        return Ok(None);
    };
    let api = &i.github()?.api;
    let mut token: UserToken =
        i.open_cluster(&user_context(user), &row.wrapped_dek, &row.ciphertext)?;
    let stale = token
        .expires_at
        .is_some_and(|t| t <= now() + time::Duration::minutes(1));
    if stale {
        let (Some(refresh), Some(client_id), Some(secret)) = (
            &token.refresh_token,
            &app.row.client_id,
            &app.secrets.client_secret,
        ) else {
            return Err(forbidden(
                "your GitHub link expired: link your GitHub account again",
            ));
        };
        token = api
            .refresh_user_token(client_id, secret, refresh)
            .await
            .map_err(|_| forbidden("your GitHub link expired: link your GitHub account again"))?;
        store::update_github_token(db, user, &i.seal_cluster(&user_context(user), &token)).await?;
    }
    Ok(Some(token.access_token))
}

/// Who holds a token [`mint`] makes.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Holder {
    /// The machine, through its git credential helper: contents only, and
    /// read-only while the branch prefix is enforced.
    Guest,
    /// `apid`'s git broker, pushing or committing for the machine.
    Broker,
    /// `apid`'s GitHub API proxy, for the machine's `gh`: pull requests and
    /// issues as far as the installation allows, contents read-only.
    Api,
}

/// An installation token for the machine, for one repository of its project
/// (§19.3): read-write when the project grants write and the acting-as user
/// is at least an editor, else read-only.
pub(super) async fn mint(
    i: &Integrations,
    db: &Db,
    m: &MachineContext,
    host: &str,
    path: Option<&str>,
    holder: Holder,
) -> Result<anastro_agent_proto::secrets::GitCredential, ApiError> {
    let settings = i.github()?;
    if i.enforce_branch_prefix {
        revoke_guest_writes(i, db).await?;
    }
    let forbidden = |m: String| ApiError::new(StatusCode::FORBIDDEN, m);
    let web_host = settings
        .api
        .web_url
        .split("://")
        .nth(1)
        .unwrap_or("github.com");
    if !host.eq_ignore_ascii_case(web_host) && !host.eq_ignore_ascii_case("github.com") {
        return Err(forbidden(format!("Anastro has no credentials for {host}")));
    }
    let (owner, name) = path.and_then(gh::parse_repo).ok_or_else(|| {
        ApiError::new(
            StatusCode::BAD_REQUEST,
            "no repository in the request: set credential.useHttpPath = true",
        )
    })?;
    let full = format!("{owner}/{name}");
    let repo = store::usable_repo(db, m.project_id, &full)
        .await?
        .ok_or_else(|| {
            forbidden(format!(
                "{full} isn't one of project {}'s repositories",
                m.project_name
            ))
        })?;
    let rank = store::project_rank(db, m.acting_as, m.project_id).await?;
    if rank == 0 {
        return Err(forbidden(
            "the machine's acting-as user is no longer a member of its project".into(),
        ));
    }
    let mut access = if repo.write && rank >= 2 {
        Access::Write
    } else {
        Access::Read
    };
    let app = i.app(db).await?;
    if settings.require_user_access {
        match user_access(i, db, &app, m.acting_as, &owner, &name).await? {
            Some(p) if p.push => {}
            Some(p) if p.pull => access = Access::Read,
            _ => {
                return Err(forbidden(format!(
                    "the acting-as user can't access {full} on GitHub themselves"
                )));
            }
        }
    }
    // Raw credentials cannot bypass the host's push policy. The broker keeps
    // contents-write tokens outside the guest when enforcement is on, and the
    // API proxy never needs them: pushes go through git.
    let contents = match holder {
        Holder::Guest if i.enforce_branch_prefix => "read",
        Holder::Api => "read",
        _ => access.as_str(),
    };
    let mut permissions = serde_json::json!({"contents":contents,"metadata":"read"});
    if holder == Holder::Api {
        permissions["pull_requests"] = serde_json::json!(access.as_str());
        // Asking for more than the installation has accepted fails the whole
        // token, so issues only as far as it has.
        match store::installation_permission(db, repo.installation_id, "issues")
            .await?
            .as_deref()
        {
            Some("write") if access == Access::Write => permissions["issues"] = "write".into(),
            Some(_) => permissions["issues"] = "read".into(),
            None => {}
        }
    }
    let token = settings
        .api
        .installation_token_with(&app.key, repo.installation_id as u64, &name, permissions)
        .await
        .map_err(github_error)?;
    let id = Uuid::now_v7();
    store::record_token(
        db,
        &store::NewToken {
            id,
            machine: m.id,
            project: m.project_id,
            org: m.org_id,
            thread: m.thread_id,
            acting_as: m.acting_as,
            repo: full.clone(),
            write: access == Access::Write,
            guest_write: contents == "write" && holder == Holder::Guest,
            installation: repo.installation_id,
            sealed: i.seal(m.org_id, &format!("git_token:{id}"), &token.token),
            expires_at: token.expires_at,
        },
    )
    .await?;
    tracing::info!(machine = %m.id, repo = full, access = access.as_str(), "minted a git credential");
    Ok(anastro_agent_proto::secrets::GitCredential {
        username: "x-access-token".into(),
        password: token.token,
        expires_at: token.expires_at,
    })
}

async fn revoke_guest_writes(i: &Integrations, db: &Db) -> Result<(), ApiError> {
    for row in store::guest_write_tokens(db).await? {
        let token: String = i.open(
            row.org_id,
            &format!("git_token:{}", row.id),
            &row.wrapped_dek,
            &row.ciphertext,
        )?;
        i.github()?
            .api
            .revoke_token(&token)
            .await
            .map_err(github_error)?;
        store::mark_revoked(db, row.id).await?;
    }
    Ok(())
}

/// Revoke on GitHub the unexpired tokens whose access is gone (§19.3).
pub(super) async fn revoke_lost(i: &Arc<Integrations>, db: &Db) -> Result<(), ApiError> {
    if i.enforce_branch_prefix {
        revoke_guest_writes(i, db).await?;
    }
    let api = &i.github()?.api;
    for t in store::tokens_to_revoke(db).await? {
        let token: String = i.open(
            t.org_id,
            &format!("git_token:{}", t.id),
            &t.wrapped_dek,
            &t.ciphertext,
        )?;
        match api.revoke_token(&token).await {
            Ok(()) => {
                store::mark_revoked(db, t.id).await?;
                tracing::info!(machine = %t.machine_id, repo = t.repo, "revoked a git credential");
            }
            Err(e) => {
                tracing::warn!(machine = %t.machine_id, repo = t.repo, error = %e, "revoking a git credential")
            }
        }
    }
    Ok(())
}
