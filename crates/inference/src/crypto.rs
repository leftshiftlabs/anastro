//! Envelope encryption for account credentials (§8.2, §17.1): each value is
//! sealed with its own random data key (XChaCha20-Poly1305), and that key is
//! wrapped by the org's key, derived from the cluster's inference KEK
//! (`inference/kek`). Both layers bind the account and credential version, so a
//! row copied onto another account, or an old version put back, fails to open.

use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{XChaCha20Poly1305, XNonce};
use hkdf::Hkdf;
use sha2::Sha256;
use uuid::Uuid;

const NONCE: usize = 24;

#[derive(Debug, thiserror::Error)]
pub enum CryptoError {
    #[error("the inference key must be 32 bytes, base64 or hex")]
    BadKey,
    #[error("credential doesn't decrypt with this cluster's key")]
    Open,
}

/// The cluster's inference KEK. Held in `apid`'s memory only.
#[derive(Clone)]
pub struct Kek([u8; 32]);

impl std::fmt::Debug for Kek {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Kek(..)")
    }
}

/// A sealed credential, as stored in `inference.credentials`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sealed {
    /// Nonce, then the data key encrypted under the org key.
    pub wrapped_dek: Vec<u8>,
    /// Nonce, then the value encrypted under the data key.
    pub ciphertext: Vec<u8>,
}

impl Kek {
    pub fn from_bytes(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }

    /// The secret's text: 32 bytes in base64 (padded or not, standard or URL
    /// alphabet) or hex, as `anastroctl cluster bundle init` writes it.
    pub fn parse(text: &str) -> Result<Self, CryptoError> {
        parse_key(text).map(Self)
    }

    pub fn generate() -> Self {
        Self(random())
    }

    fn org_key(&self, org: Uuid) -> XChaCha20Poly1305 {
        let mut key = [0u8; 32];
        Hkdf::<Sha256>::new(Some(b"anastro-inference/org/1"), &self.0)
            .expand(org.as_bytes(), &mut key)
            .expect("32 bytes is a valid HKDF output length");
        XChaCha20Poly1305::new(&key.into())
    }

    pub fn seal(&self, org: Uuid, account: Uuid, version: i64, plaintext: &[u8]) -> Sealed {
        let aad = aad(account, version);
        let dek: [u8; 32] = random();
        Sealed {
            wrapped_dek: encrypt(&self.org_key(org), &dek, &aad),
            ciphertext: encrypt(&XChaCha20Poly1305::new(&dek.into()), plaintext, &aad),
        }
    }

    pub fn open(
        &self,
        org: Uuid,
        account: Uuid,
        version: i64,
        sealed: &Sealed,
    ) -> Result<Vec<u8>, CryptoError> {
        let aad = aad(account, version);
        let dek = decrypt(&self.org_key(org), &sealed.wrapped_dek, &aad)?;
        let dek: [u8; 32] = dek.try_into().map_err(|_| CryptoError::Open)?;
        decrypt(
            &XChaCha20Poly1305::new(&dek.into()),
            &sealed.ciphertext,
            &aad,
        )
    }
}

pub(crate) fn parse_key(text: &str) -> Result<[u8; 32], CryptoError> {
    let text = text.trim();
    let encodings = [
        &data_encoding::BASE64URL_NOPAD,
        &data_encoding::BASE64URL,
        &data_encoding::BASE64,
        &data_encoding::BASE64_NOPAD,
        &data_encoding::HEXLOWER_PERMISSIVE,
    ];
    encodings
        .iter()
        .find_map(|e| e.decode(text.as_bytes()).ok()?.try_into().ok())
        .ok_or(CryptoError::BadKey)
}

fn aad(account: Uuid, version: i64) -> Vec<u8> {
    let mut aad = b"anastro-inference/credential/1".to_vec();
    aad.extend_from_slice(account.as_bytes());
    aad.extend_from_slice(&version.to_be_bytes());
    aad
}

pub(crate) fn random<const N: usize>() -> [u8; N] {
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

fn decrypt(cipher: &XChaCha20Poly1305, data: &[u8], aad: &[u8]) -> Result<Vec<u8>, CryptoError> {
    if data.len() < NONCE {
        return Err(CryptoError::Open);
    }
    let (nonce, ct) = data.split_at(NONCE);
    let nonce: [u8; NONCE] = nonce.try_into().expect("split at the nonce length");
    cipher
        .decrypt(&XNonce::from(nonce), Payload { msg: ct, aad })
        .map_err(|_| CryptoError::Open)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seals_and_binds_account_version_and_org() {
        let kek = Kek::generate();
        let (org, account) = (Uuid::now_v7(), Uuid::now_v7());
        let sealed = kek.seal(org, account, 3, b"sk-secret");
        assert!(!sealed.ciphertext.windows(9).any(|w| w == b"sk-secret"));
        assert_eq!(kek.open(org, account, 3, &sealed).unwrap(), b"sk-secret");
        assert!(kek.open(org, account, 2, &sealed).is_err());
        assert!(kek.open(org, Uuid::now_v7(), 3, &sealed).is_err());
        assert!(kek.open(Uuid::now_v7(), account, 3, &sealed).is_err());
        assert!(Kek::generate().open(org, account, 3, &sealed).is_err());
    }

    #[test]
    fn parses_keys() {
        let raw = [7u8; 32];
        for text in [
            data_encoding::BASE64URL_NOPAD.encode(&raw),
            data_encoding::BASE64.encode(&raw),
            data_encoding::HEXLOWER.encode(&raw),
        ] {
            assert_eq!(parse_key(&format!("{text}\n")).unwrap(), raw);
        }
        assert!(Kek::parse("c2hvcnQ").is_err());
    }
}
