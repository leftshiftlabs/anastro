//! The tunnel's redirect store (§11.5). With a hooks hostname, a provider
//! (GitHub, a connector's authorization server) redirects there instead of
//! to a loopback port or `anastro://`, so any client can finish a flow:
//!
//! 1. The client starts the flow over iroh and names its kind (`cli`,
//!    `desktop`, `ios`). `apid` records the kind and the user with the flow's
//!    state, and gives the client a claim secret.
//! 2. The browser lands on `GET /v1/redirects/{flow}` on the hooks hostname,
//!    which keeps the parameters under the state's SHA-256, never redeems
//!    anything, and makes a one-time landing code: an app gets it back
//!    through `anastro://redirects/done` (with the state), and a terminal's
//!    user reads it off the page and types it into anastroctl.
//! 3. The client claims the parameters over iroh with its claim secret and
//!    the landing code, as the user who started the flow, and finishes as it
//!    would have.
//!
//! The client kind comes from the flow, not the URL, so a link can't send
//! someone's browser to another kind of client. The landing code binds the
//! claim to the browser that came back: someone who starts a flow and sends
//! its link to another person gets their redirect, but never its code. A
//! wrong code spends the redirect, so it can't be guessed.

use std::collections::HashMap;

use anastro_api_types::Problem;
use anastro_api_types::integrations::{ClaimRedirect, ClaimedRedirect, ClientKind};
use anastro_db::integrations::{self as store, Claim, NewRedirect};
use axum::extract::{Path, Query, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{Html, IntoResponse, Response};
use axum::{Extension, Json};
use serde_json::json;
use utoipa_axum::{router::OpenApiRouter, routes};

use super::{integrations, new_state, state_hash};
use crate::auth::Principal;
use crate::{ApiError, AppState};

/// How long a flow waits for its redirect.
const TTL: time::Duration = time::Duration::minutes(15);

pub fn router() -> OpenApiRouter<AppState> {
    OpenApiRouter::new().routes(routes!(claim_redirect))
}

/// Where `flow`'s provider redirects with the tunnel on, if it is.
pub(super) fn redirect_uri(public_url: Option<&str>, flow: &str) -> Option<String> {
    public_url.map(|base| format!("{}/v1/redirects/{flow}", base.trim_end_matches('/')))
}

/// Record a flow of `client`'s whose state hashes to `state_hash`, and
/// return the claim secret for it.
pub(super) async fn start(
    db: &anastro_db::Db,
    flow: &str,
    client: ClientKind,
    user: uuid::Uuid,
    state_hash: &[u8],
) -> Result<String, ApiError> {
    let (claim, claim_hash) = new_state();
    store::create_redirect(
        db,
        &NewRedirect {
            state_hash,
            flow,
            client: client.as_str(),
            user,
            claim_hash: &claim_hash,
            ttl: TTL,
        },
    )
    .await?;
    Ok(claim)
}

/// A provider's redirect, landing on the hooks hostname (never the API's own
/// listener). Keeps what it carried for the client that started the flow.
pub(crate) async fn land(
    State(state): State<AppState>,
    Path(flow): Path<String>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let Some(db) = state.db.as_ref() else {
        return page(
            StatusCode::SERVICE_UNAVAILABLE,
            "Anastro can't take this right now. Try again in a minute.",
        );
    };
    if !matches!(flow.as_str(), "github" | "connector") {
        return page(StatusCode::NOT_FOUND, "There's nothing here.");
    }
    let Some(st) = q.get("state").filter(|s| !s.is_empty() && s.len() <= 256) else {
        return page(
            StatusCode::BAD_REQUEST,
            "This link has no state. Start again from Anastro.",
        );
    };
    // Everything but the state, bounded: a connector's redirect also
    // carries `iss`, `mcp_server` and `mcp_issuer`.
    if q.len() > 16 || q.iter().any(|(k, v)| k.len() > 64 || v.len() > 4096) {
        return page(StatusCode::BAD_REQUEST, "This link is too long.");
    }
    let params: serde_json::Map<String, serde_json::Value> = q
        .iter()
        .filter(|(k, _)| k.as_str() != "state")
        .map(|(k, v)| (k.clone(), json!(v)))
        .collect();
    let params = serde_json::Value::Object(params);
    let code = landing_code();
    match store::land_redirect(db, &state_hash(st), &flow, &params, &verifier_hash(&code)).await {
        Ok(Some(client)) if client == "desktop" || client == "ios" => {
            let mut back = url::Url::parse("anastro://redirects/done").expect("static URL");
            back.query_pairs_mut()
                .append_pair("flow", &flow)
                .append_pair("state", st)
                .append_pair("verifier", &code);
            let mut res = StatusCode::FOUND.into_response();
            if let Ok(v) = HeaderValue::from_str(back.as_str()) {
                res.headers_mut().insert(header::LOCATION, v);
            }
            no_store(res)
        }
        Ok(Some(_)) => page(
            StatusCode::OK,
            &format!(
                "Done. Type this code into anastroctl in your terminal: {code}. \
                 Only type it into a terminal where you started this yourself, and never give it to anyone."
            ),
        ),
        Ok(None) => page(
            StatusCode::GONE,
            "This link expired or was already used. Start again from Anastro.",
        ),
        Err(e) => {
            tracing::error!(error = %e, "landing a redirect");
            page(
                StatusCode::SERVICE_UNAVAILABLE,
                "Anastro can't take this right now. Try again in a minute.",
            )
        }
    }
}

/// Eight characters of Crockford's base32 (40 bits), as `XXXX-XXXX`: short
/// enough to type, and a wrong one spends the redirect.
fn landing_code() -> String {
    const ALPHABET: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";
    let chars: String = anastro_integrations::seal::random::<8>()
        .iter()
        .map(|b| ALPHABET[usize::from(*b) % 32] as char)
        .collect();
    format!("{}-{}", &chars[..4], &chars[4..])
}

/// A landing code's hash, however it was typed: case, dashes and spaces
/// don't matter, and the letters Crockford's base32 leaves out read as the
/// digits they look like.
pub(super) fn verifier_hash(code: &str) -> Vec<u8> {
    let normal: String = code
        .chars()
        .filter(|c| !c.is_whitespace() && *c != '-')
        .map(|c| match c.to_ascii_uppercase() {
            'O' => '0',
            'I' | 'L' => '1',
            c => c,
        })
        .collect();
    state_hash(&normal)
}

fn page(status: StatusCode, message: &str) -> Response {
    let body = format!(
        "<!doctype html><meta charset=utf-8><meta name=viewport content=\"width=device-width\"><title>Anastro</title><body style=\"font:16px system-ui;margin:3em auto;max-width:32em;padding:0 1em\"><p>{}</p>",
        html_escape(message)
    );
    no_store((status, Html(body)).into_response())
}

fn html_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

/// The redirect's URL carried a code: keep it out of caches and referrers.
fn no_store(mut res: Response) -> Response {
    let h = res.headers_mut();
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    h.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    res
}

/// What a redirect carried, as its claimant sees it.
pub(super) fn claimed(v: &serde_json::Value) -> ClaimedRedirect {
    ClaimedRedirect {
        code: v["code"].as_str().map(str::to_owned),
        error: v["error"].as_str().map(str::to_owned),
        error_description: v["error_description"].as_str().map(str::to_owned),
        params: v
            .as_object()
            .into_iter()
            .flatten()
            .filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_owned())))
            .collect(),
    }
}

/// Take a redirect that landed for a flow you started (§11.5), with the
/// claim secret its start gave you. Once: a second claim finds nothing.
#[utoipa::path(
    post,
    path = "/v1/redirects/claim",
    tag = "integrations",
    operation_id = "claim_redirect",
    extensions(("x-roles" = json!(["authenticated"]))),
    request_body = ClaimRedirect,
    responses(
        (status = 200, body = ClaimedRedirect),
        (status = 202, description = "The provider hasn't redirected yet: ask again"),
        (status = 404, body = Problem),
        (status = 403, description = "Not the code the browser was given: the redirect is spent", body = Problem),
        (status = 428, description = "The browser came back: send its code as `verifier`", body = Problem),
    )
)]
async fn claim_redirect(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Json(req): Json<ClaimRedirect>,
) -> Result<Response, ApiError> {
    let (_, db) = integrations(&state)?;
    let user = principal
        .user()
        .ok_or_else(|| ApiError::new(StatusCode::FORBIDDEN, "only a user claims a redirect"))?;
    match claim(db, &req, user).await? {
        Claim::Landed(v) => Ok(Json(claimed(&v)).into_response()),
        Claim::Waiting => Ok(StatusCode::ACCEPTED.into_response()),
        Claim::NeedsVerifier => Err(needs_verifier()),
        Claim::WrongVerifier => Err(wrong_verifier()),
        Claim::Unknown => Err(ApiError::new(
            StatusCode::NOT_FOUND,
            "no such redirect: it expired, was claimed, or isn't yours",
        )),
    }
}

/// Claim `req`'s redirect as `user`.
pub(super) async fn claim(
    db: &anastro_db::Db,
    req: &ClaimRedirect,
    user: uuid::Uuid,
) -> Result<Claim, ApiError> {
    let verifier = req.verifier.as_deref().map(verifier_hash);
    Ok(store::claim_redirect(
        db,
        &state_hash(&req.state),
        user,
        &state_hash(&req.claim),
        verifier.as_deref(),
    )
    .await?)
}

pub(super) fn needs_verifier() -> ApiError {
    ApiError::new(
        StatusCode::PRECONDITION_REQUIRED,
        "the browser came back: send the code it was given as `verifier`",
    )
}

pub(super) fn wrong_verifier() -> ApiError {
    ApiError::new(
        StatusCode::FORBIDDEN,
        "that isn't the code the browser was given: start again",
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn landing_codes_read_back_however_typed() {
        let code = landing_code();
        assert_eq!(code.len(), 9);
        assert_eq!(&code[4..5], "-");
        assert_eq!(
            verifier_hash(&code),
            verifier_hash(&code.to_lowercase().replace('-', " "))
        );
        assert_eq!(verifier_hash("0O1I-L2AB"), verifier_hash("0011 12ab"));
        assert_ne!(verifier_hash("0000-0000"), verifier_hash("0000-0001"));
        assert_ne!(landing_code(), landing_code());
    }
}
