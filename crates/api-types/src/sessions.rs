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
    /// What vouched for the sign-in: the approving device, `passkey:<name>`
    /// or `oidc:<provider>`.
    pub approved_by: String,
    /// How it last proved who you are: `device_code`, `passkey` or `oidc`.
    pub auth_method: String,
    #[serde(with = "time::serde::rfc3339")]
    pub auth_at: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339")]
    pub last_seen_at: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339")]
    pub expires_at: OffsetDateTime,
    /// The session making this request.
    pub current: bool,
}

/// How this cluster's web UI signs people in (§18.2).
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct AuthMethods {
    pub passkeys: bool,
    pub oidc: Vec<OidcProviderInfo>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct OidcProviderInfo {
    pub name: String,
}

/// A WebAuthn ceremony started: pass `options` to `navigator.credentials`
/// and answer with `challenge`.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct PasskeyChallenge {
    pub challenge: Uuid,
    /// `CredentialCreationOptions` or `CredentialRequestOptions`, as JSON
    /// (binary fields base64url).
    #[schema(value_type = Object)]
    pub options: serde_json::Value,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct RegisterPasskey {
    pub challenge: Uuid,
    /// What to call it, e.g. `MacBook Touch ID`. Default: `passkey`.
    pub name: Option<String>,
    /// The `PublicKeyCredential` from `navigator.credentials.create`, as JSON.
    #[schema(value_type = Object)]
    pub credential: serde_json::Value,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct UsePasskey {
    pub challenge: Uuid,
    /// The `PublicKeyCredential` from `navigator.credentials.get`, as JSON.
    #[schema(value_type = Object)]
    pub credential: serde_json::Value,
    /// For a sign-in: how the browser appears in the session list.
    pub name: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct Passkey {
    pub id: Uuid,
    pub name: String,
    /// The hostname it works at: the UI's, or `localhost`.
    pub rp_id: String,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339::option")]
    pub last_used_at: Option<OffsetDateTime>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct RenamePasskey {
    pub name: String,
}

/// A sign-in or re-authentication done; the cookie, if new, is on the response.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct SignedIn {
    pub user: Uuid,
    pub name: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct StartOidc {
    /// For a sign-in: how the browser appears in the session list.
    pub name: Option<String>,
    /// Where the UI goes afterwards: a path on it. Default `/`.
    pub return_to: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct OidcRedirect {
    /// Send the browser here: the provider's authorization endpoint.
    pub url: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct OidcIdentity {
    pub id: Uuid,
    pub provider: String,
    pub subject: String,
    pub email: Option<String>,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339::option")]
    pub last_used_at: Option<OffsetDateTime>,
}
