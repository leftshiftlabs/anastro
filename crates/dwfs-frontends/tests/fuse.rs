//! The FUSE frontend through a real kernel, against a local store: ordinary
//! file operations on the mount, the checkpoint barrier (`syncfs()` then a
//! seal), and the snapshot mounted again on a fresh runner, read-write and
//! read-only. Needs `/dev/fuse` and the right to mount (root, or a
//! container with `--device /dev/fuse --cap-add SYS_ADMIN`); skipped
//! without them.

#![cfg(target_os = "linux")]

use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::Path;
use std::sync::Arc;

use anastro_dwfs_engine::crypto::{Key32, VolumeKeys};
use anastro_dwfs_engine::ids::SnapshotId;
use anastro_dwfs_engine::pack::PackSize;
use anastro_dwfs_engine::remote::Remote;
use anastro_dwfs_engine::volume::{CacheLimits, DEFAULT_COMPACT_AT};
use anastro_dwfs_engine::{Mode, Owner, Volume, VolumeOptions};
use anastro_dwfs_frontends::fuse::{self, FuseMount, MountOptions};
use rustix::fs::XattrFlags;
use uuid::Uuid;

struct Env {
    dir: tempfile::TempDir,
    org: Uuid,
    lineage: Uuid,
    branch: Uuid,
    lmk: Key32,
    ock: Key32,
    rt: tokio::runtime::Runtime,
}

impl Env {
    fn remote(&self) -> Remote {
        Remote::local(
            &self.dir.path().join("bucket"),
            self.org,
            self.rt.handle().clone(),
        )
        .unwrap()
    }

    fn volume(&self, state: &str, mode: Mode, base: Option<SnapshotId>) -> Arc<Volume> {
        let rw = matches!(mode, Mode::ReadWrite { .. });
        Arc::new(
            Volume::mount(VolumeOptions {
                state_dir: self.dir.path().join(state),
                org: self.org,
                lineage: self.lineage,
                mode,
                base,
                keys: VolumeKeys::new(&self.lmk, rw.then_some(&self.ock)),
                remote: Some(self.remote()),
                locations: None,
                pack_size: PackSize::default(),
                cache: CacheLimits {
                    memory_bytes: 8 << 20,
                    disk_bytes: 64 << 20,
                },
                owner: Owner {
                    uid: rustix::process::getuid().as_raw(),
                    gid: rustix::process::getgid().as_raw(),
                },
                compact_journal_at: DEFAULT_COMPACT_AT,
            })
            .unwrap(),
        )
    }

    fn mount(&self, vol: Arc<Volume>, at: &str) -> Option<FuseMount> {
        let path = self.dir.path().join(at);
        fs::create_dir_all(&path).unwrap();
        match fuse::mount(vol, &path, &MountOptions::default()) {
            Ok(m) => Some(m),
            Err(e) => {
                eprintln!("skipping: can't mount FUSE here: {e}");
                None
            }
        }
    }
}

fn env() -> Option<Env> {
    if !Path::new("/dev/fuse").exists() {
        eprintln!("skipping: no /dev/fuse");
        return None;
    }
    // A data file stays open per dirty inode until it's synced, as in
    // `dwfsd`, which raises its limit the same way.
    let mut lim = rustix::process::getrlimit(rustix::process::Resource::Nofile);
    lim.current = lim.maximum;
    let _ = rustix::process::setrlimit(rustix::process::Resource::Nofile, lim);
    Some(Env {
        dir: tempfile::tempdir().unwrap(),
        org: Uuid::new_v4(),
        lineage: Uuid::new_v4(),
        branch: Uuid::new_v4(),
        lmk: Key32::generate(),
        ock: Key32::generate(),
        rt: tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap(),
    })
}

/// Every path under `root` with what it holds.
fn tree(root: &Path) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    let mut stack = vec![root.to_owned()];
    while let Some(dir) = stack.pop() {
        for e in fs::read_dir(&dir).unwrap() {
            let e = e.unwrap();
            let p = e.path();
            let rel = p.strip_prefix(root).unwrap().display().to_string();
            let md = fs::symlink_metadata(&p).unwrap();
            let v = if md.is_symlink() {
                format!("-> {}", fs::read_link(&p).unwrap().display())
            } else if md.is_dir() {
                stack.push(p);
                "dir".into()
            } else {
                let data = fs::read(&p).unwrap();
                format!(
                    "{} bytes {:o} {}",
                    data.len(),
                    md.permissions().mode() & 0o777,
                    blake3_ish(&data)
                )
            };
            out.insert(rel, v);
        }
    }
    out
}

fn blake3_ish(data: &[u8]) -> u64 {
    data.iter().fold(0xcbf29ce484222325u64, |h, b| {
        (h ^ *b as u64).wrapping_mul(0x100000001b3)
    })
}

fn xattr(path: &Path, name: &str) -> Option<Vec<u8>> {
    let mut buf = vec![0u8; 256];
    rustix::fs::getxattr(path, name, &mut buf[..])
        .ok()
        .map(|n| buf[..n].to_vec())
}

#[test]
fn a_checkpoint_through_the_kernel_mounts_again_from_the_snapshot() {
    let Some(env) = env() else { return };
    let vol = env.volume(
        "a",
        Mode::ReadWrite {
            branch: env.branch,
            epoch: 1,
        },
        None,
    );
    let Some(m) = env.mount(vol.clone(), "mnt") else {
        return;
    };
    let root = m.path().to_owned();

    // What tools do: files, directories, a large file, overwrites and
    // appends, renames, links, modes, xattrs, a regenerable directory.
    fs::write(root.join("hello.txt"), b"hello, world\n").unwrap();
    fs::create_dir_all(root.join("src/deep")).unwrap();
    let big: Vec<u8> = (0..(300 << 10)).map(|i| (i * 7 % 251) as u8).collect();
    fs::write(root.join("src/deep/big.bin"), &big).unwrap();
    fs::write(root.join("src/main.rs"), b"fn main() {}\n").unwrap();
    {
        use std::io::Write;
        let mut f = fs::OpenOptions::new()
            .append(true)
            .open(root.join("hello.txt"))
            .unwrap();
        f.write_all(b"again\n").unwrap();
        f.sync_all().unwrap();
    }
    fs::write(root.join("tmp.txt"), b"x").unwrap();
    fs::rename(root.join("tmp.txt"), root.join("src/renamed.txt")).unwrap();
    fs::write(root.join("gone.txt"), b"bye").unwrap();
    fs::remove_file(root.join("gone.txt")).unwrap();
    std::os::unix::fs::symlink("src/main.rs", root.join("link")).unwrap();
    fs::hard_link(root.join("src/main.rs"), root.join("main-again.rs")).unwrap();
    fs::set_permissions(root.join("src/main.rs"), fs::Permissions::from_mode(0o600)).unwrap();
    rustix::fs::setxattr(
        root.join("hello.txt").as_path(),
        "user.note",
        b"kept",
        XattrFlags::empty(),
    )
    .unwrap();
    assert!(
        rustix::fs::setxattr(
            root.join("hello.txt").as_path(),
            "trusted.x",
            b"no",
            XattrFlags::empty()
        )
        .is_err(),
        "only the user namespace"
    );
    fs::create_dir_all(root.join("node_modules/pkg")).unwrap();
    fs::write(root.join("node_modules/pkg/index.js"), b"local only").unwrap();
    {
        // A file written through a shared mapping.
        let f = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(true)
            .open(root.join("mapped.bin"))
            .unwrap();
        f.set_len(8192).unwrap();
        use std::os::unix::fs::FileExt;
        f.write_at(b"mapped", 4096).unwrap();
    }

    assert_eq!(fs::read(root.join("src/deep/big.bin")).unwrap(), big);
    assert_eq!(fs::metadata(root.join("main-again.rs")).unwrap().nlink(), 2);
    assert_eq!(
        fs::read_link(root.join("link")).unwrap(),
        Path::new("src/main.rs")
    );
    fs::rename(root.join("hello.txt"), root.join("x")).unwrap();
    fs::rename(root.join("x"), root.join("hello.txt")).unwrap();
    let before = tree(&root);

    // The barrier: what the kernel holds reaches the engine, then a seal.
    rustix::fs::syncfs(fs::File::open(&root).unwrap()).unwrap();
    let sealed = vol.checkpoint().unwrap();
    assert!(!sealed.unchanged);
    env.rt
        .block_on(vol.store().upload(&sealed.snapshot_id, &env.remote()))
        .unwrap();
    m.unmount().unwrap();
    drop(vol);

    // Another runner, read-write from the snapshot.
    let vol = env.volume(
        "b",
        Mode::ReadWrite {
            branch: env.branch,
            epoch: 2,
        },
        Some(sealed.snapshot_id),
    );
    let m = env.mount(vol.clone(), "mnt2").unwrap();
    let root = m.path().to_owned();
    let mut expected = before.clone();
    expected.retain(|k, _| !k.starts_with("node_modules"));
    assert_eq!(
        tree(&root),
        expected,
        "the snapshot has the shared layer only"
    );
    assert_eq!(
        xattr(&root.join("hello.txt"), "user.note").as_deref(),
        Some(&b"kept"[..])
    );
    assert_eq!(fs::metadata(root.join("main-again.rs")).unwrap().nlink(), 2);
    assert_eq!(
        &fs::read(root.join("mapped.bin")).unwrap()[4096..4102],
        b"mapped"
    );

    // And it keeps working: write, checkpoint, read back.
    fs::write(root.join("second.txt"), b"from runner b").unwrap();
    rustix::fs::syncfs(fs::File::open(&root).unwrap()).unwrap();
    let s2 = vol.checkpoint().unwrap();
    assert_eq!(s2.parent, Some(sealed.snapshot_id));
    env.rt
        .block_on(vol.store().upload(&s2.snapshot_id, &env.remote()))
        .unwrap();
    m.unmount().unwrap();
    drop(vol);

    // Read-only: writes are refused, reads match.
    let vol = env.volume("c", Mode::ReadOnly, Some(s2.snapshot_id));
    let m = env.mount(vol, "ro").unwrap();
    let root = m.path().to_owned();
    assert_eq!(fs::read(root.join("second.txt")).unwrap(), b"from runner b");
    assert_eq!(fs::read(root.join("src/deep/big.bin")).unwrap(), big);
    let e = fs::write(root.join("nope.txt"), b"x").unwrap_err();
    assert_eq!(
        e.raw_os_error(),
        Some(rustix::io::Errno::ROFS.raw_os_error())
    );
    m.unmount().unwrap();
}

#[test]
fn many_small_files_and_directory_listings() {
    let Some(env) = env() else { return };
    let vol = env.volume(
        "a",
        Mode::ReadWrite {
            branch: env.branch,
            epoch: 1,
        },
        None,
    );
    let Some(m) = env.mount(vol.clone(), "mnt") else {
        return;
    };
    let root = m.path().to_owned();
    // More entries than one engine page, so listing goes page by page.
    for i in 0..1500 {
        fs::write(root.join(format!("f{i:04}")), format!("{i}")).unwrap();
    }
    let mut names: Vec<String> = fs::read_dir(&root)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    assert_eq!(names.len(), 1500);
    assert_eq!(names[0], "f0000");
    assert_eq!(fs::read_to_string(root.join("f1234")).unwrap(), "1234");
    for i in (0..1500).step_by(2) {
        fs::remove_file(root.join(format!("f{i:04}"))).unwrap();
    }
    assert_eq!(fs::read_dir(&root).unwrap().count(), 750);
    fs::create_dir(root.join("d")).unwrap();
    assert!(fs::remove_dir(&root).is_err());
    assert_eq!(
        fs::remove_dir(root.join("missing")).unwrap_err().kind(),
        std::io::ErrorKind::NotFound
    );
    rustix::fs::syncfs(fs::File::open(&root).unwrap()).unwrap();
    assert!(!vol.checkpoint().unwrap().unchanged);
    m.unmount().unwrap();
}

#[test]
fn guest_existing_target_writes_work_through_the_dwfs_mount() {
    let Some(env) = env() else { return };
    let vol = env.volume(
        "guest-writes",
        Mode::ReadWrite {
            branch: env.branch,
            epoch: 1,
        },
        None,
    );
    let Some(m) = env.mount(vol, "guest-writes-mnt") else {
        return;
    };
    let root = m.path().to_owned();
    let target = root.join("existing.txt");
    fs::write(&target, b"before").unwrap();
    let original = fs::metadata(&target).unwrap().ino();

    anastro_guest::workspace_io::write_file_unconditionally_on_fixture(
        &root,
        "existing.txt",
        b"after editor save",
    )
    .unwrap();
    assert_eq!(fs::read(&target).unwrap(), b"after editor save");
    assert_ne!(fs::metadata(&target).unwrap().ino(), original);

    fs::write(&target, b"abc").unwrap();
    let result = anastro_guest::workspace_io::write_file_if_hash_on_fixture(
        &root,
        "existing.txt",
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
        b"after conditional save",
    )
    .unwrap();
    assert_eq!(
        result,
        anastro_guest::workspace_io::ConditionalWrite::Written
    );
    assert_eq!(fs::read(&target).unwrap(), b"after conditional save");
    assert!(fs::read_dir(&root).unwrap().all(|entry| {
        !entry
            .unwrap()
            .file_name()
            .to_string_lossy()
            .contains(".tmp")
    }));
    m.unmount().unwrap();
}
