//! Gateway tokens (§17.4, §18.4): short-lived, Ed25519-signed, bound to a
//! principal, an acting-as user and the accounts and models it may use.
//!
//! Format: `agw1.<claims>.<signature>`, both parts unpadded base64url. The
//! signature covers `anastro-gateway-token/1\n<claims>` (the encoded claims, so
//! nothing is re-serialized to verify). Callers send it as `Authorization:
//! Bearer <token>` (OpenAI SDKs) or `x-api-key: <token>` (Anthropic SDKs).
//!
//! Revocation is by issue time (§18.4): a token about a subject (its user,
//! thread, machine or project) issued before that subject's `revoked_before`
//! is refused, which the gateway checks against Postgres on every request.

use data_encoding::BASE64URL_NOPAD;
use ed25519_dalek::{Signature, Signer as _, SigningKey, VerifyingKey};
use serde::{Deserialize, Serialize};
use time::OffsetDateTime;
use uuid::Uuid;

const PREFIX: &str = "agw1.";
const CONTEXT: &[u8] = b"anastro-gateway-token/1\n";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TokenKind {
    /// A thread's Pi session; expires with the thread's lease.
    Thread,
    /// An agent inside a machine (opt-in).
    Machine,
    /// `anastroctl inference token create`: a user's own Pi sessions.
    Personal,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Claims {
    pub kind: TokenKind,
    /// Unique per token. Personal tokens are listed and revoked by it.
    pub id: Uuid,
    pub org: Uuid,
    /// The user whose access the caller has (§18.6).
    pub acting_as: Uuid,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<Uuid>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread: Option<Uuid>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub machine: Option<Uuid>,
    /// Accounts it may use, in order of preference; empty for any in the org.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub accounts: Vec<Uuid>,
    /// Models it may call; empty for any.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub models: Vec<String>,
    /// Issued at and expiry, Unix seconds.
    pub iat: i64,
    pub exp: i64,
}

impl Claims {
    /// The principal usage and audit records name.
    pub fn principal(&self) -> String {
        match self.kind {
            TokenKind::Thread => format!("thread:{}", self.thread.unwrap_or(self.id)),
            TokenKind::Machine => format!("machine:{}", self.machine.unwrap_or(self.id)),
            TokenKind::Personal => format!("user:{}", self.acting_as),
        }
    }

    /// Every subject whose `revoked_before` applies to this token.
    pub fn subjects(&self) -> Vec<String> {
        let mut out = vec![format!("user:{}", self.acting_as)];
        out.extend(self.project.map(|p| format!("project:{p}")));
        out.extend(self.thread.map(|t| format!("thread:{t}")));
        out.extend(self.machine.map(|m| format!("machine:{m}")));
        out
    }

    pub fn issued_at(&self) -> OffsetDateTime {
        OffsetDateTime::from_unix_timestamp(self.iat).unwrap_or(OffsetDateTime::UNIX_EPOCH)
    }

    pub fn expires_at(&self) -> OffsetDateTime {
        OffsetDateTime::from_unix_timestamp(self.exp).unwrap_or(OffsetDateTime::UNIX_EPOCH)
    }
}

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum TokenError {
    #[error("not an Anastro gateway token")]
    Malformed,
    #[error("token signature doesn't verify")]
    Signature,
    #[error("token expired")]
    Expired,
}

/// Signs and verifies tokens with the cluster's `tokens/signing_key`, which
/// every control-plane node holds, so any node verifies any token.
#[derive(Clone)]
pub struct Signer {
    key: SigningKey,
}

impl std::fmt::Debug for Signer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Signer")
            .field("public", &BASE64URL_NOPAD.encode(self.public().as_bytes()))
            .finish()
    }
}

impl Signer {
    pub fn from_seed(seed: [u8; 32]) -> Self {
        Self {
            key: SigningKey::from_bytes(&seed),
        }
    }

    /// The secret's text: a 32-byte seed in base64 or hex.
    pub fn parse(text: &str) -> Result<Self, crate::crypto::CryptoError> {
        crate::crypto::parse_key(text).map(Self::from_seed)
    }

    pub fn generate() -> Self {
        Self::from_seed(crate::crypto::random())
    }

    pub fn public(&self) -> VerifyingKey {
        self.key.verifying_key()
    }

    pub fn mint(&self, claims: &Claims) -> String {
        let body = BASE64URL_NOPAD.encode(&serde_json::to_vec(claims).expect("claims serialize"));
        let sig = self.key.sign(&signed(&body));
        format!("{PREFIX}{body}.{}", BASE64URL_NOPAD.encode(&sig.to_bytes()))
    }

    /// The claims of a token this cluster signed that hasn't expired at `now`.
    /// Revocation is the caller's check.
    pub fn verify(&self, token: &str, now: OffsetDateTime) -> Result<Claims, TokenError> {
        let rest = token.strip_prefix(PREFIX).ok_or(TokenError::Malformed)?;
        let (body, sig) = rest.split_once('.').ok_or(TokenError::Malformed)?;
        let sig: [u8; 64] = BASE64URL_NOPAD
            .decode(sig.as_bytes())
            .ok()
            .and_then(|s| s.try_into().ok())
            .ok_or(TokenError::Malformed)?;
        self.public()
            .verify_strict(&signed(body), &Signature::from_bytes(&sig))
            .map_err(|_| TokenError::Signature)?;
        let claims: Claims = BASE64URL_NOPAD
            .decode(body.as_bytes())
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .ok_or(TokenError::Malformed)?;
        if claims.exp <= now.unix_timestamp() {
            return Err(TokenError::Expired);
        }
        Ok(claims)
    }
}

fn signed(body: &str) -> Vec<u8> {
    [CONTEXT, body.as_bytes()].concat()
}

/// Whether a request header value looks like one of ours, so a provider key
/// sent by mistake is never echoed into an error or a log.
pub fn looks_like_token(value: &str) -> bool {
    value.starts_with(PREFIX)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn claims(exp: i64) -> Claims {
        Claims {
            kind: TokenKind::Thread,
            id: Uuid::now_v7(),
            org: Uuid::now_v7(),
            acting_as: Uuid::now_v7(),
            project: Some(Uuid::now_v7()),
            thread: Some(Uuid::now_v7()),
            machine: None,
            accounts: vec![],
            models: vec!["gpt-5".into()],
            iat: 1_000,
            exp,
        }
    }

    #[test]
    fn round_trips_and_rejects_forgeries() {
        let signer = Signer::generate();
        let now = OffsetDateTime::from_unix_timestamp(1_500).unwrap();
        let c = claims(2_000);
        let token = signer.mint(&c);
        assert!(looks_like_token(&token));
        assert_eq!(signer.verify(&token, now).unwrap(), c);
        assert_eq!(c.subjects().len(), 3);
        assert!(c.principal().starts_with("thread:"));

        assert_eq!(
            Signer::generate().verify(&token, now),
            Err(TokenError::Signature)
        );
        // Same signature, other claims.
        let (_, sig) = token.rsplit_once('.').unwrap();
        let mut other = c.clone();
        other.models.clear();
        let forged = format!(
            "{PREFIX}{}.{sig}",
            BASE64URL_NOPAD.encode(&serde_json::to_vec(&other).unwrap())
        );
        assert_eq!(signer.verify(&forged, now), Err(TokenError::Signature));
        assert_eq!(
            signer.verify(&signer.mint(&claims(1_500)), now),
            Err(TokenError::Expired)
        );
        assert_eq!(
            signer.verify("sk-proj-abc", now),
            Err(TokenError::Malformed)
        );
    }
}
