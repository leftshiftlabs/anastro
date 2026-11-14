//! Per-inode data files: the dirty blocks of shared files and the contents of
//! local-layer files, at their file offsets, so writes go straight to local
//! disk (§13.6). Which blocks of a data file hold data is recorded in the
//! journal; anything else in it is ignored.

use std::collections::{HashMap, HashSet};
use std::fs::{self, File, OpenOptions};
use std::io::ErrorKind;
use std::os::unix::fs::FileExt;
use std::path::PathBuf;
use std::sync::Arc;

use parking_lot::Mutex;

use crate::error::Result;
use crate::model::Ino;

pub(crate) struct DataFiles {
    dir: PathBuf,
    /// Kept open so durability never depends on reopening the directory by path.
    directory: File,
    /// Entries created since the last successful directory fsync. This lock
    /// stays held during that fsync so delete/recreate cannot lose a new mark.
    pending_creations: Mutex<HashSet<Ino>>,
    open: Mutex<HashMap<Ino, Arc<File>>>,
    unsynced: Mutex<HashSet<Ino>>,
    /// Serializes dirty-set extraction with data flushes. The dirty-set lock
    /// is never held while opening or syncing a file, so writers can record
    /// new dirtiness without waiting for disk I/O.
    syncing: Mutex<()>,
}

impl DataFiles {
    pub fn new(dir: PathBuf) -> Result<Self> {
        fs::create_dir_all(&dir)?;
        let directory = File::open(&dir)?;
        Ok(Self {
            dir,
            directory,
            pending_creations: Mutex::new(HashSet::new()),
            open: Mutex::new(HashMap::new()),
            unsynced: Mutex::new(HashSet::new()),
            syncing: Mutex::new(()),
        })
    }

    fn path(&self, ino: Ino) -> PathBuf {
        self.dir.join(ino.to_string())
    }

    fn file(&self, ino: Ino, create: bool) -> Result<Option<Arc<File>>> {
        let mut open = self.open.lock();
        if let Some(f) = open.get(&ino) {
            return Ok(Some(f.clone()));
        }
        let path = self.path(ino);
        let (r, created) = if create {
            match OpenOptions::new()
                .read(true)
                .write(true)
                .create_new(true)
                .open(&path)
            {
                Ok(file) => (Ok(file), true),
                Err(error) if error.kind() == ErrorKind::AlreadyExists => {
                    (OpenOptions::new().read(true).write(true).open(&path), false)
                }
                Err(error) => (Err(error), false),
            }
        } else {
            (OpenOptions::new().read(true).write(true).open(&path), false)
        };
        match r {
            Ok(f) => {
                if open.len() >= 1024 {
                    let unsynced = self.unsynced.lock();
                    open.retain(|i, _| unsynced.contains(i));
                }
                let f = Arc::new(f);
                open.insert(ino, f.clone());
                if created {
                    self.pending_creations.lock().insert(ino);
                }
                Ok(Some(f))
            }
            Err(e) if e.kind() == ErrorKind::NotFound && !create => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    /// Fills `buf` from `off`; bytes past the end of the file read as zero.
    pub fn read(&self, ino: Ino, off: u64, buf: &mut [u8]) -> Result<()> {
        buf.fill(0);
        let Some(f) = self.file(ino, false)? else {
            return Ok(());
        };
        let mut done = 0;
        while done < buf.len() {
            let n = f.read_at(&mut buf[done..], off + done as u64)?;
            if n == 0 {
                break;
            }
            done += n;
        }
        Ok(())
    }

    pub fn write(&self, ino: Ino, off: u64, data: &[u8]) -> Result<()> {
        let f = self.file(ino, true)?.unwrap();
        f.write_all_at(data, off)?;
        self.unsynced.lock().insert(ino);
        Ok(())
    }

    pub fn len(&self, ino: Ino) -> Result<u64> {
        Ok(match self.file(ino, false)? {
            Some(f) => f.metadata()?.len(),
            None => 0,
        })
    }

    /// Shortens the file to `len` if it's longer, so bytes past a truncation
    /// read as zero.
    pub fn shrink(&self, ino: Ino, len: u64) -> Result<()> {
        if let Some(f) = self.file(ino, false)?
            && f.metadata()?.len() > len
        {
            f.set_len(len)?;
            self.unsynced.lock().insert(ino);
        }
        Ok(())
    }

    /// Zeroes `[off, off + len)`, within the file's current length.
    pub fn zero(&self, ino: Ino, off: u64, len: u64) -> Result<()> {
        let cur = self.len(ino)?;
        if off >= cur {
            return Ok(());
        }
        let n = len.min(cur - off) as usize;
        self.write(ino, off, &vec![0; n])
    }

    pub fn remove(&self, ino: Ino) {
        let mut open = self.open.lock();
        open.remove(&ino);
        self.unsynced.lock().remove(&ino);
        match fs::remove_file(self.path(ino)) {
            Ok(()) => {
                self.pending_creations.lock().remove(&ino);
            }
            Err(error) if error.kind() == ErrorKind::NotFound => {
                self.pending_creations.lock().remove(&ino);
            }
            Err(_) => {}
        }
    }

    pub fn sync(&self, ino: Ino) -> Result<()> {
        let _syncing = self.syncing.lock();
        if !self.unsynced.lock().remove(&ino) {
            return Ok(());
        }

        let result = (|| {
            if let Some(f) = self.file(ino, false)? {
                crate::store::sync_file_data(&f)?;
            }
            self.sync_pending_creations()
        })();
        if result.is_err() {
            // A writer may have inserted this inode again while the flush was
            // in progress. HashSet::insert preserves that newer dirty mark.
            self.unsynced.lock().insert(ino);
        }
        result
    }

    pub fn sync_all(&self) -> Result<()> {
        let _syncing = self.syncing.lock();
        let inos: Vec<Ino> = self.unsynced.lock().drain().collect();
        let mut inos = inos.into_iter();
        while let Some(ino) = inos.next() {
            let result = (|| {
                if let Some(f) = self.file(ino, false)? {
                    crate::store::sync_file_data(&f)?;
                }
                Ok(())
            })();
            if let Err(error) = result {
                // Keep concurrent insertions and restore the failed inode plus
                // every inode that this batch has not attempted yet.
                let mut unsynced = self.unsynced.lock();
                unsynced.insert(ino);
                unsynced.extend(inos);
                return Err(error);
            }
        }
        self.sync_pending_creations()
    }

    fn sync_pending_creations(&self) -> Result<()> {
        let mut pending = self.pending_creations.lock();
        if pending.is_empty() {
            return Ok(());
        }
        crate::store::sync_directory(&self.directory)?;
        pending.clear();
        Ok(())
    }

    /// Inodes with a data file, for cleanup after a restart.
    pub fn list(&self) -> Result<Vec<Ino>> {
        let mut out = Vec::new();
        for e in fs::read_dir(&self.dir)? {
            if let Ok(i) = e?.file_name().to_string_lossy().parse() {
                out.push(i);
            }
        }
        Ok(out)
    }
}
