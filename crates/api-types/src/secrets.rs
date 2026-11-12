//! The cluster secret store (§8.2, §8.3): what the cluster API and
//! `secretd`'s local socket take and give. Only a reveal carries a value out.

use serde::{Deserialize, Serialize};
use time::OffsetDateTime;
use utoipa::{IntoParams, ToSchema};

/// A secret in the cluster store, never its value.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct StoredSecret {
    /// Hierarchical, e.g. `storage/backups/access_key_id`.
    pub path: String,
    /// Its newest version; each write is a new one, and the one before is
    /// kept for consumers that haven't reloaded.
    pub version: i32,
    /// The services that read it (§8.6), as whoever set it named them.
    pub consumers: Vec<String>,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
    /// When the newest version was written.
    #[serde(with = "time::serde::rfc3339")]
    pub rotated_at: OffsetDateTime,
}

/// A secret's value: a new secret, or a new version of one.
#[derive(Clone, Serialize, Deserialize, ToSchema)]
pub struct SetSecret {
    pub path: String,
    pub value: String,
    /// Replaces the consumers it had; left out, they're kept.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub consumers: Option<Vec<String>>,
}

impl std::fmt::Debug for SetSecret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SetSecret")
            .field("path", &self.path)
            .field("consumers", &self.consumers)
            .finish_non_exhaustive()
    }
}

/// A new version of a secret: the value given, or one `secretd` generates
/// (32 random bytes, hex), which no one sees unless it's revealed.
#[derive(Clone, Serialize, Deserialize, ToSchema)]
pub struct RotateSecret {
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<String>,
}

impl std::fmt::Debug for RotateSecret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RotateSecret")
            .field("path", &self.path)
            .finish_non_exhaustive()
    }
}

/// Which secret to reveal: its newest version, or the one before.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema, IntoParams)]
pub struct RevealSecret {
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<i32>,
}

/// A secret named by its path, in a query.
#[derive(Debug, Clone, Serialize, Deserialize, IntoParams)]
pub struct SecretPath {
    pub path: String,
}

/// A secret's value, revealed: audited as `secret.revealed` (§18.7).
#[derive(Clone, Serialize, Deserialize, ToSchema)]
pub struct SecretValue {
    pub path: String,
    pub version: i32,
    pub value: String,
}

impl std::fmt::Debug for SecretValue {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SecretValue")
            .field("path", &self.path)
            .field("version", &self.version)
            .finish_non_exhaustive()
    }
}

/// Which KEKs wrap the store's data keys, after a rekey pass (§8.3).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct RekeyStatus {
    /// The KEK `secretd` wraps with, by ID (8 bytes derived from it, hex).
    pub kek: String,
    /// The KEK before it, which `secretd` re-wraps from, if it holds one.
    #[serde(default)]
    pub previous: Option<String>,
    /// Versions this pass re-wrapped from the previous KEK.
    pub rewrapped: u64,
    /// Versions still under another KEK: the previous one when `secretd`
    /// doesn't hold it, or one it never held. Done when this is 0.
    pub remaining: u64,
}
