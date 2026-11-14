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

use lru::LruCache;
use parking_lot::{Mutex, RwLock};
use uuid::Uuid;

use crate::crypto::{VolumeKeys, open_block};
use crate::data::DataFiles;
use crate::error::{Errno, Error, Result};
use crate::ids::{BlockId, EntryId, NodeId, SnapshotId};
use crate::journal::{Journal, JournalPut, Rec};
use crate::model::{
    BLOCK_SIZE, BlockRef, Data, Dirent, Entry, INLINE_MAX, Ino, Inode, Kind, Layer, NAME_MAX,
    ROOT_INO, XATTR_VALUE_MAX, key, now_ns,
};
use crate::names;
use crate::pack::PackSize;
use crate::remote::{LocationIndex, Remote};
use crate::store::Store;
use crate::tree::{self, ChildRef, Node, NodeSource, PackSlot};
use crate::workspace::{self, Rules, WorkspaceConfig};

pub const DEFAULT_COMPACT_AT: u64 = 64 << 20;
/// `.dwfs.toml` is bounded to the same size accepted by hostagent.
const WORKSPACE_CONFIG_MAX: u64 = 1 << 20;
/// Files can't grow past this (`EFBIG`).
pub const MAX_FILE_SIZE: u64 = 1 << 50;
const SYMLINK_MAX: usize = 4096;
const READ_AHEAD_BLOCKS: u64 = 16;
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
    /// First write since the last seal, for pack locality (§13.8).
    pub touch: HashMap<Ino, u64>,
    seq: u64,
    open: HashMap<Ino, u32>,
    /// Its own lock, so `fsync` waits only for writers, not readers.
    pub journal: Option<Mutex<Journal>>,
    /// Multi-key metadata changes collect their journal writes here and emit
    /// one checksummed frame at the commit point.
    journal_batch: Option<Vec<JournalPut>>,
    rules: Option<((Ino, u64, i64), Arc<Rules>)>,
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
            touch: HashMap::new(),
            seq: 0,
            open: HashMap::new(),
            journal: None,
            journal_batch: None,
            rules: None,
        }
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
            batch.push(JournalPut { local, key, val });
            return;
        }
        if let Some(j) = &self.journal {
            j.lock().append(&r);
        }
    }

    fn begin_journal_batch(&mut self) {
        assert!(self.journal_batch.replace(Vec::new()).is_none());
    }

    fn commit_journal_batch(&mut self) {
        let puts = self
            .journal_batch
            .take()
            .expect("a journal batch must be active");
        if !puts.is_empty()
            && let Some(j) = &self.journal
        {
            j.lock().append(&Rec::PutBatch { puts });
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

    fn alloc(&mut self) -> Ino {
        let i = self.next_ino;
        self.next_ino += 1;
        i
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

    /// Makes block `idx` dirty: its current contents go into the data file,
    /// except what the write `[cover.0, cover.1)` is about to replace.
    fn make_dirty(
        &mut self,
        c: &Ctx,
        ino: Ino,
        i: &Inode,
        idx: u64,
        cover: (u64, u64),
    ) -> Result<()> {
        if self.is_dirty(ino, idx) {
            return Ok(());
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
        self.mark_dirty(ino, idx);
        Ok(())
    }

    /// Resizes a file. Bytes past the end of a file are always zero in
    /// every representation, so growing needs no data changes.
    fn truncate(&mut self, c: &Ctx, ino: Ino, i: &mut Inode, new: u64) -> Result<()> {
        let old = i.size;
        if new < old {
            let nb = blocks_for(new);
            if !new.is_multiple_of(BLOCK_SIZE) {
                let idx = new / BLOCK_SIZE;
                if matches!(self.src(c, ino, i, idx)?, Src::Ref(_)) {
                    self.make_dirty(c, ino, i, idx, (0, 0))?;
                }
            }
            self.truncate_dirty(ino, nb);
            match &mut i.data {
                Data::Inline(b) => b.truncate(new as usize),
                Data::Blocks(l) => l.truncate(nb as usize),
                Data::External => {
                    let after = nb.checked_sub(1).map(u64::to_be_bytes);
                    for (k, _) in self.scan(
                        c,
                        &key::blocks(ino),
                        after.as_ref().map(|a| &a[..]),
                        usize::MAX,
                    )? {
                        self.del(&k);
                    }
                }
            }
            if let Some(d) = &c.data {
                d.shrink(ino, new)?;
            }
        } else if new > INLINE_MAX
            && let Data::Inline(b) = &i.data
        {
            if !b.is_empty() {
                self.make_dirty(c, ino, i, 0, (0, 0))?;
            }
            i.data = Data::Blocks(Vec::new());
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

    fn purge(&mut self, c: &Ctx, ino: Ino) -> Result<()> {
        for (k, _) in self.own_keys(c, ino)? {
            self.del(&k);
        }
        self.del(&key::inode(ino));
        self.truncate_dirty(ino, 0);
        self.touch.remove(&ino);
        if let Some(d) = &c.data {
            d.remove(ino);
        }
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
            self.purge(c, ino)?;
        }
        Ok(())
    }

    /// Moves an inode (and, for a directory, its subtree, re-evaluating the
    /// rules below it) to another layer (§13.5).
    fn relayer(&mut self, c: &Ctx, ino: Ino, target: Layer, path: Vec<u8>) -> Result<()> {
        self.plan_relayer(c, ino, target, path)?.apply(self);
        Ok(())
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
    ) -> Result<RelayerPlan> {
        let mut stack = vec![(ino, target, path, true)];
        let mut nodes = Vec::new();
        while let Some((ino, target, path, top)) = stack.pop() {
            let mut inode = self.inode(c, ino)?;
            let old_layer = inode.layer.clone();
            let old_nlink = inode.nlink;
            let keep =
                inode.layer == Layer::Ephemeral || (!top && !inode.is_dir() && inode.nlink > 1);
            let own_keys = if !keep && inode.layer != target {
                self.own_keys(c, ino)?
                    .into_iter()
                    .filter(|(key, _)| {
                        key[0] != key::XATTR
                            || !names::xattr_stripped_from_snapshots(key::rest(key))
                    })
                    .collect()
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
                for (key, entry) in self.scan(c, &key::dirents(ino), None, usize::MAX)? {
                    let Entry::Dirent(dirent) = entry else {
                        continue;
                    };
                    let name = key::rest(&key).to_vec();
                    let child = self.inode(c, dirent.ino)?;
                    let mut child_path = path.clone();
                    child_path.push(b'/');
                    child_path.extend_from_slice(&name);
                    let child_target = match (&rules, child.kind) {
                        (_, Kind::Fifo | Kind::Socket) => Layer::Ephemeral,
                        (Some(rules), kind) if !rules.is_local(&child_path, kind == Kind::Dir) => {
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
                    dirents.push(RelayerDirentPlan {
                        dir: ino,
                        name,
                        dirent,
                        layer: dirent_layer(&inode.layer, &child_layer),
                    });
                    stack.push((dirent.ino, child_target, child_path, false));
                }
                inode.nlink = 2 + subdirs;
            }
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
        let mut max_ino = 0;
        for r in recs {
            match r {
                Rec::Header { base, epoch, .. } => {
                    self.base = base;
                    self.epoch = epoch;
                }
                Rec::Put { local, key, val } => {
                    self.replay_put(local, key, val, &mut max_ino)?;
                }
                Rec::Dirty { ino, idx } => {
                    self.dirty.entry(ino).or_default().insert(idx);
                }
                Rec::Truncate { ino, from } => {
                    if let Some(d) = self.dirty.get_mut(&ino) {
                        d.retain(|&i| i < from);
                    }
                }
                Rec::Sealed { snapshot } => {
                    self.base = Some(snapshot);
                    self.shared.clear();
                    let local = &self.local;
                    self.dirty
                        .retain(|ino, _| local.contains_key(&key::inode(*ino)));
                }
                Rec::Epoch { epoch } => self.epoch = epoch,
                Rec::PutBatch { puts } => {
                    for put in puts {
                        self.replay_put(put.local, put.key, put.val, &mut max_ino)?;
                    }
                }
            }
        }
        self.dirty.retain(|_, d| !d.is_empty());
        if let Some(b) = self.base {
            let body = c.store.read_snapshot(&b)?.open(&c.keys.meta)?;
            self.root = body.root.to_child();
            self.next_ino = body.next_ino;
        }
        self.next_ino = self.next_ino.max(max_ino + 1);
        Ok(())
    }

    fn replay_put(
        &mut self,
        local: bool,
        key: Vec<u8>,
        val: Option<Vec<u8>>,
        max_ino: &mut Ino,
    ) -> Result<()> {
        if key.first() == Some(&key::INODE) {
            *max_ino = (*max_ino).max(key::ino(&key));
        }
        let val = val.map(|v| Entry::decode(&key, &v)).transpose()?;
        match (local, val) {
            (true, Some(v)) => {
                self.local.insert(key, v);
            }
            (true, None) => {
                self.local.remove(&key);
            }
            (false, v) => {
                self.shared.insert(key, v);
            }
        }
        Ok(())
    }

    /// A journal holding exactly the live state, for compaction.
    pub fn dump(&self, header: Rec) -> Vec<Rec> {
        let mut out = vec![header];
        for (k, v) in &self.local {
            out.push(Rec::Put {
                local: true,
                key: k.clone(),
                val: Some(v.encode()),
            });
        }
        for (k, v) in &self.shared {
            out.push(Rec::Put {
                local: false,
                key: k.clone(),
                val: v.as_ref().map(Entry::encode),
            });
        }
        for (ino, d) in &self.dirty {
            for idx in d {
                out.push(Rec::Dirty {
                    ino: *ino,
                    idx: *idx,
                });
            }
        }
        out
    }
}

pub struct Volume {
    pub(crate) c: Ctx,
    pub(crate) state: RwLock<State>,
    pub(crate) branch: Option<Uuid>,
    pub(crate) pack_size: PackSize,
    pub(crate) compact_at: u64,
    pub(crate) touched: Mutex<HashSet<Ino>>,
    paused: AtomicBool,
    reads: Mutex<HashMap<Ino, u64>>,
    owner: Owner,
    prefetch: Vec<Ino>,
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
            .map(|d| DataFiles::new(d.join("data")))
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
                let body = c.store.read_snapshot(&b)?.open(&c.keys.meta)?;
                if body.org != o.org || body.lineage != o.lineage {
                    return Err(Error::Key(format!(
                        "snapshot {b} belongs to another lineage"
                    )));
                }
                st.root = body.root.to_child();
                st.next_ino = body.next_ino;
                *prefetch = body.prefetch;
            }
            Ok(st)
        };

        let mut st = None;
        if let (Some(dir), Some(branch)) = (&vol_dir, branch) {
            let jpath = dir.join("journal");
            if jpath.exists() {
                match Journal::open(&jpath) {
                    Ok((j, recs)) => {
                        let ok = matches!(&recs[0], Rec::Header { org, lineage, branch: b, .. }
                            if *org == o.org && *lineage == o.lineage && *b == branch);
                        let mut s = State::new(epoch);
                        if ok {
                            s.replay(&c, recs)?;
                        }
                        if ok && s.base == o.base {
                            s.journal = Some(Mutex::new(j));
                            if s.epoch != epoch {
                                s.log(Rec::Epoch { epoch });
                                s.epoch = epoch;
                            }
                            st = Some(s);
                        } else {
                            tracing::warn!(branch = %branch, "local state is for another head; starting from the snapshot");
                        }
                    }
                    Err(e) => tracing::warn!(%e, "unreadable journal; starting from the snapshot"),
                }
            }
            let mut s = match st {
                Some(s) => s,
                None => {
                    if let Some(d) = &c.data {
                        for ino in d.list()? {
                            d.remove(ino);
                        }
                    }
                    let mut s = fresh(&c, &mut prefetch)?;
                    s.journal = Some(Mutex::new(Journal::create(
                        &jpath,
                        &Journal::header(o.org, o.lineage, branch, o.base, epoch),
                    )?));
                    if o.base.is_none() {
                        let now = now_ns();
                        s.put_inode(
                            ROOT_INO,
                            Inode {
                                kind: Kind::Dir,
                                mode: 0o755,
                                nlink: 2,
                                size: 0,
                                mtime: now,
                                ctime: now,
                                btime: now,
                                generation: epoch,
                                layer: Layer::Shared,
                                parent: ROOT_INO,
                                name: Vec::new(),
                                data: Data::Inline(Vec::new()),
                            },
                        );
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
                    d.remove(ino);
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
            paused: AtomicBool::new(false),
            reads: Mutex::new(HashMap::new()),
            owner: o.owner,
            prefetch,
        })
    }

    /// The head a runner's local state for `branch` is at (its last local
    /// seal, or the snapshot it was mounted from), so `dwfsd` can tell
    /// whether to resume it after a restart.
    pub fn local_head(state_dir: &Path, branch: Uuid) -> Result<Option<SnapshotId>> {
        let path = state_dir
            .join("volumes")
            .join(branch.to_string())
            .join("journal");
        if !path.exists() {
            return Ok(None);
        }
        let (_, recs) = Journal::open(&path)?;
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

    /// Fetches the data of `inodes` into the caches (blocking; run it on a
    /// background thread after mounting).
    pub fn warm(&self, inodes: &[Ino]) -> Result<()> {
        for &ino in inodes {
            let refs = {
                let st = self.state.read();
                let Ok(i) = st.inode(&self.c, ino) else {
                    continue;
                };
                let mut refs = Vec::new();
                for idx in 0..blocks_for(i.size) {
                    if let Src::Ref(r) = st.src(&self.c, ino, &i, idx)? {
                        refs.push(r);
                    }
                }
                refs
            };
            self.prefetch_refs(&refs);
            for r in refs {
                self.c.block(&r)?;
            }
        }
        Ok(())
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
    /// renewed (§13.7 `pause_after`).
    pub fn set_paused(&self, paused: bool) {
        self.paused.store(paused, Ordering::SeqCst);
    }

    pub fn is_read_only(&self) -> bool {
        self.branch.is_none() || self.paused.load(Ordering::SeqCst)
    }

    fn check_rw(&self) -> Result<()> {
        if self.is_read_only() {
            return Err(Errno::ReadOnly.into());
        }
        Ok(())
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
        self.check_rw()?;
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
        let c = &self.c;
        let mut st = self.state.write();
        let mut i = st.inode(c, ino)?;
        match i.kind {
            Kind::File => {}
            Kind::Dir => return Err(Errno::IsDir.into()),
            _ => return Err(Errno::Inval.into()),
        }
        let inline = matches!(&i.data, Data::Inline(_));
        if inline && first > 0 && i.size > 0 {
            st.make_dirty(c, ino, &i, 0, (0, 0))?;
        }
        for idx in first..=last {
            st.make_dirty(c, ino, &i, idx, (off, end))?;
        }
        c.data()?.write(ino, off, data)?;
        if inline {
            i.data = Data::Blocks(Vec::new());
        }
        let now = now_ns();
        i.size = i.size.max(end);
        i.mtime = now;
        i.ctime = now;
        st.put_inode(ino, i);
        st.touched(ino);
        drop(st);
        self.touched.lock().insert(ino);
        Ok(data.len() as u32)
    }

    pub fn setattr(&self, ino: Ino, s: SetAttr) -> Result<Attr> {
        self.check_rw()?;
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
        let c = &self.c;
        let mut st = self.state.write();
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
        Ok(self.attr(&st, ino, &i))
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
        self.check_rw()?;
        names::validate(name)?;
        let c = &self.c;
        let mut st = self.state.write();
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
        let ino = st.alloc();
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
        Ok(self.attr(&st, ino, &i))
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
        self.check_rw()?;
        names::validate(name)?;
        let c = &self.c;
        let mut st = self.state.write();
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
        Ok(self.attr(&st, ino, &i))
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
        self.check_rw()?;
        let c = &self.c;
        let mut st = self.state.write();
        if !st.inode(c, parent)?.is_dir() {
            return Err(Errno::NotDir.into());
        }
        let d = st.dirent(c, parent, name)?.ok_or(Errno::NoEnt)?;
        let i = st.inode(c, d.ino)?;
        if i.is_dir() {
            return Err(Errno::IsDir.into());
        }
        st.remove_dirent(c, parent, name)?;
        st.drop_link(c, d.ino, i)?;
        Self::touch_dir(&mut st, c, parent, 0)
    }

    pub fn rmdir(&self, parent: Ino, name: &[u8]) -> Result<()> {
        self.check_rw()?;
        let c = &self.c;
        let mut st = self.state.write();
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
        st.purge(c, d.ino)?;
        Self::touch_dir(&mut st, c, parent, -(counted(&dir.layer, &i.layer) as i32))
    }

    /// Renaming between layers moves the inode (and a directory's subtree)
    /// to the new path's layer (§13.5).
    pub fn rename(&self, p1: Ino, n1: &[u8], p2: Ino, n2: &[u8], flags: RenameFlags) -> Result<()> {
        self.check_rw()?;
        names::validate(n1)?;
        names::validate(n2)?;
        if flags.exchange && flags.noreplace {
            return Err(Errno::Inval.into());
        }
        if flags.exchange {
            return self.rename_exchange(p1, n1, p2, n2);
        }
        let c = &self.c;
        let mut st = self.state.write();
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
        if let Some(e) = existing {
            let dst = st.inode(c, e.ino)?;
            st.remove_dirent(c, p2, n2)?;
            if dst.is_dir() {
                st.purge(c, e.ino)?;
                Self::touch_dir(&mut st, c, p2, -(counted(&dir2.layer, &dst.layer) as i32))?;
            } else {
                st.drop_link(c, e.ino, dst)?;
            }
        }
        st.remove_dirent(c, p1, n1)?;
        if target != src.layer {
            let mut path = st.path_of(c, p2)?;
            if !path.is_empty() {
                path.push(b'/');
            }
            path.extend_from_slice(n2);
            st.relayer(c, d.ino, target, path)?;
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
        Ok(())
    }

    /// Atomically swaps two existing directory entries. All lookups and
    /// relayer planning finish before the first mutation. The state write lock
    /// is the in-memory commit boundary, and one journal frame is the replay
    /// commit boundary.
    fn rename_exchange(&self, p1: Ino, n1: &[u8], p2: Ino, n2: &[u8]) -> Result<()> {
        let c = &self.c;
        let mut st = self.state.write();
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

        let src_path = Self::child_path(&st, c, p2, n2)?;
        let dst_path = Self::child_path(&st, c, p1, n1)?;
        let src_plan = st.plan_relayer(c, left.ino, src_target, src_path)?;
        let dst_plan = st.plan_relayer(c, right.ino, dst_target, dst_path)?;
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

        let before_left = i32::from(src.is_dir() && counted(&dir1.layer, &src.layer));
        let after_left = i32::from(dst_after.is_dir() && counted(&dir1.layer, &dst_after.layer));
        let before_right = i32::from(dst.is_dir() && counted(&dir2.layer, &dst.layer));
        let after_right = i32::from(src_after.is_dir() && counted(&dir2.layer, &src_after.layer));
        let left_delta = after_left - before_left;
        let right_delta = after_right - before_right;
        if p1 == p2 {
            dir1.nlink = Self::adjust_nlink(dir1.nlink, left_delta + right_delta);
            dir1.mtime = now;
            dir1.ctime = now;
        } else {
            dir1.nlink = Self::adjust_nlink(dir1.nlink, left_delta);
            dir1.mtime = now;
            dir1.ctime = now;
            dir2.nlink = Self::adjust_nlink(dir2.nlink, right_delta);
            dir2.mtime = now;
            dir2.ctime = now;
        }

        st.begin_journal_batch();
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
        Ok(())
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

    fn adjust_nlink(nlink: u32, delta: i32) -> u32 {
        (i64::from(nlink) + i64::from(delta)).max(0) as u32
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
        self.check_rw()?;
        if name.is_empty() || name.len() > NAME_MAX {
            return Err(Errno::Range.into());
        }
        if value.len() > XATTR_VALUE_MAX {
            return Err(Errno::TooBig.into());
        }
        let c = &self.c;
        let mut st = self.state.write();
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
        Ok(())
    }

    pub fn removexattr(&self, ino: Ino, name: &[u8]) -> Result<()> {
        self.check_rw()?;
        let c = &self.c;
        let mut st = self.state.write();
        let mut i = st.inode(c, ino)?;
        let k = key::xattr(ino, name);
        if st.get(c, &k)?.is_none() {
            return Err(Errno::NoAttr.into());
        }
        st.del(&k);
        i.ctime = now_ns();
        st.put_inode(ino, i);
        Ok(())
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
        let c = &self.c;
        let mut st = self.state.write();
        let Some(n) = st.open.get_mut(&ino) else {
            return Ok(());
        };
        *n -= 1;
        if *n == 0 {
            st.open.remove(&ino);
            if let Ok(i) = st.inode(c, ino)
                && i.nlink == 0
            {
                st.purge(c, ino)?;
            }
        }
        Ok(())
    }

    /// `fsync` means locally durable (§13.6): the file's data, then the
    /// journal.
    pub fn fsync(&self, ino: Ino) -> Result<()> {
        if self.branch.is_none() {
            return Ok(());
        }
        self.c.data()?.sync(ino)?;
        if let Some(j) = &self.state.read().journal {
            j.lock().sync()?;
        }
        Ok(())
    }

    /// Makes everything written so far locally durable.
    pub fn sync(&self) -> Result<()> {
        if self.branch.is_none() {
            return Ok(());
        }
        self.c.data()?.sync_all()?;
        if let Some(j) = &self.state.read().journal {
            j.lock().sync()?;
        }
        Ok(())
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
            Ok(self
                .c
                .store
                .read_snapshot(id)?
                .open(&self.c.keys.meta)?
                .root
                .to_child())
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
        let root = self
            .c
            .store
            .read_snapshot(id)?
            .open(&self.c.keys.meta)?
            .root
            .to_child();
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
        let root = self
            .c
            .store
            .read_snapshot(id)?
            .open(&self.c.keys.meta)?
            .root
            .to_child();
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

/// A clean unmount makes everything durable; a crash keeps what was synced.
impl Drop for Volume {
    fn drop(&mut self) {
        if let Some(d) = &self.c.data
            && let Err(e) = d.sync_all()
        {
            tracing::error!(%e, "syncing data files at unmount");
        }
        if let Some(j) = &self.state.get_mut().journal
            && let Err(e) = j.lock().sync()
        {
            tracing::error!(%e, "syncing the journal at unmount");
        }
    }
}

#[cfg(test)]
mod config_read_tests {
    use super::*;

    #[test]
    fn workspace_config_rejects_huge_declared_size_before_reading() {
        let error = State::read_workspace_config_size(u64::MAX).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("1048576-byte configuration limit")
        );
    }
}
