//! A mounted workspace: the filesystem API frontends sit on (§13.15).
//!
//! A [`Volume`] is one branch mounted read-write (or one snapshot mounted
//! read-only) on one runner. Its live tree is the base snapshot's prolly
//! tree plus three in-memory overlays:
//!
//! - **shared**: changes to snapshotted entries since the last seal (a
//!   `None` deletes from the base tree);
//! - **local**: the local layer (§13.5), persisted by the journal but never
//!   sealed;
//! - **ephemeral**: sockets, FIFOs, unlinked-but-open files and stripped
//!   xattrs, gone on restart.
//!
//! File data written since the last seal sits in per-inode data files; a
//! seal ([`Volume::checkpoint`]) turns dirty blocks into encrypted blocks in
//! packs and the shared overlay into a new root.
//!
//! **The seam for `dwfsd`.** Everything is addressed by inode number, as in
//! FUSE's low-level API and NFSv3 file handles ([`Volume::file_handle`]).
//! The API is synchronous: call it from FUSE threads, or `spawn_blocking`
//! from an async (NFS) server; remote fetches block the calling thread.
//! Errors carry the errno to answer with ([`crate::Error::errno`]).
//! What the frontends own: `.` and `..` in listings (with [`Volume::parent`]),
//! uid/gid (every file reports [`Owner`]), atime (reported as mtime), the
//! `user.` xattr prefix on Linux ([`crate::names::xattr_from_linux`]),
//! AppleDouble translation on NFS, device nodes (`EPERM`), and locks, which
//! stay in the client kernel (§13.4: one writer per branch).

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::ops::Bound;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use lru::LruCache;
use parking_lot::{Mutex, RwLock, RwLockReadGuard, RwLockWriteGuard};
use uuid::Uuid;

use crate::crypto::{VolumeKeys, open_block};
use crate::data::{DataFileRemoval, DataFiles, RemovalOutcome};
use crate::error::{Errno, Error, Result};
use crate::ids::{BlockId, EntryId, NodeId, SnapshotId};
use crate::journal::{Journal, JournalPut, PutBatchSize, Rec, validate_entry, validate_replay};
use crate::model::{
    BLOCK_SIZE, BlockRef, Data, Dirent, EXHAUSTED_NEXT_INO, Entry, INLINE_MAX, Ino, Inode, Kind,
    Layer, MAX_INO, NAME_MAX, ROOT_INO, XATTR_VALUE_MAX, key, now_ns,
};
use crate::names;
use crate::pack::PackSize;
use crate::remote::{LocationIndex, Remote};
use crate::snapshot::{SnapshotBody, SnapshotObject};
use crate::store::Store;
use crate::tree::{self, ChildRef, Node, NodeSource, PackSlot};
use crate::workspace::{self, Rules, WorkspaceConfig};

pub const DEFAULT_COMPACT_AT: u64 = 64 << 20;
/// `.dwfs.toml` is bounded to the same size accepted by hostagent.
const WORKSPACE_CONFIG_MAX: u64 = 1 << 20;
/// Files can't grow past this (`EFBIG`).
pub const MAX_FILE_SIZE: u64 = 1 << 50;
pub(crate) const SYMLINK_MAX: usize = 4096;
const READ_AHEAD_BLOCKS: u64 = 16;
// These are work limits, not a journal-frame size limit. The journal must
// enforce its own serialized-frame bound independently.
const RELAYER_MAX_NODES: usize = 4096;
const RELAYER_MAX_METADATA_BYTES: usize = 8 << 20;
const RELAYER_MAX_PATH_BYTES: usize = 1 << 20;
const RELAYER_MAX_BLOCK_REFS: usize = 8192;
const RELAYER_MAX_MUTATIONS: usize = 32_768;
const RELAYER_SCAN_PAGE: usize = 64;
/// At roughly one cache line per entry, this caps deferred-removal memory at
/// a few MiB. Last-link operations reserve their slot before changing state.
const MAX_PENDING_DATA_REMOVALS: usize = 65_536;
pub(crate) const NODE_AAD: &[u8] = b"anastro dwfs v1 node";
/// The empty tree before a new lineage's first seal; never stored.
pub(crate) const EMPTY_ROOT: ChildRef = ChildRef {
    id: NodeId([0; 32]),
    loc: None,
};

#[derive(Debug, Clone, Copy)]
pub enum Mode {
    /// An RW lease on `branch` under `epoch`.
    ReadWrite { branch: Uuid, epoch: u64 },
    /// An RO lease on a snapshot; writes fail with `EROFS`.
    ReadOnly,
}

/// The mounting user every file reports (§13.4: no uid/gid is stored).
#[derive(Debug, Clone, Copy, Default)]
pub struct Owner {
    pub uid: u32,
    pub gid: u32,
}

#[derive(Debug, Clone, Copy)]
pub struct CacheLimits {
    /// Decrypted blocks and decoded nodes in memory.
    pub memory_bytes: usize,
    /// Ciphertext on disk (§13.6: 20% of free disk, at least 10 GiB).
    pub disk_bytes: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WarmLimits {
    pub max_items: usize,
    pub max_blocks: u64,
    pub max_bytes: u64,
    pub max_duration: Duration,
}

impl Default for WarmLimits {
    fn default() -> Self {
        Self {
            max_items: 10_000,
            max_blocks: 16_384,
            max_bytes: 1 << 30,
            max_duration: Duration::from_secs(10),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WarmStop {
    Complete,
    ItemLimit,
    BlockLimit,
    ByteLimit,
    TimeLimit,
    Cancelled,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WarmReport {
    pub stop: WarmStop,
    pub items: usize,
    pub blocks: u64,
    pub bytes: u64,
}

impl Default for CacheLimits {
    fn default() -> Self {
        Self {
            memory_bytes: 256 << 20,
            disk_bytes: 10 << 30,
        }
    }
}

pub struct VolumeOptions {
    /// Runner state, outside any mount (§13.6): `/var/lib/anastro/dwfs` on
    /// Anastro hosts.
    pub state_dir: PathBuf,
    pub org: Uuid,
    pub lineage: Uuid,
    pub mode: Mode,
    /// The snapshot to mount: the branch head (RW) or any portable snapshot
    /// (RO). `None` starts a new lineage with an empty root directory.
    pub base: Option<SnapshotId>,
    pub keys: VolumeKeys,
    pub remote: Option<Remote>,
    pub locations: Option<Arc<dyn LocationIndex>>,
    pub pack_size: PackSize,
    pub cache: CacheLimits,
    pub owner: Owner,
    /// Rewrite the journal at a seal once it's this long ([`DEFAULT_COMPACT_AT`]).
    pub compact_journal_at: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Attr {
    pub ino: Ino,
    pub kind: Kind,
    /// `0o777` bits only.
    pub perm: u16,
    pub nlink: u32,
    pub size: u64,
    /// 512-byte units.
    pub blocks: u64,
    pub mtime: i64,
    pub ctime: i64,
    pub btime: i64,
    pub generation: u64,
    pub uid: u32,
    pub gid: u32,
    pub layer: Layer,
}

impl Attr {
    /// §13.4: atime isn't tracked.
    pub fn atime(&self) -> i64 {
        self.mtime
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirEntry {
    pub name: Vec<u8>,
    pub ino: Ino,
    pub kind: Kind,
}

#[derive(Debug, Clone, Default)]
pub struct SetAttr {
    pub mode: Option<u16>,
    pub uid: Option<u32>,
    pub gid: Option<u32>,
    pub size: Option<u64>,
    pub mtime: Option<i64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum XattrSet {
    #[default]
    Any,
    /// `XATTR_CREATE`: fail with `EEXIST` if it exists.
    Create,
    /// `XATTR_REPLACE`: fail with `ENODATA` if it doesn't.
    Replace,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct RenameFlags {
    pub noreplace: bool,
    pub exchange: bool,
}

#[derive(Debug, Clone, Copy)]
pub struct StatFs {
    pub block_size: u32,
    pub blocks: u64,
    pub blocks_free: u64,
    pub files: u64,
    pub files_free: u64,
    pub name_max: u32,
}

struct BlockCache {
    lru: LruCache<BlockId, Arc<Vec<u8>>>,
    bytes: usize,
    cap: usize,
}

impl BlockCache {
    fn get(&mut self, id: &BlockId) -> Option<Arc<Vec<u8>>> {
        self.lru.get(id).cloned()
    }

    fn put(&mut self, id: BlockId, b: Arc<Vec<u8>>) {
        self.bytes += b.len();
        if let Some(old) = self.lru.put(id, b) {
            self.bytes -= old.len();
        }
        while self.bytes > self.cap {
            match self.lru.pop_lru() {
                Some((_, b)) => self.bytes -= b.len(),
                None => break,
            }
        }
    }
}

/// Everything but the mutable tree state: keys, stores and caches.
pub(crate) struct Ctx {
    pub org: Uuid,
    pub lineage: Uuid,
    pub store: Arc<Store>,
    pub keys: VolumeKeys,
    nodes: Mutex<LruCache<NodeId, Arc<Node>>>,
    blocks: Mutex<BlockCache>,
    data: Option<DataFiles>,
}

impl NodeSource for Ctx {
    fn load(&self, r: &ChildRef) -> Result<Arc<Node>> {
        if r.id == EMPTY_ROOT.id {
            return Ok(Arc::new(Node::default()));
        }
        if let Some(n) = self.nodes.lock().get(&r.id) {
            return Ok(n.clone());
        }
        let hint = r.loc.and_then(|l| match l.pack {
            PackSlot::Id(p) => Some((p, l.offset, l.len)),
            PackSlot::Open(_) => None,
        });
        let n = self.store.fetch(EntryId::node(r.id), hint, |ct, pack| {
            if blake3::hash(ct).as_bytes() != &r.id.0 {
                return Err(Error::corrupt("tree node does not match its ID"));
            }
            let pt = self.keys.meta.open(NODE_AAD, ct)?;
            Ok(Arc::new(Node::decode(&pt, pack)?))
        })?;
        self.nodes.lock().put(r.id, n.clone());
        Ok(n)
    }
}

impl Ctx {
    pub(crate) fn open_snapshot(&self, id: &SnapshotId) -> Result<(SnapshotObject, SnapshotBody)> {
        let object = self.store.read_snapshot(id)?;
        let body = object.open(&self.keys.meta)?;
        if body.org != self.org || body.lineage != self.lineage {
            return Err(Error::Key(format!(
                "snapshot {id} belongs to another lineage"
            )));
        }
        validate_snapshot_tree(self, &body)?;
        Ok((object, body))
    }

    /// A block's plaintext, verified: by its AEAD tag under the block key
    /// from the tree, and against its keyed-hash ID when we hold the OCK.
    pub fn block(&self, r: &BlockRef) -> Result<Arc<Vec<u8>>> {
        if let Some(b) = self.blocks.lock().get(&r.id) {
            return Ok(b);
        }
        let hint = r.hint.map(|h| (h.pack, h.offset, r.ciphertext_len()));
        let pt = self.store.fetch(EntryId::block(r.id), hint, |ct, _| {
            let pt = open_block(&r.key, ct)?;
            if pt.len() != r.len as usize {
                return Err(Error::corrupt("block has the wrong length"));
            }
            if let Some(ck) = &self.keys.chunk
                && ck.block_id(&pt) != r.id
            {
                return Err(Error::corrupt("block does not match its ID"));
            }
            Ok(pt)
        })?;
        let pt = Arc::new(pt);
        self.blocks.lock().put(r.id, pt.clone());
        Ok(pt)
    }

    pub fn data(&self) -> Result<&DataFiles> {
        self.data.as_ref().ok_or(Error::Fs(Errno::ReadOnly))
    }
}

fn block_len(size: u64, idx: u64) -> usize {
    size.saturating_sub(idx * BLOCK_SIZE).min(BLOCK_SIZE) as usize
}

fn blocks_for(size: u64) -> u64 {
    size.div_ceil(BLOCK_SIZE)
}

fn snapshot_entry(c: &Ctx, root: &ChildRef, key: &[u8]) -> Result<Entry> {
    let value = tree::get(c, root, key)?
        .ok_or_else(|| Error::corrupt("snapshot relationship names a missing metadata entry"))?;
    Entry::decode(key, &value)
}

fn snapshot_inode(c: &Ctx, root: &ChildRef, ino: Ino) -> Result<Inode> {
    match snapshot_entry(c, root, &key::inode(ino))? {
        Entry::Inode(inode) => Ok(*inode),
        _ => Err(Error::corrupt("snapshot inode key has another record")),
    }
}

/// Authenticated bytes are not enough: every snapshot tree must obey the
/// same filesystem invariants as live mutations before callers may iterate
/// it or publish mount state.
fn validate_snapshot_tree(c: &Ctx, body: &SnapshotBody) -> Result<()> {
    if !(ROOT_INO + 1..=EXHAUSTED_NEXT_INO).contains(&body.next_ino) {
        return Err(Error::corrupt("snapshot inode counter is out of range"));
    }
    let root = body.root.to_child();
    let stats = tree::validate(c, &root)?;
    let mut inodes = Vec::new();
    let mut directories = Vec::new();
    let mut incoming = HashMap::<Ino, u32>::new();
    let mut subdirectories = HashMap::<Ino, u32>::new();
    inodes
        .try_reserve(stats.entries.min(65_536))
        .map_err(|_| Error::Other("cannot allocate bounded snapshot validation".into()))?;
    directories
        .try_reserve(stats.entries.min(65_536))
        .map_err(|_| Error::Other("cannot allocate bounded snapshot validation".into()))?;

    tree::range(c, &root, &[], |key_bytes, value| {
        let owner = key::checked_ino(key_bytes)?;
        if !(ROOT_INO..=MAX_INO).contains(&owner) || owner >= body.next_ino {
            return Err(Error::corrupt(
                "snapshot metadata owner is outside its allocator range",
            ));
        }
        let entry = Entry::decode(key_bytes, value)?;
        validate_entry(false, key_bytes, &entry)?;
        match &entry {
            Entry::Inode(inode) => {
                let ino = owner;
                inodes.try_reserve(1).map_err(|_| {
                    Error::Other("cannot allocate bounded snapshot validation".into())
                })?;
                inodes.push(ino);
                if inode.is_dir() {
                    directories.try_reserve(1).map_err(|_| {
                        Error::Other("cannot allocate bounded snapshot validation".into())
                    })?;
                    directories.push(ino);
                }
                if let Data::Blocks(blocks) = &inode.data {
                    for (index, block) in blocks.iter().enumerate() {
                        if let Some(block) = block
                            && block.len
                                > u32::try_from(block_len(inode.size, index as u64))
                                    .expect("a block length fits in u32")
                        {
                            return Err(Error::corrupt(
                                "inline block length does not match its inode",
                            ));
                        }
                    }
                }
            }
            Entry::Dirent(dirent) => {
                if dirent.ino >= body.next_ino {
                    return Err(Error::corrupt(
                        "directory entry target is outside the allocator range",
                    ));
                }
                let parent = snapshot_inode(c, &root, owner)?;
                let child = snapshot_inode(c, &root, dirent.ino)?;
                if !parent.is_dir() || child.kind != dirent.kind {
                    return Err(Error::corrupt("directory entry has an invalid target"));
                }
                if !incoming.contains_key(&dirent.ino) {
                    incoming.try_reserve(1).map_err(|_| {
                        Error::Other("cannot allocate bounded snapshot validation".into())
                    })?;
                }
                let links = incoming.entry(dirent.ino).or_default();
                *links = links
                    .checked_add(1)
                    .ok_or_else(|| Error::corrupt("snapshot link count overflows"))?;
                if child.is_dir() && counted(&parent.layer, &child.layer) {
                    if !subdirectories.contains_key(&owner) {
                        subdirectories.try_reserve(1).map_err(|_| {
                            Error::Other("cannot allocate bounded snapshot validation".into())
                        })?;
                    }
                    let count = subdirectories.entry(owner).or_default();
                    *count = count
                        .checked_add(1)
                        .ok_or_else(|| Error::corrupt("snapshot subdirectory count overflows"))?;
                }
                if let Some(normalized) = names::nfc(key::rest(key_bytes)) {
                    match snapshot_entry(c, &root, &key::norm(owner, &normalized))? {
                        Entry::Norm(canonical) if canonical == key::rest(key_bytes) => {}
                        _ => {
                            return Err(Error::corrupt(
                                "directory entry has no matching normalized name",
                            ));
                        }
                    }
                }
            }
            Entry::Norm(canonical) => {
                let parent = snapshot_inode(c, &root, owner)?;
                let dirent_key = key::dirent(owner, canonical);
                let dirent = match snapshot_entry(c, &root, &dirent_key)? {
                    Entry::Dirent(dirent) => dirent,
                    _ => return Err(Error::corrupt("normalized name has no directory entry")),
                };
                let target = snapshot_inode(c, &root, dirent.ino)?;
                if !parent.is_dir() || target.kind != dirent.kind {
                    return Err(Error::corrupt("normalized name has an invalid target"));
                }
            }
            Entry::Xattr(_) => {
                let inode = snapshot_inode(c, &root, owner)?;
                if names::xattr_stripped_from_snapshots(key::rest(key_bytes))
                    && map_of(&inode.layer) == Map::Shared
                {
                    return Err(Error::corrupt("ephemeral xattr was persisted"));
                }
            }
            Entry::Block(block) => {
                let inode = snapshot_inode(c, &root, owner)?;
                let index = key::block_index(key_bytes);
                if inode.kind != Kind::File
                    || inode.data != Data::External
                    || index >= blocks_for(inode.size)
                    || block.len
                        > u32::try_from(block_len(inode.size, index))
                            .expect("a block length fits in u32")
                {
                    return Err(Error::corrupt("external block does not match its inode"));
                }
            }
        }
        Ok(true)
    })?;

    let root_inode = snapshot_inode(c, &root, ROOT_INO)?;
    if !root_inode.is_dir() {
        return Err(Error::corrupt("snapshot root is not a directory"));
    }
    for &ino in &inodes {
        let inode = snapshot_inode(c, &root, ino)?;
        let links = incoming.get(&ino).copied().unwrap_or(0);
        if ino == ROOT_INO {
            if links != 0 {
                return Err(Error::corrupt("snapshot root has a directory entry"));
            }
        } else if inode.is_dir() {
            if links != 1 {
                return Err(Error::corrupt(
                    "snapshot directory does not have exactly one parent link",
                ));
            }
            match snapshot_entry(c, &root, &key::dirent(inode.parent, &inode.name))? {
                Entry::Dirent(dirent) if dirent.ino == ino && dirent.kind == Kind::Dir => {}
                _ => {
                    return Err(Error::corrupt(
                        "snapshot directory path does not match its parent entry",
                    ));
                }
            }
        } else if links != inode.nlink {
            return Err(Error::corrupt("snapshot inode link count is inconsistent"));
        }
        if inode.is_dir() {
            let expected = 2u32
                .checked_add(subdirectories.get(&ino).copied().unwrap_or(0))
                .ok_or_else(|| Error::corrupt("snapshot directory link count overflows"))?;
            if inode.nlink != expected {
                return Err(Error::corrupt(
                    "snapshot directory link count is inconsistent",
                ));
            }
        }
    }

    let mut paths = HashMap::<Ino, Option<(usize, usize)>>::new();
    paths
        .try_reserve(directories.len().min(65_536))
        .map_err(|_| Error::Other("cannot allocate bounded snapshot path validation".into()))?;
    paths.insert(ROOT_INO, Some((0, 0)));
    for start in directories {
        if paths.get(&start).is_some_and(Option::is_some) {
            continue;
        }
        let mut chain = Vec::new();
        let mut current = start;
        let (mut depth, mut path_bytes) = loop {
            match paths.get(&current) {
                Some(Some(metrics)) => break *metrics,
                Some(None) => return Err(Error::corrupt("snapshot directory parents loop")),
                None => {}
            }
            paths.try_reserve(1).map_err(|_| {
                Error::Other("cannot allocate bounded snapshot path validation".into())
            })?;
            paths.insert(current, None);
            let inode = snapshot_inode(c, &root, current)?;
            if !inode.is_dir() {
                return Err(Error::corrupt(
                    "snapshot directory parent is not a directory",
                ));
            }
            chain.try_reserve(1).map_err(|_| {
                Error::Other("cannot allocate bounded snapshot path validation".into())
            })?;
            chain.push((current, inode.name.len()));
            current = inode.parent;
        };
        for (ino, name_len) in chain.into_iter().rev() {
            depth = depth
                .checked_add(1)
                .ok_or_else(|| Error::corrupt("snapshot directory depth overflows"))?;
            if depth >= 4096 {
                return Err(Error::corrupt(
                    "snapshot directory path exceeds depth limit",
                ));
            }
            path_bytes = path_bytes
                .checked_add(usize::from(path_bytes != 0))
                .and_then(|bytes| bytes.checked_add(name_len))
                .ok_or_else(|| Error::corrupt("snapshot directory path length overflows"))?;
            if path_bytes > RELAYER_MAX_PATH_BYTES {
                return Err(Error::corrupt("snapshot directory path exceeds size limit"));
            }
            paths.insert(ino, Some((depth, path_bytes)));
        }
    }
    Ok(())
}

/// Where a block's current contents are.
pub(crate) enum Src {
    Dirty,
    Inline(Vec<u8>),
    Ref(BlockRef),
    Hole,
}

/// A dirent is snapshotted only if both its directory and its target are.
fn dirent_layer(dir: &Layer, child: &Layer) -> Layer {
    match (dir, child) {
        (Layer::Ephemeral, _) | (_, Layer::Ephemeral) => Layer::Ephemeral,
        (Layer::Local, _) | (_, Layer::Local) => Layer::Local,
        _ => child.clone(),
    }
}

/// Whether a subdirectory counts in its parent's stored `nlink`: only
/// when its entry is in the parent's own layer, so a snapshot's link counts
/// never include local directories. [`State::uncounted_subdirs`] adds the
/// others back for the live mount.
fn counted(dir: &Layer, child: &Layer) -> bool {
    map_of(&dirent_layer(dir, child)) == map_of(dir)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Map {
    Shared,
    Local,
    Eph,
}

fn map_of(l: &Layer) -> Map {
    match l {
        Layer::Shared | Layer::Platform(_) => Map::Shared,
        Layer::Local => Map::Local,
        Layer::Ephemeral => Map::Eph,
    }
}

pub(crate) struct State {
    pub base: Option<SnapshotId>,
    pub root: ChildRef,
    pub epoch: u64,
    pub next_ino: Ino,
    pub shared: BTreeMap<Vec<u8>, Option<Entry>>,
    pub local: BTreeMap<Vec<u8>, Entry>,
    pub eph: BTreeMap<Vec<u8>, Entry>,
    pub dirty: HashMap<Ino, BTreeSet<u64>>,
    /// Data files made unreachable by metadata or obsolete by `Sealed`. Each
    /// stays until the journal record for that state has crossed a durability
    /// boundary.
    pub(crate) pending_data_removals: PendingDataRemovals,
    /// First write since the last seal, for pack locality (§13.8).
    pub touch: HashMap<Ino, u64>,
    seq: u64,
    open: HashMap<Ino, u32>,
    /// Its own lock, so `fsync` waits only for writers, not readers.
    pub journal: Option<Mutex<Journal>>,
    /// Multi-key metadata changes collect their journal writes here and emit
    /// one checksummed frame at the commit point.
    journal_batch: Option<ActiveJournalBatch>,
    rules: Option<((Ino, u64, i64), Arc<Rules>)>,
}

pub(crate) struct PendingDataRemoval {
    ino: Ino,
    generation: u64,
    target: DataFileRemoval,
    durable: bool,
}

#[derive(Default)]
pub(crate) struct PendingDataRemovals {
    entries: Vec<PendingDataRemoval>,
}

impl PendingDataRemovals {
    fn len(&self) -> usize {
        self.entries.len()
    }

    fn clear(&mut self) {
        self.entries.clear();
    }

    pub(crate) fn mark_durable(&mut self) {
        for removal in &mut self.entries {
            removal.durable = true;
        }
    }
}

struct ActiveJournalBatch {
    puts: Vec<JournalPut>,
    expected_size: PutBatchSize,
}

#[derive(Clone, Copy)]
struct BatchKeyState {
    ephemeral: bool,
    local: bool,
}

/// Models the overlay membership changes made by an exchange and measures the
/// exact journal records they will emit, without changing the live maps.
struct JournalBatchPreflight<'a> {
    state: &'a State,
    keys: HashMap<Vec<u8>, BatchKeyState>,
    size: PutBatchSize,
}

impl<'a> JournalBatchPreflight<'a> {
    fn new(state: &'a State) -> Self {
        Self {
            state,
            keys: HashMap::new(),
            size: PutBatchSize::new(),
        }
    }

    fn key_state(&mut self, key: &[u8]) -> &mut BatchKeyState {
        let initial = BatchKeyState {
            ephemeral: self.state.eph.contains_key(key),
            local: self.state.local.contains_key(key),
        };
        self.keys.entry(key.to_vec()).or_insert(initial)
    }

    fn del(&mut self, key: &[u8]) -> Result<()> {
        let local = {
            let state = self.key_state(key);
            if state.ephemeral {
                state.ephemeral = false;
                return Ok(());
            }
            if state.local {
                state.local = false;
                true
            } else {
                false
            }
        };
        self.size.push(local, key, None)
    }

    fn set(&mut self, key: Vec<u8>, entry: &Entry, layer: &Layer) -> Result<()> {
        match map_of(layer) {
            Map::Eph => {
                let removed_local = {
                    let state = self.key_state(&key);
                    state.ephemeral = true;
                    std::mem::take(&mut state.local)
                };
                if removed_local {
                    self.size.push(true, &key, None)?;
                }
            }
            Map::Local => {
                let state = self.key_state(&key);
                state.ephemeral = false;
                state.local = true;
                let value = entry.encode();
                self.size.push(true, &key, Some(&value))?;
            }
            Map::Shared => {
                let removed_local = {
                    let state = self.key_state(&key);
                    state.ephemeral = false;
                    std::mem::take(&mut state.local)
                };
                if removed_local {
                    self.size.push(true, &key, None)?;
                }
                let value = entry.encode();
                self.size.push(false, &key, Some(&value))?;
            }
        }
        Ok(())
    }

    fn put_inode(&mut self, ino: Ino, inode: &Inode) -> Result<()> {
        self.set(
            key::inode(ino),
            &Entry::Inode(Box::new(inode.clone())),
            &inode.layer,
        )
    }

    fn add_dirent(
        &mut self,
        dir: Ino,
        dir_layer: &Layer,
        name: &[u8],
        dirent: Dirent,
        child_layer: &Layer,
    ) -> Result<()> {
        let layer = dirent_layer(dir_layer, child_layer);
        self.set(key::dirent(dir, name), &Entry::Dirent(dirent), &layer)?;
        if let Some(normalized) = names::nfc(name) {
            self.set(
                key::norm(dir, &normalized),
                &Entry::Norm(name.to_vec()),
                &layer,
            )?;
        }
        Ok(())
    }

    fn finish(self) -> PutBatchSize {
        self.size
    }
}

struct RelayerDirentPlan {
    dir: Ino,
    name: Vec<u8>,
    dirent: Dirent,
    layer: Layer,
}

struct RelayerNodePlan {
    ino: Ino,
    old_layer: Layer,
    old_nlink: u32,
    inode: Inode,
    own_keys: Vec<(Vec<u8>, Entry)>,
    dirents: Vec<RelayerDirentPlan>,
}

struct RelayerPlan {
    nodes: Vec<RelayerNodePlan>,
}

#[derive(Default)]
struct RelayerBudget {
    nodes: usize,
    metadata_bytes: usize,
    path_bytes: usize,
    block_refs: usize,
    mutations: usize,
}

impl RelayerBudget {
    fn charge(slot: &mut usize, amount: usize, limit: usize) -> Result<()> {
        *slot = slot
            .checked_add(amount)
            .filter(|n| *n <= limit)
            .ok_or(Errno::TooBig)?;
        Ok(())
    }

    fn node(&mut self, path_bytes: usize) -> Result<()> {
        Self::charge(&mut self.nodes, 1, RELAYER_MAX_NODES)?;
        Self::charge(&mut self.path_bytes, path_bytes, RELAYER_MAX_PATH_BYTES)
    }

    fn metadata(&mut self, bytes: usize) -> Result<()> {
        Self::charge(&mut self.metadata_bytes, bytes, RELAYER_MAX_METADATA_BYTES)
    }

    fn block_refs(&mut self, count: usize) -> Result<()> {
        Self::charge(&mut self.block_refs, count, RELAYER_MAX_BLOCK_REFS)
    }

    fn mutations(&mut self, count: usize) -> Result<()> {
        Self::charge(&mut self.mutations, count, RELAYER_MAX_MUTATIONS)
    }

    fn reserve<T>(items: &mut Vec<T>, additional: usize) -> Result<()> {
        items.try_reserve(additional).map_err(|_| Errno::TooBig)?;
        Ok(())
    }
}

impl RelayerPlan {
    fn top_inode(&self) -> &Inode {
        &self.nodes[0].inode
    }

    fn apply(self, st: &mut State) {
        for node in self.nodes {
            let layer_changed = node.old_layer != node.inode.layer;
            if layer_changed {
                for (key, entry) in node.own_keys {
                    st.del(&key);
                    st.set(key, entry, &node.inode.layer);
                }
                st.del(&key::inode(node.ino));
            }
            if layer_changed || node.old_nlink != node.inode.nlink {
                st.put_inode(node.ino, node.inode);
            }
            for entry in node.dirents {
                let key = key::dirent(entry.dir, &entry.name);
                st.del(&key);
                st.set(key, Entry::Dirent(entry.dirent), &entry.layer);
                if let Some(normalized) = names::nfc(&entry.name) {
                    let key = key::norm(entry.dir, &normalized);
                    st.del(&key);
                    st.set(key, Entry::Norm(entry.name), &entry.layer);
                }
            }
        }
    }

    fn preflight(&self, batch: &mut JournalBatchPreflight<'_>) -> Result<()> {
        for node in &self.nodes {
            let layer_changed = node.old_layer != node.inode.layer;
            if layer_changed {
                for (key, entry) in &node.own_keys {
                    batch.del(key)?;
                    batch.set(key.clone(), entry, &node.inode.layer)?;
                }
                batch.del(&key::inode(node.ino))?;
            }
            if layer_changed || node.old_nlink != node.inode.nlink {
                batch.put_inode(node.ino, &node.inode)?;
            }
            for entry in &node.dirents {
                let key = key::dirent(entry.dir, &entry.name);
                batch.del(&key)?;
                batch.set(key, &Entry::Dirent(entry.dirent), &entry.layer)?;
                if let Some(normalized) = names::nfc(&entry.name) {
                    let key = key::norm(entry.dir, &normalized);
                    batch.del(&key)?;
                    batch.set(key, &Entry::Norm(entry.name.clone()), &entry.layer)?;
                }
            }
        }
        Ok(())
    }
}

impl State {
    fn new(epoch: u64) -> Self {
        Self {
            base: None,
            root: EMPTY_ROOT,
            epoch,
            next_ino: ROOT_INO + 1,
            shared: BTreeMap::new(),
            local: BTreeMap::new(),
            eph: BTreeMap::new(),
            dirty: HashMap::new(),
            pending_data_removals: PendingDataRemovals::default(),
            touch: HashMap::new(),
            seq: 0,
            open: HashMap::new(),
            journal: None,
            journal_batch: None,
            rules: None,
        }
    }

    fn init_root(&mut self) {
        let now = now_ns();
        self.put_inode(
            ROOT_INO,
            Inode {
                kind: Kind::Dir,
                mode: 0o755,
                nlink: 2,
                size: 0,
                mtime: now,
                ctime: now,
                btime: now,
                generation: self.epoch,
                layer: Layer::Shared,
                parent: ROOT_INO,
                name: Vec::new(),
                data: Data::Inline(Vec::new()),
            },
        );
    }

    fn read_workspace_config_size(size: u64) -> Result<usize> {
        if size > WORKSPACE_CONFIG_MAX {
            return Err(Error::Other(format!(
                ".dwfs.toml exceeds the {WORKSPACE_CONFIG_MAX}-byte configuration limit"
            )));
        }
        usize::try_from(size).map_err(|_| {
            Error::Other(".dwfs.toml size cannot be represented on this target".into())
        })
    }

    pub fn log(&mut self, r: Rec) {
        if let Some(batch) = &mut self.journal_batch {
            let Rec::Put { local, key, val } = r else {
                panic!("only metadata puts may be journaled in a batch");
            };
            batch.puts.push(JournalPut { local, key, val });
            return;
        }
        if let Some(j) = &self.journal {
            // Records stay ineligible for publication until the operation has
            // finished changing the live state.
            let _ = j.lock().append_pending(&r);
        }
    }

    fn journal_status(&self) -> Result<()> {
        match &self.journal {
            Some(journal) => journal.lock().status(),
            None => Ok(()),
        }
    }

    /// Commits the journal records after their matching live mutations.
    /// Publication waits for a later data barrier, so returning from an
    /// ordinary mutation cannot make its metadata authoritative on disk.
    fn commit_journal(&self) -> Result<()> {
        match &self.journal {
            Some(journal) => journal.lock().commit_pending(),
            None => Ok(()),
        }
    }

    fn begin_journal_batch(&mut self, expected_size: PutBatchSize) -> Result<()> {
        let mut puts = Vec::new();
        RelayerBudget::reserve(&mut puts, expected_size.mutations())?;
        let batch = ActiveJournalBatch {
            puts,
            expected_size,
        };
        assert!(self.journal_batch.replace(batch).is_none());
        Ok(())
    }

    fn commit_journal_batch(&mut self) {
        let batch = self
            .journal_batch
            .take()
            .expect("a journal batch must be active");
        let puts = batch.puts;
        let actual_size = puts.iter().try_fold(PutBatchSize::new(), |mut size, put| {
            size.push(put.local, &put.key, put.val.as_deref())?;
            Ok::<_, Error>(size)
        });
        assert_eq!(
            actual_size.expect("a preflighted journal batch stays within its limits"),
            batch.expected_size,
            "journal batch preflight must match the committed mutations"
        );
        if !puts.is_empty()
            && let Some(j) = &self.journal
        {
            let _ = j.lock().append_pending(&Rec::PutBatch { puts });
        }
    }

    pub fn get(&self, c: &Ctx, k: &[u8]) -> Result<Option<Entry>> {
        if let Some(e) = self.eph.get(k).or_else(|| self.local.get(k)) {
            return Ok(Some(e.clone()));
        }
        match self.shared.get(k) {
            Some(v) => Ok(v.clone()),
            None => self.get_base(c, k),
        }
    }

    pub fn get_base(&self, c: &Ctx, k: &[u8]) -> Result<Option<Entry>> {
        tree::get(c, &self.root, k)?
            .map(|v| Entry::decode(k, &v))
            .transpose()
    }

    pub fn inode(&self, c: &Ctx, ino: Ino) -> Result<Inode> {
        match self.get(c, &key::inode(ino))? {
            Some(Entry::Inode(i)) => Ok(*i),
            Some(_) => Err(Error::corrupt("inode key holds another record")),
            None => Err(Errno::NoEnt.into()),
        }
    }

    fn dirent(&self, c: &Ctx, dir: Ino, name: &[u8]) -> Result<Option<Dirent>> {
        Ok(match self.get(c, &key::dirent(dir, name))? {
            Some(Entry::Dirent(d)) => Some(d),
            _ => None,
        })
    }

    /// Writes `e` into the map for `layer` (and out of the local and
    /// ephemeral maps). Moving an entry out of the shared layer is an
    /// explicit [`Self::del`] first.
    pub fn set(&mut self, k: Vec<u8>, e: Entry, layer: &Layer) {
        match map_of(layer) {
            Map::Eph => {
                if self.local.remove(&k).is_some() {
                    self.log(Rec::Put {
                        local: true,
                        key: k.clone(),
                        val: None,
                    });
                }
                self.eph.insert(k, e);
            }
            Map::Local => {
                self.eph.remove(&k);
                self.log(Rec::Put {
                    local: true,
                    key: k.clone(),
                    val: Some(e.encode()),
                });
                self.local.insert(k, e);
            }
            Map::Shared => {
                self.eph.remove(&k);
                if self.local.remove(&k).is_some() {
                    self.log(Rec::Put {
                        local: true,
                        key: k.clone(),
                        val: None,
                    });
                }
                self.log(Rec::Put {
                    local: false,
                    key: k.clone(),
                    val: Some(e.encode()),
                });
                self.shared.insert(k, Some(e));
            }
        }
    }

    /// Deletes `k` from whichever layer holds it.
    pub fn del(&mut self, k: &[u8]) {
        if self.eph.remove(k).is_some() {
            return;
        }
        if self.local.remove(k).is_some() {
            self.log(Rec::Put {
                local: true,
                key: k.to_vec(),
                val: None,
            });
            return;
        }
        self.log(Rec::Put {
            local: false,
            key: k.to_vec(),
            val: None,
        });
        self.shared.insert(k.to_vec(), None);
    }

    pub fn put_inode(&mut self, ino: Ino, i: Inode) {
        let l = i.layer.clone();
        self.set(key::inode(ino), Entry::Inode(Box::new(i)), &l);
    }

    fn alloc(&mut self) -> Result<Ino> {
        let ino = self.next_ino;
        if ino > MAX_INO {
            return Err(Errno::NoSpace.into());
        }
        let next_ino = ino
            .checked_add(1)
            .filter(|next| *next <= EXHAUSTED_NEXT_INO)
            .ok_or(Errno::NoSpace)?;
        self.next_ino = next_ino;
        Ok(ino)
    }

    fn touched(&mut self, ino: Ino) {
        self.seq += 1;
        let s = self.seq;
        self.touch.entry(ino).or_insert(s);
    }

    /// The three overlays merged in key order from `lower` (ephemeral over
    /// local over shared).
    fn overlay(&self, lower: Bound<Vec<u8>>) -> impl Iterator<Item = (&Vec<u8>, Option<&Entry>)> {
        let r = (lower, Bound::Unbounded);
        let mut e = self.eph.range::<Vec<u8>, _>(r.clone()).peekable();
        let mut l = self.local.range::<Vec<u8>, _>(r.clone()).peekable();
        let mut s = self.shared.range::<Vec<u8>, _>(r).peekable();
        std::iter::from_fn(move || {
            let ke = e.peek().map(|x| x.0);
            let kl = l.peek().map(|x| x.0);
            let ks = s.peek().map(|x| x.0);
            let min = [ke, kl, ks].into_iter().flatten().min()?;
            let mut out = None;
            if ke == Some(min) {
                out = Some((min, Some(e.next().unwrap().1)));
            }
            if kl == Some(min) {
                let v = l.next().unwrap().1;
                out.get_or_insert((min, Some(v)));
            }
            if ks == Some(min) {
                let v = s.next().unwrap().1.as_ref();
                out.get_or_insert((min, v));
            }
            out
        })
    }

    /// Up to `limit` live entries under `prefix`, after the suffix `after`.
    pub fn scan(
        &self,
        c: &Ctx,
        prefix: &[u8],
        after: Option<&[u8]>,
        limit: usize,
    ) -> Result<Vec<(Vec<u8>, Entry)>> {
        let start = match after {
            Some(a) => [prefix, a].concat(),
            None => prefix.to_vec(),
        };
        let lower = match after {
            Some(_) => Bound::Excluded(start.clone()),
            None => Bound::Included(start.clone()),
        };
        let mut ov = self
            .overlay(lower)
            .take_while(|(k, _)| k.starts_with(prefix))
            .peekable();
        let mut out = Vec::new();
        if limit == 0 {
            return Ok(out);
        }
        // Relayer scans use fixed-size pages. Reserving that page up front
        // makes their tuple storage fallible instead of relying on Vec's
        // aborting growth path under memory pressure.
        RelayerBudget::reserve(&mut out, limit.min(RELAYER_SCAN_PAGE))?;
        tree::range(c, &self.root, &start, |k, v| {
            if !k.starts_with(prefix) {
                return Ok(false);
            }
            if after.is_some() && k == start.as_slice() {
                return Ok(true);
            }
            while let Some((ok, _)) = ov.peek()
                && ok.as_slice() < k
            {
                let (ok, oe) = ov.next().unwrap();
                if let Some(e) = oe {
                    out.push((ok.clone(), e.clone()));
                    if out.len() >= limit {
                        return Ok(false);
                    }
                }
            }
            if let Some((ok, _)) = ov.peek()
                && ok.as_slice() == k
            {
                if let (ok, Some(e)) = ov.next().unwrap() {
                    out.push((ok.clone(), e.clone()));
                }
            } else {
                out.push((k.to_vec(), Entry::decode(k, v)?));
            }
            Ok(out.len() < limit)
        })?;
        while out.len() < limit {
            match ov.next() {
                Some((k, Some(e))) => out.push((k.clone(), e.clone())),
                Some((_, None)) => {}
                None => break,
            }
        }
        Ok(out)
    }

    fn is_dirty(&self, ino: Ino, idx: u64) -> bool {
        self.dirty.get(&ino).is_some_and(|d| d.contains(&idx))
    }

    fn mark_dirty(&mut self, ino: Ino, idx: u64) {
        if self.dirty.entry(ino).or_default().insert(idx) {
            self.log(Rec::Dirty { ino, idx });
        }
    }

    pub fn truncate_dirty(&mut self, ino: Ino, from: u64) {
        let Some(d) = self.dirty.get_mut(&ino) else {
            return;
        };
        if d.range(from..).next().is_none() {
            return;
        }
        d.retain(|&i| i < from);
        if d.is_empty() {
            self.dirty.remove(&ino);
        }
        self.log(Rec::Truncate { ino, from });
    }

    pub fn src(&self, c: &Ctx, ino: Ino, i: &Inode, idx: u64) -> Result<Src> {
        if self.is_dirty(ino, idx) {
            return Ok(Src::Dirty);
        }
        Ok(match &i.data {
            Data::Inline(b) if idx == 0 && !b.is_empty() => Src::Inline(b.clone()),
            Data::Inline(_) => Src::Hole,
            Data::Blocks(l) => l
                .get(idx as usize)
                .copied()
                .flatten()
                .map_or(Src::Hole, Src::Ref),
            Data::External => match self.get(c, &key::block(ino, idx))? {
                Some(Entry::Block(r)) => Src::Ref(r),
                _ => Src::Hole,
            },
        })
    }

    /// A block's bytes up to the end of the file.
    pub fn block_bytes(&self, c: &Ctx, ino: Ino, i: &Inode, idx: u64) -> Result<Vec<u8>> {
        let len = block_len(i.size, idx);
        let mut buf = vec![0u8; len];
        match self.src(c, ino, i, idx)? {
            Src::Dirty => c.data()?.read(ino, idx * BLOCK_SIZE, &mut buf)?,
            Src::Inline(b) => {
                let n = b.len().min(len);
                buf[..n].copy_from_slice(&b[..n]);
            }
            Src::Ref(r) => {
                let b = c.block(&r)?;
                let n = b.len().min(len);
                buf[..n].copy_from_slice(&b[..n]);
            }
            Src::Hole => {}
        }
        Ok(buf)
    }

    fn read_file(&self, c: &Ctx, ino: Ino, i: &Inode) -> Result<Vec<u8>> {
        let mut out = Vec::with_capacity(i.size as usize);
        for idx in 0..blocks_for(i.size) {
            out.extend(self.block_bytes(c, ino, i, idx)?);
        }
        Ok(out)
    }

    /// Reads `.dwfs.toml` only after verifying its inode size is within the
    /// hostagent configuration limit. The caller holds the volume state lock,
    /// so the file cannot grow between the check and block traversal.
    fn read_workspace_config(&self, c: &Ctx, ino: Ino, i: &Inode) -> Result<Vec<u8>> {
        Self::read_workspace_config_size(i.size)?;
        self.read_file(c, ino, i)
    }

    /// Prepares block `idx` in the data file, except for the bytes the write
    /// `[cover.0, cover.1)` will replace. The caller marks the block dirty
    /// only after every fallible data mutation for the logical operation has
    /// succeeded. Until then, these bytes are unreferenced scratch data.
    fn prepare_dirty(
        &self,
        c: &Ctx,
        ino: Ino,
        i: &Inode,
        idx: u64,
        cover: (u64, u64),
    ) -> Result<bool> {
        if self.is_dirty(ino, idx) {
            return Ok(false);
        }
        let d = c.data()?;
        let bs = idx * BLOCK_SIZE;
        let old = block_len(i.size, idx) as u64;
        if cover.0 <= bs && cover.1 >= bs + old {
            if cover.1 < bs + BLOCK_SIZE {
                d.zero(ino, cover.1, bs + BLOCK_SIZE - cover.1)?;
            }
        } else {
            let content = self.block_bytes(c, ino, i, idx)?;
            if !content.is_empty() {
                d.write(ino, bs, &content)?;
            }
            let end = bs + content.len() as u64;
            d.zero(ino, end, bs + BLOCK_SIZE - end)?;
        }
        Ok(true)
    }

    /// Resizes a file. Fallible preparation happens before live metadata is
    /// changed. Physical shrinking is only space reclamation: growth zeros
    /// the retained dirty tail before exposing it, so a failed backing-file
    /// shrink cannot make the logical truncate fail after destroying data.
    fn truncate(&mut self, c: &Ctx, ino: Ino, i: &mut Inode, new: u64) -> Result<()> {
        let old = i.size;
        if new < old {
            let nb = blocks_for(new);
            let mut prepared_tail = None;
            if !new.is_multiple_of(BLOCK_SIZE) {
                let idx = new / BLOCK_SIZE;
                if matches!(self.src(c, ino, i, idx)?, Src::Ref(_))
                    && self.prepare_dirty(c, ino, i, idx, (0, 0))?
                {
                    prepared_tail = Some(idx);
                }
            }
            let external_tail = if i.data == Data::External {
                let after = nb.checked_sub(1).map(u64::to_be_bytes);
                self.scan(
                    c,
                    &key::blocks(ino),
                    after.as_ref().map(|a| &a[..]),
                    usize::MAX,
                )?
                .into_iter()
                .map(|(key, _)| key)
                .collect()
            } else {
                Vec::new()
            };

            if let Some(idx) = prepared_tail {
                self.mark_dirty(ino, idx);
            }
            self.truncate_dirty(ino, nb);
            match &mut i.data {
                Data::Inline(b) => b.truncate(new as usize),
                Data::Blocks(l) => l.truncate(nb as usize),
                Data::External => {
                    for key in external_tail {
                        self.del(&key);
                    }
                }
            }
            if let Some(d) = &c.data {
                // This does not decide truncate success. A failure before the
                // syscall leaves harmless stale bytes; a failure after it is
                // equivalent to successful space reclamation.
                if let Err(error) = d.shrink(ino, new) {
                    tracing::warn!(%error, ino, new, "data-file tail reclamation failed");
                }
            }
        } else if new > old {
            let mut prepared_inline = false;
            if new > INLINE_MAX
                && let Data::Inline(b) = &i.data
            {
                if !b.is_empty() {
                    prepared_inline = self.prepare_dirty(c, ino, i, 0, (0, 0))?;
                }
            } else if !old.is_multiple_of(BLOCK_SIZE) {
                let idx = old / BLOCK_SIZE;
                if self.is_dirty(ino, idx) {
                    let end = new.min((idx + 1) * BLOCK_SIZE);
                    c.data()?.zero(ino, old, end - old)?;
                }
            }
            if prepared_inline {
                self.mark_dirty(ino, 0);
            }
            if new > INLINE_MAX && matches!(&i.data, Data::Inline(_)) {
                i.data = Data::Blocks(Vec::new());
            }
        }
        i.size = new;
        Ok(())
    }

    /// The path of a directory relative to the root, `/`-separated.
    fn path_of(&self, c: &Ctx, mut dir: Ino) -> Result<Vec<u8>> {
        let mut parts = Vec::new();
        for _ in 0..4096 {
            if dir == ROOT_INO {
                parts.reverse();
                return Ok(parts.join(&b'/'));
            }
            let i = self.inode(c, dir)?;
            parts.push(i.name);
            dir = i.parent;
        }
        Err(Error::corrupt("directory parents loop"))
    }

    /// The workspace's rules, re-read when `.dwfs.toml` changes.
    fn rules(&mut self, c: &Ctx) -> Result<Arc<Rules>> {
        let Some(d) = self.dirent(c, ROOT_INO, workspace::FILE_NAME)? else {
            return Ok(self
                .rules
                .get_or_insert_with(|| ((0, 0, 0), Arc::new(Rules::default())))
                .1
                .clone());
        };
        let i = self.inode(c, d.ino)?;
        let k = (d.ino, i.size, i.mtime);
        if let Some((ck, r)) = &self.rules
            && *ck == k
        {
            return Ok(r.clone());
        }
        let rules = match self.read_workspace_config(c, d.ino, &i).and_then(|text| {
            let text = std::str::from_utf8(&text).map_err(|e| Error::Other(e.to_string()))?;
            WorkspaceConfig::parse(text).and_then(|cfg| Rules::new(&cfg))
        }) {
            Ok(r) => r,
            Err(e) => {
                tracing::warn!(%e, "ignoring .dwfs.toml; using the default rules");
                Rules::default()
            }
        };
        let r = Arc::new(rules);
        self.rules = Some((k, r.clone()));
        Ok(r)
    }

    fn layer_for(
        &mut self,
        c: &Ctx,
        parent: Ino,
        dir: &Inode,
        name: &[u8],
        kind: Kind,
    ) -> Result<Layer> {
        if matches!(kind, Kind::Fifo | Kind::Socket) {
            return Ok(Layer::Ephemeral);
        }
        if !dir.layer.is_shared() {
            return Ok(Layer::Local);
        }
        let mut path = self.path_of(c, parent)?;
        if !path.is_empty() {
            path.push(b'/');
        }
        path.extend_from_slice(name);
        let local = self.rules(c)?.is_local(&path, kind == Kind::Dir);
        Ok(if local { Layer::Local } else { Layer::Shared })
    }

    /// §13.4: refuses a second byte form of a non-ASCII name. `except` is
    /// the inode being renamed, which may change its own form.
    fn name_free(&self, c: &Ctx, dir: Ino, name: &[u8], except: Option<Ino>) -> Result<()> {
        let taken = |n: &[u8]| -> Result<bool> {
            Ok(n != name
                && self
                    .dirent(c, dir, n)?
                    .is_some_and(|d| Some(d.ino) != except))
        };
        let indexed = |n: &[u8]| -> Result<Option<Vec<u8>>> {
            Ok(match self.get(c, &key::norm(dir, n))? {
                Some(Entry::Norm(canon)) => Some(canon),
                _ => None,
            })
        };
        let conflict = match names::nfc(name) {
            Some(n) => {
                indexed(&n)?.is_some_and(|canon| taken(&canon).unwrap_or(true)) || taken(&n)?
            }
            None if name.is_ascii() => {
                indexed(name)?.is_some_and(|canon| taken(&canon).unwrap_or(true))
            }
            None => false,
        };
        if conflict {
            return Err(Errno::Exist.into());
        }
        Ok(())
    }

    fn add_dirent(&mut self, dir: Ino, dir_layer: &Layer, name: &[u8], d: Dirent, child: &Layer) {
        let l = dirent_layer(dir_layer, child);
        self.set(key::dirent(dir, name), Entry::Dirent(d), &l);
        if let Some(n) = names::nfc(name) {
            self.set(key::norm(dir, &n), Entry::Norm(name.to_vec()), &l);
        }
    }

    fn remove_dirent(&mut self, c: &Ctx, dir: Ino, name: &[u8]) -> Result<()> {
        self.del(&key::dirent(dir, name));
        if let Some(n) = names::nfc(name) {
            let k = key::norm(dir, &n);
            if matches!(self.get(c, &k)?, Some(Entry::Norm(canon)) if canon == name) {
                self.del(&k);
            }
        }
        Ok(())
    }

    /// Every key belonging to an inode itself (not its directory entries).
    fn own_keys(&self, c: &Ctx, ino: Ino) -> Result<Vec<(Vec<u8>, Entry)>> {
        let mut v = self.scan(c, &key::xattrs(ino), None, usize::MAX)?;
        v.extend(self.scan(c, &key::blocks(ino), None, usize::MAX)?);
        Ok(v)
    }

    pub(crate) fn prepare_data_removals(
        &mut self,
        c: &Ctx,
        candidates: &[(Ino, u64)],
    ) -> Result<Vec<PendingDataRemoval>> {
        let Some(data) = &c.data else {
            return Ok(Vec::new());
        };
        let mut prepared: Vec<PendingDataRemoval> = Vec::new();
        prepared
            .try_reserve(candidates.len().min(MAX_PENDING_DATA_REMOVALS))
            .map_err(|_| Errno::TooBig)?;
        for &(ino, generation) in candidates {
            let target = match data.prepare_removal(ino) {
                Ok(target) => target,
                Err(error) => {
                    for pending in prepared.drain(..) {
                        data.cancel_removal(&pending.target);
                    }
                    return Err(error);
                }
            };
            let Some(target) = target else {
                continue;
            };
            let duplicate = self
                .pending_data_removals
                .entries
                .iter()
                .chain(prepared.iter())
                .any(|pending| {
                    pending.ino == ino
                        && pending.generation == generation
                        && pending.target.same_target(&target)
                });
            if duplicate {
                continue;
            }
            if self.pending_data_removals.len() + prepared.len() >= MAX_PENDING_DATA_REMOVALS {
                data.cancel_removal(&target);
                for pending in prepared.drain(..) {
                    data.cancel_removal(&pending.target);
                }
                return Err(Errno::TooBig.into());
            }
            prepared.push(PendingDataRemoval {
                ino,
                generation,
                target,
                durable: false,
            });
        }
        if self
            .pending_data_removals
            .entries
            .try_reserve(prepared.len())
            .is_err()
        {
            for pending in prepared.drain(..) {
                data.cancel_removal(&pending.target);
            }
            return Err(Errno::TooBig.into());
        }
        Ok(prepared)
    }

    fn reserve_data_removal(&mut self) -> Result<()> {
        if self.pending_data_removals.len() >= MAX_PENDING_DATA_REMOVALS {
            return Err(Errno::TooBig.into());
        }
        self.pending_data_removals
            .entries
            .try_reserve(1)
            .map_err(|_| Errno::TooBig.into())
    }

    pub(crate) fn commit_data_removals(&mut self, prepared: Vec<PendingDataRemoval>) {
        self.pending_data_removals.entries.extend(prepared);
    }

    pub(crate) fn cancel_data_removals(&self, c: &Ctx, prepared: Vec<PendingDataRemoval>) {
        if let Some(data) = &c.data {
            for pending in prepared {
                data.cancel_removal(&pending.target);
            }
        }
    }

    fn queue_data_removal(&mut self, c: &Ctx, ino: Ino, generation: u64) -> Result<()> {
        let prepared = self.prepare_data_removals(c, &[(ino, generation)])?;
        self.commit_data_removals(prepared);
        Ok(())
    }

    fn purge(&mut self, c: &Ctx, ino: Ino, generation: u64) -> Result<()> {
        let own_keys = self.own_keys(c, ino)?;
        self.queue_data_removal(c, ino, generation)?;
        for (k, _) in own_keys {
            self.del(&k);
        }
        self.del(&key::inode(ino));
        self.truncate_dirty(ino, 0);
        self.touch.remove(&ino);
        Ok(())
    }

    fn drop_link(&mut self, c: &Ctx, ino: Ino, mut i: Inode) -> Result<()> {
        i.nlink = i.nlink.saturating_sub(1);
        i.ctime = now_ns();
        if i.nlink > 0 {
            self.put_inode(ino, i);
        } else if self.open.get(&ino).copied().unwrap_or(0) > 0 {
            // Unlinked but open: readable until released, never sealed.
            for (k, e) in self.own_keys(c, ino)? {
                self.del(&k);
                self.set(k, e, &Layer::Ephemeral);
            }
            self.del(&key::inode(ino));
            i.layer = Layer::Ephemeral;
            self.put_inode(ino, i);
        } else {
            self.purge(c, ino, i.generation)?;
        }
        Ok(())
    }

    fn charge_relayer_inode(budget: &mut RelayerBudget, inode: &Inode) -> Result<()> {
        budget.metadata(inode.name.len())?;
        match &inode.data {
            Data::Inline(data) => budget.metadata(data.len()),
            Data::Blocks(blocks) => {
                let bytes = blocks
                    .len()
                    .checked_mul(std::mem::size_of::<Option<BlockRef>>())
                    .ok_or(Errno::TooBig)?;
                budget.metadata(bytes)?;
                budget.block_refs(blocks.iter().filter(|block| block.is_some()).count())
            }
            Data::External => Ok(()),
        }
    }

    fn plan_own_keys(
        &self,
        c: &Ctx,
        ino: Ino,
        budget: &mut RelayerBudget,
    ) -> Result<Vec<(Vec<u8>, Entry)>> {
        let mut keys = Vec::new();
        for prefix in [key::xattrs(ino), key::blocks(ino)] {
            let mut after = None;
            loop {
                let page = self.scan(c, &prefix, after.as_deref(), RELAYER_SCAN_PAGE)?;
                if page.is_empty() {
                    break;
                }
                let more = page.len() == RELAYER_SCAN_PAGE;
                for (key, entry) in page {
                    after = Some(key::rest(&key).to_vec());
                    budget.metadata(key.len())?;
                    match &entry {
                        Entry::Xattr(value) => budget.metadata(value.len())?,
                        Entry::Block(_) => budget.block_refs(1)?,
                        _ => return Err(Error::corrupt("inode metadata key has wrong record")),
                    }
                    if key[0] == key::XATTR && names::xattr_stripped_from_snapshots(key::rest(&key))
                    {
                        continue;
                    }
                    // A delete can emit one journal put and a set can emit
                    // two when it removes a local shadow before writing shared.
                    budget.mutations(3)?;
                    RelayerBudget::reserve(&mut keys, 1)?;
                    keys.push((key, entry));
                }
                if !more {
                    break;
                }
            }
        }
        Ok(keys)
    }

    /// Preloads every record needed to relayer a subtree. Applying the plan
    /// performs no reads and cannot fail, which lets exchange commit all of
    /// its directory and inode updates under one lock and one journal frame.
    fn plan_relayer(
        &mut self,
        c: &Ctx,
        ino: Ino,
        target: Layer,
        path: Vec<u8>,
        budget: &mut RelayerBudget,
    ) -> Result<RelayerPlan> {
        budget.node(path.len())?;
        let mut stack = Vec::new();
        RelayerBudget::reserve(&mut stack, 1)?;
        stack.push((ino, target, path, true));
        let mut nodes = Vec::new();
        while let Some((ino, target, path, top)) = stack.pop() {
            let mut inode = self.inode(c, ino)?;
            Self::charge_relayer_inode(budget, &inode)?;
            let old_layer = inode.layer.clone();
            let old_nlink = inode.nlink;
            let keep =
                inode.layer == Layer::Ephemeral || (!top && !inode.is_dir() && inode.nlink > 1);
            let own_keys = if !keep && inode.layer != target {
                self.plan_own_keys(c, ino, budget)?
            } else {
                Vec::new()
            };
            if !keep {
                inode.layer = target;
            }

            let mut dirents = Vec::new();
            if inode.is_dir() {
                let rules = if inode.layer.is_shared() {
                    Some(self.rules(c)?)
                } else {
                    None
                };
                let mut subdirs = 0;
                let prefix = key::dirents(ino);
                let mut after = None;
                loop {
                    let page = self.scan(c, &prefix, after.as_deref(), RELAYER_SCAN_PAGE)?;
                    if page.is_empty() {
                        break;
                    }
                    let more = page.len() == RELAYER_SCAN_PAGE;
                    for (key, entry) in page {
                        after = Some(key::rest(&key).to_vec());
                        let Entry::Dirent(dirent) = entry else {
                            return Err(Error::corrupt("dirent key has wrong record"));
                        };
                        let name = key::rest(&key).to_vec();
                        budget.metadata(name.len())?;
                        let child_path_len = path
                            .len()
                            .checked_add(1)
                            .and_then(|n| n.checked_add(name.len()))
                            .ok_or(Errno::TooBig)?;
                        budget.node(child_path_len)?;
                        let mut child_path = Vec::new();
                        RelayerBudget::reserve(&mut child_path, child_path_len)?;
                        child_path.extend_from_slice(&path);
                        child_path.push(b'/');
                        child_path.extend_from_slice(&name);

                        let child = self.inode(c, dirent.ino)?;
                        let child_target = match (&rules, child.kind) {
                            (_, Kind::Fifo | Kind::Socket) => Layer::Ephemeral,
                            (Some(rules), kind)
                                if !rules.is_local(&child_path, kind == Kind::Dir) =>
                            {
                                Layer::Shared
                            }
                            _ => Layer::Local,
                        };
                        let child_layer = if child.layer == Layer::Ephemeral
                            || (!child.is_dir() && child.nlink > 1)
                        {
                            child.layer.clone()
                        } else {
                            child_target.clone()
                        };
                        if child.is_dir() && counted(&inode.layer, &child_layer) {
                            subdirs += 1;
                        }
                        budget.mutations(3)?;
                        if names::nfc(&name).is_some() {
                            budget.mutations(3)?;
                        }
                        RelayerBudget::reserve(&mut dirents, 1)?;
                        dirents.push(RelayerDirentPlan {
                            dir: ino,
                            name,
                            dirent,
                            layer: dirent_layer(&inode.layer, &child_layer),
                        });
                        RelayerBudget::reserve(&mut stack, 1)?;
                        stack.push((dirent.ino, child_target, child_path, false));
                    }
                    if !more {
                        break;
                    }
                }
                inode.nlink = 2 + subdirs;
            }
            if old_layer != inode.layer {
                budget.mutations(3)?;
            } else if old_nlink != inode.nlink {
                budget.mutations(2)?;
            }
            RelayerBudget::reserve(&mut nodes, 1)?;
            nodes.push(RelayerNodePlan {
                ino,
                old_layer,
                old_nlink,
                inode,
                own_keys,
                dirents,
            });
        }
        Ok(RelayerPlan { nodes })
    }

    fn uncounted_subdirs(&self, ino: Ino, i: &Inode) -> u32 {
        if !i.is_dir() || map_of(&i.layer) != Map::Shared {
            return 0;
        }
        let lo = key::dirents(ino);
        let hi = key::dirents(ino + 1);
        let count = |m: &BTreeMap<Vec<u8>, Entry>| {
            m.range(lo.clone()..hi.clone())
                .filter(|(_, e)| matches!(e, Entry::Dirent(d) if d.kind == Kind::Dir))
                .count() as u32
        };
        count(&self.local) + count(&self.eph)
    }

    fn replay(&mut self, c: &Ctx, recs: Vec<Rec>) -> Result<()> {
        validate_replay(&recs)?;
        let mut candidate = State::new(self.epoch);
        candidate.replay_validated(c, recs)?;
        self.base = candidate.base;
        self.root = candidate.root;
        self.epoch = candidate.epoch;
        self.next_ino = candidate.next_ino;
        self.shared = candidate.shared;
        self.local = candidate.local;
        self.dirty = candidate.dirty;
        Ok(())
    }

    /// Replays into an unpublished candidate. The caller moves it into the
    /// mounted state only after every record and the resulting state passes
    /// semantic admission.
    fn replay_validated(&mut self, c: &Ctx, recs: Vec<Rec>) -> Result<()> {
        let mut max_ino = 0;
        let mut branch = None;
        for r in recs {
            match r {
                Rec::Header {
                    branch: header_branch,
                    base,
                    epoch,
                    ..
                } => {
                    branch = Some(header_branch);
                    self.base = base;
                    self.epoch = epoch;
                    self.load_replay_snapshot(c, base, None, None, None)?;
                }
                Rec::Put { local, key, val } => {
                    self.replay_put(c, local, key, val, &mut max_ino)?;
                }
                Rec::Dirty { ino, idx } => {
                    if !self.dirty.entry(ino).or_default().insert(idx) {
                        return Err(Error::corrupt("journal repeats a dirty block"));
                    }
                }
                Rec::Truncate { ino, from } => {
                    let Some(dirty) = self.dirty.get_mut(&ino) else {
                        return Err(Error::corrupt(
                            "journal truncates an inode with no dirty blocks",
                        ));
                    };
                    if dirty.range(from..).next().is_none() {
                        return Err(Error::corrupt(
                            "journal truncation does not remove a dirty block",
                        ));
                    }
                    dirty.retain(|&i| i < from);
                    if dirty.is_empty() {
                        self.dirty.remove(&ino);
                    }
                }
                Rec::Sealed { snapshot } => {
                    self.validate_replay_state(c)?;
                    let parent = self.base;
                    let epoch = self.epoch;
                    self.load_replay_snapshot(
                        c,
                        Some(snapshot),
                        Some(parent),
                        Some(epoch),
                        branch,
                    )?;
                    self.base = Some(snapshot);
                    self.shared.clear();
                    let local = &self.local;
                    self.dirty
                        .retain(|ino, _| local.contains_key(&key::inode(*ino)));
                }
                Rec::Epoch { epoch } => self.epoch = epoch,
                Rec::PutBatch { puts } => {
                    for put in puts {
                        self.replay_put(c, put.local, put.key, put.val, &mut max_ino)?;
                    }
                    // A batch is one complete live mutation, unlike the
                    // adjacent single puts emitted by older operations.
                    self.validate_replay_state(c)?;
                }
            }
        }
        self.dirty.retain(|_, d| !d.is_empty());
        self.next_ino = self.next_ino.max(
            max_ino
                .checked_add(1)
                .ok_or_else(|| Error::corrupt("journal inode counter overflow"))?,
        );
        self.validate_snapshot_allocator(c)?;
        self.validate_replay_state(c)?;
        Ok(())
    }

    fn replay_put(
        &mut self,
        c: &Ctx,
        local: bool,
        key: Vec<u8>,
        val: Option<Vec<u8>>,
        max_ino: &mut Ino,
    ) -> Result<()> {
        if key.first() == Some(&key::INODE) {
            *max_ino = (*max_ino).max(key::checked_ino(&key)?);
        }
        let val = val.map(|v| Entry::decode(&key, &v)).transpose()?;
        match (local, val) {
            (true, Some(v)) => {
                self.local.insert(key, v);
            }
            (true, None) => {
                if self.local.remove(&key).is_none() {
                    return Err(Error::corrupt("journal deletes a missing local entry"));
                }
            }
            (false, None) => {
                let shared_exists = match self.shared.get(&key) {
                    Some(value) => value.is_some(),
                    None => self.get_base(c, &key)?.is_some(),
                };
                if !shared_exists {
                    return Err(Error::corrupt("journal deletes a missing shared entry"));
                }
                self.shared.insert(key, None);
            }
            (false, Some(value)) => {
                self.shared.insert(key, Some(value));
            }
        }
        Ok(())
    }

    fn load_replay_snapshot(
        &mut self,
        c: &Ctx,
        snapshot: Option<SnapshotId>,
        expected_parent: Option<Option<SnapshotId>>,
        expected_epoch: Option<u64>,
        expected_branch: Option<Uuid>,
    ) -> Result<()> {
        let Some(snapshot) = snapshot else {
            self.root = EMPTY_ROOT;
            self.next_ino = ROOT_INO + 1;
            return Ok(());
        };
        let (object, body) = c
            .open_snapshot(&snapshot)
            .map_err(|error| Error::corrupt(format!("journal snapshot {snapshot}: {error}")))?;
        if expected_parent.is_some_and(|parent| object.header.parent != parent)
            || expected_epoch.is_some_and(|epoch| object.header.epoch != epoch)
        {
            return Err(Error::corrupt("journal seal has an impossible ancestry"));
        }
        if body.org != c.org
            || body.lineage != c.lineage
            || expected_branch.is_some_and(|branch| body.branch != Some(branch))
            || !(ROOT_INO + 1..=EXHAUSTED_NEXT_INO).contains(&body.next_ino)
        {
            return Err(Error::corrupt(
                "journal snapshot does not match the mounted lineage",
            ));
        }
        self.root = body.root.to_child();
        self.next_ino = body.next_ino;
        Ok(())
    }

    /// Checks the snapshot base without allocating from inode values. Journal
    /// replay separately raises `next_ino` past every inode record it saw,
    /// including records for inodes that were later deleted.
    fn validate_snapshot_allocator(&self, c: &Ctx) -> Result<()> {
        if !(ROOT_INO + 1..=EXHAUSTED_NEXT_INO).contains(&self.next_ino) {
            return Err(Error::corrupt("snapshot inode counter is out of range"));
        }
        if self.root == EMPTY_ROOT {
            return Ok(());
        }
        tree::range(c, &self.root, &[key::INODE], |key_bytes, value| {
            if key_bytes.first() != Some(&key::INODE) {
                return Ok(false);
            }
            let ino = key::checked_ino(key_bytes)?;
            if !(ROOT_INO..=MAX_INO).contains(&ino) || ino >= self.next_ino {
                return Err(Error::corrupt(
                    "snapshot inode is outside its allocator range",
                ));
            }
            if !matches!(Entry::decode(key_bytes, value)?, Entry::Inode(_)) {
                return Err(Error::corrupt("snapshot inode key has another record"));
            }
            Ok(true)
        })
    }

    fn validate_replay_state(&self, c: &Ctx) -> Result<()> {
        if self.base.is_none()
            && self.shared.is_empty()
            && self.local.is_empty()
            && self.dirty.is_empty()
        {
            // A brand-new journal receives its root inode immediately after
            // replay, once the journal object is attached to the state.
            return Ok(());
        }

        let root = self
            .inode(c, ROOT_INO)
            .map_err(|error| Error::corrupt(format!("invalid replay root inode: {error}")))?;
        if root.kind != Kind::Dir || root.parent != ROOT_INO || !root.name.is_empty() {
            return Err(Error::corrupt("invalid replay root inode"));
        }

        for (key, entry) in self.overlay(Bound::Unbounded) {
            let Some(entry) = entry else { continue };
            let map = if self.local.contains_key(key) {
                Map::Local
            } else {
                Map::Shared
            };
            self.validate_replay_entry(c, key, entry, map)?;
        }
        self.validate_replay_paths(c)?;
        for (&ino, blocks) in &self.dirty {
            // An unlinked-but-open file's inode is ephemeral, never
            // journaled, but its dirty blocks were: the mount drops them.
            let inode = match self.inode(c, ino) {
                Ok(inode) => inode,
                Err(Error::Fs(Errno::NoEnt)) => continue,
                Err(error) => return Err(Error::corrupt(format!("dirty inode {ino}: {error}"))),
            };
            if inode.kind != Kind::File {
                return Err(Error::corrupt("dirty blocks belong to a non-file inode"));
            }
            let block_count = blocks_for(inode.size);
            if blocks.iter().any(|idx| *idx >= block_count) {
                return Err(Error::corrupt("dirty block lies beyond the file size"));
            }
        }
        Ok(())
    }

    fn validate_replay_paths(&self, c: &Ctx) -> Result<()> {
        const MAX_PATH_STEPS: usize = 4 << 20;

        let mut paths = HashMap::new();
        paths
            .try_reserve(
                self.shared
                    .len()
                    .checked_add(self.local.len())
                    .and_then(|entries| entries.checked_add(4096))
                    .ok_or(Errno::TooBig)?,
            )
            .map_err(|_| Error::Other("cannot allocate bounded replay path validation".into()))?;
        paths.insert(ROOT_INO, Some((0usize, 0usize)));
        let mut steps = 0usize;
        for (key, entry) in self.overlay(Bound::Unbounded) {
            let Some(Entry::Inode(inode)) = entry else {
                continue;
            };
            if inode.kind != Kind::Dir {
                continue;
            }
            let start = key::checked_ino(key)?;
            if paths.get(&start).is_some_and(Option::is_some) {
                continue;
            }

            let mut chain = Vec::new();
            let mut current = start;
            let (mut depth, mut path_bytes) = loop {
                steps = steps.checked_add(1).ok_or(Errno::TooBig)?;
                if steps > MAX_PATH_STEPS {
                    return Err(Error::corrupt(
                        "journal path validation exceeds its work limit",
                    ));
                }
                match paths.get(&current) {
                    Some(Some(metrics)) => break *metrics,
                    Some(None) => return Err(Error::corrupt("directory parents loop")),
                    None => {}
                }
                paths.try_reserve(1).map_err(|_| {
                    Error::Other("cannot allocate bounded replay path validation".into())
                })?;
                paths.insert(current, None);
                let inode = self.inode(c, current).map_err(|error| {
                    Error::corrupt(format!("directory ancestry is unavailable: {error}"))
                })?;
                if !inode.is_dir() {
                    return Err(Error::corrupt("directory parent is not a directory"));
                }
                chain.try_reserve(1).map_err(|_| {
                    Error::Other("cannot allocate bounded replay path validation".into())
                })?;
                chain.push((current, inode.name.len()));
                current = inode.parent;
            };

            for (ino, name_len) in chain.into_iter().rev() {
                depth = depth.checked_add(1).ok_or(Errno::TooBig)?;
                if depth >= 4096 {
                    return Err(Error::corrupt(
                        "directory path exceeds the live depth limit",
                    ));
                }
                path_bytes = path_bytes
                    .checked_add(usize::from(path_bytes != 0))
                    .and_then(|bytes| bytes.checked_add(name_len))
                    .ok_or(Errno::TooBig)?;
                if path_bytes > RELAYER_MAX_PATH_BYTES {
                    return Err(Error::corrupt("directory path exceeds the live size limit"));
                }
                paths.insert(ino, Some((depth, path_bytes)));
            }
        }
        Ok(())
    }

    fn validate_replay_entry(&self, c: &Ctx, key: &[u8], entry: &Entry, map: Map) -> Result<()> {
        let owner = key::checked_ino(key)?;
        let expected_map = match entry {
            Entry::Inode(inode) => {
                if inode.kind == Kind::Dir && owner != ROOT_INO {
                    let parent = self.inode(c, inode.parent).map_err(|error| {
                        Error::corrupt(format!("directory parent is unavailable: {error}"))
                    })?;
                    if !parent.is_dir()
                        || !matches!(
                            self.dirent(c, inode.parent, &inode.name)?,
                            Some(dirent) if dirent.ino == owner && dirent.kind == Kind::Dir
                        )
                    {
                        return Err(Error::corrupt(
                            "directory path does not match its parent entry",
                        ));
                    }
                }
                map_of(&inode.layer)
            }
            Entry::Dirent(dirent) => {
                let parent = self
                    .inode(c, owner)
                    .map_err(|error| Error::corrupt(format!("dirent parent: {error}")))?;
                let child = self
                    .inode(c, dirent.ino)
                    .map_err(|error| Error::corrupt(format!("dirent target: {error}")))?;
                if !parent.is_dir() || child.kind != dirent.kind {
                    return Err(Error::corrupt("directory entry has an invalid target"));
                }
                map_of(&dirent_layer(&parent.layer, &child.layer))
            }
            Entry::Norm(canonical) => {
                let parent = self
                    .inode(c, owner)
                    .map_err(|error| Error::corrupt(format!("normalized-name parent: {error}")))?;
                let dirent = self
                    .dirent(c, owner, canonical)?
                    .ok_or_else(|| Error::corrupt("normalized name has no directory entry"))?;
                let child = self
                    .inode(c, dirent.ino)
                    .map_err(|error| Error::corrupt(format!("normalized-name target: {error}")))?;
                if !parent.is_dir() || child.kind != dirent.kind {
                    return Err(Error::corrupt("normalized name has an invalid target"));
                }
                map_of(&dirent_layer(&parent.layer, &child.layer))
            }
            Entry::Xattr(_) => {
                let inode = self
                    .inode(c, owner)
                    .map_err(|error| Error::corrupt(format!("xattr inode: {error}")))?;
                if names::xattr_stripped_from_snapshots(key::rest(key))
                    && map_of(&inode.layer) == Map::Shared
                {
                    return Err(Error::corrupt("ephemeral xattr was persisted"));
                }
                map_of(&inode.layer)
            }
            Entry::Block(block) => {
                let inode = self
                    .inode(c, owner)
                    .map_err(|error| Error::corrupt(format!("block inode: {error}")))?;
                let index = key::block_index(key);
                if inode.kind != Kind::File
                    || inode.data != Data::External
                    || index >= blocks_for(inode.size)
                    || (!self.is_dirty(owner, index)
                        && u64::from(block.len) != block_len(inode.size, index) as u64)
                {
                    return Err(Error::corrupt("external block does not match its inode"));
                }
                map_of(&inode.layer)
            }
        };
        if expected_map != map || map == Map::Eph {
            return Err(Error::corrupt(
                "metadata entry is stored in the wrong layer",
            ));
        }
        Ok(())
    }

    /// Records holding exactly the live state, streamed into compaction.
    pub fn dump(&self, header: Rec) -> impl Iterator<Item = Rec> + '_ {
        let local = self.local.iter().map(|(k, v)| Rec::Put {
            local: true,
            key: k.clone(),
            val: Some(v.encode()),
        });
        let shared = self.shared.iter().map(|(k, v)| Rec::Put {
            local: false,
            key: k.clone(),
            val: v.as_ref().map(Entry::encode),
        });
        let dirty = self.dirty.iter().flat_map(|(ino, blocks)| {
            blocks.iter().map(|idx| Rec::Dirty {
                ino: *ino,
                idx: *idx,
            })
        });
        std::iter::once(header)
            .chain(local)
            .chain(shared)
            .chain(dirty)
    }
}

pub struct Volume {
    pub(crate) c: Ctx,
    pub(crate) state: RwLock<State>,
    pub(crate) branch: Option<Uuid>,
    pub(crate) pack_size: PackSize,
    pub(crate) compact_at: u64,
    pub(crate) touched: Mutex<HashSet<Ino>>,
    /// Mutation admission is always the outermost volume lock. Mutations hold
    /// it shared from their writable check through journal commit. State
    /// transitions and durability cuts hold it exclusively, which closes
    /// admission and drains every mutation that passed the check.
    pub(crate) admission: RwLock<()>,
    paused: AtomicBool,
    pub(crate) read_only: AtomicBool,
    pub(crate) journal_fenced: AtomicBool,
    /// An in-place data write failed and its old bytes could not be restored
    /// durably. No later boundary may publish metadata that references the
    /// uncertain backing file.
    pub(crate) data_fenced: AtomicBool,
    reads: Mutex<HashMap<Ino, u64>>,
    owner: Owner,
    prefetch: Vec<Ino>,
    #[cfg(test)]
    mutation_hooks: Mutex<HashMap<MutationAdmissionPhase, Box<dyn FnOnce() + Send>>>,
}

struct MutationAdmission<'a> {
    _gate: RwLockReadGuard<'a, ()>,
}

#[cfg(test)]
#[derive(Clone, Copy, Debug, Hash, PartialEq, Eq)]
enum MutationAdmissionPhase {
    BeforeGate,
    GateHeld,
    Admitted,
    StateHeld,
}

impl Volume {
    pub fn mount(o: VolumeOptions) -> Result<Self> {
        let store = Store::open(
            &o.state_dir,
            o.org,
            o.remote,
            o.locations,
            o.cache.disk_bytes,
        )?;
        let (branch, epoch) = match o.mode {
            Mode::ReadWrite { branch, epoch } => {
                if o.keys.chunk.is_none() {
                    return Err(Error::Key(
                        "a read-write mount needs the org chunk key".into(),
                    ));
                }
                (Some(branch), epoch)
            }
            Mode::ReadOnly => {
                if o.base.is_none() {
                    return Err(Error::Other("a read-only mount needs a snapshot".into()));
                }
                (None, 0)
            }
        };
        let vol_dir = branch.map(|b| o.state_dir.join("volumes").join(b.to_string()));
        let data = vol_dir
            .as_ref()
            .map(|d| DataFiles::new(&o.state_dir, d.join("data")))
            .transpose()?;
        let node_cap = (o.cache.memory_bytes / 4 / 4096).max(64);
        let c = Ctx {
            org: o.org,
            lineage: o.lineage,
            store,
            keys: o.keys,
            nodes: Mutex::new(LruCache::new(
                std::num::NonZeroUsize::new(node_cap).unwrap(),
            )),
            blocks: Mutex::new(BlockCache {
                lru: LruCache::unbounded(),
                bytes: 0,
                cap: o.cache.memory_bytes * 3 / 4,
            }),
            data,
        };

        let mut prefetch = Vec::new();
        let fresh = |c: &Ctx, prefetch: &mut Vec<Ino>| -> Result<State> {
            let mut st = State::new(epoch);
            st.base = o.base;
            if let Some(b) = o.base {
                let (_, body) = c.open_snapshot(&b)?;
                st.root = body.root.to_child();
                st.next_ino = body.next_ino;
                *prefetch = body.prefetch;
            }
            Ok(st)
        };

        let mut st = None;
        if let (Some(dir), Some(branch)) = (&vol_dir, branch) {
            let header = Journal::header(o.org, o.lineage, branch, o.base, epoch);
            let (j, recs) = Journal::open_volume(dir, &header)?;
            let header_only = recs.len() == 1;
            let ok = matches!(&recs[0], Rec::Header { org, lineage, branch: b, .. }
                if *org == o.org && *lineage == o.lineage && *b == branch);
            let mut s = State::new(epoch);
            if ok {
                s.replay(&c, recs)?;
            }
            if ok && s.base == o.base {
                s.journal = Some(Mutex::new(j));
                if s.journal
                    .as_ref()
                    .is_some_and(|journal| journal.lock().recovery_rewrite_needed())
                {
                    let recovery_header =
                        Journal::header(o.org, o.lineage, branch, s.base, s.epoch);
                    let records = s.dump(recovery_header);
                    s.journal
                        .as_ref()
                        .expect("the journal was just installed")
                        .lock()
                        .rewrite(records)?;
                }
                if s.epoch != epoch {
                    s.log(Rec::Epoch { epoch });
                    s.epoch = epoch;
                    s.commit_journal()?;
                }
                if header_only && s.base.is_none() {
                    s.init_root();
                    s.commit_journal()?;
                }
                st = Some(s);
            } else {
                tracing::warn!(branch = %branch, "local state is for another head; starting from the snapshot");
            }
            let mut s = match st {
                Some(s) => s,
                None => {
                    if let Some(d) = &c.data {
                        for ino in d.list()? {
                            d.remove(ino)?;
                        }
                    }
                    let mut s = fresh(&c, &mut prefetch)?;
                    s.journal = Some(Mutex::new(Journal::create(
                        &dir.join("journal.v2"),
                        &header,
                    )?));
                    if o.base.is_none() {
                        s.init_root();
                        s.commit_journal()?;
                    }
                    s
                }
            };
            // Data that the journal doesn't vouch for is garbage.
            let d = c.data()?;
            let mut gone = Vec::new();
            for ino in s.dirty.keys() {
                if s.inode(&c, *ino).is_err() {
                    gone.push(*ino);
                }
            }
            for ino in gone {
                s.truncate_dirty(ino, 0);
            }
            for ino in d.list()? {
                if !s.dirty.contains_key(&ino) {
                    d.remove(ino)?;
                }
            }
            if let Some(j) = &s.journal {
                j.lock().sync()?;
            }
            st = Some(s);
        } else {
            st = Some(fresh(&c, &mut prefetch)?);
        }
        Ok(Self {
            c,
            state: RwLock::new(st.unwrap()),
            branch,
            pack_size: o.pack_size,
            compact_at: o.compact_journal_at,
            touched: Mutex::new(HashSet::new()),
            admission: RwLock::new(()),
            paused: AtomicBool::new(false),
            read_only: AtomicBool::new(false),
            journal_fenced: AtomicBool::new(false),
            data_fenced: AtomicBool::new(false),
            reads: Mutex::new(HashMap::new()),
            owner: o.owner,
            prefetch,
            #[cfg(test)]
            mutation_hooks: Mutex::new(HashMap::new()),
        })
    }

    /// The head a runner's local state for `branch` is at (its last local
    /// seal, or the snapshot it was mounted from), so `dwfsd` can tell
    /// whether to resume it after a restart.
    pub fn local_head(state_dir: &Path, branch: Uuid) -> Result<Option<SnapshotId>> {
        let dir = state_dir.join("volumes").join(branch.to_string());
        let Some((_, recs)) = Journal::open_volume_read_only(&dir)? else {
            return Ok(None);
        };
        let mut head = None;
        for r in recs {
            match r {
                Rec::Header { base, .. } => head = base,
                Rec::Sealed { snapshot } => head = Some(snapshot),
                _ => {}
            }
        }
        Ok(head)
    }

    pub fn base(&self) -> Option<SnapshotId> {
        self.state.read().base
    }

    pub(crate) fn data_files(&self) -> Result<&DataFiles> {
        self.c.data()
    }

    pub fn epoch(&self) -> u64 {
        self.state.read().epoch
    }

    pub fn branch(&self) -> Option<Uuid> {
        self.branch
    }

    pub fn store(&self) -> &Arc<Store> {
        &self.c.store
    }

    /// Inodes the snapshot's writer touched last: fetch these first (§13.7).
    pub fn prefetch_hints(&self) -> &[Ino] {
        &self.prefetch
    }

    /// Fetches hinted data into the caches. Warm-up is only a performance
    /// optimization: a stopped report never changes snapshot trust or mount
    /// state. External sparse files are scanned by stored extents, not by
    /// their implied logical block count.
    pub fn warm(&self, inodes: &[Ino]) -> Result<WarmReport> {
        static NEVER_CANCEL: AtomicBool = AtomicBool::new(false);
        self.warm_with(inodes, WarmLimits::default(), &NEVER_CANCEL)
    }

    pub fn warm_with(
        &self,
        inodes: &[Ino],
        limits: WarmLimits,
        cancelled: &AtomicBool,
    ) -> Result<WarmReport> {
        const PAGE: usize = 64;

        let started = Instant::now();
        let mut report = WarmReport {
            stop: WarmStop::Complete,
            items: 0,
            blocks: 0,
            bytes: 0,
        };
        let stopped = |report: &WarmReport| {
            if cancelled.load(Ordering::Relaxed) {
                Some(WarmStop::Cancelled)
            } else if started.elapsed() >= limits.max_duration {
                Some(WarmStop::TimeLimit)
            } else if report.items >= limits.max_items {
                Some(WarmStop::ItemLimit)
            } else {
                None
            }
        };
        let warm_refs = |refs: &[BlockRef], report: &mut WarmReport| -> Result<Option<WarmStop>> {
            let mut allowed = Vec::new();
            allowed
                .try_reserve(refs.len().min(PAGE))
                .map_err(|_| Error::Other("cannot allocate bounded warm-up batch".into()))?;
            for &block in refs {
                if cancelled.load(Ordering::Relaxed) {
                    return Ok(Some(WarmStop::Cancelled));
                }
                if started.elapsed() >= limits.max_duration {
                    return Ok(Some(WarmStop::TimeLimit));
                }
                if report.blocks >= limits.max_blocks {
                    return Ok(Some(WarmStop::BlockLimit));
                }
                let bytes = report
                    .bytes
                    .checked_add(u64::from(block.len))
                    .ok_or_else(|| Error::corrupt("warm-up byte count overflows"))?;
                if bytes > limits.max_bytes {
                    return Ok(Some(WarmStop::ByteLimit));
                }
                report.blocks += 1;
                report.bytes = bytes;
                allowed.push(block);
            }
            self.prefetch_refs(&allowed);
            for block in allowed {
                if cancelled.load(Ordering::Relaxed) {
                    return Ok(Some(WarmStop::Cancelled));
                }
                if started.elapsed() >= limits.max_duration {
                    return Ok(Some(WarmStop::TimeLimit));
                }
                self.c.block(&block)?;
            }
            Ok(None)
        };

        for &ino in inodes {
            if let Some(stop) = stopped(&report) {
                report.stop = stop;
                return Ok(report);
            }
            report.items += 1;
            let inode = {
                let state = self.state.read();
                match state.inode(&self.c, ino) {
                    Ok(inode) => inode,
                    Err(Error::Fs(Errno::NoEnt)) => continue,
                    Err(error) => return Err(error),
                }
            };
            match inode.data {
                Data::Inline(_) => {}
                Data::Blocks(blocks) => {
                    let refs: Vec<_> = blocks.into_iter().flatten().collect();
                    if let Some(stop) = warm_refs(&refs, &mut report)? {
                        report.stop = stop;
                        return Ok(report);
                    }
                }
                Data::External => {
                    let prefix = key::blocks(ino);
                    let mut after = None;
                    loop {
                        let page =
                            self.state
                                .read()
                                .scan(&self.c, &prefix, after.as_deref(), PAGE)?;
                        if page.is_empty() {
                            break;
                        }
                        let more = page.len() == PAGE;
                        let mut refs = Vec::new();
                        refs.try_reserve(page.len()).map_err(|_| {
                            Error::Other("cannot allocate bounded warm-up batch".into())
                        })?;
                        for (entry_key, entry) in page {
                            after = Some(key::rest(&entry_key).to_vec());
                            match entry {
                                Entry::Block(block) => refs.push(block),
                                _ => {
                                    return Err(Error::corrupt(
                                        "external block key has another record",
                                    ));
                                }
                            }
                        }
                        if let Some(stop) = warm_refs(&refs, &mut report)? {
                            report.stop = stop;
                            return Ok(report);
                        }
                        if !more {
                            break;
                        }
                    }
                }
            }
        }
        Ok(report)
    }

    /// NFS and FUSE file handles: `{lineage_hash, ino, generation}` (§13.15).
    pub fn file_handle(&self, a: &Attr) -> [u8; 24] {
        let mut h = [0u8; 24];
        h[..8].copy_from_slice(&self.c.keys.meta.lineage_tag);
        h[8..16].copy_from_slice(&a.ino.to_be_bytes());
        h[16..].copy_from_slice(&a.generation.to_be_bytes());
        h
    }

    /// Resolves a file handle; a handle from another lineage or an inode
    /// that's gone or was reused is stale (`ENOENT`; NFS answers `STALE`).
    pub fn from_handle(&self, h: &[u8]) -> Result<Attr> {
        if h.len() != 24 || h[..8] != self.c.keys.meta.lineage_tag {
            return Err(Errno::NoEnt.into());
        }
        let ino = Ino::from_be_bytes(h[8..16].try_into().unwrap());
        let a = self.getattr(ino)?;
        if a.generation.to_be_bytes() != h[16..] {
            return Err(Errno::NoEnt.into());
        }
        Ok(a)
    }

    /// Stops or resumes writes (`EROFS`), e.g. while a lease can't be
    /// renewed (§13.7 `pause_after`). A successful pause drains mutations
    /// admitted before its linearization point. Resume never clears a
    /// permanent read-only transition or a journal fence.
    pub fn set_paused(&self, paused: bool) -> Result<()> {
        let _gate = self.admission.write();
        if !paused {
            if self.branch.is_none() || self.read_only.load(Ordering::SeqCst) {
                return Err(Errno::ReadOnly.into());
            }
            let state = self.state.read();
            if let Err(error) = state.journal_status() {
                self.journal_fenced.store(true, Ordering::SeqCst);
                return Err(error);
            }
            if self.journal_fenced.load(Ordering::SeqCst) {
                return Err(Error::Other("the volume journal is fenced".into()));
            }
            self.check_data_fence()?;
        }
        self.paused.store(paused, Ordering::SeqCst);
        Ok(())
    }

    /// Permanently closes mutation admission, for a revoked or handed-off
    /// read-write lease. Every mutation admitted before this call has
    /// finished when it returns.
    pub fn set_read_only(&self) {
        let _gate = self.admission.write();
        self.read_only.store(true, Ordering::SeqCst);
        self.paused.store(true, Ordering::SeqCst);
    }

    pub fn is_read_only(&self) -> bool {
        self.branch.is_none()
            || self.paused.load(Ordering::SeqCst)
            || self.read_only.load(Ordering::SeqCst)
            || self.journal_fenced.load(Ordering::SeqCst)
            || self.data_fenced.load(Ordering::SeqCst)
    }

    fn check_preflight_rw(&self) -> Result<()> {
        if self.branch.is_none()
            || self.paused.load(Ordering::SeqCst)
            || self.read_only.load(Ordering::SeqCst)
        {
            return Err(Errno::ReadOnly.into());
        }
        self.check_data_fence()?;
        Ok(())
    }

    pub(crate) fn check_data_fence(&self) -> Result<()> {
        if self.data_fenced.load(Ordering::SeqCst) {
            return Err(Error::Other(
                "the volume has an unreconciled data mutation".into(),
            ));
        }
        Ok(())
    }

    fn mutation_admission(&self) -> Result<MutationAdmission<'_>> {
        #[cfg(test)]
        self.run_mutation_hook(MutationAdmissionPhase::BeforeGate);

        let gate = self.admission.read();
        #[cfg(test)]
        self.run_mutation_hook(MutationAdmissionPhase::GateHeld);

        if self.branch.is_none()
            || self.paused.load(Ordering::SeqCst)
            || self.read_only.load(Ordering::SeqCst)
        {
            return Err(Errno::ReadOnly.into());
        }
        let state = self.state.read();
        if let Err(error) = state.journal_status() {
            self.journal_fenced.store(true, Ordering::SeqCst);
            return Err(error);
        }
        if self.journal_fenced.load(Ordering::SeqCst) {
            return Err(Error::Other("the volume journal is fenced".into()));
        }
        self.check_data_fence()?;
        drop(state);

        #[cfg(test)]
        self.run_mutation_hook(MutationAdmissionPhase::Admitted);
        Ok(MutationAdmission { _gate: gate })
    }

    /// Takes the mutation lock and checks the journal fence before exposing
    /// mutable state. Journal failures are recorded while this same lock is
    /// held, so this is the linearization point for every journaled mutation.
    fn mutation_state(&self) -> Result<RwLockWriteGuard<'_, State>> {
        let state = self.state.write();
        #[cfg(test)]
        self.run_mutation_hook(MutationAdmissionPhase::StateHeld);
        if self.read_only.load(Ordering::SeqCst) {
            return Err(Errno::ReadOnly.into());
        }
        if let Err(error) = state.journal_status() {
            self.journal_fenced.store(true, Ordering::SeqCst);
            return Err(error);
        }
        if self.journal_fenced.load(Ordering::SeqCst) {
            return Err(Error::Other("the volume journal is fenced".into()));
        }
        self.check_data_fence()?;
        Ok(state)
    }

    fn commit_mutation(&self, state: &State) -> Result<()> {
        match state.commit_journal() {
            Ok(()) => Ok(()),
            Err(error) => {
                self.journal_fenced.store(true, Ordering::SeqCst);
                Err(error)
            }
        }
    }

    fn run_mutation<T>(&self, operation: impl FnOnce() -> Result<T>) -> Result<T> {
        let admission = self.mutation_admission()?;
        let result = operation();
        if matches!(result, Err(Error::Corrupt(_))) {
            // A shared admission cannot upgrade in place. Release it, then
            // close the gate exclusively. Writers that enter before the
            // exclusive acquisition are ordered before the fence and drain;
            // the corruption error does not return until all of them finish.
            drop(admission);
            let _gate = self.admission.write();
            self.read_only.store(true, Ordering::SeqCst);
        }
        result
    }

    #[cfg(test)]
    fn before_next_mutation_lock(&self, hook: impl FnOnce() + Send + 'static) {
        self.on_next_mutation_phase(MutationAdmissionPhase::BeforeGate, hook);
    }

    #[cfg(test)]
    fn on_next_mutation_phase(
        &self,
        phase: MutationAdmissionPhase,
        hook: impl FnOnce() + Send + 'static,
    ) {
        assert!(
            self.mutation_hooks
                .lock()
                .insert(phase, Box::new(hook))
                .is_none(),
            "a mutation admission hook is already installed for {phase:?}"
        );
    }

    #[cfg(test)]
    fn run_mutation_hook(&self, phase: MutationAdmissionPhase) {
        let hook = self.mutation_hooks.lock().remove(&phase);
        if let Some(hook) = hook {
            hook();
        }
    }

    fn attr(&self, st: &State, ino: Ino, i: &Inode) -> Attr {
        Attr {
            ino,
            kind: i.kind,
            perm: i.mode,
            nlink: i.nlink + st.uncounted_subdirs(ino, i),
            size: i.size,
            blocks: i.size.div_ceil(512),
            mtime: i.mtime,
            ctime: i.ctime,
            btime: i.btime,
            generation: i.generation,
            uid: self.owner.uid,
            gid: self.owner.gid,
            layer: i.layer.clone(),
        }
    }

    pub fn getattr(&self, ino: Ino) -> Result<Attr> {
        let st = self.state.read();
        let i = st.inode(&self.c, ino)?;
        Ok(self.attr(&st, ino, &i))
    }

    /// Byte-exact first, then through the normalization index (§13.4).
    pub fn lookup(&self, parent: Ino, name: &[u8]) -> Result<Attr> {
        if name.len() > NAME_MAX {
            return Err(Errno::NameTooLong.into());
        }
        let st = self.state.read();
        let c = &self.c;
        if !st.inode(c, parent)?.is_dir() {
            return Err(Errno::NotDir.into());
        }
        let d = match st.dirent(c, parent, name)? {
            Some(d) => d,
            None => {
                let n = names::nfc(name).ok_or(Errno::NoEnt)?;
                let canon = match st.get(c, &key::norm(parent, &n))? {
                    Some(Entry::Norm(canon)) => canon,
                    _ => n,
                };
                st.dirent(c, parent, &canon)?.ok_or(Errno::NoEnt)?
            }
        };
        let i = st.inode(c, d.ino)?;
        Ok(self.attr(&st, d.ino, &i))
    }

    /// A directory's parent (the root's is itself), for `..`.
    pub fn parent(&self, dir: Ino) -> Result<Ino> {
        let st = self.state.read();
        let i = st.inode(&self.c, dir)?;
        if !i.is_dir() {
            return Err(Errno::NotDir.into());
        }
        Ok(i.parent)
    }

    /// Up to `limit` entries after `after` (a name cursor that stays valid
    /// across changes), without `.` and `..`, in byte order.
    pub fn readdir(&self, dir: Ino, after: Option<&[u8]>, limit: usize) -> Result<Vec<DirEntry>> {
        let st = self.state.read();
        if !st.inode(&self.c, dir)?.is_dir() {
            return Err(Errno::NotDir.into());
        }
        Ok(st
            .scan(&self.c, &key::dirents(dir), after, limit)?
            .into_iter()
            .filter_map(|(k, e)| match e {
                Entry::Dirent(d) => Some(DirEntry {
                    name: key::rest(&k).to_vec(),
                    ino: d.ino,
                    kind: d.kind,
                }),
                _ => None,
            })
            .collect())
    }

    fn prefetch_refs(&self, refs: &[BlockRef]) {
        let mut by_pack: HashMap<_, Vec<_>> = HashMap::new();
        for r in refs {
            if let Some(h) = r.hint {
                by_pack.entry(h.pack).or_default().push((
                    EntryId::block(r.id),
                    h.offset,
                    r.ciphertext_len(),
                ));
            }
        }
        for (p, entries) in by_pack {
            if let Err(e) = self.c.store.prefetch_range(p, &entries) {
                tracing::debug!(%e, "read-ahead failed");
            }
        }
    }

    pub fn read(&self, ino: Ino, off: u64, size: u32) -> Result<Vec<u8>> {
        let c = &self.c;
        let (mut out, refs, ahead, end) = {
            let st = self.state.read();
            let i = st.inode(c, ino)?;
            match i.kind {
                Kind::File => {}
                Kind::Dir => return Err(Errno::IsDir.into()),
                _ => return Err(Errno::Inval.into()),
            }
            let end = (off + size as u64).min(i.size);
            if off >= end {
                return Ok(Vec::new());
            }
            let mut out = vec![0u8; (end - off) as usize];
            let mut refs = Vec::new();
            let last = (end - 1) / BLOCK_SIZE;
            for idx in off / BLOCK_SIZE..=last {
                let bs = idx * BLOCK_SIZE;
                let (s, e) = (off.max(bs), end.min(bs + BLOCK_SIZE));
                let dst = (s - off) as usize..(e - off) as usize;
                match st.src(c, ino, &i, idx)? {
                    Src::Dirty => c.data()?.read(ino, s, &mut out[dst])?,
                    Src::Inline(b) => {
                        let from = (s - bs) as usize;
                        let to = ((e - bs) as usize).min(b.len());
                        if from < to {
                            out[dst.start..dst.start + to - from].copy_from_slice(&b[from..to]);
                        }
                    }
                    Src::Ref(r) => refs.push((dst.start, (s - bs) as usize, (e - s) as usize, r)),
                    Src::Hole => {}
                }
            }
            let mut ahead = Vec::new();
            if self.reads.lock().get(&ino) == Some(&off) {
                for idx in last + 1..(last + 1 + READ_AHEAD_BLOCKS).min(blocks_for(i.size)) {
                    if let Src::Ref(r) = st.src(c, ino, &i, idx)? {
                        ahead.push(r);
                    }
                }
            }
            (out, refs, ahead, end)
        };
        if refs.len() + ahead.len() > 1 {
            let mut all: Vec<BlockRef> = refs.iter().map(|r| r.3).collect();
            all.extend(ahead);
            self.prefetch_refs(&all);
        }
        for (at, from, len, r) in refs {
            let b = c.block(&r)?;
            let to = (from + len).min(b.len());
            if from < to {
                out[at..at + to - from].copy_from_slice(&b[from..to]);
            }
        }
        self.reads.lock().insert(ino, end);
        self.touched.lock().insert(ino);
        Ok(out)
    }

    /// Fetches blocks a write or truncate will need, before taking the
    /// write lock, so remote reads don't stall other operations.
    fn warm_edges(&self, ino: Ino, idxs: &[u64]) -> Result<()> {
        let refs: Vec<BlockRef> = {
            let st = self.state.read();
            let i = st.inode(&self.c, ino)?;
            let mut v = Vec::new();
            for &idx in idxs {
                if let Src::Ref(r) = st.src(&self.c, ino, &i, idx)? {
                    v.push(r);
                }
            }
            v
        };
        for r in refs {
            self.c.block(&r)?;
        }
        Ok(())
    }

    pub fn write(&self, ino: Ino, off: u64, data: &[u8]) -> Result<u32> {
        self.check_preflight_rw()?;
        if data.is_empty() {
            return Ok(0);
        }
        let end = off
            .checked_add(data.len() as u64)
            .ok_or(Errno::FileTooBig)?;
        if end > MAX_FILE_SIZE {
            return Err(Errno::FileTooBig.into());
        }
        let (first, last) = (off / BLOCK_SIZE, (end - 1) / BLOCK_SIZE);
        self.warm_edges(ino, &[first, last])?;
        self.run_mutation(|| {
            let c = &self.c;
            let mut st = self.mutation_state()?;
            let mut i = st.inode(c, ino)?;
            match i.kind {
                Kind::File => {}
                Kind::Dir => return Err(Errno::IsDir.into()),
                _ => return Err(Errno::Inval.into()),
            }
            let inline = matches!(&i.data, Data::Inline(_));
            let mut prepared = BTreeSet::new();
            if inline && first > 0 && i.size > 0 && st.prepare_dirty(c, ino, &i, 0, (0, 0))? {
                prepared.insert(0);
            }
            for idx in first..=last {
                if st.prepare_dirty(c, ino, &i, idx, (off, end))? {
                    prepared.insert(idx);
                }
            }

            // Existing dirty blocks are authoritative in the old journal
            // state. Save only the overwritten portions of those blocks so a
            // short or failed host write can be reconciled before we return.
            let d = c.data()?;
            let mut undo = Vec::new();
            for idx in first..=last {
                if !st.is_dirty(ino, idx) {
                    continue;
                }
                let bs = idx * BLOCK_SIZE;
                let start = off.max(bs);
                let stop = end.min(bs + BLOCK_SIZE);
                let len = usize::try_from(stop - start).map_err(|_| Errno::TooBig)?;
                let mut bytes = Vec::new();
                bytes.try_reserve_exact(len).map_err(|_| Errno::TooBig)?;
                bytes.resize(len, 0);
                d.read(ino, start, &mut bytes)?;
                undo.try_reserve(1).map_err(|_| Errno::TooBig)?;
                undo.push((start, bytes));
            }
            if let Err(write_error) = d.write(ino, off, data) {
                if let Err(restore_error) = d.restore_and_sync(ino, &undo) {
                    self.data_fenced.store(true, Ordering::SeqCst);
                    let mut message = format!(
                        "data write failed: {write_error}; restoring the old bytes failed: \
                         {restore_error}"
                    );
                    if let Err(fence_error) = d.fence() {
                        message.push_str(&format!(
                            "; persisting the mutation fence also failed: {fence_error}"
                        ));
                    }
                    return Err(Error::Other(message));
                }
                return Err(write_error);
            }
            for idx in prepared {
                st.mark_dirty(ino, idx);
            }
            if inline {
                i.data = Data::Blocks(Vec::new());
            }
            let now = now_ns();
            i.size = i.size.max(end);
            i.mtime = now;
            i.ctime = now;
            st.put_inode(ino, i);
            st.touched(ino);
            let journal_status = self.commit_mutation(&st);
            drop(st);
            self.touched.lock().insert(ino);
            journal_status?;
            Ok(data.len() as u32)
        })
    }

    pub fn setattr(&self, ino: Ino, s: SetAttr) -> Result<Attr> {
        self.check_preflight_rw()?;
        if s.uid.is_some_and(|u| u != self.owner.uid) || s.gid.is_some_and(|g| g != self.owner.gid)
        {
            return Err(Errno::Perm.into());
        }
        if let Some(size) = s.size {
            if size > MAX_FILE_SIZE {
                return Err(Errno::FileTooBig.into());
            }
            self.warm_edges(ino, &[size / BLOCK_SIZE])?;
        }
        self.run_mutation(|| self.setattr_admitted(ino, s))
    }

    fn setattr_admitted(&self, ino: Ino, s: SetAttr) -> Result<Attr> {
        let c = &self.c;
        let mut st = self.mutation_state()?;
        let mut i = st.inode(c, ino)?;
        let now = now_ns();
        if let Some(m) = s.mode {
            i.mode = m & 0o777;
        }
        if let Some(size) = s.size {
            match i.kind {
                Kind::File => {}
                Kind::Dir => return Err(Errno::IsDir.into()),
                _ => return Err(Errno::Inval.into()),
            }
            if size != i.size {
                st.truncate(c, ino, &mut i, size)?;
                i.mtime = now;
                st.touched(ino);
            }
        }
        if let Some(t) = s.mtime {
            i.mtime = t;
        }
        i.ctime = now;
        st.put_inode(ino, i.clone());
        let attr = self.attr(&st, ino, &i);
        self.commit_mutation(&st)?;
        Ok(attr)
    }

    fn new_inode(
        st: &State,
        kind: Kind,
        mode: u16,
        layer: Layer,
        parent: Ino,
        name: &[u8],
    ) -> Inode {
        let now = now_ns();
        let dir = kind == Kind::Dir;
        Inode {
            kind,
            mode: mode & 0o777,
            nlink: if dir { 2 } else { 1 },
            size: 0,
            mtime: now,
            ctime: now,
            btime: now,
            generation: st.epoch,
            layer,
            parent: if dir { parent } else { 0 },
            name: if dir { name.to_vec() } else { Vec::new() },
            data: Data::Inline(Vec::new()),
        }
    }

    fn insert(
        &self,
        parent: Ino,
        name: &[u8],
        kind: Kind,
        mode: u16,
        target: Option<&[u8]>,
    ) -> Result<Attr> {
        self.run_mutation(|| self.insert_admitted(parent, name, kind, mode, target))
    }

    fn insert_admitted(
        &self,
        parent: Ino,
        name: &[u8],
        kind: Kind,
        mode: u16,
        target: Option<&[u8]>,
    ) -> Result<Attr> {
        names::validate(name)?;
        let c = &self.c;
        let mut st = self.mutation_state()?;
        let mut dir = st.inode(c, parent)?;
        if !dir.is_dir() {
            return Err(Errno::NotDir.into());
        }
        if dir.layer == Layer::Ephemeral {
            return Err(Errno::NoEnt.into());
        }
        if st.dirent(c, parent, name)?.is_some() {
            return Err(Errno::Exist.into());
        }
        st.name_free(c, parent, name, None)?;
        let layer = st.layer_for(c, parent, &dir, name, kind)?;
        let ino = st.alloc()?;
        let mut i = Self::new_inode(&st, kind, mode, layer, parent, name);
        if let Some(t) = target {
            i.size = t.len() as u64;
            i.data = Data::Inline(t.to_vec());
        }
        st.put_inode(ino, i.clone());
        st.add_dirent(parent, &dir.layer, name, Dirent { ino, kind }, &i.layer);
        if kind == Kind::Dir && counted(&dir.layer, &i.layer) {
            dir.nlink += 1;
        }
        dir.mtime = i.mtime;
        dir.ctime = i.mtime;
        st.put_inode(parent, dir);
        st.touched(ino);
        let attr = self.attr(&st, ino, &i);
        self.commit_mutation(&st)?;
        Ok(attr)
    }

    /// Creates a file, directory, FIFO or socket. Device nodes are the
    /// frontend's `EPERM`; symlinks use [`Self::symlink`].
    pub fn create(&self, parent: Ino, name: &[u8], kind: Kind, mode: u16) -> Result<Attr> {
        if kind == Kind::Symlink {
            return Err(Errno::Inval.into());
        }
        self.insert(parent, name, kind, mode, None)
    }

    /// Symlink targets are stored as bytes and never resolved (§13.4).
    pub fn symlink(&self, parent: Ino, name: &[u8], target: &[u8]) -> Result<Attr> {
        if target.is_empty() {
            return Err(Errno::NoEnt.into());
        }
        if target.len() > SYMLINK_MAX {
            return Err(Errno::NameTooLong.into());
        }
        self.insert(parent, name, Kind::Symlink, 0o777, Some(target))
    }

    pub fn readlink(&self, ino: Ino) -> Result<Vec<u8>> {
        let st = self.state.read();
        let i = st.inode(&self.c, ino)?;
        match (i.kind, i.data) {
            (Kind::Symlink, Data::Inline(t)) => Ok(t),
            _ => Err(Errno::Inval.into()),
        }
    }

    /// Hardlinks never cross layers (`EXDEV`), so every link of an inode is
    /// in its snapshot or none is.
    pub fn link(&self, ino: Ino, parent: Ino, name: &[u8]) -> Result<Attr> {
        self.run_mutation(|| self.link_admitted(ino, parent, name))
    }

    fn link_admitted(&self, ino: Ino, parent: Ino, name: &[u8]) -> Result<Attr> {
        names::validate(name)?;
        let c = &self.c;
        let mut st = self.mutation_state()?;
        let mut i = st.inode(c, ino)?;
        if i.is_dir() {
            return Err(Errno::Perm.into());
        }
        if i.nlink == 0 {
            return Err(Errno::NoEnt.into());
        }
        let mut dir = st.inode(c, parent)?;
        if !dir.is_dir() {
            return Err(Errno::NotDir.into());
        }
        if st.dirent(c, parent, name)?.is_some() {
            return Err(Errno::Exist.into());
        }
        st.name_free(c, parent, name, None)?;
        if st.layer_for(c, parent, &dir, name, i.kind)? != i.layer {
            return Err(Errno::CrossDev.into());
        }
        let now = now_ns();
        i.nlink += 1;
        i.ctime = now;
        st.put_inode(ino, i.clone());
        st.add_dirent(
            parent,
            &dir.layer,
            name,
            Dirent { ino, kind: i.kind },
            &i.layer,
        );
        dir.mtime = now;
        dir.ctime = now;
        st.put_inode(parent, dir);
        let attr = self.attr(&st, ino, &i);
        self.commit_mutation(&st)?;
        Ok(attr)
    }

    fn touch_dir(st: &mut State, c: &Ctx, dir: Ino, nlink: i32) -> Result<()> {
        let mut d = st.inode(c, dir)?;
        let now = now_ns();
        d.mtime = now;
        d.ctime = now;
        d.nlink = (d.nlink as i64 + nlink as i64).max(0) as u32;
        st.put_inode(dir, d);
        Ok(())
    }

    pub fn unlink(&self, parent: Ino, name: &[u8]) -> Result<()> {
        self.run_mutation(|| self.unlink_admitted(parent, name))
    }

    fn unlink_admitted(&self, parent: Ino, name: &[u8]) -> Result<()> {
        let c = &self.c;
        let mut st = self.mutation_state()?;
        if !st.inode(c, parent)?.is_dir() {
            return Err(Errno::NotDir.into());
        }
        let d = st.dirent(c, parent, name)?.ok_or(Errno::NoEnt)?;
        let i = st.inode(c, d.ino)?;
        if i.is_dir() {
            return Err(Errno::IsDir.into());
        }
        if i.nlink <= 1 && st.open.get(&d.ino).copied().unwrap_or(0) == 0 {
            st.reserve_data_removal()?;
        }
        st.remove_dirent(c, parent, name)?;
        st.drop_link(c, d.ino, i)?;
        Self::touch_dir(&mut st, c, parent, 0)?;
        self.commit_mutation(&st)
    }

    pub fn rmdir(&self, parent: Ino, name: &[u8]) -> Result<()> {
        self.run_mutation(|| self.rmdir_admitted(parent, name))
    }

    fn rmdir_admitted(&self, parent: Ino, name: &[u8]) -> Result<()> {
        let c = &self.c;
        let mut st = self.mutation_state()?;
        let d = st.dirent(c, parent, name)?.ok_or(Errno::NoEnt)?;
        let i = st.inode(c, d.ino)?;
        if !i.is_dir() {
            return Err(Errno::NotDir.into());
        }
        if !st.scan(c, &key::dirents(d.ino), None, 1)?.is_empty() {
            return Err(Errno::NotEmpty.into());
        }
        let dir = st.inode(c, parent)?;
        st.remove_dirent(c, parent, name)?;
        st.purge(c, d.ino, i.generation)?;
        Self::touch_dir(&mut st, c, parent, -(counted(&dir.layer, &i.layer) as i32))?;
        self.commit_mutation(&st)
    }

    /// Renaming between layers moves the inode (and a directory's subtree)
    /// to the new path's layer (§13.5).
    pub fn rename(&self, p1: Ino, n1: &[u8], p2: Ino, n2: &[u8], flags: RenameFlags) -> Result<()> {
        self.run_mutation(|| self.rename_admitted(p1, n1, p2, n2, flags))
    }

    fn rename_admitted(
        &self,
        p1: Ino,
        n1: &[u8],
        p2: Ino,
        n2: &[u8],
        flags: RenameFlags,
    ) -> Result<()> {
        names::validate(n1)?;
        names::validate(n2)?;
        if flags.exchange && flags.noreplace {
            return Err(Errno::Inval.into());
        }
        if flags.exchange {
            return self.rename_exchange(p1, n1, p2, n2);
        }
        let c = &self.c;
        let mut st = self.mutation_state()?;
        let d = st.dirent(c, p1, n1)?.ok_or(Errno::NoEnt)?;
        let src = st.inode(c, d.ino)?;
        let old_layer = src.layer.clone();
        let dir1_layer = st.inode(c, p1)?.layer;
        let dir2 = st.inode(c, p2)?;
        if !dir2.is_dir() {
            return Err(Errno::NotDir.into());
        }
        if p1 == p2 && n1 == n2 {
            return Ok(());
        }
        if src.is_dir() {
            let mut x = p2;
            for _ in 0..4096 {
                if x == d.ino {
                    return Err(Errno::Inval.into());
                }
                if x == ROOT_INO {
                    break;
                }
                x = st.inode(c, x)?.parent;
            }
        }
        let existing = st.dirent(c, p2, n2)?;
        if let Some(e) = existing {
            if flags.noreplace {
                return Err(Errno::Exist.into());
            }
            if e.ino == d.ino {
                return Ok(());
            }
            let dst = st.inode(c, e.ino)?;
            if src.is_dir() {
                if !dst.is_dir() {
                    return Err(Errno::NotDir.into());
                }
                if !st.scan(c, &key::dirents(e.ino), None, 1)?.is_empty() {
                    return Err(Errno::NotEmpty.into());
                }
            } else if dst.is_dir() {
                return Err(Errno::IsDir.into());
            }
        } else {
            st.name_free(c, p2, n2, Some(d.ino))?;
        }
        let target = if src.layer == Layer::Ephemeral {
            Layer::Ephemeral
        } else {
            st.layer_for(c, p2, &dir2, n2, src.kind)?
        };
        if target != src.layer && !src.is_dir() && src.nlink > 1 {
            return Err(Errno::CrossDev.into());
        }
        let relayer_plan = if target != src.layer {
            let path = Self::child_path(&st, c, p2, n2)?;
            let mut budget = RelayerBudget::default();
            Some(st.plan_relayer(c, d.ino, target, path, &mut budget)?)
        } else {
            None
        };
        if let Some(e) = existing {
            let dst = st.inode(c, e.ino)?;
            if !dst.is_dir() && dst.nlink <= 1 && st.open.get(&e.ino).copied().unwrap_or(0) == 0 {
                st.reserve_data_removal()?;
            }
        }
        if let Some(e) = existing {
            let dst = st.inode(c, e.ino)?;
            st.remove_dirent(c, p2, n2)?;
            if dst.is_dir() {
                st.purge(c, e.ino, dst.generation)?;
                Self::touch_dir(&mut st, c, p2, -(counted(&dir2.layer, &dst.layer) as i32))?;
            } else {
                st.drop_link(c, e.ino, dst)?;
            }
        }
        st.remove_dirent(c, p1, n1)?;
        if let Some(plan) = relayer_plan {
            plan.apply(&mut st);
        }
        let mut src = st.inode(c, d.ino)?;
        if src.is_dir() {
            src.parent = p2;
            src.name = n2.to_vec();
        }
        src.ctime = now_ns();
        st.put_inode(d.ino, src.clone());
        let dir2 = st.inode(c, p2)?;
        st.add_dirent(
            p2,
            &dir2.layer,
            n2,
            Dirent {
                ino: d.ino,
                kind: src.kind,
            },
            &src.layer,
        );
        if src.is_dir() {
            Self::touch_dir(&mut st, c, p1, -(counted(&dir1_layer, &old_layer) as i32))?;
            Self::touch_dir(&mut st, c, p2, counted(&dir2.layer, &src.layer) as i32)?;
        } else {
            Self::touch_dir(&mut st, c, p1, 0)?;
            if p1 != p2 {
                Self::touch_dir(&mut st, c, p2, 0)?;
            }
        }
        self.commit_mutation(&st)
    }

    /// Atomically swaps two existing directory entries. All lookups and
    /// relayer planning finish before the first mutation. The state write lock
    /// is the in-memory commit boundary, and one journal frame is the replay
    /// commit boundary.
    fn rename_exchange(&self, p1: Ino, n1: &[u8], p2: Ino, n2: &[u8]) -> Result<()> {
        let c = &self.c;
        let mut st = self.mutation_state()?;
        let mut dir1 = st.inode(c, p1)?;
        if !dir1.is_dir() {
            return Err(Errno::NotDir.into());
        }
        let mut dir2 = if p1 == p2 {
            dir1.clone()
        } else {
            let dir = st.inode(c, p2)?;
            if !dir.is_dir() {
                return Err(Errno::NotDir.into());
            }
            dir
        };
        let left = st.dirent(c, p1, n1)?.ok_or(Errno::NoEnt)?;
        let right = st.dirent(c, p2, n2)?.ok_or(Errno::NoEnt)?;
        if (p1 == p2 && n1 == n2) || left.ino == right.ino {
            return Ok(());
        }

        let src = st.inode(c, left.ino)?;
        let dst = st.inode(c, right.ino)?;
        if src.is_dir() && Self::parent_is_inside(&st, c, p2, left.ino)? {
            return Err(Errno::Inval.into());
        }
        if dst.is_dir() && Self::parent_is_inside(&st, c, p1, right.ino)? {
            return Err(Errno::Inval.into());
        }

        let src_target = if src.layer == Layer::Ephemeral {
            Layer::Ephemeral
        } else {
            st.layer_for(c, p2, &dir2, n2, src.kind)?
        };
        let dst_target = if dst.layer == Layer::Ephemeral {
            Layer::Ephemeral
        } else {
            st.layer_for(c, p1, &dir1, n1, dst.kind)?
        };
        if (src_target != src.layer && !src.is_dir() && src.nlink > 1)
            || (dst_target != dst.layer && !dst.is_dir() && dst.nlink > 1)
        {
            return Err(Errno::CrossDev.into());
        }

        let before_left = i32::from(src.is_dir() && counted(&dir1.layer, &src.layer));
        let after_left = i32::from(dst.is_dir() && counted(&dir1.layer, &dst_target));
        let before_right = i32::from(dst.is_dir() && counted(&dir2.layer, &dst.layer));
        let after_right = i32::from(src.is_dir() && counted(&dir2.layer, &src_target));
        let left_delta = after_left - before_left;
        let right_delta = after_right - before_right;
        let (dir1_nlink, dir2_nlink) = if p1 == p2 {
            (
                Self::adjust_nlink(dir1.nlink, left_delta + right_delta)?,
                None,
            )
        } else {
            let dir1_nlink = Self::adjust_nlink(dir1.nlink, left_delta)?;
            let dir2_nlink = Self::adjust_nlink(dir2.nlink, right_delta)?;
            (dir1_nlink, Some(dir2_nlink))
        };

        let src_path = Self::child_path(&st, c, p2, n2)?;
        let dst_path = Self::child_path(&st, c, p1, n1)?;
        let mut budget = RelayerBudget::default();
        let normalized_names =
            usize::from(names::nfc(n1).is_some()) + usize::from(names::nfc(n2).is_some());
        let fixed_mutations = if p1 == p2 { 12usize } else { 14usize }
            .checked_add(normalized_names.checked_mul(3).ok_or(Errno::TooBig)?)
            .ok_or(Errno::TooBig)?;
        budget.mutations(fixed_mutations)?;
        let src_plan = st.plan_relayer(c, left.ino, src_target, src_path, &mut budget)?;
        let dst_plan = st.plan_relayer(c, right.ino, dst_target, dst_path, &mut budget)?;
        let mut src_after = src_plan.top_inode().clone();
        let mut dst_after = dst_plan.top_inode().clone();
        let left_norm = Self::matching_norm_key(&st, c, p1, n1)?;
        let right_norm = Self::matching_norm_key(&st, c, p2, n2)?;

        let now = now_ns();
        if src_after.is_dir() {
            src_after.parent = p2;
            src_after.name = n2.to_vec();
        }
        if dst_after.is_dir() {
            dst_after.parent = p1;
            dst_after.name = n1.to_vec();
        }
        src_after.ctime = now;
        dst_after.ctime = now;

        dir1.nlink = dir1_nlink;
        dir1.mtime = now;
        dir1.ctime = now;
        if let Some(nlink) = dir2_nlink {
            dir2.nlink = nlink;
            dir2.mtime = now;
            dir2.ctime = now;
        }

        let batch_size = {
            let mut batch = JournalBatchPreflight::new(&st);
            batch.del(&key::dirent(p1, n1))?;
            if let Some(key) = &left_norm {
                batch.del(key)?;
            }
            batch.del(&key::dirent(p2, n2))?;
            if let Some(key) = &right_norm {
                batch.del(key)?;
            }
            src_plan.preflight(&mut batch)?;
            dst_plan.preflight(&mut batch)?;
            batch.put_inode(left.ino, &src_after)?;
            batch.put_inode(right.ino, &dst_after)?;
            batch.add_dirent(
                p1,
                &dir1.layer,
                n1,
                Dirent {
                    ino: right.ino,
                    kind: dst_after.kind,
                },
                &dst_after.layer,
            )?;
            batch.add_dirent(
                p2,
                &dir2.layer,
                n2,
                Dirent {
                    ino: left.ino,
                    kind: src_after.kind,
                },
                &src_after.layer,
            )?;
            batch.put_inode(p1, &dir1)?;
            if p1 != p2 {
                batch.put_inode(p2, &dir2)?;
            }
            batch.finish()
        };
        st.begin_journal_batch(batch_size)?;
        st.del(&key::dirent(p1, n1));
        if let Some(key) = left_norm {
            st.del(&key);
        }
        st.del(&key::dirent(p2, n2));
        if let Some(key) = right_norm {
            st.del(&key);
        }
        src_plan.apply(&mut st);
        dst_plan.apply(&mut st);
        st.put_inode(left.ino, src_after.clone());
        st.put_inode(right.ino, dst_after.clone());
        st.add_dirent(
            p1,
            &dir1.layer,
            n1,
            Dirent {
                ino: right.ino,
                kind: dst_after.kind,
            },
            &dst_after.layer,
        );
        st.add_dirent(
            p2,
            &dir2.layer,
            n2,
            Dirent {
                ino: left.ino,
                kind: src_after.kind,
            },
            &src_after.layer,
        );
        st.put_inode(p1, dir1);
        if p1 != p2 {
            st.put_inode(p2, dir2);
        }
        st.commit_journal_batch();
        self.commit_mutation(&st)
    }

    fn parent_is_inside(st: &State, c: &Ctx, mut parent: Ino, dir: Ino) -> Result<bool> {
        for _ in 0..4096 {
            if parent == dir {
                return Ok(true);
            }
            if parent == ROOT_INO {
                return Ok(false);
            }
            parent = st.inode(c, parent)?.parent;
        }
        Err(Error::corrupt("directory parents loop"))
    }

    fn child_path(st: &State, c: &Ctx, parent: Ino, name: &[u8]) -> Result<Vec<u8>> {
        let mut path = st.path_of(c, parent)?;
        if !path.is_empty() {
            path.push(b'/');
        }
        path.extend_from_slice(name);
        Ok(path)
    }

    fn matching_norm_key(st: &State, c: &Ctx, dir: Ino, name: &[u8]) -> Result<Option<Vec<u8>>> {
        let Some(normalized) = names::nfc(name) else {
            return Ok(None);
        };
        let key = key::norm(dir, &normalized);
        Ok(matches!(st.get(c, &key)?, Some(Entry::Norm(canon)) if canon == name).then_some(key))
    }

    fn adjust_nlink(nlink: u32, delta: i32) -> Result<u32> {
        nlink.checked_add_signed(delta).ok_or_else(|| {
            if delta < 0 {
                Error::corrupt("directory link count underflow")
            } else {
                Errno::TooManyLinks.into()
            }
        })
    }

    pub fn getxattr(&self, ino: Ino, name: &[u8]) -> Result<Vec<u8>> {
        let st = self.state.read();
        st.inode(&self.c, ino)?;
        match st.get(&self.c, &key::xattr(ino, name))? {
            Some(Entry::Xattr(v)) => Ok(v),
            _ => Err(Errno::NoAttr.into()),
        }
    }

    pub fn listxattr(&self, ino: Ino) -> Result<Vec<Vec<u8>>> {
        let st = self.state.read();
        st.inode(&self.c, ino)?;
        Ok(st
            .scan(&self.c, &key::xattrs(ino), None, usize::MAX)?
            .into_iter()
            .map(|(k, _)| key::rest(&k).to_vec())
            .collect())
    }

    /// Canonical (macOS-style) names; values up to 64 KiB (`E2BIG`).
    /// Quarantine and provenance xattrs live only on the live mount.
    pub fn setxattr(&self, ino: Ino, name: &[u8], value: &[u8], how: XattrSet) -> Result<()> {
        self.run_mutation(|| self.setxattr_admitted(ino, name, value, how))
    }

    fn setxattr_admitted(&self, ino: Ino, name: &[u8], value: &[u8], how: XattrSet) -> Result<()> {
        if name.is_empty() || name.len() > NAME_MAX {
            return Err(Errno::Range.into());
        }
        if value.len() > XATTR_VALUE_MAX {
            return Err(Errno::TooBig.into());
        }
        let c = &self.c;
        let mut st = self.mutation_state()?;
        let mut i = st.inode(c, ino)?;
        let k = key::xattr(ino, name);
        let exists = st.get(c, &k)?.is_some();
        match how {
            XattrSet::Create if exists => return Err(Errno::Exist.into()),
            XattrSet::Replace if !exists => return Err(Errno::NoAttr.into()),
            _ => {}
        }
        let layer = if names::xattr_stripped_from_snapshots(name) && i.layer.is_shared() {
            Layer::Ephemeral
        } else {
            i.layer.clone()
        };
        st.set(k, Entry::Xattr(value.to_vec()), &layer);
        i.ctime = now_ns();
        st.put_inode(ino, i);
        self.commit_mutation(&st)
    }

    pub fn removexattr(&self, ino: Ino, name: &[u8]) -> Result<()> {
        self.run_mutation(|| self.removexattr_admitted(ino, name))
    }

    fn removexattr_admitted(&self, ino: Ino, name: &[u8]) -> Result<()> {
        let c = &self.c;
        let mut st = self.mutation_state()?;
        let mut i = st.inode(c, ino)?;
        let k = key::xattr(ino, name);
        if st.get(c, &k)?.is_none() {
            return Err(Errno::NoAttr.into());
        }
        st.del(&k);
        i.ctime = now_ns();
        st.put_inode(ino, i);
        self.commit_mutation(&st)
    }

    /// Counts an open file handle: an unlinked file stays readable until
    /// its last [`Self::release`].
    pub fn open(&self, ino: Ino) -> Result<()> {
        let mut st = self.state.write();
        st.inode(&self.c, ino)?;
        *st.open.entry(ino).or_default() += 1;
        Ok(())
    }

    pub fn release(&self, ino: Ino) -> Result<()> {
        self.run_mutation(|| self.release_admitted(ino))
    }

    fn release_admitted(&self, ino: Ino) -> Result<()> {
        let c = &self.c;
        let mut st = self.mutation_state()?;
        if st.open.get(&ino).copied() == Some(1)
            && let Ok(i) = st.inode(c, ino)
            && i.nlink == 0
        {
            st.reserve_data_removal()?;
        }
        let Some(n) = st.open.get_mut(&ino) else {
            return Ok(());
        };
        *n -= 1;
        if *n == 0 {
            st.open.remove(&ino);
            if let Ok(i) = st.inode(c, ino)
                && i.nlink == 0
            {
                st.purge(c, ino, i.generation)?;
            }
        }
        self.commit_mutation(&st)
    }

    /// `fsync` means locally durable (§13.6). The journal has one global
    /// durability boundary, so all data it may describe must become durable
    /// before that boundary, not only the requested inode's data.
    pub fn fsync(&self, ino: Ino) -> Result<()> {
        if self.branch.is_none() {
            return Ok(());
        }
        let _admission = self.admission.write();
        self.check_data_fence()?;
        // Mutators hold this lock while writing data and appending metadata.
        // Keep it through both durability boundaries so no journaled write can
        // appear after its data-file flush but before the journal flush.
        let mut st = self.state.write();
        // Validate the requested inode even when it has no dirty data. POSIX
        // fsync must not report success for a stale or invalid file handle.
        st.inode(&self.c, ino)?;
        self.c.data()?.sync_all()?;
        if let Some(j) = &st.journal
            && let Err(error) = j.lock().sync()
        {
            self.journal_fenced.store(true, Ordering::SeqCst);
            return Err(error);
        }
        self.journal_fenced.store(false, Ordering::SeqCst);
        st.pending_data_removals.mark_durable();
        self.finish_data_removals(&mut st)?;
        Ok(())
    }

    /// Makes everything written so far locally durable.
    pub fn sync(&self) -> Result<()> {
        if self.branch.is_none() {
            return Ok(());
        }
        let _admission = self.admission.write();
        self.check_data_fence()?;
        // See fsync(): state is the outer lock for data then journal order.
        let mut st = self.state.write();
        self.c.data()?.sync_all()?;
        if let Some(j) = &st.journal
            && let Err(error) = j.lock().sync()
        {
            self.journal_fenced.store(true, Ordering::SeqCst);
            return Err(error);
        }
        self.journal_fenced.store(false, Ordering::SeqCst);
        st.pending_data_removals.mark_durable();
        self.finish_data_removals(&mut st)?;
        Ok(())
    }

    pub(crate) fn finish_data_removals(&self, st: &mut State) -> Result<()> {
        Self::finish_data_removals_with(self.c.data.as_ref(), st)
    }

    fn finish_data_removals_with(data: Option<&DataFiles>, st: &mut State) -> Result<()> {
        let Some(data) = data else {
            st.pending_data_removals.clear();
            return Ok(());
        };
        let mut pending = std::mem::take(&mut st.pending_data_removals.entries);
        let mut retained = Vec::with_capacity(pending.capacity());
        let mut first_error = None;
        for removal in pending.drain(..) {
            if !removal.durable {
                retained.push(removal);
                continue;
            }
            match data.remove_prepared(&removal.target) {
                Ok(RemovalOutcome::Removed | RemovalOutcome::Stale) => {}
                Err(error) => {
                    retained.push(removal);
                    first_error.get_or_insert(error);
                }
            }
        }
        st.pending_data_removals.entries = retained;
        first_error.map_or(Ok(()), Err)
    }

    pub fn statfs(&self) -> StatFs {
        StatFs {
            block_size: BLOCK_SIZE as u32,
            blocks: 1 << 34,
            blocks_free: 1 << 33,
            files: 1 << 40,
            files_free: 1 << 39,
            name_max: NAME_MAX as u32,
        }
    }

    /// The changes between two snapshots of this lineage, as decoded tree
    /// entries in key order (O(changes), §13.3). For `Fs.Diff`, which runs on
    /// a runner under an RO lease (§13.11).
    pub fn diff_snapshots(
        &self,
        a: &SnapshotId,
        b: &SnapshotId,
        mut f: impl FnMut(&[u8], Option<Entry>, Option<Entry>) -> Result<()>,
    ) -> Result<()> {
        let root = |id: &SnapshotId| -> Result<ChildRef> {
            Ok(self.c.open_snapshot(id)?.1.root.to_child())
        };
        tree::diff(&self.c, &root(a)?, &root(b)?, |k, o, n| {
            f(
                k,
                o.map(|v| Entry::decode(k, v)).transpose()?,
                n.map(|v| Entry::decode(k, v)).transpose()?,
            )
        })
    }
}

impl Volume {
    /// Every node and every block reference reachable from a snapshot's
    /// root: what the ref manifests from the lineage's first snapshot add up
    /// to (§13.12). Needs the LMK; for checking GC marking and for tools.
    /// Verify every node and data block needed by this snapshot before accepting a peer handoff.
    pub fn materialize_snapshot(&self, id: &SnapshotId) -> Result<()> {
        let root = self.c.open_snapshot(id)?.1.root.to_child();
        tree::walk(&self.c, &root, &mut |_, n| {
            if n.level == 0 {
                for (k, v) in &n.entries {
                    let refs = match Entry::decode(k, v.bytes()?)? {
                        Entry::Block(b) => vec![b],
                        Entry::Inode(i) => match i.data {
                            Data::Blocks(l) => l.into_iter().flatten().collect(),
                            _ => Vec::new(),
                        },
                        _ => Vec::new(),
                    };
                    for b in refs {
                        self.c.block(&b)?;
                    }
                }
            }
            Ok(())
        })
    }

    pub fn snapshot_refs(
        &self,
        id: &SnapshotId,
    ) -> Result<(BTreeSet<NodeId>, BTreeMap<BlockId, i64>)> {
        let root = self.c.open_snapshot(id)?.1.root.to_child();
        let mut nodes = BTreeSet::new();
        let mut blocks = BTreeMap::new();
        tree::walk(&self.c, &root, &mut |r, n| {
            nodes.insert(r.id);
            if n.level == 0 {
                for (k, v) in &n.entries {
                    let refs = match Entry::decode(k, v.bytes()?)? {
                        Entry::Block(b) => vec![b],
                        Entry::Inode(i) => match i.data {
                            Data::Blocks(l) => l.into_iter().flatten().collect(),
                            _ => Vec::new(),
                        },
                        _ => Vec::new(),
                    };
                    for b in refs {
                        *blocks.entry(b.id).or_insert(0) += 1;
                    }
                }
            }
            Ok(())
        })?;
        Ok((nodes, blocks))
    }
}

#[derive(Clone, Copy, Debug)]
enum UnmountSyncStage {
    Data,
    Journal,
    DataRemoval,
}

impl Volume {
    fn sync_for_unmount(&mut self) -> Result<(), (UnmountSyncStage, Error)> {
        self.check_data_fence()
            .map_err(|error| (UnmountSyncStage::Data, error))?;
        if let Some(data) = &self.c.data {
            data.sync_all()
                .map_err(|error| (UnmountSyncStage::Data, error))?;
        }

        let data = self.c.data.as_ref();
        let st = self.state.get_mut();
        if let Some(j) = &st.journal {
            j.lock()
                .sync()
                .map_err(|error| (UnmountSyncStage::Journal, error))?;
        }
        st.pending_data_removals.mark_durable();
        Self::finish_data_removals_with(data, st)
            .map_err(|error| (UnmountSyncStage::DataRemoval, error))?;
        Ok(())
    }
}

/// A clean unmount makes everything durable; a crash keeps what was synced.
impl Drop for Volume {
    fn drop(&mut self) {
        if let Err((stage, error)) = self.sync_for_unmount() {
            let pending_data_removals = self.state.get_mut().pending_data_removals.len();
            match stage {
                UnmountSyncStage::Data => tracing::error!(
                    %error,
                    pending_data_removals,
                    journal_sync_skipped = true,
                    "data durability barrier failed at unmount; journal was not synced"
                ),
                UnmountSyncStage::Journal => tracing::error!(
                    %error,
                    pending_data_removals,
                    "journal durability barrier failed at unmount; data removals were not applied"
                ),
                UnmountSyncStage::DataRemoval => tracing::error!(
                    %error,
                    pending_data_removals,
                    "data removal failed at unmount; durable work remains retryable"
                ),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crypto::Key32;
    use crate::data::{PartialWriteFault, RemoveFault, RestoreWriteFault, SetLenFault};
    use crate::store::{DurabilityFault, DurabilityOp};

    struct TestMount {
        dir: tempfile::TempDir,
        org: Uuid,
        lineage: Uuid,
        branch: Uuid,
        lmk: Key32,
        ock: Key32,
    }

    impl TestMount {
        fn new() -> Self {
            Self {
                dir: tempfile::tempdir().unwrap(),
                org: Uuid::new_v4(),
                lineage: Uuid::new_v4(),
                branch: Uuid::new_v4(),
                lmk: Key32::generate(),
                ock: Key32::generate(),
            }
        }

        fn mount(&self) -> Volume {
            self.mount_with_compact_at(DEFAULT_COMPACT_AT)
        }

        fn mount_with_compact_at(&self, compact_journal_at: u64) -> Volume {
            self.mount_with_base_and_compact_at(None, compact_journal_at)
        }

        fn mount_with_base_and_compact_at(
            &self,
            base: Option<SnapshotId>,
            compact_journal_at: u64,
        ) -> Volume {
            self.try_mount_with_base_and_compact_at(base, compact_journal_at)
                .unwrap()
        }

        fn try_mount(&self) -> Result<Volume> {
            self.try_mount_with_base_and_compact_at(None, DEFAULT_COMPACT_AT)
        }

        fn try_mount_with_base_and_compact_at(
            &self,
            base: Option<SnapshotId>,
            compact_journal_at: u64,
        ) -> Result<Volume> {
            Volume::mount(VolumeOptions {
                state_dir: self.dir.path().to_owned(),
                org: self.org,
                lineage: self.lineage,
                mode: Mode::ReadWrite {
                    branch: self.branch,
                    epoch: 1,
                },
                base,
                keys: VolumeKeys::new(&self.lmk, Some(&self.ock)),
                remote: None,
                locations: None,
                pack_size: PackSize::default(),
                cache: CacheLimits::default(),
                owner: Owner::default(),
                compact_journal_at,
            })
        }

        fn try_mount_branch(&self, branch: Uuid, base: SnapshotId) -> Result<Volume> {
            Volume::mount(VolumeOptions {
                state_dir: self.dir.path().to_owned(),
                org: self.org,
                lineage: self.lineage,
                mode: Mode::ReadWrite { branch, epoch: 1 },
                base: Some(base),
                keys: VolumeKeys::new(&self.lmk, Some(&self.ock)),
                remote: None,
                locations: None,
                pack_size: PackSize::default(),
                cache: CacheLimits::default(),
                owner: Owner::default(),
                compact_journal_at: DEFAULT_COMPACT_AT,
            })
        }

        fn journal_path(&self) -> PathBuf {
            self.dir
                .path()
                .join("volumes")
                .join(self.branch.to_string())
                .join("journal.v2")
        }

        fn data_path(&self, ino: Ino) -> PathBuf {
            self.dir
                .path()
                .join("volumes")
                .join(self.branch.to_string())
                .join("data")
                .join(ino.to_string())
        }

        fn assert_replayed_file(&self, volume: &Volume, name: &[u8], bytes: &[u8]) {
            let attr = volume.lookup(ROOT_INO, name).unwrap();
            assert_eq!(attr.size, bytes.len() as u64);
            assert_eq!(volume.read(attr.ino, 0, bytes.len() as u32).unwrap(), bytes);
        }
    }

    struct ExchangeTree {
        parent: Ino,
        left: Ino,
        right: Ino,
    }

    fn exchange_tree(volume: &Volume) -> ExchangeTree {
        let left = volume
            .create(ROOT_INO, b"left", Kind::Dir, 0o755)
            .unwrap()
            .ino;
        volume.create(left, b"child", Kind::File, 0o644).unwrap();
        let parent = volume
            .create(ROOT_INO, b"parent", Kind::Dir, 0o755)
            .unwrap()
            .ino;
        let right = volume
            .create(parent, b"right", Kind::File, 0o600)
            .unwrap()
            .ino;
        ExchangeTree {
            parent,
            left,
            right,
        }
    }

    fn set_nlinks(volume: &Volume, values: &[(Ino, u32)]) {
        let mut state = volume.state.write();
        for &(ino, nlink) in values {
            let mut inode = state.inode(&volume.c, ino).unwrap();
            inode.nlink = nlink;
            state.put_inode(ino, inode);
        }
    }

    fn rewrite_inode(volume: &Volume, ino: Ino, rewrite: impl FnOnce(&mut Inode)) {
        let mut state = volume.state.write();
        let mut inode = state.inode(&volume.c, ino).unwrap();
        rewrite(&mut inode);
        state.put_inode(ino, inode);
    }

    type Metadata = (
        BTreeMap<Vec<u8>, Option<Entry>>,
        BTreeMap<Vec<u8>, Entry>,
        BTreeMap<Vec<u8>, Entry>,
    );

    fn metadata(volume: &Volume) -> Metadata {
        let state = volume.state.read();
        (state.shared.clone(), state.local.clone(), state.eph.clone())
    }

    type JournaledState = (
        Option<SnapshotId>,
        crate::tree::ChildRef,
        u64,
        Ino,
        Metadata,
        HashMap<Ino, BTreeSet<u64>>,
    );

    fn journaled_state(volume: &Volume) -> JournaledState {
        let state = volume.state.read();
        (
            state.base,
            state.root,
            state.epoch,
            state.next_ino,
            (state.shared.clone(), state.local.clone(), state.eph.clone()),
            state.dirty.clone(),
        )
    }

    const FRAME_REGION_SPLITS: [usize; 8] = [0, 1, 3, 4, 5, 7, 8, 9];

    fn fail_next_operation(volume: &Volume, split: usize) -> crate::journal::FailControl {
        volume
            .state
            .read()
            .journal
            .as_ref()
            .unwrap()
            .lock()
            .fail_writes_after(split)
    }

    fn journal_len(volume: &Volume) -> u64 {
        let state = volume.state.read();
        state.journal.as_ref().unwrap().lock().len()
    }

    fn block_next_mutation_at(
        volume: &Volume,
        phase: MutationAdmissionPhase,
    ) -> (
        std::sync::mpsc::Receiver<()>,
        std::sync::mpsc::SyncSender<()>,
    ) {
        let (blocked_tx, blocked_rx) = std::sync::mpsc::sync_channel(0);
        let (resume_tx, resume_rx) = std::sync::mpsc::sync_channel(0);
        volume.on_next_mutation_phase(phase, move || {
            blocked_tx.send(()).unwrap();
            resume_rx.recv().unwrap();
        });
        (blocked_rx, resume_tx)
    }

    #[derive(Clone, Copy)]
    enum TestReadOnlyTransition {
        Pause,
        Permanent,
    }

    fn race_read_only_transition(
        phase: MutationAdmissionPhase,
        transition: TestReadOnlyTransition,
    ) {
        let mount = TestMount::new();
        let volume = Arc::new(mount.mount());
        volume.sync().unwrap();
        let (blocked, resume) = block_next_mutation_at(&volume, phase);

        let writer_volume = Arc::clone(&volume);
        let writer = std::thread::spawn(move || {
            writer_volume.create(ROOT_INO, b"admitted", Kind::File, 0o600)
        });
        blocked
            .recv_timeout(std::time::Duration::from_secs(5))
            .unwrap();

        let (started_tx, started_rx) = std::sync::mpsc::sync_channel(0);
        let (closed_tx, closed_rx) = std::sync::mpsc::sync_channel(1);
        let transition_volume = Arc::clone(&volume);
        let closing = std::thread::spawn(move || {
            started_tx.send(()).unwrap();
            match transition {
                TestReadOnlyTransition::Pause => transition_volume.set_paused(true).unwrap(),
                TestReadOnlyTransition::Permanent => transition_volume.set_read_only(),
            }
            closed_tx.send(()).unwrap();
        });
        started_rx.recv().unwrap();

        if phase == MutationAdmissionPhase::BeforeGate {
            closed_rx
                .recv_timeout(std::time::Duration::from_secs(5))
                .expect("a writer before the gate cannot delay the transition");
        } else {
            assert!(
                closed_rx
                    .recv_timeout(std::time::Duration::from_millis(20))
                    .is_err(),
                "{phase:?} returned before its admitted writer drained"
            );
        }

        resume.send(()).unwrap();
        let writer_result = writer.join().unwrap();
        closing.join().unwrap();
        if phase == MutationAdmissionPhase::BeforeGate {
            assert!(matches!(writer_result, Err(Error::Fs(Errno::ReadOnly))));
            assert!(matches!(
                volume.lookup(ROOT_INO, b"admitted"),
                Err(Error::Fs(Errno::NoEnt))
            ));
        } else {
            writer_result.unwrap();
            assert!(volume.lookup(ROOT_INO, b"admitted").is_ok());
        }

        let closed_journal_len = journal_len(&volume);
        assert!(matches!(
            volume.create(ROOT_INO, b"after-close", Kind::File, 0o600),
            Err(Error::Fs(Errno::ReadOnly))
        ));
        assert_eq!(journal_len(&volume), closed_journal_len);
        assert!(matches!(
            volume.lookup(ROOT_INO, b"after-close"),
            Err(Error::Fs(Errno::NoEnt))
        ));

        match transition {
            TestReadOnlyTransition::Pause => {
                volume.set_paused(false).unwrap();
                volume
                    .create(ROOT_INO, b"after-resume", Kind::File, 0o600)
                    .unwrap();
            }
            TestReadOnlyTransition::Permanent => {
                assert!(matches!(
                    volume.set_paused(false),
                    Err(Error::Fs(Errno::ReadOnly))
                ));
            }
        }
    }

    const ADMISSION_RACE_REPETITIONS: usize = 16;

    #[test]
    fn pause_and_read_only_transitions_serialize_every_admission_phase() {
        let phases = [
            MutationAdmissionPhase::BeforeGate,
            MutationAdmissionPhase::GateHeld,
            MutationAdmissionPhase::Admitted,
            MutationAdmissionPhase::StateHeld,
        ];
        for _ in 0..ADMISSION_RACE_REPETITIONS {
            for phase in phases {
                race_read_only_transition(phase, TestReadOnlyTransition::Pause);
                race_read_only_transition(phase, TestReadOnlyTransition::Permanent);
            }
        }
    }

    fn race_journal_fence(phase: MutationAdmissionPhase) {
        let mount = TestMount::new();
        let volume = Arc::new(mount.mount());
        volume.sync().unwrap();
        volume
            .create(ROOT_INO, b"pending", Kind::File, 0o600)
            .unwrap();
        let control = fail_next_operation(&volume, 0);
        let (blocked, resume) = block_next_mutation_at(&volume, phase);

        let writer_volume = Arc::clone(&volume);
        let writer = std::thread::spawn(move || {
            writer_volume.create(ROOT_INO, b"admitted", Kind::File, 0o600)
        });
        blocked
            .recv_timeout(std::time::Duration::from_secs(5))
            .unwrap();

        let sync_volume = Arc::clone(&volume);
        let (sync_tx, sync_rx) = std::sync::mpsc::sync_channel(1);
        let syncing = std::thread::spawn(move || {
            sync_tx.send(sync_volume.sync()).unwrap();
        });

        let sync_result = if phase == MutationAdmissionPhase::BeforeGate {
            sync_rx
                .recv_timeout(std::time::Duration::from_secs(5))
                .expect("a writer before admission blocked the journal fence")
        } else {
            assert!(
                sync_rx
                    .recv_timeout(std::time::Duration::from_millis(20))
                    .is_err(),
                "{phase:?} did not hold admission through the mutation"
            );
            resume.send(()).unwrap();
            sync_rx
                .recv_timeout(std::time::Duration::from_secs(5))
                .expect("the journal fence did not run after the writer drained")
        };
        assert!(matches!(sync_result, Err(Error::Io(_))), "{sync_result:?}");
        syncing.join().unwrap();

        if phase == MutationAdmissionPhase::BeforeGate {
            resume.send(()).unwrap();
        }
        let writer_result = writer.join().unwrap();
        if phase == MutationAdmissionPhase::BeforeGate {
            assert!(
                writer_result.is_err(),
                "the queued mutation crossed the fence"
            );
            assert!(matches!(
                volume.lookup(ROOT_INO, b"admitted"),
                Err(Error::Fs(Errno::NoEnt))
            ));
        } else {
            writer_result.unwrap();
            assert!(volume.lookup(ROOT_INO, b"admitted").is_ok());
        }
        assert!(volume.is_read_only());

        let fenced_journal_len = journal_len(&volume);
        assert!(
            volume
                .create(ROOT_INO, b"after-fence", Kind::File, 0o600)
                .is_err()
        );
        assert_eq!(journal_len(&volume), fenced_journal_len);
        assert!(matches!(
            volume.lookup(ROOT_INO, b"after-fence"),
            Err(Error::Fs(Errno::NoEnt))
        ));

        control.recover();
        volume.sync().unwrap();
        assert!(!volume.is_read_only());
        volume
            .create(ROOT_INO, b"after-recovery", Kind::File, 0o600)
            .unwrap();
    }

    #[test]
    fn journal_fences_serialize_every_admission_phase() {
        let phases = [
            MutationAdmissionPhase::BeforeGate,
            MutationAdmissionPhase::GateHeld,
            MutationAdmissionPhase::Admitted,
            MutationAdmissionPhase::StateHeld,
        ];
        for _ in 0..ADMISSION_RACE_REPETITIONS {
            for phase in phases {
                race_journal_fence(phase);
            }
        }
    }

    #[test]
    fn corruption_fence_drains_admitted_writers_before_returning() {
        for _ in 0..ADMISSION_RACE_REPETITIONS {
            let mount = TestMount::new();
            let volume = Arc::new(mount.mount());
            let corrupt = volume
                .create(ROOT_INO, b"corrupt", Kind::File, 0o600)
                .unwrap();
            {
                let mut state = volume.state.write();
                state.shared.insert(
                    key::inode(corrupt.ino),
                    Some(Entry::Xattr(b"wrong record kind".to_vec())),
                );
            }

            let (blocked, resume) =
                block_next_mutation_at(&volume, MutationAdmissionPhase::StateHeld);
            let corrupt_volume = Arc::clone(&volume);
            let corrupting = std::thread::spawn(move || {
                corrupt_volume.setattr(
                    corrupt.ino,
                    SetAttr {
                        mode: Some(0o640),
                        ..SetAttr::default()
                    },
                )
            });
            blocked
                .recv_timeout(std::time::Duration::from_secs(5))
                .unwrap();

            let (gate_held_tx, gate_held_rx) = std::sync::mpsc::sync_channel(0);
            volume.on_next_mutation_phase(MutationAdmissionPhase::GateHeld, move || {
                gate_held_tx.send(()).unwrap();
            });
            let (writer_tx, writer_rx) = std::sync::mpsc::sync_channel(1);
            let writer_volume = Arc::clone(&volume);
            let writer = std::thread::spawn(move || {
                let result = writer_volume.create(ROOT_INO, b"drained", Kind::File, 0o600);
                writer_tx.send(()).unwrap();
                result
            });
            gate_held_rx
                .recv_timeout(std::time::Duration::from_secs(5))
                .unwrap();
            resume.send(()).unwrap();

            let corruption = corrupting.join().unwrap().unwrap_err();
            assert!(matches!(corruption, Error::Corrupt(_)), "{corruption}");
            writer_rx
                .try_recv()
                .expect("the corruption fence returned before an admitted writer drained");
            writer.join().unwrap().unwrap();
            assert!(volume.lookup(ROOT_INO, b"drained").is_ok());
            assert!(volume.is_read_only());

            let fenced_journal_len = journal_len(&volume);
            assert!(matches!(
                volume.create(ROOT_INO, b"after-corruption", Kind::File, 0o600),
                Err(Error::Fs(Errno::ReadOnly))
            ));
            assert_eq!(journal_len(&volume), fenced_journal_len);
        }
    }

    fn assert_local_file(volume: &Volume, name: &[u8], mode: u16, bytes: &[u8]) {
        let attr = volume.lookup(ROOT_INO, name).unwrap();
        assert_eq!(attr.perm, mode);
        assert_eq!(attr.size, bytes.len() as u64);
        assert_eq!(volume.read(attr.ino, 0, bytes.len() as u32).unwrap(), bytes);
    }

    #[test]
    fn new_volume_retries_ancestry_before_the_first_journal_barrier() {
        use DurabilityOp::{DirectorySync, FileSync};

        let mount = TestMount::new();

        // Store ancestry has four barriers. Fail during the separate nested
        // volume ancestry so the retry starts with every name already present.
        let fault = DurabilityFault::after(5);
        assert!(matches!(mount.try_mount(), Err(Error::Io(_))));
        assert_eq!(fault.operations(), vec![DirectorySync; 6]);
        drop(fault);

        let retry = DurabilityFault::after(usize::MAX);
        let volume = mount.mount();
        let operations = retry.operations();
        drop(retry);

        let first_journal_barrier = operations
            .iter()
            .position(|operation| *operation == FileSync)
            .expect("a new journal must reach a file durability boundary");
        assert_eq!(
            &operations[..first_journal_barrier],
            &[DirectorySync; 8],
            "store and volume ancestry must be durable before the journal: {operations:?}"
        );

        drop(volume);
    }

    #[test]
    fn drop_skips_journal_after_data_file_sync_failure() {
        use DurabilityOp::FileSync;

        let mount = TestMount::new();
        let volume = mount.mount();
        volume.sync().unwrap();
        let file = volume
            .create(ROOT_INO, b"unsynced", Kind::File, 0o600)
            .unwrap();
        volume.write(file.ino, 0, b"data").unwrap();

        let fault = DurabilityFault::after(0);
        drop(volume);
        assert_eq!(fault.operations(), vec![FileSync]);
    }

    #[test]
    fn drop_data_failure_does_not_abort_unwinding() {
        use DurabilityOp::FileSync;

        let mount = TestMount::new();
        let volume = mount.mount();
        volume.sync().unwrap();
        let file = volume
            .create(ROOT_INO, b"unsynced", Kind::File, 0o600)
            .unwrap();
        volume.write(file.ino, 0, b"data").unwrap();

        let fault = DurabilityFault::after(0);
        let unwind = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
            let _volume = volume;
            panic!("drop the volume while unwinding");
        }));
        assert!(unwind.is_err());
        assert_eq!(fault.operations(), vec![FileSync]);
    }

    #[test]
    fn drop_skips_journal_after_data_directory_sync_failure() {
        use DurabilityOp::{DirectorySync, FileSync};

        let mount = TestMount::new();
        let volume = mount.mount();
        volume.sync().unwrap();
        let file = volume
            .create(ROOT_INO, b"new-name", Kind::File, 0o600)
            .unwrap();
        volume.write(file.ino, 0, b"data").unwrap();

        let fault = DurabilityFault::on(DirectorySync);
        drop(volume);
        assert_eq!(fault.operations(), vec![FileSync, DirectorySync]);
    }

    #[test]
    fn unmount_retry_preserves_pending_work_and_orders_success() {
        use DurabilityOp::{DirectorySync, FileSync};

        let mount = TestMount::new();
        let mut volume = mount.mount();
        volume.sync().unwrap();

        let obsolete = volume
            .create(ROOT_INO, b"obsolete", Kind::File, 0o600)
            .unwrap();
        volume.write(obsolete.ino, 0, b"old data").unwrap();
        volume.sync().unwrap();
        volume.unlink(ROOT_INO, b"obsolete").unwrap();

        let live = volume.create(ROOT_INO, b"live", Kind::File, 0o600).unwrap();
        volume.write(live.ino, 0, b"live data").unwrap();

        let failure = DurabilityFault::after(0);
        assert!(matches!(
            volume.sync_for_unmount(),
            Err((UnmountSyncStage::Data, Error::Io(_)))
        ));
        assert_eq!(failure.operations(), vec![FileSync]);
        assert_eq!(volume.state.read().pending_data_removals.len(), 1);
        assert_eq!(
            volume.state.read().pending_data_removals.entries[0].ino,
            obsolete.ino
        );
        assert!(mount.data_path(obsolete.ino).exists());
        drop(failure);

        let retry = DurabilityFault::after(usize::MAX);
        volume.sync_for_unmount().unwrap();
        assert_eq!(
            retry.operations(),
            vec![FileSync, DirectorySync, FileSync, DirectorySync]
        );
        assert_eq!(volume.state.read().pending_data_removals.len(), 0);
        assert!(!mount.data_path(obsolete.ino).exists());
    }

    #[test]
    fn deferred_data_removal_crash_before_and_after_journal_sync() {
        let mount = TestMount::new();
        let volume = mount.mount();
        let file = volume
            .create(ROOT_INO, b"victim", Kind::File, 0o600)
            .unwrap();
        let bytes = b"bytes from the last durable namespace";
        volume.write(file.ino, 0, bytes).unwrap();
        volume.fsync(file.ino).unwrap();

        volume.unlink(ROOT_INO, b"victim").unwrap();
        assert!(mount.data_path(file.ino).exists());
        std::mem::forget(volume);

        let replayed = mount.mount();
        mount.assert_replayed_file(&replayed, b"victim", bytes);
        assert!(mount.data_path(file.ino).exists());

        replayed.unlink(ROOT_INO, b"victim").unwrap();
        replayed.sync().unwrap();
        assert!(!mount.data_path(file.ino).exists());
        std::mem::forget(replayed);

        let deleted = mount.mount();
        assert!(matches!(
            deleted.lookup(ROOT_INO, b"victim"),
            Err(Error::Fs(Errno::NoEnt))
        ));
        assert!(!mount.data_path(file.ino).exists());
    }

    #[test]
    fn deferred_data_removal_failure_stays_retryable() {
        let mount = TestMount::new();
        let volume = mount.mount();
        let file = volume
            .create(ROOT_INO, b"retry-remove", Kind::File, 0o600)
            .unwrap();
        volume.write(file.ino, 0, b"remove after journal").unwrap();
        volume.sync().unwrap();
        volume.unlink(ROOT_INO, b"retry-remove").unwrap();

        let failure = RemoveFault::once();
        assert!(matches!(volume.sync(), Err(Error::Io(_))));
        drop(failure);
        assert_eq!(volume.state.read().pending_data_removals.len(), 1);
        assert!(volume.state.read().pending_data_removals.entries[0].durable);
        assert!(mount.data_path(file.ino).exists());

        volume.sync().unwrap();
        assert_eq!(volume.state.read().pending_data_removals.len(), 0);
        assert!(!mount.data_path(file.ino).exists());
    }

    #[test]
    fn deferred_data_removal_preserves_non_last_hardlink() {
        let mount = TestMount::new();
        let volume = mount.mount();
        let file = volume
            .create(ROOT_INO, b"first-link", Kind::File, 0o600)
            .unwrap();
        let bytes = b"hard linked bytes";
        volume.write(file.ino, 0, bytes).unwrap();
        volume.link(file.ino, ROOT_INO, b"second-link").unwrap();
        volume.sync().unwrap();

        volume.unlink(ROOT_INO, b"first-link").unwrap();
        assert_eq!(volume.state.read().pending_data_removals.len(), 0);
        volume.sync().unwrap();
        mount.assert_replayed_file(&volume, b"second-link", bytes);
        assert!(mount.data_path(file.ino).exists());

        volume.unlink(ROOT_INO, b"second-link").unwrap();
        assert_eq!(volume.state.read().pending_data_removals.len(), 1);
        assert!(mount.data_path(file.ino).exists());
        volume.sync().unwrap();
        assert!(!mount.data_path(file.ino).exists());
    }

    #[test]
    fn deferred_data_removal_orders_rename_replacement_and_exchange() {
        let replacement_mount = TestMount::new();
        let volume = replacement_mount.mount();
        let source = volume
            .create(ROOT_INO, b"source", Kind::File, 0o600)
            .unwrap();
        let replaced = volume
            .create(ROOT_INO, b"destination", Kind::File, 0o600)
            .unwrap();
        volume.write(source.ino, 0, b"source bytes").unwrap();
        volume.write(replaced.ino, 0, b"destination bytes").unwrap();
        volume.sync().unwrap();

        volume
            .rename(
                ROOT_INO,
                b"source",
                ROOT_INO,
                b"destination",
                RenameFlags::default(),
            )
            .unwrap();
        assert!(replacement_mount.data_path(replaced.ino).exists());
        std::mem::forget(volume);

        let replayed = replacement_mount.mount();
        replacement_mount.assert_replayed_file(&replayed, b"source", b"source bytes");
        replacement_mount.assert_replayed_file(&replayed, b"destination", b"destination bytes");
        replayed
            .rename(
                ROOT_INO,
                b"source",
                ROOT_INO,
                b"destination",
                RenameFlags::default(),
            )
            .unwrap();
        replayed.sync().unwrap();
        assert!(!replacement_mount.data_path(replaced.ino).exists());
        replacement_mount.assert_replayed_file(&replayed, b"destination", b"source bytes");

        let exchange_mount = TestMount::new();
        let exchange = exchange_mount.mount();
        let left = exchange
            .create(ROOT_INO, b"left-file", Kind::File, 0o600)
            .unwrap();
        let right = exchange
            .create(ROOT_INO, b"right-file", Kind::File, 0o600)
            .unwrap();
        exchange.write(left.ino, 0, b"left bytes").unwrap();
        exchange.write(right.ino, 0, b"right bytes").unwrap();
        exchange.sync().unwrap();
        exchange
            .rename(
                ROOT_INO,
                b"left-file",
                ROOT_INO,
                b"right-file",
                RenameFlags {
                    exchange: true,
                    ..RenameFlags::default()
                },
            )
            .unwrap();
        assert_eq!(exchange.state.read().pending_data_removals.len(), 0);
        exchange.sync().unwrap();
        exchange_mount.assert_replayed_file(&exchange, b"left-file", b"right bytes");
        exchange_mount.assert_replayed_file(&exchange, b"right-file", b"left bytes");
        assert!(exchange_mount.data_path(left.ino).exists());
        assert!(exchange_mount.data_path(right.ino).exists());
    }

    #[test]
    fn deferred_data_removal_rejects_inode_aba() {
        let mount = TestMount::new();
        let volume = mount.mount();
        let old = volume.create(ROOT_INO, b"old", Kind::File, 0o600).unwrap();
        volume.write(old.ino, 0, b"old contents").unwrap();
        volume.sync().unwrap();
        volume.unlink(ROOT_INO, b"old").unwrap();

        // Force the allocator reuse that normal monotonic allocation avoids.
        // The data-file mutation watch must still reject the stale removal.
        volume.state.write().next_ino = old.ino;
        let new = volume.create(ROOT_INO, b"new", Kind::File, 0o600).unwrap();
        assert_eq!(new.ino, old.ino);
        let bytes = b"new inode data must survive";
        volume.write(new.ino, 0, bytes).unwrap();
        volume.sync().unwrap();

        assert_eq!(volume.state.read().pending_data_removals.len(), 0);
        assert!(mount.data_path(new.ino).exists());
        std::mem::forget(volume);
        let replayed = mount.mount();
        mount.assert_replayed_file(&replayed, b"new", bytes);
    }

    #[test]
    fn data_fence_blocks_deferred_removal_at_checkpoint_and_drop() {
        let mount = TestMount::new();
        let volume = mount.mount();
        let old = volume.create(ROOT_INO, b"old", Kind::File, 0o600).unwrap();
        volume.write(old.ino, 0, b"old contents").unwrap();
        volume.sync().unwrap();
        volume.unlink(ROOT_INO, b"old").unwrap();

        // Reuse is forced to exercise the ABA guard together with a mutation
        // fence. Normal allocation remains monotonic and never takes this path.
        volume.state.write().next_ino = old.ino;
        let replacement = volume
            .create(ROOT_INO, b"replacement", Kind::File, 0o600)
            .unwrap();
        assert_eq!(replacement.ino, old.ino);
        volume
            .write(replacement.ino, 0, b"replacement contents")
            .unwrap();

        let partial = PartialWriteFault::after(2);
        let restore = RestoreWriteFault::next();
        assert!(
            volume
                .write(replacement.ino, 0, b"uncertain replacement")
                .is_err()
        );
        drop(restore);
        drop(partial);

        assert!(volume.checkpoint().is_err());
        assert!(volume.sync().is_err());
        assert_eq!(volume.state.read().pending_data_removals.len(), 1);
        assert!(mount.data_path(replacement.ino).exists());

        let durability = DurabilityFault::after(usize::MAX);
        drop(volume);
        assert!(durability.operations().is_empty());
        drop(durability);
        assert!(mount.data_path(replacement.ino).exists());
        assert!(mount.try_mount().is_err());
    }

    #[test]
    fn exhausted_allocator_and_deferred_removal_survive_checkpoint_replay() {
        let mount = TestMount::new();
        let volume = mount.mount();
        let victim = volume
            .create(ROOT_INO, b"victim", Kind::File, 0o600)
            .unwrap();
        volume.write(victim.ino, 0, b"obsolete bytes").unwrap();
        volume.sync().unwrap();
        volume.unlink(ROOT_INO, b"victim").unwrap();
        assert!(mount.data_path(victim.ino).exists());

        volume.state.write().next_ino = MAX_INO;
        let highest = volume
            .create(ROOT_INO, b"highest", Kind::File, 0o600)
            .unwrap();
        assert_eq!(highest.ino, MAX_INO);
        assert!(matches!(
            volume.create(ROOT_INO, b"overflow", Kind::File, 0o600),
            Err(Error::Fs(Errno::NoSpace))
        ));

        let base = volume.checkpoint().unwrap().snapshot_id;
        assert!(!mount.data_path(victim.ino).exists());
        drop(volume);

        let replayed = mount.mount_with_base_and_compact_at(Some(base), DEFAULT_COMPACT_AT);
        assert!(matches!(
            replayed.lookup(ROOT_INO, b"victim"),
            Err(Error::Fs(Errno::NoEnt))
        ));
        assert_eq!(replayed.lookup(ROOT_INO, b"highest").unwrap().ino, MAX_INO);
        assert_eq!(replayed.state.read().next_ino, EXHAUSTED_NEXT_INO);
        assert!(matches!(
            replayed.create(ROOT_INO, b"still-exhausted", Kind::File, 0o600),
            Err(Error::Fs(Errno::NoSpace))
        ));
    }

    #[test]
    fn deferred_data_removal_crosses_drop_and_checkpoint_boundaries() {
        let drop_mount = TestMount::new();
        let drop_volume = drop_mount.mount();
        let dropped = drop_volume
            .create(ROOT_INO, b"drop-victim", Kind::File, 0o600)
            .unwrap();
        drop_volume.write(dropped.ino, 0, b"drop bytes").unwrap();
        drop_volume.sync().unwrap();
        drop_volume.unlink(ROOT_INO, b"drop-victim").unwrap();
        assert!(drop_mount.data_path(dropped.ino).exists());
        drop(drop_volume);
        assert!(!drop_mount.data_path(dropped.ino).exists());
        let after_drop = drop_mount.mount();
        assert!(matches!(
            after_drop.lookup(ROOT_INO, b"drop-victim"),
            Err(Error::Fs(Errno::NoEnt))
        ));

        let checkpoint_mount = TestMount::new();
        let checkpoint_volume = checkpoint_mount.mount();
        let checkpointed = checkpoint_volume
            .create(ROOT_INO, b"checkpoint-victim", Kind::File, 0o600)
            .unwrap();
        checkpoint_volume
            .write(checkpointed.ino, 0, b"checkpoint bytes")
            .unwrap();
        checkpoint_volume.sync().unwrap();
        checkpoint_volume
            .unlink(ROOT_INO, b"checkpoint-victim")
            .unwrap();
        assert!(checkpoint_mount.data_path(checkpointed.ino).exists());
        checkpoint_volume.checkpoint().unwrap();
        assert!(!checkpoint_mount.data_path(checkpointed.ino).exists());
        assert_eq!(
            checkpoint_volume.state.read().pending_data_removals.len(),
            0
        );
    }

    #[test]
    fn fsync_clean_file_syncs_dirty_existing_file_before_global_journal() {
        use DurabilityOp::FileSync;

        let mount = TestMount::new();
        let volume = mount.mount();
        let clean = volume
            .create(ROOT_INO, b"clean-a", Kind::File, 0o600)
            .unwrap();
        let dirty = volume
            .create(ROOT_INO, b"dirty-b", Kind::File, 0o640)
            .unwrap();
        volume.write(dirty.ino, 0, b"old contents").unwrap();
        volume.sync().unwrap();

        let bytes = b"new contents that the journal must not overtake";
        volume.write(dirty.ino, 0, bytes).unwrap();

        let boundaries = DurabilityFault::after(usize::MAX);
        volume.fsync(clean.ino).unwrap();
        assert_eq!(
            boundaries.operations(),
            vec![FileSync, FileSync],
            "dirty B data must sync before fsync(A) flushes the global journal"
        );
        drop(boundaries);

        std::mem::forget(volume);
        let reopened = mount.mount();
        assert_local_file(&reopened, b"dirty-b", 0o640, bytes);
    }

    #[test]
    fn fsync_clean_file_retries_new_recreated_file_dependencies() {
        use DurabilityOp::{DirectorySync, FileSync};

        let mount = TestMount::new();
        let volume = mount.mount();
        let clean = volume
            .create(ROOT_INO, b"clean-a", Kind::File, 0o600)
            .unwrap();
        volume.sync().unwrap();

        let removed = volume
            .create(ROOT_INO, b"dirty-b", Kind::File, 0o600)
            .unwrap();
        volume.write(removed.ino, 0, b"removed bytes").unwrap();
        volume.unlink(ROOT_INO, b"dirty-b").unwrap();
        let recreated = volume
            .create(ROOT_INO, b"dirty-b", Kind::File, 0o644)
            .unwrap();
        let bytes = b"replacement bytes";
        volume.write(recreated.ino, 0, bytes).unwrap();

        let data_failure = DurabilityFault::after(0);
        assert!(matches!(volume.fsync(clean.ino), Err(Error::Io(_))));
        assert_eq!(data_failure.operations(), vec![FileSync]);
        drop(data_failure);

        let directory_failure = DurabilityFault::on(DirectorySync);
        assert!(matches!(volume.fsync(clean.ino), Err(Error::Io(_))));
        assert_eq!(
            directory_failure.operations(),
            vec![FileSync, FileSync, DirectorySync]
        );
        drop(directory_failure);

        let retry = DurabilityFault::after(usize::MAX);
        volume.fsync(clean.ino).unwrap();
        assert_eq!(
            retry.operations(),
            vec![DirectorySync, FileSync, DirectorySync],
            "creation precedes the journal and deferred removal follows it"
        );
        drop(retry);

        assert!(!mount.data_path(removed.ino).exists());
        std::mem::forget(volume);
        let reopened = mount.mount();
        assert_local_file(&reopened, b"dirty-b", 0o644, bytes);
    }

    fn fill_journal_past_flush_threshold(volume: &Volume, name: &[u8]) -> Attr {
        let file = volume.create(ROOT_INO, name, Kind::File, 0o640).unwrap();
        volume
            .write(file.ino, 0, b"data protected by the journal commit barrier")
            .unwrap();
        let value = vec![0x5a; XATTR_VALUE_MAX];
        for index in 0..17 {
            let xattr = format!("user.commit-barrier-{index}");
            volume
                .setxattr(file.ino, xattr.as_bytes(), &value, XattrSet::Create)
                .unwrap();
        }
        assert!(
            volume
                .state
                .read()
                .journal
                .as_ref()
                .unwrap()
                .lock()
                .buffered_past_flush_threshold(),
            "test setup must exceed the former 1 MiB auto-flush point"
        );
        file
    }

    #[test]
    fn fsync_retries_data_after_first_file_sync_failure() {
        use DurabilityOp::{DirectorySync, FileSync};

        let mount = TestMount::new();
        let volume = mount.mount();
        volume.sync().unwrap();
        let file = volume
            .create(ROOT_INO, b"first", Kind::File, 0o640)
            .unwrap();
        let bytes = b"data that must precede its journal metadata";
        volume.write(file.ino, 0, bytes).unwrap();

        let fault = DurabilityFault::after(0);
        assert!(matches!(volume.fsync(file.ino), Err(Error::Io(_))));
        assert_eq!(fault.operations(), vec![FileSync]);
        drop(fault);

        // A successful retry must restore the data-file boundary, commit its
        // still-pending directory entry, then cross the journal boundary.
        let retry = DurabilityFault::after(usize::MAX);
        volume.fsync(file.ino).unwrap();
        assert_eq!(retry.operations(), vec![FileSync, DirectorySync, FileSync]);
        drop(retry);

        std::mem::forget(volume);
        let reopened = mount.mount();
        assert_local_file(&reopened, b"first", 0o640, bytes);
    }

    #[test]
    fn partial_data_write_failure_restores_authoritative_dirty_bytes() {
        use DurabilityOp::FileSync;

        let mount = TestMount::new();
        let volume = mount.mount();
        let file = volume
            .create(ROOT_INO, b"partial", Kind::File, 0o640)
            .unwrap();
        volume.write(file.ino, 0, b"original").unwrap();
        volume.fsync(file.ino).unwrap();

        let partial = PartialWriteFault::after(3);
        assert!(matches!(
            volume.write(file.ino, 0, b"changed!"),
            Err(Error::Io(_))
        ));
        drop(partial);
        assert_eq!(
            std::fs::read(mount.data_path(file.ino)).unwrap(),
            b"original",
            "the failed overwrite must restore bytes named by the old journal"
        );

        let boundary = DurabilityFault::after(usize::MAX);
        volume.fsync(file.ino).unwrap();
        assert_eq!(boundary.operations(), vec![FileSync, FileSync]);
        drop(boundary);

        std::mem::forget(volume);
        let replayed = mount.mount();
        mount.assert_replayed_file(&replayed, b"partial", b"original");
    }

    #[test]
    fn failed_write_beyond_eof_is_absent_from_fsync_checkpoint_and_replay() {
        let mount = TestMount::new();
        let volume = mount.mount();
        let file = volume
            .create(ROOT_INO, b"beyond-eof", Kind::File, 0o640)
            .unwrap();
        volume.sync().unwrap();

        let partial = PartialWriteFault::after(3);
        assert!(matches!(
            volume.write(file.ino, BLOCK_SIZE + 11, b"unfinished"),
            Err(Error::Io(_))
        ));
        drop(partial);
        assert_eq!(volume.getattr(file.ino).unwrap().size, 0);
        assert!(
            volume
                .state
                .read()
                .dirty
                .get(&file.ino)
                .is_none_or(BTreeSet::is_empty)
        );

        volume.fsync(file.ino).unwrap();
        let base = volume.checkpoint().unwrap().snapshot_id;
        drop(volume);

        let replayed = mount.mount_with_base_and_compact_at(Some(base), DEFAULT_COMPACT_AT);
        let attr = replayed.lookup(ROOT_INO, b"beyond-eof").unwrap();
        assert_eq!(attr.size, 0);
        assert!(replayed.read(attr.ino, 0, 32).unwrap().is_empty());
    }

    #[test]
    fn failed_write_beyond_eof_is_absent_when_drop_is_the_only_boundary() {
        let mount = TestMount::new();
        let volume = mount.mount();
        let file = volume
            .create(ROOT_INO, b"drop-beyond-eof", Kind::File, 0o600)
            .unwrap();
        volume.sync().unwrap();

        let partial = PartialWriteFault::after(2);
        assert!(matches!(
            volume.write(file.ino, BLOCK_SIZE, b"partial"),
            Err(Error::Io(_))
        ));
        drop(partial);
        drop(volume);

        let replayed = mount.mount();
        let attr = replayed.lookup(ROOT_INO, b"drop-beyond-eof").unwrap();
        assert_eq!(attr.size, 0);
        assert!(!mount.data_path(attr.ino).exists());
    }

    #[test]
    fn failed_backing_shrink_and_failed_grow_replay_only_completed_sizes() {
        let mount = TestMount::new();
        let volume = mount.mount();
        let file = volume
            .create(ROOT_INO, b"truncate-faults", Kind::File, 0o600)
            .unwrap();
        volume.write(file.ino, 0, b"abcdef").unwrap();
        volume.sync().unwrap();

        let post_shrink = SetLenFault::after_mutation();
        let shrunk_after_mutation = volume
            .setattr(
                file.ino,
                SetAttr {
                    size: Some(5),
                    ..SetAttr::default()
                },
            )
            .unwrap();
        drop(post_shrink);
        assert_eq!(shrunk_after_mutation.size, 5);
        assert_eq!(std::fs::read(mount.data_path(file.ino)).unwrap(), b"abcde");

        let shrink = SetLenFault::before_mutation();
        let shrunk = volume
            .setattr(
                file.ino,
                SetAttr {
                    size: Some(3),
                    ..SetAttr::default()
                },
            )
            .unwrap();
        drop(shrink);
        assert_eq!(shrunk.size, 3);
        assert_eq!(std::fs::read(mount.data_path(file.ino)).unwrap(), b"abcde");

        let grow = PartialWriteFault::after(1);
        assert!(matches!(
            volume.setattr(
                file.ino,
                SetAttr {
                    size: Some(5),
                    ..SetAttr::default()
                }
            ),
            Err(Error::Io(_))
        ));
        drop(grow);
        assert_eq!(volume.getattr(file.ino).unwrap().size, 3);
        assert_eq!(volume.read(file.ino, 0, 8).unwrap(), b"abc");

        volume.fsync(file.ino).unwrap();
        let base = volume.checkpoint().unwrap().snapshot_id;
        drop(volume);

        let replayed = mount.mount_with_base_and_compact_at(Some(base), DEFAULT_COMPACT_AT);
        let attr = replayed.lookup(ROOT_INO, b"truncate-faults").unwrap();
        assert_eq!(attr.size, 3);
        assert_eq!(replayed.read(attr.ino, 0, 8).unwrap(), b"abc");
        let grown = replayed
            .setattr(
                attr.ino,
                SetAttr {
                    size: Some(5),
                    ..SetAttr::default()
                },
            )
            .unwrap();
        assert_eq!(grown.size, 5);
        assert_eq!(replayed.read(attr.ino, 0, 8).unwrap(), b"abc\0\0");
        replayed.fsync(attr.ino).unwrap();
        drop(replayed);

        let replayed_again = mount.mount_with_base_and_compact_at(Some(base), DEFAULT_COMPACT_AT);
        let attr = replayed_again.lookup(ROOT_INO, b"truncate-faults").unwrap();
        assert_eq!(attr.size, 5);
        assert_eq!(replayed_again.read(attr.ino, 0, 8).unwrap(), b"abc\0\0");
    }

    #[test]
    fn failed_write_recovery_fences_every_durability_boundary_and_drop() {
        let mount = TestMount::new();
        let volume = mount.mount();
        let file = volume
            .create(ROOT_INO, b"unrecoverable", Kind::File, 0o600)
            .unwrap();
        volume.write(file.ino, 0, b"original").unwrap();
        volume.fsync(file.ino).unwrap();

        let partial = PartialWriteFault::after(2);
        let restore = RestoreWriteFault::next();
        let error = volume.write(file.ino, 0, b"changed!").unwrap_err();
        assert!(error.to_string().contains("restoring the old bytes failed"));
        drop(restore);
        drop(partial);
        assert!(volume.is_read_only());
        assert!(volume.fsync(file.ino).is_err());
        assert!(volume.sync().is_err());
        assert!(volume.checkpoint().is_err());
        assert!(volume.write(file.ino, 0, b"another mutation").is_err());
        assert!(
            volume
                .setattr(
                    file.ino,
                    SetAttr {
                        size: Some(0),
                        ..SetAttr::default()
                    }
                )
                .is_err()
        );

        let durability = DurabilityFault::after(usize::MAX);
        drop(volume);
        assert!(
            durability.operations().is_empty(),
            "Drop must not sync uncertain data or its journal"
        );
        drop(durability);

        let restart_error = match mount.try_mount() {
            Ok(_) => panic!("restart admitted uncertain backing data"),
            Err(error) => error,
        };
        assert!(
            restart_error
                .to_string()
                .contains("unreconciled mutation fence"),
            "restart admitted uncertain backing data: {restart_error}"
        );
    }

    #[test]
    fn sync_retries_failed_and_unprocessed_files_after_mid_batch_failure() {
        use DurabilityOp::{DirectorySync, FileSync};

        let mount = TestMount::new();
        let volume = mount.mount();
        volume.sync().unwrap();
        let files: [(&[u8], u16, &[u8]); 4] = [
            (b"one", 0o600, b"111111"),
            (b"two", 0o620, b"two-two-two"),
            (b"three", 0o640, b"333333333333333"),
            (b"four", 0o660, b"four"),
        ];
        for (name, mode, bytes) in files {
            let file = volume.create(ROOT_INO, name, Kind::File, mode).unwrap();
            volume.write(file.ino, 0, bytes).unwrap();
        }

        // HashSet iteration order does not matter: this always lets one data
        // file finish and fails the next one, leaving three files to retry.
        let fault = DurabilityFault::after(1);
        assert!(matches!(volume.sync(), Err(Error::Io(_))));
        assert_eq!(fault.operations(), vec![FileSync, FileSync]);
        drop(fault);

        let retry = DurabilityFault::after(usize::MAX);
        volume.sync().unwrap();
        assert_eq!(
            retry.operations(),
            vec![FileSync, FileSync, FileSync, DirectorySync, FileSync],
            "pending data files and their directory entries must sync before the journal"
        );
        drop(retry);

        std::mem::forget(volume);
        let reopened = mount.mount();
        for (name, mode, bytes) in files {
            assert_local_file(&reopened, name, mode, bytes);
        }
    }

    #[test]
    fn fsync_retries_new_data_file_directory_sync_before_journal() {
        let mount = TestMount::new();
        let volume = mount.mount();
        volume.sync().unwrap();
        let file = volume
            .create(ROOT_INO, b"created", Kind::File, 0o640)
            .unwrap();
        let bytes = b"directory entry and file contents";
        volume.write(file.ino, 0, bytes).unwrap();

        let fault = DurabilityFault::on(DurabilityOp::DirectorySync);
        assert!(matches!(volume.fsync(file.ino), Err(Error::Io(_))));
        assert_eq!(
            fault.operations().last(),
            Some(&DurabilityOp::DirectorySync)
        );
        drop(fault);

        let retry = DurabilityFault::after(usize::MAX);
        volume.fsync(file.ino).unwrap();
        let operations = retry.operations();
        drop(retry);
        let directory_sync = operations
            .iter()
            .position(|operation| *operation == DurabilityOp::DirectorySync)
            .expect("the failed directory sync must remain pending");
        let journal_sync = operations
            .iter()
            .rposition(|operation| *operation == DurabilityOp::FileSync)
            .expect("fsync must flush the journal");
        assert!(directory_sync < journal_sync, "{operations:?}");

        assert_eq!(std::fs::read(mount.data_path(file.ino)).unwrap(), bytes);
        std::mem::forget(volume);
        let reopened = mount.mount();
        mount.assert_replayed_file(&reopened, b"created", bytes);
    }

    #[test]
    fn sync_retries_multiple_creations_after_unlink_and_recreate() {
        let mount = TestMount::new();
        let volume = mount.mount();
        volume.sync().unwrap();

        let first = volume
            .create(ROOT_INO, b"first", Kind::File, 0o600)
            .unwrap();
        volume.write(first.ino, 0, b"first bytes").unwrap();
        let removed = volume
            .create(ROOT_INO, b"recreated", Kind::File, 0o600)
            .unwrap();
        volume.write(removed.ino, 0, b"stale bytes").unwrap();
        volume.unlink(ROOT_INO, b"recreated").unwrap();
        let recreated = volume
            .create(ROOT_INO, b"recreated", Kind::File, 0o644)
            .unwrap();
        volume
            .write(recreated.ino, 0, b"replacement bytes")
            .unwrap();
        let third = volume
            .create(ROOT_INO, b"third", Kind::File, 0o600)
            .unwrap();
        volume.write(third.ino, 0, b"third bytes").unwrap();

        let fault = DurabilityFault::on(DurabilityOp::DirectorySync);
        assert!(matches!(volume.sync(), Err(Error::Io(_))));
        drop(fault);
        assert!(mount.data_path(removed.ino).exists());

        let retry = DurabilityFault::after(usize::MAX);
        volume.sync().unwrap();
        let operations = retry.operations();
        drop(retry);
        assert_eq!(
            operations
                .iter()
                .filter(|operation| **operation == DurabilityOp::DirectorySync)
                .count(),
            2,
            "creation is durable before the journal and removal after it: {operations:?}"
        );
        let directory_sync = operations
            .iter()
            .position(|operation| *operation == DurabilityOp::DirectorySync)
            .unwrap();
        let journal_sync = operations
            .iter()
            .rposition(|operation| *operation == DurabilityOp::FileSync)
            .unwrap();
        assert!(directory_sync < journal_sync, "{operations:?}");
        assert_eq!(
            operations
                .iter()
                .rposition(|operation| *operation == DurabilityOp::DirectorySync),
            Some(operations.len() - 1)
        );
        assert!(!mount.data_path(removed.ino).exists());

        std::mem::forget(volume);
        let reopened = mount.mount();
        mount.assert_replayed_file(&reopened, b"first", b"first bytes");
        mount.assert_replayed_file(&reopened, b"recreated", b"replacement bytes");
        mount.assert_replayed_file(&reopened, b"third", b"third bytes");
    }

    #[test]
    fn crash_before_data_barrier_cannot_replay_frames_past_flush_threshold() {
        let mount = TestMount::new();
        let volume = mount.mount();
        volume.sync().unwrap();
        let durable_journal_len = std::fs::metadata(mount.journal_path()).unwrap().len();
        let _fail_if_published = fail_next_operation(&volume, 0);

        fill_journal_past_flush_threshold(&volume, b"not-durable");
        assert_eq!(
            std::fs::metadata(mount.journal_path()).unwrap().len(),
            durable_journal_len,
            "committed frames were written before the data barrier"
        );

        // Leak the live descriptors to model a process crash without running
        // Volume::drop. Replay can see only bytes written before the crash.
        std::mem::forget(volume);
        let replayed = mount.mount();
        assert!(matches!(
            replayed.lookup(ROOT_INO, b"not-durable"),
            Err(Error::Fs(Errno::NoEnt))
        ));
    }

    #[test]
    fn frames_past_flush_threshold_persist_after_data_and_directory_barrier() {
        use DurabilityOp::{DirectorySync, FileSync};

        let mount = TestMount::new();
        let volume = mount.mount();
        volume.sync().unwrap();
        let durable_journal_len = std::fs::metadata(mount.journal_path()).unwrap().len();
        let control = fail_next_operation(&volume, 0);

        let file = fill_journal_past_flush_threshold(&volume, b"durable");
        assert_eq!(
            std::fs::metadata(mount.journal_path()).unwrap().len(),
            durable_journal_len
        );

        control.recover();
        let durability = DurabilityFault::after(usize::MAX);
        volume.sync().unwrap();
        assert_eq!(
            durability.operations(),
            vec![FileSync, DirectorySync, FileSync],
            "data file and its directory entry must precede journal publication"
        );
        drop(durability);
        assert!(std::fs::metadata(mount.journal_path()).unwrap().len() > durable_journal_len);

        std::mem::forget(volume);
        let replayed = mount.mount();
        mount.assert_replayed_file(
            &replayed,
            b"durable",
            b"data protected by the journal commit barrier",
        );
        assert_eq!(
            replayed
                .getxattr(file.ino, b"user.commit-barrier-16")
                .unwrap(),
            vec![0x5a; XATTR_VALUE_MAX]
        );
    }

    #[test]
    fn checkpoint_public_api_syncs_data_and_directory_before_journal() {
        use DurabilityOp::{DirectorySync, FileSync};

        let mount = TestMount::new();
        let volume = mount.mount();
        volume.sync().unwrap();
        let file = volume
            .create(ROOT_INO, b"checkpointed", Kind::File, 0o600)
            .unwrap();
        volume
            .write(file.ino, 0, b"checkpoint owns this durability barrier")
            .unwrap();

        let recorder = DurabilityFault::after(usize::MAX);
        volume.checkpoint().unwrap();
        let operations = recorder.operations();
        drop(recorder);
        assert!(
            operations.starts_with(&[FileSync, DirectorySync, FileSync]),
            "data, its directory entry, and then the journal: {operations:?}"
        );
    }

    #[test]
    fn checkpoint_retries_each_initial_durability_failure_in_order() {
        use DurabilityOp::{DirectorySync, FileSync};

        let cases: &[(usize, &[DurabilityOp], &[DurabilityOp])] = &[
            (0, &[FileSync], &[FileSync, DirectorySync, FileSync]),
            (1, &[FileSync, DirectorySync], &[DirectorySync, FileSync]),
            (2, &[FileSync, DirectorySync, FileSync], &[FileSync]),
        ];
        for (fail_at, failed_prefix, retry_prefix) in cases {
            let mount = TestMount::new();
            let volume = mount.mount();
            volume.sync().unwrap();
            let file = volume
                .create(ROOT_INO, b"checkpointed", Kind::File, 0o600)
                .unwrap();
            volume.write(file.ino, 0, b"retry me").unwrap();

            let fault = DurabilityFault::after(*fail_at);
            assert!(matches!(volume.checkpoint(), Err(Error::Io(_))));
            assert_eq!(fault.operations(), *failed_prefix, "failure {fail_at}");
            drop(fault);

            let retry = DurabilityFault::after(usize::MAX);
            volume.checkpoint().unwrap();
            let operations = retry.operations();
            drop(retry);
            assert!(
                operations.starts_with(retry_prefix),
                "retry after failure {fail_at}: {operations:?}"
            );
        }
    }

    fn exchange(volume: &Volume, parent: Ino) -> Result<()> {
        volume.rename(
            ROOT_INO,
            b"left",
            parent,
            b"right",
            RenameFlags {
                noreplace: false,
                exchange: true,
            },
        )
    }

    #[test]
    fn workspace_config_rejects_huge_declared_size_before_reading() {
        let error = State::read_workspace_config_size(u64::MAX).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("1048576-byte configuration limit")
        );
    }

    #[test]
    fn inode_allocator_exhaustion_is_atomic_and_survives_seal_and_replay() {
        let mount = TestMount::new();
        let volume = mount.mount();
        volume.state.write().next_ino = MAX_INO;

        let highest = volume
            .create(ROOT_INO, b"highest", Kind::File, 0o600)
            .unwrap();
        assert_eq!(highest.ino, MAX_INO);
        assert_eq!(volume.state.read().next_ino, EXHAUSTED_NEXT_INO);

        let before = journaled_state(&volume);
        let touched_before = volume.state.read().touch.clone();
        let journal_before = journal_len(&volume);
        for name in [b"first-failure".as_slice(), b"second-failure".as_slice()] {
            assert!(matches!(
                volume.create(ROOT_INO, name, Kind::File, 0o600),
                Err(Error::Fs(Errno::NoSpace))
            ));
            assert_eq!(journaled_state(&volume), before);
            assert_eq!(volume.state.read().touch, touched_before);
            assert_eq!(journal_len(&volume), journal_before);
            assert!(matches!(
                volume.lookup(ROOT_INO, name),
                Err(Error::Fs(Errno::NoEnt))
            ));
        }

        let sealed = volume.checkpoint().unwrap();
        volume.sync().unwrap();
        drop(volume);

        let replayed = mount.mount_with_base_and_compact_at(Some(sealed.snapshot_id), 0);
        assert_eq!(replayed.lookup(ROOT_INO, b"highest").unwrap().ino, MAX_INO);
        assert_eq!(replayed.state.read().next_ino, EXHAUSTED_NEXT_INO);
        let replayed_before = journaled_state(&replayed);
        assert!(matches!(
            replayed.create(ROOT_INO, b"after-replay", Kind::File, 0o600),
            Err(Error::Fs(Errno::NoSpace))
        ));
        assert_eq!(journaled_state(&replayed), replayed_before);
    }

    #[test]
    fn snapshot_restore_rejects_counter_that_can_reuse_an_inode() {
        let mount = TestMount::new();
        let volume = mount.mount();
        let file = volume
            .create(ROOT_INO, b"existing", Kind::File, 0o600)
            .unwrap();
        let sealed = volume.checkpoint().unwrap();
        let object = volume.c.store.read_snapshot(&sealed.snapshot_id).unwrap();
        let mut body = object.open(&volume.c.keys.meta).unwrap();
        body.next_ino = file.ino;
        let (malicious_id, malicious_bytes) = crate::snapshot::build(
            &volume.c.keys.meta,
            object.header.parent,
            object.header.epoch,
            &object.manifest,
            &body,
        );
        volume
            .c
            .store
            .write_snapshot(&malicious_id, &malicious_bytes)
            .unwrap();
        drop(volume);

        let error = mount
            .try_mount_branch(Uuid::new_v4(), malicious_id)
            .err()
            .expect("snapshot with a reusable inode counter mounted");
        assert!(matches!(error, Error::Corrupt(_)), "{error}");
    }

    #[test]
    fn snapshot_admission_bounds_file_sizes_and_sparse_warm_work() {
        let mount = TestMount::new();
        let volume = mount.mount();
        let file = volume
            .create(ROOT_INO, b"maximum", Kind::File, 0o600)
            .unwrap()
            .ino;
        rewrite_inode(&volume, file, |inode| {
            inode.size = MAX_FILE_SIZE;
            inode.data = Data::External;
        });
        let maximum = volume.checkpoint().unwrap().snapshot_id;
        let mounted = mount
            .try_mount_branch(Uuid::new_v4(), maximum)
            .expect("the exact live file-size limit must remain compatible");
        assert_eq!(mounted.getattr(file).unwrap().size, MAX_FILE_SIZE);
        let report = mounted.warm(&[file]).unwrap();
        assert_eq!(report.stop, WarmStop::Complete);
        assert_eq!(report.blocks, 0, "logical holes must not be enumerated");
        drop(mounted);

        rewrite_inode(&volume, file, |inode| inode.size = MAX_FILE_SIZE + 1);
        let too_large = volume.checkpoint().unwrap().snapshot_id;
        let error = mount
            .try_mount_branch(Uuid::new_v4(), too_large)
            .err()
            .expect("oversized snapshot mounted");
        assert!(matches!(error, Error::Corrupt(_)), "{error}");

        rewrite_inode(&volume, file, |inode| inode.size = u64::MAX);
        let maximal_integer = volume.checkpoint().unwrap().snapshot_id;
        let error = mount
            .try_mount_branch(Uuid::new_v4(), maximal_integer)
            .err()
            .expect("u64::MAX snapshot mounted");
        assert!(matches!(error, Error::Corrupt(_)), "{error}");
    }

    #[test]
    fn snapshot_admission_rejects_kind_links_names_and_directory_cycles() {
        let kind_mount = TestMount::new();
        let kind_volume = kind_mount.mount();
        let directory = kind_volume
            .create(ROOT_INO, b"directory", Kind::Dir, 0o700)
            .unwrap()
            .ino;
        rewrite_inode(&kind_volume, directory, |inode| inode.data = Data::External);
        let hostile = kind_volume.checkpoint().unwrap().snapshot_id;
        assert!(matches!(
            kind_mount.try_mount_branch(Uuid::new_v4(), hostile),
            Err(Error::Corrupt(_))
        ));

        let link_mount = TestMount::new();
        let link_volume = link_mount.mount();
        let file = link_volume
            .create(ROOT_INO, b"one-name", Kind::File, 0o600)
            .unwrap()
            .ino;
        rewrite_inode(&link_volume, file, |inode| inode.nlink = 2);
        let hostile = link_volume.checkpoint().unwrap().snapshot_id;
        assert!(matches!(
            link_mount.try_mount_branch(Uuid::new_v4(), hostile),
            Err(Error::Corrupt(_))
        ));

        let name_mount = TestMount::new();
        let name_volume = name_mount.mount();
        name_volume
            .create(ROOT_INO, "é".as_bytes(), Kind::File, 0o600)
            .unwrap();
        name_volume
            .state
            .write()
            .del(&key::norm(ROOT_INO, "é".as_bytes()));
        let hostile = name_volume.checkpoint().unwrap().snapshot_id;
        assert!(matches!(
            name_mount.try_mount_branch(Uuid::new_v4(), hostile),
            Err(Error::Corrupt(_))
        ));

        let cycle_mount = TestMount::new();
        let cycle_volume = cycle_mount.mount();
        let a = cycle_volume
            .create(ROOT_INO, b"a", Kind::Dir, 0o700)
            .unwrap()
            .ino;
        let b = cycle_volume.create(a, b"b", Kind::Dir, 0o700).unwrap().ino;
        {
            let mut state = cycle_volume.state.write();
            state.del(&key::dirent(ROOT_INO, b"a"));
            state.set(
                key::dirent(b, b"a"),
                Entry::Dirent(Dirent {
                    ino: a,
                    kind: Kind::Dir,
                }),
                &Layer::Shared,
            );
            for (ino, parent, name, nlink) in [
                (ROOT_INO, ROOT_INO, b"".as_slice(), 2),
                (a, b, b"a".as_slice(), 3),
                (b, a, b"b".as_slice(), 3),
            ] {
                let mut inode = state.inode(&cycle_volume.c, ino).unwrap();
                inode.parent = parent;
                inode.name = name.to_vec();
                inode.nlink = nlink;
                state.put_inode(ino, inode);
            }
        }
        let hostile = cycle_volume.checkpoint().unwrap().snapshot_id;
        let error = cycle_mount
            .try_mount_branch(Uuid::new_v4(), hostile)
            .err()
            .expect("cyclic snapshot mounted");
        assert!(
            matches!(error, Error::Corrupt(ref message) if message.contains("loop")),
            "{error}"
        );
    }

    #[test]
    fn warm_up_has_exact_aggregate_budgets_and_cancellation() {
        let mount = TestMount::new();
        let volume = mount.mount();
        let file = volume
            .create(ROOT_INO, b"blocks", Kind::File, 0o600)
            .unwrap()
            .ino;
        volume
            .write(file, 0, &vec![7; BLOCK_SIZE as usize * 6])
            .unwrap();
        rewrite_inode(&volume, file, |inode| {
            inode.size = MAX_FILE_SIZE;
            inode.data = Data::External;
        });
        let snapshot = volume.checkpoint().unwrap().snapshot_id;
        let mounted = mount.mount_with_base_and_compact_at(Some(snapshot), DEFAULT_COMPACT_AT);
        let exact = WarmLimits {
            max_items: 1,
            max_blocks: 6,
            max_bytes: BLOCK_SIZE * 6,
            max_duration: Duration::from_secs(60),
        };
        let cancelled = AtomicBool::new(false);
        let report = mounted.warm_with(&[file], exact, &cancelled).unwrap();
        assert_eq!(report.stop, WarmStop::Complete);
        assert_eq!(report.blocks, 6);
        assert_eq!(report.bytes, BLOCK_SIZE * 6);

        let report = mounted
            .warm_with(
                &[file],
                WarmLimits {
                    max_blocks: 5,
                    ..exact
                },
                &cancelled,
            )
            .unwrap();
        assert_eq!(report.stop, WarmStop::BlockLimit);
        assert_eq!(report.blocks, 5);

        let report = mounted
            .warm_with(
                &[file],
                WarmLimits {
                    max_bytes: BLOCK_SIZE * 6 - 1,
                    ..exact
                },
                &cancelled,
            )
            .unwrap();
        assert_eq!(report.stop, WarmStop::ByteLimit);
        assert_eq!(report.blocks, 5);

        let report = mounted.warm_with(&[file, file], exact, &cancelled).unwrap();
        assert_eq!(report.stop, WarmStop::ItemLimit);
        assert_eq!(report.items, 1);

        cancelled.store(true, Ordering::Relaxed);
        let report = mounted.warm_with(&[file], exact, &cancelled).unwrap();
        assert_eq!(report.stop, WarmStop::Cancelled);
        assert_eq!(report.items, 0);
        cancelled.store(false, Ordering::Relaxed);
        let report = mounted
            .warm_with(
                &[file],
                WarmLimits {
                    max_duration: Duration::ZERO,
                    ..exact
                },
                &cancelled,
            )
            .unwrap();
        assert_eq!(report.stop, WarmStop::TimeLimit);

        for _ in 0..16 {
            let report = mounted
                .warm_with(
                    &[file],
                    WarmLimits {
                        max_blocks: 2,
                        ..exact
                    },
                    &cancelled,
                )
                .unwrap();
            assert_eq!(report.stop, WarmStop::BlockLimit);
            assert_eq!(report.blocks, 2);
        }
    }

    #[test]
    fn concurrent_mounts_validate_before_publishing_state() {
        let mount = TestMount::new();
        let volume = mount.mount();
        volume
            .create(ROOT_INO, b"shared", Kind::File, 0o600)
            .unwrap();
        let snapshot = volume.checkpoint().unwrap().snapshot_id;
        std::thread::scope(|scope| {
            let handles: Vec<_> = (0..4)
                .map(|_| {
                    scope.spawn(|| {
                        let mounted = mount.try_mount_branch(Uuid::new_v4(), snapshot).unwrap();
                        mounted.lookup(ROOT_INO, b"shared").unwrap();
                    })
                })
                .collect();
            for handle in handles {
                handle.join().unwrap();
            }
        });
    }

    #[test]
    fn replay_validation_rejects_before_publishing_a_valid_prefix() {
        let mount = TestMount::new();
        let volume = mount.mount();
        let header = Journal::header(mount.org, mount.lineage, mount.branch, None, 99);
        let mut state = State::new(7);
        let records = vec![
            header,
            Rec::Put {
                local: false,
                key: key::xattr(ROOT_INO, b"accepted-prefix"),
                val: Some(b"value".to_vec()),
            },
            Rec::Put {
                local: false,
                key: vec![key::INODE],
                val: None,
            },
        ];

        let replayed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            state.replay(&volume.c, records)
        }));

        let error = replayed
            .expect("malformed replay must not panic")
            .unwrap_err();
        assert!(matches!(error, Error::Corrupt(_)), "{error}");
        assert_eq!(state.epoch, 7, "the header was not partially applied");
        assert!(
            state.shared.is_empty(),
            "the valid prefix was not published"
        );
        assert!(state.local.is_empty());
        assert!(state.dirty.is_empty());
    }

    #[test]
    fn replay_rejects_semantically_impossible_state_transitions() {
        let mount = TestMount::new();
        let volume = mount.mount();
        let file = volume
            .create(ROOT_INO, b"file", Kind::File, 0o600)
            .unwrap()
            .ino;
        volume.write(file, 0, b"x").unwrap();
        let directory = volume
            .create(ROOT_INO, b"directory", Kind::Dir, 0o755)
            .unwrap()
            .ino;
        volume.sync().unwrap();
        let (_, records) = Journal::open(&mount.journal_path()).unwrap();

        let mut valid = State::new(0);
        valid.replay(&volume.c, records.clone()).unwrap();

        let mut loop_inode = volume.state.read().inode(&volume.c, directory).unwrap();
        loop_inode.parent = directory;
        loop_inode.name = b"loop".to_vec();
        let impossible = vec![
            vec![Rec::Put {
                local: true,
                key: key::xattr(ROOT_INO, b"missing-local"),
                val: None,
            }],
            vec![Rec::Put {
                local: false,
                key: key::xattr(ROOT_INO, b"missing-shared"),
                val: None,
            }],
            vec![Rec::Dirty {
                ino: ROOT_INO,
                idx: 0,
            }],
            vec![Rec::Dirty { ino: file, idx: 0 }],
            vec![Rec::Truncate { ino: file, from: 1 }],
            vec![Rec::Put {
                local: true,
                key: key::xattr(ROOT_INO, b"wrong-layer"),
                val: Some(b"value".to_vec()),
            }],
            vec![Rec::Put {
                local: false,
                key: key::dirent(ROOT_INO, b"missing-target"),
                val: Some(
                    Entry::Dirent(Dirent {
                        ino: 999_999,
                        kind: Kind::File,
                    })
                    .encode(),
                ),
            }],
            vec![
                Rec::Put {
                    local: false,
                    key: key::inode(directory),
                    val: Some(Entry::Inode(Box::new(loop_inode)).encode()),
                },
                Rec::Put {
                    local: false,
                    key: key::dirent(directory, b"loop"),
                    val: Some(
                        Entry::Dirent(Dirent {
                            ino: directory,
                            kind: Kind::Dir,
                        })
                        .encode(),
                    ),
                },
            ],
        ];

        for (case, tail) in impossible.into_iter().enumerate() {
            let mut candidate = State::new(77);
            let mut case_records = records.clone();
            case_records.extend(tail);
            let error = candidate
                .replay(&volume.c, case_records)
                .expect_err("semantic replay violation was accepted");
            assert!(matches!(error, Error::Corrupt(_)), "case {case}: {error}");
            assert_eq!(candidate.epoch, 77, "case {case} published its header");
            assert!(candidate.shared.is_empty(), "case {case} published state");
            assert!(candidate.local.is_empty(), "case {case} published state");
            assert!(candidate.dirty.is_empty(), "case {case} published state");
        }
    }

    #[test]
    fn semantic_replay_rejects_mixed_batch_without_partial_application() {
        let mount = TestMount::new();
        let volume = mount.mount();
        volume.sync().unwrap();
        let (_, mut records) = Journal::open(&mount.journal_path()).unwrap();
        records.push(Rec::PutBatch {
            puts: vec![
                JournalPut {
                    local: false,
                    key: key::xattr(ROOT_INO, b"valid-prefix"),
                    val: Some(b"accepted-shape".to_vec()),
                },
                JournalPut {
                    local: true,
                    key: key::xattr(ROOT_INO, b"missing-local"),
                    val: None,
                },
            ],
        });

        let before = journaled_state(&volume);
        let error = volume
            .state
            .write()
            .replay(&volume.c, records)
            .expect_err("mixed batch was accepted");

        assert!(matches!(error, Error::Corrupt(_)), "{error}");
        assert_eq!(journaled_state(&volume), before);
        assert!(
            volume
                .state
                .read()
                .get(&volume.c, &key::xattr(ROOT_INO, b"valid-prefix"))
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn semantic_replay_preserves_live_current_and_legacy_journals() {
        let mount = TestMount::new();
        let volume = mount.mount();
        let file = volume
            .create(ROOT_INO, b"fixture", Kind::File, 0o640)
            .unwrap()
            .ino;
        volume.write(file, 0, b"fixture bytes").unwrap();
        volume
            .setxattr(file, b"fixture-xattr", b"fixture value", XattrSet::Any)
            .unwrap();
        volume.sync().unwrap();
        let (_, current_records) = Journal::open(&mount.journal_path()).unwrap();

        let mut current = State::new(0);
        current.replay(&volume.c, current_records.clone()).unwrap();
        let mut legacy_records = current_records;
        let Some(Rec::Header { version, .. }) = legacy_records.first_mut() else {
            panic!("fixture journal has no header")
        };
        *version = 1;
        let mut legacy = State::new(0);
        legacy.replay(&volume.c, legacy_records).unwrap();

        assert_eq!(legacy.base, current.base);
        assert_eq!(legacy.root, current.root);
        assert_eq!(legacy.epoch, current.epoch);
        assert_eq!(legacy.next_ino, current.next_ino);
        assert_eq!(legacy.shared, current.shared);
        assert_eq!(legacy.local, current.local);
        assert_eq!(legacy.dirty, current.dirty);
    }

    #[test]
    fn semantic_violation_on_disk_fails_the_mount_closed() {
        let mount = TestMount::new();
        let volume = mount.mount();
        volume.sync().unwrap();
        drop(volume);

        let path = mount.journal_path();
        let (mut journal, _) = Journal::open(&path).unwrap();
        journal
            .append(&Rec::Put {
                local: true,
                key: key::xattr(ROOT_INO, b"missing-local"),
                val: None,
            })
            .unwrap();
        journal.sync().unwrap();
        let malicious = std::fs::read(&path).unwrap();
        drop(journal);

        let error = mount
            .try_mount_with_base_and_compact_at(None, DEFAULT_COMPACT_AT)
            .err()
            .expect("semantically invalid on-disk journal mounted");

        assert!(matches!(error, Error::Corrupt(_)), "{error}");
        assert_eq!(std::fs::read(path).unwrap(), malicious);
    }

    #[test]
    fn put_sync_failures_only_resume_committed_live_state() {
        for split in FRAME_REGION_SPLITS {
            let mount = TestMount::new();
            let volume = mount.mount();
            volume.sync().unwrap();
            let control = fail_next_operation(&volume, split);

            volume
                .create(ROOT_INO, b"accepted", Kind::File, 0o600)
                .unwrap();
            assert!(volume.lookup(ROOT_INO, b"accepted").is_ok());
            assert!(
                matches!(volume.sync(), Err(Error::Io(_))),
                "split at byte {split}"
            );
            assert!(matches!(volume.checkpoint(), Err(Error::Io(_))));

            control.recover();
            volume.sync().unwrap();
            let live = journaled_state(&volume);
            std::mem::forget(volume);
            let replayed = mount.mount();
            assert_eq!(journaled_state(&replayed), live, "split at byte {split}");
            assert!(replayed.lookup(ROOT_INO, b"accepted").is_ok());
        }
    }

    #[test]
    fn journal_failure_fences_a_mutation_waiting_at_the_commit_lock() {
        let mount = TestMount::new();
        let volume = Arc::new(mount.mount());
        volume.sync().unwrap();
        let control = fail_next_operation(&volume, 0);

        let (waiting_tx, waiting_rx) = std::sync::mpsc::sync_channel(0);
        let (resume_tx, resume_rx) = std::sync::mpsc::sync_channel(0);
        volume.before_next_mutation_lock(move || {
            waiting_tx.send(()).unwrap();
            resume_rx.recv().unwrap();
        });

        let waiting_volume = Arc::clone(&volume);
        let waiting = std::thread::spawn(move || {
            waiting_volume.create(ROOT_INO, b"waiting", Kind::File, 0o600)
        });
        waiting_rx.recv().unwrap();

        volume
            .create(ROOT_INO, b"fence", Kind::File, 0o600)
            .unwrap();
        assert!(volume.lookup(ROOT_INO, b"fence").is_ok());
        assert!(matches!(volume.sync(), Err(Error::Io(_))));
        assert!(volume.state.read().journal_status().is_err());

        resume_tx.send(()).unwrap();
        assert!(matches!(waiting.join().unwrap(), Err(Error::Io(_))));
        assert!(matches!(
            volume.lookup(ROOT_INO, b"waiting"),
            Err(Error::Fs(Errno::NoEnt))
        ));

        assert!(matches!(
            volume.create(ROOT_INO, b"after-fence", Kind::File, 0o600),
            Err(Error::Io(_))
        ));
        assert!(matches!(
            volume.lookup(ROOT_INO, b"after-fence"),
            Err(Error::Fs(Errno::NoEnt))
        ));

        control.recover();
        volume.sync().unwrap();
    }

    #[test]
    fn journal_sync_failure_fences_mutation_seal_and_compaction_until_restart() {
        let mount = TestMount::new();
        let volume = mount.mount_with_compact_at(0);
        volume.sync().unwrap();
        let durable_len = std::fs::metadata(mount.journal_path()).unwrap().len();
        volume
            .create(ROOT_INO, b"published", Kind::File, 0o600)
            .unwrap();
        let control = volume
            .state
            .read()
            .journal
            .as_ref()
            .unwrap()
            .lock()
            .fail_sync_data();

        let first = volume.sync().unwrap_err();
        assert_eq!(
            first.to_string(),
            "injected journal sync failure on attempt 1"
        );
        let published_len = std::fs::metadata(mount.journal_path()).unwrap().len();
        assert!(
            published_len > durable_len,
            "the frame must be written first"
        );

        assert_eq!(
            volume
                .create(ROOT_INO, b"rejected", Kind::File, 0o600)
                .unwrap_err()
                .to_string(),
            first.to_string()
        );
        assert!(matches!(
            volume.lookup(ROOT_INO, b"rejected"),
            Err(Error::Fs(Errno::NoEnt))
        ));
        assert_eq!(volume.sync().unwrap_err().to_string(), first.to_string());
        assert_eq!(
            volume.checkpoint().unwrap_err().to_string(),
            first.to_string()
        );
        assert_eq!(control.sync_attempts(), 3);
        assert_eq!(
            std::fs::metadata(mount.journal_path()).unwrap().len(),
            published_len,
            "the fenced checkpoint must not compact the journal"
        );

        // Simulate a process exit without Drop retrying the failed boundary.
        // Complete published frames remain safe to replay on the next mount.
        std::mem::forget(volume);
        drop(control);
        let replayed = mount.mount_with_compact_at(0);
        assert!(replayed.lookup(ROOT_INO, b"published").is_ok());
        assert!(matches!(
            replayed.lookup(ROOT_INO, b"rejected"),
            Err(Error::Fs(Errno::NoEnt))
        ));

        let sealed = replayed.checkpoint().unwrap();
        let (_, compacted) = Journal::open(&mount.journal_path()).unwrap();
        assert!(matches!(
            compacted.as_slice(),
            [Rec::Header {
                base: Some(base),
                ..
            }] if *base == sealed.snapshot_id
        ));
    }

    #[test]
    fn journal_growth_failure_fences_mutations_and_pending_prefixes() {
        let mount = TestMount::new();
        let volume = mount.mount();
        volume.sync().unwrap();
        let durable_len = std::fs::metadata(mount.journal_path()).unwrap().len();

        {
            let state = volume.state.read();
            let mut journal = state.journal.as_ref().unwrap().lock();
            journal
                .append_pending(&Rec::Epoch { epoch: state.epoch })
                .unwrap();
            journal.exhaust_bytes_on_next_append();
        }

        let error = volume
            .create(ROOT_INO, b"at-limit", Kind::File, 0o600)
            .unwrap_err();
        assert!(error.to_string().contains("byte resource limit"), "{error}");
        assert!(volume.lookup(ROOT_INO, b"at-limit").is_ok());

        let error = volume
            .create(ROOT_INO, b"after-limit", Kind::File, 0o600)
            .unwrap_err();
        assert!(error.to_string().contains("byte resource limit"), "{error}");
        assert!(matches!(
            volume.lookup(ROOT_INO, b"after-limit"),
            Err(Error::Fs(Errno::NoEnt))
        ));
        assert!(volume.sync().is_err());
        assert_eq!(
            std::fs::metadata(mount.journal_path()).unwrap().len(),
            durable_len,
            "the pending prefix became flushable after journal exhaustion"
        );
    }

    #[test]
    fn checkpoint_recovers_a_mutation_rejected_at_the_normal_ceiling() {
        let mount = TestMount::new();
        let volume = mount.mount();
        let first = volume
            .create(ROOT_INO, b"before", Kind::File, 0o600)
            .unwrap();
        volume.write(first.ino, 0, b"before").unwrap();
        let base = volume.checkpoint().unwrap().snapshot_id;

        volume
            .state
            .read()
            .journal
            .as_ref()
            .unwrap()
            .lock()
            .exhaust_bytes_on_next_append();
        let error = volume
            .create(ROOT_INO, b"at-ceiling", Kind::File, 0o640)
            .unwrap_err();
        assert!(error.to_string().contains("byte resource limit"), "{error}");
        assert!(volume.lookup(ROOT_INO, b"at-ceiling").is_ok());

        let recovered = volume.checkpoint().unwrap();
        assert_eq!(recovered.parent, Some(base));
        assert!(volume.state.read().journal_status().is_ok());
        let recovered_base = recovered.snapshot_id;
        std::mem::forget(volume);

        let restarted = mount.mount_with_base_and_compact_at(Some(recovered_base), u64::MAX);
        assert!(restarted.lookup(ROOT_INO, b"before").is_ok());
        assert!(restarted.lookup(ROOT_INO, b"at-ceiling").is_ok());
    }

    #[test]
    fn failed_recovery_rewrite_publishes_nothing_and_retry_succeeds() {
        let mount = TestMount::new();
        let volume = mount.mount();
        volume
            .create(ROOT_INO, b"checkpointed", Kind::File, 0o600)
            .unwrap();
        let base = volume.checkpoint().unwrap().snapshot_id;
        let before = std::fs::read(mount.journal_path()).unwrap();

        {
            let state = volume.state.read();
            let mut journal = state.journal.as_ref().unwrap().lock();
            journal.exhaust_bytes_on_next_append();
            assert!(
                journal
                    .append_pending(&Rec::Epoch { epoch: state.epoch })
                    .is_err()
            );
        }

        let fault = DurabilityFault::after(0);
        let error = volume.checkpoint().unwrap_err();
        assert!(error.to_string().contains("injected"), "{error}");
        drop(fault);
        assert_eq!(std::fs::read(mount.journal_path()).unwrap(), before);
        assert!(
            !mount
                .journal_path()
                .with_file_name("journal.v2.tmp")
                .exists()
        );

        let retried = volume.checkpoint().unwrap();
        assert!(retried.unchanged);
        assert_eq!(retried.snapshot_id, base);
        std::mem::forget(volume);
        let restarted = mount.mount_with_base_and_compact_at(Some(base), u64::MAX);
        assert!(restarted.lookup(ROOT_INO, b"checkpointed").is_ok());
    }

    #[test]
    fn put_batch_exchange_sync_failures_replay_the_live_exchange() {
        for split in FRAME_REGION_SPLITS {
            let mount = TestMount::new();
            let volume = mount.mount();
            let tree = exchange_tree(&volume);
            volume.sync().unwrap();
            let control = fail_next_operation(&volume, split);

            exchange(&volume, tree.parent).unwrap();
            assert_eq!(
                volume.lookup(ROOT_INO, b"left").unwrap().ino,
                tree.right,
                "split at byte {split}"
            );
            assert_eq!(
                volume.lookup(tree.parent, b"right").unwrap().ino,
                tree.left,
                "split at byte {split}"
            );
            assert!(matches!(volume.sync(), Err(Error::Io(_))));
            assert!(matches!(volume.checkpoint(), Err(Error::Io(_))));

            control.recover();
            volume.sync().unwrap();
            let live = journaled_state(&volume);
            std::mem::forget(volume);
            let replayed = mount.mount();
            assert_eq!(journaled_state(&replayed), live, "split at byte {split}");
        }
    }

    #[test]
    fn sealed_sync_failures_resume_before_compaction() {
        for split in FRAME_REGION_SPLITS {
            let mount = TestMount::new();
            let volume = mount.mount_with_compact_at(0);
            let checkpointed = volume
                .create(ROOT_INO, b"checkpointed", Kind::File, 0o600)
                .unwrap();
            volume
                .write(checkpointed.ino, 0, b"kept until Sealed is durable")
                .unwrap();
            volume.sync().unwrap();
            let control = fail_next_operation(&volume, split);

            assert!(matches!(volume.checkpoint(), Err(Error::Io(_))));
            let committed_base = volume.base().expect("the live seal committed");
            assert!(
                mount.data_path(checkpointed.ino).exists(),
                "split at byte {split}: replay data stays until Sealed is durable"
            );
            assert!(matches!(volume.sync(), Err(Error::Io(_))));

            control.recover();
            let retried = volume.checkpoint().unwrap();
            assert!(retried.unchanged);
            assert_eq!(retried.snapshot_id, committed_base);
            assert!(
                !mount.data_path(checkpointed.ino).exists(),
                "split at byte {split}: a durable Sealed record releases replay data"
            );
            let (_, compacted) = Journal::open(&mount.journal_path()).unwrap();
            assert!(matches!(
                compacted.as_slice(),
                [Rec::Header {
                    base: Some(base),
                    ..
                }] if *base == committed_base
            ));

            let live = journaled_state(&volume);
            std::mem::forget(volume);
            let replayed = mount.mount_with_base_and_compact_at(Some(committed_base), 0);
            assert_eq!(journaled_state(&replayed), live, "split at byte {split}");
            assert!(replayed.lookup(ROOT_INO, b"checkpointed").is_ok());
        }
    }

    #[test]
    fn failed_compaction_publication_fences_volume_until_proven_durable() {
        use DurabilityOp::{DirectorySync, FileSync, Rename};

        let mount = TestMount::new();
        let volume = mount.mount_with_compact_at(0);
        let first = volume.checkpoint().unwrap();
        assert!(!first.unchanged);

        let fault = DurabilityFault::after(3);
        let first_error = volume.checkpoint().unwrap_err().to_string();
        assert!(
            first_error.contains("injected DirectorySync"),
            "{first_error}"
        );
        assert_eq!(
            fault.operations(),
            [FileSync, FileSync, Rename, DirectorySync]
        );
        drop(fault);

        assert_eq!(
            volume
                .create(ROOT_INO, b"must-not-publish", Kind::File, 0o600)
                .unwrap_err()
                .to_string(),
            first_error
        );
        assert!(matches!(
            volume.lookup(ROOT_INO, b"must-not-publish"),
            Err(Error::Fs(Errno::NoEnt))
        ));

        for retry_fail_at in [0, 1] {
            let retry = DurabilityFault::after(retry_fail_at);
            assert_eq!(volume.checkpoint().unwrap_err().to_string(), first_error);
            assert_eq!(
                retry.operations(),
                [FileSync, DirectorySync][..=retry_fail_at]
            );
            drop(retry);
            assert_eq!(
                volume
                    .state
                    .read()
                    .journal_status()
                    .unwrap_err()
                    .to_string(),
                first_error
            );
        }

        let retry = DurabilityFault::after(usize::MAX);
        volume.sync().unwrap();
        assert_eq!(
            retry.operations(),
            [FileSync, DirectorySync, FileSync],
            "sync must prove the replacement before reporting success"
        );
        drop(retry);

        volume
            .create(ROOT_INO, b"after-recovery", Kind::File, 0o600)
            .unwrap();
        volume.sync().unwrap();
        std::mem::forget(volume);
        let restarted = mount.mount_with_base_and_compact_at(Some(first.snapshot_id), 0);
        assert!(restarted.lookup(ROOT_INO, b"after-recovery").is_ok());
        assert!(matches!(
            restarted.lookup(ROOT_INO, b"must-not-publish"),
            Err(Error::Fs(Errno::NoEnt))
        ));
    }

    #[test]
    fn relayer_budget_uses_checked_counters() {
        let mut budget = RelayerBudget::default();
        budget.block_refs(RELAYER_MAX_BLOCK_REFS).unwrap();
        assert!(matches!(
            budget.block_refs(1),
            Err(Error::Fs(Errno::TooBig))
        ));

        let mut counter = usize::MAX;
        assert!(matches!(
            RelayerBudget::charge(&mut counter, 1, usize::MAX),
            Err(Error::Fs(Errno::TooBig))
        ));
    }

    #[test]
    fn exchange_nlink_adjustment_accepts_exact_boundaries() {
        assert_eq!(Volume::adjust_nlink(1, -1).unwrap(), 0);
        assert_eq!(Volume::adjust_nlink(u32::MAX - 1, 1).unwrap(), u32::MAX);
        assert_eq!(Volume::adjust_nlink(0, 0).unwrap(), 0);
        assert_eq!(Volume::adjust_nlink(u32::MAX, 0).unwrap(), u32::MAX);
    }

    #[test]
    fn exchange_nlink_underflow_is_atomic_across_sync_and_reopen() {
        let fixture = TestMount::new();
        let volume = fixture.mount();
        let tree = exchange_tree(&volume);
        set_nlinks(&volume, &[(ROOT_INO, 0)]);
        volume.sync().unwrap();
        let before_metadata = metadata(&volume);
        let before_journal = std::fs::read(fixture.journal_path()).unwrap();

        let error = exchange(&volume, tree.parent).unwrap_err();
        assert!(
            matches!(&error, Error::Corrupt(message) if message == "directory link count underflow")
        );
        assert_eq!(error.errno(), libc::EIO);
        assert_eq!(metadata(&volume), before_metadata);
        assert_eq!(volume.lookup(ROOT_INO, b"left").unwrap().ino, tree.left);
        assert_eq!(
            volume.lookup(tree.parent, b"right").unwrap().ino,
            tree.right
        );
        assert_eq!(volume.parent(tree.left).unwrap(), ROOT_INO);
        volume.sync().unwrap();
        assert_eq!(
            std::fs::read(fixture.journal_path()).unwrap(),
            before_journal
        );

        drop(volume);
        let reopened = fixture.mount();
        assert_eq!(metadata(&reopened), before_metadata);
        assert_eq!(reopened.getattr(ROOT_INO).unwrap().nlink, 0);
        assert_eq!(reopened.lookup(ROOT_INO, b"left").unwrap().ino, tree.left);
        assert_eq!(
            reopened.lookup(tree.parent, b"right").unwrap().ino,
            tree.right
        );
    }

    #[test]
    fn exchange_nlink_overflow_is_atomic_across_sync_and_reopen() {
        let fixture = TestMount::new();
        let volume = fixture.mount();
        let tree = exchange_tree(&volume);
        set_nlinks(&volume, &[(tree.parent, u32::MAX)]);
        volume.sync().unwrap();
        let before_metadata = metadata(&volume);
        let before_journal = std::fs::read(fixture.journal_path()).unwrap();

        let error = exchange(&volume, tree.parent).unwrap_err();
        assert!(matches!(error, Error::Fs(Errno::TooManyLinks)));
        assert_eq!(metadata(&volume), before_metadata);
        assert_eq!(volume.lookup(ROOT_INO, b"left").unwrap().ino, tree.left);
        assert_eq!(
            volume.lookup(tree.parent, b"right").unwrap().ino,
            tree.right
        );
        assert_eq!(volume.parent(tree.left).unwrap(), ROOT_INO);
        volume.sync().unwrap();
        assert_eq!(
            std::fs::read(fixture.journal_path()).unwrap(),
            before_journal
        );

        drop(volume);
        let reopened = fixture.mount();
        assert_eq!(metadata(&reopened), before_metadata);
        assert_eq!(reopened.getattr(tree.parent).unwrap().nlink, u32::MAX);
        assert_eq!(reopened.lookup(ROOT_INO, b"left").unwrap().ino, tree.left);
        assert_eq!(
            reopened.lookup(tree.parent, b"right").unwrap().ino,
            tree.right
        );
    }

    #[test]
    fn exchange_nlink_boundaries_survive_sync_and_reopen() {
        let fixture = TestMount::new();
        let volume = fixture.mount();
        let tree = exchange_tree(&volume);
        set_nlinks(&volume, &[(ROOT_INO, 1), (tree.parent, u32::MAX - 1)]);

        exchange(&volume, tree.parent).unwrap();
        assert_eq!(volume.getattr(ROOT_INO).unwrap().nlink, 0);
        assert_eq!(volume.getattr(tree.parent).unwrap().nlink, u32::MAX);
        assert_eq!(volume.lookup(ROOT_INO, b"left").unwrap().ino, tree.right);
        assert_eq!(volume.lookup(tree.parent, b"right").unwrap().ino, tree.left);
        assert_eq!(volume.parent(tree.left).unwrap(), tree.parent);
        volume.sync().unwrap();
        let after_metadata = metadata(&volume);

        drop(volume);
        let reopened = fixture.mount();
        assert_eq!(metadata(&reopened), after_metadata);
        assert_eq!(reopened.getattr(ROOT_INO).unwrap().nlink, 0);
        assert_eq!(reopened.getattr(tree.parent).unwrap().nlink, u32::MAX);
        assert_eq!(reopened.lookup(ROOT_INO, b"left").unwrap().ino, tree.right);
        assert_eq!(
            reopened.lookup(tree.parent, b"right").unwrap().ino,
            tree.left
        );
        assert_eq!(reopened.parent(tree.left).unwrap(), tree.parent);
    }
}
