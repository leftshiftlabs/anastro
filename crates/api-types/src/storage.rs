//! Object storage (§12): what runners get to read and write the workspaces
//! store with, and the node API's store checks and migrations.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use time::OffsetDateTime;
use utoipa::ToSchema;

/// Read-only credentials for one org's objects (§12.3), minted at
/// `AcquireLease` and refreshed at `RenewLease`. They reach only `prefix`.
#[derive(Clone, Serialize, Deserialize, ToSchema)]
#[serde(tag = "provider", rename_all = "lowercase")]
pub enum TempCredentials {
    /// R2's temporary access credentials, or STS's for an S3 store.
    S3 {
        /// The S3 API endpoint, e.g. `https://<account>.r2.cloudflarestorage.com`.
        endpoint: String,
        region: String,
        bucket: String,
        /// Every key they may read starts with it: `<store prefix>o/<org>/`.
        prefix: String,
        path_style: bool,
        access_key_id: String,
        secret_access_key: String,
        session_token: Option<String>,
        #[serde(with = "time::serde::rfc3339")]
        expires_at: OffsetDateTime,
    },
    /// A `local` store (single-node clusters, §12.1): the directory, read
    /// from the same node. Nothing enforces read-only here but the runner.
    Local {
        path: String,
        prefix: String,
        #[serde(with = "time::serde::rfc3339")]
        expires_at: OffsetDateTime,
    },
}

impl TempCredentials {
    pub fn expires_at(&self) -> OffsetDateTime {
        match self {
            Self::S3 { expires_at, .. } | Self::Local { expires_at, .. } => *expires_at,
        }
    }

    pub fn prefix(&self) -> &str {
        match self {
            Self::S3 { prefix, .. } | Self::Local { prefix, .. } => prefix,
        }
    }
}

impl std::fmt::Debug for TempCredentials {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::S3 {
                endpoint,
                bucket,
                prefix,
                access_key_id,
                expires_at,
                ..
            } => f
                .debug_struct("S3")
                .field("endpoint", endpoint)
                .field("bucket", bucket)
                .field("prefix", prefix)
                .field("access_key_id", access_key_id)
                .field("expires_at", expires_at)
                .finish_non_exhaustive(),
            Self::Local {
                path,
                prefix,
                expires_at,
            } => f
                .debug_struct("Local")
                .field("path", path)
                .field("prefix", prefix)
                .field("expires_at", expires_at)
                .finish(),
        }
    }
}

/// A URL that stores one pack (§12.3): `PUT` it with `headers` and the pack
/// as the body before `expires_at`. It can't overwrite: a pack already
/// there answers 412, which means it's stored. For a `local` store the URL
/// is `file://`, written on the same node.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct PresignedPut {
    pub pack_id: String,
    pub url: String,
    pub headers: BTreeMap<String, String>,
    #[serde(with = "time::serde::rfc3339")]
    pub expires_at: OffsetDateTime,
}

/// One check of `POST /v1/storage/{store}/test`.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct StoreCheck {
    pub name: String,
    pub ok: bool,
    pub detail: Option<String>,
}

/// What a node found testing a store (§12.4).
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct StoreTest {
    pub node: String,
    pub store: String,
    pub checks: Vec<StoreCheck>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct StoreMigrateRequest {
    /// The store to copy every object to.
    pub to: String,
}

/// `POST /v1/storage/{store}/migrate`: every object copied, each verified by
/// BLAKE3 against the source.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct StoreMigrate {
    pub node: String,
    pub from: String,
    pub to: String,
    /// Objects copied.
    pub copied: u64,
    /// Objects the target already held, with the same contents.
    pub present: u64,
    pub bytes: u64,
}

/// Configured store metadata. Contains no credentials or secret references.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct OperationalStore {
    pub name: String,
    pub provider: String,
    pub read_only: bool,
    pub workspaces: bool,
    pub backups: bool,
}
