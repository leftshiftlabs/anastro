//! The metadata tree (§13.3): a prolly tree, i.e. a B-tree whose node
//! boundaries are chosen by content. An entry ends a node when a keyed hash of
//! its key falls under `1/AVG_FANOUT` (or the node reaches
//! [`MAX_NODE_BYTES`]), so the shape depends only on the set of entries, never
//! on the order they were written in. That gives:
//!
//! - O(1) snapshots: a snapshot is a root.
//! - Shared unchanged subtrees across snapshots and forks.
//! - O(changes) updates ([`apply`]: re-chunk from the node before each change
//!   until boundaries line up with the old tree again) and O(changes) diffs
//!   ([`diff`]: subtrees with equal IDs at equal keys are skipped).
//!
//! Interior entries are keyed by their child's first key. A child reference
//! carries a location hint (pack, offset, length); children written into the
//! same pack as their parent say "same pack", since a pack's ID isn't known
//! until it's closed.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::sync::Arc;

use crate::error::{Error, Result};
use crate::ids::{NodeId, PackId};
use crate::limits::{NODE_CIPHERTEXT_MAX, SNAPSHOT_TREE_ENTRIES_MAX, SNAPSHOT_TREE_NODES_MAX};

/// Nodes end once they reach this many encoded bytes, whatever the hash says.
pub const MAX_NODE_BYTES: usize = 64 * 1024;
const AVG_FANOUT: u32 = 32;
const NODE_FORMAT: u8 = 1;

/// The pack a node was written into: a closed pack's ID, or a pack still
/// being written during a seal (resolved when it closes).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PackSlot {
    Id(PackId),
    Open(u32),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct NodeLoc {
    pub pack: PackSlot,
    pub offset: u64,
    pub len: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ChildRef {
    pub id: NodeId,
    pub loc: Option<NodeLoc>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Val {
    Bytes(Vec<u8>),
    Child(ChildRef),
}

impl Val {
    fn encoded_len(&self) -> usize {
        match self {
            Val::Bytes(b) => b.len() + 3,
            Val::Child(_) => 32 + 1 + 32 + 10 + 5,
        }
    }

    pub fn child(&self) -> Result<&ChildRef> {
        match self {
            Val::Child(c) => Ok(c),
            Val::Bytes(_) => Err(Error::corrupt("leaf value in an interior node")),
        }
    }

    pub fn bytes(&self) -> Result<&[u8]> {
        match self {
            Val::Bytes(b) => Ok(b),
            Val::Child(_) => Err(Error::corrupt("child reference in a leaf")),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Node {
    pub level: u8,
    pub entries: Vec<(Vec<u8>, Val)>,
}

impl Node {
    /// Plaintext encoding (before encryption with the LMK).
    ///
    /// `own` is the open pack this node is being written into: child hints
    /// pointing there are written as "same pack". `resolve` gives the IDs of
    /// packs closed earlier in the same seal.
    pub fn encode(&self, own: Option<u32>, resolve: &dyn Fn(u32) -> Option<PackId>) -> Vec<u8> {
        let mut out = Vec::with_capacity(64 + self.entries.len() * 48);
        out.push(NODE_FORMAT);
        out.push(self.level);
        put_uvarint(&mut out, self.entries.len() as u64);
        for (k, v) in &self.entries {
            put_uvarint(&mut out, k.len() as u64);
            out.extend_from_slice(k);
            match v {
                Val::Bytes(b) => {
                    put_uvarint(&mut out, b.len() as u64);
                    out.extend_from_slice(b);
                }
                Val::Child(c) => {
                    out.extend_from_slice(&c.id.0);
                    let pack = c.loc.and_then(|l| match l.pack {
                        PackSlot::Open(s) if Some(s) == own => Some((l, None)),
                        PackSlot::Open(s) => resolve(s).map(|p| (l, Some(p))),
                        PackSlot::Id(p) => Some((l, Some(p))),
                    });
                    match pack {
                        None => out.push(0),
                        Some((l, p)) => {
                            match p {
                                None => out.push(1),
                                Some(p) => {
                                    out.push(2);
                                    out.extend_from_slice(&p.0);
                                }
                            }
                            put_uvarint(&mut out, l.offset);
                            put_uvarint(&mut out, l.len as u64);
                        }
                    }
                }
            }
        }
        out
    }

    /// `own_pack` is the pack the node was read from, for "same pack" hints.
    pub fn decode(bytes: &[u8], own_pack: Option<PackId>) -> Result<Node> {
        let mut r = Reader(bytes);
        let format = r.u8()?;
        if format != NODE_FORMAT {
            return Err(Error::Format(format!("tree node {format}")));
        }
        let level = r.u8()?;
        let n = usize::try_from(r.uvarint()?)
            .map_err(|_| Error::corrupt("tree node entry count is not representable"))?;
        let mut entries = Vec::with_capacity(n.min(4096));
        for _ in 0..n {
            let klen = usize::try_from(r.uvarint()?)
                .map_err(|_| Error::corrupt("tree key length is not representable"))?;
            let k = r.take(klen)?.to_vec();
            let v = if level == 0 {
                let vlen = usize::try_from(r.uvarint()?)
                    .map_err(|_| Error::corrupt("tree value length is not representable"))?;
                Val::Bytes(r.take(vlen)?.to_vec())
            } else {
                let id = NodeId(r.take(32)?.try_into().unwrap());
                let tag = r.u8()?;
                let pack = match tag {
                    0 => None,
                    1 => Some(own_pack),
                    2 => Some(Some(PackId(r.take(32)?.try_into().unwrap()))),
                    _ => return Err(Error::corrupt("child hint tag")),
                };
                let loc = match pack {
                    None => None,
                    Some(p) => {
                        let offset = r.uvarint()?;
                        let len = u32::try_from(r.uvarint()?)
                            .map_err(|_| Error::corrupt("child location length overflows"))?;
                        if len == 0 || u64::from(len) > NODE_CIPHERTEXT_MAX {
                            return Err(Error::corrupt("child location length exceeds limit"));
                        }
                        offset
                            .checked_add(u64::from(len))
                            .ok_or_else(|| Error::corrupt("child location overflows"))?;
                        p.map(|p| NodeLoc {
                            pack: PackSlot::Id(p),
                            offset,
                            len,
                        })
                    }
                };
                Val::Child(ChildRef { id, loc })
            };
            entries.push((k, v));
        }
        if !r.0.is_empty() {
            return Err(Error::corrupt("trailing bytes in tree node"));
        }
        if entries.windows(2).any(|pair| pair[0].0 >= pair[1].0) {
            return Err(Error::corrupt("tree node keys are not strictly ordered"));
        }
        Ok(Node { level, entries })
    }

    fn child_index(&self, key: &[u8]) -> usize {
        self.entries
            .partition_point(|e| e.0.as_slice() <= key)
            .saturating_sub(1)
    }
}

pub(crate) fn put_uvarint(out: &mut Vec<u8>, mut v: u64) {
    while v >= 0x80 {
        out.push((v as u8) | 0x80);
        v >>= 7;
    }
    out.push(v as u8);
}

pub(crate) struct Reader<'a>(pub &'a [u8]);

impl<'a> Reader<'a> {
    pub fn u8(&mut self) -> Result<u8> {
        Ok(self.take(1)?[0])
    }

    pub fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        if self.0.len() < n {
            return Err(Error::corrupt("truncated encoding"));
        }
        let (a, b) = self.0.split_at(n);
        self.0 = b;
        Ok(a)
    }

    pub fn uvarint(&mut self) -> Result<u64> {
        let mut v = 0u64;
        for (index, shift) in (0..64).step_by(7).enumerate() {
            let b = self.u8()?;
            if shift == 63 && b > 1 {
                return Err(Error::corrupt("varint overflows"));
            }
            v |= ((b & 0x7f) as u64) << shift;
            if b < 0x80 {
                if index != 0 && b == 0 {
                    return Err(Error::corrupt("noncanonical varint"));
                }
                return Ok(v);
            }
        }
        Err(Error::corrupt("varint too long"))
    }
}

pub trait NodeSource {
    fn load(&self, r: &ChildRef) -> Result<Arc<Node>>;
}

pub trait NodeSink {
    /// Encrypts and stores a new node, returning its reference.
    fn store(&mut self, node: &Node) -> Result<ChildRef>;
}

fn is_boundary(salt: &[u8; 32], level: u8, key: &[u8]) -> bool {
    let mut h = blake3::Hasher::new_keyed(salt);
    h.update(&[level]);
    h.update(key);
    let x = u32::from_le_bytes(h.finalize().as_bytes()[..4].try_into().unwrap());
    x < u32::MAX / AVG_FANOUT
}

struct Chunker<'a> {
    level: u8,
    salt: &'a [u8; 32],
    cur: Vec<(Vec<u8>, Val)>,
    bytes: usize,
    out: Vec<Node>,
}

impl<'a> Chunker<'a> {
    fn new(level: u8, salt: &'a [u8; 32]) -> Self {
        Self {
            level,
            salt,
            cur: Vec::new(),
            bytes: 0,
            out: Vec::new(),
        }
    }

    fn push(&mut self, k: Vec<u8>, v: Val) {
        self.bytes += k.len() + 2 + v.encoded_len();
        let boundary = self.bytes >= MAX_NODE_BYTES || is_boundary(self.salt, self.level, &k);
        self.cur.push((k, v));
        if boundary {
            self.out.push(Node {
                level: self.level,
                entries: std::mem::take(&mut self.cur),
            });
            self.bytes = 0;
        }
    }

    fn at_boundary(&self) -> bool {
        self.cur.is_empty()
    }

    fn finish(mut self) -> Vec<Node> {
        if !self.cur.is_empty() {
            self.out.push(Node {
                level: self.level,
                entries: self.cur,
            });
        }
        self.out
    }
}

/// A position on one level of a tree: the path from the root down to a node
/// at `level`.
struct Cursor<'a> {
    src: &'a dyn NodeSource,
    root: ChildRef,
    level: u8,
    /// `(node, index of the child we descended into)`; the last node is at
    /// `level` and its index is unused.
    path: Vec<(Arc<Node>, usize)>,
}

impl<'a> Cursor<'a> {
    fn new(src: &'a dyn NodeSource, root: ChildRef, root_node: Arc<Node>, level: u8) -> Self {
        Self {
            src,
            root,
            level,
            path: vec![(root_node, 0)],
        }
    }

    fn load_child(&self, n: &Node, idx: usize) -> Result<Arc<Node>> {
        let c = n.entries[idx].1.child()?;
        let child = self.src.load(c)?;
        if child.level + 1 != n.level {
            return Err(Error::corrupt("tree levels are inconsistent"));
        }
        Ok(child)
    }

    fn seek(&mut self, key: &[u8]) -> Result<()> {
        self.path.truncate(1);
        loop {
            let n = self.path.last().unwrap().0.clone();
            if n.level <= self.level {
                return Ok(());
            }
            if n.entries.is_empty() {
                return Err(Error::corrupt("empty interior node"));
            }
            let idx = n.child_index(key);
            self.path.last_mut().unwrap().1 = idx;
            let child = self.load_child(&n, idx)?;
            self.path.push((child, 0));
        }
    }

    fn node(&self) -> &Arc<Node> {
        &self.path.last().unwrap().0
    }

    fn node_ref(&self) -> Result<ChildRef> {
        match self.path.len() {
            1 => Ok(self.root),
            n => {
                let (p, idx) = &self.path[n - 2];
                Ok(*p.entries[*idx].1.child()?)
            }
        }
    }

    /// The key the parent level knows this node by.
    fn first_key(&self) -> Vec<u8> {
        match self.path.len() {
            1 => self
                .node()
                .entries
                .first()
                .map(|e| e.0.clone())
                .unwrap_or_default(),
            n => {
                let (p, idx) = &self.path[n - 2];
                p.entries[*idx].0.clone()
            }
        }
    }

    fn next_first_key(&self) -> Option<Vec<u8>> {
        for (n, idx) in self.path[..self.path.len() - 1].iter().rev() {
            if idx + 1 < n.entries.len() {
                return Some(n.entries[idx + 1].0.clone());
            }
        }
        None
    }

    fn advance(&mut self) -> Result<bool> {
        let Some(d) = (0..self.path.len() - 1)
            .rev()
            .find(|&d| self.path[d].1 + 1 < self.path[d].0.entries.len())
        else {
            return Ok(false);
        };
        self.path.truncate(d + 1);
        self.path[d].1 += 1;
        loop {
            let (n, idx) = self.path.last().unwrap().clone();
            if n.level <= self.level {
                return Ok(true);
            }
            let child = self.load_child(&n, idx)?;
            self.path.push((child, 0));
        }
    }
}

/// An old node a region replaced: its key in the parent, reference, contents.
type OldNode = (Vec<u8>, ChildRef, Arc<Node>);

struct Region {
    removed: Vec<OldNode>,
    added: Vec<Node>,
}

fn apply_level(
    src: &dyn NodeSource,
    salt: &[u8; 32],
    root: ChildRef,
    root_node: &Arc<Node>,
    level: u8,
    changes: &[(Vec<u8>, Option<Val>)],
) -> Result<Vec<Region>> {
    let mut regions = Vec::new();
    let mut cur = Cursor::new(src, root, root_node.clone(), level);
    let mut ci = 0;
    while ci < changes.len() {
        cur.seek(&changes[ci].0)?;
        let mut chunker = Chunker::new(level, salt);
        let mut removed = Vec::new();
        loop {
            let node = cur.node().clone();
            removed.push((cur.first_key(), cur.node_ref()?, node.clone()));
            let next = cur.next_first_key();
            let in_node = |k: &[u8]| next.as_deref().is_none_or(|n| k < n);
            let mut ei = 0;
            loop {
                let c = changes.get(ci).filter(|c| in_node(&c.0));
                match (node.entries.get(ei), c) {
                    (None, None) => break,
                    (Some(e), None) => {
                        chunker.push(e.0.clone(), e.1.clone());
                        ei += 1;
                    }
                    (e, Some(c)) => {
                        let ord = e.map_or(std::cmp::Ordering::Greater, |e| e.0.cmp(&c.0));
                        match ord {
                            std::cmp::Ordering::Less => {
                                let e = e.unwrap();
                                chunker.push(e.0.clone(), e.1.clone());
                                ei += 1;
                            }
                            o => {
                                if let Some(v) = &c.1 {
                                    chunker.push(c.0.clone(), v.clone());
                                }
                                if o == std::cmp::Ordering::Equal {
                                    ei += 1;
                                }
                                ci += 1;
                            }
                        }
                    }
                }
            }
            if chunker.at_boundary() || !cur.advance()? {
                break;
            }
        }
        regions.push(Region {
            removed,
            added: chunker.finish(),
        });
    }
    Ok(regions)
}

#[derive(Debug, Clone)]
pub struct Applied {
    pub root: ChildRef,
    /// Nodes written for the new tree.
    pub added: Vec<NodeId>,
    /// Nodes of the old tree that the new one no longer references.
    pub removed: Vec<NodeId>,
}

struct Pending<'a> {
    src: &'a dyn NodeSource,
    new: HashMap<NodeId, Arc<Node>>,
}

impl NodeSource for Pending<'_> {
    fn load(&self, r: &ChildRef) -> Result<Arc<Node>> {
        match self.new.get(&r.id) {
            Some(n) => Ok(n.clone()),
            None => self.src.load(r),
        }
    }
}

/// The empty tree's root: one leaf without entries.
pub fn empty_root(sink: &mut dyn NodeSink) -> Result<ChildRef> {
    sink.store(&Node::default())
}

/// Applies sorted, unique leaf changes (`None` deletes) to the tree at
/// `root`. Unchanged subtrees keep their IDs.
pub fn apply(
    src: &dyn NodeSource,
    salt: &[u8; 32],
    root: &ChildRef,
    changes: Vec<(Vec<u8>, Option<Vec<u8>>)>,
    sink: &mut dyn NodeSink,
) -> Result<Applied> {
    let mut a = apply_changes(src, salt, root, changes, sink)?;
    // A node rewritten byte for byte (an empty root, say) is neither.
    let added: std::collections::HashSet<NodeId> = a.added.iter().copied().collect();
    let both: std::collections::HashSet<NodeId> = a
        .removed
        .iter()
        .filter(|r| added.contains(r))
        .copied()
        .collect();
    a.added.retain(|id| !both.contains(id));
    a.removed.retain(|id| !both.contains(id));
    Ok(a)
}

fn apply_changes(
    src: &dyn NodeSource,
    salt: &[u8; 32],
    root: &ChildRef,
    changes: Vec<(Vec<u8>, Option<Vec<u8>>)>,
    sink: &mut dyn NodeSink,
) -> Result<Applied> {
    let root_node = src.load(root)?;
    let height = root_node.level;
    let mut changes: Vec<(Vec<u8>, Option<Val>)> = changes
        .into_iter()
        .map(|(k, v)| (k, v.map(Val::Bytes)))
        .collect();
    debug_assert!(changes.windows(2).all(|w| w[0].0 < w[1].0));
    let mut pending = Pending {
        src,
        new: HashMap::new(),
    };
    let mut added = Vec::new();
    let mut removed = Vec::new();
    for level in 0..=height {
        if changes.is_empty() {
            return Ok(Applied {
                root: *root,
                added,
                removed,
            });
        }
        let regions = apply_level(src, salt, *root, &root_node, level, &changes)?;
        let mut next = BTreeMap::new();
        for region in regions {
            let mut old: Vec<Option<OldNode>> = region.removed.into_iter().map(Some).collect();
            for o in old.iter().flatten() {
                next.insert(o.0.clone(), None);
            }
            for node in region.added {
                let first = node.entries[0].0.clone();
                let reused = old
                    .iter_mut()
                    .find(|o| o.as_ref().is_some_and(|o| o.2.entries == node.entries))
                    .and_then(Option::take);
                let r = match reused {
                    // Same node at the same key: no change for the parent.
                    // The root level has no parent: its new sequence is
                    // read from `next`, so the node must stay in it.
                    Some(o) if o.0 == first && level < height => {
                        next.remove(&first);
                        continue;
                    }
                    Some(o) => o.1,
                    None => {
                        let r = sink.store(&node)?;
                        pending.new.insert(r.id, Arc::new(node));
                        added.push(r.id);
                        r
                    }
                };
                next.insert(first, Some(Val::Child(r)));
            }
            removed.extend(old.into_iter().flatten().map(|o| o.1.id));
        }
        changes = next.into_iter().collect();
    }
    if changes.is_empty() {
        return Ok(Applied {
            root: *root,
            added,
            removed,
        });
    }
    // `changes` now describes the new sequence at the old root's level.
    let mut seq: Vec<(Vec<u8>, ChildRef)> = Vec::new();
    for (k, v) in changes {
        if let Some(Val::Child(c)) = v {
            seq.push((k, c));
        }
    }
    let mut level = height;
    if seq.is_empty() {
        let r = empty_root(sink)?;
        added.push(r.id);
        return Ok(Applied {
            root: r,
            added,
            removed,
        });
    }
    while seq.len() > 1 {
        level += 1;
        let mut ch = Chunker::new(level, salt);
        for (k, c) in seq.drain(..) {
            ch.push(k, Val::Child(c));
        }
        for node in ch.finish() {
            let first = node.entries[0].0.clone();
            let r = sink.store(&node)?;
            pending.new.insert(r.id, Arc::new(node));
            added.push(r.id);
            seq.push((first, r));
        }
    }
    let mut new_root = seq[0].1;
    loop {
        let n = pending.load(&new_root)?;
        if n.level == 0 || n.entries.len() != 1 {
            break;
        }
        // A root with one child is not canonical: the child is the root.
        added.retain(|id| *id != new_root.id);
        new_root = *n.entries[0].1.child()?;
    }
    Ok(Applied {
        root: new_root,
        added,
        removed,
    })
}

pub fn get(src: &dyn NodeSource, root: &ChildRef, key: &[u8]) -> Result<Option<Vec<u8>>> {
    let mut n = src.load(root)?;
    loop {
        if n.level == 0 {
            return n
                .entries
                .binary_search_by(|e| e.0.as_slice().cmp(key))
                .ok()
                .map(|i| n.entries[i].1.bytes().map(<[u8]>::to_vec))
                .transpose();
        }
        if n.entries.is_empty() {
            return Err(Error::corrupt("empty interior node"));
        }
        let c = *n.entries[n.child_index(key)].1.child()?;
        n = src.load(&c)?;
    }
}

/// Calls `f` for each entry with key `>= start`, in order, until it returns
/// `false`.
pub fn range(
    src: &dyn NodeSource,
    root: &ChildRef,
    start: &[u8],
    mut f: impl FnMut(&[u8], &[u8]) -> Result<bool>,
) -> Result<()> {
    let root_node = src.load(root)?;
    let mut cur = Cursor::new(src, *root, root_node, 0);
    cur.seek(start)?;
    loop {
        let n = cur.node().clone();
        let from = n.entries.partition_point(|e| e.0.as_slice() < start);
        for (k, v) in &n.entries[from..] {
            if !f(k, v.bytes()?)? {
                return Ok(());
            }
        }
        if !cur.advance()? {
            return Ok(());
        }
    }
}

/// Visits every node reachable from `root` (each once per reference).
pub fn walk(
    src: &dyn NodeSource,
    root: &ChildRef,
    f: &mut dyn FnMut(&ChildRef, &Node) -> Result<()>,
) -> Result<()> {
    let n = src.load(root)?;
    f(root, &n)?;
    if n.level > 0 {
        for (_, v) in &n.entries {
            walk(src, v.child()?, f)?;
        }
    }
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ValidationStats {
    pub nodes: usize,
    pub entries: usize,
}

/// Validates the complete shape and ordering of an authenticated tree.
/// Semantic record checks live in `volume`, where inode relationships are
/// available. This pass makes every tree iterator safe to use first.
pub fn validate(src: &dyn NodeSource, root: &ChildRef) -> Result<ValidationStats> {
    struct Validator<'a> {
        src: &'a dyn NodeSource,
        seen: HashSet<NodeId>,
        stats: ValidationStats,
    }

    impl Validator<'_> {
        fn node(&mut self, reference: &ChildRef, root: bool) -> Result<(Vec<u8>, Vec<u8>)> {
            if self.seen.contains(&reference.id) {
                return Err(Error::corrupt(
                    "tree node is cyclic or referenced more than once",
                ));
            }
            self.seen
                .try_reserve(1)
                .map_err(|_| Error::Other("cannot allocate bounded tree validation".into()))?;
            self.seen.insert(reference.id);
            self.stats.nodes = self
                .stats
                .nodes
                .checked_add(1)
                .ok_or_else(|| Error::corrupt("tree node count overflows"))?;
            if self.stats.nodes > SNAPSHOT_TREE_NODES_MAX {
                return Err(Error::corrupt("snapshot tree node count exceeds limit"));
            }

            let node = self.src.load(reference)?;
            self.stats.entries = self
                .stats
                .entries
                .checked_add(node.entries.len())
                .ok_or_else(|| Error::corrupt("tree entry count overflows"))?;
            if self.stats.entries > SNAPSHOT_TREE_ENTRIES_MAX {
                return Err(Error::corrupt("snapshot tree entry count exceeds limit"));
            }
            if node.entries.windows(2).any(|pair| pair[0].0 >= pair[1].0) {
                return Err(Error::corrupt("tree node keys are not strictly ordered"));
            }
            if node.entries.is_empty() {
                if root && node.level == 0 {
                    return Ok((Vec::new(), Vec::new()));
                }
                return Err(Error::corrupt("empty non-root tree node"));
            }
            if root && node.level > 0 && node.entries.len() == 1 {
                return Err(Error::corrupt("tree root has a redundant level"));
            }

            if node.level == 0 {
                if node
                    .entries
                    .iter()
                    .any(|(_, value)| !matches!(value, Val::Bytes(_)))
                {
                    return Err(Error::corrupt("child reference in a leaf node"));
                }
                return Ok((
                    node.entries.first().unwrap().0.clone(),
                    node.entries.last().unwrap().0.clone(),
                ));
            }

            let mut first = None;
            let mut previous_last: Option<Vec<u8>> = None;
            for (key, value) in &node.entries {
                let child = value.child()?;
                let loaded = self.src.load(child)?;
                if loaded.level.checked_add(1) != Some(node.level) {
                    return Err(Error::corrupt("tree levels are inconsistent"));
                }
                drop(loaded);
                let (child_first, child_last) = self.node(child, false)?;
                if child_first != *key {
                    return Err(Error::corrupt(
                        "tree child key does not match its first entry",
                    ));
                }
                if previous_last
                    .as_ref()
                    .is_some_and(|last| last >= &child_first)
                {
                    return Err(Error::corrupt("tree child key ranges overlap"));
                }
                first.get_or_insert(child_first);
                previous_last = Some(child_last);
            }
            Ok((first.unwrap(), previous_last.unwrap()))
        }
    }

    let mut validator = Validator {
        src,
        seen: HashSet::new(),
        stats: ValidationStats {
            nodes: 0,
            entries: 0,
        },
    };
    validator.node(root, true)?;
    Ok(validator.stats)
}

enum Item {
    Entry(Vec<u8>, Vec<u8>),
    Subtree(Vec<u8>, ChildRef),
}

impl Item {
    fn key(&self) -> &[u8] {
        match self {
            Item::Entry(k, _) | Item::Subtree(k, _) => k,
        }
    }
}

fn expand(src: &dyn NodeSource, q: &mut VecDeque<Item>) -> Result<()> {
    let Some(Item::Subtree(_, r)) = q.pop_front() else {
        unreachable!("expand is only called on subtrees")
    };
    let n = src.load(&r)?;
    for (k, v) in n.entries.iter().rev() {
        q.push_front(match v {
            Val::Bytes(b) => Item::Entry(k.clone(), b.clone()),
            Val::Child(c) => Item::Subtree(k.clone(), *c),
        });
    }
    Ok(())
}

/// Calls `f(key, old, new)` for every key whose value differs between the
/// trees at `a` and `b`, in key order. Subtrees with the same ID at the same
/// key are skipped without being read.
pub fn diff(
    src: &dyn NodeSource,
    a: &ChildRef,
    b: &ChildRef,
    mut f: impl FnMut(&[u8], Option<&[u8]>, Option<&[u8]>) -> Result<()>,
) -> Result<()> {
    let mut qa = VecDeque::from([Item::Subtree(Vec::new(), *a)]);
    let mut qb = VecDeque::from([Item::Subtree(Vec::new(), *b)]);
    loop {
        match (qa.front(), qb.front()) {
            (None, None) => return Ok(()),
            (Some(Item::Subtree(ka, ra)), Some(Item::Subtree(kb, rb)))
                if ka == kb && ra.id == rb.id =>
            {
                qa.pop_front();
                qb.pop_front();
            }
            (Some(Item::Subtree(ka, _)), other)
                if other.is_none_or(|o| ka.as_slice() <= o.key()) =>
            {
                expand(src, &mut qa)?
            }
            (other, Some(Item::Subtree(kb, _)))
                if other.is_none_or(|o| kb.as_slice() <= o.key()) =>
            {
                expand(src, &mut qb)?
            }
            (Some(Item::Entry(ka, va)), Some(Item::Entry(kb, vb))) => match ka.cmp(kb) {
                std::cmp::Ordering::Less => {
                    f(ka, Some(va), None)?;
                    qa.pop_front();
                }
                std::cmp::Ordering::Greater => {
                    f(kb, None, Some(vb))?;
                    qb.pop_front();
                }
                std::cmp::Ordering::Equal => {
                    if va != vb {
                        f(ka, Some(va), Some(vb))?;
                    }
                    qa.pop_front();
                    qb.pop_front();
                }
            },
            (Some(Item::Entry(ka, va)), _) => {
                f(ka, Some(va), None)?;
                qa.pop_front();
            }
            (_, Some(Item::Entry(kb, vb))) => {
                f(kb, None, Some(vb))?;
                qb.pop_front();
            }
            _ => unreachable!("subtrees are expanded before entries are compared"),
        }
    }
}

/// An in-memory node store without encryption or locations, for tests and
/// tools.
#[derive(Default)]
pub struct MemNodes {
    pub nodes: HashMap<NodeId, Arc<Node>>,
}

impl NodeSource for MemNodes {
    fn load(&self, r: &ChildRef) -> Result<Arc<Node>> {
        self.nodes
            .get(&r.id)
            .cloned()
            .ok_or_else(|| Error::Missing(format!("node {}", r.id)))
    }
}

impl NodeSink for MemNodes {
    fn store(&mut self, node: &Node) -> Result<ChildRef> {
        let id = NodeId(*blake3::hash(&node.encode(None, &|_| None)).as_bytes());
        self.nodes.insert(id, Arc::new(node.clone()));
        Ok(ChildRef { id, loc: None })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;
    use std::collections::BTreeSet;

    const SALT: [u8; 32] = [9; 32];

    fn build(
        m: &mut MemNodes,
        root: &ChildRef,
        changes: &BTreeMap<Vec<u8>, Option<Vec<u8>>>,
    ) -> Applied {
        let c = changes
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        let src = MemNodes {
            nodes: m.nodes.clone(),
        };
        apply(&src, &SALT, root, c, m).unwrap()
    }

    fn contents(m: &MemNodes, root: &ChildRef) -> BTreeMap<Vec<u8>, Vec<u8>> {
        let mut out = BTreeMap::new();
        range(m, root, &[], |k, v| {
            out.insert(k.to_vec(), v.to_vec());
            Ok(true)
        })
        .unwrap();
        out
    }

    fn reachable(m: &MemNodes, root: &ChildRef) -> BTreeSet<NodeId> {
        let mut out = BTreeSet::new();
        walk(m, root, &mut |r, _| {
            out.insert(r.id);
            Ok(())
        })
        .unwrap();
        out
    }

    fn key() -> impl Strategy<Value = Vec<u8>> {
        prop::collection::vec(0u8..8, 1..6)
    }

    type Batch = Vec<(Vec<u8>, Option<Vec<u8>>)>;

    fn batches() -> impl Strategy<Value = Vec<Batch>> {
        prop::collection::vec(
            prop::collection::vec(
                (
                    key(),
                    prop::option::weighted(0.7, prop::collection::vec(any::<u8>(), 0..40)),
                ),
                0..200,
            ),
            1..6,
        )
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(64))]

        /// The tree matches a map model after every batch, its shape depends
        /// only on its contents (history independence), and the manifest's
        /// added/removed nodes track exactly what's reachable.
        #[test]
        fn model_and_history_independence(batches in batches()) {
            let mut m = MemNodes::default();
            let mut root = empty_root(&mut m).unwrap();
            let mut model = BTreeMap::new();
            for batch in batches {
                let mut changes = BTreeMap::new();
                for (k, v) in batch {
                    changes.insert(k, v);
                }
                for (k, v) in &changes {
                    match v {
                        Some(v) => { model.insert(k.clone(), v.clone()); }
                        None => { model.remove(k); }
                    }
                }
                let before = reachable(&m, &root);
                let out = build(&mut m, &root, &changes);
                let after = reachable(&m, &out.root);
                let added: BTreeSet<_> = out.added.iter().copied().collect();
                let removed: BTreeSet<_> = out.removed.iter().copied().collect();
                prop_assert_eq!(added.len(), out.added.len());
                prop_assert_eq!(removed.len(), out.removed.len());
                prop_assert_eq!(added, &after - &before);
                prop_assert_eq!(removed, &before - &after);
                root = out.root;
                prop_assert_eq!(contents(&m, &root), model.clone());
                for (k, v) in &model {
                    prop_assert_eq!(get(&m, &root, k).unwrap(), Some(v.clone()));
                }

                // Built in one go from empty: the same root.
                let mut fresh = MemNodes::default();
                let empty = empty_root(&mut fresh).unwrap();
                let all = model.iter().map(|(k, v)| (k.clone(), Some(v.clone()))).collect();
                let scratch = build(&mut fresh, &empty, &all);
                prop_assert_eq!(scratch.root.id, root.id);
            }
        }

        #[test]
        fn diff_reports_exactly_the_changes(
            base in prop::collection::btree_map(key(), prop::collection::vec(any::<u8>(), 0..20), 0..300),
            edits in prop::collection::btree_map(key(), prop::option::of(prop::collection::vec(any::<u8>(), 0..20)), 0..40),
        ) {
            let mut m = MemNodes::default();
            let empty = empty_root(&mut m).unwrap();
            let a = build(&mut m, &empty, &base.iter().map(|(k, v)| (k.clone(), Some(v.clone()))).collect()).root;
            let b = build(&mut m, &a, &edits).root;
            let mut expect = BTreeMap::new();
            let mut after = base.clone();
            for (k, v) in &edits {
                match v { Some(v) => { after.insert(k.clone(), v.clone()); } None => { after.remove(k); } }
            }
            for k in base.keys().chain(after.keys()) {
                let (o, n) = (base.get(k), after.get(k));
                if o != n { expect.insert(k.clone(), (o.cloned(), n.cloned())); }
            }
            let mut got = BTreeMap::new();
            diff(&m, &a, &b, |k, o, n| {
                got.insert(k.to_vec(), (o.map(<[u8]>::to_vec), n.map(<[u8]>::to_vec)));
                Ok(())
            }).unwrap();
            prop_assert_eq!(got, expect);
        }
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(16))]

        /// Large values end nodes by size, which must stay history independent too.
        #[test]
        fn size_boundaries_are_history_independent(
            batches in prop::collection::vec(
                prop::collection::vec((key(), prop::option::weighted(0.8, (0usize..30_000).prop_map(|n| vec![7u8; n]))), 0..60),
                1..4,
            )
        ) {
            let mut m = MemNodes::default();
            let mut root = empty_root(&mut m).unwrap();
            let mut model = BTreeMap::new();
            for batch in batches {
                let changes: BTreeMap<_, _> = batch.into_iter().collect();
                for (k, v) in &changes {
                    match v { Some(v) => { model.insert(k.clone(), v.clone()); } None => { model.remove(k); } }
                }
                root = build(&mut m, &root, &changes).root;
                walk(&m, &root, &mut |_, n| {
                    let bytes: usize = n.entries.iter().map(|(k, v)| k.len() + 2 + v.encoded_len()).sum();
                    let last = n.entries.last().map_or(0, |(k, v)| k.len() + 2 + v.encoded_len());
                    assert!(bytes - last < MAX_NODE_BYTES, "a node only passes the size limit with its last entry");
                    Ok(())
                }).unwrap();
                let mut fresh = MemNodes::default();
                let empty = empty_root(&mut fresh).unwrap();
                let all = model.iter().map(|(k, v)| (k.clone(), Some(v.clone()))).collect();
                prop_assert_eq!(build(&mut fresh, &empty, &all).root.id, root.id);
            }
        }
    }

    /// A root leaf that ends on a boundary and stays as it is when a key is
    /// appended after it: the root level has to keep it next to the new leaf.
    #[test]
    fn unchanged_root_leaf_survives_a_split() {
        let k = (0u32..)
            .map(|i| i.to_be_bytes().to_vec())
            .find(|k| is_boundary(&SALT, 0, k))
            .unwrap();
        let mut m = MemNodes::default();
        let empty = empty_root(&mut m).unwrap();
        let a = build(&mut m, &empty, &[(k.clone(), Some(vec![1]))].into()).root;
        let b = build(&mut m, &a, &[(vec![0xff], Some(vec![2]))].into()).root;
        assert_eq!(get(&m, &b, &k).unwrap(), Some(vec![1]));
        assert_eq!(get(&m, &b, &[0xff]).unwrap(), Some(vec![2]));
    }

    #[test]
    fn large_tree_updates_touch_few_nodes() {
        let mut m = MemNodes::default();
        let empty = empty_root(&mut m).unwrap();
        let all: BTreeMap<_, _> = (0u32..50_000)
            .map(|i| (i.to_be_bytes().to_vec(), Some(vec![1u8; 40])))
            .collect();
        let a = build(&mut m, &empty, &all);
        let n = m.load(&a.root).unwrap();
        assert!(
            n.level >= 2,
            "50k entries make a tree of height {}",
            n.level
        );
        let one: BTreeMap<_, _> = [(25_000u32.to_be_bytes().to_vec(), Some(vec![2u8; 40]))].into();
        let b = build(&mut m, &a.root, &one);
        assert!(
            b.added.len() <= 2 * (n.level as usize + 1),
            "added {}",
            b.added.len()
        );
        assert_eq!(b.added.len(), b.removed.len());
    }

    #[test]
    fn node_encoding_round_trips_hints() {
        let p = PackId([3; 32]);
        let node = Node {
            level: 1,
            entries: vec![
                (
                    b"a".to_vec(),
                    Val::Child(ChildRef {
                        id: NodeId([1; 32]),
                        loc: Some(NodeLoc {
                            pack: PackSlot::Open(4),
                            offset: 10,
                            len: 20,
                        }),
                    }),
                ),
                (
                    b"b".to_vec(),
                    Val::Child(ChildRef {
                        id: NodeId([2; 32]),
                        loc: Some(NodeLoc {
                            pack: PackSlot::Id(p),
                            offset: 1,
                            len: 2,
                        }),
                    }),
                ),
                (
                    b"c".to_vec(),
                    Val::Child(ChildRef {
                        id: NodeId([5; 32]),
                        loc: None,
                    }),
                ),
            ],
        };
        let own = PackId([4; 32]);
        let bytes = node.encode(Some(4), &|_| None);
        let back = Node::decode(&bytes, Some(own)).unwrap();
        let Val::Child(c) = &back.entries[0].1 else {
            panic!()
        };
        assert_eq!(c.loc.unwrap().pack, PackSlot::Id(own));
        assert_eq!(back.entries[1], node.entries[1]);
        assert_eq!(back.entries[2], node.entries[2]);
    }

    #[test]
    fn node_decode_rejects_noncanonical_order_and_varints() {
        let unordered = Node {
            level: 0,
            entries: vec![
                (b"b".to_vec(), Val::Bytes(vec![1])),
                (b"a".to_vec(), Val::Bytes(vec![2])),
            ],
        }
        .encode(None, &|_| None);
        assert!(Node::decode(&unordered, None).is_err());

        let duplicate = Node {
            level: 0,
            entries: vec![
                (b"a".to_vec(), Val::Bytes(vec![1])),
                (b"a".to_vec(), Val::Bytes(vec![2])),
            ],
        }
        .encode(None, &|_| None);
        assert!(Node::decode(&duplicate, None).is_err());

        let noncanonical_count = vec![NODE_FORMAT, 0, 0x80, 0];
        assert!(Node::decode(&noncanonical_count, None).is_err());
        let mut overflowing_count = vec![NODE_FORMAT, 0];
        overflowing_count.extend_from_slice(&[0xff; 9]);
        overflowing_count.push(2);
        assert!(Node::decode(&overflowing_count, None).is_err());
    }
}
