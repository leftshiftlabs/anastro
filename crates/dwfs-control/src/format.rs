//! The plaintext parts of DWFS objects that the keyless control plane reads
//! (§13.3, §13.8), in the formats runners write: parsed with the engine's
//! own code ([`anastro_dwfs_engine::snapshot`], [`anastro_dwfs_engine::pack`]),
//! so the two can't drift. Everything else in them is ciphertext the control
//! plane never touches.
//!
//! A snapshot object's ref manifest is relative to its parent. Nodes are
//! sets (a tree holds a node at most once); blocks are counted, since one
//! block may back many file ranges. GC sees both as [`Change`]s: a node
//! added is `+1`, one removed `-1`, a block its net change in references. A
//! snapshot reaches the IDs whose sum along its ancestry is positive.

use anastro_dwfs_engine::pack::{self as engine_pack, PackWriter};
use anastro_dwfs_engine::snapshot as engine_snapshot;

use crate::ids::{ObjectId, PackId, SnapshotId};

pub use anastro_dwfs_engine::ids::EntryKind;
pub use anastro_dwfs_engine::pack::{FOOTER_LEN, Footer, INDEX_ENTRY_LEN};

/// What this build writes in `CommitSnapshot` when the runner names none.
pub const FORMAT_VERSION: &str = "1.0";

#[derive(Debug, thiserror::Error)]
pub enum FormatError {
    #[error(transparent)]
    Engine(#[from] anastro_dwfs_engine::Error),
    #[error("snapshot epoch {0} is out of range")]
    Epoch(u64),
}

/// A format version this build reads: readers refuse other majors, minors
/// only add optional fields (§13.3).
pub fn supported(version: &str) -> bool {
    version.split('.').next().and_then(|m| m.parse().ok()) == Some(engine_snapshot::FORMAT_MAJOR)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SnapshotHeader {
    pub snapshot_id: SnapshotId,
    pub parent: Option<SnapshotId>,
    pub epoch: i64,
    pub format_version: String,
}

/// One ID's change in references relative to the parent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Change {
    pub id: ObjectId,
    pub refs: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SnapshotObject {
    pub header: SnapshotHeader,
    pub changes: Vec<Change>,
    /// Every pack holding an entry the snapshot added.
    pub packs: Vec<PackId>,
    pub object_size: u64,
    pub object_digest: String,
    pub manifest_digest: String,
    pub body_digest: String,
}

impl SnapshotObject {
    /// Parse `snap/<id>` and check its ID against its contents, without keys.
    pub fn decode(bytes: &[u8]) -> Result<Self, FormatError> {
        let o = engine_snapshot::SnapshotObject::parse(bytes)?;
        let m = &o.manifest;
        let changes = m
            .nodes_added
            .iter()
            .map(|n| Change {
                id: ObjectId(n.id.0),
                refs: 1,
            })
            .chain(m.nodes_removed.iter().map(|n| Change {
                id: ObjectId(n.0),
                refs: -1,
            }))
            .chain(m.blocks.iter().map(|b| Change {
                id: ObjectId(b.id.0),
                refs: b.refs,
            }))
            .collect();
        Ok(Self {
            header: SnapshotHeader {
                snapshot_id: snapshot_id(&o.header.snapshot_id),
                parent: o.header.parent.as_ref().map(snapshot_id),
                epoch: i64::try_from(o.header.epoch)
                    .map_err(|_| FormatError::Epoch(o.header.epoch))?,
                format_version: o.header.format_version.clone(),
            },
            changes,
            packs: m.packs.iter().map(pack_id).collect(),
            object_size: bytes.len() as u64,
            object_digest: blake3::hash(bytes).to_hex().to_string(),
            manifest_digest: hex(&o.manifest_digest()),
            body_digest: hex(&o.body_digest()),
        })
    }

    pub fn id(&self) -> &SnapshotId {
        &self.header.snapshot_id
    }
}

fn hex(bytes: &[u8; 32]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn snapshot_id(id: &anastro_dwfs_engine::ids::SnapshotId) -> SnapshotId {
    id.to_hex().parse().expect("engine IDs are 64 hex digits")
}

fn pack_id(id: &anastro_dwfs_engine::ids::PackId) -> PackId {
    id.to_hex().parse().expect("engine IDs are 64 hex digits")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PackEntry {
    pub id: ObjectId,
    pub kind: EntryKind,
    pub offset: u64,
    pub len: u32,
}

impl From<&engine_pack::IndexEntry> for PackEntry {
    fn from(e: &engine_pack::IndexEntry) -> Self {
        Self {
            id: ObjectId(e.id),
            kind: e.kind,
            offset: e.offset,
            len: e.len,
        }
    }
}

/// Build a pack from ciphertexts, in order: what repacking writes.
pub fn encode_pack(entries: &[(ObjectId, EntryKind, &[u8])]) -> (PackId, Vec<u8>, Vec<PackEntry>) {
    let mut w = PackWriter::new();
    for (id, kind, data) in entries {
        w.add(*kind, id.0, data);
    }
    let p = w.finish();
    (
        pack_id(&p.id),
        p.bytes,
        p.index.iter().map(PackEntry::from).collect(),
    )
}

/// Where the index is, from a pack's last [`FOOTER_LEN`] bytes.
pub fn decode_footer(tail: &[u8]) -> Result<Footer, FormatError> {
    Ok(Footer::parse(tail)?)
}

/// The index: [`Footer::index_len`] bytes from [`Footer::index_offset`].
pub fn decode_index(index: &[u8], footer: &Footer) -> Result<Vec<PackEntry>, FormatError> {
    Ok(engine_pack::parse_index(index, footer)?
        .iter()
        .map(PackEntry::from)
        .collect())
}

/// A whole pack's index, checked against its ID.
pub fn pack_index(id: &PackId, pack: &[u8]) -> Result<Vec<PackEntry>, FormatError> {
    let id = engine_pack_id(id);
    Ok(engine_pack::Pack::parse(id, pack)?
        .index
        .iter()
        .map(PackEntry::from)
        .collect())
}

fn engine_pack_id(id: &PackId) -> anastro_dwfs_engine::ids::PackId {
    id.as_str().parse().expect("pack IDs are 64 hex digits")
}

#[cfg(test)]
mod tests {
    use anastro_dwfs_engine::crypto::{Key32, MetaKeys};
    use anastro_dwfs_engine::ids::{BlockId, NodeId, PackId as EPackId, SnapshotId as ESnap};
    use anastro_dwfs_engine::snapshot::{
        BlockDelta, NodeRef, RefManifest, RootRef, SnapshotBody, build,
    };
    use uuid::Uuid;

    use super::*;

    #[test]
    fn reads_engine_snapshot_objects() {
        let manifest = RefManifest {
            nodes_added: vec![NodeRef {
                id: NodeId([1; 32]),
                len: 100,
            }],
            nodes_removed: vec![NodeId([2; 32])],
            blocks: vec![
                BlockDelta {
                    id: BlockId([3; 32]),
                    len: 10,
                    refs: 2,
                },
                BlockDelta {
                    id: BlockId([4; 32]),
                    len: 10,
                    refs: -1,
                },
            ],
            packs: vec![EPackId([5; 32])],
        };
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
        let meta = MetaKeys::new(&Key32::from_bytes([9; 32]));
        let (id, bytes) = build(&meta, Some(ESnap([7; 32])), 3, &manifest, &body);
        let o = SnapshotObject::decode(&bytes).unwrap();
        assert_eq!(o.id().as_str(), id.to_hex());
        assert_eq!(o.header.parent.as_ref().unwrap().as_str(), "07".repeat(32));
        assert_eq!(o.header.epoch, 3);
        assert!(supported(&o.header.format_version));
        assert_eq!(
            o.changes,
            [
                Change {
                    id: ObjectId([1; 32]),
                    refs: 1
                },
                Change {
                    id: ObjectId([2; 32]),
                    refs: -1
                },
                Change {
                    id: ObjectId([3; 32]),
                    refs: 2
                },
                Change {
                    id: ObjectId([4; 32]),
                    refs: -1
                },
            ]
        );
        assert_eq!(o.packs, ["05".repeat(32).parse::<PackId>().unwrap()]);

        let mut tampered = bytes.clone();
        *tampered.last_mut().unwrap() ^= 1;
        assert!(SnapshotObject::decode(&tampered).is_err());
        assert!(SnapshotObject::decode(&bytes[..20]).is_err());
        assert!(SnapshotObject::decode(b"NOTASNAPxxxx").is_err());
    }

    #[test]
    fn packs_round_trip() {
        let (id, bytes, index) = encode_pack(&[
            (ObjectId([1; 32]), EntryKind::Block, b"aaaa"),
            (ObjectId([2; 32]), EntryKind::Node, b"bb"),
        ]);
        assert_eq!(id, PackId::of(&bytes));
        assert_eq!(pack_index(&id, &bytes).unwrap(), index);
        assert_eq!(
            &bytes[index[1].offset as usize..][..index[1].len as usize],
            b"bb"
        );
        assert_eq!(index[1].kind, EntryKind::Node);
        // Keyless, from the tail, as reindexing reads it.
        let footer = decode_footer(&bytes[bytes.len() - FOOTER_LEN..]).unwrap();
        let start = footer.index_offset as usize;
        let idx = decode_index(
            &bytes[start..start + footer.index_len().unwrap() as usize],
            &footer,
        );
        assert_eq!(idx.unwrap(), index);
        assert!(pack_index(&id, &bytes[..bytes.len() - 1]).is_err());
    }

    #[test]
    fn versions() {
        assert!(supported("1.0") && supported("1.7"));
        assert!(!supported("2.0") && !supported("") && !supported("x.1"));
    }
}
