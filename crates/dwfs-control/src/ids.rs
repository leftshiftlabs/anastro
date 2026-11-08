//! IDs and object keys (§12.2, §13.3, §13.8).

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};
use uuid::Uuid;

fn is_hex64(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

macro_rules! hex_id {
    ($(#[$doc:meta])* $name:ident, $what:literal) => {
        $(#[$doc])*
        #[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
        #[serde(try_from = "String", into = "String")]
        pub struct $name(String);

        impl $name {
            /// BLAKE3 of `bytes`: a pack's ID. Snapshot IDs hash more than
            /// the object's bytes (`anastro_dwfs_engine::snapshot`); this
            /// gives tests arbitrary ones.
            pub fn of(bytes: &[u8]) -> Self {
                Self(blake3::hash(bytes).to_hex().to_string())
            }

            pub fn as_str(&self) -> &str {
                &self.0
            }
        }

        impl FromStr for $name {
            type Err = String;
            fn from_str(s: &str) -> Result<Self, String> {
                if is_hex64(s) {
                    Ok(Self(s.to_owned()))
                } else {
                    Err(format!("{s:?} is not a {}: 64 lowercase hex characters", $what))
                }
            }
        }

        impl TryFrom<String> for $name {
            type Error = String;
            fn try_from(s: String) -> Result<Self, String> {
                s.parse()
            }
        }

        impl From<$name> for String {
            fn from(id: $name) -> String {
                id.0
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(&self.0)
            }
        }
    };
}

hex_id!(
    /// A snapshot's ID, the `fs_id` of the API: a BLAKE3 hash over its
    /// parent, epoch, format version, ref manifest and encrypted body (§13.3).
    SnapshotId,
    "snapshot ID"
);
hex_id!(
    /// `BLAKE3(pack bytes)`: object key and iroh transfer hash (§13.8).
    PackId,
    "pack ID"
);

/// A block or tree-node ID: a keyed BLAKE3 hash, 32 bytes (§13.3).
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ObjectId(pub [u8; 32]);

impl ObjectId {
    pub fn from_slice(bytes: &[u8]) -> Option<Self> {
        bytes.try_into().ok().map(Self)
    }
}

impl fmt::Debug for ObjectId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "ObjectId({self})")
    }
}

impl fmt::Display for ObjectId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for b in self.0 {
            write!(f, "{b:02x}")?;
        }
        Ok(())
    }
}

impl FromStr for ObjectId {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, String> {
        if !is_hex64(s) {
            return Err(format!(
                "{s:?} is not an object ID: 64 lowercase hex characters"
            ));
        }
        let mut out = [0u8; 32];
        for (i, chunk) in s.as_bytes().chunks(2).enumerate() {
            let hex = std::str::from_utf8(chunk).expect("ascii");
            out[i] = u8::from_str_radix(hex, 16).expect("hex digit");
        }
        Ok(Self(out))
    }
}

/// `o/<org>/packs/<pack_id>` in the workspaces store.
pub fn pack_key(org: Uuid, pack: &PackId) -> String {
    format!("o/{org}/packs/{pack}")
}

/// `o/<org>/snap/<snapshot_id>`: the snapshot object with its ref manifest.
pub fn snapshot_key(org: Uuid, snapshot: &SnapshotId) -> String {
    format!("o/{org}/snap/{snapshot}")
}

pub fn org_prefix(org: Uuid) -> String {
    format!("o/{org}/")
}

/// What a key in the workspaces store names, for keys DWFS owns.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Key {
    Pack(Uuid, PackId),
    Snapshot(Uuid, SnapshotId),
}

pub fn parse_key(key: &str) -> Option<Key> {
    let rest = key.strip_prefix("o/")?;
    let (org, rest) = rest.split_once('/')?;
    let org: Uuid = org.parse().ok()?;
    let (kind, id) = rest.split_once('/')?;
    match kind {
        "packs" => id.parse().ok().map(|p| Key::Pack(org, p)),
        "snap" => id.parse().ok().map(|s| Key::Snapshot(org, s)),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_and_keys() {
        let id = SnapshotId::of(b"x");
        assert_eq!(id.as_str().len(), 64);
        assert!("ABC".parse::<SnapshotId>().is_err());
        assert!(id.as_str().to_uppercase().parse::<SnapshotId>().is_err());
        let obj: ObjectId = id.as_str().parse().unwrap();
        assert_eq!(obj.to_string(), id.as_str());
        let org = Uuid::nil();
        let pack = PackId::of(b"p");
        assert_eq!(
            parse_key(&pack_key(org, &pack)),
            Some(Key::Pack(org, pack.clone()))
        );
        assert_eq!(
            parse_key(&snapshot_key(org, &id)),
            Some(Key::Snapshot(org, id))
        );
        assert_eq!(parse_key("o/x/packs/y"), None);
        assert_eq!(parse_key(&format!("o/{org}/pd/{pack}")), None);
    }
}
