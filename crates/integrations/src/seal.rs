//! Envelope encryption for integration credentials (§8.2): each value under
//! its own random data key (XChaCha20-Poly1305), that key under a key derived
//! from a 32-byte secret for one purpose. Both layers bind a context naming
//! the row (`github_app`, `git_token:<id>`), so a value copied onto another
//! row fails to open.
//!
//! An org's rows wrap their data keys with the org's own key instead, derived
//! from the secret's with HKDF over the org's ID (as `inference/kek`'s are),
//! so a value sealed for one org doesn't open for another. Their wrapped key
//! starts with [`ORG_KEYED`]; one without it (sealed before org keys, 72
//! bytes) still opens with the cluster's key, and [`Kek::rewrap_for_org`]
//! moves it under the org's, leaving the ciphertext as it was.
//!
//! While a key is rotated (`anastroctl cluster bundle rekey`), a `Kek` holds
//! the one before it too ([`Kek::with_previous`]): values open with either,
//! and [`Kek::rewrap`] moves a data key under the new one.

use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{XChaCha20Poly1305, XNonce};
use hkdf::Hkdf;
use sha2::Sha256;
use uuid::Uuid;

const NONCE: usize = 24;

/// The first byte of a data key wrapped with an org's key. A key wrapped with
/// the cluster's is a nonce and the encrypted key alone: 72 bytes.
pub const ORG_KEYED: u8 = 0x01;
const CLUSTER_WRAPPED: usize = NONCE + 32 + 16;

#[derive(Debug, thiserror::Error)]
pub enum SealError {
    #[error("the key must be 32 bytes, base64 or hex")]
    BadKey,
    #[error("the value doesn't decrypt with this key")]
    Open,
}

/// A key-encryption key for one purpose. Held in memory only.
#[derive(Clone)]
pub struct Kek {
    key: [u8; 32],
    cipher: XChaCha20Poly1305,
    /// The secret's ID ([`key_id`]); empty for an org's key.
    id: String,
    /// The key before this one, during a rotation.
    previous: Option<Box<Kek>>,
}

/// A 32-byte secret's ID: the first 8 bytes of SHA-256 over a fixed label
/// and the secret, hex. What `anastroctl cluster bundle rekey` waits to see
/// a node report, so the same for every key it rotates this way.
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

/// A sealed value: the wrapped data key and the ciphertext, each a nonce and
/// then the encrypted bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sealed {
    pub wrapped_dek: Vec<u8>,
    pub ciphertext: Vec<u8>,
}

impl Sealed {
    /// Whether its data key is wrapped with an org's key.
    pub fn org_keyed(&self) -> bool {
        self.wrapped_dek.len() == CLUSTER_WRAPPED + 1 && self.wrapped_dek[0] == ORG_KEYED
    }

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
        let mut kek = Self::from_key(key);
        kek.id = key_id(&secret);
        kek
    }

    fn from_key(key: [u8; 32]) -> Self {
        Self {
            cipher: XChaCha20Poly1305::new(&key.into()),
            key,
            id: String::new(),
            previous: None,
        }
    }

    /// Also open what `previous` sealed, and [`Self::rewrap`] it under this
    /// key. The same key again is no previous one.
    pub fn with_previous(mut self, previous: Kek) -> Self {
        if previous.id != self.id {
            self.previous = Some(Box::new(previous.without_previous()));
        }
        self
    }

    fn without_previous(mut self) -> Self {
        self.previous = None;
        self
    }

    /// This key's ID ([`key_id`] of its secret).
    pub fn id(&self) -> &str {
        &self.id
    }

    /// The previous key's ID, while it's held.
    pub fn previous_id(&self) -> Option<&str> {
        self.previous.as_deref().map(|p| p.id.as_str())
    }

    /// The org's own key, derived from this one.
    fn org(&self, org: Uuid) -> Self {
        let mut key = [0u8; 32];
        Hkdf::<Sha256>::new(Some(b"anastro-seal/org/1"), &self.key)
            .expand(org.as_bytes(), &mut key)
            .expect("32 bytes is a valid HKDF output length");
        Self::from_key(key)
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

    /// Seal a value that isn't an org's (the GitHub App's key, a user's
    /// token) with the cluster's key.
    pub fn seal(&self, context: &str, plaintext: &[u8]) -> Sealed {
        let dek: [u8; 32] = random();
        let aad = context.as_bytes();
        Sealed {
            wrapped_dek: encrypt(&self.cipher, &dek, aad),
            ciphertext: encrypt(&XChaCha20Poly1305::new(&dek.into()), plaintext, aad),
        }
    }

    /// Open a value sealed with [`Kek::seal`], by this key or the previous.
    pub fn open(&self, context: &str, sealed: &Sealed) -> Result<Vec<u8>, SealError> {
        if sealed.org_keyed() {
            return Err(SealError::Open);
        }
        self.open_with(context, &sealed.wrapped_dek, &sealed.ciphertext)
            .or_else(|e| match &self.previous {
                Some(p) => p.open(context, sealed),
                None => Err(e),
            })
    }

    /// Seal an org's value with the org's key.
    pub fn seal_for_org(&self, org: Uuid, context: &str, plaintext: &[u8]) -> Sealed {
        let mut sealed = self.org(org).seal(context, plaintext);
        sealed.wrapped_dek.insert(0, ORG_KEYED);
        sealed
    }

    /// Open an org's value: with the org's key, or the cluster's if it was
    /// sealed before org keys.
    pub fn open_for_org(
        &self,
        org: Uuid,
        context: &str,
        sealed: &Sealed,
    ) -> Result<Vec<u8>, SealError> {
        if sealed.org_keyed() {
            self.org(org)
                .open_with(context, &sealed.wrapped_dek[1..], &sealed.ciphertext)
                .or_else(|e| match &self.previous {
                    Some(p) => p.open_for_org(org, context, sealed),
                    None => Err(e),
                })
        } else {
            self.open(context, sealed)
        }
    }

    /// A data key, opened with this key alone (not the previous): the org's
    /// for an org-keyed one, which needs `org`.
    fn unwrap_dek(
        &self,
        org: Option<Uuid>,
        context: &str,
        wrapped_dek: &[u8],
    ) -> Result<Vec<u8>, SealError> {
        let aad = context.as_bytes();
        let dek = if wrapped_dek.len() == CLUSTER_WRAPPED + 1 && wrapped_dek[0] == ORG_KEYED {
            let org = org.ok_or(SealError::Open)?;
            decrypt(&self.org(org).cipher, &wrapped_dek[1..], aad)?
        } else {
            decrypt(&self.cipher, wrapped_dek, aad)?
        };
        if dek.len() != 32 {
            return Err(SealError::Open);
        }
        Ok(dek)
    }

    /// Whether a data key opens with this key itself, not only the previous.
    pub fn opens_with_current(&self, org: Option<Uuid>, context: &str, wrapped_dek: &[u8]) -> bool {
        self.unwrap_dek(org, context, wrapped_dek).is_ok()
    }

    /// A data key wrapped again with this key, org-keyed (with `org`'s key)
    /// or the cluster's as `org_keyed` says, from this key or the previous;
    /// the ciphertext stays as it is. `None` if it's already so.
    pub fn rewrap(
        &self,
        org: Option<Uuid>,
        org_keyed: bool,
        context: &str,
        wrapped_dek: &[u8],
    ) -> Result<Option<Vec<u8>>, SealError> {
        let is_org = wrapped_dek.len() == CLUSTER_WRAPPED + 1 && wrapped_dek[0] == ORG_KEYED;
        let dek = match self.unwrap_dek(org, context, wrapped_dek) {
            Ok(_) if is_org == org_keyed => return Ok(None),
            Ok(dek) => dek,
            Err(e) => match &self.previous {
                Some(p) => p.unwrap_dek(org, context, wrapped_dek)?,
                None => return Err(e),
            },
        };
        let aad = context.as_bytes();
        Ok(Some(if org_keyed {
            let org = org.ok_or(SealError::Open)?;
            let mut out = vec![ORG_KEYED];
            out.extend(encrypt(&self.org(org).cipher, &dek, aad));
            out
        } else {
            encrypt(&self.cipher, &dek, aad)
        }))
    }

    /// The data key of an org's value sealed with the cluster's key, wrapped
    /// again with the org's; the ciphertext stays as it is. `None` if it's
    /// the org's already.
    pub fn rewrap_for_org(
        &self,
        org: Uuid,
        context: &str,
        wrapped_dek: &[u8],
    ) -> Result<Option<Vec<u8>>, SealError> {
        if wrapped_dek.len() == CLUSTER_WRAPPED + 1 && wrapped_dek[0] == ORG_KEYED {
            return Ok(None);
        }
        self.rewrap(Some(org), true, context, wrapped_dek)
    }

    fn open_with(
        &self,
        context: &str,
        wrapped_dek: &[u8],
        ciphertext: &[u8],
    ) -> Result<Vec<u8>, SealError> {
        let aad = context.as_bytes();
        let dek: [u8; 32] = decrypt(&self.cipher, wrapped_dek, aad)?
            .try_into()
            .map_err(|_| SealError::Open)?;
        decrypt(&XChaCha20Poly1305::new(&dek.into()), ciphertext, aad)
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

    pub fn seal_json_for_org<T: serde::Serialize>(
        &self,
        org: Uuid,
        context: &str,
        value: &T,
    ) -> Sealed {
        self.seal_for_org(
            org,
            context,
            &serde_json::to_vec(value).expect("value serializes"),
        )
    }

    pub fn open_json_for_org<T: serde::de::DeserializeOwned>(
        &self,
        org: Uuid,
        context: &str,
        sealed: &Sealed,
    ) -> Result<T, SealError> {
        serde_json::from_slice(&self.open_for_org(org, context, sealed)?)
            .map_err(|_| SealError::Open)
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

    #[test]
    fn org_values_open_for_their_org_alone() {
        let kek = Kek::generate("a");
        let (a, b) = (Uuid::now_v7(), Uuid::now_v7());
        let sealed = kek.seal_for_org(a, "row:1", b"lin_token");
        assert!(sealed.org_keyed());
        assert_eq!(kek.open_for_org(a, "row:1", &sealed).unwrap(), b"lin_token");
        assert!(kek.open_for_org(b, "row:1", &sealed).is_err());
        assert!(kek.open_for_org(a, "row:2", &sealed).is_err());
        assert!(kek.open("row:1", &sealed).is_err(), "not the cluster's");
        let back = Sealed::from_text(&sealed.to_text()).unwrap();
        assert_eq!(kek.open_for_org(a, "row:1", &back).unwrap(), b"lin_token");
        // Another purpose's org key is another key.
        let other = Kek::from_bytes(kek.key, "b");
        assert!(other.open_for_org(a, "row:1", &sealed).is_err());
    }

    #[test]
    fn cluster_sealed_org_values_open_and_move_under_the_org() {
        let kek = Kek::generate("a");
        let (a, b) = (Uuid::now_v7(), Uuid::now_v7());
        // Sealed before org keys.
        let old = kek.seal("row:1", b"ghs_token");
        assert!(!old.org_keyed());
        assert_eq!(kek.open_for_org(a, "row:1", &old).unwrap(), b"ghs_token");
        assert!(kek.rewrap_for_org(a, "row:2", &old.wrapped_dek).is_err());
        let wrapped = kek
            .rewrap_for_org(a, "row:1", &old.wrapped_dek)
            .unwrap()
            .unwrap();
        let new = Sealed {
            wrapped_dek: wrapped,
            ciphertext: old.ciphertext.clone(),
        };
        assert!(new.org_keyed());
        assert_eq!(kek.open_for_org(a, "row:1", &new).unwrap(), b"ghs_token");
        assert!(kek.open_for_org(b, "row:1", &new).is_err());
        assert!(kek.open("row:1", &new).is_err());
        // Again: nothing to do.
        assert_eq!(
            kek.rewrap_for_org(a, "row:1", &new.wrapped_dek).unwrap(),
            None
        );
    }

    #[test]
    fn a_rotation_opens_both_and_moves_everything_under_the_new_key() {
        let old = Kek::generate("a");
        let org = Uuid::now_v7();
        let cluster = old.seal("row:1", b"app_key");
        let orgs = old.seal_for_org(org, "row:2", b"lin_token");

        let new = Kek::generate("a");
        assert!(new.open("row:1", &cluster).is_err());
        let both = new.clone().with_previous(old.clone());
        assert_eq!(both.previous_id(), Some(old.id()));
        assert_eq!(both.open("row:1", &cluster).unwrap(), b"app_key");
        assert_eq!(
            both.open_for_org(org, "row:2", &orgs).unwrap(),
            b"lin_token"
        );
        assert!(!both.opens_with_current(None, "row:1", &cluster.wrapped_dek));

        // Each keeps its format, under the new key.
        let c = both
            .rewrap(None, false, "row:1", &cluster.wrapped_dek)
            .unwrap()
            .unwrap();
        let o = both
            .rewrap(Some(org), true, "row:2", &orgs.wrapped_dek)
            .unwrap()
            .unwrap();
        let c = Sealed {
            wrapped_dek: c,
            ciphertext: cluster.ciphertext.clone(),
        };
        let o = Sealed {
            wrapped_dek: o,
            ciphertext: orgs.ciphertext.clone(),
        };
        assert!(!c.org_keyed() && o.org_keyed());
        assert_eq!(new.open("row:1", &c).unwrap(), b"app_key");
        assert_eq!(new.open_for_org(org, "row:2", &o).unwrap(), b"lin_token");
        assert!(both.opens_with_current(Some(org), "row:2", &o.wrapped_dek));
        assert_eq!(
            both.rewrap(None, false, "row:1", &c.wrapped_dek).unwrap(),
            None
        );
        // A cluster-wrapped one under the old key goes straight to the org's.
        let moved = both
            .rewrap(Some(org), true, "row:1", &cluster.wrapped_dek)
            .unwrap()
            .unwrap();
        let moved = Sealed {
            wrapped_dek: moved,
            ciphertext: cluster.ciphertext.clone(),
        };
        assert_eq!(new.open_for_org(org, "row:1", &moved).unwrap(), b"app_key");
        // Neither key: an error, and the context still binds.
        assert!(
            both.rewrap(None, false, "row:9", &cluster.wrapped_dek)
                .is_err()
        );
        assert!(
            Kek::generate("a")
                .rewrap(None, false, "row:1", &cluster.wrapped_dek)
                .is_err()
        );
        // The same key twice isn't a rotation.
        assert_eq!(new.clone().with_previous(new.clone()).previous_id(), None);
    }

    #[test]
    fn key_ids_are_fixed() {
        assert_eq!(key_id(&[7u8; 32]), key_id(&[7u8; 32]));
        assert_ne!(key_id(&[7u8; 32]), key_id(&[8u8; 32]));
        let kek = Kek::from_bytes([7u8; 32], "a");
        assert_eq!(kek.id(), key_id(&[7u8; 32]));
        assert_eq!(kek.id(), Kek::from_bytes([7u8; 32], "b").id());
        assert_eq!(key_id(&[7u8; 32]), KEY_ID_OF_SEVENS);
    }

    /// `key_id([7; 32])`, which `anastroctl` checks it computes too.
    const KEY_ID_OF_SEVENS: &str = "2fa8def0280f1c4d";
}
