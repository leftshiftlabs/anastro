//! Sealing keys under keys (§13.13): XChaCha20-Poly1305, as the secret store
//! does (§8.2), with associated data naming what's sealed, so a sealed key
//! opens only as the org's (and lineage's) key of its kind.

use anastro_agent_proto::dwfs_key::KeyKind;
use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{XChaCha20Poly1305, XNonce};
use uuid::Uuid;
use zeroize::Zeroizing;

const VERSION: u8 = 1;
const NONCE: usize = 24;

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
        let mut nonce = [0u8; NONCE];
        getrandom::fill(&mut nonce).expect("the OS has randomness");
        let ct = XChaCha20Poly1305::new(self.0.as_ref().into())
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

    pub fn open(&self, aad: &[u8], sealed: &[u8]) -> Option<Zeroizing<Vec<u8>>> {
        if sealed.len() < 1 + NONCE || sealed[0] != VERSION {
            return None;
        }
        let (nonce, ct) = sealed[1..].split_at(NONCE);
        XChaCha20Poly1305::new(self.0.as_ref().into())
            .decrypt(
                &XNonce::from(<[u8; NONCE]>::try_from(nonce).ok()?),
                Payload { msg: ct, aad },
            )
            .ok()
            .map(Zeroizing::new)
    }
}

/// What an org's KEK is sealed as, under the root key.
pub fn kek_aad(org: Uuid) -> Vec<u8> {
    [b"anastro/keyd/kek/1\0".as_slice(), org.as_bytes()].concat()
}

/// What an OCK or LMK is sealed as, under its org's KEK.
pub fn key_aad(org: Uuid, kind: KeyKind, lineage: Option<Uuid>) -> Vec<u8> {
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
