//! The open tree's journal (§13.6): every change to a volume's metadata
//! overlay and dirty-block sets, appended in order, so a restarted `dwfsd`
//! comes back to the same tree. File data lives in per-inode data files; the
//! journal records which of their blocks hold data.
//!
//! Frames are `u32 LE length, u32 LE crc32, postcard record`; replay stops at
//! the first torn or corrupt frame. A `Sealed` record is a seal's commit
//! point: the overlay before it is in that snapshot. Writes are buffered
//! (NFS `UNSTABLE`); [`Journal::sync`] makes them durable (`fsync`,
//! `F_FULLFSYNC` on macOS).

use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::error::{Error, Result};
use crate::ids::SnapshotId;

const VERSION: u32 = 1;
const FLUSH_AT: usize = 1 << 20;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct JournalPut {
    pub local: bool,
    pub key: Vec<u8>,
    pub val: Option<Vec<u8>>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) enum Rec {
    Header {
        version: u32,
        org: Uuid,
        lineage: Uuid,
        branch: Uuid,
        base: Option<SnapshotId>,
        epoch: u64,
    },
    /// `local`: the local-layer map; otherwise the shared overlay, where
    /// `None` deletes from the base tree.
    Put {
        local: bool,
        key: Vec<u8>,
        val: Option<Vec<u8>>,
    },
    Dirty {
        ino: u64,
        idx: u64,
    },
    /// Blocks from `from` on no longer hold data (truncate, delete).
    Truncate {
        ino: u64,
        from: u64,
    },
    Sealed {
        snapshot: SnapshotId,
    },
    Epoch {
        epoch: u64,
    },
    /// A metadata change that replay must apply wholly or not at all. The
    /// enclosing journal frame has one checksum, so a torn tail cannot expose
    /// a partial multi-key operation such as `RENAME_EXCHANGE`.
    PutBatch {
        puts: Vec<JournalPut>,
    },
}

pub(crate) struct Journal {
    path: PathBuf,
    file: File,
    buf: Vec<u8>,
    len: u64,
}

impl Journal {
    pub fn create(path: &Path, header: &Rec) -> Result<Self> {
        let tmp = path.with_extension("tmp");
        let mut j = Self {
            path: path.to_owned(),
            file: File::create(&tmp)?,
            buf: Vec::new(),
            len: 0,
        };
        j.append(header);
        j.sync()?;
        fs::rename(&tmp, path)?;
        crate::store::sync_dir(path.parent().unwrap());
        j.file = OpenOptions::new().append(true).open(path)?;
        Ok(j)
    }

    /// Reads every intact record and truncates a torn tail.
    pub fn open(path: &Path) -> Result<(Self, Vec<Rec>)> {
        let mut bytes = Vec::new();
        File::open(path)?.read_to_end(&mut bytes)?;
        let mut recs = Vec::new();
        let mut at = 0usize;
        while bytes.len() - at >= 8 {
            let len = u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap()) as usize;
            let crc = u32::from_le_bytes(bytes[at + 4..at + 8].try_into().unwrap());
            let Some(payload) = bytes.get(at + 8..at + 8 + len) else {
                break;
            };
            if crc32fast::hash(payload) != crc {
                break;
            }
            match postcard::from_bytes(payload) {
                Ok(r) => recs.push(r),
                Err(_) => break,
            }
            at += 8 + len;
        }
        if at < bytes.len() {
            tracing::warn!(path = %path.display(), dropped = bytes.len() - at, "journal had a torn tail");
            let f = OpenOptions::new().write(true).open(path)?;
            f.set_len(at as u64)?;
            f.sync_all()?;
        }
        match recs.first() {
            Some(Rec::Header { version, .. }) if *version == VERSION => {}
            _ => return Err(Error::corrupt("journal header")),
        }
        let file = OpenOptions::new().append(true).open(path)?;
        Ok((
            Self {
                path: path.to_owned(),
                file,
                buf: Vec::new(),
                len: at as u64,
            },
            recs,
        ))
    }

    pub fn header(
        org: Uuid,
        lineage: Uuid,
        branch: Uuid,
        base: Option<SnapshotId>,
        epoch: u64,
    ) -> Rec {
        Rec::Header {
            version: VERSION,
            org,
            lineage,
            branch,
            base,
            epoch,
        }
    }

    pub fn append(&mut self, r: &Rec) {
        let payload = postcard::to_stdvec(r).expect("journal records serialize");
        self.buf
            .extend_from_slice(&(payload.len() as u32).to_le_bytes());
        self.buf
            .extend_from_slice(&crc32fast::hash(&payload).to_le_bytes());
        self.buf.extend_from_slice(&payload);
        if self.buf.len() >= FLUSH_AT
            && let Err(e) = self.flush()
        {
            tracing::error!(%e, "journal write failed; will retry at the next sync");
        }
    }

    fn flush(&mut self) -> Result<()> {
        if !self.buf.is_empty() {
            self.file.write_all(&self.buf)?;
            self.len += self.buf.len() as u64;
            self.buf.clear();
        }
        Ok(())
    }

    pub fn sync(&mut self) -> Result<()> {
        self.flush()?;
        self.file.sync_data()?;
        Ok(())
    }

    pub fn len(&self) -> u64 {
        self.len + self.buf.len() as u64
    }

    /// Replaces the journal with `recs` (a header and a dump of live state).
    pub fn rewrite(&mut self, recs: &[Rec]) -> Result<()> {
        let mut j = Journal::create(&self.path, &recs[0])?;
        for r in &recs[1..] {
            j.append(r);
        }
        j.sync()?;
        *self = j;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replay_stops_at_a_torn_tail() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("journal");
        let h = Journal::header(Uuid::nil(), Uuid::nil(), Uuid::nil(), None, 1);
        let mut j = Journal::create(&path, &h).unwrap();
        for i in 0..10 {
            j.append(&Rec::Dirty { ino: i, idx: i });
        }
        j.sync().unwrap();
        drop(j);
        let len = fs::metadata(&path).unwrap().len();
        let f = OpenOptions::new().write(true).open(&path).unwrap();
        f.set_len(len - 3).unwrap();
        let (mut j, recs) = Journal::open(&path).unwrap();
        assert_eq!(recs.len(), 10);
        assert_eq!(recs[9], Rec::Dirty { ino: 8, idx: 8 });
        j.append(&Rec::Epoch { epoch: 2 });
        j.sync().unwrap();
        drop(j);
        let (_, recs) = Journal::open(&path).unwrap();
        assert_eq!(recs.last(), Some(&Rec::Epoch { epoch: 2 }));
    }

    #[test]
    fn a_torn_put_batch_replays_none_of_its_changes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("journal");
        let header = Journal::header(Uuid::nil(), Uuid::nil(), Uuid::nil(), None, 1);
        let mut journal = Journal::create(&path, &header).unwrap();
        journal.append(&Rec::PutBatch {
            puts: vec![
                JournalPut {
                    local: false,
                    key: b"left".to_vec(),
                    val: Some(b"right".to_vec()),
                },
                JournalPut {
                    local: false,
                    key: b"right".to_vec(),
                    val: Some(b"left".to_vec()),
                },
            ],
        });
        journal.sync().unwrap();
        drop(journal);

        let len = fs::metadata(&path).unwrap().len();
        let file = OpenOptions::new().write(true).open(&path).unwrap();
        file.set_len(len - 3).unwrap();
        let (_, records) = Journal::open(&path).unwrap();
        assert_eq!(records, [header]);
    }
}
