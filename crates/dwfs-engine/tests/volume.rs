mod common;

use std::collections::BTreeMap;
use std::sync::Arc;

use anastro_dwfs_engine::Mode;
use anastro_dwfs_engine::ids::{EntryId, Location};
use anastro_dwfs_engine::pack::{PackSize, repack};
use anastro_dwfs_engine::remote::{LocationIndex, ObjectKey, ObjectSink};

use anastro_dwfs_engine::model::{BLOCK_SIZE, Kind, Layer, ROOT_INO};
use anastro_dwfs_engine::snapshot::SnapshotObject;
use anastro_dwfs_engine::volume::MAX_FILE_SIZE;
use anastro_dwfs_engine::{Errno, Error, RenameFlags, SetAttr, XattrSet};
use common::{Env, dump, read_all, resolve};
use uuid::Uuid;

fn errno(r: Result<impl std::fmt::Debug, Error>) -> Errno {
    match r {
        Err(Error::Fs(e)) => e,
        other => panic!("expected an errno, got {other:?}"),
    }
}

#[test]
fn basic_ops_survive_seal_upload_and_a_fresh_runner() {
    let env = Env::new();
    let branch = Uuid::new_v4();
    let v = env.rw("a", branch, 1, None);
    let src = v.create(ROOT_INO, b"src", Kind::Dir, 0o755).unwrap();
    let f = v.create(src.ino, b"main.rs", Kind::File, 0o644).unwrap();
    v.write(f.ino, 0, b"fn main() {}\n").unwrap();
    let big = v.create(ROOT_INO, b"big.bin", Kind::File, 0o600).unwrap();
    let data: Vec<u8> = (0..(BLOCK_SIZE as usize * 6 + 123))
        .map(|i| (i * 7 % 251) as u8)
        .collect();
    v.write(big.ino, 0, &data).unwrap();
    v.symlink(ROOT_INO, b"link", b"src/main.rs").unwrap();
    v.link(f.ino, ROOT_INO, b"hard.rs").unwrap();
    v.setxattr(f.ino, b"com.apple.FinderInfo", b"tags", XattrSet::Create)
        .unwrap();
    v.setxattr(f.ino, b"com.apple.quarantine", b"q", XattrSet::Any)
        .unwrap();
    assert_eq!(v.getattr(f.ino).unwrap().nlink, 2);
    assert_eq!(v.getattr(ROOT_INO).unwrap().nlink, 3);
    let before = dump(&v);

    let s1 = v.checkpoint().unwrap();
    assert!(!s1.unchanged);
    assert_eq!(s1.parent, None);
    assert_eq!(dump(&v), before, "sealing doesn't change the live tree");
    assert_eq!(
        v.getxattr(f.ino, b"com.apple.quarantine").unwrap(),
        b"q",
        "kept live"
    );
    // An unchanged tree makes no new snapshot.
    assert!(v.checkpoint().unwrap().unchanged);

    env.upload(&v, &s1.snapshot_id);
    // A runner with nothing local mounts from metadata alone, read-only.
    let r = env.ro("b", s1.snapshot_id);
    assert_eq!(dump(&r), before);
    let rf = resolve(&r, b"src/main.rs").unwrap();
    assert_eq!(r.getxattr(rf, b"com.apple.FinderInfo").unwrap(), b"tags");
    assert_eq!(
        errno(r.getxattr(rf, b"com.apple.quarantine")),
        Errno::NoAttr,
        "stripped from snapshots"
    );
    assert_eq!(errno(r.write(rf, 0, b"x")), Errno::ReadOnly);
    assert_eq!(r.getattr(rf).unwrap().nlink, 2);

    // The manifest is readable without keys and accounts for every block.
    let obj = SnapshotObject::parse(
        &std::fs::read(
            env.dir
                .path()
                .join("bucket")
                .join(format!("o/{}/snap/{}", env.org, s1.snapshot_id)),
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(obj.header.state, "sealed");
    let refs: i64 = obj.manifest.blocks.iter().map(|b| b.refs).sum();
    assert_eq!(refs, 7);
    assert!(
        obj.manifest
            .packs
            .iter()
            .all(|p| s1.packs_written.contains(p))
    );
}

#[test]
fn partial_writes_truncates_and_holes_across_seals() {
    let env = Env::new();
    let v = env.rw("a", Uuid::new_v4(), 1, None);
    let f = v.create(ROOT_INO, b"db", Kind::File, 0o644).unwrap().ino;
    let mut model = vec![0u8; 0];
    let apply = |model: &mut Vec<u8>, off: usize, d: &[u8]| {
        if model.len() < off + d.len() {
            model.resize(off + d.len(), 0);
        }
        model[off..off + d.len()].copy_from_slice(d);
    };
    let bs = BLOCK_SIZE as usize;
    for (step, (off, len, fill)) in [
        (0, 100, 1u8),
        (5000, 10, 2),
        (bs * 3 + 17, 4096, 3),
        (bs * 9, bs, 4),
        (bs - 10, 20, 5),
    ]
    .into_iter()
    .enumerate()
    {
        let d = vec![fill; len];
        v.write(f, off as u64, &d).unwrap();
        apply(&mut model, off, &d);
        assert_eq!(read_all(&v, f), model, "step {step}");
        if step % 2 == 1 {
            let s = v.checkpoint().unwrap();
            env.upload(&v, &s.snapshot_id);
            assert_eq!(read_all(&v, f), model, "after seal {step}");
        }
    }
    // Shrink into a sealed block, then grow: the tail reads as zeros.
    let cut = bs * 3 + 100;
    v.setattr(
        f,
        SetAttr {
            size: Some(cut as u64),
            ..Default::default()
        },
    )
    .unwrap();
    model.truncate(cut);
    assert_eq!(read_all(&v, f), model);
    v.setattr(
        f,
        SetAttr {
            size: Some(bs as u64 * 5),
            ..Default::default()
        },
    )
    .unwrap();
    model.resize(bs * 5, 0);
    assert_eq!(read_all(&v, f), model);
    let s = v.checkpoint().unwrap();
    env.upload(&v, &s.snapshot_id);
    assert_eq!(read_all(&v, f), model);
    // Down to inline size and back up.
    v.setattr(
        f,
        SetAttr {
            size: Some(300),
            ..Default::default()
        },
    )
    .unwrap();
    model.truncate(300);
    let s3 = v.checkpoint().unwrap();
    env.upload(&v, &s3.snapshot_id);
    v.setattr(
        f,
        SetAttr {
            size: Some(100_000),
            ..Default::default()
        },
    )
    .unwrap();
    model.resize(100_000, 0);
    v.write(f, 99_990, b"0123456789").unwrap();
    apply(&mut model, 99_990, b"0123456789");
    let s2 = v.checkpoint().unwrap();
    assert_eq!(read_all(&v, f), model);
    env.upload(&v, &s.snapshot_id);
    env.upload(&v, &s2.snapshot_id);
    let r = env.ro("r", s2.snapshot_id);
    assert_eq!(read_all(&r, resolve(&r, b"db").unwrap()), model);
}

#[test]
fn layers_follow_the_rules_and_never_reach_snapshots() {
    let env = Env::new();
    let branch = Uuid::new_v4();
    let v = env.rw("a", branch, 1, None);
    let cfg = v
        .create(ROOT_INO, b".dwfs.toml", Kind::File, 0o644)
        .unwrap()
        .ino;
    v.write(cfg, 0, b"format = 1\n[exclude]\nadd = [\"*.log\"]\ninclude = [\"dist/\"]\n[[secret]]\nname = \"e\"\npath = \".env\"\n").unwrap();
    let nm = v
        .create(ROOT_INO, b"node_modules", Kind::Dir, 0o755)
        .unwrap();
    assert_eq!(nm.layer, Layer::Local);
    let dep = v.create(nm.ino, b"dep.js", Kind::File, 0o644).unwrap();
    assert_eq!(dep.layer, Layer::Local);
    v.write(dep.ino, 0, b"local data").unwrap();
    assert_eq!(
        v.create(ROOT_INO, b"dist", Kind::Dir, 0o755).unwrap().layer,
        Layer::Shared
    );
    assert_eq!(
        v.create(ROOT_INO, b"x.log", Kind::File, 0o644)
            .unwrap()
            .layer,
        Layer::Local
    );
    assert_eq!(
        v.create(ROOT_INO, b".env", Kind::File, 0o600)
            .unwrap()
            .layer,
        Layer::Local
    );
    assert_eq!(
        v.create(ROOT_INO, b".DS_Store", Kind::File, 0o644)
            .unwrap()
            .layer,
        Layer::Local
    );
    assert_eq!(
        v.create(ROOT_INO, b"sock", Kind::Socket, 0o644)
            .unwrap()
            .layer,
        Layer::Ephemeral
    );
    let keep = v.create(ROOT_INO, b"keep", Kind::Dir, 0o755).unwrap();
    let inner = v.create(keep.ino, b"a.txt", Kind::File, 0o644).unwrap();
    v.write(inner.ino, 0, b"moved").unwrap();
    // Hardlinks don't cross layers.
    assert_eq!(
        errno(v.link(dep.ino, ROOT_INO, b"dep-link.js")),
        Errno::CrossDev
    );

    // Renaming a shared directory into an excluded name makes its subtree local.
    v.rename(
        ROOT_INO,
        b"keep",
        ROOT_INO,
        b"build",
        RenameFlags::default(),
    )
    .unwrap();
    assert_eq!(v.getattr(inner.ino).unwrap().layer, Layer::Local);
    let s = v.checkpoint().unwrap();
    let live = dump(&v);
    assert!(live.contains_key(b"node_modules/dep.js".as_slice()));

    env.upload(&v, &s.snapshot_id);
    let r = env.ro("r", s.snapshot_id);
    let snap = dump(&r);
    let names: Vec<_> = snap
        .keys()
        .map(|k| String::from_utf8_lossy(k).into_owned())
        .collect();
    assert_eq!(names, [".dwfs.toml", "dist"]);
    assert_eq!(
        r.getattr(ROOT_INO).unwrap().nlink,
        3,
        "root counts only snapshotted subdirectories"
    );

    // The local layer survives a restart of the daemon, the ephemeral one doesn't.
    drop(v);
    let v = env.rw("a", branch, 1, Some(s.snapshot_id));
    let after = dump(&v);
    assert!(after.contains_key(b"node_modules/dep.js".as_slice()));
    assert!(after.contains_key(b"build/a.txt".as_slice()));
    assert!(!after.contains_key(b"sock".as_slice()));
    assert_eq!(read_all(&v, resolve(&v, b"build/a.txt").unwrap()), b"moved");

    // And renaming it back out makes it shared again.
    v.rename(
        ROOT_INO,
        b"build",
        ROOT_INO,
        b"keep",
        RenameFlags::default(),
    )
    .unwrap();
    let s2 = v.checkpoint().unwrap();
    env.upload(&v, &s2.snapshot_id);
    let r2 = env.ro("r2", s2.snapshot_id);
    assert_eq!(
        read_all(&r2, resolve(&r2, b"keep/a.txt").unwrap()),
        b"moved"
    );
}

#[test]
fn workspace_config_size_limit_is_inclusive_and_oversize_fails_closed() {
    const CONFIG_MAX: u64 = 1 << 20;
    let env = Env::new();
    let v = env.rw("config-bound", Uuid::new_v4(), 1, None);
    let config = v
        .create(ROOT_INO, b".dwfs.toml", Kind::File, 0o644)
        .unwrap()
        .ino;
    let mut valid = b"format = 1\n[exclude]\nadd = [\"*.bounded\"]\n#".to_vec();
    valid.resize(CONFIG_MAX as usize, b'x');
    v.write(config, 0, &valid).unwrap();
    assert_eq!(
        v.create(ROOT_INO, b"at-limit.bounded", Kind::File, 0o644)
            .unwrap()
            .layer,
        Layer::Local,
        "a config exactly at the inclusive limit is parsed"
    );

    // The appended byte remains part of a TOML comment, so only the size
    // limit makes the configuration invalid.
    v.write(config, CONFIG_MAX, b"x").unwrap();
    assert_eq!(v.getattr(config).unwrap().size, CONFIG_MAX + 1);
    assert_eq!(
        v.create(ROOT_INO, b"over-limit.bounded", Kind::File, 0o644)
            .unwrap()
            .layer,
        Layer::Shared,
        "oversize config falls back to defaults"
    );

    v.setattr(
        config,
        SetAttr {
            size: Some(CONFIG_MAX),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        v.create(ROOT_INO, b"back-at-limit.bounded", Kind::File, 0o644)
            .unwrap()
            .layer,
        Layer::Local,
        "shrinking the config invalidates the cached default rules"
    );
}

#[test]
fn huge_sparse_external_workspace_config_is_rejected_from_metadata() {
    let env = Env::new();
    let v = env.rw("huge-config", Uuid::new_v4(), 1, None);
    let config = v
        .create(ROOT_INO, b".dwfs.toml", Kind::File, 0o644)
        .unwrap()
        .ino;
    v.write(config, 0, b"format = 1\n[exclude]\nadd = [\"*.bounded\"]\n")
        .unwrap();
    v.setattr(
        config,
        SetAttr {
            size: Some(MAX_FILE_SIZE),
            ..Default::default()
        },
    )
    .unwrap();

    // Sealing converts a file this large to external block metadata. Almost
    // all blocks are sparse, and rule loading must not walk any of them.
    v.checkpoint().unwrap();
    assert_eq!(v.getattr(config).unwrap().size, MAX_FILE_SIZE);
    assert_eq!(
        v.create(ROOT_INO, b"huge.bounded", Kind::File, 0o644)
            .unwrap()
            .layer,
        Layer::Shared,
        "huge external config falls back to defaults"
    );
}

#[test]
fn names_are_byte_exact_with_an_nfc_index() {
    let env = Env::new();
    let v = env.rw("a", Uuid::new_v4(), 1, None);
    let nfc = "caf\u{e9}".as_bytes();
    let nfd = "cafe\u{301}".as_bytes();
    let f = v.create(ROOT_INO, nfc, Kind::File, 0o644).unwrap();
    assert_eq!(
        errno(v.create(ROOT_INO, nfd, Kind::File, 0o644)),
        Errno::Exist
    );
    assert_eq!(
        v.lookup(ROOT_INO, nfd).unwrap().ino,
        f.ino,
        "NFD finds the NFC file"
    );
    assert_eq!(v.readdir(ROOT_INO, None, 10).unwrap()[0].name, nfc);
    v.create(ROOT_INO, b"K", Kind::File, 0o644).unwrap();
    assert_eq!(
        errno(v.create(ROOT_INO, "\u{212a}".as_bytes(), Kind::File, 0o644)),
        Errno::Exist
    );
    // A file may be renamed to another form of its own name.
    v.rename(ROOT_INO, nfc, ROOT_INO, nfd, RenameFlags::default())
        .unwrap();
    assert_eq!(v.readdir(ROOT_INO, None, 10).unwrap()[1].name, nfd);
    assert_eq!(v.lookup(ROOT_INO, nfc).unwrap().ino, f.ino);
    v.unlink(ROOT_INO, nfd).unwrap();
    v.create(ROOT_INO, nfc, Kind::File, 0o644).unwrap();
    assert_eq!(
        errno(v.create(ROOT_INO, b"a/b", Kind::File, 0o644)),
        Errno::Inval
    );
    assert_eq!(
        errno(v.create(ROOT_INO, &[b'x'; 256], Kind::File, 0o644)),
        Errno::NameTooLong
    );
}

#[test]
fn posix_edge_cases() {
    let env = Env::new();
    let v = env.rw("a", Uuid::new_v4(), 1, None);
    let d = v.create(ROOT_INO, b"d", Kind::Dir, 0o755).unwrap().ino;
    let sub = v.create(d, b"sub", Kind::Dir, 0o755).unwrap().ino;
    let f = v.create(d, b"f", Kind::File, 0o644).unwrap().ino;
    assert_eq!(errno(v.rmdir(ROOT_INO, b"d")), Errno::NotEmpty);
    assert_eq!(errno(v.unlink(ROOT_INO, b"d")), Errno::IsDir);
    assert_eq!(
        errno(v.rename(ROOT_INO, b"d", sub, b"x", RenameFlags::default())),
        Errno::Inval
    );
    assert_eq!(
        errno(v.rename(d, b"f", d, b"sub", RenameFlags::default())),
        Errno::IsDir
    );
    assert_eq!(
        errno(v.rename(d, b"sub", d, b"f", RenameFlags::default())),
        Errno::NotDir
    );
    let g = v.create(d, b"g", Kind::File, 0o644).unwrap().ino;
    assert_eq!(
        errno(v.rename(
            d,
            b"f",
            d,
            b"g",
            RenameFlags {
                noreplace: true,
                exchange: false
            }
        )),
        Errno::Exist
    );
    v.rename(d, b"f", d, b"g", RenameFlags::default()).unwrap();
    assert_eq!(errno(v.getattr(g)), Errno::NoEnt);
    assert_eq!(v.lookup(d, b"g").unwrap().ino, f);
    // Directory moves keep link counts right.
    v.rename(d, b"sub", ROOT_INO, b"sub", RenameFlags::default())
        .unwrap();
    assert_eq!(v.getattr(d).unwrap().nlink, 2);
    assert_eq!(v.getattr(ROOT_INO).unwrap().nlink, 4);
    assert_eq!(v.parent(sub).unwrap(), ROOT_INO);
    // Ownership and mode bits (§13.4).
    assert_eq!(
        errno(v.setattr(
            f,
            SetAttr {
                uid: Some(0),
                ..Default::default()
            }
        )),
        Errno::Perm
    );
    let a = v
        .setattr(
            f,
            SetAttr {
                uid: Some(501),
                mode: Some(0o4755),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(a.perm, 0o755);
    assert_eq!(
        errno(v.setxattr(f, b"big", &vec![0; 65537], XattrSet::Any)),
        Errno::TooBig
    );
    assert_eq!(
        errno(v.setxattr(f, b"n", b"v", XattrSet::Replace)),
        Errno::NoAttr
    );
    // Handles.
    let h = v.file_handle(&v.getattr(f).unwrap());
    assert_eq!(v.from_handle(&h).unwrap().ino, f);
    v.unlink(d, b"g").unwrap();
    assert!(v.from_handle(&h).is_err());
}

#[test]
fn rename_exchange_swaps_existing_files() {
    let env = Env::new();
    let branch = Uuid::new_v4();
    let v = env.rw("exchange", branch, 1, None);
    let left = v.create(ROOT_INO, b"left", Kind::File, 0o644).unwrap();
    let right = v.create(ROOT_INO, b"right", Kind::File, 0o600).unwrap();
    v.write(left.ino, 0, b"left contents").unwrap();
    v.write(right.ino, 0, b"right contents").unwrap();
    v.link(left.ino, ROOT_INO, b"left-link").unwrap();
    v.open(left.ino).unwrap();

    v.rename(
        ROOT_INO,
        b"left",
        ROOT_INO,
        b"right",
        RenameFlags {
            noreplace: false,
            exchange: true,
        },
    )
    .unwrap();

    assert_eq!(v.lookup(ROOT_INO, b"left").unwrap().ino, right.ino);
    assert_eq!(v.lookup(ROOT_INO, b"right").unwrap().ino, left.ino);
    assert_eq!(read_all(&v, left.ino), b"left contents");
    assert_eq!(read_all(&v, right.ino), b"right contents");
    assert_eq!(v.getattr(left.ino).unwrap().perm, 0o644);
    assert_eq!(v.getattr(right.ino).unwrap().perm, 0o600);
    assert_eq!(v.getattr(left.ino).unwrap().nlink, 2);
    assert_eq!(v.lookup(ROOT_INO, b"left-link").unwrap().ino, left.ino);
    v.release(left.ino).unwrap();

    // Exchanging two aliases of one inode and exchanging a path with itself
    // are both successful no-ops.
    v.rename(
        ROOT_INO,
        b"right",
        ROOT_INO,
        b"left-link",
        RenameFlags {
            noreplace: false,
            exchange: true,
        },
    )
    .unwrap();
    v.rename(
        ROOT_INO,
        b"left",
        ROOT_INO,
        b"left",
        RenameFlags {
            noreplace: false,
            exchange: true,
        },
    )
    .unwrap();

    // Syncing the exchange persists one complete batch. A fresh volume sees
    // the same inode identities and entries after journal replay.
    v.sync().unwrap();
    let before_restart = dump(&v);
    drop(v);
    let v = env.rw("exchange", branch, 2, None);
    assert_eq!(dump(&v), before_restart);
    assert_eq!(v.lookup(ROOT_INO, b"left").unwrap().ino, right.ino);
    assert_eq!(v.lookup(ROOT_INO, b"right").unwrap().ino, left.ino);
}

#[test]
fn rename_exchange_handles_directories_types_and_parent_link_counts() {
    let env = Env::new();
    let v = env.rw("exchange-dirs", Uuid::new_v4(), 1, None);
    let left = v.create(ROOT_INO, b"left", Kind::Dir, 0o755).unwrap();
    let child = v.create(left.ino, b"child", Kind::File, 0o644).unwrap();
    v.write(child.ino, 0, b"inside").unwrap();
    let parent = v.create(ROOT_INO, b"parent", Kind::Dir, 0o755).unwrap();
    let right = v.create(parent.ino, b"right", Kind::File, 0o600).unwrap();
    v.write(right.ino, 0, b"outside").unwrap();
    assert_eq!(v.getattr(ROOT_INO).unwrap().nlink, 4);
    assert_eq!(v.getattr(parent.ino).unwrap().nlink, 2);

    v.rename(
        ROOT_INO,
        b"left",
        parent.ino,
        b"right",
        RenameFlags {
            noreplace: false,
            exchange: true,
        },
    )
    .unwrap();

    assert_eq!(v.lookup(ROOT_INO, b"left").unwrap().ino, right.ino);
    assert_eq!(v.lookup(parent.ino, b"right").unwrap().ino, left.ino);
    assert_eq!(v.parent(left.ino).unwrap(), parent.ino);
    assert_eq!(v.lookup(left.ino, b"child").unwrap().ino, child.ino);
    assert_eq!(read_all(&v, child.ino), b"inside");
    assert_eq!(read_all(&v, right.ino), b"outside");
    assert_eq!(v.getattr(ROOT_INO).unwrap().nlink, 3);
    assert_eq!(v.getattr(parent.ino).unwrap().nlink, 3);

    // Either direction that would put a directory below itself is rejected
    // before the tree changes.
    assert_eq!(
        errno(v.rename(
            parent.ino,
            b"right",
            left.ino,
            b"child",
            RenameFlags {
                noreplace: false,
                exchange: true,
            },
        )),
        Errno::Inval
    );
    assert_eq!(
        errno(v.rename(
            left.ino,
            b"child",
            parent.ino,
            b"right",
            RenameFlags {
                noreplace: false,
                exchange: true,
            },
        )),
        Errno::Inval
    );
    assert_eq!(v.lookup(parent.ino, b"right").unwrap().ino, left.ino);
    assert_eq!(v.lookup(left.ino, b"child").unwrap().ino, child.ino);
}

#[test]
fn rename_exchange_validates_flags_and_requires_both_entries() {
    let env = Env::new();
    let v = env.rw("exchange-errors", Uuid::new_v4(), 1, None);
    let left = v.create(ROOT_INO, b"left", Kind::File, 0o644).unwrap();
    let right = v.create(ROOT_INO, b"right", Kind::File, 0o644).unwrap();
    assert_eq!(
        errno(v.rename(
            ROOT_INO,
            b"left",
            ROOT_INO,
            b"right",
            RenameFlags {
                noreplace: true,
                exchange: true,
            },
        )),
        Errno::Inval
    );
    assert_eq!(
        errno(v.rename(
            ROOT_INO,
            b"left",
            ROOT_INO,
            b"missing",
            RenameFlags {
                noreplace: false,
                exchange: true,
            },
        )),
        Errno::NoEnt
    );
    assert_eq!(v.lookup(ROOT_INO, b"left").unwrap().ino, left.ino);
    assert_eq!(v.lookup(ROOT_INO, b"right").unwrap().ino, right.ino);
}

#[test]
fn rename_exchange_relayers_both_sides_and_refuses_cross_layer_hardlinks() {
    let env = Env::new();
    let branch = Uuid::new_v4();
    let v = env.rw("exchange-layers", branch, 1, None);
    let config = v
        .create(ROOT_INO, b".dwfs.toml", Kind::File, 0o644)
        .unwrap();
    v.write(
        config.ino,
        0,
        b"format = 1\n[exclude]\nadd = [\"*.local\"]\n",
    )
    .unwrap();
    let shared = v
        .create(ROOT_INO, b"shared.txt", Kind::File, 0o644)
        .unwrap();
    let local = v
        .create(ROOT_INO, b"private.local", Kind::File, 0o600)
        .unwrap();
    v.write(shared.ino, 0, b"shared inode").unwrap();
    v.write(local.ino, 0, b"local inode").unwrap();

    v.rename(
        ROOT_INO,
        b"shared.txt",
        ROOT_INO,
        b"private.local",
        RenameFlags {
            noreplace: false,
            exchange: true,
        },
    )
    .unwrap();
    assert_eq!(v.getattr(shared.ino).unwrap().layer, Layer::Local);
    assert_eq!(v.getattr(local.ino).unwrap().layer, Layer::Shared);
    assert_eq!(read_all(&v, shared.ino), b"shared inode");
    assert_eq!(read_all(&v, local.ino), b"local inode");

    let snapshot = v.checkpoint().unwrap();
    env.upload(&v, &snapshot.snapshot_id);
    let ro = env.ro("exchange-layers-ro", snapshot.snapshot_id);
    assert_eq!(
        read_all(&ro, resolve(&ro, b"shared.txt").unwrap()),
        b"local inode"
    );
    assert!(resolve(&ro, b"private.local").is_none());

    let linked = v
        .create(ROOT_INO, b"linked.txt", Kind::File, 0o644)
        .unwrap();
    v.link(linked.ino, ROOT_INO, b"linked-again.txt").unwrap();
    let local2 = v
        .create(ROOT_INO, b"second.local", Kind::File, 0o600)
        .unwrap();
    assert_eq!(
        errno(v.rename(
            ROOT_INO,
            b"linked.txt",
            ROOT_INO,
            b"second.local",
            RenameFlags {
                noreplace: false,
                exchange: true,
            },
        )),
        Errno::CrossDev
    );
    assert_eq!(v.lookup(ROOT_INO, b"linked.txt").unwrap().ino, linked.ino);
    assert_eq!(v.lookup(ROOT_INO, b"second.local").unwrap().ino, local2.ino);
}

#[test]
fn rename_exchange_rejects_an_oversized_journal_batch_before_mutation() {
    let env = Env::new();
    let branch = Uuid::new_v4();
    let state_name = "exchange-batch-limit";
    let v = env.rw(state_name, branch, 1, None);
    let config = v
        .create(ROOT_INO, b".dwfs.toml", Kind::File, 0o644)
        .unwrap();
    v.write(
        config.ino,
        0,
        b"format = 1\n[exclude]\nadd = [\"*.local\"]\n",
    )
    .unwrap();
    let shared = v.create(ROOT_INO, b"shared", Kind::Dir, 0o755).unwrap();
    let victim = v.create(shared.ino, b"victim", Kind::File, 0o644).unwrap();
    let local = v
        .create(ROOT_INO, b"private.local", Kind::Dir, 0o700)
        .unwrap();
    let xattr_value = vec![0x5a; 64 << 10];
    let xattr_names: Vec<Vec<u8>> = (0..16)
        .map(|i| format!("security.batch-limit-{i:02}").into_bytes())
        .collect();
    for name in &xattr_names {
        v.setxattr(victim.ino, name, &xattr_value, XattrSet::Create)
            .unwrap();
    }
    v.sync().unwrap();

    let before = dump(&v);
    let journal_path = env
        .state(state_name)
        .join("volumes")
        .join(branch.to_string())
        .join("journal.v2");
    let journal_len = std::fs::metadata(&journal_path).unwrap().len();
    assert_eq!(
        errno(v.rename(
            ROOT_INO,
            b"shared",
            ROOT_INO,
            b"private.local",
            RenameFlags {
                noreplace: false,
                exchange: true,
            },
        )),
        Errno::TooBig
    );

    assert_eq!(dump(&v), before);
    assert_eq!(v.lookup(ROOT_INO, b"shared").unwrap().ino, shared.ino);
    assert_eq!(v.lookup(ROOT_INO, b"private.local").unwrap().ino, local.ino);
    assert_eq!(v.getattr(victim.ino).unwrap().layer, Layer::Shared);
    for name in &xattr_names {
        assert_eq!(v.getxattr(victim.ino, name).unwrap(), xattr_value);
    }
    v.sync().unwrap();
    assert_eq!(std::fs::metadata(&journal_path).unwrap().len(), journal_len);
    drop(v);

    let v = env.rw(state_name, branch, 1, None);
    assert_eq!(std::fs::metadata(&journal_path).unwrap().len(), journal_len);
    assert_eq!(dump(&v), before);
    assert_eq!(v.lookup(ROOT_INO, b"shared").unwrap().ino, shared.ino);
    assert_eq!(v.lookup(ROOT_INO, b"private.local").unwrap().ino, local.ino);
    assert_eq!(v.getattr(victim.ino).unwrap().layer, Layer::Shared);
    for name in &xattr_names {
        assert_eq!(v.getxattr(victim.ino, name).unwrap(), xattr_value);
    }
}

#[test]
fn rename_exchange_rejects_over_budget_subtree_without_mutation() {
    let env = Env::new();
    let branch = Uuid::new_v4();
    let v = env.rw("exchange-budget", branch, 1, None);
    let broad = v.create(ROOT_INO, b"broad", Kind::Dir, 0o755).unwrap();
    // The first plan consumes the full node allowance. The second exchange
    // plan must share that budget rather than starting from zero.
    for i in 0..4095 {
        let name = format!("f{i:05}");
        v.create(broad.ino, name.as_bytes(), Kind::File, 0o644)
            .unwrap();
    }
    let other = v.create(ROOT_INO, b"other", Kind::File, 0o600).unwrap();
    let before = dump(&v);
    assert_eq!(
        errno(v.rename(
            ROOT_INO,
            b"broad",
            ROOT_INO,
            b"other",
            RenameFlags {
                noreplace: false,
                exchange: true
            }
        )),
        Errno::TooBig
    );
    assert_eq!(dump(&v), before);
    assert_eq!(v.lookup(ROOT_INO, b"other").unwrap().ino, other.ino);
    v.sync().unwrap();
    drop(v);
    let reopened = env.rw("exchange-budget", branch, 2, None);
    assert_eq!(dump(&reopened), before);
}

#[test]
fn rename_exchange_rejects_deep_generated_paths_without_mutation() {
    let env = Env::new();
    let branch = Uuid::new_v4();
    let v = env.rw("exchange-deep-budget", branch, 1, None);
    let deep = v.create(ROOT_INO, b"deep", Kind::Dir, 0o755).unwrap();
    let component = [b'd'; 63];
    let mut parent = deep.ino;
    for _ in 0..190 {
        parent = v.create(parent, &component, Kind::Dir, 0o755).unwrap().ino;
    }
    let leaf = v.create(parent, b"leaf", Kind::File, 0o644).unwrap();
    v.write(leaf.ino, 0, b"still here").unwrap();
    let other = v.create(ROOT_INO, b"other", Kind::File, 0o600).unwrap();
    let before = dump(&v);

    assert_eq!(
        errno(v.rename(
            ROOT_INO,
            b"deep",
            ROOT_INO,
            b"other",
            RenameFlags {
                noreplace: false,
                exchange: true
            }
        )),
        Errno::TooBig
    );
    assert_eq!(dump(&v), before);
    assert_eq!(v.lookup(ROOT_INO, b"deep").unwrap().ino, deep.ino);
    assert_eq!(v.lookup(ROOT_INO, b"other").unwrap().ino, other.ino);
    assert_eq!(read_all(&v, leaf.ino), b"still here");

    v.sync().unwrap();
    drop(v);
    let reopened = env.rw("exchange-deep-budget", branch, 2, None);
    assert_eq!(dump(&reopened), before);
    assert_eq!(read_all(&reopened, leaf.ino), b"still here");
}

#[test]
fn rename_exchange_rejects_xattr_heavy_relayer_without_mutation() {
    let env = Env::new();
    let branch = Uuid::new_v4();
    let v = env.rw("exchange-xattr-budget", branch, 1, None);
    let config = v
        .create(ROOT_INO, b".dwfs.toml", Kind::File, 0o644)
        .unwrap();
    v.write(
        config.ino,
        0,
        b"format = 1\n[exclude]\nadd = [\"*.local\"]\n",
    )
    .unwrap();
    let shared = v.create(ROOT_INO, b"shared", Kind::Dir, 0o755).unwrap();
    let file = v.create(shared.ino, b"file", Kind::File, 0o644).unwrap();
    let value = vec![0x5a; 65_536];
    for i in 0..129 {
        let name = format!("large-{i:03}");
        v.setxattr(file.ino, name.as_bytes(), &value, XattrSet::Create)
            .unwrap();
    }
    let local = v
        .create(ROOT_INO, b"private.local", Kind::Dir, 0o700)
        .unwrap();
    assert_eq!(v.getattr(shared.ino).unwrap().layer, Layer::Shared);
    assert_eq!(v.getattr(local.ino).unwrap().layer, Layer::Local);
    let before = dump(&v);

    assert_eq!(
        errno(v.rename(
            ROOT_INO,
            b"shared",
            ROOT_INO,
            b"private.local",
            RenameFlags {
                noreplace: false,
                exchange: true
            }
        )),
        Errno::TooBig
    );
    assert_eq!(dump(&v), before);
    assert_eq!(v.lookup(ROOT_INO, b"shared").unwrap().ino, shared.ino);
    assert_eq!(v.lookup(ROOT_INO, b"private.local").unwrap().ino, local.ino);
    assert_eq!(v.getattr(shared.ino).unwrap().layer, Layer::Shared);
    assert_eq!(v.getattr(local.ino).unwrap().layer, Layer::Local);
    assert_eq!(v.listxattr(file.ino).unwrap().len(), 129);
    assert_eq!(v.getxattr(file.ino, b"large-128").unwrap(), value);

    v.sync().unwrap();
    drop(v);
    let reopened = env.rw("exchange-xattr-budget", branch, 2, None);
    assert_eq!(dump(&reopened), before);
    assert_eq!(reopened.listxattr(file.ino).unwrap().len(), 129);
    assert_eq!(reopened.getxattr(file.ino, b"large-128").unwrap(), value);
}

#[test]
fn unlinked_open_files_stay_readable_and_are_never_sealed() {
    let env = Env::new();
    let v = env.rw("a", Uuid::new_v4(), 1, None);
    let f = v.create(ROOT_INO, b"tmp", Kind::File, 0o644).unwrap().ino;
    v.write(f, 0, &vec![9u8; 200_000]).unwrap();
    v.checkpoint().unwrap();
    v.open(f).unwrap();
    v.unlink(ROOT_INO, b"tmp").unwrap();
    assert_eq!(errno(v.lookup(ROOT_INO, b"tmp")), Errno::NoEnt);
    v.write(f, 0, b"still writable").unwrap();
    let s = v.checkpoint().unwrap();
    assert_eq!(&read_all(&v, f)[..14], b"still writable");
    assert_eq!(read_all(&v, f).len(), 200_000);
    let refs: i64 = s.manifest.blocks.iter().map(|b| b.refs).sum();
    assert!(
        refs < 0,
        "the snapshot drops the file's blocks: {:?}",
        s.manifest.blocks
    );
    v.release(f).unwrap();
    assert_eq!(errno(v.getattr(f)), Errno::NoEnt);
}

#[test]
fn a_restart_after_sealing_an_unlinked_open_file_mounts() {
    let env = Env::new();
    let branch = Uuid::new_v4();
    let v = env.rw("a", branch, 1, None);
    let f = v.create(ROOT_INO, b"tmp", Kind::File, 0o644).unwrap().ino;
    v.write(f, 0, b"dirty when unlinked").unwrap();
    v.open(f).unwrap();
    v.unlink(ROOT_INO, b"tmp").unwrap();
    let s = v.checkpoint().unwrap().snapshot_id;
    std::mem::forget(v);

    let v = env.rw("a", branch, 2, Some(s));
    assert_eq!(errno(v.getattr(f)), Errno::NoEnt, "gone with its process");
    assert_eq!(errno(v.lookup(ROOT_INO, b"tmp")), Errno::NoEnt);

    // And a crash with no seal since the unlink.
    let g = v.create(ROOT_INO, b"tmp2", Kind::File, 0o644).unwrap().ino;
    v.write(g, 0, b"never sealed").unwrap();
    v.open(g).unwrap();
    v.unlink(ROOT_INO, b"tmp2").unwrap();
    let kept = v.create(ROOT_INO, b"kept", Kind::File, 0o644).unwrap().ino;
    v.write(kept, 0, b"synced").unwrap();
    v.fsync(kept).unwrap();
    std::mem::forget(v);

    let v = env.rw("a", branch, 3, Some(s));
    assert_eq!(errno(v.getattr(g)), Errno::NoEnt);
    assert_eq!(read_all(&v, resolve(&v, b"kept").unwrap()), b"synced");
    let h = v.create(ROOT_INO, b"new", Kind::File, 0o644).unwrap().ino;
    v.write(h, 0, b"fresh").unwrap();
    assert_eq!(
        read_all(&v, h),
        b"fresh",
        "no stale data under a reused inode"
    );
}

#[test]
fn restart_replays_the_journal_and_time_travel_branches() {
    let env = Env::new();
    let branch = Uuid::new_v4();
    let v = env.rw("a", branch, 1, None);
    let f = v.create(ROOT_INO, b"f", Kind::File, 0o644).unwrap().ino;
    v.write(f, 0, b"one").unwrap();
    let s1 = v.checkpoint().unwrap().snapshot_id;
    v.write(f, 0, b"two").unwrap();
    v.create(ROOT_INO, b"d", Kind::Dir, 0o755).unwrap();
    v.fsync(f).unwrap();
    let live = dump(&v);
    drop(v);

    assert_eq!(
        anastro_dwfs_engine::Volume::local_head(&env.state("a"), branch).unwrap(),
        Some(s1)
    );
    let v = env.rw("a", branch, 2, Some(s1));
    assert_eq!(dump(&v), live, "unsealed changes come back after a restart");
    assert_eq!(v.epoch(), 2);
    let s2 = v.checkpoint().unwrap();
    assert_eq!(s2.parent, Some(s1));
    assert_eq!(s2.epoch, 2);

    // Mounting another head drops local state.
    drop(v);
    let v = env.rw("a", branch, 3, Some(s1));
    assert_eq!(read_all(&v, resolve(&v, b"f").unwrap()), b"one");
    drop(v);

    // Time travel: a new branch from an old snapshot.
    let nb = env.rw("a", Uuid::new_v4(), 4, Some(s1));
    assert_eq!(read_all(&nb, resolve(&nb, b"f").unwrap()), b"one");
    let g = nb.create(ROOT_INO, b"g", Kind::File, 0o644).unwrap();
    assert!(g.ino > f, "inode numbers keep increasing on the new branch");
    assert_eq!(nb.checkpoint().unwrap().parent, Some(s1));
}

/// Composing every manifest on a chain gives exactly the nodes and block
/// references reachable from the last root: GC can mark without keys.
#[test]
fn manifests_compose_to_the_reachable_set() {
    let env = Env::new();
    let v = env.rw("a", Uuid::new_v4(), 1, None);
    let mut nodes: BTreeMap<_, i64> = BTreeMap::new();
    let mut blocks: BTreeMap<_, i64> = BTreeMap::new();
    let mut last = None;
    for round in 0..6u32 {
        for i in 0..40u32 {
            let name = format!("f{}", (i * 7 + round) % 60);
            let ino = match v.lookup(ROOT_INO, name.as_bytes()) {
                Ok(a) => a.ino,
                Err(_) => {
                    v.create(ROOT_INO, name.as_bytes(), Kind::File, 0o644)
                        .unwrap()
                        .ino
                }
            };
            let len = ((i * 13_001 + round * 70_001) % 400_000) as usize;
            let byte = (i % 3) as u8 + 1;
            v.setattr(
                ino,
                SetAttr {
                    size: Some(0),
                    ..Default::default()
                },
            )
            .unwrap();
            v.write(ino, 0, &vec![byte; len]).unwrap();
        }
        if round % 2 == 1 {
            v.unlink(ROOT_INO, format!("f{round}").as_bytes()).ok();
        }
        let s = v.checkpoint().unwrap();
        env.upload(&v, &s.snapshot_id);
        for n in &s.manifest.nodes_added {
            *nodes.entry(n.id).or_default() += 1;
        }
        for n in &s.manifest.nodes_removed {
            *nodes.entry(*n).or_default() -= 1;
        }
        for b in &s.manifest.blocks {
            *blocks.entry(b.id).or_default() += b.refs;
        }
        last = Some(s.snapshot_id);
    }
    nodes.retain(|_, c| *c != 0);
    blocks.retain(|_, c| *c != 0);
    assert!(nodes.values().all(|c| *c == 1));
    assert!(blocks.values().all(|c| *c > 0));

    // What's actually reachable, read by a fresh runner.
    let r = env.ro("r", last.unwrap());
    let (seen_nodes, seen_blocks) = r.snapshot_refs(&last.unwrap()).unwrap();
    assert_eq!(
        nodes
            .keys()
            .copied()
            .collect::<std::collections::BTreeSet<_>>(),
        seen_nodes
    );
    assert_eq!(blocks, seen_blocks);
}

#[test]
fn identical_blocks_are_stored_once() {
    let env = Env::new();
    let v = env.rw("a", Uuid::new_v4(), 1, None);
    let data = vec![42u8; BLOCK_SIZE as usize * 8];
    let a = v.create(ROOT_INO, b"a", Kind::File, 0o644).unwrap().ino;
    v.write(a, 0, &data).unwrap();
    let s1 = v.checkpoint().unwrap();
    assert_eq!(s1.blocks_written, 1, "eight equal blocks");
    let b = v.create(ROOT_INO, b"b", Kind::File, 0o644).unwrap().ino;
    v.write(b, 0, &data).unwrap();
    let s2 = v.checkpoint().unwrap();
    assert_eq!(s2.blocks_written, 0, "deduplicated against the local pack");
    assert_eq!(s2.manifest.blocks.len(), 1);
    assert_eq!(s2.manifest.blocks[0].refs, 8);
    assert!(
        s1.packs_written
            .iter()
            .any(|p| s2.manifest.packs.contains(p))
    );
    env.upload(&v, &s1.snapshot_id);
    env.upload(&v, &s2.snapshot_id);
    let r = env.ro("r", s2.snapshot_id);
    assert_eq!(read_all(&r, resolve(&r, b"b").unwrap()), data);
}

struct Index(BTreeMap<EntryId, Location>);

impl LocationIndex for Index {
    fn lookup(&self, ids: &[EntryId]) -> anastro_dwfs_engine::Result<Vec<Option<Location>>> {
        Ok(ids.iter().map(|i| self.0.get(i).copied()).collect())
    }
}

/// After a keyless repack deletes the original packs, every hint in the
/// tree is stale; readers fall back to the location index (§13.8).
#[test]
fn reads_survive_a_repack_through_the_location_index() {
    let env = Env::new();
    let v = env.rw("a", Uuid::new_v4(), 1, None);
    for i in 0..20u32 {
        let f = v
            .create(ROOT_INO, format!("f{i}").as_bytes(), Kind::File, 0o644)
            .unwrap()
            .ino;
        v.write(f, 0, &vec![i as u8; 100_000 + i as usize]).unwrap();
    }
    let s = v.checkpoint().unwrap();
    env.upload(&v, &s.snapshot_id);
    let want = dump(&v);

    let remote = env.remote();
    let originals: Vec<_> = s
        .manifest
        .packs
        .iter()
        .map(|p| (*p, v.store().read_pack(p).unwrap()))
        .collect();
    let inputs: Vec<_> = originals.iter().map(|(p, b)| (*p, &b[..])).collect();
    let out = repack(&inputs, |_| true, PackSize::default()).unwrap();
    assert_eq!(out.len(), 1);
    let mut index = BTreeMap::new();
    env.rt.block_on(async {
        for r in &out {
            remote
                .put(&ObjectKey::Pack(r.pack.id), r.pack.bytes.clone().into())
                .await
                .unwrap();
        }
    });
    for l in out.iter().flat_map(|r| &r.moved) {
        index.insert(l.entry(), *l);
    }
    for (p, _) in &originals {
        std::fs::remove_file(
            env.dir
                .path()
                .join("bucket")
                .join(ObjectKey::Pack(*p).path(env.org)),
        )
        .unwrap();
    }

    let mut o = env.opts(&env.state("fresh"), Mode::ReadOnly, Some(s.snapshot_id));
    o.locations = Some(Arc::new(Index(index)));
    let r = anastro_dwfs_engine::Volume::mount(o).unwrap();
    assert_eq!(dump(&r), want);

    let lost = anastro_dwfs_engine::Volume::mount(env.opts(
        &env.state("no-index"),
        Mode::ReadOnly,
        Some(s.snapshot_id),
    ));
    assert!(
        lost.is_err(),
        "a snapshot with unreachable metadata must fail before mount publication"
    );
}

/// Frontends call in from many threads; checkpoints cut between whole
/// operations.
#[test]
fn concurrent_writers_and_checkpoints() {
    fn assert_sync<T: Send + Sync>() {}
    assert_sync::<anastro_dwfs_engine::Volume>();

    let env = Env::new();
    let v = Arc::new(env.rw("a", Uuid::new_v4(), 1, None));
    let writers: Vec<_> = (0..4u8)
        .map(|t| {
            let v = v.clone();
            std::thread::spawn(move || {
                let d = v
                    .create(ROOT_INO, format!("t{t}").as_bytes(), Kind::Dir, 0o755)
                    .unwrap()
                    .ino;
                for i in 0..50u32 {
                    let f = v
                        .create(d, format!("f{i}").as_bytes(), Kind::File, 0o644)
                        .unwrap()
                        .ino;
                    // Every file is written whole by one call: a snapshot sees all of it or none.
                    v.write(f, 0, &vec![t; 70_000]).unwrap();
                    assert_eq!(v.read(f, 0, 70_000).unwrap(), vec![t; 70_000]);
                }
            })
        })
        .collect();
    let mut snaps = Vec::new();
    while writers.iter().any(|w| !w.is_finished()) {
        let s = v.checkpoint().unwrap();
        if !s.unchanged {
            snaps.push(s.snapshot_id);
        }
    }
    for w in writers {
        w.join().unwrap();
    }
    snaps.push(v.checkpoint().unwrap().snapshot_id);
    let step = snaps.len().div_ceil(4);
    for (n, id) in snaps.iter().enumerate() {
        env.upload(&v, id);
        if n % step != 0 {
            continue;
        }
        let r = env.ro(&format!("r{n}"), *id);
        for (path, node) in dump(&r) {
            if let common::Node::File(data) = node {
                assert!(data.is_empty() || data.len() == 70_000, "{path:?} is torn");
            }
        }
    }
    assert_eq!(dump(&env.ro("last", *snaps.last().unwrap())).len(), 4 + 200);
}

/// Flush plus seal with a small change on a 20k-file tree (§13.7 budget:
/// p50 ≤ 20 ms, p99 ≤ 250 ms). Numbers only mean something in a release
/// build: `cargo test --release -p anastro-dwfs-engine -- --ignored latency --nocapture`.
#[test]
#[ignore]
fn checkpoint_latency() {
    let env = Env::new();
    let v = env.rw("a", Uuid::new_v4(), 1, None);
    let mut files = Vec::new();
    for d in 0..100u32 {
        let dir = v
            .create(ROOT_INO, format!("d{d}").as_bytes(), Kind::Dir, 0o755)
            .unwrap()
            .ino;
        for f in 0..200u32 {
            let ino = v
                .create(dir, format!("f{f}.ts").as_bytes(), Kind::File, 0o644)
                .unwrap()
                .ino;
            v.write(ino, 0, format!("export const x = {f};").as_bytes())
                .unwrap();
            files.push(ino);
        }
    }
    let first = std::time::Instant::now();
    v.checkpoint().unwrap();
    println!("initial seal of 20k files: {:?}", first.elapsed());
    let mut times = Vec::new();
    for i in 0..200usize {
        let f = files[(i * 7919) % files.len()];
        v.write(f, 0, b"edited").unwrap();
        let t = std::time::Instant::now();
        let s = v.checkpoint().unwrap();
        times.push(t.elapsed());
        assert!(!s.unchanged);
    }
    times.sort();
    println!(
        "p50 {:?} p99 {:?}",
        times[times.len() / 2],
        times[times.len() * 99 / 100]
    );
}

/// `fsync` means locally durable (§13.6): a daemon that dies without
/// unmounting comes back with everything synced.
#[test]
fn synced_writes_survive_a_crash() {
    let env = Env::new();
    let branch = Uuid::new_v4();
    let v = env.rw("a", branch, 1, None);
    let f = v.create(ROOT_INO, b"wal", Kind::File, 0o644).unwrap().ino;
    v.write(f, 0, &vec![1u8; 100_000]).unwrap();
    let s = v.checkpoint().unwrap().snapshot_id;
    v.write(f, 50_000, &vec![2u8; 100_000]).unwrap();
    v.create(ROOT_INO, b"node_modules", Kind::Dir, 0o755)
        .unwrap();
    v.fsync(f).unwrap();
    let synced = dump(&v);
    v.write(f, 0, b"lost or kept, never torn metadata").unwrap();
    std::mem::forget(v);
    let v = env.rw("a", branch, 1, Some(s));
    let after = dump(&v);
    assert_eq!(
        after.keys().collect::<Vec<_>>(),
        synced.keys().collect::<Vec<_>>()
    );
    let data = read_all(&v, resolve(&v, b"wal").unwrap());
    assert_eq!(data.len(), 150_000);
    assert_eq!(&data[60_000..], &vec![2u8; 90_000][..]);
}

#[test]
fn snapshots_upload_in_order() {
    let env = Env::new();
    let v = env.rw("a", Uuid::new_v4(), 1, None);
    v.create(ROOT_INO, b"a", Kind::File, 0o644).unwrap();
    let s1 = v.checkpoint().unwrap().snapshot_id;
    v.create(ROOT_INO, b"b", Kind::File, 0o644).unwrap();
    let s2 = v.checkpoint().unwrap().snapshot_id;
    let remote = env.remote();
    assert!(env.rt.block_on(v.store().upload(&s2, &remote)).is_err());
    env.upload(&v, &s1);
    env.upload(&v, &s2);
    env.upload(&v, &s2);
}

#[test]
fn snapshot_metadata_publishes_before_packs() {
    let env = Env::new();
    let v = env.rw("a", Uuid::new_v4(), 1, None);
    let f = v.create(ROOT_INO, b"a", Kind::File, 0o644).unwrap();
    v.write(f.ino, 0, &vec![7; BLOCK_SIZE as usize * 2])
        .unwrap();
    let snapshot = v.checkpoint().unwrap().snapshot_id;
    let remote = env.remote();

    env.rt
        .block_on(v.store().publish_snapshot(&snapshot, &remote))
        .unwrap();
    assert!(
        env.rt
            .block_on(remote.exists(&ObjectKey::Snapshot(snapshot)))
            .unwrap()
    );
    let object = v.store().read_snapshot(&snapshot).unwrap();
    assert!(object.manifest.packs.iter().all(|pack| {
        !env.rt
            .block_on(remote.exists(&ObjectKey::Pack(*pack)))
            .unwrap()
    }));

    env.upload(&v, &snapshot);
    assert!(object.manifest.packs.iter().all(|pack| {
        env.rt
            .block_on(remote.exists(&ObjectKey::Pack(*pack)))
            .unwrap()
    }));
}
