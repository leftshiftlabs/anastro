//! A runner's local object state for one org (§13.6), under
//! `<state>/orgs/<org>/`:
//!
//! - `packs/<pack_id>`: packs this runner sealed (kept until uploaded; they
//!   are what upload duty transfers, §13.7) or fetched whole.
//! - `snap/<snapshot_id>`: snapshot objects sealed or fetched here.
//! - `cache/`: entry ciphertexts fetched from the store, LRU by size. Only
//!   ciphertext is cached, so the cache is encrypted at rest.
//!
//! [`Store::fetch`] finds an entry's ciphertext: a local pack, the cache, the
//! hinted remote pack, then the location index, trying the next source if a
//! copy fails verification.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::{self, File};
use std::io::{self, ErrorKind, Write};
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use bytes::Bytes;
use parking_lot::{Mutex, RwLock};
use uuid::Uuid;

use crate::error::{Error, Result};
use crate::ids::{EntryId, EntryKind, Location, PackId, SnapshotId};
use crate::pack::{FOOTER_LEN, FinishedPack, Footer, IndexEntry, parse_index};
use crate::remote::{LocationIndex, ObjectKey, ObjectSink, Remote};
use crate::snapshot::SnapshotObject;

/// Where an entry was found, for resolving "same pack" hints.
pub type Found = Option<PackId>;

pub struct Store {
    org: Uuid,
    dir: PathBuf,
    remote: Option<Remote>,
    locations: Option<Arc<dyn LocationIndex>>,
    local: RwLock<HashMap<EntryId, (PackId, u64, u32)>>,
    cache: Mutex<DiskCache>,
    files: Mutex<HashMap<PackId, Arc<File>>>,
}

impl Store {
    pub fn open(
        state_dir: &Path,
        org: Uuid,
        remote: Option<Remote>,
        locations: Option<Arc<dyn LocationIndex>>,
        cache_bytes: u64,
    ) -> Result<Arc<Self>> {
        let dir = state_dir.join("orgs").join(org.to_string());
        for d in ["packs", "snap", "cache"] {
            fs::create_dir_all(dir.join(d))?;
        }
        create_dir_all_durable(state_dir, &dir.join("tmp"))?;
        let mut local = HashMap::new();
        for e in fs::read_dir(dir.join("packs"))? {
            let e = e?;
            let Ok(id) = e.file_name().to_string_lossy().parse::<PackId>() else {
                continue;
            };
            match read_local_index(&e.path()) {
                Ok(index) => {
                    for i in index {
                        local.insert(i.entry(), (id, i.offset, i.len));
                    }
                }
                Err(err) => tracing::warn!(pack = %id, %err, "unreadable local pack"),
            }
        }
        Ok(Arc::new(Self {
            org,
            cache: Mutex::new(DiskCache::open(dir.join("cache"), cache_bytes)?),
            dir,
            remote,
            locations,
            local: RwLock::new(local),
            files: Mutex::new(HashMap::new()),
        }))
    }

    pub fn org(&self) -> Uuid {
        self.org
    }

    pub fn remote(&self) -> Option<&Remote> {
        self.remote.as_ref()
    }

    fn pack_path(&self, id: &PackId) -> PathBuf {
        self.dir.join("packs").join(id.to_string())
    }

    fn snap_path(&self, id: &SnapshotId) -> PathBuf {
        self.dir.join("snap").join(id.to_string())
    }

    pub fn has_local_pack(&self, id: &PackId) -> bool {
        self.pack_path(id).exists()
    }

    /// A block or node this runner holds in a local pack, for dedup at seal.
    pub fn local_location(&self, e: &EntryId) -> Option<(PackId, u64, u32)> {
        self.local.read().get(e).copied()
    }

    fn pack_file(&self, id: &PackId) -> Result<Option<Arc<File>>> {
        if let Some(f) = self.files.lock().get(id) {
            return Ok(Some(f.clone()));
        }
        match File::open(self.pack_path(id)) {
            Ok(f) => {
                let f = Arc::new(f);
                let mut files = self.files.lock();
                if files.len() >= 256 {
                    files.clear();
                }
                files.insert(*id, f.clone());
                Ok(Some(f))
            }
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    fn read_local(&self, pack: &PackId, offset: u64, len: u32) -> Result<Option<Vec<u8>>> {
        let Some(f) = self.pack_file(pack)? else {
            return Ok(None);
        };
        let mut buf = vec![0; len as usize];
        f.read_exact_at(&mut buf, offset)?;
        Ok(Some(buf))
    }

    /// Finds an entry and decodes it with `decode(ciphertext, pack)`. A copy
    /// that fails to decode (corrupt, or a stale hint pointing at other
    /// bytes) moves on to the next source.
    pub fn fetch<T>(
        &self,
        e: EntryId,
        hint: Option<(PackId, u64, u32)>,
        decode: impl Fn(&[u8], Found) -> Result<T>,
    ) -> Result<T> {
        let mut last = None;
        let attempt = |ct: &[u8], pack: Found, last: &mut Option<Error>| match decode(ct, pack) {
            Ok(v) => Some(v),
            Err(err) => {
                *last = Some(err);
                None
            }
        };
        if let Some((p, off, len)) = hint
            && let Some(ct) = self.read_local(&p, off, len)?
            && let Some(v) = attempt(&ct, Some(p), &mut last)
        {
            return Ok(v);
        }
        if let Some((p, off, len)) = self.local_location(&e)
            && let Some(ct) = self.read_local(&p, off, len)?
            && let Some(v) = attempt(&ct, Some(p), &mut last)
        {
            return Ok(v);
        }
        if let Some((ct, p)) = self.cache.lock().get(&e)
            && let Some(v) = attempt(&ct, p, &mut last)
        {
            return Ok(v);
        }
        let try_remote = |p: PackId, off: u64, len: u32, last: &mut Option<Error>| -> Option<T> {
            let r = self.remote.as_ref()?;
            match r.get_range_blocking(&ObjectKey::Pack(p), off..off + len as u64) {
                Ok(ct) => {
                    let v = attempt(&ct, Some(p), last)?;
                    self.cache.lock().put(&e, Some(p), &ct);
                    Some(v)
                }
                Err(err) => {
                    *last = Some(err);
                    None
                }
            }
        };
        if let Some((p, off, len)) = hint
            && let Some(v) = try_remote(p, off, len, &mut last)
        {
            return Ok(v);
        }
        if let Some(idx) = &self.locations
            && let Some(Some(l)) = idx.lookup(&[e])?.pop()
            && Some((l.pack_id, l.offset, l.len)) != hint
        {
            if let Some(ct) = self.read_local(&l.pack_id, l.offset, l.len)?
                && let Some(v) = attempt(&ct, Some(l.pack_id), &mut last)
            {
                return Ok(v);
            }
            if let Some(v) = try_remote(l.pack_id, l.offset, l.len, &mut last) {
                return Ok(v);
            }
        }
        Err(last.unwrap_or_else(|| Error::Missing(format!("{:?} {}", e.kind, hex::encode(e.id)))))
    }

    /// Fetches several blocks of one remote pack with one range read, when
    /// they sit close together (sequential read-ahead, §13.6).
    pub fn prefetch_range(&self, pack: PackId, entries: &[(EntryId, u64, u32)]) -> Result<()> {
        let Some(r) = &self.remote else {
            return Ok(());
        };
        let want: Vec<_> = {
            let cache = self.cache.lock();
            entries
                .iter()
                .filter(|(e, _, _)| !cache.contains(e) && self.local_location(e).is_none())
                .copied()
                .collect()
        };
        if want.len() < 2 || self.has_local_pack(&pack) {
            return Ok(());
        }
        let start = want.iter().map(|w| w.1).min().unwrap();
        let end = want.iter().map(|w| w.1 + w.2 as u64).max().unwrap();
        if end - start > 4 << 20 {
            return Ok(());
        }
        let bytes = r.get_range_blocking(&ObjectKey::Pack(pack), start..end)?;
        let mut cache = self.cache.lock();
        for (e, off, len) in want {
            let s = (off - start) as usize;
            cache.put(&e, Some(pack), &bytes[s..s + len as usize]);
        }
        Ok(())
    }

    /// Writes a pack durably (temp file, fsync, rename) and indexes it.
    pub fn write_pack(&self, p: &FinishedPack) -> Result<()> {
        let path = self.pack_path(&p.id);
        if !path.exists() {
            write_durably(&self.dir.join("tmp"), &path, &p.bytes)?;
        } else {
            // A prior write can have made the rename visible and then failed
            // its directory fsync. Do not turn that failure into success on
            // retry without proving the file and its name are durable.
            prove_durable_file(&path)?;
        }
        let mut local = self.local.write();
        for e in &p.index {
            local.insert(e.entry(), (p.id, e.offset, e.len));
        }
        Ok(())
    }

    pub fn read_pack(&self, id: &PackId) -> Result<Vec<u8>> {
        fs::read(self.pack_path(id)).map_err(|e| match e.kind() {
            ErrorKind::NotFound => Error::Missing(format!("local pack {id}")),
            _ => e.into(),
        })
    }

    pub fn pack_index(&self, id: &PackId) -> Result<Vec<IndexEntry>> {
        read_local_index(&self.pack_path(id))
    }

    pub fn write_snapshot(&self, id: &SnapshotId, bytes: &[u8]) -> Result<()> {
        write_durably(&self.dir.join("tmp"), &self.snap_path(id), bytes)
    }

    /// The snapshot object, from here or the store (and kept here).
    pub fn read_snapshot(&self, id: &SnapshotId) -> Result<SnapshotObject> {
        let path = self.snap_path(id);
        let bytes = match fs::read(&path) {
            Ok(b) => b,
            Err(e) if e.kind() == ErrorKind::NotFound => {
                let r = self
                    .remote
                    .as_ref()
                    .ok_or_else(|| Error::Missing(format!("snapshot {id}")))?;
                let b = r.get_blocking(&ObjectKey::Snapshot(*id))?.to_vec();
                write_durably(&self.dir.join("tmp"), &path, &b)?;
                b
            }
            Err(e) => return Err(e.into()),
        };
        let o = SnapshotObject::parse(&bytes)?;
        if o.id() != *id {
            return Err(Error::corrupt(format!(
                "object at snap/{id} is another snapshot"
            )));
        }
        Ok(o)
    }

    /// Uploads a sealed snapshot (§13.7 replication, steps 1 and 3): every
    /// pack its manifest lists that the store lacks, then the snapshot
    /// object. Idempotent and resumable: everything is content-addressed.
    /// Returns the locations to register (step 2) and what was sent; the
    /// head CAS and `MarkPortable` are the caller's.
    ///
    /// Snapshots upload in order (§13.7): a snapshot only lists the packs of
    /// entries it added, so one whose parent isn't in the store yet is
    /// refused.
    pub async fn upload(&self, id: &SnapshotId, sink: &dyn ObjectSink) -> Result<Uploaded> {
        let remote = self
            .remote
            .as_ref()
            .ok_or_else(|| Error::Other("no workspaces store configured".into()))?;
        let bytes = fs::read(self.snap_path(id))?;
        let o = SnapshotObject::parse(&bytes)?;
        if let Some(parent) = o.header.parent
            && !remote.exists(&ObjectKey::Snapshot(parent)).await?
        {
            return Err(Error::Other(format!(
                "upload parent {parent} before snapshot {id}"
            )));
        }
        let mut out = Uploaded::default();
        for p in &o.manifest.packs {
            let key = ObjectKey::Pack(*p);
            if !remote.exists(&key).await? {
                let b = self.read_pack(p)?;
                out.bytes += b.len() as u64;
                sink.put(&key, Bytes::from(b)).await?;
                out.packs.push(*p);
            }
            if self.has_local_pack(p) {
                out.locations
                    .extend(self.pack_index(p)?.iter().map(|e| e.location(*p)));
            }
        }
        let key = ObjectKey::Snapshot(*id);
        if !remote.exists(&key).await? {
            out.bytes += bytes.len() as u64;
            sink.put(&key, Bytes::from(bytes)).await?;
        }
        Ok(out)
    }
}

#[derive(Debug, Default)]
pub struct Uploaded {
    /// Packs sent (the others were already in the store).
    pub packs: Vec<PackId>,
    /// `RegisterLocations` input: every entry of the snapshot's local packs.
    pub locations: Vec<Location>,
    pub bytes: u64,
}

fn read_local_index(path: &Path) -> Result<Vec<IndexEntry>> {
    let f = File::open(path)?;
    let len = f.metadata()?.len();
    if len < FOOTER_LEN as u64 {
        return Err(Error::corrupt("pack too short"));
    }
    let mut tail = [0u8; FOOTER_LEN];
    f.read_exact_at(&mut tail, len - FOOTER_LEN as u64)?;
    let footer = Footer::parse(&tail)?;
    let mut idx = vec![0u8; footer.index_len() as usize];
    f.read_exact_at(&mut idx, footer.index_offset)?;
    parse_index(&idx, &footer)
}

pub(crate) fn write_durably(tmp_dir: &Path, path: &Path, bytes: &[u8]) -> Result<()> {
    let tmp = tmp_dir.join(format!("{}.tmp", Uuid::new_v4()));
    let staged = (|| {
        let mut file = File::create(&tmp)?;
        file.write_all(bytes)?;
        sync_file(&file)
    })();
    if let Err(error) = staged {
        return Err(discard_temporary(&tmp, error));
    }
    if let Err(error) = durable_rename(&tmp, path) {
        return Err(discard_temporary(&tmp, error));
    }

    let destination_dir = path.parent().unwrap();
    sync_dir(destination_dir)?;
    if tmp_dir != destination_dir {
        // The destination is already durable. Syncing the source directory
        // makes the removal of the temporary name durable too.
        sync_dir(tmp_dir)?;
    }
    Ok(())
}

pub(crate) fn discard_temporary(path: &Path, original: Error) -> Error {
    match fs::remove_file(path) {
        Ok(()) => original,
        Err(error) if error.kind() == ErrorKind::NotFound => original,
        Err(error) => Error::Other(format!(
            "{original}; removing temporary file {} also failed: {error}",
            path.display()
        )),
    }
}

pub(crate) fn sync_file(file: &File) -> Result<()> {
    durability_boundary(DurabilityOp::FileSync)?;
    file.sync_all()?;
    Ok(())
}

pub(crate) fn sync_file_data(file: &File) -> io::Result<()> {
    durability_boundary(DurabilityOp::FileSync)?;
    file.sync_data()
}

fn prove_durable_file(path: &Path) -> Result<()> {
    sync_file(&File::open(path)?)?;
    sync_dir(path.parent().unwrap())
}

pub(crate) fn durable_rename(from: &Path, to: &Path) -> Result<()> {
    durability_boundary(DurabilityOp::Rename)?;
    fs::rename(from, to)?;
    Ok(())
}

/// Proves directory-entry changes have reached stable storage.
///
/// Supported DWFS deployments require directory fsync. A filesystem that
/// rejects it is unsafe for durable replacement, so return that error instead
/// of treating the replacement as committed.
pub(crate) fn sync_dir(dir: &Path) -> Result<()> {
    sync_directory(&File::open(dir)?)
}

pub(crate) fn sync_directory(dir: &File) -> Result<()> {
    durability_boundary(DurabilityOp::DirectorySync)?;
    dir.sync_all()?;
    Ok(())
}

/// Creates `path` and proves every directory entry from it through `root`.
///
/// The parent of each newly created directory is synced from the leaf upward.
/// The proof deliberately includes entries that already exist: after a failed
/// attempt, an existing name may still be absent after a crash.
pub(crate) fn create_dir_all_durable(root: &Path, path: &Path) -> Result<()> {
    path.strip_prefix(root).map_err(|_| {
        Error::Other(format!(
            "directory {} is outside durability root {}",
            path.display(),
            root.display()
        ))
    })?;
    let root_parent = directory_parent(root).ok_or_else(|| {
        Error::Other(format!(
            "durability root {} has no parent directory",
            root.display()
        ))
    })?;

    fs::create_dir_all(path)?;
    let mut parent = directory_parent(path)
        .ok_or_else(|| Error::Other(format!("directory {} has no parent", path.display())))?;
    loop {
        sync_dir(parent)?;
        if parent == root_parent {
            return Ok(());
        }
        parent = directory_parent(parent).ok_or_else(|| {
            Error::Other(format!(
                "directory {} does not descend from durability root {}",
                path.display(),
                root.display()
            ))
        })?;
    }
}

fn directory_parent(path: &Path) -> Option<&Path> {
    match path.parent() {
        Some(parent) if parent.as_os_str().is_empty() => Some(Path::new(".")),
        parent => parent,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DurabilityOp {
    FileSync,
    Rename,
    DirectorySync,
}

#[cfg(not(test))]
fn durability_boundary(operation: DurabilityOp) -> io::Result<()> {
    tracing::trace!(?operation, "durability boundary");
    Ok(())
}

#[cfg(test)]
thread_local! {
    static DURABILITY_FAULT: std::cell::RefCell<Option<std::rc::Rc<DurabilityFaultState>>> =
        const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
#[derive(Default)]
struct DurabilityFaultState {
    remaining: std::cell::Cell<usize>,
    failed: std::cell::Cell<bool>,
    operation: Option<DurabilityOp>,
    operations: std::cell::RefCell<Vec<DurabilityOp>>,
}

#[cfg(test)]
pub(crate) struct DurabilityFault {
    state: std::rc::Rc<DurabilityFaultState>,
}

#[cfg(test)]
impl DurabilityFault {
    pub(crate) fn after(boundaries: usize) -> Self {
        let state = std::rc::Rc::new(DurabilityFaultState {
            remaining: std::cell::Cell::new(boundaries),
            ..DurabilityFaultState::default()
        });
        Self::install(state)
    }

    pub(crate) fn on(operation: DurabilityOp) -> Self {
        let state = std::rc::Rc::new(DurabilityFaultState {
            operation: Some(operation),
            ..DurabilityFaultState::default()
        });
        Self::install(state)
    }

    fn install(state: std::rc::Rc<DurabilityFaultState>) -> Self {
        DURABILITY_FAULT.with(|active| {
            assert!(
                active.borrow_mut().replace(state.clone()).is_none(),
                "a durability fault is already active on this thread"
            );
        });
        Self { state }
    }

    pub(crate) fn operations(&self) -> Vec<DurabilityOp> {
        self.state.operations.borrow().clone()
    }
}

#[cfg(test)]
impl Drop for DurabilityFault {
    fn drop(&mut self) {
        DURABILITY_FAULT.with(|active| {
            active.borrow_mut().take();
        });
    }
}

#[cfg(test)]
fn durability_boundary(operation: DurabilityOp) -> io::Result<()> {
    tracing::trace!(?operation, "durability boundary");
    DURABILITY_FAULT.with(|active| {
        let active = active.borrow();
        let Some(state) = active.as_ref() else {
            return Ok(());
        };
        state.operations.borrow_mut().push(operation);
        if !state.failed.get() && state.operation.is_none_or(|selected| selected == operation) {
            if state.remaining.get() == 0 {
                state.failed.set(true);
                return Err(io::Error::other(format!("injected {operation:?} failure")));
            }
            state.remaining.set(state.remaining.get() - 1);
        }
        Ok(())
    })
}

/// Ciphertexts by entry ID, LRU by total size. A file holds a flag byte, the
/// pack it came from (for "same pack" hints) and the ciphertext.
struct DiskCache {
    dir: PathBuf,
    cap: u64,
    used: u64,
    tick: u64,
    entries: HashMap<EntryId, (u64, u64)>,
    order: BTreeMap<u64, EntryId>,
}

impl DiskCache {
    fn open(dir: PathBuf, cap: u64) -> Result<Self> {
        let mut c = Self {
            dir,
            cap,
            used: 0,
            tick: 0,
            entries: HashMap::new(),
            order: BTreeMap::new(),
        };
        let mut found = Vec::new();
        for e in fs::read_dir(&c.dir)? {
            let e = e?;
            let name = e.file_name().to_string_lossy().into_owned();
            let Some(id) = parse_cache_name(&name) else {
                let _ = fs::remove_file(e.path());
                continue;
            };
            let m = e.metadata()?;
            found.push((m.modified().ok(), id, m.len()));
        }
        found.sort_by_key(|f| f.0);
        for (_, id, size) in found {
            c.track(id, size);
        }
        c.evict();
        Ok(c)
    }

    fn path(&self, e: &EntryId) -> PathBuf {
        let k = match e.kind {
            EntryKind::Block => 'b',
            EntryKind::Node => 'n',
        };
        self.dir.join(format!("{k}{}", hex::encode(e.id)))
    }

    fn track(&mut self, id: EntryId, size: u64) {
        self.tick += 1;
        if let Some((s, t)) = self.entries.insert(id, (size, self.tick)) {
            self.used -= s;
            self.order.remove(&t);
        }
        self.used += size;
        self.order.insert(self.tick, id);
    }

    fn contains(&self, e: &EntryId) -> bool {
        self.entries.contains_key(e)
    }

    fn get(&mut self, e: &EntryId) -> Option<(Vec<u8>, Found)> {
        let (size, _) = *self.entries.get(e)?;
        let b = fs::read(self.path(e)).ok()?;
        if b.len() < 33 {
            return None;
        }
        self.track(*e, size);
        let pack = (b[0] == 1).then(|| PackId(b[1..33].try_into().unwrap()));
        Some((b[33..].to_vec(), pack))
    }

    fn put(&mut self, e: &EntryId, pack: Found, ct: &[u8]) {
        let mut b = Vec::with_capacity(33 + ct.len());
        b.push(pack.is_some() as u8);
        b.extend_from_slice(&pack.map_or([0; 32], |p| p.0));
        b.extend_from_slice(ct);
        let path = self.path(e);
        let tmp = path.with_extension("tmp");
        if fs::write(&tmp, &b)
            .and_then(|_| fs::rename(&tmp, &path))
            .is_ok()
        {
            self.track(*e, b.len() as u64);
            self.evict();
        }
    }

    fn evict(&mut self) {
        let mut gone = HashSet::new();
        while self.used > self.cap {
            let Some((_, id)) = self.order.pop_first() else {
                break;
            };
            if let Some((s, _)) = self.entries.remove(&id) {
                self.used -= s;
            }
            gone.insert(id);
        }
        for id in gone {
            let _ = fs::remove_file(self.path(&id));
        }
    }
}

fn parse_cache_name(name: &str) -> Option<EntryId> {
    let kind = match name.as_bytes().first()? {
        b'b' => EntryKind::Block,
        b'n' => EntryKind::Node,
        _ => return None,
    };
    let mut id = [0u8; 32];
    hex::decode_to_slice(name.get(1..)?, &mut id).ok()?;
    Some(EntryId { kind, id })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn durable_directory_ancestry_retries_every_failed_barrier() {
        use DurabilityOp::DirectorySync;

        const BARRIERS: usize = 4;
        for fail_at in 0..BARRIERS {
            let parent = tempfile::tempdir().unwrap();
            let root = parent.path().join("state");
            let nested = root.join("one").join("two").join("three");

            let fault = DurabilityFault::after(fail_at);
            assert!(matches!(
                create_dir_all_durable(&root, &nested),
                Err(Error::Io(_))
            ));
            assert_eq!(
                fault.operations(),
                vec![DirectorySync; fail_at + 1],
                "failed barrier {fail_at}"
            );
            drop(fault);
            assert!(nested.is_dir());

            let retry = DurabilityFault::after(usize::MAX);
            create_dir_all_durable(&root, &nested).unwrap();
            assert_eq!(
                retry.operations(),
                vec![DirectorySync; BARRIERS],
                "retry after failed barrier {fail_at} must re-prove existing names"
            );
        }
    }

    #[test]
    fn durable_write_propagates_every_boundary_and_cleans_its_temporary() {
        use DurabilityOp::{DirectorySync, FileSync, Rename};

        let expected = [FileSync, Rename, DirectorySync, DirectorySync];
        for fail_at in 0..=expected.len() {
            let root = tempfile::tempdir().unwrap();
            let temporary = root.path().join("tmp");
            let destination = root.path().join("objects");
            fs::create_dir(&temporary).unwrap();
            fs::create_dir(&destination).unwrap();
            let path = destination.join("object");
            fs::write(&path, b"old").unwrap();

            let fault = DurabilityFault::after(fail_at);
            let written = write_durably(&temporary, &path, b"new");
            let operations = fault.operations();
            drop(fault);

            if fail_at < expected.len() {
                let error = written.expect_err("the selected boundary must fail");
                assert!(error.to_string().contains("injected"), "{error}");
                assert_eq!(operations, expected[..=fail_at]);
            } else {
                written.unwrap();
                assert_eq!(operations, expected);
            }

            let expected_bytes = if fail_at < 2 { b"old" } else { b"new" };
            assert_eq!(fs::read(&path).unwrap(), expected_bytes);
            assert_eq!(fs::read_dir(&temporary).unwrap().count(), 0);
        }
    }
}
