//! Envelope encryption for integration credentials (§8.2): each value under
//! its own random data key (XChaCha20-Poly1305), that key under a key derived
//! from a 32-byte secret for one purpose. Both layers bind a context naming
//! the row (`github_app`, `git_token:<id>`), so a value copied onto another
//! row fails to open.

use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{XChaCha20Poly1305, XNonce};
use hkdf::Hkdf;
use sha2::Sha256;

const NONCE: usize = 24;

#[derive(Debug, thiserror::Error)]
pub enum SealError {
    #[error("the key must be 32 bytes, base64 or hex")]
    BadKey,
    #[error("the value doesn't decrypt with this key")]
    Open,
}

/// A key-encryption key for one purpose. Held in memory only.
#[derive(Clone)]
pub struct Kek(XChaCha20Poly1305);

impl std::fmt::Debug for Kek {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Kek(..)")
    }
}

/// A sealed value: the wrapped data key and the ciphertext, each a nonce and
/// then the encrypted bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sealed {
    pub wrapped_dek: Vec<u8>,
    pub ciphertext: Vec<u8>,
}

impl Sealed {
    /// One string (base64url): both parts, the wrapped key's length first.
    pub fn to_text(&self) -> String {
        let mut out = vec![self.wrapped_dek.len() as u8];
        out.extend_from_slice(&self.wrapped_dek);
        out.extend_from_slice(&self.ciphertext);
        data_encoding::BASE64URL_NOPAD.encode(&out)
    }

    pub fn from_text(text: &str) -> Result<Self, SealError> {
        let raw = data_encoding::BASE64URL_NOPAD
            .decode(text.trim().as_bytes())
            .map_err(|_| SealError::Open)?;
        let (&n, rest) = raw.split_first().ok_or(SealError::Open)?;
        if rest.len() < n as usize {
            return Err(SealError::Open);
        }
        let (wrapped, ct) = rest.split_at(n as usize);
        Ok(Self {
            wrapped_dek: wrapped.to_vec(),
            ciphertext: ct.to_vec(),
        })
    }
}

impl Kek {
    /// `purpose` separates keys derived from one secret
    /// (`anastro-integrations/1`, `anastro-opd/1`).
    pub fn from_bytes(secret: [u8; 32], purpose: &str) -> Self {
        let mut key = [0u8; 32];
        Hkdf::<Sha256>::new(Some(purpose.as_bytes()), &secret)
            .expand(b"kek", &mut key)
            .expect("32 bytes is a valid HKDF output length");
        Self(XChaCha20Poly1305::new(&key.into()))
    }

    /// The secret's text: 32 bytes in base64 (any alphabet, padded or not) or
    /// hex, as `anastroctl cluster bundle init` writes it.
    pub fn parse(text: &str, purpose: &str) -> Result<Self, SealError> {
        let text = text.trim();
        let encodings = [
            &data_encoding::BASE64URL_NOPAD,
            &data_encoding::BASE64URL,
            &data_encoding::BASE64,
            &data_encoding::BASE64_NOPAD,
            &data_encoding::HEXLOWER_PERMISSIVE,
        ];
        let bytes: [u8; 32] = encodings
            .iter()
            .find_map(|e| e.decode(text.as_bytes()).ok()?.try_into().ok())
            .ok_or(SealError::BadKey)?;
        Ok(Self::from_bytes(bytes, purpose))
    }

    pub fn generate(purpose: &str) -> Self {
        Self::from_bytes(random(), purpose)
    }

    pub fn seal(&self, context: &str, plaintext: &[u8]) -> Sealed {
        let dek: [u8; 32] = random();
        let aad = context.as_bytes();
        Sealed {
            wrapped_dek: encrypt(&self.0, &dek, aad),
            ciphertext: encrypt(&XChaCha20Poly1305::new(&dek.into()), plaintext, aad),
        }
    }

    pub fn open(&self, context: &str, sealed: &Sealed) -> Result<Vec<u8>, SealError> {
        let aad = context.as_bytes();
        let dek: [u8; 32] = decrypt(&self.0, &sealed.wrapped_dek, aad)?
            .try_into()
            .map_err(|_| SealError::Open)?;
        decrypt(
            &XChaCha20Poly1305::new(&dek.into()),
            &sealed.ciphertext,
            aad,
        )
    }

    pub fn seal_json<T: serde::Serialize>(&self, context: &str, value: &T) -> Sealed {
        self.seal(
            context,
            &serde_json::to_vec(value).expect("value serializes"),
        )
    }

    pub fn open_json<T: serde::de::DeserializeOwned>(
        &self,
        context: &str,
        sealed: &Sealed,
    ) -> Result<T, SealError> {
        serde_json::from_slice(&self.open(context, sealed)?).map_err(|_| SealError::Open)
    }
}

pub fn random<const N: usize>() -> [u8; N] {
    let mut bytes = [0u8; N];
    getrandom::fill(&mut bytes).expect("the OS random source works");
    bytes
}

fn encrypt(cipher: &XChaCha20Poly1305, plaintext: &[u8], aad: &[u8]) -> Vec<u8> {
    let nonce: [u8; NONCE] = random();
    let mut out = nonce.to_vec();
    out.extend(
        cipher
            .encrypt(
                &XNonce::from(nonce),
                Payload {
                    msg: plaintext,
                    aad,
                },
            )
            .expect("encryption of an in-memory buffer can't fail"),
    );
    out
}

fn decrypt(cipher: &XChaCha20Poly1305, data: &[u8], aad: &[u8]) -> Result<Vec<u8>, SealError> {
    if data.len() < NONCE {
        return Err(SealError::Open);
    }
    let (nonce, ct) = data.split_at(NONCE);
    let nonce: [u8; NONCE] = nonce.try_into().expect("split at the nonce length");
    cipher
        .decrypt(&XNonce::from(nonce), Payload { msg: ct, aad })
        .map_err(|_| SealError::Open)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn binds_context_purpose_and_key() {
        let secret = random();
        let kek = Kek::from_bytes(secret, "a");
        let sealed = kek.seal("row:1", b"ghs_token");
        assert!(!sealed.ciphertext.windows(9).any(|w| w == b"ghs_token"));
        assert_eq!(kek.open("row:1", &sealed).unwrap(), b"ghs_token");
        assert!(kek.open("row:2", &sealed).is_err());
        assert!(Kek::from_bytes(secret, "b").open("row:1", &sealed).is_err());
        let back = Sealed::from_text(&sealed.to_text()).unwrap();
        assert_eq!(back, sealed);
        assert!(Sealed::from_text("AAAA").is_ok_and(|s| kek.open("row:1", &s).is_err()));
        let hex = data_encoding::HEXLOWER.encode(&secret);
        assert_eq!(
            Kek::parse(&hex, "a")
                .unwrap()
                .open("row:1", &sealed)
                .unwrap(),
            b"ghs_token"
        );
        assert!(Kek::parse("c2hvcnQ", "a").is_err());
    }
}
