//! OIDC sign-in (§18.2): the authorization code flow with PKCE and a nonce,
//! its state in a short-lived server record bound to the browser by a
//! cookie. Signing in, re-authenticating a web session, and linking an
//! identity to a signed-in user all come back through one callback.

use std::sync::Arc;

use anastro_api_types::Problem;
use anastro_api_types::sessions::{
    AuthMethods, OidcIdentity, OidcProviderInfo, OidcRedirect, StartOidc,
};
use anastro_db::oidc::{self, Identity, Link, Login, Purpose, SignIn, Unlinked};
use anastro_db::sessions::{self, AuthMethod};
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::{Extension, Json};
use serde::Deserialize;
use utoipa::IntoParams;
use utoipa_axum::{router::OpenApiRouter, routes};
use uuid::Uuid;

use super::db;
use super::sessions::{browser_name, session_cookie};
use crate::auth::oidc::Provider;
use crate::auth::{Principal, session};
use crate::{ApiError, AppState};

pub fn router() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(auth_methods))
        .routes(routes!(start_oidc_sign_in))
        .routes(routes!(start_oidc_reauth))
        .routes(routes!(start_oidc_link))
        .routes(routes!(oidc_callback))
        .routes(routes!(list_oidc_identities))
        .routes(routes!(unlink_oidc_identity))
}

/// How this cluster signs browsers in: passkeys, OIDC providers, and always
/// a code a signed-in device approves.
#[utoipa::path(
    get,
    path = "/v1/auth/methods",
    tag = "auth",
    operation_id = "auth_methods",
    extensions(("x-roles" = json!(["public"]))),
    responses((status = 200, body = AuthMethods))
)]
async fn auth_methods(State(state): State<AppState>) -> Json<AuthMethods> {
    Json(AuthMethods {
        passkeys: state.auth.passkeys,
        oidc: state
            .auth
            .oidc
            .iter()
            .map(|p| OidcProviderInfo {
                name: p.config.name.clone(),
            })
            .collect(),
    })
}

/// A path on the UI, so the callback can't redirect anywhere else.
fn return_path(to: Option<&str>) -> Result<String, ApiError> {
    let to = to.unwrap_or("/");
    let ok = to.starts_with('/')
        && !to.starts_with("//")
        && !to.starts_with("/\\")
        && to.len() <= 512
        && !to.chars().any(|c| c.is_control() || c == '\\');
    if !ok {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "return_to must be a path on the UI",
        ));
    }
    Ok(to.to_owned())
}

async fn start(
    state: &AppState,
    headers: &HeaderMap,
    provider: &str,
    purpose: Purpose,
    user: Option<Uuid>,
    session: Option<Uuid>,
    req: StartOidc,
) -> Result<Response, ApiError> {
    let p = state
        .auth
        .provider(provider)
        .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "no such OIDC provider"))?;
    let name = browser_name(req.name.as_deref())?;
    let return_to = return_path(req.return_to.as_deref())?;
    let origin = state.auth.origin(headers)?;
    let redirect_uri = origin
        .url
        .join(session::OIDC_CALLBACK)
        .map_err(|_| ApiError::new(StatusCode::BAD_REQUEST, "unusable origin"))?
        .to_string();
    let (nonce, pkce_verifier) = Provider::secrets();
    let started = oidc::start(
        db(state)?,
        &Login {
            provider: p.config.name.clone(),
            purpose,
            user_id: user,
            session_id: session,
            nonce: nonce.clone(),
            pkce_verifier: pkce_verifier.clone(),
            redirect_uri: redirect_uri.clone(),
            name,
            return_to,
        },
    )
    .await?
    .ok_or_else(|| {
        ApiError::new(
            StatusCode::TOO_MANY_REQUESTS,
            "too many sign-ins in progress; try again later",
        )
    })?;
    let url = p
        .authorize_url(&redirect_uri, &started.state, &nonce, &pkce_verifier)
        .await
        .map_err(|e| {
            tracing::warn!(provider = p.config.name, error = %e, "OIDC discovery");
            ApiError::new(
                StatusCode::BAD_GATEWAY,
                format!("couldn't reach {}", p.config.name),
            )
        })?;
    let max_age = oidc::LOGIN_TTL.whole_seconds();
    Ok((
        [(
            header::SET_COOKIE,
            session::oidc_binding(headers, &started.binding, max_age),
        )],
        Json(OidcRedirect {
            url: url.to_string(),
        }),
    )
        .into_response())
}

/// Start signing in with an OIDC provider: send the browser to `url`.
#[utoipa::path(
    post,
    path = "/v1/auth/oidc/{provider}/sign-in",
    tag = "auth",
    operation_id = "start_oidc_sign_in",
    extensions(("x-roles" = json!(["public"]))),
    params(("provider" = String, Path)),
    request_body = StartOidc,
    responses(
        (status = 200, body = OidcRedirect),
        (status = 404, description = "No such provider", body = Problem),
        (status = 502, description = "The provider is unreachable", body = Problem),
    )
)]
async fn start_oidc_sign_in(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(provider): Path<String>,
    Json(req): Json<StartOidc>,
) -> Result<Response, ApiError> {
    start(
        &state,
        &headers,
        &provider,
        Purpose::SignIn,
        None,
        None,
        req,
    )
    .await
}

/// Start re-authenticating this web session with a linked OIDC identity,
/// for sensitive actions (§18.2).
#[utoipa::path(
    post,
    path = "/v1/auth/oidc/{provider}/reauth",
    tag = "auth",
    operation_id = "start_oidc_reauth",
    extensions(("x-roles" = json!(["authenticated"]))),
    params(("provider" = String, Path)),
    request_body = StartOidc,
    responses(
        (status = 200, body = OidcRedirect),
        (status = 400, description = "Not a web session", body = Problem),
    )
)]
async fn start_oidc_reauth(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    headers: HeaderMap,
    Path(provider): Path<String>,
    Json(req): Json<StartOidc>,
) -> Result<Response, ApiError> {
    let (Some(user), Some(session)) = (principal.user(), principal.web_session()) else {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "only a web session re-authenticates: a device proves itself on every request",
        ));
    };
    start(
        &state,
        &headers,
        &provider,
        Purpose::Reauth,
        Some(user),
        Some(session),
        req,
    )
    .await
}

/// Start linking an identity at an OIDC provider to yourself, so it signs
/// you in. Needs a recent sign-in of any kind (§18.2).
#[utoipa::path(
    post,
    path = "/v1/auth/oidc/{provider}/link",
    tag = "auth",
    operation_id = "start_oidc_link",
    extensions(("x-roles" = json!(["authenticated"]))),
    params(("provider" = String, Path)),
    request_body = StartOidc,
    responses((status = 200, body = OidcRedirect))
)]
async fn start_oidc_link(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    headers: HeaderMap,
    Path(provider): Path<String>,
    Json(req): Json<StartOidc>,
) -> Result<Response, ApiError> {
    let user = principal
        .user()
        .ok_or_else(|| ApiError::new(StatusCode::FORBIDDEN, "only users link identities"))?;
    start(
        &state,
        &headers,
        &provider,
        Purpose::Link,
        Some(user),
        principal.web_session(),
        req,
    )
    .await
}

#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
struct Callback {
    state: Option<String>,
    code: Option<String>,
    error: Option<String>,
}

fn location(to: &str, error: Option<&str>) -> String {
    match error {
        None => to.to_owned(),
        Some(e) => {
            let e: String = url::form_urlencoded::byte_serialize(e.as_bytes()).collect();
            let sep = if to.contains('?') { '&' } else { '?' };
            format!("{to}{sep}auth_error={e}")
        }
    }
}

/// Where the provider sends the browser back. Finishes what the start
/// began, then redirects to the UI (with `auth_error` if it failed).
#[utoipa::path(
    get,
    path = "/v1/auth/oidc/callback",
    tag = "auth",
    operation_id = "oidc_callback",
    extensions(("x-roles" = json!(["public"]))),
    params(Callback),
    responses((status = 303, description = "Back to the UI"))
)]
async fn oidc_callback(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<Callback>,
) -> Response {
    let binding = session::cookie(&headers, session::OIDC_COOKIE).unwrap_or_default();
    let login = match q.state.as_deref() {
        Some(s) if !binding.is_empty() => match db(&state) {
            Ok(db) => oidc::take(db, s, &binding).await.map_err(ApiError::from),
            Err(e) => Err(e),
        },
        _ => Ok(None),
    };
    let mut cookies = vec![session::oidc_binding(&headers, "", 0)];
    let to = match login {
        Err(e) => location("/sign-in", e.detail.as_deref()),
        Ok(None) => location(
            "/sign-in",
            Some("that sign-in expired or began in another browser; try again"),
        ),
        Ok(Some(login)) => {
            let failed = |e: &str| {
                let to = if login.purpose == Purpose::SignIn {
                    "/sign-in"
                } else {
                    &login.return_to
                };
                location(to, Some(e))
            };
            if let Some(e) = &q.error {
                let e: String = e
                    .chars()
                    .filter(|c| c.is_ascii_graphic())
                    .take(64)
                    .collect();
                failed(&format!("the provider said: {e}"))
            } else {
                match finish(&state, &login, q.code.as_deref().unwrap_or_default()).await {
                    Ok(Some((token, expires_at))) => {
                        cookies.push(session_cookie(&headers, &token, expires_at));
                        login.return_to.clone()
                    }
                    Ok(None) => login.return_to.clone(),
                    Err(e) => failed(e.detail.as_deref().unwrap_or("sign-in failed")),
                }
            }
        }
    };
    let mut res = (StatusCode::SEE_OTHER, [(header::CACHE_CONTROL, "no-store")]).into_response();
    let h = res.headers_mut();
    for c in cookies {
        h.append(header::SET_COOKIE, c);
    }
    h.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    if let Ok(v) = HeaderValue::from_str(&to) {
        h.insert(header::LOCATION, v);
    }
    res
}

/// Verify the provider's answer and act on it: a new session's token for a
/// sign-in, nothing for a re-authentication or a link.
async fn finish(
    state: &AppState,
    login: &Login,
    code: &str,
) -> Result<Option<(String, time::OffsetDateTime)>, ApiError> {
    let fail = |m: &str| ApiError::new(StatusCode::UNAUTHORIZED, m);
    let p: Arc<Provider> = state
        .auth
        .provider(&login.provider)
        .cloned()
        .ok_or_else(|| fail("that provider is no longer configured"))?;
    let v = p
        .verify(
            code,
            &login.pkce_verifier,
            &login.redirect_uri,
            &login.nonce,
        )
        .await
        .map_err(|e| {
            tracing::warn!(provider = p.config.name, error = %e, "OIDC sign-in refused");
            fail(&format!("{} didn't confirm who you are", p.config.name))
        })?;
    let identity = Identity {
        provider: &p.config.name,
        issuer: &v.issuer,
        subject: &v.subject,
        email: v.email.as_deref(),
        name: v.name.as_deref(),
    };
    let by = format!("oidc:{}", p.config.name);
    let db = db(state)?;
    let mut conn = db.write().await?;
    let mut tx = conn.begin().await?;
    let out = match login.purpose {
        Purpose::SignIn => {
            let unlinked = Unlinked {
                email_allowed: v.email.as_deref().is_some_and(|e| p.email_allowed(e)),
                provision: p
                    .config
                    .provision_role
                    .as_deref()
                    .map(|role| (p.config.org.as_deref(), role)),
            };
            let user = match oidc::sign_in(&mut tx, &identity, unlinked).await? {
                SignIn::User { id, .. } => id,
                SignIn::Disabled => return Err(fail("that user is disabled")),
                SignIn::NoUser => {
                    return Err(fail(&format!(
                        "no Anastro user for {}: ask for an invite, or link it from Settings while signed in",
                        v.email.as_deref().unwrap_or("that account")
                    )));
                }
            };
            oidc::apply_roles(
                &mut tx,
                user,
                p.config.org.as_deref(),
                &p.roles(&v.groups),
                &by,
            )
            .await?;
            let s = sessions::create(
                &mut tx,
                user,
                &login.name,
                &by,
                AuthMethod::Oidc,
                state.auth.lifetimes,
            )
            .await?;
            Some((s.token, s.expires_at))
        }
        Purpose::Reauth => {
            let (Some(user), Some(session)) = (login.user_id, login.session_id) else {
                return Err(fail("nothing to re-authenticate"));
            };
            if oidc::linked_user(&mut tx, &v.issuer, &v.subject).await? != Some(user) {
                return Err(fail(&format!(
                    "that {} account isn't linked to you",
                    p.config.name
                )));
            }
            if !sessions::reauthenticate(&mut tx, user, session, AuthMethod::Oidc).await? {
                return Err(fail("that session has ended; sign in again"));
            }
            None
        }
        Purpose::Link => {
            let user = login.user_id.ok_or_else(|| fail("nobody to link to"))?;
            match oidc::link(&mut tx, user, &identity).await? {
                Link::Linked | Link::Already => {}
                Link::Taken => {
                    return Err(fail(&format!(
                        "that {} account is linked to someone else",
                        p.config.name
                    )));
                }
            }
            None
        }
    };
    tx.commit().await?;
    Ok(out)
}

/// The OIDC identities that sign you in.
#[utoipa::path(
    get,
    path = "/v1/auth/identities",
    tag = "auth",
    operation_id = "list_oidc_identities",
    extensions(("x-roles" = json!(["authenticated"]))),
    responses((status = 200, body = Vec<OidcIdentity>))
)]
async fn list_oidc_identities(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
) -> Result<Json<Vec<OidcIdentity>>, ApiError> {
    let user = principal
        .user()
        .ok_or_else(|| ApiError::new(StatusCode::FORBIDDEN, "only users have identities"))?;
    Ok(Json(
        oidc::list(db(&state)?, user)
            .await?
            .into_iter()
            .map(|i| OidcIdentity {
                id: i.id,
                provider: i.provider,
                subject: i.subject,
                email: i.email,
                created_at: i.created_at,
                last_used_at: i.last_used_at,
            })
            .collect(),
    ))
}

/// Unlink one of your OIDC identities. A sensitive action (§18.2).
#[utoipa::path(
    delete,
    path = "/v1/auth/identities/{id}",
    tag = "auth",
    operation_id = "unlink_oidc_identity",
    extensions(("x-roles" = json!(["authenticated"]))),
    params(("id" = Uuid, Path)),
    responses(
        (status = 204, description = "Unlinked"),
        (status = 404, description = "Not one of yours", body = Problem),
    )
)]
async fn unlink_oidc_identity(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Path(id): Path<Uuid>,
) -> Result<StatusCode, ApiError> {
    let user = principal
        .user()
        .ok_or_else(|| ApiError::new(StatusCode::FORBIDDEN, "only users have identities"))?;
    if oidc::unlink(db(&state)?, user, id).await? {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(ApiError::new(StatusCode::NOT_FOUND, "not one of yours"))
    }
}
