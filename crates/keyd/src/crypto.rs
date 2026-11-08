//! Sealing keys under keys (§13.13): XChaCha20-Poly1305, as the secret store
//! does (§8.2), with associated data naming what's sealed, so a sealed key
//! opens only as the org's (and lineage's) key of its kind. The format is
//! `anastro_agent_proto::dwfs_key::wrap`, which the engine's in-process
//! provider shares.

use anastro_agent_proto::dwfs_key::{KeyKind, wrap};
use uuid::Uuid;
use zeroize::Zeroizing;

/// A 256-bit key, wiped when dropped.
pub struct Key(Zeroizing<[u8; 32]>);

impl Key {
    pub fn random() -> Self {
        let mut k = Zeroizing::new([0u8; 32]);
        getrandom::fill(k.as_mut()).expect("the OS has randomness");
        Self(k)
    }

    pub fn from_slice(bytes: &[u8]) -> Option<Self> {
        let mut k = Zeroizing::new([0u8; 32]);
        if bytes.len() != 32 {
            return None;
        }
        k.copy_from_slice(bytes);
        Some(Self(k))
    }

    /// From a secret file's contents: 64 hex characters.
    pub fn from_hex(hex: &str) -> Option<Self> {
        let bytes = Zeroizing::new(
            data_encoding::HEXLOWER_PERMISSIVE
                .decode(hex.trim().as_bytes())
                .ok()?,
        );
        Self::from_slice(&bytes)
    }

    pub fn bytes(&self) -> &[u8; 32] {
        &self.0
    }

    /// Names the root key a KEK was sealed with, without revealing it.
    pub fn id(&self) -> [u8; 8] {
        let full = blake3::derive_key("anastro keyd root key id 1", self.bytes());
        full[..8].try_into().expect("8 bytes")
    }

    /// `version || nonce || ciphertext`.
    pub fn seal(&self, aad: &[u8], plaintext: &[u8]) -> Vec<u8> {
        wrap::seal(&self.0, aad, plaintext)
    }

    pub fn open(&self, aad: &[u8], sealed: &[u8]) -> Option<Zeroizing<Vec<u8>>> {
        wrap::open(&self.0, aad, sealed)
    }
}

/// What an org's KEK is sealed as, under the root key.
pub fn kek_aad(org: Uuid) -> Vec<u8> {
    [b"anastro/keyd/kek/1\0".as_slice(), org.as_bytes()].concat()
}

/// What an OCK or LMK is sealed as, under its org's KEK.
pub fn key_aad(org: Uuid, kind: KeyKind, lineage: Option<Uuid>) -> Vec<u8> {
    wrap::aad(org, kind, lineage)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opens_only_as_what_it_was_sealed_as() {
        let k = Key::random();
        let (org, lineage) = (Uuid::now_v7(), Uuid::now_v7());
        let aad = key_aad(org, KeyKind::Lmk, Some(lineage));
        let sealed = k.seal(&aad, b"secret");
        assert_eq!(k.open(&aad, &sealed).unwrap().as_slice(), b"secret");
        assert!(
            k.open(&key_aad(org, KeyKind::Lmk, Some(org)), &sealed)
                .is_none()
        );
        assert!(k.open(&key_aad(org, KeyKind::Ock, None), &sealed).is_none());
        assert!(Key::random().open(&aad, &sealed).is_none());
        assert!(k.open(&aad, &sealed[..10]).is_none());
        assert_eq!(
            Key::from_hex(&"ab".repeat(32)).unwrap().id(),
            Key::from_hex(&"AB".repeat(32)).unwrap().id()
        );
        assert!(Key::from_hex("ab").is_none());
    }
}
