//! Credentials Anastro issues for people (§18.3, §18.4): invites, recovery
//! links and API keys.

use serde::{Deserialize, Serialize};
use time::OffsetDateTime;
use utoipa::ToSchema;
use uuid::Uuid;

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
    /// The public half of the link's key, which the inviter's client made
    /// and puts in the link (`anastro://enroll#…`): the cluster never sees
    /// the secret half (§18.3).
    pub endpoint_id: String,
}

/// An invite (§18.3).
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
    /// Only when it's made: the control-plane nodes for the link, as for a
    /// pairing link (§15.7).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub nodes: Vec<crate::ClientNode>,
}

/// A recovery link for a user who lost every device (§18.3): the public half
/// of its key, as for an invite.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct CreateRecoveryLink {
    pub endpoint_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct RecoveryLink {
    #[serde(with = "time::serde::rfc3339")]
    pub expires_at: OffsetDateTime,
    /// The control-plane nodes for the link.
    pub nodes: Vec<crate::ClientNode>,
}

/// A new API key (§18.2): personal, or a service account's. Its client
/// made the key pair; only the public key comes here.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct CreateApiKey {
    /// What it's for, e.g. `ci`. Default: `key`.
    pub name: Option<String>,
    /// Its public key: an iroh endpoint ID.
    pub endpoint_id: String,
    /// How long it lasts, at most `[auth] api_key_max_ttl` (90 days by default).
    pub ttl_seconds: u64,
    /// Only these projects (IDs). Default: wherever its owner reaches.
    pub projects: Option<Vec<Uuid>>,
    /// Only these operations: operation IDs (`create_machine`), or `read`
    /// for every `GET`. Default: every operation.
    pub scopes: Option<Vec<String>>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct ApiKey {
    pub id: Uuid,
    pub name: String,
    /// Its public key, the endpoint ID it connects as.
    pub endpoint_id: String,
    pub projects: Option<Vec<Uuid>>,
    pub scopes: Vec<String>,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339")]
    pub expires_at: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339::option")]
    pub last_used_at: Option<OffsetDateTime>,
}

/// A cluster admin who lost every device, recovered with the operator
/// bundle's recovery key (`anastroctl cluster recover`, §18.3): the request
/// comes over iroh from that key, and enrolls the device that sent it.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct OperatorRecovery {
    /// JSON, base64url: `{"user": <name or ID, or null for the first admin>,
    /// "nonce": <UUID>, "issued_at": <unix seconds>, "device": {"endpoint_id",
    /// "name"}}`.
    pub claims: String,
    /// Ed25519 over `anastro-recovery/2\n` and the decoded claims, by
    /// `auth/recovery_key`, base64url.
    pub signature: String,
    /// The ML-DSA-65 half over the same message, by the key derived from
    /// `auth/recovery_key` (§4.4). Required once nodes hold
    /// `auth/recovery_ml_dsa_key`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pq: Option<crate::PqSignature>,
}

/// What [`OperatorRecovery`]'s signature covers, before the claims.
pub const RECOVERY_CONTEXT: &[u8] = b"anastro-recovery/2\n";

/// [`OperatorRecovery`]'s claims.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RecoveryClaims {
    pub user: Option<String>,
    pub nonce: Uuid,
    pub issued_at: i64,
    pub device: RecoveryDevice,
}

/// The device a recovery enrolls: the one running `cluster recover`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RecoveryDevice {
    pub endpoint_id: String,
    pub name: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct OperatorRecovered {
    pub user: String,
    pub device: crate::Device,
}
