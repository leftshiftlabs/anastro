//! `opd`, the 1Password resolver (§19.4): a sandboxed role that holds the only
//! key able to open service account tokens (`onepassword/kek`), and reads and
//! writes 1Password with them, through 1Password's SDK (`anastro-op-sdk`) or a
//! Connect server.
//! Only `apid` talks to it, over a Unix socket, with JSON:
//!
//! - `POST /v1/connect` ([`Connect`] → [`Connected`]): check a new token by
//!   listing its vaults, and seal it. The token never leaves `opd` again.
//! - `POST /v1/vaults`, `/v1/items`, `/v1/item`: what a token sees, by name;
//!   never values (the binding picker, §19.5).
//! - `POST /v1/resolve` ([`Resolve`] → [`Resolved`]): values for references.
//! - `POST /v1/save` ([`Save`] → [`Saved`]): create (or replace) an item
//!   (§19.7).
//! - `POST /v1/rewrap` ([`Token`] → [`Rewrapped`]): a token sealed before org
//!   keys, its data key wrapped again with its org's.
//!
//! A token with an org is sealed with the org's key from `onepassword/kek`
//! (`seal::Kek::seal_for_org`); one sealed before org keys still opens.
//!
//! Errors are [`OpError`] as JSON with a non-2xx status.

pub mod backend;
mod client;
pub mod reference;
pub mod server;

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use uuid::Uuid;

pub use client::OpdClient;
pub use reference::Reference;

/// The context a connection's token is sealed under.
pub fn token_context(connection: Uuid) -> String {
    format!("op-connection:{connection}")
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Connect {
    pub connection: Uuid,
    /// The connection's org, whose key seals the token.
    #[serde(default)]
    pub org: Option<Uuid>,
    pub token: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Connected {
    pub sealed: String,
    pub vaults: Vec<Vault>,
}

/// A connection's token, as `apid` holds it.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Token {
    pub connection: Uuid,
    #[serde(default)]
    pub org: Option<Uuid>,
    pub sealed: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Rewrapped {
    pub sealed: String,
    /// It was sealed with the cluster's key or `opd`'s previous one, and
    /// `sealed` is new.
    pub changed: bool,
    /// It was sealed with `opd`'s previous key (`onepassword/kek_previous`).
    #[serde(default)]
    pub previous: bool,
}

/// Seal a token's data key again with `opd`'s key, org-keyed or not.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Rekey {
    pub token: Token,
    pub org_keyed: bool,
}

/// `opd`'s keys, by ID (`seal::key_id`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Keys {
    pub kek: String,
    #[serde(default)]
    pub previous: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Vault {
    pub id: String,
    pub name: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ListItems {
    #[serde(flatten)]
    pub token: Token,
    /// Vault ID or name.
    pub vault: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ItemSummary {
    pub id: String,
    pub title: String,
    pub category: String,
    #[serde(default)]
    pub tags: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GetItem {
    #[serde(flatten)]
    pub token: Token,
    pub vault: String,
    /// Item ID or title.
    pub item: String,
}

/// An item's fields by name, without values.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ItemFields {
    pub id: String,
    pub title: String,
    pub category: String,
    pub fields: Vec<FieldName>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FieldName {
    pub id: String,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub section: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Resolve {
    #[serde(flatten)]
    pub token: Token,
    /// `op://` references.
    pub references: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Resolved {
    pub values: BTreeMap<String, String>,
    /// References that didn't resolve, and why.
    pub errors: BTreeMap<String, String>,
}

/// The item kinds agents save (§19.7).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ItemKind {
    ApiCredential,
    Password,
    SecureNote,
    Document,
}

impl ItemKind {
    pub fn parse(s: &str) -> Option<Self> {
        serde_json::from_value(serde_json::Value::String(s.to_owned())).ok()
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::ApiCredential => "api-credential",
            Self::Password => "password",
            Self::SecureNote => "secure-note",
            Self::Document => "document",
        }
    }

    /// The field holding the value, which references point at.
    pub fn field(self) -> &'static str {
        match self {
            Self::ApiCredential => "credential",
            Self::Password => "password",
            Self::SecureNote | Self::Document => "notesPlain",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Save {
    #[serde(flatten)]
    pub token: Token,
    /// Vault ID.
    pub vault: String,
    pub title: String,
    pub kind: ItemKind,
    pub value: String,
    #[serde(default)]
    pub host: Option<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub notes: Option<String>,
    /// Replace this item's value instead of creating one.
    #[serde(default)]
    pub replace: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Saved {
    pub id: String,
    pub vault: Vault,
    pub title: String,
    /// `op://<vault>/<title>/<field>`.
    pub reference: String,
}

/// [`OpError::unopened`]'s detail.
const UNOPENED: &str = "the connection's token doesn't open with opd's key";

/// Why 1Password (or `opd`) refused.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, thiserror::Error)]
#[serde(tag = "code", rename_all = "snake_case")]
pub enum OpError {
    /// The token is invalid, expired or deleted: the connection is broken.
    #[error("1Password refused the service account token: {detail}")]
    Auth { detail: String },
    #[error("1Password is rate-limiting this token; retry in {retry_after}s")]
    RateLimited { retry_after: u64 },
    #[error("{detail}")]
    NotFound { detail: String },
    #[error("{detail}")]
    Invalid { detail: String },
    #[error("1Password: {detail}")]
    Failed { detail: String },
}

impl OpError {
    pub fn status(&self) -> u16 {
        match self {
            Self::Auth { .. } => 403,
            Self::RateLimited { .. } => 429,
            Self::NotFound { .. } => 404,
            Self::Invalid { .. } => 400,
            Self::Failed { .. } => 502,
        }
    }

    pub fn failed(detail: impl std::fmt::Display) -> Self {
        Self::Failed {
            detail: detail.to_string(),
        }
    }

    pub fn not_found(detail: impl std::fmt::Display) -> Self {
        Self::NotFound {
            detail: detail.to_string(),
        }
    }

    /// The token doesn't open with `opd`'s keys: sealed with a key it doesn't
    /// hold (yet, during a rotation, §8.7), or not by `opd` at all.
    pub fn unopened() -> Self {
        Self::invalid(UNOPENED)
    }

    pub fn is_unopened(&self) -> bool {
        matches!(self, Self::Invalid { detail } if detail == UNOPENED)
    }

    pub fn invalid(detail: impl std::fmt::Display) -> Self {
        Self::Invalid {
            detail: detail.to_string(),
        }
    }
}
