//! Web sign-in and sessions (§18.2, §18.3).

use serde::{Deserialize, Serialize};
use time::OffsetDateTime;
use utoipa::ToSchema;
use uuid::Uuid;

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct StartWebLogin {
    /// How the browser appears to the approver and in the session list,
    /// e.g. `Firefox on macOS`. Default: `browser`.
    pub name: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct WebLogin {
    /// Poll `POST /v1/auth/web-logins/complete` with this. Keep it to the
    /// browser: whoever holds it gets the session once the code is approved.
    pub secret: String,
    /// What a signed-in device approves, e.g. `KQ7-4MZ`.
    pub code: String,
    #[serde(with = "time::serde::rfc3339")]
    pub expires_at: OffsetDateTime,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct CompleteWebLogin {
    pub secret: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum WebLoginStatus {
    Pending,
    /// The session cookie is set on this response.
    SignedIn,
    /// Expired, unknown, or already used.
    Expired,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct WebLoginState {
    pub status: WebLoginStatus,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct ApproveWebLogin {
    pub code: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct ApprovedWebLogin {
    /// The browser's own description of itself: check it's the one you expect.
    pub name: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct WebSession {
    pub id: Uuid,
    pub name: String,
    /// The device that approved the sign-in.
    pub approved_by: String,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339")]
    pub last_seen_at: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339")]
    pub expires_at: OffsetDateTime,
    /// The session making this request.
    pub current: bool,
}
