//! Snapshot objects and ref manifests (§13.3), stored together at
//! `o/<org>/snap/<snapshot_id>` (§12.2):
//!
//! ```text
//! "DWFSSNAP"
//! u32 LE length, header JSON     {format_version, snapshot_id, parent, epoch, state}
//! u32 LE length, manifest JSON   RefManifest: keyed-hash IDs only
//! u32 LE length, body            SnapshotBody, encrypted with the LMK
//! ```
//!
//! The header and manifest are plaintext so the keyless control plane can
//! read them (catalog rows, GC marking, usage). `snapshot_id` is BLAKE3 over
//! the parent, epoch, format version, manifest bytes and encrypted body, so
//! it can't be recomputed or forged without those exact bytes; the body is
//! bound to the parent and epoch as associated data. `state` is always
//! `sealed` in the object: later states live in the catalog.

use std::collections::HashSet;
use std::fmt;
use std::marker::PhantomData;

use serde::de::{self, SeqAccess, Visitor};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::crypto::MetaKeys;
use crate::error::{Error, Result};
use crate::ids::{BlockId, NodeId, PackId, SnapshotId};
use crate::limits::{
    MANIFEST_ENTRIES_MAX, NODE_CIPHERTEXT_MAX, SNAPSHOT_BODY_MAX, SNAPSHOT_HEADER_MAX,
    SNAPSHOT_MANIFEST_MAX, SNAPSHOT_PREFETCH_MAX, SNAPSHOT_WIRE_MAX,
};
use crate::tree::{ChildRef, NodeLoc, PackSlot};

const MAGIC: &[u8; 8] = b"DWFSSNAP";
pub const FORMAT_MAJOR: u32 = 1;
pub const FORMAT_MINOR: u32 = 0;
/// Snapshot objects are control-plane metadata, not pack data. Keep parsing
/// bounded even when a caller has already buffered a larger upload.
pub const MAX_SNAPSHOT_SIZE: usize = SNAPSHOT_WIRE_MAX as usize;
pub const MAX_HEADER_SIZE: usize = SNAPSHOT_HEADER_MAX;
pub const MAX_MANIFEST_SIZE: usize = SNAPSHOT_MANIFEST_MAX;
pub const MAX_BODY_SIZE: usize = SNAPSHOT_BODY_MAX;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Header {
    /// `"<major>.<minor>"`. Readers refuse unknown majors.
    pub format_version: String,
    pub snapshot_id: SnapshotId,
    pub parent: Option<SnapshotId>,
    pub epoch: u64,
    pub state: String,
}

/// What a snapshot adds and removes relative to its parent, for GC and
/// accounting without keys (§13.12). The first snapshot of a lineage lists
/// everything.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RefManifest {
    #[serde(deserialize_with = "deserialize_manifest_vec")]
    pub nodes_added: Vec<NodeRef>,
    #[serde(deserialize_with = "deserialize_manifest_vec")]
    pub nodes_removed: Vec<NodeId>,
    /// Net change in the number of references to each block; an ID appears
    /// at most once, with a non-zero `refs`.
    #[serde(deserialize_with = "deserialize_manifest_vec")]
    pub blocks: Vec<BlockDelta>,
    /// Every pack holding an entry this snapshot added: the ones its seal
    /// wrote and any earlier ones it reuses blocks from. Upload them all
    /// before the snapshot object.
    #[serde(deserialize_with = "deserialize_manifest_vec")]
    pub packs: Vec<PackId>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct NodeRef {
    pub id: NodeId,
    /// Ciphertext length.
    pub len: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlockDelta {
    pub id: BlockId,
    /// Plaintext length: what "referenced bytes" counts.
    pub len: u32,
    pub refs: i64,
}

/// The encrypted part.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SnapshotBody {
    pub root: RootRef,
    /// Next inode number on this branch (§13.3: monotonic per branch).
    pub next_ino: u64,
    pub sealed_at_ns: i64,
    pub org: Uuid,
    pub lineage: Uuid,
    pub branch: Option<Uuid>,
    /// Inodes read or written since the parent, for the next runner to fetch
    /// first (§13.7).
    #[serde(deserialize_with = "deserialize_prefetch")]
    pub prefetch: Vec<u64>,
}

fn deserialize_manifest_vec<'de, D, T>(deserializer: D) -> std::result::Result<Vec<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    deserialize_bounded_vec(deserializer, MANIFEST_ENTRIES_MAX, "manifest entries")
}

fn deserialize_prefetch<'de, D>(deserializer: D) -> std::result::Result<Vec<u64>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    deserialize_bounded_vec(
        deserializer,
        SNAPSHOT_PREFETCH_MAX,
        "snapshot prefetch entries",
    )
}

fn deserialize_bounded_vec<'de, D, T>(
    deserializer: D,
    max: usize,
    description: &'static str,
) -> std::result::Result<Vec<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    struct BoundedVec<T> {
        max: usize,
        description: &'static str,
        marker: PhantomData<T>,
    }

    impl<'de, T: Deserialize<'de>> Visitor<'de> for BoundedVec<T> {
        type Value = Vec<T>;

        fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
            write!(formatter, "at most {} {}", self.max, self.description)
        }

        fn visit_seq<A: SeqAccess<'de>>(
            self,
            mut sequence: A,
        ) -> std::result::Result<Self::Value, A::Error> {
            if sequence.size_hint().is_some_and(|size| size > self.max) {
                return Err(de::Error::custom(format_args!(
                    "{} exceeds {}",
                    self.description, self.max
                )));
            }
            let mut values = Vec::with_capacity(sequence.size_hint().unwrap_or(0).min(self.max));
            while let Some(value) = sequence.next_element()? {
                if values.len() == self.max {
                    return Err(de::Error::custom(format_args!(
                        "{} exceeds {}",
                        self.description, self.max
                    )));
                }
                values.push(value);
            }
            Ok(values)
        }
    }

    deserializer.deserialize_seq(BoundedVec {
        max,
        description,
        marker: PhantomData,
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct RootRef {
    pub id: NodeId,
    pub loc: Option<(PackId, u64, u32)>,
}

impl RootRef {
    pub fn from_child(c: &ChildRef) -> Self {
        Self {
            id: c.id,
            loc: c.loc.and_then(|l| match l.pack {
                PackSlot::Id(p) => Some((p, l.offset, l.len)),
                PackSlot::Open(_) => None,
            }),
        }
    }

    pub fn to_child(self) -> ChildRef {
        ChildRef {
            id: self.id,
            loc: self.loc.map(|(p, offset, len)| NodeLoc {
                pack: PackSlot::Id(p),
                offset,
                len,
            }),
        }
    }
}

fn body_aad(parent: Option<SnapshotId>, epoch: u64) -> Vec<u8> {
    let mut aad = b"anastro dwfs v1 snapshot".to_vec();
    aad.extend_from_slice(&parent.map_or([0; 32], |p| p.0));
    aad.extend_from_slice(&epoch.to_le_bytes());
    aad
}

fn compute_id(
    parent: Option<SnapshotId>,
    epoch: u64,
    format: &str,
    manifest: &[u8],
    body: &[u8],
) -> SnapshotId {
    let mut h = blake3::Hasher::new_derive_key("anastro dwfs v1 snapshot id");
    h.update(&parent.map_or([0; 32], |p| p.0));
    h.update(&epoch.to_le_bytes());
    h.update(&(format.len() as u32).to_le_bytes());
    h.update(format.as_bytes());
    h.update(&(manifest.len() as u64).to_le_bytes());
    h.update(manifest);
    h.update(body);
    SnapshotId(*h.finalize().as_bytes())
}

pub fn format_version() -> String {
    format!("{FORMAT_MAJOR}.{FORMAT_MINOR}")
}

/// Builds a snapshot object; returns its ID and bytes.
pub fn build(
    meta: &MetaKeys,
    parent: Option<SnapshotId>,
    epoch: u64,
    manifest: &RefManifest,
    body: &SnapshotBody,
) -> (SnapshotId, Vec<u8>) {
    let format = format_version();
    let manifest_bytes = serde_json::to_vec(manifest).expect("manifests serialize");
    let body_ct = meta.seal(
        &body_aad(parent, epoch),
        &postcard::to_stdvec(body).expect("bodies serialize"),
    );
    let id = compute_id(parent, epoch, &format, &manifest_bytes, &body_ct);
    let header = Header {
        format_version: format,
        snapshot_id: id,
        parent,
        epoch,
        state: "sealed".into(),
    };
    let header_bytes = serde_json::to_vec(&header).expect("headers serialize");
    let mut out = MAGIC.to_vec();
    for part in [&header_bytes, &manifest_bytes, &body_ct] {
        out.extend_from_slice(&(part.len() as u32).to_le_bytes());
        out.extend_from_slice(part);
    }
    (id, out)
}

/// A parsed snapshot object. Parsing needs no keys; [`Self::open`] does.
#[derive(Debug, Clone)]
pub struct SnapshotObject {
    pub header: Header,
    pub manifest: RefManifest,
    body: Vec<u8>,
    manifest_digest: [u8; 32],
    body_digest: [u8; 32],
}

impl SnapshotObject {
    /// Parses and checks the ID against the contents.
    pub fn parse(bytes: &[u8]) -> Result<Self> {
        if bytes.len() as u64 > SNAPSHOT_WIRE_MAX {
            return Err(Error::corrupt("snapshot exceeds wire limit"));
        }
        let rest = bytes
            .strip_prefix(MAGIC)
            .ok_or_else(|| Error::corrupt("not a DWFS snapshot object"))?;
        let limits = [
            SNAPSHOT_HEADER_MAX,
            SNAPSHOT_MANIFEST_MAX,
            SNAPSHOT_BODY_MAX,
        ];
        let mut parts = [&[][..]; 3];
        let mut r = rest;
        for (slot, limit) in parts.iter_mut().zip(limits) {
            if r.len() < 4 {
                return Err(Error::corrupt("truncated snapshot object"));
            }
            let n = u32::from_le_bytes(r[..4].try_into().unwrap()) as usize;
            r = &r[4..];
            if n > limit {
                return Err(Error::corrupt("snapshot component exceeds limit"));
            }
            if r.len() < n {
                return Err(Error::corrupt("truncated snapshot object"));
            }
            *slot = &r[..n];
            r = &r[n..];
        }
        if !r.is_empty() {
            return Err(Error::corrupt("trailing bytes in snapshot object"));
        }
        let header: Header = serde_json::from_slice(parts[0])
            .map_err(|e| Error::corrupt(format!("snapshot header: {e}")))?;
        let canonical_header = serde_json::to_vec(&header)
            .map_err(|e| Error::corrupt(format!("snapshot header: {e}")))?;
        if canonical_header != parts[0] {
            return Err(Error::corrupt("noncanonical snapshot header"));
        }
        let mut version = header.format_version.split('.');
        let major = version.next().and_then(|m| m.parse::<u32>().ok());
        let minor = version.next().and_then(|m| m.parse::<u32>().ok());
        if major != Some(FORMAT_MAJOR) || minor.is_none() || version.next().is_some() {
            return Err(Error::Format(header.format_version));
        }
        if header.format_version != format!("{}.{}", major.unwrap(), minor.unwrap()) {
            return Err(Error::corrupt("noncanonical snapshot format version"));
        }
        if header.state != "sealed" {
            return Err(Error::corrupt("snapshot object is not sealed"));
        }
        let id = compute_id(
            header.parent,
            header.epoch,
            &header.format_version,
            parts[1],
            parts[2],
        );
        if id != header.snapshot_id {
            return Err(Error::corrupt("snapshot ID does not match its contents"));
        }
        let manifest: RefManifest = serde_json::from_slice(parts[1])
            .map_err(|e| Error::corrupt(format!("ref manifest: {e}")))?;
        let canonical_manifest = serde_json::to_vec(&manifest)
            .map_err(|e| Error::corrupt(format!("ref manifest: {e}")))?;
        if canonical_manifest != parts[1] {
            return Err(Error::corrupt("noncanonical ref manifest"));
        }
        validate_manifest(&manifest)?;
        Ok(Self {
            header,
            manifest,
            body: parts[2].to_vec(),
            manifest_digest: *blake3::hash(parts[1]).as_bytes(),
            body_digest: *blake3::hash(parts[2]).as_bytes(),
        })
    }

    pub fn id(&self) -> SnapshotId {
        self.header.snapshot_id
    }

    /// The exact encrypted body bytes covered by the snapshot ID.
    pub fn encrypted_body(&self) -> &[u8] {
        &self.body
    }

    pub fn manifest_digest(&self) -> [u8; 32] {
        self.manifest_digest
    }

    pub fn body_digest(&self) -> [u8; 32] {
        self.body_digest
    }

    /// Parses an object and proves that the object-store/cache key names its
    /// exact authenticated contents.
    pub fn parse_for_id(expected: SnapshotId, bytes: &[u8]) -> Result<Self> {
        let object = Self::parse(bytes)?;
        if object.id() != expected {
            return Err(Error::corrupt(format!(
                "object at snap/{expected} is another snapshot"
            )));
        }
        Ok(object)
    }

    pub fn open(&self, meta: &MetaKeys) -> Result<SnapshotBody> {
        let pt = meta.open(&body_aad(self.header.parent, self.header.epoch), &self.body)?;
        if pt.len() > SNAPSHOT_BODY_MAX {
            return Err(Error::corrupt("decoded snapshot body exceeds limit"));
        }
        let (body, rest): (SnapshotBody, _) = postcard::take_from_bytes(&pt)?;
        let canonical_body = postcard::to_stdvec(&body)?;
        if !rest.is_empty() || canonical_body != pt {
            return Err(Error::corrupt("noncanonical snapshot body"));
        }
        if !(crate::model::ROOT_INO + 1..=crate::model::EXHAUSTED_NEXT_INO).contains(&body.next_ino)
        {
            return Err(Error::corrupt("snapshot inode counter is out of range"));
        }
        if body.prefetch.len() > SNAPSHOT_PREFETCH_MAX {
            return Err(Error::corrupt("snapshot prefetch list exceeds limit"));
        }
        if let Some((_, offset, len)) = body.root.loc {
            if len == 0 || u64::from(len) > NODE_CIPHERTEXT_MAX {
                return Err(Error::corrupt(
                    "snapshot root location length exceeds limit",
                ));
            }
            offset
                .checked_add(u64::from(len))
                .ok_or_else(|| Error::corrupt("snapshot root location overflows"))?;
        }
        Ok(body)
    }
}

fn validate_manifest(manifest: &RefManifest) -> Result<()> {
    let entries = manifest
        .nodes_added
        .len()
        .checked_add(manifest.nodes_removed.len())
        .and_then(|n| n.checked_add(manifest.blocks.len()))
        .and_then(|n| n.checked_add(manifest.packs.len()))
        .ok_or_else(|| Error::corrupt("manifest entry count overflows"))?;
    if entries > MANIFEST_ENTRIES_MAX {
        return Err(Error::corrupt("manifest entry count exceeds limit"));
    }

    let mut nodes = HashSet::with_capacity(
        manifest
            .nodes_added
            .len()
            .saturating_add(manifest.nodes_removed.len()),
    );
    for node in &manifest.nodes_added {
        if node.len == 0 || u64::from(node.len) > NODE_CIPHERTEXT_MAX {
            return Err(Error::corrupt("manifest node length exceeds limit"));
        }
        if !nodes.insert(node.id.0) {
            return Err(Error::corrupt("duplicate manifest node"));
        }
    }
    for node in &manifest.nodes_removed {
        if !nodes.insert(node.0) {
            return Err(Error::corrupt("duplicate manifest node"));
        }
    }
    let mut blocks = HashSet::with_capacity(manifest.blocks.len());
    for block in &manifest.blocks {
        if block.refs == 0 || block.len == 0 || u64::from(block.len) > crate::model::BLOCK_SIZE {
            return Err(Error::corrupt("invalid manifest block"));
        }
        if !blocks.insert(block.id) {
            return Err(Error::corrupt("duplicate manifest block"));
        }
    }
    let mut packs = HashSet::with_capacity(manifest.packs.len());
    if manifest.packs.iter().any(|pack| !packs.insert(*pack)) {
        return Err(Error::corrupt("duplicate manifest pack"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crypto::Key32;

    #[test]
    fn build_parse_open() {
        let meta = MetaKeys::new(&Key32::from_bytes([3; 32]));
        let body = SnapshotBody {
            root: RootRef {
                id: NodeId([1; 32]),
                loc: Some((PackId([2; 32]), 8, 100)),
            },
            next_ino: 42,
            sealed_at_ns: 5,
            org: Uuid::nil(),
            lineage: Uuid::nil(),
            branch: None,
            prefetch: vec![1, 2],
        };
        let manifest = RefManifest {
            nodes_added: vec![NodeRef {
                id: NodeId([1; 32]),
                len: 100,
            }],
            blocks: vec![BlockDelta {
                id: BlockId([4; 32]),
                len: 10,
                refs: 2,
            }],
            packs: vec![PackId([2; 32])],
            ..Default::default()
        };
        let parent = Some(SnapshotId([9; 32]));
        let (id, bytes) = build(&meta, parent, 7, &manifest, &body);
        let o = SnapshotObject::parse(&bytes).unwrap();
        assert_eq!(o.id(), id);
        assert_eq!(o.header.parent, parent);
        assert_eq!(o.header.epoch, 7);
        assert_eq!(o.manifest, manifest);
        assert_eq!(o.open(&meta).unwrap(), body);
        assert!(o.open(&MetaKeys::new(&Key32::from_bytes([4; 32]))).is_err());

        let at = bytes.windows(9).position(|w| w == b"\"epoch\":7").unwrap();
        let mut tampered = bytes.clone();
        tampered[at + 8] = b'8';
        assert!(SnapshotObject::parse(&tampered).is_err());

        let mut trailing = bytes.clone();
        trailing.extend_from_slice(b"untrusted tail");
        assert!(SnapshotObject::parse(&trailing).is_err());

        let mut noncanonical = bytes.clone();
        let header_len = u32::from_le_bytes(noncanonical[8..12].try_into().unwrap());
        noncanonical.insert(13, b' ');
        noncanonical[8..12].copy_from_slice(&(header_len + 1).to_le_bytes());
        assert!(SnapshotObject::parse(&noncanonical).is_err());
    }

    #[test]
    fn open_rejects_trailing_postcard_bytes() {
        let meta = MetaKeys::new(&Key32::from_bytes([3; 32]));
        let body = SnapshotBody {
            root: RootRef {
                id: NodeId([1; 32]),
                loc: None,
            },
            next_ino: 2,
            sealed_at_ns: 5,
            org: Uuid::nil(),
            lineage: Uuid::nil(),
            branch: None,
            prefetch: Vec::new(),
        };
        let parent = None;
        let epoch = 1;
        let format = format_version();
        let manifest = RefManifest::default();
        let manifest_bytes = serde_json::to_vec(&manifest).unwrap();
        let mut plaintext = postcard::to_stdvec(&body).unwrap();
        plaintext.push(0);
        let body_ct = meta.seal(&body_aad(parent, epoch), &plaintext);
        let id = compute_id(parent, epoch, &format, &manifest_bytes, &body_ct);
        let header = Header {
            format_version: format,
            snapshot_id: id,
            parent,
            epoch,
            state: "sealed".into(),
        };
        let header_bytes = serde_json::to_vec(&header).unwrap();
        let mut bytes = MAGIC.to_vec();
        for part in [&header_bytes, &manifest_bytes, &body_ct] {
            bytes.extend_from_slice(&(part.len() as u32).to_le_bytes());
            bytes.extend_from_slice(part);
        }
        let object = SnapshotObject::parse_for_id(id, &bytes).unwrap();
        assert!(object.open(&meta).is_err());
    }

    #[test]
    fn canonical_snapshot_component_at_wire_limit_is_accepted() {
        let parent = None;
        let epoch = 1;
        let format = format_version();
        let manifest_bytes = serde_json::to_vec(&RefManifest::default()).unwrap();
        let body = vec![7u8; SNAPSHOT_BODY_MAX];
        let id = compute_id(parent, epoch, &format, &manifest_bytes, &body);
        let header = Header {
            format_version: format,
            snapshot_id: id,
            parent,
            epoch,
            state: "sealed".into(),
        };
        let header_bytes = serde_json::to_vec(&header).unwrap();
        let mut bytes = MAGIC.to_vec();
        for part in [&header_bytes, &manifest_bytes, &body] {
            bytes.extend_from_slice(&(part.len() as u32).to_le_bytes());
            bytes.extend_from_slice(part);
        }
        let object = SnapshotObject::parse_for_id(id, &bytes).unwrap();
        assert_eq!(object.body.len(), SNAPSHOT_BODY_MAX);
    }

    #[test]
    fn open_rejects_inode_counter_above_the_exhausted_sentinel() {
        let meta = MetaKeys::new(&Key32::from_bytes([3; 32]));
        let mut body = SnapshotBody {
            root: RootRef {
                id: NodeId([1; 32]),
                loc: None,
            },
            next_ino: crate::model::EXHAUSTED_NEXT_INO,
            sealed_at_ns: 5,
            org: Uuid::nil(),
            lineage: Uuid::nil(),
            branch: None,
            prefetch: Vec::new(),
        };
        let (_, exhausted) = build(&meta, None, 1, &RefManifest::default(), &body);
        SnapshotObject::parse(&exhausted)
            .unwrap()
            .open(&meta)
            .unwrap();

        body.next_ino = u64::MAX;
        let (_, overflowed) = build(&meta, None, 1, &RefManifest::default(), &body);
        let error = SnapshotObject::parse(&overflowed)
            .unwrap()
            .open(&meta)
            .unwrap_err();
        assert!(matches!(error, Error::Corrupt(_)), "{error}");
    }
    #[test]
    fn parsing_rejects_noncanonical_and_unbounded_objects() {
        let meta = MetaKeys::new(&Key32::from_bytes([3; 32]));
        let body = SnapshotBody {
            root: RootRef {
                id: NodeId([1; 32]),
                loc: None,
            },
            next_ino: 2,
            sealed_at_ns: 0,
            org: Uuid::nil(),
            lineage: Uuid::nil(),
            branch: None,
            prefetch: Vec::new(),
        };
        let (_, bytes) = build(&meta, None, 1, &RefManifest::default(), &body);

        let mut trailing = bytes.clone();
        trailing.push(0);
        assert!(SnapshotObject::parse(&trailing).is_err());

        let mut bad_state = bytes.clone();
        let at = bad_state
            .windows(b"sealed".len())
            .position(|w| w == b"sealed")
            .unwrap();
        bad_state[at..at + 6].copy_from_slice(b"broken");
        assert!(SnapshotObject::parse(&bad_state).is_err());

        let header_len = u32::from_le_bytes(bytes[8..12].try_into().unwrap()) as usize;
        let mut noncanonical = Vec::with_capacity(bytes.len() + 1);
        noncanonical.extend_from_slice(MAGIC);
        noncanonical.extend_from_slice(&((header_len + 1) as u32).to_le_bytes());
        noncanonical.push(b' ');
        noncanonical.extend_from_slice(&bytes[12..]);
        assert!(SnapshotObject::parse(&noncanonical).is_err());

        let mut oversized_part = MAGIC.to_vec();
        oversized_part.extend_from_slice(&((MAX_HEADER_SIZE + 1) as u32).to_le_bytes());
        assert!(SnapshotObject::parse(&oversized_part).is_err());
    }
}
