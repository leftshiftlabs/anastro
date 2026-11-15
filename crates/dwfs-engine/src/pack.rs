//! Packfiles (§13.8): the only form in which blocks and tree nodes are
//! stored or transferred.
//!
//! ```text
//! "DWFSPAK1"                                    8-byte magic
//! entry ciphertexts, back to back
//! index: count × { kind u8, id [32], offset u64 LE, len u32 LE }   (45 bytes each)
//! footer: index_offset u64 LE, count u32 LE, version u32 LE (1), "DWFSIDX1"   (24 bytes)
//! ```
//!
//! The pack ID is `BLAKE3(pack bytes)`. The index is plaintext but holds only
//! keyed-hash IDs, kinds, offsets and lengths, so `schedd` can read it (a
//! range read of the footer, then of the index) and repack without keys.

use std::collections::HashSet;

use crate::error::{Error, Result};
use crate::ids::{EntryId, EntryKind, Location, PackId};
use crate::limits::{BLOCK_CIPHERTEXT_MAX, NODE_CIPHERTEXT_MAX, PACK_INDEX_MAX, PACK_WIRE_MAX};

pub const MAGIC: &[u8; 8] = b"DWFSPAK1";
pub const INDEX_MAGIC: &[u8; 8] = b"DWFSIDX1";
pub const FOOTER_LEN: usize = 24;
pub const INDEX_ENTRY_LEN: usize = 45;
const VERSION: u32 = 1;

/// `[filesystem] pack_size` (§4.2).
#[derive(Debug, Clone, Copy)]
pub struct PackSize {
    pub target: u64,
    pub max: u64,
}

impl Default for PackSize {
    fn default() -> Self {
        Self {
            target: 12 << 20,
            max: 16 << 20,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IndexEntry {
    pub kind: EntryKind,
    pub id: [u8; 32],
    pub offset: u64,
    pub len: u32,
}

impl IndexEntry {
    pub fn entry(&self) -> EntryId {
        EntryId {
            kind: self.kind,
            id: self.id,
        }
    }

    pub fn location(&self, pack_id: PackId) -> Location {
        Location {
            kind: self.kind,
            id: self.id,
            pack_id,
            offset: self.offset,
            len: self.len,
        }
    }
}

pub struct PackWriter {
    buf: Vec<u8>,
    index: Vec<IndexEntry>,
}

impl Default for PackWriter {
    fn default() -> Self {
        Self::new()
    }
}

impl PackWriter {
    pub fn new() -> Self {
        Self {
            buf: MAGIC.to_vec(),
            index: Vec::new(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.index.is_empty()
    }

    /// Size of the pack if finished now.
    pub fn len(&self) -> u64 {
        (self.buf.len() + self.index.len() * INDEX_ENTRY_LEN + FOOTER_LEN) as u64
    }

    /// Whether adding `entry_len` more bytes would take the pack past `max`.
    pub fn would_exceed(&self, entry_len: usize, max: u64) -> bool {
        !self.is_empty() && self.len() + (entry_len + INDEX_ENTRY_LEN) as u64 > max
    }

    /// Appends an entry; returns its offset.
    pub fn add(&mut self, kind: EntryKind, id: [u8; 32], ciphertext: &[u8]) -> u64 {
        let offset = self.buf.len() as u64;
        self.buf.extend_from_slice(ciphertext);
        self.index.push(IndexEntry {
            kind,
            id,
            offset,
            len: ciphertext.len() as u32,
        });
        offset
    }

    pub fn finish(mut self) -> FinishedPack {
        let index_offset = self.buf.len() as u64;
        for e in &self.index {
            self.buf.push(e.kind.to_u8());
            self.buf.extend_from_slice(&e.id);
            self.buf.extend_from_slice(&e.offset.to_le_bytes());
            self.buf.extend_from_slice(&e.len.to_le_bytes());
        }
        self.buf.extend_from_slice(&index_offset.to_le_bytes());
        self.buf
            .extend_from_slice(&(self.index.len() as u32).to_le_bytes());
        self.buf.extend_from_slice(&VERSION.to_le_bytes());
        self.buf.extend_from_slice(INDEX_MAGIC);
        FinishedPack {
            id: PackId(*blake3::hash(&self.buf).as_bytes()),
            bytes: self.buf,
            index: self.index,
        }
    }
}

pub struct FinishedPack {
    pub id: PackId,
    pub bytes: Vec<u8>,
    pub index: Vec<IndexEntry>,
}

/// Where the index sits, from the last [`FOOTER_LEN`] bytes of a pack.
#[derive(Debug, Clone, Copy)]
pub struct Footer {
    pub index_offset: u64,
    pub count: u32,
}

impl Footer {
    pub fn parse(tail: &[u8]) -> Result<Self> {
        if tail.len() != FOOTER_LEN || &tail[16..24] != INDEX_MAGIC {
            return Err(Error::corrupt("not a DWFS pack footer"));
        }
        let version = u32::from_le_bytes(tail[12..16].try_into().unwrap());
        if version != VERSION {
            return Err(Error::Format(format!("pack {version}")));
        }
        Ok(Self {
            index_offset: u64::from_le_bytes(tail[0..8].try_into().unwrap()),
            count: u32::from_le_bytes(tail[8..12].try_into().unwrap()),
        })
    }

    pub fn index_len(&self) -> Result<u64> {
        let len = u64::from(self.count)
            .checked_mul(INDEX_ENTRY_LEN as u64)
            .ok_or_else(|| Error::corrupt("pack index length overflows"))?;
        if len > PACK_INDEX_MAX {
            return Err(Error::corrupt("pack index exceeds limit"));
        }
        Ok(len)
    }
}

pub fn parse_index(bytes: &[u8], footer: &Footer) -> Result<Vec<IndexEntry>> {
    let index_len = footer.index_len()?;
    if bytes.len() as u64 != index_len {
        return Err(Error::corrupt("pack index has the wrong length"));
    }
    let count = usize::try_from(footer.count)
        .map_err(|_| Error::corrupt("pack entry count is not representable"))?;
    let mut entries = Vec::with_capacity(count);
    let mut seen = HashSet::with_capacity(count);
    let mut next_offset = MAGIC.len() as u64;
    for c in bytes.as_chunks::<INDEX_ENTRY_LEN>().0 {
        let e = IndexEntry {
            kind: EntryKind::from_u8(c[0]).ok_or_else(|| Error::corrupt("pack entry kind"))?,
            id: c[1..33].try_into().unwrap(),
            offset: u64::from_le_bytes(c[33..41].try_into().unwrap()),
            len: u32::from_le_bytes(c[41..45].try_into().unwrap()),
        };
        let entry_limit = match e.kind {
            EntryKind::Block => BLOCK_CIPHERTEXT_MAX,
            EntryKind::Node => NODE_CIPHERTEXT_MAX,
        };
        if e.len == 0 || u64::from(e.len) > entry_limit {
            return Err(Error::corrupt("pack entry length exceeds its type limit"));
        }
        if e.offset != next_offset {
            return Err(Error::corrupt(
                "pack entries are not contiguous and ordered",
            ));
        }
        next_offset = e
            .offset
            .checked_add(u64::from(e.len))
            .ok_or_else(|| Error::corrupt("pack entry range overflows"))?;
        if next_offset > footer.index_offset {
            return Err(Error::corrupt("pack entry out of bounds"));
        }
        if !seen.insert(e.entry()) {
            return Err(Error::corrupt("duplicate pack entry"));
        }
        entries.push(e);
    }
    if entries.len() != count || next_offset != footer.index_offset {
        return Err(Error::corrupt("pack index does not cover the data region"));
    }
    Ok(entries)
}

/// Proves the footer and index range against the complete file before a
/// caller allocates or reads the index.
pub fn validate_layout(file_len: u64, footer: &Footer) -> Result<std::ops::Range<u64>> {
    if file_len > PACK_WIRE_MAX {
        return Err(Error::corrupt("pack exceeds wire limit"));
    }
    let minimum = (MAGIC.len() + FOOTER_LEN) as u64;
    if file_len < minimum {
        return Err(Error::corrupt("pack too short"));
    }
    let index_len = footer.index_len()?;
    let footer_offset = file_len
        .checked_sub(FOOTER_LEN as u64)
        .ok_or_else(|| Error::corrupt("pack footer offset underflows"))?;
    let index_end = footer
        .index_offset
        .checked_add(index_len)
        .ok_or_else(|| Error::corrupt("pack index range overflows"))?;
    if footer.index_offset < MAGIC.len() as u64 || index_end != footer_offset {
        return Err(Error::corrupt("pack index does not end at the footer"));
    }
    Ok(footer.index_offset..index_end)
}

/// A whole pack in memory, checked against its ID.
pub struct Pack<'a> {
    pub id: PackId,
    pub bytes: &'a [u8],
    pub index: Vec<IndexEntry>,
}

impl<'a> Pack<'a> {
    pub fn parse(id: PackId, bytes: &'a [u8]) -> Result<Self> {
        if blake3::hash(bytes).as_bytes() != &id.0 {
            return Err(Error::corrupt(format!("pack {id} does not match its ID")));
        }
        Self::parse_unverified(id, bytes)
    }

    fn parse_unverified(id: PackId, bytes: &'a [u8]) -> Result<Self> {
        if bytes.len() as u64 > PACK_WIRE_MAX {
            return Err(Error::corrupt("pack exceeds wire limit"));
        }
        if bytes.len() < MAGIC.len() + FOOTER_LEN || &bytes[..8] != MAGIC {
            return Err(Error::corrupt("not a DWFS pack"));
        }
        let footer = Footer::parse(&bytes[bytes.len() - FOOTER_LEN..])?;
        let range = validate_layout(bytes.len() as u64, &footer)?;
        let start = usize::try_from(range.start)
            .map_err(|_| Error::corrupt("pack index offset is not representable"))?;
        let end = usize::try_from(range.end)
            .map_err(|_| Error::corrupt("pack index end is not representable"))?;
        let index = parse_index(&bytes[start..end], &footer)?;
        Ok(Self { id, bytes, index })
    }

    pub fn entry(&self, e: &IndexEntry) -> &'a [u8] {
        &self.bytes[e.offset as usize..e.offset as usize + e.len as usize]
    }
}

/// One new pack from [`repack`], with the locations to write in one
/// transaction (§13.8).
pub struct Repacked {
    pub pack: FinishedPack,
    pub moved: Vec<Location>,
}

/// Copies the live entries of `packs` into new packs of at most `size.max`
/// bytes, in their original order (which keeps the replicator's locality).
/// Keyless: entries are copied as ciphertext. An ID found in several input
/// packs is copied once. The inputs become superseded once the new locations
/// are registered; deleting them is GC's job after `delete_after`.
pub fn repack(
    packs: &[(PackId, &[u8])],
    mut live: impl FnMut(&EntryId) -> bool,
    size: PackSize,
) -> Result<Vec<Repacked>> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    let mut cur = PackWriter::new();
    let mut pending: Vec<IndexEntry> = Vec::new();
    let close = |cur: PackWriter, pending: &mut Vec<IndexEntry>, out: &mut Vec<Repacked>| {
        let pack = cur.finish();
        let moved = pending.drain(..).map(|e| e.location(pack.id)).collect();
        out.push(Repacked { pack, moved });
    };
    for (id, bytes) in packs {
        let pack = Pack::parse(*id, bytes)?;
        for e in &pack.index {
            if !live(&e.entry()) || !seen.insert(e.entry()) {
                continue;
            }
            let ct = pack.entry(e);
            if cur.would_exceed(ct.len(), size.max) {
                close(std::mem::take(&mut cur), &mut pending, &mut out);
            }
            let offset = cur.add(e.kind, e.id, ct);
            pending.push(IndexEntry { offset, ..*e });
        }
    }
    if !cur.is_empty() {
        close(cur, &mut pending, &mut out);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn build(entries: &[(EntryKind, [u8; 32], Vec<u8>)]) -> FinishedPack {
        let mut w = PackWriter::new();
        for (k, id, ct) in entries {
            w.add(*k, *id, ct);
        }
        w.finish()
    }

    proptest! {
        #[test]
        fn round_trip(entries in prop::collection::vec(
            (prop::bool::ANY, any::<[u8; 32]>(), prop::collection::vec(any::<u8>(), 1..300)), 0..40)
        ) {
            let entries: Vec<_> = entries.into_iter()
                .map(|(b, id, ct)| (if b { EntryKind::Block } else { EntryKind::Node }, id, ct))
                .collect();
            let p = build(&entries);
            let pack = Pack::parse(p.id, &p.bytes).unwrap();
            prop_assert_eq!(pack.index.len(), entries.len());
            for (e, (k, id, ct)) in pack.index.iter().zip(&entries) {
                prop_assert_eq!(e.kind, *k);
                prop_assert_eq!(&e.id, id);
                prop_assert_eq!(pack.entry(e), &ct[..]);
            }
            // Keyless reading from the tail, as schedd does with range reads.
            let footer = Footer::parse(&p.bytes[p.bytes.len() - FOOTER_LEN..]).unwrap();
            let start = footer.index_offset as usize;
            let idx = parse_index(&p.bytes[start..start + footer.index_len().unwrap() as usize], &footer).unwrap();
            prop_assert_eq!(idx, p.index);
        }

        #[test]
        fn repack_keeps_exactly_the_live_entries(
            a in prop::collection::vec((any::<[u8; 32]>(), prop::collection::vec(any::<u8>(), 1..2000), any::<bool>()), 0..30),
            max in 200u64..20_000,
        ) {
            let p1 = build(&a.iter().map(|(id, ct, _)| (EntryKind::Block, *id, ct.clone())).collect::<Vec<_>>());
            let live: HashSet<[u8; 32]> = a.iter().filter(|e| e.2).map(|e| e.0).collect();
            let out = repack(&[(p1.id, &p1.bytes)], |e| live.contains(&e.id), PackSize { target: max, max }).unwrap();
            let mut got = HashSet::new();
            for r in &out {
                let pack = Pack::parse(r.pack.id, &r.pack.bytes).unwrap();
                prop_assert!(pack.index.len() == 1 || r.pack.bytes.len() as u64 <= max);
                for l in &r.moved {
                    prop_assert_eq!(l.pack_id, r.pack.id);
                    let src = a.iter().find(|e| e.0 == l.id).unwrap();
                    prop_assert_eq!(&r.pack.bytes[l.offset as usize..][..l.len as usize], &src.1[..]);
                    got.insert(l.id);
                }
            }
            prop_assert_eq!(got, live);
        }
    }

    #[test]
    fn tampering_is_detected() {
        let p = build(&[(EntryKind::Node, [1; 32], vec![1, 2, 3])]);
        let mut b = p.bytes.clone();
        b[9] ^= 1;
        assert!(Pack::parse(p.id, &b).is_err());
    }

    #[test]
    fn forged_counts_and_entry_ranges_fail_before_allocation() {
        let footer = Footer {
            index_offset: MAGIC.len() as u64,
            count: u32::MAX,
        };
        assert!(footer.index_len().is_err());

        let footer = Footer {
            index_offset: 9,
            count: 1,
        };
        let valid_entry = {
            let mut bytes = Vec::with_capacity(INDEX_ENTRY_LEN);
            bytes.push(EntryKind::Block.to_u8());
            bytes.extend_from_slice(&[1; 32]);
            bytes.extend_from_slice(&8u64.to_le_bytes());
            bytes.extend_from_slice(&1u32.to_le_bytes());
            bytes
        };
        assert!(parse_index(&valid_entry, &footer).is_ok());
        let mut with_trailing_byte = valid_entry.clone();
        with_trailing_byte.push(0);
        assert!(parse_index(&with_trailing_byte, &footer).is_err());
        assert!(parse_index(&valid_entry[..INDEX_ENTRY_LEN - 1], &footer).is_err());

        let entry = |offset: u64, len: u32, id: u8| {
            let mut bytes = Vec::with_capacity(INDEX_ENTRY_LEN);
            bytes.push(EntryKind::Block.to_u8());
            bytes.extend_from_slice(&[id; 32]);
            bytes.extend_from_slice(&offset.to_le_bytes());
            bytes.extend_from_slice(&len.to_le_bytes());
            bytes
        };
        let footer = Footer {
            index_offset: 12,
            count: 1,
        };
        assert!(parse_index(&entry(u64::MAX - 1, 4, 1), &footer).is_err());
        assert!(parse_index(&entry(8, u32::MAX, 1), &footer).is_err());

        let mut duplicate = entry(8, 2, 1);
        duplicate.extend(entry(10, 2, 1));
        let footer = Footer {
            index_offset: 12,
            count: 2,
        };
        assert!(parse_index(&duplicate, &footer).is_err());
    }

    #[test]
    fn canonical_pack_at_wire_limit_is_accepted() {
        let entries = 33usize;
        let data_bytes = crate::limits::PACK_WIRE_MAX as usize
            - MAGIC.len()
            - FOOTER_LEN
            - entries * INDEX_ENTRY_LEN;
        let base = data_bytes / entries;
        let remainder = data_bytes % entries;
        let mut writer = PackWriter::new();
        for i in 0..entries {
            let len = base + usize::from(i < remainder);
            assert!(len as u64 <= NODE_CIPHERTEXT_MAX);
            let mut id = [0u8; 32];
            id[..8].copy_from_slice(&(i as u64).to_le_bytes());
            writer.add(EntryKind::Node, id, &vec![i as u8; len]);
        }
        let pack = writer.finish();
        assert_eq!(pack.bytes.len() as u64, crate::limits::PACK_WIRE_MAX);
        assert_eq!(
            Pack::parse(pack.id, &pack.bytes).unwrap().index.len(),
            entries
        );
    }
}
