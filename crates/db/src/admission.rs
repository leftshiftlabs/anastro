//! Stable, non-secret keys for authentication-flow admission control.

use sha2::{Digest, Sha256};

/// A SHA-256 digest of the request's transport source.
///
/// The API derives this from the direct peer, or from a forwarding chain only
/// when the direct peer is explicitly trusted. Keeping the digest in pending
/// rows bounds storage by the flow caps and avoids retaining client addresses.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Source([u8; 32]);

impl Source {
    pub fn new(value: impl AsRef<[u8]>) -> Self {
        Self(Sha256::digest(value.as_ref()).into())
    }

    pub fn unknown() -> Self {
        Self::new(b"transport:unknown")
    }

    pub(crate) fn bytes(&self) -> &[u8] {
        &self.0
    }

    /// A short digest for rejection logs. It cannot be used as a credential
    /// and does not disclose the client address from which it was derived.
    pub(crate) fn tag(&self) -> String {
        self.0[..6].iter().map(|b| format!("{b:02x}")).collect()
    }
}

impl Default for Source {
    fn default() -> Self {
        Self::unknown()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sources_are_stable_without_retaining_the_input() {
        assert_eq!(Source::new("198.51.100.7").bytes().len(), 32);
        assert!(Source::new("198.51.100.7") == Source::new("198.51.100.7"));
        assert!(Source::new("198.51.100.7") != Source::new("198.51.100.8"));
        assert_eq!(Source::new("198.51.100.7").tag().len(), 12);
    }
}
