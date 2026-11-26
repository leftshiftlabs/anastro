//! Envelope encryption for account credentials (§8.2, §17.1): each value is
//! sealed with its own random data key (XChaCha20-Poly1305), and that key is
//! wrapped by the org's key, derived from the cluster's inference KEK
//! (`inference/kek`). Both layers bind the account and credential version, so a
//! row copied onto another account, or an old version put back, fails to open.
//!
//! While the KEK is rotated (`anastroctl cluster bundle rekey --inference`),
//! `apid` holds the one before it too ([`Kek::with_previous`]): credentials
//! open with either, and [`Kek::rewrap`] moves a data key under the new one.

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
pub struct Kek {
    key: [u8; 32],
    /// The KEK before this one, during a rotation.
    previous: Option<Box<Kek>>,
}

/// A KEK's ID: the first 8 bytes of SHA-256 over a fixed label and the key,
/// hex, as `anastroctl cluster bundle rekey` computes it for every key it
/// rotates this way.
pub fn key_id(secret: &[u8]) -> String {
    use sha2::Digest;
    let mut h = Sha256::new();
    h.update(b"anastro kek id 1\0");
    h.update(secret);
    data_encoding::HEXLOWER.encode(&h.finalize()[..8])
}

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
        Self {
            key: bytes,
            previous: None,
        }
    }

    /// Also open what `previous` sealed, and [`Self::rewrap`] it under this
    /// KEK. The same key again is no previous one.
    pub fn with_previous(mut self, previous: Kek) -> Self {
        if previous.key != self.key {
            self.previous = Some(Box::new(Self::from_bytes(previous.key)));
        }
        self
    }

    pub fn id(&self) -> String {
        key_id(&self.key)
    }

    pub fn previous_id(&self) -> Option<String> {
        self.previous.as_deref().map(Self::id)
    }

    /// The secret's text: 32 bytes in base64 (padded or not, standard or URL
    /// alphabet) or hex, as `anastroctl cluster bundle init` writes it.
    pub fn parse(text: &str) -> Result<Self, CryptoError> {
        parse_key(text).map(Self::from_bytes)
    }

    pub fn generate() -> Self {
        Self::from_bytes(random())
    }

    fn org_key(&self, org: Uuid) -> XChaCha20Poly1305 {
        let mut key = [0u8; 32];
        Hkdf::<Sha256>::new(Some(b"anastro-inference/org/1"), &self.key)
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
        let dek = self
            .unwrap_dek(org, &aad, &sealed.wrapped_dek)
            .or_else(|e| match &self.previous {
                Some(p) => p.unwrap_dek(org, &aad, &sealed.wrapped_dek),
                None => Err(e),
            })?;
        decrypt(
            &XChaCha20Poly1305::new(&dek.into()),
            &sealed.ciphertext,
            &aad,
        )
    }

    fn unwrap_dek(&self, org: Uuid, aad: &[u8], wrapped: &[u8]) -> Result<[u8; 32], CryptoError> {
        decrypt(&self.org_key(org), wrapped, aad)?
            .try_into()
            .map_err(|_| CryptoError::Open)
    }

    /// A credential's data key wrapped again with this KEK, from the previous
    /// one; the ciphertext stays as it is. `None` if it's this KEK's already.
    pub fn rewrap(
        &self,
        org: Uuid,
        account: Uuid,
        version: i64,
        wrapped_dek: &[u8],
    ) -> Result<Option<Vec<u8>>, CryptoError> {
        let aad = aad(account, version);
        if self.unwrap_dek(org, &aad, wrapped_dek).is_ok() {
            return Ok(None);
        }
        let dek = self
            .previous
            .as_ref()
            .ok_or(CryptoError::Open)?
            .unwrap_dek(org, &aad, wrapped_dek)?;
        Ok(Some(encrypt(&self.org_key(org), &dek, &aad)))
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
    fn a_rotation_opens_both_and_moves_credentials_under_the_new_kek() {
        let old = Kek::generate();
        let (org, account) = (Uuid::now_v7(), Uuid::now_v7());
        let sealed = old.seal(org, account, 3, b"sk-secret");
        let new = Kek::generate();
        assert!(new.open(org, account, 3, &sealed).is_err());
        let both = new.clone().with_previous(old.clone());
        assert_eq!(both.previous_id(), Some(old.id()));
        assert_eq!(both.open(org, account, 3, &sealed).unwrap(), b"sk-secret");
        assert!(both.rewrap(org, account, 2, &sealed.wrapped_dek).is_err());
        let wrapped = both
            .rewrap(org, account, 3, &sealed.wrapped_dek)
            .unwrap()
            .unwrap();
        let moved = Sealed {
            wrapped_dek: wrapped,
            ciphertext: sealed.ciphertext.clone(),
        };
        assert_eq!(new.open(org, account, 3, &moved).unwrap(), b"sk-secret");
        assert_eq!(
            both.rewrap(org, account, 3, &moved.wrapped_dek).unwrap(),
            None
        );
        assert!(new.rewrap(org, account, 3, &sealed.wrapped_dek).is_err());
        assert_eq!(new.clone().with_previous(new.clone()).previous_id(), None);
        // The same IDs `anastroctl` and the integration keys compute.
        assert_eq!(Kek::from_bytes([7u8; 32]).id(), "2fa8def0280f1c4d");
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
