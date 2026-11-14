//! Web sign-in and sessions (§18.2, §18.3): until passkeys and OIDC exist, a
//! browser signs in by showing a code that one of the user's devices approves
//! (`anastroctl account session approve <code>`), the device login turned around.

use anastro_api_types::Problem;
use anastro_api_types::sessions::{
    ApproveWebLogin, ApprovedWebLogin, CompleteWebLogin, StartWebLogin, WebLogin, WebLoginState,
    WebLoginStatus, WebSession,
};
use anastro_db::sessions::{self, ApproveWebLogin as Approve, CompleteWebLogin as Complete};
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::{Extension, Json};
use utoipa_axum::{router::OpenApiRouter, routes};
use uuid::Uuid;

use super::db;
use crate::auth::{Principal, session};
use crate::{ApiError, AppState};

pub fn router() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(start_web_login))
        .routes(routes!(complete_web_login))
        .routes(routes!(approve_web_login))
        .routes(routes!(list_sessions))
        .routes(routes!(revoke_session))
        .routes(routes!(sign_out))
}

/// A browser asks to sign in. Unauthenticated: it grants nothing until one of
/// your devices approves the code.
#[utoipa::path(
    post,
    path = "/v1/auth/web-logins",
    tag = "auth",
    operation_id = "start_web_login",
    extensions(("x-roles" = json!(["public"]))),
    request_body = StartWebLogin,
    responses(
        (status = 201, body = WebLogin),
        (status = 400, body = Problem),
        (status = 429, description = "Too many pending sign-ins", body = Problem),
    )
)]
async fn start_web_login(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    headers: HeaderMap,
    Json(req): Json<StartWebLogin>,
) -> Result<(StatusCode, Json<WebLogin>), ApiError> {
    state
        .auth
        .origin_for(&headers, principal.trusted_local_ui())?;
    let name = browser_name(req.name.as_deref())?;
    match sessions::start_web_login(db(&state)?, &name).await? {
        sessions::StartWebLogin::Started {
            secret,
            code,
            expires_at,
        } => Ok((
            StatusCode::CREATED,
            Json(WebLogin {
                secret,
                code,
                expires_at,
            }),
        )),
        sessions::StartWebLogin::TooMany => Err(ApiError::new(
            StatusCode::TOO_MANY_REQUESTS,
            "too many pending sign-ins; try again later",
        )),
    }
}

/// The browser's poll. Once the code is approved, the first poll signs in:
/// the response sets the session cookie.
#[utoipa::path(
    post,
    path = "/v1/auth/web-logins/complete",
    tag = "auth",
    operation_id = "complete_web_login",
    extensions(("x-roles" = json!(["public"]))),
    request_body = CompleteWebLogin,
    responses((status = 200, body = WebLoginState))
)]
async fn complete_web_login(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    headers: HeaderMap,
    Json(req): Json<CompleteWebLogin>,
) -> Result<Response, ApiError> {
    state
        .auth
        .origin_for(&headers, principal.trusted_local_ui())?;
    let status = |status| Json(WebLoginState { status });
    Ok(
        match sessions::complete_web_login(db(&state)?, &req.secret, state.auth.lifetimes).await? {
            Complete::Pending => status(WebLoginStatus::Pending).into_response(),
            Complete::Expired => status(WebLoginStatus::Expired).into_response(),
            Complete::Session {
                token, expires_at, ..
            } => {
                leave_session(&state, &principal).await?;
                (
                    [(
                        header::SET_COOKIE,
                        session_cookie(&headers, &token, expires_at),
                    )],
                    status(WebLoginStatus::SignedIn),
                )
                    .into_response()
            }
        },
    )
}

/// Approve a browser's sign-in by the code it shows. A sensitive action: from
/// a web session, it needs a recent passkey or OIDC sign-in (§18.2).
#[utoipa::path(
    post,
    path = "/v1/auth/web-logins/approve",
    tag = "auth",
    operation_id = "approve_web_login",
    extensions(("x-roles" = json!(["authenticated"]))),
    request_body = ApproveWebLogin,
    responses(
        (status = 200, body = ApprovedWebLogin),
        (status = 403, body = Problem),
        (status = 404, description = "No pending sign-in with that code", body = Problem),
    )
)]
async fn approve_web_login(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Json(req): Json<ApproveWebLogin>,
) -> Result<Json<ApprovedWebLogin>, ApiError> {
    let Principal::User { id, device, .. } = &principal else {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "only users approve sign-ins",
        ));
    };
    match sessions::approve_web_login(db(&state)?, &req.code, *id, device).await? {
        Approve::Approved { name } => Ok(Json(ApprovedWebLogin { name })),
        Approve::NotFound => Err(ApiError::new(
            StatusCode::NOT_FOUND,
            "no pending sign-in with that code",
        )),
    }
}

fn user(principal: &Principal) -> Result<Uuid, ApiError> {
    principal
        .user()
        .ok_or_else(|| ApiError::new(StatusCode::FORBIDDEN, "only users have sessions"))
}

/// Your signed-in browsers.
#[utoipa::path(
    get,
    path = "/v1/auth/sessions",
    tag = "auth",
    operation_id = "list_sessions",
    extensions(("x-roles" = json!(["authenticated"]))),
    responses((status = 200, body = Vec<WebSession>))
)]
async fn list_sessions(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
) -> Result<Json<Vec<WebSession>>, ApiError> {
    let current = principal.web_session();
    let list = sessions::list(db(&state)?, user(&principal)?, state.auth.lifetimes).await?;
    Ok(Json(
        list.into_iter()
            .map(|s| WebSession {
                current: Some(s.id) == current,
                id: s.id,
                name: s.name,
                approved_by: s.approved_by,
                auth_method: s.auth_method,
                auth_at: s.auth_at,
                created_at: s.created_at,
                last_seen_at: s.last_seen_at,
                expires_at: s.expires_at,
            })
            .collect(),
    ))
}

/// Sign one of your browsers out.
#[utoipa::path(
    delete,
    path = "/v1/auth/sessions/{id}",
    tag = "auth",
    operation_id = "revoke_session",
    extensions(("x-roles" = json!(["authenticated"]))),
    params(("id" = Uuid, Path)),
    responses(
        (status = 204, description = "Revoked"),
        (status = 404, description = "Not one of your sessions", body = Problem),
    )
)]
async fn revoke_session(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Path(id): Path<Uuid>,
) -> Result<StatusCode, ApiError> {
    if sessions::revoke(db(&state)?, user(&principal)?, id).await? {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(ApiError::new(
            StatusCode::NOT_FOUND,
            "not one of your sessions",
        ))
    }
}

/// Sign this browser out: revoke its session and drop the cookie.
#[utoipa::path(
    post,
    path = "/v1/auth/sign-out",
    tag = "auth",
    operation_id = "sign_out",
    extensions(("x-roles" = json!(["public"]))),
    responses((status = 204, description = "Signed out"))
)]
async fn sign_out(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    if let (Some(id), Some(user)) = (principal.web_session(), principal.user()) {
        sessions::revoke(db(&state)?, user, id).await?;
    }
    Ok((
        StatusCode::NO_CONTENT,
        [(header::SET_COOKIE, session::clear(&headers))],
    )
        .into_response())
}

/// `Set-Cookie` for a new session ending at `expires_at`.
pub(crate) fn session_cookie(
    headers: &HeaderMap,
    token: &str,
    expires_at: time::OffsetDateTime,
) -> axum::http::HeaderValue {
    let max_age = (expires_at - time::OffsetDateTime::now_utc()).whole_seconds();
    session::set(headers, token, max_age)
}

/// A browser signing in again leaves the session it had, which its new
/// cookie replaces.
pub(crate) async fn leave_session(state: &AppState, principal: &Principal) -> Result<(), ApiError> {
    if let (Some(id), Some(user)) = (principal.web_session(), principal.user()) {
        sessions::revoke(db(state)?, user, id).await?;
    }
    Ok(())
}

/// How a browser describes itself (`Firefox on macOS`), for approvers and
/// the session list.
pub(crate) fn browser_name(name: Option<&str>) -> Result<String, ApiError> {
    let name = name.map(str::trim).unwrap_or("browser");
    if name.is_empty() || name.chars().count() > 64 || name.chars().any(char::is_control) {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "name must be 1-64 printable characters",
        ));
    }
    Ok(name.to_owned())
}
