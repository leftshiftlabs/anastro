use anastro_api_types::Problem;
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};

/// Handler error rendered as RFC 9457 `application/problem+json`.
#[derive(Debug)]
pub struct ApiError {
    pub status: StatusCode,
    pub detail: Option<String>,
    /// The problem's `type`, when a client should act on it.
    pub type_: Option<&'static str>,
}

/// The problem type of a sensitive action refused for want of a recent
/// passkey or OIDC sign-in (§18.2): the UI asks to sign in again.
pub const STEP_UP_REQUIRED: &str = "urn:anastro:problem:step-up-required";
/// The UI bound this request to a web session other than the cookie's.
pub const ACCOUNT_CHANGED: &str = "urn:anastro:problem:account-changed";

impl ApiError {
    pub fn new(status: StatusCode, detail: impl Into<String>) -> Self {
        Self {
            status,
            detail: Some(detail.into()),
            type_: None,
        }
    }

    pub fn step_up(step_up: std::time::Duration) -> Self {
        Self {
            status: StatusCode::FORBIDDEN,
            detail: Some(format!(
                "this needs a passkey or OIDC sign-in in the last {}: sign in again to confirm it's you",
                humantime(step_up)
            )),
            type_: Some(STEP_UP_REQUIRED),
        }
    }

    pub fn account_changed() -> Self {
        Self {
            status: StatusCode::CONFLICT,
            detail: Some("the browser session changed; reload before continuing".into()),
            type_: Some(ACCOUNT_CHANGED),
        }
    }
}

fn humantime(d: std::time::Duration) -> String {
    let s = d.as_secs();
    if s >= 60 && s.is_multiple_of(60) {
        format!("{} min", s / 60)
    } else {
        format!("{s} s")
    }
}

impl std::fmt::Display for ApiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.detail {
            Some(detail) => f.write_str(detail),
            None => write!(f, "{}", self.status),
        }
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let body = Problem {
            type_: self.type_.unwrap_or("about:blank").into(),
            title: self
                .status
                .canonical_reason()
                .unwrap_or("Error")
                .to_string(),
            status: self.status.as_u16(),
            detail: self.detail,
            instance: None,
        };
        (
            self.status,
            [(header::CONTENT_TYPE, "application/problem+json")],
            serde_json::to_string(&body).expect("problem serializes"),
        )
            .into_response()
    }
}

impl From<anastro_db::Error> for ApiError {
    fn from(e: anastro_db::Error) -> Self {
        tracing::error!(error = %e, "database");
        Self::new(StatusCode::SERVICE_UNAVAILABLE, "database unavailable")
    }
}
