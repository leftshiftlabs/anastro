//! DWFS lease tokens (§13.10): what `apid` hands a runner with each lease, and
//! what the runner shows the key provider (§13.13) and its peers (§13.8).
//!
//! A token is `dwfs2.<claims>.<signature>`, both base64url without padding:
//! the claims as JSON, and an Ed25519 signature over [`DOMAIN`] followed by
//! the claims' bytes. `apid` issues them (`anastro_dwfs_control::token`). The signing key is the cluster secret
//! `dwfs/lease_signing_key` (a 32-byte seed, hex), held by `apid` alone;
//! anyone with its public half can verify, so `keyd` and runners never get
//! the means to mint one.

use data_encoding::{BASE64URL_NOPAD, HEXLOWER_PERMISSIVE};
use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};
use serde::{Deserialize, Serialize};
use time::OffsetDateTime;
use uuid::Uuid;

/// Prefixed to the claims before signing, so a signature over a token can't
/// be mistaken for one over anything else the key might sign.
pub const DOMAIN: &[u8] = b"anastro-dwfs-lease/2\n";

const PREFIX: &str = "dwfs2.";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LeaseMode {
    Rw,
    Ro,
}

/// What a lease token is bound to (§13.10).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LeaseClaims {
    /// The lease, for the key provider's log of every unwrap.
    pub lease: Uuid,
    pub org: Uuid,
    pub workspace: Uuid,
    pub lineage: Uuid,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<Uuid>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshot: Option<String>,
    pub mode: LeaseMode,
    pub epoch: u64,
    /// The grant generation for an RO lease; zero for RW.
    #[serde(default)]
    pub grant_generation: u64,
    /// The runner's iroh endpoint ID, as `EndpointId`'s `Display` writes it.
    /// Only a connection from it may use the token.
    pub runner: String,
    #[serde(rename = "exp", with = "time::serde::timestamp")]
    pub expires_at: OffsetDateTime,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LeaseError {
    Malformed,
    BadSignature,
    Expired,
    BadKey,
}

impl std::fmt::Display for LeaseError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Malformed => "malformed lease token",
            Self::BadSignature => "lease token signature doesn't verify",
            Self::Expired => "lease token expired",
            Self::BadKey => "not a lease signing key (32 bytes, hex)",
        })
    }
}

impl std::error::Error for LeaseError {}

/// Signs lease tokens: `apid`'s, from `dwfs/lease_signing_key`.
pub struct LeaseSigner(SigningKey);

impl LeaseSigner {
    /// From the secret's contents: 64 hex characters.
    pub fn from_hex(secret: &str) -> Result<Self, LeaseError> {
        Ok(Self(SigningKey::from_bytes(&key32(secret)?)))
    }

    pub fn sign(&self, claims: &LeaseClaims) -> String {
        let json = serde_json::to_vec(claims).expect("claims serialize");
        let sig = self.0.sign(&message(&json));
        format!(
            "{PREFIX}{}.{}",
            BASE64URL_NOPAD.encode(&json),
            BASE64URL_NOPAD.encode(&sig.to_bytes())
        )
    }

    pub fn verifier(&self) -> LeaseVerifier {
        LeaseVerifier(self.0.verifying_key())
    }
}

/// Verifies lease tokens with the signing key's public half.
#[derive(Debug, Clone)]
pub struct LeaseVerifier(VerifyingKey);

impl LeaseVerifier {
    /// From the public key, 64 hex characters.
    pub fn from_public_hex(public: &str) -> Result<Self, LeaseError> {
        VerifyingKey::from_bytes(&key32(public)?)
            .map(Self)
            .map_err(|_| LeaseError::BadKey)
    }

    pub fn public_hex(&self) -> String {
        HEXLOWER_PERMISSIVE.encode(self.0.as_bytes())
    }

    /// The token's claims, if `apid` signed it and it hasn't expired at `now`.
    /// The caller still checks `runner` against the connection it came on.
    pub fn verify(&self, token: &str, now: OffsetDateTime) -> Result<LeaseClaims, LeaseError> {
        let (claims, sig) = token
            .strip_prefix(PREFIX)
            .and_then(|t| t.split_once('.'))
            .ok_or(LeaseError::Malformed)?;
        let json = BASE64URL_NOPAD
            .decode(claims.as_bytes())
            .map_err(|_| LeaseError::Malformed)?;
        let sig: [u8; 64] = BASE64URL_NOPAD
            .decode(sig.as_bytes())
            .ok()
            .and_then(|s| s.try_into().ok())
            .ok_or(LeaseError::Malformed)?;
        self.0
            .verify_strict(&message(&json), &Signature::from_bytes(&sig))
            .map_err(|_| LeaseError::BadSignature)?;
        let claims: LeaseClaims =
            serde_json::from_slice(&json).map_err(|_| LeaseError::Malformed)?;
        if claims.expires_at <= now {
            return Err(LeaseError::Expired);
        }
        Ok(claims)
    }
}

fn message(json: &[u8]) -> Vec<u8> {
    [DOMAIN, json].concat()
}

fn key32(hex: &str) -> Result<[u8; 32], LeaseError> {
    HEXLOWER_PERMISSIVE
        .decode(hex.trim().as_bytes())
        .ok()
        .and_then(|k| k.try_into().ok())
        .ok_or(LeaseError::BadKey)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn claims(expires_at: OffsetDateTime) -> LeaseClaims {
        LeaseClaims {
            lease: Uuid::now_v7(),
            org: Uuid::now_v7(),
            workspace: Uuid::now_v7(),
            lineage: Uuid::now_v7(),
            branch: None,
            snapshot: None,
            mode: LeaseMode::Rw,
            epoch: 7,
            grant_generation: 0,
            runner: "ab".repeat(32),
            expires_at,
        }
    }

    #[test]
    fn signs_and_verifies() {
        let signer = LeaseSigner::from_hex(&"11".repeat(32)).unwrap();
        let verifier = LeaseVerifier::from_public_hex(&signer.verifier().public_hex()).unwrap();
        let now = OffsetDateTime::from_unix_timestamp(1_800_000_000).unwrap();
        let c = claims(now + time::Duration::seconds(60));
        let token = signer.sign(&c);
        assert_eq!(verifier.verify(&token, now).unwrap(), c);
        assert_eq!(
            verifier.verify(&token, now + time::Duration::seconds(60)),
            Err(LeaseError::Expired)
        );

        // Another key's token, and a token whose claims were changed.
        let other = LeaseSigner::from_hex(&"22".repeat(32)).unwrap();
        assert_eq!(
            verifier.verify(&other.sign(&c), now),
            Err(LeaseError::BadSignature)
        );
        let mut ro = c.clone();
        ro.mode = LeaseMode::Ro;
        let forged = format!(
            "{PREFIX}{}.{}",
            BASE64URL_NOPAD.encode(&serde_json::to_vec(&ro).unwrap()),
            token.rsplit_once('.').unwrap().1
        );
        assert_eq!(verifier.verify(&forged, now), Err(LeaseError::BadSignature));
        assert_eq!(verifier.verify("x", now), Err(LeaseError::Malformed));
        assert_eq!(
            verifier.verify("dwfs1.e30.AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA", now),
            Err(LeaseError::Malformed),
            "v1 tokens fail closed after the keyd authorization fix"
        );
        assert!(LeaseSigner::from_hex("abc").is_err());
    }
}
