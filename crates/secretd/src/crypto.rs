//! Envelope encryption for the cluster secret store (§8.2): each version of
//! a secret is sealed with a fresh random data key (DEK), and the DEK with
//! the KEK. Both are XChaCha20-Poly1305 (random 192-bit nonces, so no nonce
//! bookkeeping), `version || nonce || ciphertext || tag`, with associated
//! data naming the path and version, so a row copied to another path or
//! version doesn't open, and a DEK opens only for the value it sealed.

use anastro_db::secrets::Sealed;
use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{XChaCha20Poly1305, XNonce};
use zeroize::Zeroizing;

const FORMAT: u8 = 1;
const NONCE: usize = 24;

/// A 256-bit key, wiped when dropped.
pub struct Key(Zeroizing<[u8; 32]>);

impl Key {
    pub fn random() -> Self {
        let mut k = Zeroizing::new([0u8; 32]);
        getrandom::fill(k.as_mut()).expect("the OS has randomness");
        Self(k)
    }

    fn from_slice(bytes: &[u8]) -> Option<Self> {
        let k: [u8; 32] = bytes.try_into().ok()?;
        Some(Self(Zeroizing::new(k)))
    }

    /// From a secret file's contents (`secrets/kek`): 64 hex characters.
    pub fn from_hex(hex: &str) -> Option<Self> {
        let bytes = Zeroizing::new(
            data_encoding::HEXLOWER_PERMISSIVE
                .decode(hex.trim().as_bytes())
                .ok()?,
        );
        Self::from_slice(&bytes)
    }

    /// Names the KEK that wrapped a DEK without revealing it: 8 bytes.
    pub fn id(&self) -> Vec<u8> {
        blake3::derive_key("anastro secretd kek id 1", self.0.as_ref())[..8].to_vec()
    }

    fn seal(&self, aad: &[u8], plaintext: &[u8]) -> Vec<u8> {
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
        [&[FORMAT][..], &nonce, &ct].concat()
    }

    fn open(&self, aad: &[u8], sealed: &[u8]) -> Option<Zeroizing<Vec<u8>>> {
        if sealed.len() < 1 + NONCE || sealed[0] != FORMAT {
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

/// A generated value for `rotate`: 32 random bytes, hex, as `secret init`
/// makes keys.
pub fn random_hex() -> Zeroizing<String> {
    Zeroizing::new(data_encoding::HEXLOWER.encode(Key::random().0.as_ref()))
}

fn aad(what: &[u8], path: &str, version: i32) -> Vec<u8> {
    [what, path.as_bytes(), b"\0", &version.to_be_bytes()].concat()
}

fn value_aad(path: &str, version: i32) -> Vec<u8> {
    aad(b"anastro/secrets/value/1\0", path, version)
}

fn dek_aad(path: &str, version: i32) -> Vec<u8> {
    aad(b"anastro/secrets/dek/1\0", path, version)
}

/// `value` as `path`'s `version`, under a new DEK wrapped by `kek`.
pub fn seal(kek: &Key, path: &str, version: i32, value: &[u8]) -> Sealed {
    let dek = Key::random();
    Sealed {
        ciphertext: dek.seal(&value_aad(path, version), value),
        wrapped_dek: kek.seal(&dek_aad(path, version), dek.0.as_ref()),
        kek_id: kek.id(),
    }
}

/// The value `sealed` holds, if `kek` wrapped its DEK and it's `path`'s
/// `version`.
pub fn open(kek: &Key, path: &str, version: i32, sealed: &Sealed) -> Option<Zeroizing<Vec<u8>>> {
    let dek = Key::from_slice(&kek.open(&dek_aad(path, version), &sealed.wrapped_dek)?)?;
    dek.open(&value_aad(path, version), &sealed.ciphertext)
}

/// A DEK `old` wrapped, wrapped by `new` instead (§8.3). The DEK, and so
/// the ciphertext, stays as it is.
pub fn rewrap(old: &Key, new: &Key, path: &str, version: i32, wrapped: &[u8]) -> Option<Vec<u8>> {
    let aad = dek_aad(path, version);
    let dek = old.open(&aad, wrapped)?;
    Some(new.seal(&aad, &dek))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opens_only_as_what_it_was_sealed_as() {
        let kek = Key::random();
        let s = seal(&kek, "a/b", 2, b"hunter2");
        assert_eq!(s.kek_id, kek.id());
        assert_eq!(open(&kek, "a/b", 2, &s).unwrap().as_slice(), b"hunter2");
        assert!(open(&kek, "a/c", 2, &s).is_none(), "another path");
        assert!(open(&kek, "a/b", 1, &s).is_none(), "another version");
        assert!(open(&Key::random(), "a/b", 2, &s).is_none(), "another KEK");
        // A DEK from another row doesn't open this one's value.
        let other = seal(&kek, "a/b", 2, b"x");
        let mixed = Sealed {
            wrapped_dek: other.wrapped_dek,
            ..s.clone()
        };
        assert!(open(&kek, "a/b", 2, &mixed).is_none());
        // Each seal has its own DEK and nonce.
        assert_ne!(seal(&kek, "a/b", 2, b"hunter2").ciphertext, s.ciphertext);
        assert!(!s.ciphertext.windows(7).any(|w| w == b"hunter2"));
    }

    #[test]
    fn rewrapping_keeps_the_value() {
        let (old, new) = (Key::random(), Key::random());
        let s = seal(&old, "a/b", 1, b"v");
        let wrapped = rewrap(&old, &new, "a/b", 1, &s.wrapped_dek).unwrap();
        let moved = Sealed {
            wrapped_dek: wrapped,
            kek_id: new.id(),
            ..s.clone()
        };
        assert_eq!(open(&new, "a/b", 1, &moved).unwrap().as_slice(), b"v");
        assert!(open(&old, "a/b", 1, &moved).is_none());
        assert!(rewrap(&new, &old, "a/b", 1, &s.wrapped_dek).is_none());
        assert_eq!(
            Key::from_hex(&"ab".repeat(32)).unwrap().id(),
            Key::from_hex(&"AB".repeat(32)).unwrap().id()
        );
        assert!(Key::from_hex("ab").is_none());
    }
}
