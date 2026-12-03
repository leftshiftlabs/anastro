//! The post-quantum half of anastro's hybrid signatures: ML-DSA-65 (FIPS 204)
//! beside the Ed25519 signature every signer already makes. A hybrid
//! signature verifies only if both halves do, so it holds while either
//! algorithm does.
//!
//! Each signer's ML-DSA key is derived from its Ed25519 seed, so no key is
//! added to any file, bundle or keychain. A quantum computer that breaks
//! Ed25519 recovers its signing scalar from the public key, not the seed the
//! scalar was hashed from, so the ML-DSA key stays out of reach.
//!
//! Verifiers pin a signer's ML-DSA key by its [`PqPublic::fingerprint`]
//! where the public key itself is too long to write down (config files), and
//! signatures then carry the public key.

use aws_lc_rs::signature::{
    KeyPair, ML_DSA_65, ML_DSA_65_SIGNING, PqdsaKeyPair, UnparsedPublicKey,
};
use data_encoding::{BASE64URL_NOPAD, HEXLOWER};

/// Bytes in an ML-DSA-65 public key.
pub const PUBLIC_LEN: usize = 1952;
/// Bytes in an ML-DSA-65 signature.
pub const SIGNATURE_LEN: usize = 3309;

/// What the ML-DSA half signs: the same message as the Ed25519 half, after
/// this prefix.
const DOMAIN: &[u8] = b"anastro-ml-dsa-65/1\n";
const DERIVE_SALT: &[u8] = b"anastro-ml-dsa-65-seed/1";
const FINGERPRINT_DOMAIN: &[u8] = b"anastro-ml-dsa-65-key/1\n";

#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    /// Not an ML-DSA-65 public key, signature or fingerprint.
    Malformed,
    /// The signature doesn't verify, or its key isn't the pinned one.
    BadSignature,
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Error::Malformed => "malformed ML-DSA-65 key or signature",
            Error::BadSignature => "the ML-DSA-65 signature doesn't verify",
        })
    }
}

impl std::error::Error for Error {}

/// A signer's ML-DSA-65 key.
pub struct PqKey(PqdsaKeyPair);

impl std::fmt::Debug for PqKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("PqKey").field(&self.public()).finish()
    }
}

impl PqKey {
    /// The ML-DSA key that goes with the Ed25519 key whose seed is `seed`.
    pub fn from_ed25519_seed(seed: &[u8; 32]) -> Self {
        use aws_lc_rs::hkdf::{HKDF_SHA256, KeyType, Salt};
        struct Len;
        impl KeyType for Len {
            fn len(&self) -> usize {
                32
            }
        }
        let mut ml_seed = [0u8; 32];
        Salt::new(HKDF_SHA256, DERIVE_SALT)
            .extract(seed)
            .expand(&[b"ML-DSA-65"], Len)
            .and_then(|okm| okm.fill(&mut ml_seed))
            .expect("32 bytes of HKDF-SHA256 output");
        let key = PqdsaKeyPair::from_seed(&ML_DSA_65_SIGNING, &ml_seed)
            .expect("any 32-byte seed makes an ML-DSA-65 key");
        ml_seed.fill(0);
        PqKey(key)
    }

    pub fn public(&self) -> PqPublic {
        PqPublic(self.0.public_key().as_ref().to_vec())
    }

    /// The ML-DSA half of a hybrid signature over `msg`: the exact bytes the
    /// Ed25519 half signs.
    pub fn sign(&self, msg: &[u8]) -> Vec<u8> {
        let mut sig = vec![0u8; SIGNATURE_LEN];
        let n = self
            .0
            .sign(&[DOMAIN, msg].concat(), &mut sig)
            .expect("ML-DSA-65 signs any message");
        sig.truncate(n);
        sig
    }
}

/// An ML-DSA-65 public key.
#[derive(Clone, PartialEq, Eq)]
pub struct PqPublic(Vec<u8>);

impl std::fmt::Debug for PqPublic {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "PqPublic({})", self.fingerprint())
    }
}

impl PqPublic {
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, Error> {
        if bytes.len() != PUBLIC_LEN {
            return Err(Error::Malformed);
        }
        Ok(PqPublic(bytes.to_vec()))
    }

    /// From [`PqPublic::to_base64`].
    pub fn from_base64(text: &str) -> Result<Self, Error> {
        let bytes = BASE64URL_NOPAD
            .decode(text.trim().as_bytes())
            .map_err(|_| Error::Malformed)?;
        Self::from_bytes(&bytes)
    }

    pub fn as_bytes(&self) -> &[u8] {
        &self.0
    }

    pub fn to_base64(&self) -> String {
        BASE64URL_NOPAD.encode(&self.0)
    }

    /// A short, pinnable name for the key: SHA-256 over it, hex.
    pub fn fingerprint(&self) -> Fingerprint {
        let digest = aws_lc_rs::digest::digest(
            &aws_lc_rs::digest::SHA256,
            &[FINGERPRINT_DOMAIN, &self.0].concat(),
        );
        Fingerprint(digest.as_ref().try_into().expect("SHA-256 is 32 bytes"))
    }

    /// That `sig` is this key's ML-DSA half over `msg`.
    pub fn verify(&self, msg: &[u8], sig: &[u8]) -> Result<(), Error> {
        if sig.len() != SIGNATURE_LEN {
            return Err(Error::Malformed);
        }
        UnparsedPublicKey::new(&ML_DSA_65, &self.0)
            .verify(&[DOMAIN, msg].concat(), sig)
            .map_err(|_| Error::BadSignature)
    }

    /// [`PqPublic::verify`], and that this is the key `pin` names.
    pub fn verify_pinned(&self, pin: &Fingerprint, msg: &[u8], sig: &[u8]) -> Result<(), Error> {
        if self.fingerprint() != *pin {
            return Err(Error::BadSignature);
        }
        self.verify(msg, sig)
    }
}

/// [`PqPublic::fingerprint`]: 64 hex characters.
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Fingerprint(pub [u8; 32]);

impl std::fmt::Display for Fingerprint {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&HEXLOWER.encode(&self.0))
    }
}

impl std::fmt::Debug for Fingerprint {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Fingerprint({self})")
    }
}

impl std::str::FromStr for Fingerprint {
    type Err = Error;

    fn from_str(s: &str) -> Result<Self, Error> {
        data_encoding::HEXLOWER_PERMISSIVE
            .decode(s.as_bytes())
            .ok()
            .and_then(|b| b.try_into().ok())
            .map(Fingerprint)
            .ok_or(Error::Malformed)
    }
}

/// Encodes an ML-DSA signature for a text format.
pub fn encode_signature(sig: &[u8]) -> String {
    BASE64URL_NOPAD.encode(sig)
}

/// From [`encode_signature`].
pub fn decode_signature(text: &str) -> Result<Vec<u8>, Error> {
    let sig = BASE64URL_NOPAD
        .decode(text.trim().as_bytes())
        .map_err(|_| Error::Malformed)?;
    if sig.len() != SIGNATURE_LEN {
        return Err(Error::Malformed);
    }
    Ok(sig)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn derived_keys_sign_and_verify() {
        let key = PqKey::from_ed25519_seed(&[7; 32]);
        let public = key.public();
        assert_eq!(public.as_bytes().len(), PUBLIC_LEN);
        assert_eq!(
            PqKey::from_ed25519_seed(&[7; 32]).public(),
            public,
            "deterministic"
        );
        assert_ne!(PqKey::from_ed25519_seed(&[8; 32]).public(), public);

        let sig = key.sign(b"message");
        assert_eq!(sig.len(), SIGNATURE_LEN);
        public.verify(b"message", &sig).unwrap();
        assert_eq!(public.verify(b"other", &sig), Err(Error::BadSignature));
        let mut bent = sig.clone();
        bent[100] ^= 1;
        assert_eq!(public.verify(b"message", &bent), Err(Error::BadSignature));
        assert_eq!(public.verify(b"message", &sig[1..]), Err(Error::Malformed));

        let pin = public.fingerprint();
        public.verify_pinned(&pin, b"message", &sig).unwrap();
        let other = PqKey::from_ed25519_seed(&[9; 32]);
        assert_eq!(
            other
                .public()
                .verify_pinned(&pin, b"message", &other.sign(b"message")),
            Err(Error::BadSignature),
            "a valid signature by another key"
        );
    }

    #[test]
    fn encodings_round_trip() {
        let key = PqKey::from_ed25519_seed(&[1; 32]);
        let public = key.public();
        assert_eq!(PqPublic::from_base64(&public.to_base64()).unwrap(), public);
        let pin = public.fingerprint();
        assert_eq!(pin.to_string().len(), 64);
        assert_eq!(pin.to_string().parse::<Fingerprint>().unwrap(), pin);
        assert!("abc".parse::<Fingerprint>().is_err());
        let sig = key.sign(b"m");
        assert_eq!(decode_signature(&encode_signature(&sig)).unwrap(), sig);
        assert!(decode_signature("AAAA").is_err());
        assert!(PqPublic::from_bytes(&[0; 10]).is_err());
    }
}
