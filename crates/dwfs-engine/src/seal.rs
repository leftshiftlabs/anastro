//! Sealing: the engine's side of a checkpoint (§13.7, steps 2 and 3 of the
//! flush barrier). Under the volume's write lock, so the snapshot is exactly
//! the tree at that instant (a crash-consistent cut):
//!
//! 1. Dirty blocks of shared files become encrypted blocks, packed in the
//!    order files were first written (§13.8 locality). A block this runner
//!    already holds in a local pack is reused (dedup).
//! 2. The shared overlay is applied to the prolly tree; new nodes go into
//!    packs of their own after the block packs are closed.
//! 3. The ref manifest and snapshot object are written, then a `Sealed`
//!    journal record commits the seal locally.
//!
//! Uploading and the head CAS come after, outside the lock
//! ([`crate::store::Store::upload`]).

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use crate::crypto::{BlockKey, MetaKeys, seal_block};
use crate::error::{Errno, Error, Result};
use crate::ids::{BlockId, EntryId, EntryKind, NodeId, PackId, SnapshotId};
use crate::journal::{Journal, Rec};
use crate::model::{
    BLOCK_LIST_MAX, BLOCK_SIZE, BlockRef, Data, Entry, INLINE_MAX, Ino, Kind, PackHint, key, now_ns,
};
use crate::pack::{PackSize, PackWriter};
use crate::snapshot::{self, BlockDelta, NodeRef, RefManifest, RootRef, SnapshotBody};
use crate::store::Store;
use crate::tree::{self, ChildRef, Node, NodeLoc, PackSlot};
use crate::volume::{EMPTY_ROOT, NODE_AAD, Src, Volume};

const PREFETCH_MAX: usize = 10_000;

#[derive(Debug, Clone)]
pub struct Sealed {
    pub snapshot_id: SnapshotId,
    pub parent: Option<SnapshotId>,
    pub epoch: u64,
    pub manifest: RefManifest,
    /// Nothing changed since the parent: `snapshot_id` is the parent and no
    /// object was written.
    pub unchanged: bool,
    pub packs_written: Vec<PackId>,
    pub blocks_written: u64,
    /// Journal flush (`checkpoint.flush_ms`).
    pub flush: Duration,
    pub seal: Duration,
}

/// A run of packs being written; `slot` names the open one.
struct PackSeq<'a> {
    store: &'a Store,
    size: PackSize,
    cur: PackWriter,
    slot: u32,
    ids: HashMap<u32, PackId>,
    written: Vec<PackId>,
}

impl<'a> PackSeq<'a> {
    fn new(store: &'a Store, size: PackSize) -> Self {
        Self {
            store,
            size,
            cur: PackWriter::new(),
            slot: 0,
            ids: HashMap::new(),
            written: Vec::new(),
        }
    }

    fn close(&mut self) -> Result<()> {
        if self.cur.is_empty() {
            return Ok(());
        }
        let p = std::mem::take(&mut self.cur).finish();
        self.store.write_pack(&p)?;
        self.ids.insert(self.slot, p.id);
        self.written.push(p.id);
        self.slot += 1;
        Ok(())
    }

    fn add(&mut self, kind: EntryKind, id: [u8; 32], ct: &[u8]) -> Result<(u32, u64)> {
        if self.cur.would_exceed(ct.len(), self.size.max) {
            self.close()?;
        }
        let slot = self.slot;
        let off = self.cur.add(kind, id, ct);
        if self.cur.len() >= self.size.target {
            self.close()?;
        }
        Ok((slot, off))
    }
}

struct NodePacks<'a> {
    seq: PackSeq<'a>,
    meta: &'a MetaKeys,
    lens: HashMap<NodeId, u32>,
}

impl NodePacks<'_> {
    fn encrypt(&self, node: &Node) -> Vec<u8> {
        let ids = &self.seq.ids;
        self.meta.seal(
            NODE_AAD,
            &node.encode(Some(self.seq.slot), &|s| ids.get(&s).copied()),
        )
    }
}

impl tree::NodeSink for NodePacks<'_> {
    fn store(&mut self, node: &Node) -> Result<ChildRef> {
        let mut ct = self.encrypt(node);
        if self.seq.cur.would_exceed(ct.len(), self.seq.size.max) {
            self.seq.close()?;
            ct = self.encrypt(node);
        }
        let id = NodeId(*blake3::hash(&ct).as_bytes());
        let (slot, offset) = self.seq.add(EntryKind::Node, id.0, &ct)?;
        self.lens.insert(id, ct.len() as u32);
        Ok(ChildRef {
            id,
            loc: Some(NodeLoc {
                pack: PackSlot::Open(slot),
                offset,
                len: ct.len() as u32,
            }),
        })
    }
}

enum Placed {
    Pack(PackId),
    Open(u32),
}

struct NewBlock {
    id: BlockId,
    key: BlockKey,
    len: u32,
    at: Placed,
    offset: u64,
}

fn refs_of(e: &Option<Entry>) -> Vec<BlockRef> {
    match e {
        Some(Entry::Block(r)) => vec![*r],
        Some(Entry::Inode(i)) => match &i.data {
            Data::Blocks(l) => l.iter().flatten().copied().collect(),
            _ => Vec::new(),
        },
        _ => Vec::new(),
    }
}

impl Volume {
    /// Seals the open tree into a snapshot.
    pub fn checkpoint(&self) -> Result<Sealed> {
        if self.branch.is_none() {
            return Err(Errno::ReadOnly.into());
        }
        // Close admission before taking the tree lock. This drains writers
        // that passed their writable check and keeps the sealed cut stable
        // through its journal commit.
        let _admission = self.admission.write();
        if self.read_only.load(Ordering::SeqCst) {
            return Err(Errno::ReadOnly.into());
        }
        self.check_data_fence()?;
        let c = &self.c;
        let ck = c
            .keys
            .chunk
            .as_ref()
            .ok_or_else(|| Error::Key("sealing needs the org chunk key".into()))?;
        let checkpoint_span = tracing::trace_span!(
            "dwfs_checkpoint",
            branch = %self.branch.expect("read-write volumes have a branch")
        );
        let _checkpoint_span = checkpoint_span.enter();
        let t0 = Instant::now();
        let mut st = self.state.write();
        // A caller's earlier syncfs cannot cover a writer that reaches the
        // volume before this lock. Prove every data file and newly created
        // data-file name durable before publishing their journal records.
        c.data()?.sync_all()?;
        if let Some(j) = &st.journal
            && let Err(error) = j.lock().prepare_checkpoint()
        {
            self.journal_fenced.store(true, Ordering::SeqCst);
            return Err(error);
        }
        self.journal_fenced.store(false, Ordering::SeqCst);
        st.pending_data_removals.mark_durable();
        self.finish_data_removals(&mut st)?;
        let flush = t0.elapsed();
        let t1 = Instant::now();

        let mut inos: Vec<(u64, Ino)> = Vec::new();
        for ino in st.dirty.keys() {
            if st.inode(c, *ino).is_ok_and(|i| i.layer.is_shared()) {
                inos.push((st.touch.get(ino).copied().unwrap_or(u64::MAX), *ino));
            }
        }
        inos.sort();
        let sealed_inos: Vec<Ino> = inos.into_iter().map(|(_, i)| i).collect();
        if st.shared.is_empty()
            && sealed_inos.is_empty()
            && let Some(base) = st.base
        {
            self.compact_journal_if_needed(&st, base, st.epoch)?;
            return Ok(Sealed {
                snapshot_id: base,
                parent: Some(base),
                epoch: st.epoch,
                manifest: RefManifest::default(),
                unchanged: true,
                packs_written: Vec::new(),
                blocks_written: 0,
                flush,
                seal: t1.elapsed(),
            });
        }

        // 1. Blocks.
        let data = c.data()?;
        let mut packs = PackSeq::new(&c.store, self.pack_size);
        let mut reused = BTreeSet::new();
        let mut seen: HashMap<BlockId, (Placed, u64)> = HashMap::new();
        let mut new: HashMap<Ino, BTreeMap<u64, Option<NewBlock>>> = HashMap::new();
        let mut blocks_written = 0;
        for &ino in &sealed_inos {
            let Ok(i) = st.inode(c, ino) else { continue };
            if !i.layer.is_shared() || i.kind != Kind::File || i.size <= INLINE_MAX {
                continue;
            }
            let nb = i.size.div_ceil(BLOCK_SIZE);
            let idxs: Vec<u64> = st.dirty[&ino].range(..nb).copied().collect();
            let out = new.entry(ino).or_default();
            for idx in idxs {
                let len = (i.size - idx * BLOCK_SIZE).min(BLOCK_SIZE) as usize;
                let mut buf = vec![0u8; len];
                data.read(ino, idx * BLOCK_SIZE, &mut buf)?;
                if buf.iter().all(|&b| b == 0) {
                    out.insert(idx, None);
                    continue;
                }
                let id = ck.block_id(&buf);
                let bkey = ck.block_key(&id);
                let (at, offset) = if let Some((p, off)) = seen.get(&id) {
                    (
                        match p {
                            Placed::Pack(p) => Placed::Pack(*p),
                            Placed::Open(s) => Placed::Open(*s),
                        },
                        *off,
                    )
                } else if let Some((p, off, _)) = c.store.local_location(&EntryId::block(id)) {
                    reused.insert(p);
                    seen.insert(id, (Placed::Pack(p), off));
                    (Placed::Pack(p), off)
                } else {
                    let (slot, off) =
                        packs.add(EntryKind::Block, id.0, &seal_block(&bkey, &buf))?;
                    blocks_written += 1;
                    seen.insert(id, (Placed::Open(slot), off));
                    (Placed::Open(slot), off)
                };
                out.insert(
                    idx,
                    Some(NewBlock {
                        id,
                        key: bkey,
                        len: len as u32,
                        at,
                        offset,
                    }),
                );
            }
        }
        packs.close()?;
        let resolve = |b: &NewBlock| BlockRef {
            id: b.id,
            key: b.key,
            len: b.len,
            hint: Some(PackHint {
                pack: match b.at {
                    Placed::Pack(p) => p,
                    Placed::Open(s) => packs.ids[&s],
                },
                offset: b.offset,
            }),
        };

        // 2. New file records over the shared overlay.
        let mut fin = st.shared.clone();
        for &ino in &sealed_inos {
            let Ok(mut i) = st.inode(c, ino) else {
                continue;
            };
            if !i.layer.is_shared() || i.kind != Kind::File {
                continue;
            }
            let ext = |st: &crate::volume::State| -> Result<Vec<Vec<u8>>> {
                Ok(st
                    .scan(c, &key::blocks(ino), None, usize::MAX)?
                    .into_iter()
                    .map(|(k, _)| k)
                    .collect())
            };
            let nb = i.size.div_ceil(BLOCK_SIZE);
            let mine = new.remove(&ino).unwrap_or_default();
            if i.size <= INLINE_MAX {
                let mut content = Vec::with_capacity(i.size as usize);
                for idx in 0..nb {
                    content.extend(st.block_bytes(c, ino, &i, idx)?);
                }
                if i.data == Data::External {
                    for k in ext(&st)? {
                        fin.insert(k, None);
                    }
                }
                i.data = Data::Inline(content);
            } else if nb as usize <= BLOCK_LIST_MAX {
                let mut list = Vec::with_capacity(nb as usize);
                for idx in 0..nb {
                    list.push(match mine.get(&idx) {
                        Some(b) => b.as_ref().map(resolve),
                        None => match st.src(c, ino, &i, idx)? {
                            Src::Ref(r) => Some(r),
                            _ => None,
                        },
                    });
                }
                if i.data == Data::External {
                    for k in ext(&st)? {
                        fin.insert(k, None);
                    }
                }
                i.data = Data::Blocks(list);
            } else {
                if let Data::Blocks(list) = &i.data {
                    for (idx, r) in list.iter().enumerate() {
                        if let Some(r) = r
                            && !mine.contains_key(&(idx as u64))
                        {
                            fin.insert(key::block(ino, idx as u64), Some(Entry::Block(*r)));
                        }
                    }
                }
                for (idx, b) in &mine {
                    fin.insert(
                        key::block(ino, *idx),
                        b.as_ref().map(|b| Entry::Block(resolve(b))),
                    );
                }
                i.data = Data::External;
            }
            fin.insert(key::inode(ino), Some(Entry::Inode(Box::new(i))));
        }

        // Block reference deltas for GC and accounting.
        let mut deltas: BTreeMap<BlockId, (u32, i64)> = BTreeMap::new();
        for (k, v) in &fin {
            if k[0] != key::INODE && k[0] != key::BLOCK {
                continue;
            }
            for r in refs_of(&st.get_base(c, k)?) {
                deltas.entry(r.id).or_insert((r.len, 0)).1 -= 1;
            }
            for r in refs_of(v) {
                deltas.entry(r.id).or_insert((r.len, 0)).1 += 1;
            }
        }

        // 3. The tree.
        let changes: Vec<(Vec<u8>, Option<Vec<u8>>)> = fin
            .iter()
            .map(|(k, v)| (k.clone(), v.as_ref().map(Entry::encode)))
            .collect();
        let mut sink = NodePacks {
            seq: PackSeq::new(&c.store, self.pack_size),
            meta: &c.keys.meta,
            lens: HashMap::new(),
        };
        let applied = tree::apply(c, &c.keys.meta.chunk_salt, &st.root, changes, &mut sink)?;
        sink.seq.close()?;
        let mut root = applied.root;
        if let Some(l) = &mut root.loc
            && let PackSlot::Open(s) = l.pack
        {
            l.pack = PackSlot::Id(sink.seq.ids[&s]);
        }

        let mut packs_listed: BTreeSet<PackId> = reused;
        packs_listed.extend(packs.written.iter().copied());
        packs_listed.extend(sink.seq.written.iter().copied());
        let manifest = RefManifest {
            nodes_added: applied
                .added
                .iter()
                .filter(|id| **id != EMPTY_ROOT.id)
                .map(|id| NodeRef {
                    id: *id,
                    len: sink.lens[id],
                })
                .collect(),
            nodes_removed: applied
                .removed
                .iter()
                .filter(|id| **id != EMPTY_ROOT.id)
                .copied()
                .collect(),
            blocks: deltas
                .into_iter()
                .filter(|(_, (_, d))| *d != 0)
                .map(|(id, (len, refs))| BlockDelta { id, len, refs })
                .collect(),
            packs: packs_listed.into_iter().collect(),
        };
        let mut prefetch: Vec<Ino> = self.touched.lock().iter().copied().collect();
        prefetch.sort();
        prefetch.truncate(PREFETCH_MAX);
        let body = SnapshotBody {
            root: RootRef::from_child(&root),
            next_ino: st.next_ino,
            sealed_at_ns: now_ns(),
            org: c.org,
            lineage: c.lineage,
            branch: self.branch,
            prefetch,
        };
        let parent = st.base;
        let epoch = st.epoch;
        let (id, bytes) = snapshot::build(&c.keys.meta, parent, epoch, &manifest, &body);
        c.store.write_snapshot(&id, &bytes)?;

        let removal_candidates: Vec<(Ino, u64)> = sealed_inos
            .iter()
            .map(|&ino| Ok((ino, st.inode(c, ino)?.generation)))
            .collect::<Result<_>>()?;
        let prepared_removals = st.prepare_data_removals(c, &removal_candidates)?;

        // A normal seal uses reserved capacity for its replay commit point.
        // If normal admission already rejected part of a logical operation,
        // leave that prefix uncommitted and publish the complete live state
        // with one out-of-place rewrite instead.
        let rewrite_commit = st
            .journal
            .as_ref()
            .expect("read-write volumes have a journal")
            .lock()
            .rejected_normal_append();
        if !rewrite_commit {
            let mut j = st
                .journal
                .as_ref()
                .expect("read-write volumes have a journal")
                .lock();
            if let Err(error) = j.append_recovery_pending(&Rec::Sealed { snapshot: id }) {
                drop(j);
                st.cancel_data_removals(c, prepared_removals);
                return Err(error);
            }
        }
        st.base = Some(id);
        st.root = root;
        st.shared.clear();
        st.touch.clear();
        for ino in &sealed_inos {
            st.dirty.remove(ino);
        }
        st.commit_data_removals(prepared_removals);
        self.touched.lock().clear();
        if rewrite_commit {
            self.rewrite_journal(&st, id, epoch)?;
        } else {
            let mut j = st
                .journal
                .as_ref()
                .expect("read-write volumes have a journal")
                .lock();
            j.sync_recovery()?;
        }
        st.pending_data_removals.mark_durable();
        self.finish_data_removals(&mut st)?;
        self.compact_journal_if_needed(&st, id, epoch)?;
        self.journal_fenced.store(false, Ordering::SeqCst);
        let mut packs_written = packs.written.clone();
        packs_written.extend(sink.seq.written.iter().copied());
        Ok(Sealed {
            snapshot_id: id,
            parent,
            epoch,
            manifest,
            unchanged: false,
            packs_written,
            blocks_written,
            flush,
            seal: t1.elapsed(),
        })
    }

    fn compact_journal_if_needed(
        &self,
        st: &crate::volume::State,
        base: SnapshotId,
        epoch: u64,
    ) -> Result<()> {
        if st.journal.as_ref().is_none_or(|journal| {
            let journal = journal.lock();
            journal.len() <= self.compact_at && !journal.recovery_rewrite_needed()
        }) {
            return Ok(());
        }
        self.rewrite_journal(st, base, epoch)
    }

    fn rewrite_journal(
        &self,
        st: &crate::volume::State,
        base: SnapshotId,
        epoch: u64,
    ) -> Result<()> {
        let header = Journal::header(
            self.c.org,
            self.c.lineage,
            self.branch.expect("read-write volumes have a branch"),
            Some(base),
            epoch,
        );
        let records = st.dump(header);
        st.journal
            .as_ref()
            .expect("read-write volumes have a journal")
            .lock()
            .rewrite(records)
    }
}
