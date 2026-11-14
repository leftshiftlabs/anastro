//! Lease tokens (§13.10): signed with the cluster lease-signing key (secret
//! `dwfs/lease_signing_key`, an Ed25519 key as 64 hex characters) and bound to
//! `{org, workspace, lineage, mode, epoch, runner endpoint ID, expiry}`.
//!
//! `keyd` verifies a token, and that the caller's iroh endpoint is the runner
//! it names, before unwrapping a key (§13.13); runners do the same before
//! serving packs to a peer (§13.8). Both need only the public key.
//!
//! Format: `dwfs2.<base64url(claims JSON)>.<base64url(signature)>`, signing
//! [`DOMAIN`] followed by the claims bytes.

use std::path::Path;

use anastro_api_types::dwfs::LeaseMode;
use anastro_iroh_transport::{EndpointId, SecretKey, Signature};
use anyhow::Context;
use data_encoding::BASE64URL_NOPAD;
use serde::{Deserialize, Serialize};
use time::OffsetDateTime;
use uuid::Uuid;

use crate::ids::SnapshotId;

const PREFIX: &str = "dwfs2.";
pub const DOMAIN: &[u8] = b"anastro-dwfs-lease/2\n";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LeaseClaims {
    pub lease: Uuid,
    pub org: Uuid,
    pub workspace: Uuid,
    pub lineage: Uuid,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<Uuid>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshot: Option<SnapshotId>,
    pub mode: LeaseMode,
    pub epoch: i64,
    /// The grant generation for an RO lease; zero for RW.
    #[serde(default)]
    pub grant_generation: i64,
    /// The runner's iroh endpoint ID.
    pub runner: String,
    /// Unix seconds.
    pub iat: i64,
    pub exp: i64,
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum TokenError {
    #[error("malformed lease token")]
    Malformed,
    #[error("lease token signature doesn't verify")]
    Signature,
    #[error("lease token expired")]
    Expired,
    #[error("lease token belongs to another runner")]
    WrongRunner,
}

/// The lease-signing key, held by `apid` only (§8.6).
pub struct LeaseSigner {
    key: SecretKey,
}

impl LeaseSigner {
    pub fn new(key: SecretKey) -> Self {
        Self { key }
    }

    /// The secret's value: 64 hex characters.
    pub fn parse(secret: &str) -> anyhow::Result<Self> {
        let key = secret
            .trim()
            .parse::<SecretKey>()
            .map_err(|e| anyhow::anyhow!("dwfs/lease_signing_key: {e}"))?;
        Ok(Self::new(key))
    }

    pub fn load(path: &Path) -> anyhow::Result<Self> {
        let text =
            std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
        Self::parse(&text)
    }

    pub fn public(&self) -> EndpointId {
        self.key.public()
    }

    pub fn sign(&self, claims: &LeaseClaims) -> String {
        let payload = serde_json::to_vec(claims).expect("claims serialize");
        let mut msg = DOMAIN.to_vec();
        msg.extend_from_slice(&payload);
        let sig = self.key.sign(&msg);
        format!(
            "{PREFIX}{}.{}",
            BASE64URL_NOPAD.encode(&payload),
            BASE64URL_NOPAD.encode(&sig.to_bytes())
        )
    }
}

/// A token's claims, if `key` signed it and it hasn't expired.
pub fn verify(
    key: &EndpointId,
    token: &str,
    now: OffsetDateTime,
) -> Result<LeaseClaims, TokenError> {
    let rest = token.strip_prefix(PREFIX).ok_or(TokenError::Malformed)?;
    let (payload, sig) = rest.split_once('.').ok_or(TokenError::Malformed)?;
    let payload = BASE64URL_NOPAD
        .decode(payload.as_bytes())
        .map_err(|_| TokenError::Malformed)?;
    let sig: [u8; 64] = BASE64URL_NOPAD
        .decode(sig.as_bytes())
        .map_err(|_| TokenError::Malformed)?
        .try_into()
        .map_err(|_| TokenError::Malformed)?;
    let mut msg = DOMAIN.to_vec();
    msg.extend_from_slice(&payload);
    key.verify(&msg, &Signature::from_bytes(&sig))
        .map_err(|_| TokenError::Signature)?;
    let claims: LeaseClaims =
        serde_json::from_slice(&payload).map_err(|_| TokenError::Malformed)?;
    if claims.exp <= now.unix_timestamp() {
        return Err(TokenError::Expired);
    }
    Ok(claims)
}

/// [`verify`], and that `caller` (the authenticated iroh peer) is the runner
/// the lease was granted to.
pub fn verify_for(
    key: &EndpointId,
    token: &str,
    caller: &EndpointId,
    now: OffsetDateTime,
) -> Result<LeaseClaims, TokenError> {
    let claims = verify(key, token, now)?;
    if claims.runner != caller.to_string() {
        return Err(TokenError::WrongRunner);
    }
    Ok(claims)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokens_verify_and_bind() {
        let signer = LeaseSigner::new(SecretKey::generate());
        let runner = SecretKey::generate().public();
        let now = OffsetDateTime::now_utc();
        let claims = LeaseClaims {
            lease: Uuid::new_v4(),
            org: Uuid::new_v4(),
            workspace: Uuid::new_v4(),
            lineage: Uuid::new_v4(),
            branch: Some(Uuid::new_v4()),
            snapshot: None,
            mode: LeaseMode::Rw,
            epoch: 3,
            grant_generation: 0,
            runner: runner.to_string(),
            iat: now.unix_timestamp(),
            exp: now.unix_timestamp() + 60,
        };
        let token = signer.sign(&claims);
        let key = signer.public();
        assert_eq!(verify_for(&key, &token, &runner, now), Ok(claims.clone()));

        // keyd reads the same tokens with the public key alone (§13.13).
        let public: String = key.as_bytes().iter().map(|b| format!("{b:02x}")).collect();
        let read = anastro_agent_proto::lease::LeaseVerifier::from_public_hex(&public)
            .unwrap()
            .verify(&token, now)
            .unwrap();
        assert_eq!(
            (read.lease, read.lineage, read.epoch, read.runner.as_str()),
            (claims.lease, claims.lineage, 3, claims.runner.as_str())
        );

        let other = SecretKey::generate().public();
        assert_eq!(
            verify_for(&key, &token, &other, now),
            Err(TokenError::WrongRunner)
        );
        assert_eq!(
            verify(&other, &token, now),
            Err(TokenError::Signature),
            "another key"
        );
        assert_eq!(
            verify(&key, &token, now + time::Duration::seconds(61)),
            Err(TokenError::Expired)
        );

        // A changed claim breaks the signature.
        let (_, sig) = token.rsplit_once('.').unwrap();
        let mut forged = claims;
        forged.epoch = 4;
        let payload = BASE64URL_NOPAD.encode(&serde_json::to_vec(&forged).unwrap());
        assert_eq!(
            verify(&key, &format!("{PREFIX}{payload}.{sig}"), now),
            Err(TokenError::Signature)
        );
        assert_eq!(verify(&key, "nope", now), Err(TokenError::Malformed));
        assert_eq!(
            verify(
                &key,
                "dwfs1.e30.AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA",
                now,
            ),
            Err(TokenError::Malformed),
            "v1 tokens fail closed after the keyd authorization fix"
        );

        let hex: String = SecretKey::generate()
            .to_bytes()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        assert!(LeaseSigner::parse(&hex).is_ok());
        assert!(LeaseSigner::parse("short").is_err());
    }
}
