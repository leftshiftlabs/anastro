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
use std::io::{self, ErrorKind, Read, Write};
use std::os::unix::fs::{FileExt, MetadataExt};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use bytes::Bytes;
use parking_lot::{Mutex, RwLock};
use uuid::Uuid;

use crate::error::{Error, Result};
use crate::ids::{EntryId, EntryKind, Location, PackId, SnapshotId};
use crate::limits::{PACK_WIRE_MAX, SNAPSHOT_WIRE_MAX};
use crate::pack::{
    FOOTER_LEN, FinishedPack, Footer, IndexEntry, MAGIC as PACK_MAGIC, Pack, parse_index,
    validate_layout,
};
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
            match read_local_index(&e.path(), &id) {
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
        match open_regular(&self.pack_path(id), PACK_WIRE_MAX) {
            Ok(f) => {
                read_index_file(&f, id)?;
                let f = Arc::new(f);
                let mut files = self.files.lock();
                if files.len() >= 256 {
                    files.clear();
                }
                files.insert(*id, f.clone());
                Ok(Some(f))
            }
            Err(Error::Io(e)) if e.kind() == ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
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
        Pack::parse(p.id, &p.bytes)?;
        let path = self.pack_path(&p.id);
        if !path.exists() {
            write_durably(&self.dir.join("tmp"), &path, &p.bytes)?;
        } else {
            // A prior write can have made the rename visible and then failed
            // its directory fsync. Do not turn that failure into success on
            // retry without proving the file and its name are durable.
            let existing = open_regular(&path, PACK_WIRE_MAX)?;
            let bytes = read_bounded(&existing, PACK_WIRE_MAX)?;
            Pack::parse(p.id, &bytes)?;
            sync_file(&existing)?;
            sync_dir(path.parent().unwrap())?;
        }
        let mut local = self.local.write();
        for e in &p.index {
            local.insert(e.entry(), (p.id, e.offset, e.len));
        }
        Ok(())
    }

    pub fn read_pack(&self, id: &PackId) -> Result<Vec<u8>> {
        let file = open_regular(&self.pack_path(id), PACK_WIRE_MAX).map_err(|e| match e {
            Error::Io(ref io) if io.kind() == ErrorKind::NotFound => {
                Error::Missing(format!("local pack {id}"))
            }
            other => other,
        })?;
        let bytes = read_bounded(&file, PACK_WIRE_MAX)?;
        Pack::parse(*id, &bytes)?;
        Ok(bytes)
    }

    pub fn pack_index(&self, id: &PackId) -> Result<Vec<IndexEntry>> {
        read_local_index(&self.pack_path(id), id)
    }

    pub fn write_snapshot(&self, id: &SnapshotId, bytes: &[u8]) -> Result<()> {
        SnapshotObject::parse_for_id(*id, bytes)?;
        write_durably(&self.dir.join("tmp"), &self.snap_path(id), bytes)
    }

    /// The snapshot object, from here or the store (and kept here).
    pub fn read_snapshot(&self, id: &SnapshotId) -> Result<SnapshotObject> {
        let path = self.snap_path(id);
        let mut invalid = None;
        for _ in 0..4 {
            match open_regular(&path, SNAPSHOT_WIRE_MAX) {
                Ok(file) => match read_bounded(&file, SNAPSHOT_WIRE_MAX)
                    .and_then(|bytes| SnapshotObject::parse_for_id(*id, &bytes))
                {
                    Ok(object) => return Ok(object),
                    Err(error) => {
                        invalid = Some(error);
                        if !unlink_if_same(&path, &file)? {
                            continue;
                        }
                        sync_dir(path.parent().unwrap())?;
                    }
                },
                Err(Error::Io(error)) if error.kind() == ErrorKind::NotFound => {}
                Err(error) => return Err(error),
            }
            let Some(remote) = &self.remote else {
                return Err(invalid
                    .take()
                    .unwrap_or_else(|| Error::Missing(format!("snapshot {id}"))));
            };
            let bytes = remote.get_blocking(&ObjectKey::Snapshot(*id))?.to_vec();
            let object = SnapshotObject::parse_for_id(*id, &bytes)?;
            match write_durably(&self.dir.join("tmp"), &path, &bytes) {
                Ok(()) => return Ok(object),
                Err(Error::Io(error)) if error.kind() == ErrorKind::AlreadyExists => continue,
                Err(error) => return Err(error),
            }
        }
        Err(Error::Other(format!(
            "snapshot cache entry {id} changed repeatedly during validation"
        )))
    }

    /// Publishes a sealed snapshot object before its catalog commit. The
    /// bounded snapshot metadata is authenticated by the catalog; packs stay
    /// on the background replication path. Idempotent and content-addressed.
    pub async fn publish_snapshot(&self, id: &SnapshotId, sink: &dyn ObjectSink) -> Result<()> {
        let remote = self
            .remote
            .as_ref()
            .ok_or_else(|| Error::Other("no workspaces store configured".into()))?;
        self.read_snapshot(id)?;
        let snapshot = open_regular(&self.snap_path(id), SNAPSHOT_WIRE_MAX)?;
        let bytes = read_bounded(&snapshot, SNAPSHOT_WIRE_MAX)?;
        let object = SnapshotObject::parse_for_id(*id, &bytes)?;
        if let Some(parent) = object.header.parent
            && !remote.exists(&ObjectKey::Snapshot(parent)).await?
        {
            return Err(Error::Other(format!(
                "publish parent {parent} before snapshot {id}"
            )));
        }
        let key = ObjectKey::Snapshot(*id);
        if !remote.exists(&key).await? {
            sink.put(&key, Bytes::from(bytes)).await?;
        }
        Ok(())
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
        self.read_snapshot(id)?;
        let snapshot = open_regular(&self.snap_path(id), SNAPSHOT_WIRE_MAX)?;
        let bytes = read_bounded(&snapshot, SNAPSHOT_WIRE_MAX)?;
        let o = SnapshotObject::parse_for_id(*id, &bytes)?;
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

fn read_local_index(path: &Path, id: &PackId) -> Result<Vec<IndexEntry>> {
    let f = open_regular(path, PACK_WIRE_MAX)?;
    read_index_file(&f, id)
}

fn read_index_file(f: &File, id: &PackId) -> Result<Vec<IndexEntry>> {
    let len = f.metadata()?.len();
    let mut magic = [0u8; PACK_MAGIC.len()];
    f.read_exact_at(&mut magic, 0)?;
    if &magic != PACK_MAGIC {
        return Err(Error::corrupt("not a DWFS pack"));
    }
    let mut tail = [0u8; FOOTER_LEN];
    if len < FOOTER_LEN as u64 {
        return Err(Error::corrupt("pack too short"));
    }
    f.read_exact_at(&mut tail, len - FOOTER_LEN as u64)?;
    let footer = Footer::parse(&tail)?;
    let range = validate_layout(len, &footer)?;
    let index_len = usize::try_from(range.end - range.start)
        .map_err(|_| Error::corrupt("pack index length is not representable"))?;
    let mut index = vec![0u8; index_len];
    f.read_exact_at(&mut index, range.start)?;
    let parsed = parse_index(&index, &footer)?;
    let mut hasher = blake3::Hasher::new();
    let mut reader = f.try_clone()?;
    let mut buffer = [0u8; 64 << 10];
    loop {
        let read = reader.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    if hasher.finalize().as_bytes() != &id.0 {
        return Err(Error::corrupt(format!("pack {id} does not match its ID")));
    }
    Ok(parsed)
}

fn open_regular(path: &Path, max: u64) -> Result<File> {
    use rustix::fs::{Mode, OFlags};

    let fd = rustix::fs::open(
        path,
        OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW,
        Mode::empty(),
    )
    .map_err(errno)?;
    let file = File::from(fd);
    let metadata = file.metadata()?;
    if !metadata.is_file() || metadata.nlink() != 1 {
        return Err(Error::corrupt(
            "cache object is not a singly linked regular file",
        ));
    }
    if metadata.len() > max {
        return Err(Error::corrupt("cache object exceeds limit"));
    }
    if metadata.len() != 0 && metadata.blocks().saturating_mul(512) < metadata.len() {
        return Err(Error::corrupt("cache object is sparse"));
    }
    Ok(file)
}

fn read_bounded(file: &File, max: u64) -> Result<Vec<u8>> {
    let before = file.metadata()?;
    if before.len() > max {
        return Err(Error::corrupt("cache object exceeds limit"));
    }
    let len = usize::try_from(before.len())
        .map_err(|_| Error::corrupt("cache object size is not representable"))?;
    let mut bytes = vec![0; len];
    file.read_exact_at(&mut bytes, 0)?;
    let mut extra = [0u8; 1];
    if file.read_at(&mut extra, before.len())? != 0 {
        return Err(Error::corrupt("cache object grew while it was read"));
    }
    let after = file.metadata()?;
    if before.dev() != after.dev() || before.ino() != after.ino() || before.len() != after.len() {
        return Err(Error::corrupt("cache object changed while it was read"));
    }
    Ok(bytes)
}

/// Quarantines the path entry, checks the moved inode against the pinned bad
/// file, and only then unlinks it. A concurrent replacement is moved back
/// when possible and is never deleted.
fn unlink_if_same(path: &Path, expected: &File) -> Result<bool> {
    use rustix::fs::{AtFlags, Mode, OFlags, RenameFlags};

    let parent_path = path
        .parent()
        .ok_or_else(|| Error::Other(format!("{} has no parent", path.display())))?;
    let name = path
        .file_name()
        .ok_or_else(|| Error::Other(format!("{} has no file name", path.display())))?;
    let parent = rustix::fs::open(
        parent_path,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC | OFlags::NOFOLLOW,
        Mode::empty(),
    )
    .map_err(errno)?;
    let expected = rustix::fs::fstat(expected).map_err(errno)?;
    let current = match rustix::fs::statat(&parent, name, AtFlags::SYMLINK_NOFOLLOW) {
        Ok(stat) => stat,
        Err(rustix::io::Errno::NOENT) => return Ok(true),
        Err(error) => return Err(errno(error)),
    };
    if !same_identity(&expected, &current) {
        return Ok(false);
    }
    let quarantine = format!(".invalid-{}.tmp", Uuid::new_v4());
    match rustix::fs::renameat_with(
        &parent,
        name,
        &parent,
        quarantine.as_str(),
        RenameFlags::NOREPLACE,
    ) {
        Ok(()) => {}
        Err(rustix::io::Errno::NOENT) => return Ok(false),
        Err(error) => return Err(errno(error)),
    }
    let moved = rustix::fs::statat(&parent, quarantine.as_str(), AtFlags::SYMLINK_NOFOLLOW)
        .map_err(errno)?;
    if same_identity(&expected, &moved) {
        rustix::fs::unlinkat(&parent, quarantine.as_str(), AtFlags::empty()).map_err(errno)?;
        return Ok(true);
    }
    let restored = rustix::fs::renameat_with(
        &parent,
        quarantine.as_str(),
        &parent,
        name,
        RenameFlags::NOREPLACE,
    );
    match restored {
        Ok(()) => Ok(false),
        Err(error) => Err(Error::Other(format!(
            "cache entry changed during quarantine and could not be restored: {}",
            errno(error)
        ))),
    }
}

fn same_identity(left: &rustix::fs::Stat, right: &rustix::fs::Stat) -> bool {
    left.st_dev == right.st_dev && left.st_ino == right.st_ino
}

fn errno(error: rustix::io::Errno) -> Error {
    io::Error::from_raw_os_error(error.raw_os_error()).into()
}

/// An untrusted download target. The name is exclusive and relative to a
/// pinned directory descriptor. Dropping it removes only the inode created by
/// this instance; a crash may leave the untrusted `.tmp` name for cleanup.
pub(crate) struct IngestStaging {
    parent: File,
    name: String,
    identity: rustix::fs::Stat,
    file: File,
}

impl IngestStaging {
    pub(crate) fn create(directory: &Path) -> Result<Self> {
        use rustix::fs::{Mode, OFlags};

        let parent = File::from(
            rustix::fs::open(
                directory,
                OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC | OFlags::NOFOLLOW,
                Mode::empty(),
            )
            .map_err(errno)?,
        );
        for _ in 0..128 {
            let name = format!("{}.download.tmp", Uuid::new_v4());
            match rustix::fs::openat(
                &parent,
                name.as_str(),
                OFlags::RDWR | OFlags::CREATE | OFlags::EXCL | OFlags::CLOEXEC | OFlags::NOFOLLOW,
                Mode::from_bits_truncate(0o600),
            ) {
                Ok(fd) => {
                    let identity = rustix::fs::fstat(&fd).map_err(errno)?;
                    return Ok(Self {
                        parent,
                        name,
                        identity,
                        file: File::from(fd),
                    });
                }
                Err(rustix::io::Errno::EXIST) => continue,
                Err(error) => return Err(errno(error)),
            }
        }
        Err(Error::Other(
            "cannot allocate an ingest staging file".into(),
        ))
    }

    pub(crate) fn writer(&self) -> Result<File> {
        Ok(self.file.try_clone()?)
    }

    pub(crate) fn read(&self, max: u64) -> Result<Vec<u8>> {
        read_bounded(&self.file, max)
    }
}

impl Drop for IngestStaging {
    fn drop(&mut self) {
        unlink_at_if_same(&self.parent, &self.name, &self.identity);
    }
}

pub(crate) fn write_durably(tmp_dir: &Path, path: &Path, bytes: &[u8]) -> Result<()> {
    use rustix::fs::{Mode, OFlags, RenameFlags};

    let destination_dir = path
        .parent()
        .ok_or_else(|| Error::Other(format!("{} has no parent", path.display())))?;
    let destination_name = path
        .file_name()
        .ok_or_else(|| Error::Other(format!("{} has no file name", path.display())))?;
    let open_dir = |dir: &Path| -> Result<File> {
        let fd = rustix::fs::open(
            dir,
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC | OFlags::NOFOLLOW,
            Mode::empty(),
        )
        .map_err(errno)?;
        Ok(File::from(fd))
    };
    let temporary_dir = open_dir(tmp_dir)?;
    let destination_dir_fd = open_dir(destination_dir)?;
    let temporary_name = format!("{}.tmp", Uuid::new_v4());
    let fd = rustix::fs::openat(
        &temporary_dir,
        temporary_name.as_str(),
        OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::CLOEXEC | OFlags::NOFOLLOW,
        Mode::from_bits_truncate(0o600),
    )
    .map_err(errno)?;
    let identity = rustix::fs::fstat(&fd).map_err(errno)?;
    let staged = (|| {
        let mut file = File::from(fd);
        file.write_all(bytes)?;
        sync_file(&file)
    })();
    if let Err(error) = staged {
        unlink_at_if_same(&temporary_dir, &temporary_name, &identity);
        return Err(error);
    }

    if let Err(error) = durability_boundary(DurabilityOp::Rename) {
        unlink_at_if_same(&temporary_dir, &temporary_name, &identity);
        return Err(error.into());
    }
    match rustix::fs::renameat_with(
        &temporary_dir,
        temporary_name.as_str(),
        &destination_dir_fd,
        destination_name,
        RenameFlags::NOREPLACE,
    ) {
        Ok(()) => {}
        Err(rustix::io::Errno::EXIST) => {
            unlink_at_if_same(&temporary_dir, &temporary_name, &identity);
            let existing = open_regular(path, bytes.len() as u64)?;
            if read_bounded(&existing, bytes.len() as u64)? == bytes {
                sync_file(&existing)?;
                sync_directory(&destination_dir_fd)?;
                return Ok(());
            }
            return Err(io::Error::new(
                ErrorKind::AlreadyExists,
                format!("{} already holds different bytes", path.display()),
            )
            .into());
        }
        Err(error) => {
            unlink_at_if_same(&temporary_dir, &temporary_name, &identity);
            return Err(errno(error));
        }
    }

    sync_directory(&destination_dir_fd)?;
    if tmp_dir != destination_dir {
        sync_directory(&temporary_dir)?;
    }
    Ok(())
}

pub(crate) fn publish_verified_object(
    tmp_dir: &Path,
    path: &Path,
    key: &ObjectKey,
    bytes: &[u8],
) -> Result<()> {
    let verify = |candidate: &[u8]| -> Result<()> {
        match key {
            ObjectKey::Pack(id) => Pack::parse(*id, candidate).map(|_| ()),
            ObjectKey::Snapshot(id) => SnapshotObject::parse_for_id(*id, candidate).map(|_| ()),
        }
    };
    verify(bytes)?;
    let limit = match key {
        ObjectKey::Pack(_) => PACK_WIRE_MAX,
        ObjectKey::Snapshot(_) => SNAPSHOT_WIRE_MAX,
    };
    for _ in 0..4 {
        match write_durably(tmp_dir, path, bytes) {
            Ok(()) => return Ok(()),
            Err(Error::Io(error)) if error.kind() == ErrorKind::AlreadyExists => {
                let existing = open_regular(path, limit)?;
                match read_bounded(&existing, limit).and_then(|candidate| verify(&candidate)) {
                    Ok(()) => return Ok(()),
                    Err(error) => {
                        tracing::warn!(path = %path.display(), %error, "discarding invalid cached object");
                        if !unlink_if_same(path, &existing)? {
                            continue;
                        }
                        sync_dir(path.parent().unwrap())?;
                    }
                }
            }
            Err(error) => return Err(error),
        }
    }
    Err(Error::Other(format!(
        "cache entry {} changed repeatedly during publication",
        path.display()
    )))
}

fn unlink_at_if_same(parent: &File, name: &str, expected: &rustix::fs::Stat) {
    use rustix::fs::AtFlags;

    if rustix::fs::statat(parent, name, AtFlags::SYMLINK_NOFOLLOW)
        .is_ok_and(|actual| same_identity(expected, &actual))
    {
        let _ = rustix::fs::unlinkat(parent, name, AtFlags::empty());
    }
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
    use object_store::ObjectStoreExt;
    use std::os::unix::fs::PermissionsExt;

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

            if fail_at < 2 {
                assert!(!path.exists());
            } else {
                assert_eq!(fs::read(&path).unwrap(), b"new");
            }
            assert_eq!(
                fs::read_dir(&temporary).unwrap().count(),
                0,
                "failed boundary {fail_at}"
            );
        }
    }

    #[test]
    fn durable_write_never_clobbers_an_existing_object() {
        let root = tempfile::tempdir().unwrap();
        let temporary = root.path().join("tmp");
        let destination = root.path().join("objects");
        fs::create_dir(&temporary).unwrap();
        fs::create_dir(&destination).unwrap();
        let path = destination.join("object");
        fs::write(&path, b"old").unwrap();
        let error = write_durably(&temporary, &path, b"new").unwrap_err();
        assert!(matches!(error, Error::Io(ref e) if e.kind() == ErrorKind::AlreadyExists));
        assert_eq!(fs::read(path).unwrap(), b"old");
        assert_eq!(fs::read_dir(temporary).unwrap().count(), 0);
    }

    #[test]
    fn identity_checked_cleanup_keeps_a_concurrent_replacement() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("object");
        let old = root.path().join("old");
        fs::write(&path, b"bad").unwrap();
        let pinned = open_regular(&path, 16).unwrap();
        fs::rename(&path, &old).unwrap();
        fs::write(&path, b"valid replacement").unwrap();
        assert!(!unlink_if_same(&path, &pinned).unwrap());
        assert_eq!(fs::read(path).unwrap(), b"valid replacement");
        assert_eq!(fs::read(old).unwrap(), b"bad");
    }

    #[test]
    fn ingest_staging_is_private_bounded_and_removed_on_drop() {
        let directory = tempfile::tempdir().unwrap();
        let staging = IngestStaging::create(directory.path()).unwrap();
        assert_eq!(
            staging.file.metadata().unwrap().permissions().mode() & 0o777,
            0o600
        );
        staging.writer().unwrap().write_all(b"complete").unwrap();
        staging.file.sync_all().unwrap();
        assert_eq!(staging.read(8).unwrap(), b"complete");
        assert!(staging.read(7).is_err());
        drop(staging);
        assert_eq!(fs::read_dir(directory.path()).unwrap().count(), 0);
    }

    #[tokio::test]
    async fn corrupt_cached_snapshot_is_removed_and_refetched() {
        use crate::crypto::{Key32, MetaKeys};
        use crate::snapshot::{RefManifest, RootRef, SnapshotBody};

        let runtime = tokio::runtime::Handle::current();
        let org = Uuid::now_v7();
        let object_store = Arc::new(object_store::memory::InMemory::new());
        let remote = Remote::new(object_store.clone(), "", org, runtime);
        let body = SnapshotBody {
            root: RootRef {
                id: crate::ids::NodeId([1; 32]),
                loc: None,
            },
            next_ino: 2,
            sealed_at_ns: 0,
            org,
            lineage: Uuid::nil(),
            branch: None,
            prefetch: Vec::new(),
        };
        let (id, bytes) = crate::snapshot::build(
            &MetaKeys::new(&Key32::from_bytes([9; 32])),
            None,
            1,
            &RefManifest::default(),
            &body,
        );
        object_store
            .put(
                &remote.path(&ObjectKey::Snapshot(id)),
                Bytes::from(bytes.clone()).into(),
            )
            .await
            .unwrap();
        let state = tempfile::tempdir().unwrap();
        let store = Store::open(state.path(), org, Some(remote), None, 1 << 20).unwrap();
        let cache = store.snap_path(&id);
        fs::write(&cache, b"poison").unwrap();
        let reader = store.clone();
        assert_eq!(
            tokio::task::spawn_blocking(move || reader.read_snapshot(&id))
                .await
                .unwrap()
                .unwrap()
                .id(),
            id
        );
        assert_eq!(fs::read(cache).unwrap(), bytes);
    }
}
