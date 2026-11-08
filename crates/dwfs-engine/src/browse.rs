//! Snapshots read by path, without mounting them (§13.11): what `Fs.Diff`
//! and the UI's file browser need. Any volume of the lineage reads any of
//! its snapshots this way, with the LMK alone: block keys are in the tree
//! (§13.3), so a read-only runner can.
//!
//! [`Volume::diff_paths`] turns the tree diff (O(changes), §13.3) into
//! changes by path. Directories name themselves (their inode holds their
//! parent and name); a file whose contents changed but whose directory
//! entry didn't is found by scanning the new tree's directory entries, once
//! per diff.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashMap};

use crate::error::{Errno, Error, Result};
use crate::ids::SnapshotId;
use crate::model::{BLOCK_SIZE, Data, Dirent, Entry, Ino, Inode, Kind, ROOT_INO, key};
use crate::tree::{self, ChildRef};
use crate::volume::Volume;

/// What the runner seals its own caches with (diff results, §13.11).
const CACHE_AAD: &[u8] = b"anastro dwfs v1 runner cache\0";
/// Deeper than any real tree: a loop in parent links is corruption.
const MAX_DEPTH: usize = 4096;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Change {
    Added,
    Deleted,
    Modified,
    Renamed,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Item {
    pub ino: Ino,
    pub kind: Kind,
    pub size: u64,
    pub mode: u16,
    pub mtime: i64,
}

impl Item {
    fn of(ino: Ino, i: &Inode) -> Self {
        Self {
            ino,
            kind: i.kind,
            size: i.size,
            mode: i.mode,
            mtime: i.mtime,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PathChange {
    /// `/`-separated, relative to the root; for a deletion, where it was.
    pub path: Vec<u8>,
    /// Renamed: where it was in the old snapshot.
    pub from: Option<Vec<u8>>,
    pub change: Change,
    /// Its contents (a file's data, a symlink's target) differ.
    pub content: bool,
    pub old: Option<Item>,
    pub new: Option<Item>,
}

/// One snapshot's tree, read by path.
pub struct SnapshotTree<'a> {
    v: &'a Volume,
    root: ChildRef,
    dirs: RefCell<HashMap<Ino, Vec<u8>>>,
}

impl SnapshotTree<'_> {
    pub fn inode(&self, ino: Ino) -> Result<Option<Inode>> {
        match tree::get(&self.v.c, &self.root, &key::inode(ino))? {
            Some(v) => match Entry::decode(&key::inode(ino), &v)? {
                Entry::Inode(i) => Ok(Some(*i)),
                _ => Err(Error::corrupt("an inode key without an inode")),
            },
            None => Ok(None),
        }
    }

    fn dirent(&self, dir: Ino, name: &[u8]) -> Result<Option<Dirent>> {
        let k = key::dirent(dir, name);
        match tree::get(&self.v.c, &self.root, &k)? {
            Some(v) => match Entry::decode(&k, &v)? {
                Entry::Dirent(d) => Ok(Some(d)),
                _ => Err(Error::corrupt("a dirent key without a dirent")),
            },
            None => Ok(None),
        }
    }

    /// The inode at a `/`-separated path (empty: the root), byte-exact.
    pub fn lookup(&self, path: &[u8]) -> Result<(Ino, Inode)> {
        let mut ino = ROOT_INO;
        for part in path.split(|&b| b == b'/').filter(|p| !p.is_empty()) {
            let dir = self.inode(ino)?.ok_or(Error::Fs(Errno::NoEnt))?;
            if !dir.is_dir() {
                return Err(Errno::NotDir.into());
            }
            ino = self.dirent(ino, part)?.ok_or(Error::Fs(Errno::NoEnt))?.ino;
        }
        let i = self.inode(ino)?.ok_or(Error::Fs(Errno::NoEnt))?;
        Ok((ino, i))
    }

    /// A directory's entries in name order, with their inodes.
    pub fn list(&self, dir: Ino) -> Result<Vec<(Vec<u8>, Ino, Inode)>> {
        let prefix = key::dirents(dir);
        let mut ents = Vec::new();
        tree::range(&self.v.c, &self.root, &prefix, |k, v| {
            if !k.starts_with(&prefix) {
                return Ok(false);
            }
            if let Entry::Dirent(d) = Entry::decode(k, v)? {
                ents.push((key::rest(k).to_vec(), d.ino));
            }
            Ok(true)
        })?;
        ents.into_iter()
            .map(|(name, ino)| {
                let i = self
                    .inode(ino)?
                    .ok_or_else(|| Error::corrupt("a dirent to a missing inode"))?;
                Ok((name, ino, i))
            })
            .collect()
    }

    /// Up to `max` bytes of a file (or a symlink's target), from the start;
    /// holes read as zeros.
    pub fn read(&self, ino: Ino, i: &Inode, max: u64) -> Result<Vec<u8>> {
        let want = i.size.min(max);
        let mut out = Vec::with_capacity(want as usize);
        match &i.data {
            Data::Inline(d) => out.extend_from_slice(&d[..(want as usize).min(d.len())]),
            Data::Blocks(list) => {
                for (idx, b) in list.iter().enumerate() {
                    if out.len() as u64 >= want {
                        break;
                    }
                    self.push_block(&mut out, idx as u64, b.as_ref(), i.size)?;
                }
            }
            Data::External => {
                let prefix = key::blocks(ino);
                let mut refs = BTreeMap::new();
                let last = want.div_ceil(BLOCK_SIZE);
                tree::range(&self.v.c, &self.root, &prefix, |k, v| {
                    if !k.starts_with(&prefix) || key::block_index(k) >= last {
                        return Ok(false);
                    }
                    if let Entry::Block(b) = Entry::decode(k, v)? {
                        refs.insert(key::block_index(k), b);
                    }
                    Ok(true)
                })?;
                for idx in 0..last {
                    self.push_block(&mut out, idx, refs.get(&idx), i.size)?;
                }
            }
        }
        out.resize(want as usize, 0);
        Ok(out)
    }

    fn push_block(
        &self,
        out: &mut Vec<u8>,
        idx: u64,
        b: Option<&crate::model::BlockRef>,
        size: u64,
    ) -> Result<()> {
        out.resize((idx * BLOCK_SIZE) as usize, 0);
        match b {
            Some(b) => out.extend_from_slice(&self.v.c.block(b)?),
            None => out.resize((size.min((idx + 1) * BLOCK_SIZE)) as usize, 0),
        }
        Ok(())
    }

    /// A directory's path, by its parent links.
    pub fn dir_path(&self, ino: Ino) -> Result<Vec<u8>> {
        if ino == ROOT_INO {
            return Ok(Vec::new());
        }
        if let Some(p) = self.dirs.borrow().get(&ino) {
            return Ok(p.clone());
        }
        let mut chain = Vec::new();
        let mut cur = ino;
        while cur != ROOT_INO {
            if chain.len() > MAX_DEPTH {
                return Err(Error::corrupt("a directory loop"));
            }
            if let Some(p) = self.dirs.borrow().get(&cur) {
                chain.push(p.clone());
                break;
            }
            let i = self
                .inode(cur)?
                .ok_or_else(|| Error::corrupt("a directory's parent is missing"))?;
            if !i.is_dir() {
                return Err(Error::corrupt("a parent that isn't a directory"));
            }
            chain.push(i.name.clone());
            cur = i.parent;
        }
        chain.reverse();
        let path = chain.join(&b'/');
        self.dirs.borrow_mut().insert(ino, path.clone());
        Ok(path)
    }

    fn path(&self, dir: Ino, name: &[u8]) -> Result<Vec<u8>> {
        let mut p = self.dir_path(dir)?;
        if !p.is_empty() {
            p.push(b'/');
        }
        p.extend_from_slice(name);
        Ok(p)
    }

    /// Every name each of `inos` has, from one pass over the directory
    /// entries.
    fn names(&self, inos: &BTreeSet<Ino>) -> Result<BTreeMap<Ino, Vec<Vec<u8>>>> {
        let mut found: BTreeMap<Ino, Vec<(Ino, Vec<u8>)>> = BTreeMap::new();
        if !inos.is_empty() {
            tree::range(&self.v.c, &self.root, &[key::DIRENT], |k, v| {
                if k.first() != Some(&key::DIRENT) {
                    return Ok(false);
                }
                if let Entry::Dirent(d) = Entry::decode(k, v)?
                    && inos.contains(&d.ino)
                {
                    found
                        .entry(d.ino)
                        .or_default()
                        .push((key::ino(k), key::rest(k).to_vec()));
                }
                Ok(true)
            })?;
        }
        found
            .into_iter()
            .map(|(ino, names)| {
                let paths = names
                    .into_iter()
                    .map(|(dir, name)| self.path(dir, &name))
                    .collect::<Result<_>>()?;
                Ok((ino, paths))
            })
            .collect()
    }
}

/// The same file in both trees: inode numbers are per branch (§13.3), so two
/// branches may give one number to different files.
fn same_file(a: &Inode, b: &Inode) -> bool {
    a.kind == b.kind && a.btime == b.btime
}

fn data_differs(a: &Inode, b: &Inode) -> bool {
    let ids = |d: &Data| -> Option<Vec<Option<crate::ids::BlockId>>> {
        match d {
            Data::Blocks(l) => Some(l.iter().map(|b| b.map(|b| b.id)).collect()),
            _ => None,
        }
    };
    a.size != b.size
        || match (&a.data, &b.data) {
            (Data::Inline(x), Data::Inline(y)) => x != y,
            (Data::External, Data::External) => false,
            (x @ Data::Blocks(_), y @ Data::Blocks(_)) => ids(x) != ids(y),
            _ => true,
        }
}

impl Volume {
    /// A snapshot of this volume's lineage, to read by path.
    pub fn snapshot_tree(&self, id: &SnapshotId) -> Result<SnapshotTree<'_>> {
        let body = self.c.store.read_snapshot(id)?.open(&self.c.keys.meta)?;
        if body.lineage != self.c.lineage {
            return Err(Error::Key(format!(
                "snapshot {id} belongs to another lineage"
            )));
        }
        Ok(SnapshotTree {
            v: self,
            root: body.root.to_child(),
            dirs: RefCell::default(),
        })
    }

    /// What changed between two snapshots of this lineage, by path, sorted.
    /// A name that points at another file is `Modified` (an editor's save by
    /// rename); one file under another name is `Renamed` (a directory's
    /// entries aren't listed again); a deleted or new directory lists what
    /// was or is in it. Pure time changes aren't listed.
    pub fn diff_paths(&self, a: &SnapshotId, b: &SnapshotId) -> Result<Vec<PathChange>> {
        let (ta, tb) = (self.snapshot_tree(a)?, self.snapshot_tree(b)?);
        let mut gone: BTreeMap<Ino, Vec<(Ino, Vec<u8>)>> = BTreeMap::new();
        let mut new: BTreeMap<Ino, Vec<(Ino, Vec<u8>)>> = BTreeMap::new();
        let mut inodes: BTreeMap<Ino, (Option<Inode>, Option<Inode>)> = BTreeMap::new();
        let mut touched = BTreeSet::new();
        let mut xattrs = BTreeSet::new();
        tree::diff(&self.c, &ta.root, &tb.root, |k, o, n| {
            let dec = |v: Option<&[u8]>| v.map(|v| Entry::decode(k, v)).transpose();
            match (k.first().copied(), dec(o)?, dec(n)?) {
                (Some(key::DIRENT), o, n) => {
                    let (dir, name) = (key::ino(k), key::rest(k).to_vec());
                    let ino = |e: &Option<Entry>| match e {
                        Some(Entry::Dirent(d)) => Some(d.ino),
                        _ => None,
                    };
                    if let Some(i) = ino(&o) {
                        gone.entry(i).or_default().push((dir, name.clone()));
                    }
                    if let Some(i) = ino(&n) {
                        new.entry(i).or_default().push((dir, name));
                    }
                }
                (Some(key::INODE), o, n) => {
                    let inode = |e: Option<Entry>| match e {
                        Some(Entry::Inode(i)) => Some(*i),
                        _ => None,
                    };
                    inodes.insert(key::ino(k), (inode(o), inode(n)));
                }
                (Some(key::BLOCK), ..) => {
                    touched.insert(key::ino(k));
                }
                (Some(key::XATTR), ..) => {
                    xattrs.insert(key::ino(k));
                }
                _ => {}
            }
            Ok(())
        })?;
        // A dirent that points elsewhere is one name gone and one new.
        for (ino, names) in gone.iter_mut() {
            if let Some(added) = new.get_mut(ino) {
                let same: Vec<_> = names
                    .iter()
                    .filter(|n| added.contains(n))
                    .cloned()
                    .collect();
                names.retain(|n| !same.contains(n));
                added.retain(|n| !same.contains(n));
            }
        }

        let old_inode = |ino: Ino| -> Result<Option<Inode>> {
            match inodes.get(&ino) {
                Some((o, _)) => Ok(o.clone()),
                None => ta.inode(ino),
            }
        };
        let new_inode = |ino: Ino| -> Result<Option<Inode>> {
            match inodes.get(&ino) {
                Some((_, n)) => Ok(n.clone()),
                None => tb.inode(ino),
            }
        };

        let mut out: BTreeMap<Vec<u8>, PathChange> = BTreeMap::new();
        let mut deleted: BTreeMap<Vec<u8>, PathChange> = BTreeMap::new();
        let mut named = BTreeSet::new();
        let inos: BTreeSet<Ino> = gone.keys().chain(new.keys()).copied().collect();
        for ino in inos {
            let olds = gone.get(&ino).cloned().unwrap_or_default();
            let news = new.get(&ino).cloned().unwrap_or_default();
            if olds.is_empty() && news.is_empty() {
                continue;
            }
            let (oi, ni) = (old_inode(ino)?, new_inode(ino)?);
            let kept = matches!((&oi, &ni), (Some(o), Some(n)) if same_file(o, n));
            let content = match (&oi, &ni) {
                (Some(o), Some(n)) if kept => data_differs(o, n) || touched.contains(&ino),
                _ => true,
            };
            let mut olds = olds.into_iter();
            let mut news = news.into_iter();
            loop {
                let (o, n) = (olds.next(), news.next());
                if o.is_none() && n.is_none() {
                    break;
                }
                named.insert(ino);
                match (o, n) {
                    (Some((od, on)), Some((nd, nn))) if kept => {
                        let path = tb.path(nd, &nn)?;
                        out.insert(
                            path.clone(),
                            PathChange {
                                path,
                                from: Some(ta.path(od, &on)?),
                                change: Change::Renamed,
                                content,
                                old: oi.as_ref().map(|i| Item::of(ino, i)),
                                new: ni.as_ref().map(|i| Item::of(ino, i)),
                            },
                        );
                    }
                    (o, n) => {
                        if let (Some((od, on)), Some(i)) = (o, &oi) {
                            let path = ta.path(od, &on)?;
                            deleted.insert(
                                path.clone(),
                                PathChange {
                                    path,
                                    from: None,
                                    change: Change::Deleted,
                                    content: true,
                                    old: Some(Item::of(ino, i)),
                                    new: None,
                                },
                            );
                        }
                        if let (Some((nd, nn)), Some(i)) = (n, &ni) {
                            let path = tb.path(nd, &nn)?;
                            out.insert(
                                path.clone(),
                                PathChange {
                                    path,
                                    from: None,
                                    change: Change::Added,
                                    content: true,
                                    old: None,
                                    new: Some(Item::of(ino, i)),
                                },
                            );
                        }
                    }
                }
            }
        }
        // A deleted name with a new file under it is that name modified.
        for (path, d) in deleted {
            match out.get_mut(&path) {
                Some(c) if c.change == Change::Added => {
                    c.change = Change::Modified;
                    c.old = d.old;
                }
                _ => {
                    out.insert(path, d);
                }
            }
        }

        // Files changed in place: no dirent changed, so find their names.
        let mut in_place: BTreeMap<Ino, (Inode, Inode, bool)> = BTreeMap::new();
        let candidates: BTreeSet<Ino> = inodes
            .keys()
            .chain(touched.iter())
            .chain(xattrs.iter())
            .copied()
            .collect();
        for ino in candidates {
            if named.contains(&ino) {
                continue;
            }
            let (Some(o), Some(n)) = (old_inode(ino)?, new_inode(ino)?) else {
                continue;
            };
            if !same_file(&o, &n) {
                continue;
            }
            let content = !n.is_dir() && (data_differs(&o, &n) || touched.contains(&ino));
            if content || o.mode != n.mode || xattrs.contains(&ino) {
                in_place.insert(ino, (o, n, content));
            }
        }
        let files: BTreeSet<Ino> = in_place
            .iter()
            .filter(|(_, (_, n, _))| !n.is_dir())
            .map(|(i, _)| *i)
            .collect();
        let names = tb.names(&files)?;
        for (ino, (o, n, content)) in in_place {
            let paths = if n.is_dir() {
                vec![tb.dir_path(ino)?]
            } else {
                names.get(&ino).cloned().unwrap_or_default()
            };
            for path in paths {
                out.entry(path.clone()).or_insert(PathChange {
                    path,
                    from: None,
                    change: Change::Modified,
                    content,
                    old: Some(Item::of(ino, &o)),
                    new: Some(Item::of(ino, &n)),
                });
            }
        }
        Ok(out.into_values().collect())
    }

    /// Seals what the runner keeps for itself about this lineage (cached
    /// diffs), under a key from the LMK.
    pub fn seal_private(&self, label: &[u8], data: &[u8]) -> Vec<u8> {
        self.c.keys.meta.seal(&[CACHE_AAD, label].concat(), data)
    }

    pub fn open_private(&self, label: &[u8], sealed: &[u8]) -> Result<Vec<u8>> {
        self.c.keys.meta.open(&[CACHE_AAD, label].concat(), sealed)
    }
}
