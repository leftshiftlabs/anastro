//! What the metadata tree holds (§13.3): keys and records.
//!
//! | Key | Value |
//! | --- | --- |
//! | `I` ino | [`Inode`] |
//! | `D` dir_ino name | [`Dirent`] |
//! | `N` dir_ino nfc(name) | canonical name bytes (non-ASCII names only, §13.4) |
//! | `X` ino name | xattr value (≤ 64 KiB) |
//! | `B` ino block_index | [`BlockRef`] (files past [`BLOCK_LIST_MAX`] blocks) |
//!
//! Inode numbers and block indexes are big-endian, so a directory's entries
//! and a file's blocks are contiguous key ranges. Records are postcard with a
//! leading version byte; decoders ignore trailing bytes, so a minor format
//! version can append optional fields.

use serde::{Deserialize, Serialize};

use crate::crypto::{BlockKey, TAG_LEN};
use crate::error::{Error, Result};
use crate::ids::{BlockId, PackId};

pub type Ino = u64;

pub const ROOT_INO: Ino = 1;
/// Highest inode identity a volume may allocate or persist. The next value is
/// the exhausted allocator sentinel; `u64::MAX` stays outside both domains.
pub const MAX_INO: Ino = u64::MAX - 2;
pub(crate) const EXHAUSTED_NEXT_INO: Ino = MAX_INO + 1;
/// Fixed 64 KiB blocks aligned to file offsets (§13.3).
pub const BLOCK_SIZE: u64 = 64 << 10;
/// Files up to this size are stored in their inode record.
pub const INLINE_MAX: u64 = 4096;
/// Files with up to this many blocks keep their block list in the inode
/// record; bigger ones use `B/` entries.
pub const BLOCK_LIST_MAX: usize = 4;
pub const XATTR_VALUE_MAX: usize = 64 << 10;
pub const NAME_MAX: usize = 255;
const RECORD_VERSION: u8 = 1;

pub mod key {
    use super::Ino;
    use crate::error::{Error, Result};

    pub const BLOCK: u8 = b'B';
    pub const DIRENT: u8 = b'D';
    pub const INODE: u8 = b'I';
    pub const NORM: u8 = b'N';
    pub const XATTR: u8 = b'X';

    fn with(tag: u8, ino: Ino, rest: &[u8]) -> Vec<u8> {
        let mut k = Vec::with_capacity(9 + rest.len());
        k.push(tag);
        k.extend_from_slice(&ino.to_be_bytes());
        k.extend_from_slice(rest);
        k
    }

    pub fn inode(ino: Ino) -> Vec<u8> {
        with(INODE, ino, &[])
    }

    pub fn dirent(dir: Ino, name: &[u8]) -> Vec<u8> {
        with(DIRENT, dir, name)
    }

    pub fn dirents(dir: Ino) -> Vec<u8> {
        with(DIRENT, dir, &[])
    }

    pub fn norm(dir: Ino, nfc: &[u8]) -> Vec<u8> {
        with(NORM, dir, nfc)
    }

    pub fn xattr(ino: Ino, name: &[u8]) -> Vec<u8> {
        with(XATTR, ino, name)
    }

    pub fn xattrs(ino: Ino) -> Vec<u8> {
        with(XATTR, ino, &[])
    }

    pub fn block(ino: Ino, idx: u64) -> Vec<u8> {
        with(BLOCK, ino, &idx.to_be_bytes())
    }

    pub fn blocks(ino: Ino) -> Vec<u8> {
        with(BLOCK, ino, &[])
    }

    /// Checks the structural shape shared by every metadata key.
    ///
    /// Names have their own operation-specific validation before live writes.
    /// This check is the lower-level boundary used when keys come from
    /// persisted data, where every variant must at least contain its complete
    /// fixed-width fields and named-key variants must have a name.
    pub fn validate(k: &[u8]) -> Result<()> {
        let valid = match k.first() {
            Some(&INODE) => k.len() == 9,
            Some(&BLOCK) => k.len() == 17,
            Some(&DIRENT) | Some(&NORM) | Some(&XATTR) => k.len() > 9,
            _ => false,
        };
        if valid {
            Ok(())
        } else {
            Err(Error::corrupt("malformed metadata key"))
        }
    }

    /// The inode portion of a structurally valid key.
    pub fn checked_ino(k: &[u8]) -> Result<Ino> {
        validate(k)?;
        Ok(Ino::from_be_bytes(
            k[1..9]
                .try_into()
                .map_err(|_| Error::corrupt("malformed metadata key"))?,
        ))
    }

    /// The inode a key belongs to (the directory, for `D` and `N` keys).
    pub fn ino(k: &[u8]) -> Ino {
        Ino::from_be_bytes(k[1..9].try_into().unwrap())
    }

    /// The name or index part after the tag and inode.
    pub fn rest(k: &[u8]) -> &[u8] {
        &k[9..]
    }

    pub fn block_index(k: &[u8]) -> u64 {
        u64::from_be_bytes(k[9..17].try_into().unwrap())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Kind {
    File,
    Dir,
    Symlink,
    Fifo,
    Socket,
}

/// §13.5. `Platform` is reserved (§13.16); nothing writes it yet.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Layer {
    Shared,
    Local,
    Ephemeral,
    Platform(String),
}

impl Layer {
    /// In snapshots.
    pub fn is_shared(&self) -> bool {
        matches!(self, Layer::Shared)
    }

    /// Survives a daemon restart.
    pub fn is_persisted(&self) -> bool {
        !matches!(self, Layer::Ephemeral)
    }
}

/// `pack_hint` of §13.3: where the block was written. Readers fall back to
/// the location index if a repack moved it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct PackHint {
    pub pack: PackId,
    pub offset: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct BlockRef {
    pub id: BlockId,
    pub key: BlockKey,
    /// Plaintext length (the last block of a file may be short).
    pub len: u32,
    pub hint: Option<PackHint>,
}

impl BlockRef {
    pub fn ciphertext_len(&self) -> u32 {
        self.len + TAG_LEN as u32
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Data {
    /// File contents up to [`INLINE_MAX`], or a symlink's target.
    Inline(Vec<u8>),
    /// Up to [`BLOCK_LIST_MAX`] blocks; `None` is a hole.
    Blocks(Vec<Option<BlockRef>>),
    /// Blocks are `B/<ino>/<index>` entries; missing ones are holes.
    External,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Inode {
    pub kind: Kind,
    /// Only the `0o777` bits (§13.4).
    pub mode: u16,
    pub nlink: u32,
    pub size: u64,
    /// Nanoseconds since the Unix epoch.
    pub mtime: i64,
    pub ctime: i64,
    pub btime: i64,
    pub generation: u64,
    pub layer: Layer,
    /// Directories only: their parent and their name in it, for `..` and
    /// for evaluating exclusions by path (§13.5).
    pub parent: Ino,
    pub name: Vec<u8>,
    pub data: Data,
}

impl Inode {
    pub fn is_dir(&self) -> bool {
        self.kind == Kind::Dir
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Dirent {
    pub ino: Ino,
    pub kind: Kind,
}

/// A decoded tree value; which one is fixed by the key's tag.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Entry {
    Inode(Box<Inode>),
    Dirent(Dirent),
    Norm(Vec<u8>),
    Xattr(Vec<u8>),
    Block(BlockRef),
}

fn enc<T: Serialize>(v: &T) -> Vec<u8> {
    let mut out = vec![RECORD_VERSION];
    out.extend(postcard::to_stdvec(v).expect("records always serialize"));
    out
}

fn dec<'a, T: Deserialize<'a>>(b: &'a [u8]) -> Result<T> {
    match b.split_first() {
        Some((&v, rest)) if v >= RECORD_VERSION => Ok(postcard::take_from_bytes(rest)?.0),
        _ => Err(Error::corrupt("record version")),
    }
}

impl Entry {
    pub fn encode(&self) -> Vec<u8> {
        match self {
            Entry::Inode(i) => enc(i.as_ref()),
            Entry::Dirent(d) => enc(d),
            Entry::Norm(n) | Entry::Xattr(n) => n.clone(),
            Entry::Block(b) => enc(b),
        }
    }

    pub fn decode(k: &[u8], v: &[u8]) -> Result<Self> {
        key::validate(k)?;
        Ok(match k.first() {
            Some(&key::INODE) => Entry::Inode(Box::new(dec(v)?)),
            Some(&key::DIRENT) => Entry::Dirent(dec(v)?),
            Some(&key::NORM) => Entry::Norm(v.to_vec()),
            Some(&key::XATTR) => Entry::Xattr(v.to_vec()),
            Some(&key::BLOCK) => Entry::Block(dec(v)?),
            _ => return Err(Error::corrupt("unknown key tag")),
        })
    }
}

/// Nanoseconds since the Unix epoch, now.
pub fn now_ns() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos() as i64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn records_round_trip_and_tolerate_appended_fields() {
        let i = Entry::Inode(Box::new(Inode {
            kind: Kind::File,
            mode: 0o644,
            nlink: 1,
            size: 5,
            mtime: 1,
            ctime: 2,
            btime: 3,
            generation: 4,
            layer: Layer::Shared,
            parent: 0,
            name: vec![],
            data: Data::Inline(b"hello".to_vec()),
        }));
        let k = key::inode(7);
        let mut b = i.encode();
        assert_eq!(Entry::decode(&k, &b).unwrap(), i);
        b.extend_from_slice(&[1, 2, 3]);
        assert_eq!(Entry::decode(&k, &b).unwrap(), i);
    }

    #[test]
    fn keys_sort_by_inode_then_name() {
        assert!(key::dirent(1, b"zz") < key::dirent(2, b""));
        assert!(key::block(5, 1) < key::block(5, 256));
        assert_eq!(key::block_index(&key::block(5, 300)), 300);
        assert_eq!(key::ino(&key::xattr(9, b"a")), 9);
    }

    #[test]
    fn persisted_key_validation_covers_every_variant_and_short_form() {
        for valid in [
            key::inode(1),
            key::dirent(1, b"name"),
            key::norm(1, b"name"),
            key::xattr(1, b"name"),
            key::block(1, 0),
        ] {
            assert!(key::validate(&valid).is_ok(), "{valid:?}");
            assert_eq!(key::checked_ino(&valid).unwrap(), 1);
        }

        for malformed in [
            Vec::new(),
            vec![key::INODE],
            key::inode(1).into_iter().chain([0]).collect(),
            key::dirents(1),
            key::norm(1, b""),
            key::xattrs(1),
            key::blocks(1),
            key::block(1, 0)[..16].to_vec(),
            vec![b'?'; 9],
        ] {
            assert!(key::validate(&malformed).is_err(), "{malformed:?}");
            assert!(key::checked_ino(&malformed).is_err(), "{malformed:?}");
        }
    }
}
