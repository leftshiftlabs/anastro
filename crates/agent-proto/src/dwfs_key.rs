//! `dwfs-key/1` (§5.2, §13.13): the built-in key provider, `keyd`, served on
//! every control-plane node's endpoint, which `machined` forwards to it.
//! Runners call it with a lease token ([`crate::lease`]) from the endpoint the
//! token names, to unwrap the keys their lease allows: an RW lease the org's
//! OCK and its lineage's LMK, an RO lease the LMK alone.
//!
//! Wrapped keys are opaque strings to everyone but the provider: the catalog
//! keeps them (`dwfs.orgs`, `dwfs.lineages`, §13.9) and hands them to runners
//! with the lease. Each is bound to its org, kind and lineage, so one can't
//! be unwrapped as another.
//!
//! The provider's own operations (generating keys, shredding an org) aren't
//! on this ALPN: `apid` reaches `keyd` for those over a local socket, with
//! the same JSON types.

use serde::{Deserialize, Serialize};
use uuid::Uuid;

pub const KEY_ALPN: &[u8] = b"dwfs-key/1";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum KeyKind {
    /// Org Chunk Key: block IDs and block keys for new writes. RW leases only.
    Ock,
    /// Lineage Metadata Key: tree nodes and snapshot objects.
    Lmk,
}

/// A wrapped key, as the catalog stores it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WrappedKey {
    pub kind: KeyKind,
    /// Set for an LMK: the lineage it belongs to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lineage: Option<Uuid>,
    pub wrapped: String,
}

/// `POST /v1/unwrap` on `dwfs-key/1`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UnwrapRequest {
    pub token: String,
    pub keys: Vec<WrappedKey>,
}

/// The keys in request order. `key` is 32 bytes, base64: keep it in memory
/// only, and zeroize it on lease release or expiry (§13.13).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UnwrapResponse {
    pub keys: Vec<UnwrappedKey>,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct UnwrappedKey {
    pub kind: KeyKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lineage: Option<Uuid>,
    pub key: String,
}

impl std::fmt::Debug for UnwrappedKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("UnwrappedKey")
            .field("kind", &self.kind)
            .field("lineage", &self.lineage)
            .finish_non_exhaustive()
    }
}

/// `POST /v1/orgs/{org}/keys` on `keyd`'s local socket: a new random key,
/// wrapped with the org's KEK (created first if the org has none). The
/// plaintext never leaves `keyd`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GenerateKey {
    pub kind: KeyKind,
    /// Required for an LMK.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lineage: Option<Uuid>,
}
