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

/// The built-in provider's wrapped-key format (§13.13), shared by `keyd`,
/// which wraps and unwraps, and the engine's in-process provider for tests
/// and tools holding a KEK. `wrapped` on the wire is these bytes, base64.
///
/// `0x01 || nonce (24) || XChaCha20-Poly1305(KEK, key)`, with associated data
/// naming the kind, org and (for an LMK) lineage, so a wrapped key opens only
/// as the key it was made as.
#[cfg(feature = "keys")]
pub mod wrap {
    use chacha20poly1305::aead::{Aead, KeyInit, Payload};
    use chacha20poly1305::{XChaCha20Poly1305, XNonce};
    use uuid::Uuid;
    use zeroize::Zeroizing;

    use super::KeyKind;

    const VERSION: u8 = 1;
    const NONCE: usize = 24;

    /// What an OCK or LMK is sealed as, under its org's KEK.
    pub fn aad(org: Uuid, kind: KeyKind, lineage: Option<Uuid>) -> Vec<u8> {
        let kind: &[u8] = match kind {
            KeyKind::Ock => b"anastro/keyd/ock/1\0",
            KeyKind::Lmk => b"anastro/keyd/lmk/1\0",
        };
        [
            kind,
            org.as_bytes(),
            lineage.as_ref().map_or(&[][..], |l| l.as_bytes()),
        ]
        .concat()
    }

    /// `version || nonce || ciphertext` of `plaintext` under `key`.
    pub fn seal(key: &[u8; 32], aad: &[u8], plaintext: &[u8]) -> Vec<u8> {
        let mut nonce = [0u8; NONCE];
        getrandom::fill(&mut nonce).expect("the OS has randomness");
        let ct = XChaCha20Poly1305::new(key.into())
            .encrypt(
                &XNonce::from(nonce),
                Payload {
                    msg: plaintext,
                    aad,
                },
            )
            .expect("sealing doesn't fail");
        [&[VERSION][..], &nonce, &ct].concat()
    }

    pub fn open(key: &[u8; 32], aad: &[u8], sealed: &[u8]) -> Option<Zeroizing<Vec<u8>>> {
        if sealed.len() < 1 + NONCE || sealed[0] != VERSION {
            return None;
        }
        let (nonce, ct) = sealed[1..].split_at(NONCE);
        XChaCha20Poly1305::new(key.into())
            .decrypt(
                &XNonce::from(<[u8; NONCE]>::try_from(nonce).ok()?),
                Payload { msg: ct, aad },
            )
            .ok()
            .map(Zeroizing::new)
    }

    /// Wrap an OCK (`lineage` none) or an LMK with the org's KEK.
    pub fn wrap_key(
        kek: &[u8; 32],
        kind: KeyKind,
        org: Uuid,
        lineage: Option<Uuid>,
        key: &[u8; 32],
    ) -> Vec<u8> {
        seal(kek, &aad(org, kind, lineage), key)
    }

    /// The key, if `wrapped` is one of this kind, org and lineage.
    pub fn unwrap_key(
        kek: &[u8; 32],
        kind: KeyKind,
        org: Uuid,
        lineage: Option<Uuid>,
        wrapped: &[u8],
    ) -> Option<Zeroizing<[u8; 32]>> {
        let plain = open(kek, &aad(org, kind, lineage), wrapped)?;
        let mut key = Zeroizing::new([0u8; 32]);
        if plain.len() != 32 {
            return None;
        }
        key.copy_from_slice(&plain);
        Some(key)
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn opens_only_as_what_it_was_wrapped_as() {
            let kek = [3u8; 32];
            let (org, lineage) = (Uuid::now_v7(), Uuid::now_v7());
            let w = wrap_key(&kek, KeyKind::Lmk, org, Some(lineage), &[9; 32]);
            assert_eq!(w.len(), 1 + NONCE + 32 + 16);
            let open = |kind, org, lineage| unwrap_key(&kek, kind, org, lineage, &w);
            assert_eq!(*open(KeyKind::Lmk, org, Some(lineage)).unwrap(), [9; 32]);
            assert!(open(KeyKind::Lmk, org, Some(org)).is_none());
            assert!(open(KeyKind::Ock, org, None).is_none());
            assert!(open(KeyKind::Lmk, lineage, Some(lineage)).is_none());
            assert!(unwrap_key(&[4; 32], KeyKind::Lmk, org, Some(lineage), &w).is_none());
            assert!(unwrap_key(&kek, KeyKind::Lmk, org, Some(lineage), &w[..10]).is_none());
        }
    }
}
