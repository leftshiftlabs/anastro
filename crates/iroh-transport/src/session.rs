//! A session's ML-DSA-65 proof (§4.4). An iroh peer proves its Ed25519 key in
//! the QUIC handshake, but a quantum computer could derive that key from its
//! public half, and an operator key's is public. So an operator or deploy key
//! also signs, with the ML-DSA-65 key derived from the same seed, a value only
//! this connection's TLS session has: a [`Binding`]. Replaying the proof on
//! another connection fails, since that connection's binding differs.

use iroh::SecretKey;
use iroh::endpoint::Connection;

/// The request header a proof travels in: `<public key>.<signature>`, both
/// base64url.
pub const PROOF_HEADER: &str = "anastro-session-proof";

const LABEL: &[u8] = b"anastro session binding/1";
const CONTEXT: &[u8] = b"anastro-session/1\n";

/// Keying material exported from one connection's TLS session: both ends
/// derive the same, and no other connection has it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Binding(pub [u8; 32]);

impl Binding {
    /// `conn`'s binding; None if its TLS session won't export one.
    pub fn of(conn: &Connection) -> Option<Self> {
        let mut out = [0; 32];
        conn.export_keying_material(&mut out, LABEL, b"").ok()?;
        Some(Self(out))
    }

    /// What a proof of this binding signs.
    pub fn message(&self) -> Vec<u8> {
        [CONTEXT, &self.0[..]].concat()
    }

    pub(crate) fn to_hex(self) -> String {
        self.0.iter().map(|b| format!("{b:02x}")).collect()
    }

    pub(crate) fn from_hex(s: &str) -> Option<Self> {
        if s.len() != 64 || !s.is_ascii() {
            return None;
        }
        let mut out = [0; 32];
        for (i, byte) in out.iter_mut().enumerate() {
            *byte = u8::from_str_radix(&s[i * 2..i * 2 + 2], 16).ok()?;
        }
        Some(Self(out))
    }
}

/// `key`'s proof of `binding`, as [`PROOF_HEADER`] carries it.
pub fn prove(key: &SecretKey, binding: &Binding) -> String {
    let pq = anastro_pqsig::PqKey::from_ed25519_seed(&key.to_bytes());
    format!(
        "{}.{}",
        pq.public().to_base64(),
        anastro_pqsig::encode_signature(&pq.sign(&binding.message()))
    )
}

/// A [`PROOF_HEADER`] value's public key and signature.
pub fn proof_parts(value: &str) -> Option<(&str, &str)> {
    value.split_once('.')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_proof_verifies_for_its_binding_only() {
        let key = SecretKey::generate();
        let binding = Binding([7; 32]);
        let proof = prove(&key, &binding);
        let (public, sig) = proof_parts(&proof).unwrap();
        let public = anastro_pqsig::PqPublic::from_base64(public).unwrap();
        let sig = anastro_pqsig::decode_signature(sig).unwrap();
        assert!(public.verify(&binding.message(), &sig).is_ok());
        assert!(public.verify(&Binding([8; 32]).message(), &sig).is_err());
        assert_eq!(Binding::from_hex(&binding.to_hex()), Some(binding));
        assert_eq!(Binding::from_hex("zz"), None);
    }
}
