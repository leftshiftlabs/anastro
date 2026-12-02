//! Linking, re-authenticating and removing inference accounts (§17.2), and
//! personal gateway tokens. Org owners and admins manage accounts; every
//! member sees them.

use std::sync::Arc;

use anastro_api_types::Problem;
use anastro_api_types::inference::{
    CreateToken, GatewayToken, InferenceAccount, InferenceLogin, IssuedToken, LinkAccount,
    LinkOutcome, LoginCode, LoginStatus, Reauth, TestAccount, TestResult, UpdateAccount,
};
use anastro_db::Db;
use anastro_db::inference::{self as store, Account, Login, NewAccount, Profile};
use anastro_inference::claude::{self, Pkce};
use anastro_inference::codex::{self, CodexTokens, DeviceCode, LoginError, Poll};
use anastro_inference::provider;
use anastro_inference::{AccountKind, Claims, Credential, Meter, TokenKind};
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::{Extension, Json};
use futures::StreamExt;
use serde::Deserialize;
use time::OffsetDateTime;
use utoipa::IntoParams;
use utoipa_axum::{router::OpenApiRouter, routes};
use uuid::Uuid;

use super::gateway::shared;
use super::{Inference, Refused, account_view, kind_of};
use crate::auth::Principal;
use crate::{ApiError, AppState};

pub fn router() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(list_accounts, link_account))
        .routes(routes!(get_account, update_account, remove_account))
        .routes(routes!(reauth_account))
        .routes(routes!(test_account))
        .routes(routes!(set_default_account))
        .routes(routes!(get_login))
        .routes(routes!(login_code))
        .routes(routes!(list_tokens, create_token))
        .routes(routes!(revoke_token))
}

pub(super) fn user_of(principal: &Principal) -> Result<Uuid, ApiError> {
    match principal {
        Principal::User { id, .. } => Ok(*id),
        _ => Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "only users manage inference accounts",
        )),
    }
}

fn manager(role: &str) -> bool {
    matches!(role, "owner" | "admin")
}

fn not_manager() -> ApiError {
    ApiError::new(
        StatusCode::FORBIDDEN,
        "org owners and admins manage inference accounts",
    )
}

/// An account in one of the caller's orgs, with their role there. Accounts
/// in other orgs are reported missing.
pub(super) async fn account_for(
    db: &Db,
    user: Uuid,
    id: Uuid,
) -> Result<(Account, String), ApiError> {
    let missing = || ApiError::new(StatusCode::NOT_FOUND, "no such inference account");
    let account = store::get_account(db, id).await?.ok_or_else(missing)?;
    let role = store::org_role(db, account.org_id, user)
        .await?
        .ok_or_else(missing)?;
    Ok((account, role))
}

pub(super) async fn managed(db: &Db, user: Uuid, id: Uuid) -> Result<Account, ApiError> {
    let (account, role) = account_for(db, user, id).await?;
    if !manager(&role) {
        return Err(not_manager());
    }
    Ok(account)
}

async fn org_for(db: &Db, user: Uuid, org: Option<&str>) -> Result<(Uuid, String), ApiError> {
    store::resolve_org(db, user, org).await?.ok_or_else(|| {
        ApiError::new(
            StatusCode::NOT_FOUND,
            match org {
                Some(_) => "no such org, or you're not in it",
                None => "you're in several orgs (or none): name one with org",
            },
        )
    })
}

#[derive(Debug, Deserialize, IntoParams)]
struct ListQuery {
    /// Org ID or name; default: every org you're in.
    org: Option<String>,
}

/// The inference accounts of your orgs, without credentials.
#[utoipa::path(
    get,
    path = "/v1/inference/accounts",
    tag = "inference",
    operation_id = "list_inference_accounts",
    extensions(("x-roles" = json!(["authenticated"]))),
    params(ListQuery),
    responses(
        (status = 200, body = Vec<InferenceAccount>),
        (status = 404, body = Problem),
    )
)]
async fn list_accounts(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Query(q): Query<ListQuery>,
) -> Result<Json<Vec<InferenceAccount>>, ApiError> {
    let (_, db) = shared(&state)?;
    let user = user_of(&principal)?;
    let orgs = match q.org {
        Some(org) => vec![org_for(&db, user, Some(&org)).await?.0],
        None => store::user_orgs(&db, user).await?,
    };
    let accounts = store::list_accounts(&db, &orgs).await?;
    Ok(Json(accounts.into_iter().map(account_view).collect()))
}

fn check_label(label: &str) -> Result<String, ApiError> {
    let label = label.trim();
    if label.is_empty() || label.chars().count() > 64 || label.chars().any(char::is_control) {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "label must be 1-64 printable characters",
        ));
    }
    Ok(label.to_owned())
}

fn check_key(key: Option<&str>) -> Result<String, ApiError> {
    match key.map(str::trim) {
        Some(k) if !k.is_empty() && !k.chars().any(char::is_control) => Ok(k.to_owned()),
        _ => Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "api_key is required for API-key accounts",
        )),
    }
}

fn claude_credential(token: Option<&str>) -> Result<Credential, ApiError> {
    let token = token
        .map(str::trim)
        .filter(|t| {
            t.starts_with("sk-ant-oat01-")
                && t.len() > 32
                && t.bytes().all(|b| b.is_ascii_graphic())
        })
        .ok_or_else(|| {
            ApiError::new(
                StatusCode::BAD_REQUEST,
                "claude_token must be a subscription token from claude setup-token",
            )
        })?;
    Ok(Credential::ClaudeCode {
        token: token.to_owned(),
    })
}

fn check_base_url(inf: &Inference, url: &str) -> Result<String, ApiError> {
    super::reach::base_url(url, inf.allow_http_base_urls)
        .map_err(|e| ApiError::new(StatusCode::BAD_REQUEST, e.to_string()))
}

fn default_label(kind: AccountKind) -> &'static str {
    match kind {
        AccountKind::CodexOauth => "ChatGPT",
        AccountKind::OpenaiApiKey => "OpenAI",
        AccountKind::AnthropicApiKey => "Anthropic",
        AccountKind::ClaudeCode => "Claude Code",
        AccountKind::Antigravity => "Antigravity",
    }
}

fn profile_of(tokens: &CodexTokens) -> Profile {
    let claims = codex::id_claims(&tokens.id_token);
    Profile {
        plan: claims.plan,
        provider_account: tokens.account_id.clone(),
        email: claims.email,
    }
}

fn import(auth: &serde_json::Value) -> Result<CodexTokens, ApiError> {
    CodexTokens::import(auth).map_err(|e| ApiError::new(StatusCode::BAD_REQUEST, e))
}

/// Link an account to an org (§17.2). API keys and imported Codex logins link
/// at once (201); a Codex device-code login starts (202) and links once the
/// code is entered.
#[utoipa::path(
    post,
    path = "/v1/inference/accounts",
    tag = "inference",
    operation_id = "link_inference_account",
    extensions(("x-roles" = json!(["authenticated"]))),
    request_body = LinkAccount,
    responses(
        (status = 201, description = "Linked", body = LinkOutcome),
        (status = 202, description = "Waiting for the device code", body = LinkOutcome),
        (status = 400, body = Problem),
        (status = 403, body = Problem),
        (status = 404, body = Problem),
    )
)]
async fn link_account(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Json(req): Json<LinkAccount>,
) -> Result<(StatusCode, Json<LinkOutcome>), ApiError> {
    let (inf, db) = shared(&state)?;
    let user = user_of(&principal)?;
    let (org, role) = org_for(&db, user, req.org.as_deref()).await?;
    if !manager(&role) {
        return Err(not_manager());
    }
    let kind: AccountKind = req
        .kind
        .parse()
        .map_err(|e: String| ApiError::new(StatusCode::BAD_REQUEST, e))?;
    if !inf.kinds.is_empty() && !inf.kinds.contains(&kind) {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            format!("this cluster doesn't take {kind} accounts (inference.account_kinds)"),
        ));
    }
    let label = check_label(req.label.as_deref().unwrap_or(default_label(kind)))?;
    if req.daily_token_budget.is_some_and(|b| b <= 0) {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "daily_token_budget must be positive",
        ));
    }
    let new = |profile: Profile, base_url: Option<String>| NewAccount {
        org,
        kind: kind.to_string(),
        label: label.clone(),
        base_url,
        plan: profile.plan,
        provider_account: profile.provider_account,
        email: profile.email,
        daily_token_budget: req.daily_token_budget,
        linked_by: Some(user),
    };
    let (profile, base_url, cred) = match kind {
        AccountKind::Antigravity => {
            if req.api_key.is_some()
                || req.base_url.is_some()
                || req.codex_auth.is_some()
                || req.claude_token.is_some()
            {
                return Err(ApiError::new(
                    StatusCode::BAD_REQUEST,
                    "antigravity accounts sign in with Google; they take no credentials",
                ));
            }
            let login = start_antigravity_login(&inf, &db, org, None, &label, user).await?;
            return Ok((StatusCode::ACCEPTED, Json(LinkOutcome::Pending { login })));
        }
        AccountKind::ClaudeCode => {
            if inf.agents.is_none() {
                return Err(ApiError::new(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "Claude Code needs the agents sidecar",
                ));
            }
            if req.api_key.is_some() || req.base_url.is_some() || req.codex_auth.is_some() {
                return Err(ApiError::new(
                    StatusCode::BAD_REQUEST,
                    "claude-code accounts take only claude_token credentials",
                ));
            }
            if req.claude_token.is_none() {
                let login = start_claude_login(&inf, &db, org, None, &label, user).await?;
                return Ok((StatusCode::ACCEPTED, Json(LinkOutcome::Pending { login })));
            }
            (
                Profile::default(),
                None,
                claude_credential(req.claude_token.as_deref())?,
            )
        }
        AccountKind::OpenaiApiKey | AccountKind::AnthropicApiKey => {
            let key = check_key(req.api_key.as_deref())?;
            let base = req
                .base_url
                .as_deref()
                .map(|u| check_base_url(&inf, u))
                .transpose()?;
            (Profile::default(), base, Credential::ApiKey { key })
        }
        AccountKind::CodexOauth => {
            if req.api_key.is_some() || req.base_url.is_some() {
                return Err(ApiError::new(
                    StatusCode::BAD_REQUEST,
                    "codex-oauth accounts take no api_key or base_url",
                ));
            }
            let Some(auth) = &req.codex_auth else {
                let login = start_login(&inf, &db, org, None, &label, user).await?;
                return Ok((StatusCode::ACCEPTED, Json(LinkOutcome::Pending { login })));
            };
            let tokens = import(auth)?;
            (profile_of(&tokens), None, Credential::Codex(tokens))
        }
    };
    let account = store::create_account(&db, new(profile, base_url), |id, v| {
        inf.seal(org, id, v, &cred)
    })
    .await?;
    Ok((
        StatusCode::CREATED,
        Json(LinkOutcome::Linked {
            account: account_view(account),
        }),
    ))
}

fn login_view(inf: &Inference, l: Login) -> InferenceLogin {
    InferenceLogin {
        id: l.id,
        org: l.org_id,
        account: l.account_id,
        kind: l.kind,
        label: l.label,
        status: match l.status.as_str() {
            "linked" => LoginStatus::Linked,
            "expired" => LoginStatus::Expired,
            "failed" => LoginStatus::Failed,
            _ => LoginStatus::Pending,
        },
        verification_uri: l
            .verification_uri
            .unwrap_or_else(|| inf.codex.verification_uri()),
        user_code: l.user_code,
        expires_at: l.expires_at,
        detail: l.detail,
    }
}

/// Ask the issuer for a device code and poll for it from this node, until
/// it's entered or expires (§17.2). The code stays in this node's memory.
async fn start_login(
    inf: &Arc<Inference>,
    db: &Db,
    org: Uuid,
    account: Option<Uuid>,
    label: &str,
    user: Uuid,
) -> Result<InferenceLogin, ApiError> {
    let code = codex::start_device_login(&inf.http, &inf.codex)
        .await
        .map_err(|e| ApiError::new(StatusCode::BAD_GATEWAY, e.to_string()))?;
    let expires_at =
        OffsetDateTime::now_utc() + time::Duration::seconds(inf.codex.login_ttl_seconds as i64);
    let login = store::create_login(
        db,
        org,
        account,
        AccountKind::CodexOauth.as_str(),
        label,
        &code.user_code,
        user,
        expires_at,
        None,
    )
    .await?;
    tokio::spawn(poll_login(inf.clone(), db.clone(), login.clone(), code));
    Ok(login_view(inf, login))
}

async fn poll_login(inf: Arc<Inference>, db: Db, login: Login, code: DeviceCode) {
    let outcome = loop {
        if OffsetDateTime::now_utc() >= login.expires_at {
            break Err((
                "expired",
                "the code wasn't entered in time. If it was, device code login may be off: \
                 turn it on in ChatGPT → Settings → Security (a managed workspace's admin may \
                 need to allow it), then try again"
                    .to_owned(),
            ));
        }
        tokio::time::sleep(code.interval).await;
        match codex::poll_device_login(&inf.http, &inf.codex, &code).await {
            Ok(Poll::Pending) => {}
            Ok(Poll::Approved(tokens)) => break Ok(tokens),
            Err(LoginError::Transport(e)) => {
                tracing::warn!(login = %login.id, error = e, "polling a device code");
            }
            Err(e @ LoginError::Refused(_)) => break Err(("failed", e.to_string())),
        }
    };
    let result = match outcome {
        Ok(tokens) => link_login(&inf, &db, &login, tokens).await,
        Err((status, detail)) => store::finish_login(&db, login.id, status, Some(&detail), None)
            .await
            .map(drop),
    };
    if let Err(e) = result {
        tracing::error!(login = %login.id, error = %e, "finishing a device code login");
    }
}

async fn link_login(
    inf: &Inference,
    db: &Db,
    login: &Login,
    tokens: CodexTokens,
) -> Result<(), sqlx::Error> {
    link_credential(
        inf,
        db,
        login,
        profile_of(&tokens),
        Credential::Codex(tokens),
    )
    .await
}

async fn link_credential(
    inf: &Inference,
    db: &Db,
    login: &Login,
    profile: Profile,
    cred: Credential,
) -> Result<(), sqlx::Error> {
    let org = login.org_id;
    let account = match login.account_id {
        Some(id) => store::reauth_account(db, id, profile, login.started_by, |v| {
            inf.seal(org, id, v, &cred)
        })
        .await?
        .map(|a| a.id),
        None => Some(
            store::create_account(
                db,
                NewAccount {
                    org,
                    kind: login.kind.clone(),
                    label: login.label.clone(),
                    plan: profile.plan,
                    provider_account: profile.provider_account,
                    email: profile.email,
                    linked_by: login.started_by,
                    ..Default::default()
                },
                |id, v| inf.seal(org, id, v, &cred),
            )
            .await?
            .id,
        ),
    };
    match account {
        Some(id) => {
            tracing::info!(login = %login.id, account = %id, kind = %login.kind, "linked a login");
            store::finish_login(db, login.id, "linked", None, Some(id)).await
        }
        None => {
            store::finish_login(
                db,
                login.id,
                "failed",
                Some("the account was removed while waiting"),
                None,
            )
            .await
        }
    }
}

/// Start a Claude sign-in (§17.2): a link with this node's PKCE challenge.
/// The code Claude's page then shows comes back through
/// `POST /v1/inference/logins/{id}/code` on any node; this node, which holds
/// the verifier, trades it for tokens.
async fn start_claude_login(
    inf: &Arc<Inference>,
    db: &Db,
    org: Uuid,
    account: Option<Uuid>,
    label: &str,
    user: Uuid,
) -> Result<InferenceLogin, ApiError> {
    if inf.agents.is_none() {
        return Err(ApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "Claude Code needs the agents sidecar",
        ));
    }
    let pkce = Pkce::generate();
    let url = claude::authorize_url(&inf.claude, &pkce);
    let expires_at =
        OffsetDateTime::now_utc() + time::Duration::seconds(inf.claude.login_ttl_seconds as i64);
    let login = store::create_login(
        db,
        org,
        account,
        AccountKind::ClaudeCode.as_str(),
        label,
        "",
        user,
        expires_at,
        Some(&url),
    )
    .await?;
    tokio::spawn(wait_claude_login(
        inf.clone(),
        db.clone(),
        login.clone(),
        pkce,
    ));
    Ok(login_view(inf, login))
}

async fn wait_claude_login(inf: Arc<Inference>, db: Db, login: Login, pkce: Pkce) {
    let outcome = loop {
        if OffsetDateTime::now_utc() >= login.expires_at {
            break Err((
                "expired",
                "the code from Claude's page wasn't entered in time".to_owned(),
            ));
        }
        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
        let pasted = match store::take_login_code(&db, login.id).await {
            Ok(Some(code)) => code,
            Ok(None) => continue,
            Err(e) => {
                tracing::warn!(login = %login.id, error = %e, "reading a Claude sign-in");
                continue;
            }
        };
        let tokens = match claude::pasted_code(&pasted, &pkce) {
            Ok(code) => claude::exchange(&inf.http, &inf.claude, &code, &pkce).await,
            Err(e) => Err(e),
        };
        match tokens {
            Ok(tokens) => break Ok(tokens),
            Err(e) => break Err(("failed", e.to_string())),
        }
    };
    let result = match outcome {
        Ok(tokens) => {
            let profile = Profile {
                plan: claude::plan(&inf.http, &inf.claude, &tokens).await,
                provider_account: tokens.account_uuid.clone(),
                email: tokens.email.clone(),
            };
            link_credential(&inf, &db, &login, profile, Credential::ClaudeOauth(tokens)).await
        }
        Err((status, detail)) => store::finish_login(&db, login.id, status, Some(&detail), None)
            .await
            .map(drop),
    };
    if let Err(e) = result {
        tracing::error!(login = %login.id, error = %e, "finishing a Claude sign-in");
    }
}

/// How long an Antigravity sign-in waits for its code.
const ANTIGRAVITY_LOGIN_TTL: time::Duration = time::Duration::minutes(15);

/// Start Antigravity's own sign-in (`agy --login`) in this node's agents sidecar
/// (§17.2). Its Google link goes to the user; the code Antigravity's page then
/// shows comes back through `POST /v1/inference/logins/{id}/code` on any node,
/// and this node hands it to the waiting process.
async fn start_antigravity_login(
    inf: &Arc<Inference>,
    db: &Db,
    org: Uuid,
    account: Option<Uuid>,
    label: &str,
    user: Uuid,
) -> Result<InferenceLogin, ApiError> {
    let sidecar = inf.agents.clone().ok_or_else(|| {
        ApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "Antigravity needs the agents sidecar",
        )
    })?;
    let started = sidecar
        .antigravity_login()
        .await
        .map_err(|e| ApiError::new(StatusCode::BAD_GATEWAY, e.to_string()))?;
    let (Some(handle), Some(url)) = (started["id"].as_str(), started["url"].as_str()) else {
        return Err(ApiError::new(
            StatusCode::BAD_GATEWAY,
            "the agents sidecar started no Antigravity sign-in",
        ));
    };
    let expires_at = OffsetDateTime::now_utc() + ANTIGRAVITY_LOGIN_TTL;
    let login = store::create_login(
        db,
        org,
        account,
        AccountKind::Antigravity.as_str(),
        label,
        "",
        user,
        expires_at,
        Some(url),
    )
    .await?;
    tokio::spawn(wait_antigravity_login(
        inf.clone(),
        db.clone(),
        sidecar,
        login.clone(),
        handle.to_owned(),
    ));
    Ok(login_view(inf, login))
}

async fn wait_antigravity_login(
    inf: Arc<Inference>,
    db: Db,
    sidecar: anastro_agents_client::Client,
    login: Login,
    handle: String,
) {
    let outcome = loop {
        if OffsetDateTime::now_utc() >= login.expires_at {
            let _ = sidecar.antigravity_login_cancel(&handle).await;
            break Err((
                "expired",
                "the code from Antigravity's page wasn't entered in time".to_owned(),
            ));
        }
        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
        let code = match store::take_login_code(&db, login.id).await {
            Ok(Some(code)) => code,
            Ok(None) => continue,
            Err(e) => {
                tracing::warn!(login = %login.id, error = %e, "reading an Antigravity sign-in");
                continue;
            }
        };
        match sidecar.antigravity_login_code(&handle, &code).await {
            Ok(v) => match v["credential"].as_str() {
                Some(token) => {
                    break Ok((
                        Profile {
                            plan: v["plan"].as_str().map(str::to_owned),
                            email: v["email"].as_str().map(str::to_owned),
                            ..Default::default()
                        },
                        Credential::Antigravity {
                            token: token.to_owned(),
                        },
                    ));
                }
                None => break Err(("failed", "Antigravity returned no sign-in".to_owned())),
            },
            Err(anastro_agents_client::Error::Status {
                problem: Some(p), ..
            }) => {
                break Err((
                    "failed",
                    p.detail
                        .unwrap_or_else(|| "Antigravity couldn't sign in".into()),
                ));
            }
            Err(e) => break Err(("failed", e.to_string())),
        }
    };
    let result = match outcome {
        Ok((profile, cred)) => link_credential(&inf, &db, &login, profile, cred).await,
        Err((status, detail)) => store::finish_login(&db, login.id, status, Some(&detail), None)
            .await
            .map(drop),
    };
    if let Err(e) = result {
        tracing::error!(login = %login.id, error = %e, "finishing an Antigravity sign-in");
    }
}

/// The code Claude's or Antigravity's page showed after signing in (or that
/// page's address), for a pending `claude-code` or `antigravity` login. Only
/// who started it may.
#[utoipa::path(
    post,
    path = "/v1/inference/logins/{id}/code",
    tag = "inference",
    operation_id = "enter_inference_login_code",
    extensions(("x-roles" = json!(["authenticated"]))),
    params(("id" = Uuid, Path)),
    request_body = LoginCode,
    responses(
        (status = 202, description = "Handed to the sign-in; poll the login", body = InferenceLogin),
        (status = 400, body = Problem),
        (status = 404, body = Problem),
        (status = 409, body = Problem),
    )
)]
async fn login_code(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Path(id): Path<Uuid>,
    Json(req): Json<LoginCode>,
) -> Result<(StatusCode, Json<InferenceLogin>), ApiError> {
    let (inf, db) = shared(&state)?;
    let user = user_of(&principal)?;
    let missing = || ApiError::new(StatusCode::NOT_FOUND, "no such login");
    let login = store::get_login(&db, id).await?.ok_or_else(missing)?;
    if login.started_by != Some(user) {
        return Err(missing());
    }
    let page = match login.kind.parse::<AccountKind>() {
        Ok(AccountKind::Antigravity) => "Antigravity's",
        Ok(AccountKind::ClaudeCode) => "Claude's",
        _ => {
            return Err(ApiError::new(
                StatusCode::BAD_REQUEST,
                "only Claude and Antigravity sign-ins take a code",
            ));
        }
    };
    let code = req.code.trim();
    if code.is_empty() || code.len() > 4096 || !code.bytes().all(|b| b.is_ascii_graphic()) {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            format!("paste the code from {page} page, or that page's whole address"),
        ));
    }
    if !store::set_login_code(&db, id, code).await? {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "this sign-in has finished or expired; start again",
        ));
    }
    Ok((StatusCode::ACCEPTED, Json(login_view(&inf, login))))
}

/// A device-code login's progress.
#[utoipa::path(
    get,
    path = "/v1/inference/logins/{id}",
    tag = "inference",
    operation_id = "get_inference_login",
    extensions(("x-roles" = json!(["authenticated"]))),
    params(("id" = Uuid, Path)),
    responses(
        (status = 200, body = InferenceLogin),
        (status = 404, body = Problem),
    )
)]
async fn get_login(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Path(id): Path<Uuid>,
) -> Result<Json<InferenceLogin>, ApiError> {
    let (inf, db) = shared(&state)?;
    let user = user_of(&principal)?;
    let missing = || ApiError::new(StatusCode::NOT_FOUND, "no such login");
    let login = store::get_login(&db, id).await?.ok_or_else(missing)?;
    store::org_role(&db, login.org_id, user)
        .await?
        .ok_or_else(missing)?;
    Ok(Json(login_view(&inf, login)))
}

#[utoipa::path(
    get,
    path = "/v1/inference/accounts/{id}",
    tag = "inference",
    operation_id = "get_inference_account",
    extensions(("x-roles" = json!(["authenticated"]))),
    params(("id" = Uuid, Path)),
    responses(
        (status = 200, body = InferenceAccount),
        (status = 404, body = Problem),
    )
)]
async fn get_account(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Path(id): Path<Uuid>,
) -> Result<Json<InferenceAccount>, ApiError> {
    let (_, db) = shared(&state)?;
    let (account, _) = account_for(&db, user_of(&principal)?, id).await?;
    Ok(Json(account_view(account)))
}

/// Rename an account, or set its daily token budget.
#[utoipa::path(
    patch,
    path = "/v1/inference/accounts/{id}",
    tag = "inference",
    operation_id = "update_inference_account",
    extensions(("x-roles" = json!(["authenticated"]))),
    params(("id" = Uuid, Path)),
    request_body = UpdateAccount,
    responses(
        (status = 200, body = InferenceAccount),
        (status = 400, body = Problem),
        (status = 403, body = Problem),
        (status = 404, body = Problem),
    )
)]
async fn update_account(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Path(id): Path<Uuid>,
    Json(req): Json<UpdateAccount>,
) -> Result<Json<InferenceAccount>, ApiError> {
    let (_, db) = shared(&state)?;
    managed(&db, user_of(&principal)?, id).await?;
    let label = req.label.as_deref().map(check_label).transpose()?;
    let budget = match req.daily_token_budget {
        Some(b) if b < 0 => {
            return Err(ApiError::new(
                StatusCode::BAD_REQUEST,
                "daily_token_budget can't be negative",
            ));
        }
        Some(0) => Some(None),
        Some(b) => Some(Some(b)),
        None => None,
    };
    let account = store::update_account(&db, id, label.as_deref(), budget)
        .await?
        .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "no such inference account"))?;
    Ok(Json(account_view(account)))
}

/// Remove an account: its credentials are deleted. Codex logins aren't
/// revoked at OpenAI; sign out of other sessions there to end them.
#[utoipa::path(
    delete,
    path = "/v1/inference/accounts/{id}",
    tag = "inference",
    operation_id = "remove_inference_account",
    extensions(("x-roles" = json!(["authenticated"]))),
    params(("id" = Uuid, Path)),
    responses(
        (status = 204, description = "Removed"),
        (status = 403, body = Problem),
        (status = 404, body = Problem),
    )
)]
async fn remove_account(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Path(id): Path<Uuid>,
) -> Result<StatusCode, ApiError> {
    let (inf, db) = shared(&state)?;
    let user = user_of(&principal)?;
    managed(&db, user, id).await?;
    store::remove_account(&db, id, Some(user)).await?;
    inf.cache.lock().expect("cache lock").remove(&id);
    Ok(StatusCode::NO_CONTENT)
}

/// Replace an account's credentials, keeping its ID and the threads using it:
/// a new API key, an imported Codex login, or a new device code.
#[utoipa::path(
    post,
    path = "/v1/inference/accounts/{id}/reauth",
    tag = "inference",
    operation_id = "reauth_inference_account",
    extensions(("x-roles" = json!(["authenticated"]))),
    params(("id" = Uuid, Path)),
    request_body = Reauth,
    responses(
        (status = 200, description = "Re-authenticated", body = LinkOutcome),
        (status = 202, description = "Waiting for the device code", body = LinkOutcome),
        (status = 400, body = Problem),
        (status = 403, body = Problem),
        (status = 404, body = Problem),
    )
)]
async fn reauth_account(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Path(id): Path<Uuid>,
    Json(req): Json<Reauth>,
) -> Result<(StatusCode, Json<LinkOutcome>), ApiError> {
    let (inf, db) = shared(&state)?;
    let user = user_of(&principal)?;
    let account = managed(&db, user, id).await?;
    let (profile, cred) = match kind_of(&account) {
        AccountKind::Antigravity => {
            let login =
                start_antigravity_login(&inf, &db, account.org_id, Some(id), &account.label, user)
                    .await?;
            return Ok((StatusCode::ACCEPTED, Json(LinkOutcome::Pending { login })));
        }
        AccountKind::ClaudeCode => {
            if req.claude_token.is_none() {
                let login =
                    start_claude_login(&inf, &db, account.org_id, Some(id), &account.label, user)
                        .await?;
                return Ok((StatusCode::ACCEPTED, Json(LinkOutcome::Pending { login })));
            }
            (
                Profile::default(),
                claude_credential(req.claude_token.as_deref())?,
            )
        }
        AccountKind::CodexOauth => {
            let Some(auth) = &req.codex_auth else {
                let login =
                    start_login(&inf, &db, account.org_id, Some(id), &account.label, user).await?;
                return Ok((StatusCode::ACCEPTED, Json(LinkOutcome::Pending { login })));
            };
            let tokens = import(auth)?;
            (profile_of(&tokens), Credential::Codex(tokens))
        }
        _ => {
            let key = check_key(req.api_key.as_deref())?;
            (Profile::default(), Credential::ApiKey { key })
        }
    };
    let org = account.org_id;
    let account = store::reauth_account(&db, id, profile, Some(user), |v| {
        inf.seal(org, id, v, &cred)
    })
    .await?
    .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "no such inference account"))?;
    Ok((
        StatusCode::OK,
        Json(LinkOutcome::Linked {
            account: account_view(account),
        }),
    ))
}

/// Make an account the org's default for new threads.
#[utoipa::path(
    post,
    path = "/v1/inference/accounts/{id}/default",
    tag = "inference",
    operation_id = "set_default_inference_account",
    extensions(("x-roles" = json!(["authenticated"]))),
    params(("id" = Uuid, Path)),
    responses(
        (status = 200, body = InferenceAccount),
        (status = 403, body = Problem),
        (status = 404, body = Problem),
    )
)]
async fn set_default_account(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Path(id): Path<Uuid>,
) -> Result<Json<InferenceAccount>, ApiError> {
    let (_, db) = shared(&state)?;
    managed(&db, user_of(&principal)?, id).await?;
    let account = store::set_default(&db, id)
        .await?
        .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "no such inference account"))?;
    Ok(Json(account_view(account)))
}

/// A tiny streamed request through the account: checks its credential, plan
/// and limits. Not recorded as anyone's usage.
#[utoipa::path(
    post,
    path = "/v1/inference/accounts/{id}/test",
    tag = "inference",
    operation_id = "test_inference_account",
    extensions(("x-roles" = json!(["authenticated"]))),
    params(("id" = Uuid, Path)),
    request_body = TestAccount,
    responses(
        (status = 200, body = TestResult),
        (status = 403, body = Problem),
        (status = 404, body = Problem),
    )
)]
async fn test_account(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Path(id): Path<Uuid>,
    Json(req): Json<TestAccount>,
) -> Result<Json<TestResult>, ApiError> {
    let (inf, db) = shared(&state)?;
    let account = managed(&db, user_of(&principal)?, id).await?;
    let kind = kind_of(&account);
    let model = match req.model {
        Some(m) => m,
        None if kind == AccountKind::CodexOauth => {
            super::gateway::codex_models(&inf, &db, &account)
                .await
                .into_iter()
                .next()
                .map(|(m, _)| m)
                .unwrap_or_else(|| provider::default_test_model(kind, &inf.codex))
        }
        None => provider::default_test_model(kind, &inf.codex),
    };
    let (dialect, body) = provider::test_request(kind, &model);
    let started = std::time::Instant::now();
    let session = Uuid::now_v7().to_string();
    let detail =
        match super::gateway::send(&inf, &db, &account, dialect, body, &[], &session, None).await {
            Err(r) => Some(r.detail),
            Ok((resp, _)) if !resp.status().is_success() => {
                let status = resp.status();
                let body: serde_json::Value = resp.json().await.unwrap_or_default();
                Some(format!(
                    "provider answered {status}: {}",
                    body["error"]["message"].as_str().unwrap_or("no detail")
                ))
            }
            Ok((resp, _)) => {
                let mut meter = Meter::new(dialect, false);
                let mut stream = resp.bytes_stream();
                while let Some(Ok(chunk)) = stream.next().await {
                    meter.feed(&chunk);
                }
                if meter.completed && account.status == "limited" {
                    store::clear_limit(&db, account.id, None).await?;
                }
                match (meter.completed, meter.error) {
                    (true, _) => None,
                    (false, Some(e)) => Some(e),
                    (false, None) => Some("the stream ended before the response completed".into()),
                }
            }
        };
    let account = store::get_account(&db, id)
        .await?
        .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "no such inference account"))?;
    Ok(Json(TestResult {
        ok: detail.is_none(),
        model,
        latency_ms: started.elapsed().as_millis() as u64,
        detail,
        account: account_view(account),
    }))
}

/// Issue a personal gateway token for your own Pi sessions (§17.4), at most
/// `inference.token_ttl.personal_max` long. Shown once.
#[utoipa::path(
    post,
    path = "/v1/inference/tokens",
    tag = "inference",
    operation_id = "create_inference_token",
    extensions(("x-roles" = json!(["authenticated"]))),
    request_body = CreateToken,
    responses(
        (status = 201, body = IssuedToken),
        (status = 400, body = Problem),
        (status = 404, body = Problem),
    )
)]
async fn create_token(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Json(req): Json<CreateToken>,
) -> Result<(StatusCode, Json<IssuedToken>), ApiError> {
    let (inf, db) = shared(&state)?;
    let user = user_of(&principal)?;
    let (org, _) = org_for(&db, user, req.org.as_deref()).await?;
    let max = inf.personal_max.as_secs();
    let ttl = req.ttl_seconds.unwrap_or(max);
    if ttl == 0 || ttl > max {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            format!("ttl_seconds must be between 1 and {max}"),
        ));
    }
    if !req.accounts.is_empty() {
        let theirs = store::list_accounts(&db, &[org]).await?;
        if let Some(a) = req
            .accounts
            .iter()
            .find(|a| !theirs.iter().any(|t| t.id == **a))
        {
            return Err(ApiError::new(
                StatusCode::BAD_REQUEST,
                format!("account {a} isn't in that org"),
            ));
        }
    }
    // Tokens carry whole seconds, and one is refused when its user's
    // `revoked_before` is later than its issue: one minted in the same second
    // as a revocation waits for the next (as machine tokens do).
    let mut tries = 0;
    let now = loop {
        let (clock, revoked) = store::personal_token_clock(&db, user).await?;
        let at = clock.replace_nanosecond(0).expect("0 is valid");
        match revoked {
            Some(r) if r > at && tries == 3 => {
                return Err(ApiError::new(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "your tokens were revoked moments ago; try again",
                ));
            }
            Some(r) if r > at => {
                tries += 1;
                let wait = at + time::Duration::seconds(1) - clock;
                tokio::time::sleep(
                    std::time::Duration::try_from(wait).unwrap_or_default()
                        + std::time::Duration::from_millis(5),
                )
                .await;
            }
            _ => break at,
        }
    };
    let expires_at = now + time::Duration::seconds(ttl as i64);
    let id = Uuid::now_v7();
    let token = inf.signer.mint(&Claims {
        kind: TokenKind::Personal,
        id,
        org,
        acting_as: user,
        project: None,
        thread: None,
        machine: None,
        accounts: req.accounts,
        models: req.models,
        iat: now.unix_timestamp(),
        exp: expires_at.unix_timestamp(),
    });
    store::insert_token(&db, id, user, org, now, expires_at).await?;
    Ok((
        StatusCode::CREATED,
        Json(IssuedToken {
            id,
            org,
            token,
            expires_at,
        }),
    ))
}

/// Your personal gateway tokens that haven't expired.
#[utoipa::path(
    get,
    path = "/v1/inference/tokens",
    tag = "inference",
    operation_id = "list_inference_tokens",
    extensions(("x-roles" = json!(["authenticated"]))),
    responses((status = 200, body = Vec<GatewayToken>))
)]
async fn list_tokens(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
) -> Result<Json<Vec<GatewayToken>>, ApiError> {
    let (_, db) = shared(&state)?;
    let tokens = store::list_tokens(&db, user_of(&principal)?).await?;
    Ok(Json(
        tokens
            .into_iter()
            .map(|t| GatewayToken {
                id: t.id,
                org: t.org_id,
                issued_at: t.issued_at,
                expires_at: t.expires_at,
                revoked_at: t.revoked_at,
            })
            .collect(),
    ))
}

/// Revoke a personal token. The next request with it is refused, on every node.
#[utoipa::path(
    delete,
    path = "/v1/inference/tokens/{id}",
    tag = "inference",
    operation_id = "revoke_inference_token",
    extensions(("x-roles" = json!(["authenticated"]))),
    params(("id" = Uuid, Path)),
    responses(
        (status = 204, description = "Revoked"),
        (status = 404, body = Problem),
    )
)]
async fn revoke_token(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Path(id): Path<Uuid>,
) -> Result<StatusCode, ApiError> {
    let (_, db) = shared(&state)?;
    if store::revoke_token(&db, user_of(&principal)?, id).await? {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(ApiError::new(
            StatusCode::NOT_FOUND,
            "not one of your active tokens",
        ))
    }
}

impl From<Refused> for ApiError {
    fn from(r: Refused) -> Self {
        ApiError::new(r.status, r.detail)
    }
}
