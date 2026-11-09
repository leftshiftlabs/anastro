//! Signing in behind Cloudflare Access (§18.2): the request's Access
//! assertion, verified, names a user by email, and starts a web session.

use anastro_api_types::Problem;
use anastro_api_types::sessions::{SignedIn, StartWebLogin};
use anastro_db::sessions::{self, AuthMethod};
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::{Extension, Json};
use utoipa_axum::{router::OpenApiRouter, routes};

use super::db;
use super::sessions::{browser_name, leave_session, session_cookie};
use crate::auth::access::Access;
use crate::auth::{Principal, session};
use crate::{ApiError, AppState};

pub fn router() -> OpenApiRouter<AppState> {
    OpenApiRouter::new().routes(routes!(cloudflare_access_sign_in))
}

/// Sign this browser in as the user Cloudflare Access signed in: the one
/// with the assertion's email.
#[utoipa::path(
    post,
    path = "/v1/auth/cloudflare-access/sign-in",
    tag = "auth",
    operation_id = "cloudflare_access_sign_in",
    extensions(("x-roles" = json!(["public"]))),
    request_body = StartWebLogin,
    responses(
        (status = 200, body = SignedIn),
        (status = 401, description = "No assertion, or one that didn't verify, or nobody with its email", body = Problem),
        (status = 404, description = "Cloudflare Access is off", body = Problem),
    )
)]
async fn cloudflare_access_sign_in(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    headers: HeaderMap,
    Json(req): Json<StartWebLogin>,
) -> Result<Response, ApiError> {
    let refused = |m: &str| ApiError::new(StatusCode::UNAUTHORIZED, m);
    let access = state.auth.cloudflare_access.clone().ok_or_else(|| {
        ApiError::new(
            StatusCode::NOT_FOUND,
            "Cloudflare Access is off ([auth.cloudflare_access])",
        )
    })?;
    if !session::same_origin(&headers) {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "sign in from the UI's own origin",
        ));
    }
    let name = browser_name(req.name.as_deref())?;
    let assertion = Access::assertion(&headers).ok_or_else(|| {
        refused("no Cloudflare Access assertion: is the UI behind Cloudflare Access?")
    })?;
    let verified = access.verify(assertion).await.map_err(|e| {
        tracing::warn!(error = %e, "Cloudflare Access assertion refused");
        refused("Cloudflare Access's assertion didn't verify")
    })?;
    let email = verified
        .email
        .ok_or_else(|| refused("that Access identity has no email, so it is nobody here"))?;
    let db = db(&state)?;
    let mut conn = db.write().await?;
    let mut tx = conn.begin().await?;
    let user = sessions::user_by_email(&mut tx, &email)
        .await?
        .ok_or_else(|| refused(&format!("no Anastro user has {email}: ask for an invite")))?;
    let s = sessions::create(
        &mut tx,
        user,
        &name,
        "cloudflare_access",
        AuthMethod::CloudflareAccess,
        state.auth.lifetimes,
    )
    .await?;
    tx.commit().await?;
    drop(conn);
    leave_session(&state, &principal).await?;
    let user_name = anastro_db::orgs::find_user(db, &user.to_string())
        .await?
        .map(|(_, n)| n)
        .unwrap_or_default();
    Ok((
        [(
            header::SET_COOKIE,
            session_cookie(&headers, &s.token, s.expires_at),
        )],
        Json(SignedIn {
            user,
            name: user_name,
        }),
    )
        .into_response())
}
