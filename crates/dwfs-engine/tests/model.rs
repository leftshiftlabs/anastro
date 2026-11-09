//! Model-based property test of a volume: random operations against a plain
//! in-memory filesystem, with checkpoints, daemon restarts and fresh
//! read-only mounts of each snapshot from the store along the way.
//!
//! Invariants: the live tree always equals the model; a restart brings back
//! exactly the live tree (journal replay, local layer included); a snapshot
//! mounted elsewhere equals the model minus the local layer at the instant
//! it was sealed.

mod common;

use std::collections::{BTreeMap, HashMap};

use anastro_dwfs_engine::model::{Kind, ROOT_INO};
use anastro_dwfs_engine::{RenameFlags, SetAttr, Volume};
use common::{Env, Node, dump, resolve};
use proptest::prelude::*;
use uuid::Uuid;

#[derive(Debug, Clone)]
enum Op {
    Mkdir(Vec<u8>),
    Write(Vec<u8>, u64, u16, u8),
    Truncate(Vec<u8>, u64),
    Unlink(Vec<u8>),
    Rmdir(Vec<u8>),
    Rename(Vec<u8>, Vec<u8>),
    Link(Vec<u8>, Vec<u8>),
    Symlink(Vec<u8>, Vec<u8>),
    Checkpoint,
    Restart,
}

fn path() -> impl Strategy<Value = Vec<u8>> {
    prop::collection::vec(
        prop::sample::select(vec!["a", "b", "node_modules", "f", "g"]),
        1..4,
    )
    .prop_map(|parts| parts.join("/").into_bytes())
}

fn op() -> impl Strategy<Value = Op> {
    prop_oneof![
        3 => path().prop_map(Op::Mkdir),
        6 => (path(), prop::sample::select(vec![0u64, 100, 4000, 65_530, 65_536, 200_000]), any::<u16>(), any::<u8>())
            .prop_map(|(p, o, l, b)| Op::Write(p, o, l, b)),
        2 => (path(), prop::sample::select(vec![0u64, 10, 4096, 70_000, 300_000])).prop_map(|(p, s)| Op::Truncate(p, s)),
        2 => path().prop_map(Op::Unlink),
        1 => path().prop_map(Op::Rmdir),
        3 => (path(), path()).prop_map(|(a, b)| Op::Rename(a, b)),
        1 => (path(), path()).prop_map(|(a, b)| Op::Link(a, b)),
        1 => (path(), path()).prop_map(|(a, b)| Op::Symlink(a, b)),
        2 => Just(Op::Checkpoint),
        1 => Just(Op::Restart),
    ]
}

#[derive(Debug, Clone, PartialEq)]
enum M {
    Dir,
    /// A file or symlink (both can be hardlinked); see `Model::links`.
    File(u32),
}

#[derive(Default, Clone)]
struct Model {
    paths: BTreeMap<Vec<u8>, M>,
    files: HashMap<u32, Vec<u8>>,
    links: std::collections::HashSet<u32>,
    next: u32,
}

fn parent(p: &[u8]) -> &[u8] {
    p.iter()
        .rposition(|&b| b == b'/')
        .map_or(&[][..], |i| &p[..i])
}

fn name(p: &[u8]) -> &[u8] {
    p.iter()
        .rposition(|&b| b == b'/')
        .map_or(p, |i| &p[i + 1..])
}

/// The default rules: `node_modules/` matches directories only.
fn is_local(p: &[u8], dir: bool) -> bool {
    p.split(|&b| b == b'/').any(|c| c == b"node_modules")
        && (dir
            || name(p) != b"node_modules"
            || parent(p)
                .split(|&b| b == b'/')
                .any(|c| c == b"node_modules"))
}

fn under(p: &[u8], dir: &[u8]) -> bool {
    p.len() > dir.len() && p.starts_with(dir) && p[dir.len()] == b'/'
}

impl Model {
    fn dir_ok(&self, p: &[u8]) -> bool {
        p.is_empty() || self.paths.get(p) == Some(&M::Dir)
    }

    fn nlink(&self, id: u32) -> usize {
        self.paths.values().filter(|m| **m == M::File(id)).count()
    }

    fn apply(&mut self, op: &Op) -> bool {
        match op {
            Op::Mkdir(p) => {
                if !self.dir_ok(parent(p)) || self.paths.contains_key(p) {
                    return false;
                }
                self.paths.insert(p.clone(), M::Dir);
            }
            Op::Write(p, off, len, b) => {
                let id = match self.paths.get(p) {
                    Some(M::File(id)) if !self.links.contains(id) => *id,
                    Some(_) => return false,
                    None => {
                        if !self.dir_ok(parent(p)) {
                            return false;
                        }
                        self.next += 1;
                        self.paths.insert(p.clone(), M::File(self.next));
                        self.files.insert(self.next, Vec::new());
                        self.next
                    }
                };
                let f = self.files.get_mut(&id).unwrap();
                let (off, len) = (*off as usize, *len as usize);
                if len > 0 {
                    if f.len() < off + len {
                        f.resize(off + len, 0);
                    }
                    f[off..off + len].fill(*b);
                }
            }
            Op::Truncate(p, size) => match self.paths.get(p) {
                Some(M::File(id)) if !self.links.contains(id) => {
                    self.files.get_mut(id).unwrap().resize(*size as usize, 0)
                }
                _ => return false,
            },
            Op::Unlink(p) => match self.paths.get(p) {
                Some(M::File(_)) => {
                    self.paths.remove(p);
                }
                _ => return false,
            },
            Op::Rmdir(p) => {
                if self.paths.get(p) != Some(&M::Dir) || self.paths.keys().any(|k| under(k, p)) {
                    return false;
                }
                self.paths.remove(p);
            }
            Op::Rename(a, b) => {
                let Some(src) = self.paths.get(a).cloned() else {
                    return false;
                };
                if !self.dir_ok(parent(b)) {
                    return false;
                }
                if a == b {
                    return true;
                }
                if src == M::Dir && under(b, a) {
                    return false;
                }
                let dst = self.paths.get(b).cloned();
                let replaceable = match (&src, &dst) {
                    (M::Dir, Some(M::Dir)) => !self.paths.keys().any(|k| under(k, b)),
                    (M::Dir, Some(_)) | (_, Some(M::Dir)) => false,
                    (M::File(x), Some(M::File(y))) if x == y => return true,
                    _ => true,
                };
                if !replaceable {
                    return false;
                }
                if let M::File(id) = src
                    && is_local(a, false) != is_local(b, false)
                    && self.nlink(id) > 1
                {
                    return false;
                }
                self.paths.remove(b);
                let moved: Vec<_> = self
                    .paths
                    .keys()
                    .filter(|k| *k == a || under(k, a))
                    .cloned()
                    .collect();
                for k in moved {
                    let v = self.paths.remove(&k).unwrap();
                    let mut nk = b.clone();
                    nk.extend_from_slice(&k[a.len()..]);
                    self.paths.insert(nk, v);
                }
            }
            Op::Link(a, b) => {
                let Some(M::File(id)) = self.paths.get(a).cloned() else {
                    return false;
                };
                if !self.dir_ok(parent(b))
                    || self.paths.contains_key(b)
                    || is_local(a, false) != is_local(b, false)
                {
                    return false;
                }
                self.paths.insert(b.clone(), M::File(id));
            }
            Op::Symlink(p, t) => {
                if !self.dir_ok(parent(p)) || self.paths.contains_key(p) {
                    return false;
                }
                self.next += 1;
                self.paths.insert(p.clone(), M::File(self.next));
                self.files.insert(self.next, t.clone());
                self.links.insert(self.next);
            }
            Op::Checkpoint | Op::Restart => {}
        }
        true
    }

    fn view(&self, include_local: bool) -> BTreeMap<Vec<u8>, Node> {
        self.paths
            .iter()
            .filter(|(p, m)| include_local || !is_local(p, **m == M::Dir))
            .map(|(p, m)| {
                (
                    p.clone(),
                    match m {
                        M::Dir => Node::Dir,
                        M::File(id) if self.links.contains(id) => {
                            Node::Link(self.files[id].clone())
                        }
                        M::File(id) => Node::File(self.files[id].clone()),
                    },
                )
            })
            .collect()
    }
}

fn run(v: &Volume, op: &Op) -> bool {
    let at = |p: &[u8]| resolve(v, p);
    let dir_of = |p: &[u8]| resolve(v, parent(p));
    match op {
        Op::Mkdir(p) => dir_of(p).is_some_and(|d| v.create(d, name(p), Kind::Dir, 0o755).is_ok()),
        Op::Write(p, off, len, b) => {
            let ino = match at(p) {
                Some(i) => i,
                None => match dir_of(p).map(|d| v.create(d, name(p), Kind::File, 0o644)) {
                    Some(Ok(a)) => a.ino,
                    _ => return false,
                },
            };
            if *len == 0 {
                return v.getattr(ino).is_ok_and(|a| a.kind == Kind::File);
            }
            v.write(ino, *off, &vec![*b; *len as usize]).is_ok()
        }
        Op::Truncate(p, s) => at(p).is_some_and(|i| {
            v.setattr(
                i,
                SetAttr {
                    size: Some(*s),
                    ..Default::default()
                },
            )
            .is_ok()
        }),
        Op::Unlink(p) => dir_of(p).is_some_and(|d| v.unlink(d, name(p)).is_ok()),
        Op::Rmdir(p) => dir_of(p).is_some_and(|d| v.rmdir(d, name(p)).is_ok()),
        Op::Rename(a, b) => match (dir_of(a), dir_of(b)) {
            (Some(da), Some(db)) => v
                .rename(da, name(a), db, name(b), RenameFlags::default())
                .is_ok(),
            _ => false,
        },
        Op::Link(a, b) => match (at(a), dir_of(b)) {
            (Some(i), Some(d)) => v.link(i, d, name(b)).is_ok(),
            _ => false,
        },
        Op::Symlink(p, t) => dir_of(p).is_some_and(|d| v.symlink(d, name(p), t).is_ok()),
        Op::Checkpoint | Op::Restart => true,
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(48))]

    #[test]
    fn volume_matches_the_model(ops in prop::collection::vec(op(), 1..80)) {
        let mut env = Env::new();
        env.pack_size = anastro_dwfs_engine::pack::PackSize { target: 150_000, max: 300_000 };
        let branch = Uuid::new_v4();
        let mut v = env.rw("rw", branch, 1, None);
        let mut model = Model::default();
        let mut mounts = 0;
        let mut nodes: BTreeMap<_, i64> = BTreeMap::new();
        let mut blocks: BTreeMap<_, i64> = BTreeMap::new();
        for (n, op) in ops.iter().enumerate() {
            match op {
                Op::Checkpoint => {
                    let s = v.checkpoint().unwrap();
                    if !s.unchanged {
                        env.upload(&v, &s.snapshot_id);
                        mounts += 1;
                        let r = env.ro(&format!("ro{mounts}"), s.snapshot_id);
                        prop_assert_eq!(dump(&r), model.view(false), "snapshot after op {}", n);
                        // GC marks from manifests alone (§13.12).
                        for x in &s.manifest.nodes_added {
                            *nodes.entry(x.id).or_default() += 1;
                        }
                        for x in &s.manifest.nodes_removed {
                            *nodes.entry(*x).or_default() -= 1;
                        }
                        for b in &s.manifest.blocks {
                            *blocks.entry(b.id).or_default() += b.refs;
                        }
                        nodes.retain(|_, c| *c != 0);
                        blocks.retain(|_, c| *c != 0);
                        let (rn, rb) = r.snapshot_refs(&s.snapshot_id).unwrap();
                        prop_assert!(nodes.values().all(|c| *c == 1));
                        prop_assert_eq!(nodes.keys().copied().collect::<std::collections::BTreeSet<_>>(), rn);
                        prop_assert_eq!(&blocks, &rb);
                    }
                }
                Op::Restart => {
                    let head = Volume::local_head(&env.state("rw"), branch).unwrap();
                    drop(v);
                    v = env.rw("rw", branch, 1, head);
                }
                op => {
                    let ok = run(&v, op);
                    let expect = model.apply(op);
                    prop_assert_eq!(ok, expect, "op {} {:?}", n, op);
                }
            }
            prop_assert_eq!(dump(&v), model.view(true), "live tree after op {} {:?}", n, op);
            prop_assert_eq!(v.getattr(ROOT_INO).unwrap().kind, Kind::Dir);
        }
    }
}
