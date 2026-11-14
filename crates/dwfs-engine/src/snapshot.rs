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

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::crypto::MetaKeys;
use crate::error::{Error, Result};
use crate::ids::{BlockId, NodeId, PackId, SnapshotId};
use crate::tree::{ChildRef, NodeLoc, PackSlot};

const MAGIC: &[u8; 8] = b"DWFSSNAP";
pub const FORMAT_MAJOR: u32 = 1;
pub const FORMAT_MINOR: u32 = 0;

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
    pub nodes_added: Vec<NodeRef>,
    pub nodes_removed: Vec<NodeId>,
    /// Net change in the number of references to each block; an ID appears
    /// at most once, with a non-zero `refs`.
    pub blocks: Vec<BlockDelta>,
    /// Every pack holding an entry this snapshot added: the ones its seal
    /// wrote and any earlier ones it reuses blocks from. Upload them all
    /// before the snapshot object.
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
    pub prefetch: Vec<u64>,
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
}

impl SnapshotObject {
    /// Parses and checks the ID against the contents.
    pub fn parse(bytes: &[u8]) -> Result<Self> {
        let rest = bytes
            .strip_prefix(MAGIC)
            .ok_or_else(|| Error::corrupt("not a DWFS snapshot object"))?;
        let mut parts = Vec::with_capacity(3);
        let mut r = rest;
        for _ in 0..3 {
            if r.len() < 4 {
                return Err(Error::corrupt("truncated snapshot object"));
            }
            let n = u32::from_le_bytes(r[..4].try_into().unwrap()) as usize;
            r = &r[4..];
            if r.len() < n {
                return Err(Error::corrupt("truncated snapshot object"));
            }
            parts.push(&r[..n]);
            r = &r[n..];
        }
        let header: Header = serde_json::from_slice(parts[0])
            .map_err(|e| Error::corrupt(format!("snapshot header: {e}")))?;
        let major = header
            .format_version
            .split('.')
            .next()
            .and_then(|m| m.parse::<u32>().ok());
        if major != Some(FORMAT_MAJOR) {
            return Err(Error::Format(header.format_version));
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
        let manifest = serde_json::from_slice(parts[1])
            .map_err(|e| Error::corrupt(format!("ref manifest: {e}")))?;
        Ok(Self {
            header,
            manifest,
            body: parts[2].to_vec(),
        })
    }

    pub fn id(&self) -> SnapshotId {
        self.header.snapshot_id
    }

    pub fn open(&self, meta: &MetaKeys) -> Result<SnapshotBody> {
        let pt = meta.open(&body_aad(self.header.parent, self.header.epoch), &self.body)?;
        let body: SnapshotBody = postcard::take_from_bytes(&pt)?.0;
        if !(crate::model::ROOT_INO + 1..=crate::model::EXHAUSTED_NEXT_INO).contains(&body.next_ino)
        {
            return Err(Error::corrupt("snapshot inode counter is out of range"));
        }
        Ok(body)
    }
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
}
