mod common;

use anastro_dwfs_engine::browse::{Change, PathChange};
use anastro_dwfs_engine::model::{BLOCK_SIZE, Kind, ROOT_INO};
use anastro_dwfs_engine::{Errno, Error, RenameFlags, SetAttr, XattrSet};
use common::Env;
use uuid::Uuid;

fn summary(changes: &[PathChange]) -> Vec<String> {
    changes
        .iter()
        .map(|c| {
            let p = String::from_utf8_lossy(&c.path);
            let tag = match c.change {
                Change::Added => "A",
                Change::Deleted => "D",
                Change::Modified if c.content => "M",
                Change::Modified => "m",
                Change::Renamed => "R",
            };
            match &c.from {
                Some(f) => format!("{tag} {} -> {p}", String::from_utf8_lossy(f)),
                None => format!("{tag} {p}"),
            }
        })
        .collect()
}

#[test]
fn diffs_by_path_and_reads_snapshots_with_the_lineage_key_alone() {
    let env = Env::new();
    let v = env.rw("a", Uuid::new_v4(), 1, None);
    let file = |dir: u64, name: &[u8], data: &[u8]| {
        let f = v.create(dir, name, Kind::File, 0o644).unwrap();
        v.write(f.ino, 0, data).unwrap();
        f.ino
    };
    let src = v.create(ROOT_INO, b"src", Kind::Dir, 0o755).unwrap().ino;
    let main = file(src, b"main.rs", b"fn main() {}\n");
    file(ROOT_INO, b"README", b"hello\n");
    let docs = v.create(ROOT_INO, b"docs", Kind::Dir, 0o755).unwrap().ino;
    file(docs, b"a.md", b"# a\n");
    file(ROOT_INO, b"gone.txt", b"bye\n");
    let keep = file(ROOT_INO, b"keep.txt", b"same\n");
    let big: Vec<u8> = (0..(BLOCK_SIZE as usize * 6 + 5))
        .map(|i| (i % 253) as u8)
        .collect();
    let big_ino = file(ROOT_INO, b"big.bin", &big);
    v.symlink(ROOT_INO, b"link", b"src/main.rs").unwrap();
    let old = v.create(ROOT_INO, b"old", Kind::Dir, 0o755).unwrap().ino;
    file(old, b"x", b"x\n");
    let nm = v
        .create(ROOT_INO, b"node_modules", Kind::Dir, 0o755)
        .unwrap()
        .ino;
    file(nm, b"dep.js", b"local\n");
    let s1 = v.checkpoint().unwrap().snapshot_id;

    v.write(main, 0, b"fn main() { 1 }\n").unwrap();
    v.rename(
        ROOT_INO,
        b"docs",
        ROOT_INO,
        b"guide",
        RenameFlags::default(),
    )
    .unwrap();
    v.unlink(ROOT_INO, b"gone.txt").unwrap();
    file(ROOT_INO, b"new.txt", b"new\n");
    // An editor's save: a new file renamed over the old name.
    file(ROOT_INO, b".README.swp", b"hello, world\n");
    v.rename(
        ROOT_INO,
        b".README.swp",
        ROOT_INO,
        b"README",
        RenameFlags::default(),
    )
    .unwrap();
    v.setattr(
        keep,
        SetAttr {
            mode: Some(0o600),
            ..Default::default()
        },
    )
    .unwrap();
    let mut big2 = big.clone();
    big2[BLOCK_SIZE as usize * 3 + 7] ^= 0xff;
    v.write(
        big_ino,
        BLOCK_SIZE * 3 + 7,
        &big2[BLOCK_SIZE as usize * 3 + 7..][..1],
    )
    .unwrap();
    v.setxattr(main, b"com.apple.FinderInfo", b"tag", XattrSet::Any)
        .unwrap();
    v.unlink(old, b"x").unwrap();
    v.rmdir(ROOT_INO, b"old").unwrap();
    file(nm, b"more.js", b"local too\n");
    let s2 = v.checkpoint().unwrap().snapshot_id;

    env.upload(&v, &s1);
    env.upload(&v, &s2);
    // A runner that holds only the LMK (an RO mount of either snapshot).
    let r = env.ro("r", s1);
    let changes = r.diff_paths(&s1, &s2).unwrap();
    assert_eq!(
        summary(&changes),
        [
            "M README",
            "M big.bin",
            "D gone.txt",
            "R docs -> guide",
            "m keep.txt",
            "A new.txt",
            "D old",
            "D old/x",
            "M src/main.rs",
        ]
    );
    let readme = &changes[0];
    assert_eq!(readme.old.as_ref().unwrap().size, 6);
    assert_eq!(readme.new.as_ref().unwrap().size, 13);
    let keep_c = &changes[4];
    assert_eq!(keep_c.old.as_ref().unwrap().mode, 0o644);
    assert_eq!(keep_c.new.as_ref().unwrap().mode, 0o600);
    assert!(r.diff_paths(&s2, &s2).unwrap().is_empty());
    let back = summary(&r.diff_paths(&s2, &s1).unwrap());
    assert!(back.contains(&"R guide -> docs".to_string()), "{back:?}");
    assert!(back.contains(&"A old/x".to_string()), "{back:?}");

    // Reading either snapshot by path.
    let t1 = r.snapshot_tree(&s1).unwrap();
    let t2 = r.snapshot_tree(&s2).unwrap();
    let (ino, i) = t2.lookup(b"src/main.rs").unwrap();
    assert_eq!(t2.read(ino, &i, 1 << 20).unwrap(), b"fn main() { 1 }\n");
    let (ino, i) = t1.lookup(b"src/main.rs").unwrap();
    assert_eq!(t1.read(ino, &i, 1 << 20).unwrap(), b"fn main() {}\n");
    assert_eq!(t1.read(ino, &i, 3).unwrap(), b"fn ");
    let (ino, i) = t2.lookup(b"big.bin").unwrap();
    assert_eq!(t2.read(ino, &i, u64::MAX).unwrap(), big2);
    let (ino, i) = t1.lookup(b"link").unwrap();
    assert_eq!(i.kind, Kind::Symlink);
    assert_eq!(t1.read(ino, &i, 100).unwrap(), b"src/main.rs");
    let (root, _) = t2.lookup(b"").unwrap();
    let names: Vec<_> = t2
        .list(root)
        .unwrap()
        .into_iter()
        .map(|(n, ..)| String::from_utf8(n).unwrap())
        .collect();
    assert_eq!(
        names,
        [
            "README", "big.bin", "guide", "keep.txt", "link", "new.txt", "src"
        ]
    );
    assert!(matches!(
        t2.lookup(b"node_modules"),
        Err(Error::Fs(Errno::NoEnt))
    ));
    assert!(matches!(
        t2.lookup(b"README/x"),
        Err(Error::Fs(Errno::NotDir))
    ));

    // What a runner caches about the lineage is sealed with its key.
    let sealed = r.seal_private(b"diff", b"secret result");
    assert!(!sealed.windows(6).any(|w| w == b"secret"));
    assert_eq!(r.open_private(b"diff", &sealed).unwrap(), b"secret result");
    assert!(r.open_private(b"other", &sealed).is_err());
}

#[test]
fn a_large_file_with_holes_reads_back() {
    let env = Env::new();
    let v = env.rw("a", Uuid::new_v4(), 1, None);
    let f = v
        .create(ROOT_INO, b"sparse", Kind::File, 0o644)
        .unwrap()
        .ino;
    v.write(f, BLOCK_SIZE * 9 + 3, b"tail").unwrap();
    v.write(f, 10, b"head").unwrap();
    let s = v.checkpoint().unwrap().snapshot_id;
    let t = v.snapshot_tree(&s).unwrap();
    let (ino, i) = t.lookup(b"sparse").unwrap();
    let mut want = vec![0u8; (BLOCK_SIZE * 9 + 7) as usize];
    want[10..14].copy_from_slice(b"head");
    want[(BLOCK_SIZE * 9 + 3) as usize..].copy_from_slice(b"tail");
    assert_eq!(t.read(ino, &i, u64::MAX).unwrap(), want);
    assert_eq!(t.read(ino, &i, 12).unwrap(), &want[..12]);
}
