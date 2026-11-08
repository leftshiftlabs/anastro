//! The plaintext parts of DWFS objects that the keyless control plane reads
//! (§13.3, §13.8): a snapshot object's public header and ref manifest, and a
//! pack's index. Everything else in them is ciphertext it never touches.
//!
//! Snapshot object, at `o/<org>/snap/<snapshot_id>`:
//!
//! ```text
//! "DWFSSNAP"                        magic, 8 bytes
//! u32 BE  header length, then the header: JSON {snapshot_id, parent, epoch, format_version}
//! u32 BE  added count,   then that many 32-byte IDs
//! u32 BE  removed count, then that many 32-byte IDs
//! body    the snapshot object proper, encrypted with the lineage key
//! ```
//!
//! `snapshot_id` = BLAKE3(body). The ref manifest (added, removed) is relative
//! to `parent`: a snapshot reaches its parent's IDs, less `removed`, plus
//! `added`.
//!
//! Pack, at `o/<org>/packs/<pack_id>`, `pack_id` = BLAKE3(all its bytes):
//!
//! ```text
//! entries   ciphertexts, back to back
//! index     u32 BE count, then per entry: id (32) | kind u8 (0 block, 1 node) | offset u64 BE | len u32 BE
//! footer    u64 BE index offset | "DWFSPACK"      16 bytes
//! ```

use bytes::Bytes;
use serde::{Deserialize, Serialize};

use crate::ids::{ObjectId, PackId, SnapshotId};

pub const SNAPSHOT_MAGIC: &[u8; 8] = b"DWFSSNAP";
pub const PACK_MAGIC: &[u8; 8] = b"DWFSPACK";
/// Readers refuse other majors; minors only add optional fields (§13.3).
pub const FORMAT_VERSION: &str = "1.0";
pub const FOOTER_LEN: u64 = 16;
const INDEX_ENTRY_LEN: usize = 32 + 1 + 8 + 4;

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum FormatError {
    #[error("not a DWFS {0}")]
    Magic(&'static str),
    #[error("truncated {0}")]
    Truncated(&'static str),
    #[error("snapshot header: {0}")]
    Header(String),
    #[error("unsupported format version {0}")]
    Version(String),
    #[error("snapshot ID {claimed} doesn't match its body ({actual})")]
    Id {
        claimed: SnapshotId,
        actual: SnapshotId,
    },
    #[error("pack index entry {0} lies outside the pack's entries")]
    Entry(usize),
}

/// A format version this build reads.
pub fn supported(version: &str) -> bool {
    version.split('.').next() == Some("1")
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SnapshotHeader {
    pub snapshot_id: SnapshotId,
    pub parent: Option<SnapshotId>,
    pub epoch: i64,
    pub format_version: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SnapshotObject {
    pub header: SnapshotHeader,
    pub added: Vec<ObjectId>,
    pub removed: Vec<ObjectId>,
    pub body: Bytes,
}

impl SnapshotObject {
    /// A snapshot object around an encrypted `body`; its ID is BLAKE3(body).
    pub fn new(
        parent: Option<SnapshotId>,
        epoch: i64,
        added: Vec<ObjectId>,
        removed: Vec<ObjectId>,
        body: Bytes,
    ) -> Self {
        Self {
            header: SnapshotHeader {
                snapshot_id: SnapshotId::of(&body),
                parent,
                epoch,
                format_version: FORMAT_VERSION.into(),
            },
            added,
            removed,
            body,
        }
    }

    pub fn id(&self) -> &SnapshotId {
        &self.header.snapshot_id
    }

    pub fn encode(&self) -> Vec<u8> {
        let header = serde_json::to_vec(&self.header).expect("header serializes");
        let mut out = Vec::with_capacity(
            8 + 12 + header.len() + 32 * (self.added.len() + self.removed.len()) + self.body.len(),
        );
        out.extend_from_slice(SNAPSHOT_MAGIC);
        out.extend_from_slice(&(header.len() as u32).to_be_bytes());
        out.extend_from_slice(&header);
        for ids in [&self.added, &self.removed] {
            out.extend_from_slice(&(ids.len() as u32).to_be_bytes());
            for id in ids {
                out.extend_from_slice(&id.0);
            }
        }
        out.extend_from_slice(&self.body);
        out
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, FormatError> {
        let mut r = Reader(bytes);
        if r.take(8, "snapshot object")? != SNAPSHOT_MAGIC {
            return Err(FormatError::Magic("snapshot object"));
        }
        let len = r.u32("snapshot header")? as usize;
        let header: SnapshotHeader = serde_json::from_slice(r.take(len, "snapshot header")?)
            .map_err(|e| FormatError::Header(e.to_string()))?;
        if !supported(&header.format_version) {
            return Err(FormatError::Version(header.format_version));
        }
        let mut lists = [Vec::new(), Vec::new()];
        for list in &mut lists {
            let n = r.u32("ref manifest")? as usize;
            let ids = r.take(
                n.checked_mul(32)
                    .ok_or(FormatError::Truncated("ref manifest"))?,
                "ref manifest",
            )?;
            list.extend(
                ids.chunks(32)
                    .map(|c| ObjectId::from_slice(c).expect("32 bytes")),
            );
        }
        let [added, removed] = lists;
        let body = Bytes::copy_from_slice(r.0);
        let actual = SnapshotId::of(&body);
        if actual != header.snapshot_id {
            return Err(FormatError::Id {
                claimed: header.snapshot_id,
                actual,
            });
        }
        Ok(Self {
            header,
            added,
            removed,
            body,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EntryKind {
    Block,
    Node,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PackEntry {
    pub id: ObjectId,
    pub kind: EntryKind,
    pub offset: u64,
    pub len: u32,
}

/// Build a pack from ciphertexts, in order.
pub fn encode_pack(entries: &[(ObjectId, EntryKind, &[u8])]) -> (PackId, Vec<u8>, Vec<PackEntry>) {
    let mut out = Vec::new();
    let mut index = Vec::with_capacity(entries.len());
    for (id, kind, data) in entries {
        index.push(PackEntry {
            id: *id,
            kind: *kind,
            offset: out.len() as u64,
            len: data.len() as u32,
        });
        out.extend_from_slice(data);
    }
    let index_offset = out.len() as u64;
    out.extend_from_slice(&(index.len() as u32).to_be_bytes());
    for e in &index {
        out.extend_from_slice(&e.id.0);
        out.push(match e.kind {
            EntryKind::Block => 0,
            EntryKind::Node => 1,
        });
        out.extend_from_slice(&e.offset.to_be_bytes());
        out.extend_from_slice(&e.len.to_be_bytes());
    }
    out.extend_from_slice(&index_offset.to_be_bytes());
    out.extend_from_slice(PACK_MAGIC);
    (PackId::of(&out), out, index)
}

/// The index offset, from a pack's last [`FOOTER_LEN`] bytes.
pub fn decode_footer(footer: &[u8]) -> Result<u64, FormatError> {
    if footer.len() != FOOTER_LEN as usize {
        return Err(FormatError::Truncated("pack footer"));
    }
    if &footer[8..] != PACK_MAGIC {
        return Err(FormatError::Magic("pack"));
    }
    Ok(u64::from_be_bytes(footer[..8].try_into().expect("8 bytes")))
}

/// The index: the bytes from the index offset up to the footer.
pub fn decode_index(index: &[u8], index_offset: u64) -> Result<Vec<PackEntry>, FormatError> {
    let mut r = Reader(index);
    let n = r.u32("pack index")? as usize;
    let body = r.take(
        n.checked_mul(INDEX_ENTRY_LEN)
            .ok_or(FormatError::Truncated("pack index"))?,
        "pack index",
    )?;
    body.chunks(INDEX_ENTRY_LEN)
        .enumerate()
        .map(|(i, c)| {
            let kind = match c[32] {
                0 => EntryKind::Block,
                1 => EntryKind::Node,
                _ => return Err(FormatError::Entry(i)),
            };
            let offset = u64::from_be_bytes(c[33..41].try_into().expect("8 bytes"));
            let len = u32::from_be_bytes(c[41..45].try_into().expect("4 bytes"));
            if len == 0
                || offset
                    .checked_add(len.into())
                    .is_none_or(|end| end > index_offset)
            {
                return Err(FormatError::Entry(i));
            }
            Ok(PackEntry {
                id: ObjectId::from_slice(&c[..32]).expect("32 bytes"),
                kind,
                offset,
                len,
            })
        })
        .collect()
}

/// A whole pack's index, for tests and small packs.
pub fn pack_index(pack: &[u8]) -> Result<Vec<PackEntry>, FormatError> {
    let len = pack.len() as u64;
    if len < FOOTER_LEN {
        return Err(FormatError::Truncated("pack"));
    }
    let offset = decode_footer(&pack[(len - FOOTER_LEN) as usize..])?;
    if offset > len - FOOTER_LEN {
        return Err(FormatError::Truncated("pack index"));
    }
    decode_index(&pack[offset as usize..(len - FOOTER_LEN) as usize], offset)
}

struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn take(&mut self, n: usize, what: &'static str) -> Result<&'a [u8], FormatError> {
        if self.0.len() < n {
            return Err(FormatError::Truncated(what));
        }
        let (head, rest) = self.0.split_at(n);
        self.0 = rest;
        Ok(head)
    }

    fn u32(&mut self, what: &'static str) -> Result<u32, FormatError> {
        Ok(u32::from_be_bytes(
            self.take(4, what)?.try_into().expect("4 bytes"),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn oid(n: u8) -> ObjectId {
        ObjectId([n; 32])
    }

    #[test]
    fn snapshot_objects_round_trip() {
        let parent = SnapshotId::of(b"parent");
        let snap = SnapshotObject::new(
            Some(parent),
            7,
            vec![oid(1), oid(2)],
            vec![oid(3)],
            Bytes::from_static(b"ciphertext"),
        );
        let bytes = snap.encode();
        assert_eq!(SnapshotObject::decode(&bytes).unwrap(), snap);

        let mut tampered = bytes.clone();
        *tampered.last_mut().unwrap() ^= 1;
        assert!(matches!(
            SnapshotObject::decode(&tampered),
            Err(FormatError::Id { .. })
        ));
        assert!(SnapshotObject::decode(&bytes[..20]).is_err());
        assert_eq!(
            SnapshotObject::decode(b"NOTASNAPxxxx"),
            Err(FormatError::Magic("snapshot object"))
        );
    }

    #[test]
    fn packs_round_trip() {
        let (id, bytes, index) = encode_pack(&[
            (oid(1), EntryKind::Block, b"aaaa"),
            (oid(2), EntryKind::Node, b"bb"),
        ]);
        assert_eq!(id, PackId::of(&bytes));
        assert_eq!(pack_index(&bytes).unwrap(), index);
        assert_eq!(index[1].offset, 4);
        assert_eq!(
            &bytes[index[1].offset as usize..][..index[1].len as usize],
            b"bb"
        );
        assert!(pack_index(&bytes[..bytes.len() - 1]).is_err());
    }

    #[test]
    fn versions() {
        assert!(supported("1.0") && supported("1.7"));
        assert!(!supported("2.0") && !supported(""));
    }
}
