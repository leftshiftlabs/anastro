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
    /// Cloudflare Access signs in a browser behind it (§18.2).
    #[serde(default)]
    pub cloudflare_access: bool,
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
    /// The RP ID it works at: the configured UI's hostname or the local proxy
    /// parent `anastro.localhost`.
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

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct CreateInvite {
    pub email: String,
    /// Their org role: `owner` (if you are one), `admin`, `member`
    /// (default) or `viewer`.
    pub role: Option<String>,
    /// A project of the org to add them to, by ID or name.
    pub project: Option<String>,
    /// Their role there: `owner`, `editor` (default) or `viewer`.
    pub project_role: Option<String>,
}

/// An invite (§18.3). `link` and `url` only when it's made: the link is
/// its secret.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct Invite {
    pub id: Uuid,
    pub email: String,
    pub role: String,
    pub project: Option<Uuid>,
    pub project_role: Option<String>,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339")]
    pub expires_at: OffsetDateTime,
    /// `/enroll#<token>`, on the UI.
    pub link: Option<String>,
    /// `https://<ui_hostname>/enroll#<token>`, with a UI hostname.
    pub url: Option<String>,
}

/// A recovery link (§18.3): shown once.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct RecoveryLink {
    pub link: String,
    pub url: Option<String>,
    #[serde(with = "time::serde::rfc3339")]
    pub expires_at: OffsetDateTime,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct EnrollmentToken {
    pub token: String,
}

/// What an invite or recovery link is for.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct EnrollmentInfo {
    /// `invite` or `recovery`.
    pub kind: String,
    pub email: Option<String>,
    pub org: Option<String>,
    pub role: Option<String>,
    pub project: Option<String>,
    pub project_role: Option<String>,
    /// A recovery link's user.
    pub user: Option<String>,
    #[serde(with = "time::serde::rfc3339")]
    pub expires_at: OffsetDateTime,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct StartEnrollment {
    pub token: String,
    /// An invite's new user's name. Default: the email.
    pub user_name: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct FinishEnrollment {
    pub token: String,
    pub challenge: Uuid,
    #[schema(value_type = Object)]
    pub credential: serde_json::Value,
    /// The passkey's name.
    pub name: Option<String>,
    pub user_name: Option<String>,
    /// How the browser appears in the session list.
    pub browser: Option<String>,
}

/// A new API token (§18.2): personal, or a service account's.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct CreateApiToken {
    /// What it's for, e.g. `ci`. Default: `token`.
    pub name: Option<String>,
    /// How long it lasts, at most `[auth] api_token_max_ttl` (90 days by default).
    pub ttl_seconds: u64,
    /// Only these projects (IDs). Default: wherever its owner reaches.
    pub projects: Option<Vec<Uuid>>,
    /// Only these operations: operation IDs (`create_machine`), or `read`
    /// for every `GET`. Default: every operation.
    pub scopes: Option<Vec<String>>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct ApiToken {
    pub id: Uuid,
    pub name: String,
    /// The token's first characters (`anastro_at_1a2b3c4d`), to tell it apart.
    pub prefix: String,
    pub projects: Option<Vec<Uuid>>,
    pub scopes: Vec<String>,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339")]
    pub expires_at: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339::option")]
    pub last_used_at: Option<OffsetDateTime>,
    /// The bearer token (`Authorization: Bearer …`), only when it's made:
    /// shown once, only a hash of it kept.
    pub token: Option<String>,
}

/// An OIDC sign-in, finished by the browser that started it.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct OidcFinished {
    pub user: Uuid,
    pub name: String,
    /// The UI path to go to.
    pub return_to: String,
}

/// Accept an invite by signing in with an OIDC provider.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct StartOidcEnrollment {
    pub token: String,
    pub provider: String,
    /// The new user's name. Default: the email, else the provider's name for them.
    pub user_name: Option<String>,
    /// How the browser appears in the session list.
    pub name: Option<String>,
}

/// A recovery link for a cluster admin, asked for with the operator
/// bundle's recovery key (`anastroctl cluster recover`, §18.3).
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct OperatorRecovery {
    /// JSON, base64url: `{"user": <name or ID, or null for the first admin>,
    /// "nonce": <UUID>, "issued_at": <unix seconds>}`.
    pub claims: String,
    /// Ed25519 over `anastro-recovery/1\n` and the decoded claims, by
    /// `auth/recovery_key`, base64url.
    pub signature: String,
}

/// What [`OperatorRecovery`]'s signature covers, before the claims.
pub const RECOVERY_CONTEXT: &[u8] = b"anastro-recovery/1\n";

/// [`OperatorRecovery`]'s claims.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RecoveryClaims {
    pub user: Option<String>,
    pub nonce: Uuid,
    pub issued_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct OperatorRecoveryLink {
    pub user: String,
    pub link: String,
    pub url: Option<String>,
    #[serde(with = "time::serde::rfc3339")]
    pub expires_at: OffsetDateTime,
}
