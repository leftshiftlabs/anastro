//! Per-inode data files: the dirty blocks of shared files and the contents of
//! local-layer files, at their file offsets, so writes go straight to local
//! disk (§13.6). Which blocks of a data file hold data is recorded in the
//! journal; anything else in it is ignored.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::fs::{self, File, OpenOptions};
use std::io::{self, ErrorKind, Write};
use std::os::unix::fs::FileExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use parking_lot::Mutex;

use crate::error::Result;
use crate::model::{BLOCK_SIZE, Ino};

const MUTATION_FENCE: &str = ".mutation-failed";

pub(crate) struct DataFiles {
    dir: PathBuf,
    /// Kept open so durability never depends on reopening the directory by path.
    directory: File,
    /// Entries created since the last successful directory fsync. This lock
    /// stays held during that fsync so delete/recreate cannot lose a new mark.
    pending_creations: Mutex<HashSet<Ino>>,
    open: Mutex<HashMap<Ino, Arc<File>>>,
    unsynced: Mutex<HashSet<Ino>>,
    /// Mutation counters exist only while a deferred removal watches an inode.
    /// They make a queued unlink stale if the same host file is written again.
    removal_watches: Mutex<HashMap<Ino, Arc<AtomicU64>>>,
    /// Serializes dirty-set extraction with data flushes. The dirty-set lock
    /// is never held while opening or syncing a file, so writers can record
    /// new dirtiness without waiting for disk I/O.
    syncing: Mutex<()>,
    /// What changed since [`Self::track`], while a live move copies the
    /// files (`crate::transfer`).
    changes: Mutex<Option<HashMap<Ino, Changed>>>,
}

/// How a data file changed while tracked: blocks written, and the shortest
/// it was cut to (0 for a removal).
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) struct Changed {
    pub cut: Option<u64>,
    pub blocks: BTreeSet<u64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct HostFileIdentity {
    device: u64,
    inode: u64,
}

/// The particular contents of one inode data file that may be removed after
/// its metadata deletion becomes durable.
#[derive(Clone)]
pub(crate) struct DataFileRemoval {
    ino: Ino,
    host: HostFileIdentity,
    watch: Arc<AtomicU64>,
    mutation: u64,
}

impl DataFileRemoval {
    pub(crate) fn same_target(&self, other: &Self) -> bool {
        self.ino == other.ino
            && self.host == other.host
            && self.mutation == other.mutation
            && Arc::ptr_eq(&self.watch, &other.watch)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RemovalOutcome {
    Removed,
    Stale,
}

impl DataFiles {
    pub fn new(state_dir: &Path, dir: PathBuf) -> Result<Self> {
        crate::store::create_dir_all_durable(state_dir, &dir)?;
        match fs::metadata(dir.join(MUTATION_FENCE)) {
            Ok(_) => {
                return Err(crate::error::Error::Other(format!(
                    "the data directory {} has an unreconciled mutation fence",
                    dir.display()
                )));
            }
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
        let directory = File::open(&dir)?;
        Ok(Self {
            dir,
            directory,
            pending_creations: Mutex::new(HashSet::new()),
            open: Mutex::new(HashMap::new()),
            unsynced: Mutex::new(HashSet::new()),
            removal_watches: Mutex::new(HashMap::new()),
            syncing: Mutex::new(()),
            changes: Mutex::new(None),
        })
    }

    pub(crate) fn dir(&self) -> &Path {
        &self.dir
    }

    /// Starts recording changes afresh.
    pub(crate) fn track(&self) {
        *self.changes.lock() = Some(HashMap::new());
    }

    /// The changes since [`Self::track`], which stops recording them.
    pub(crate) fn take_changes(&self) -> Option<HashMap<Ino, Changed>> {
        self.changes.lock().take()
    }

    fn changed(&self, ino: Ino, f: impl FnOnce(&mut Changed)) {
        if let Some(c) = self.changes.lock().as_mut() {
            f(c.entry(ino).or_default());
        }
    }

    fn changed_range(&self, ino: Ino, off: u64, len: u64) {
        if len > 0 {
            self.changed(ino, |c| {
                c.blocks
                    .extend(off / BLOCK_SIZE..=(off + len - 1) / BLOCK_SIZE)
            });
        }
    }

    fn changed_cut(&self, ino: Ino, len: u64) {
        self.changed(ino, |c| c.cut = Some(c.cut.map_or(len, |l| l.min(len))));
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
        if data.is_empty() {
            return Ok(());
        }
        let f = self.file(ino, true)?.unwrap();
        self.changed_range(ino, off, data.len() as u64);
        self.mutate(ino, || write_all_at(&f, data, off))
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
            self.changed_cut(ino, len);
            self.mutate(ino, || set_len(&f, len))?;
        }
        Ok(())
    }

    /// Restores bytes changed by a failed in-place write and proves the
    /// restoration durable before the caller allows the old journal state to
    /// remain usable. The inode stays in `unsynced`: a later global barrier
    /// may safely repeat this file sync, and retaining the mark avoids racing
    /// a concurrent mutation that records new dirtiness.
    pub fn restore_and_sync(&self, ino: Ino, ranges: &[(u64, Vec<u8>)]) -> Result<()> {
        if ranges.is_empty() {
            return Ok(());
        }
        let _syncing = self.syncing.lock();
        let f = self.file(ino, true)?.unwrap();
        self.unsynced.lock().insert(ino);
        for (off, bytes) in ranges {
            self.changed_range(ino, *off, bytes.len() as u64);
            restore_all_at(&f, bytes, *off)?;
        }
        self.unsynced.lock().insert(ino);
        crate::store::sync_file_data(&f)?;
        self.sync_pending_creations()?;
        Ok(())
    }

    /// Permanently rejects this data directory after an in-place mutation
    /// could not be reconciled. The marker is durable before this returns, so
    /// restart cannot reinterpret uncertain bytes through an older journal.
    pub fn fence(&self) -> Result<()> {
        let path = self.dir.join(MUTATION_FENCE);
        let mut marker = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .open(path)?;
        marker.write_all(b"unreconciled data mutation\n")?;
        crate::store::sync_file(&marker)?;
        crate::store::sync_directory(&self.directory)?;
        Ok(())
    }

    /// Records possible data-file mutation before the syscall and again after
    /// it returns. The first mark covers a syscall that mutates storage before
    /// reporting an error. The second preserves dirtiness if a concurrent sync
    /// extracted the first mark while the syscall was in progress.
    fn mutate(&self, ino: Ino, mutation: impl FnOnce() -> io::Result<()>) -> Result<()> {
        self.unsynced.lock().insert(ino);
        self.mark_removal_watch_mutated(ino);
        let result = mutation();
        self.unsynced.lock().insert(ino);
        self.mark_removal_watch_mutated(ino);
        result?;
        Ok(())
    }

    fn mark_removal_watch_mutated(&self, ino: Ino) {
        if let Some(watch) = self.removal_watches.lock().get(&ino).cloned() {
            watch.fetch_add(1, Ordering::SeqCst);
        }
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

    /// Captures both the host file identity and a mutation watch. A retry may
    /// remove only this exact file incarnation with these exact contents.
    pub(crate) fn prepare_removal(&self, ino: Ino) -> Result<Option<DataFileRemoval>> {
        let Some(file) = self.file(ino, false)? else {
            return Ok(None);
        };
        let metadata = file.metadata()?;
        let host = HostFileIdentity {
            device: metadata.dev(),
            inode: metadata.ino(),
        };
        let watch = self
            .removal_watches
            .lock()
            .entry(ino)
            .or_insert_with(|| Arc::new(AtomicU64::new(0)))
            .clone();
        let mutation = watch.load(Ordering::SeqCst);
        Ok(Some(DataFileRemoval {
            ino,
            host,
            watch,
            mutation,
        }))
    }

    /// Removes a prepared file and durably records the directory change.
    /// Mutation or path reuse makes the request stale instead of risking new
    /// data. I/O failures leave the watch installed so the caller can retry.
    pub(crate) fn remove_prepared(&self, removal: &DataFileRemoval) -> Result<RemovalOutcome> {
        let _syncing = self.syncing.lock();
        if removal.watch.load(Ordering::SeqCst) != removal.mutation {
            self.release_removal_watch(removal);
            return Ok(RemovalOutcome::Stale);
        }

        let path = self.path(removal.ino);
        match fs::metadata(&path) {
            Ok(metadata)
                if HostFileIdentity {
                    device: metadata.dev(),
                    inode: metadata.ino(),
                } != removal.host =>
            {
                self.release_removal_watch(removal);
                return Ok(RemovalOutcome::Stale);
            }
            Ok(_) => {
                self.changed_cut(removal.ino, 0);
                remove_file(&path)?;
                self.open.lock().remove(&removal.ino);
                self.unsynced.lock().remove(&removal.ino);
            }
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }

        // Keep the request retryable until the unlink itself is durable.
        crate::store::sync_directory(&self.directory)?;
        self.pending_creations.lock().remove(&removal.ino);
        self.release_removal_watch(removal);
        Ok(RemovalOutcome::Removed)
    }

    fn release_removal_watch(&self, removal: &DataFileRemoval) {
        let mut watches = self.removal_watches.lock();
        if watches.get(&removal.ino).is_some_and(|watch| {
            Arc::ptr_eq(watch, &removal.watch) && Arc::strong_count(watch) == 2
        }) {
            watches.remove(&removal.ino);
        }
    }

    pub(crate) fn cancel_removal(&self, removal: &DataFileRemoval) {
        self.release_removal_watch(removal);
    }

    /// Removes restart garbage. Mounting fails rather than reusing an inode
    /// whose stale host data could not be removed durably.
    pub(crate) fn remove(&self, ino: Ino) -> Result<()> {
        if let Some(removal) = self.prepare_removal(ino)? {
            match self.remove_prepared(&removal)? {
                RemovalOutcome::Removed => {}
                RemovalOutcome::Stale => {
                    return Err(io::Error::other("data file changed during restart cleanup").into());
                }
            }
        }
        Ok(())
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

#[cfg(not(test))]
fn remove_file(path: &Path) -> io::Result<()> {
    fs::remove_file(path)
}

#[cfg(test)]
thread_local! {
    static REMOVE_FAULT: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[cfg(test)]
pub(crate) struct RemoveFault;

#[cfg(test)]
impl RemoveFault {
    pub(crate) fn once() -> Self {
        REMOVE_FAULT.with(|active| {
            assert!(
                !active.replace(true),
                "a data-removal fault is already active on this thread"
            );
        });
        Self
    }
}

#[cfg(test)]
impl Drop for RemoveFault {
    fn drop(&mut self) {
        REMOVE_FAULT.with(|active| active.set(false));
    }
}

#[cfg(test)]
fn remove_file(path: &Path) -> io::Result<()> {
    if REMOVE_FAULT.with(std::cell::Cell::take) {
        return Err(io::Error::from_raw_os_error(libc::EBUSY));
    }
    fs::remove_file(path)
}

#[cfg(not(test))]
fn write_all_at(file: &File, data: &[u8], off: u64) -> io::Result<()> {
    file.write_all_at(data, off)
}

#[cfg(not(test))]
fn restore_all_at(file: &File, data: &[u8], off: u64) -> io::Result<()> {
    file.write_all_at(data, off)
}

#[cfg(test)]
thread_local! {
    static RESTORE_WRITE_FAULT: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[cfg(test)]
pub(crate) struct RestoreWriteFault;

#[cfg(test)]
impl RestoreWriteFault {
    pub(crate) fn next() -> Self {
        RESTORE_WRITE_FAULT.with(|active| {
            assert!(
                !active.replace(true),
                "a restore-write fault is already active on this thread"
            );
        });
        Self
    }
}

#[cfg(test)]
impl Drop for RestoreWriteFault {
    fn drop(&mut self) {
        RESTORE_WRITE_FAULT.with(|active| active.set(false));
    }
}

#[cfg(test)]
fn restore_all_at(file: &File, data: &[u8], off: u64) -> io::Result<()> {
    if RESTORE_WRITE_FAULT.with(std::cell::Cell::take) {
        return Err(io::Error::from_raw_os_error(libc::EIO));
    }
    file.write_all_at(data, off)
}

#[cfg(test)]
thread_local! {
    static PARTIAL_WRITE_FAULT: std::cell::Cell<Option<usize>> = const { std::cell::Cell::new(None) };
}

#[cfg(test)]
pub(crate) struct PartialWriteFault;

#[cfg(test)]
impl PartialWriteFault {
    pub(crate) fn after(prefix: usize) -> Self {
        PARTIAL_WRITE_FAULT.with(|active| {
            assert!(
                active.replace(Some(prefix)).is_none(),
                "a partial-write fault is already active on this thread"
            );
        });
        Self
    }
}

#[cfg(test)]
impl Drop for PartialWriteFault {
    fn drop(&mut self) {
        PARTIAL_WRITE_FAULT.with(|active| active.set(None));
    }
}

#[cfg(test)]
fn write_all_at(file: &File, data: &[u8], off: u64) -> io::Result<()> {
    let prefix = PARTIAL_WRITE_FAULT.with(std::cell::Cell::take);
    if let Some(prefix) = prefix {
        assert!(prefix < data.len(), "the injected write must be partial");
        file.write_all_at(&data[..prefix], off)?;
        return Err(io::Error::from_raw_os_error(libc::ENOSPC));
    }
    file.write_all_at(data, off)
}

#[cfg(not(test))]
fn set_len(file: &File, len: u64) -> io::Result<()> {
    file.set_len(len)
}

#[cfg(test)]
thread_local! {
    static SET_LEN_FAULT: std::cell::Cell<Option<SetLenFaultPhase>> = const { std::cell::Cell::new(None) };
}

#[cfg(test)]
#[derive(Clone, Copy)]
enum SetLenFaultPhase {
    Before,
    After,
}

#[cfg(test)]
pub(crate) struct SetLenFault;

#[cfg(test)]
impl SetLenFault {
    pub(crate) fn before_mutation() -> Self {
        Self::at(SetLenFaultPhase::Before)
    }

    pub(crate) fn after_mutation() -> Self {
        Self::at(SetLenFaultPhase::After)
    }

    fn at(phase: SetLenFaultPhase) -> Self {
        SET_LEN_FAULT.with(|active| {
            assert!(
                active.replace(Some(phase)).is_none(),
                "a set-len fault is already active on this thread"
            );
        });
        Self
    }
}

#[cfg(test)]
impl Drop for SetLenFault {
    fn drop(&mut self) {
        SET_LEN_FAULT.with(|active| active.set(None));
    }
}

#[cfg(test)]
fn set_len(file: &File, len: u64) -> io::Result<()> {
    let fault = SET_LEN_FAULT.with(std::cell::Cell::take);
    if matches!(fault, Some(SetLenFaultPhase::Before)) {
        return Err(io::Error::from_raw_os_error(libc::EIO));
    }
    file.set_len(len)?;
    if matches!(fault, Some(SetLenFaultPhase::After)) {
        return Err(io::Error::from_raw_os_error(libc::EIO));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Barrier};

    use super::*;
    use crate::error::Error;
    use crate::store::{DurabilityFault, DurabilityOp};

    fn data_files() -> (tempfile::TempDir, DataFiles) {
        let temp = tempfile::tempdir().unwrap();
        let data = DataFiles::new(temp.path(), temp.path().join("data")).unwrap();
        (temp, data)
    }

    #[test]
    fn partial_write_failure_stays_dirty_through_sync_retries() {
        use DurabilityOp::{DirectorySync, FileSync};

        let (_temp, data) = data_files();
        let ino = 7;
        let fault = PartialWriteFault::after(3);
        assert!(matches!(data.write(ino, 0, b"abcdef"), Err(Error::Io(_))));
        drop(fault);
        assert_eq!(fs::read(data.path(ino)).unwrap(), b"abc");

        for _ in 0..2 {
            let boundary = DurabilityFault::after(0);
            assert!(matches!(data.sync_all(), Err(Error::Io(_))));
            assert_eq!(boundary.operations(), vec![FileSync]);
            drop(boundary);
        }

        let success = DurabilityFault::after(usize::MAX);
        data.sync_all().unwrap();
        assert_eq!(success.operations(), vec![FileSync, DirectorySync]);
        drop(success);

        let clean = DurabilityFault::after(0);
        data.sync_all().unwrap();
        assert!(clean.operations().is_empty());
    }

    #[test]
    fn set_len_failure_after_truncation_stays_dirty() {
        let (_temp, data) = data_files();
        let ino = 8;
        data.write(ino, 0, b"abcdef").unwrap();
        data.sync_all().unwrap();

        let fault = SetLenFault::after_mutation();
        assert!(matches!(data.shrink(ino, 3), Err(Error::Io(_))));
        drop(fault);
        assert_eq!(fs::read(data.path(ino)).unwrap(), b"abc");

        let boundary = DurabilityFault::after(0);
        assert!(matches!(data.sync_all(), Err(Error::Io(_))));
        assert_eq!(boundary.operations(), vec![DurabilityOp::FileSync]);
    }

    #[test]
    fn zero_length_mutations_create_nothing_and_leave_clean_files_clean() {
        let (_temp, data) = data_files();
        data.write(9, 0, b"").unwrap();
        assert!(!data.path(9).exists());
        assert!(data.pending_creations.lock().is_empty());
        assert!(data.unsynced.lock().is_empty());

        data.write(10, 0, b"abc").unwrap();
        data.sync_all().unwrap();
        data.write(10, 1, b"").unwrap();
        data.zero(10, 1, 0).unwrap();

        let boundary = DurabilityFault::after(0);
        data.sync_all().unwrap();
        assert!(boundary.operations().is_empty());
    }

    #[test]
    fn concurrent_sync_cannot_consume_a_write_mark() {
        let (_temp, data) = data_files();
        let data = Arc::new(data);
        let ino = 11;
        data.write(ino, 0, b"old").unwrap();
        data.sync_all().unwrap();
        let file = data.file(ino, false).unwrap().unwrap();
        let entered = Arc::new(Barrier::new(2));
        let release = Arc::new(Barrier::new(2));

        std::thread::scope(|scope| {
            let writer_data = data.clone();
            let writer_entered = entered.clone();
            let writer_release = release.clone();
            scope.spawn(move || {
                writer_data
                    .mutate(ino, || {
                        writer_entered.wait();
                        writer_release.wait();
                        file.write_all_at(b"new", 0)
                    })
                    .unwrap();
            });

            entered.wait();
            data.sync_all().unwrap();
            release.wait();
        });
        assert_eq!(fs::read(data.path(ino)).unwrap(), b"new");

        let boundary = DurabilityFault::after(0);
        assert!(matches!(data.sync_all(), Err(Error::Io(_))));
        assert_eq!(boundary.operations(), vec![DurabilityOp::FileSync]);
    }
}
