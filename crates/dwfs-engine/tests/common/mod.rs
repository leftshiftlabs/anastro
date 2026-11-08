#![allow(dead_code)]

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anastro_dwfs_engine::crypto::{Key32, VolumeKeys};
use anastro_dwfs_engine::ids::SnapshotId;
use anastro_dwfs_engine::model::{Kind, ROOT_INO};
use anastro_dwfs_engine::pack::PackSize;
use anastro_dwfs_engine::remote::Remote;
use anastro_dwfs_engine::volume::CacheLimits;
use anastro_dwfs_engine::{Mode, Owner, Volume, VolumeOptions};
use uuid::Uuid;

pub struct Env {
    pub dir: tempfile::TempDir,
    pub org: Uuid,
    pub lineage: Uuid,
    pub lmk: Key32,
    pub ock: Key32,
    pub rt: tokio::runtime::Runtime,
    pub pack_size: PackSize,
}

impl Env {
    pub fn new() -> Self {
        Self {
            dir: tempfile::tempdir().unwrap(),
            org: Uuid::new_v4(),
            lineage: Uuid::new_v4(),
            lmk: Key32::generate(),
            ock: Key32::generate(),
            rt: tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .enable_all()
                .build()
                .unwrap(),
            pack_size: PackSize::default(),
        }
    }

    pub fn state(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    pub fn remote(&self) -> Remote {
        Remote::local(
            &self.dir.path().join("bucket"),
            self.org,
            self.rt.handle().clone(),
        )
        .unwrap()
    }

    pub fn opts(&self, state: &Path, mode: Mode, base: Option<SnapshotId>) -> VolumeOptions {
        let rw = matches!(mode, Mode::ReadWrite { .. });
        VolumeOptions {
            state_dir: state.to_owned(),
            org: self.org,
            lineage: self.lineage,
            mode,
            base,
            keys: VolumeKeys::new(&self.lmk, rw.then_some(&self.ock)),
            remote: Some(self.remote()),
            locations: None,
            pack_size: self.pack_size,
            cache: CacheLimits {
                memory_bytes: 4 << 20,
                disk_bytes: 64 << 20,
            },
            owner: Owner { uid: 501, gid: 20 },
            // Small, so every test exercises journal compaction.
            compact_journal_at: 4096,
        }
    }

    pub fn rw(&self, state: &str, branch: Uuid, epoch: u64, base: Option<SnapshotId>) -> Volume {
        Volume::mount(self.opts(&self.state(state), Mode::ReadWrite { branch, epoch }, base))
            .unwrap()
    }

    pub fn ro(&self, state: &str, base: SnapshotId) -> Volume {
        Volume::mount(self.opts(&self.state(state), Mode::ReadOnly, Some(base))).unwrap()
    }

    pub fn upload(&self, v: &Volume, id: &SnapshotId) {
        let remote = self.remote();
        self.rt.block_on(v.store().upload(id, &remote)).unwrap();
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Node {
    Dir,
    File(Vec<u8>),
    Link(Vec<u8>),
    Special,
}

/// Every path in the volume with its contents.
pub fn dump(v: &Volume) -> BTreeMap<Vec<u8>, Node> {
    let mut out = BTreeMap::new();
    let mut stack = vec![(ROOT_INO, Vec::new())];
    while let Some((dir, path)) = stack.pop() {
        let mut after: Option<Vec<u8>> = None;
        loop {
            let page = v.readdir(dir, after.as_deref(), 7).unwrap();
            if page.is_empty() {
                break;
            }
            for e in &page {
                let mut p = path.clone();
                if !p.is_empty() {
                    p.push(b'/');
                }
                p.extend_from_slice(&e.name);
                let a = v.getattr(e.ino).unwrap();
                assert_eq!(a.kind, e.kind);
                let n = match e.kind {
                    Kind::Dir => {
                        stack.push((e.ino, p.clone()));
                        Node::Dir
                    }
                    Kind::File => {
                        let data = read_all(v, e.ino);
                        assert_eq!(data.len() as u64, a.size);
                        Node::File(data)
                    }
                    Kind::Symlink => Node::Link(v.readlink(e.ino).unwrap()),
                    _ => Node::Special,
                };
                out.insert(p, n);
            }
            after = Some(page.last().unwrap().name.clone());
        }
    }
    out
}

pub fn read_all(v: &Volume, ino: u64) -> Vec<u8> {
    let size = v.getattr(ino).unwrap().size;
    let mut out = Vec::new();
    while (out.len() as u64) < size {
        let chunk = v.read(ino, out.len() as u64, 200_000).unwrap();
        assert!(!chunk.is_empty());
        out.extend(chunk);
    }
    out
}

/// Resolves a `/`-separated path to an inode.
pub fn resolve(v: &Volume, path: &[u8]) -> Option<u64> {
    let mut ino = ROOT_INO;
    if path.is_empty() {
        return Some(ino);
    }
    for part in path.split(|&b| b == b'/') {
        ino = v.lookup(ino, part).ok()?.ino;
    }
    Some(ino)
}
