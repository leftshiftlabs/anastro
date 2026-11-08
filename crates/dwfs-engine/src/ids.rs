//! Content IDs (§13.3, §13.8). Every ID is 32 bytes, printed as 64 lowercase
//! hex digits; that text is also its object name (`o/<org>/packs/<pack_id>`,
//! `o/<org>/snap/<snapshot_id>`, §12.2) and what the catalog stores.
//!
//! - [`BlockId`]: `BLAKE3-keyed(K_id, plaintext)`; reveals nothing without the OCK.
//! - [`NodeId`]: `BLAKE3(ciphertext)` of a metadata tree node.
//! - [`PackId`]: `BLAKE3(pack bytes)`.
//! - [`SnapshotId`]: BLAKE3 over a snapshot object's contents ([`crate::snapshot`]).

use std::fmt;
use std::str::FromStr;

use serde::de::Error as _;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

#[derive(Debug, thiserror::Error)]
#[error("not a 64-digit hex ID: {0:?}")]
pub struct BadId(pub String);

macro_rules! id_type {
    ($name:ident) => {
        #[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
        pub struct $name(pub [u8; 32]);

        impl $name {
            pub fn to_hex(&self) -> String {
                hex::encode(self.0)
            }

            pub fn as_bytes(&self) -> &[u8; 32] {
                &self.0
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(&self.to_hex())
            }
        }

        impl fmt::Debug for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                write!(f, "{}({}…)", stringify!($name), &self.to_hex()[..12])
            }
        }

        impl FromStr for $name {
            type Err = BadId;

            fn from_str(s: &str) -> Result<Self, BadId> {
                let mut out = [0u8; 32];
                if s.len() != 64 || s.bytes().any(|b| b.is_ascii_uppercase()) {
                    return Err(BadId(s.to_owned()));
                }
                hex::decode_to_slice(s, &mut out).map_err(|_| BadId(s.to_owned()))?;
                Ok(Self(out))
            }
        }

        /// Hex in human-readable formats (JSON manifests), raw bytes otherwise.
        impl Serialize for $name {
            fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
                if s.is_human_readable() {
                    s.serialize_str(&self.to_hex())
                } else {
                    self.0.serialize(s)
                }
            }
        }

        impl<'de> Deserialize<'de> for $name {
            fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
                if d.is_human_readable() {
                    let s = String::deserialize(d)?;
                    s.parse().map_err(D::Error::custom)
                } else {
                    Ok(Self(<[u8; 32]>::deserialize(d)?))
                }
            }
        }
    };
}

id_type!(BlockId);
id_type!(NodeId);
id_type!(PackId);
id_type!(SnapshotId);

/// What a pack entry holds. The pack index records it so the control plane can
/// tell nodes from blocks without keys (§13.8).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum EntryKind {
    Block,
    Node,
}

impl EntryKind {
    pub(crate) fn to_u8(self) -> u8 {
        match self {
            EntryKind::Block => 1,
            EntryKind::Node => 2,
        }
    }

    pub(crate) fn from_u8(b: u8) -> Option<Self> {
        match b {
            1 => Some(EntryKind::Block),
            2 => Some(EntryKind::Node),
            _ => None,
        }
    }
}

/// A block or node ID as the location index sees it: kind plus 32 bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct EntryId {
    pub kind: EntryKind,
    pub id: [u8; 32],
}

impl EntryId {
    pub fn block(id: BlockId) -> Self {
        Self {
            kind: EntryKind::Block,
            id: id.0,
        }
    }

    pub fn node(id: NodeId) -> Self {
        Self {
            kind: EntryKind::Node,
            id: id.0,
        }
    }
}

/// Where an entry's ciphertext lives: the `locations` row of §13.9.
/// `len` is the ciphertext length.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Location {
    pub kind: EntryKind,
    #[serde(with = "hex_bytes")]
    pub id: [u8; 32],
    pub pack_id: PackId,
    pub offset: u64,
    pub len: u32,
}

impl Location {
    pub fn entry(&self) -> EntryId {
        EntryId {
            kind: self.kind,
            id: self.id,
        }
    }
}

mod hex_bytes {
    use serde::de::Error as _;
    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    pub fn serialize<S: Serializer>(v: &[u8; 32], s: S) -> Result<S::Ok, S::Error> {
        if s.is_human_readable() {
            s.serialize_str(&hex::encode(v))
        } else {
            v.serialize(s)
        }
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<[u8; 32], D::Error> {
        if d.is_human_readable() {
            let s = String::deserialize(d)?;
            let mut out = [0u8; 32];
            hex::decode_to_slice(&s, &mut out).map_err(D::Error::custom)?;
            Ok(out)
        } else {
            <[u8; 32]>::deserialize(d)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hex_round_trip() {
        let id = PackId(*blake3::hash(b"x").as_bytes());
        let s = id.to_string();
        assert_eq!(s.len(), 64);
        assert_eq!(s.parse::<PackId>().unwrap(), id);
        assert!(s.to_uppercase().parse::<PackId>().is_err());
        assert_eq!(serde_json::to_string(&id).unwrap(), format!("\"{s}\""));
        let bin = postcard::to_stdvec(&id).unwrap();
        assert_eq!(bin.len(), 32);
        assert_eq!(postcard::from_bytes::<PackId>(&bin).unwrap(), id);
    }
}
