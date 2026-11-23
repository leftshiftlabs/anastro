//! A branch's local state carried from one runner to another, as a live
//! move does: copied while it's written to, the rest once it's read-only.

mod common;

use anastro_dwfs_engine::model::{BLOCK_SIZE, Kind, ROOT_INO};
use anastro_dwfs_engine::transfer::{Export, Import, install};
use anastro_dwfs_engine::{SetAttr, Volume};
use common::{Env, dump, read_all, resolve};
use uuid::Uuid;

/// Everything left, and how many bytes it took.
fn pump(e: &mut Export, i: &mut Import, max: usize) -> (bool, usize) {
    let (mut done, mut bytes) = (false, 0);
    loop {
        let chunk = e.next_chunk(max).unwrap();
        if chunk.is_empty() {
            return (done, bytes);
        }
        bytes += chunk.len();
        done = i.apply(&chunk).unwrap();
    }
}

fn file(v: &Volume, parent: u64, name: &[u8], data: &[u8]) -> u64 {
    let ino = v.create(parent, name, Kind::File, 0o644).unwrap().ino;
    v.write(ino, 0, data).unwrap();
    ino
}

#[test]
fn local_state_follows_a_live_move() {
    let env = Env::new();
    let branch = Uuid::new_v4();
    let v = env.rw("a", branch, 1, None);
    file(&v, ROOT_INO, b"README", b"shared, sealed");
    let nm = v
        .create(ROOT_INO, b"node_modules", Kind::Dir, 0o755)
        .unwrap()
        .ino;
    let first = file(&v, nm, b"first.js", b"copied in the first chunk");
    for n in 0..50 {
        let body = format!("module {n};").repeat(2000);
        file(&v, nm, format!("dep{n}.js").as_bytes(), body.as_bytes());
    }
    let sparse = file(&v, nm, b"sparse.bin", b"head");
    v.write(sparse, 40 * BLOCK_SIZE, b"tail").unwrap();
    let rewritten = file(&v, nm, b"rewritten", &vec![1; 3 * BLOCK_SIZE as usize]);
    let cut = file(&v, nm, b"cut", &vec![2; 3 * BLOCK_SIZE as usize]);
    let s1 = v.checkpoint().unwrap().snapshot_id;
    env.upload(&v, &s1);
    file(&v, ROOT_INO, b"unsealed", b"shared, not sealed yet");

    // While it runs, in small chunks, with writes in between.
    let mut e = v.export_local().unwrap();
    let mut i = Import::new(&env.state("b"), branch);
    let (mut rounds, mut precopied) = (0, 0);
    loop {
        let chunk = e.next_chunk(4096).unwrap();
        if chunk.is_empty() {
            break;
        }
        precopied += chunk.len();
        assert!(!i.apply(&chunk).unwrap());
        rounds += 1;
        if rounds == 3 {
            v.write(first, 0, b"COPIED").unwrap();
            v.write(rewritten, BLOCK_SIZE + 10, b"changed mid-copy")
                .unwrap();
            v.setattr(
                cut,
                SetAttr {
                    size: Some(100),
                    ..Default::default()
                },
            )
            .unwrap();
            v.write(cut, 2 * BLOCK_SIZE, b"past a hole").unwrap();
            file(&v, nm, b"late.js", b"created mid-copy");
            v.unlink(nm, b"dep7.js").unwrap();
        }
    }
    assert!(rounds > 3, "copied in pieces");

    // The pause: the last writes, a seal, then only what changed.
    v.write(sparse, 0, b"HEAD").unwrap();
    let s2 = v.checkpoint().unwrap().snapshot_id;
    env.upload(&v, &s2);
    v.set_read_only();
    let before = dump(&v);
    e.finish(&v).unwrap();
    let (done, last) = pump(&mut e, &mut i, 1 << 20);
    assert!(done, "complete");
    assert!(
        last < precopied / 2,
        "the pause sends what changed: {last} of {precopied} bytes"
    );
    assert!(e.is_done());
    drop(v);

    assert!(install(&env.state("b"), branch).unwrap());
    let w = env.rw("b", branch, 2, Some(s2));
    assert_eq!(dump(&w), before, "the same tree, local layer and all");
    let ino = resolve(&w, b"node_modules/rewritten").unwrap();
    assert_eq!(ino, rewritten, "the same inode numbers, for open handles");
    let got = read_all(&w, ino);
    assert_eq!(&got[BLOCK_SIZE as usize + 10..][..16], b"changed mid-copy");
    let got = read_all(&w, resolve(&w, b"node_modules/cut").unwrap());
    assert_eq!(&got[..100], &[2; 100][..]);
    assert!(got[100..2 * BLOCK_SIZE as usize].iter().all(|b| *b == 0));
    assert_eq!(read_all(&w, sparse)[..4], *b"HEAD");
    assert_eq!(read_all(&w, first), b"COPIED in the first chunk");
    // It goes on from there.
    w.write(ino, 0, b"on the new host").unwrap();
    let readme = resolve(&w, b"README").unwrap();
    w.write(readme, 0, b"edited on the new host").unwrap();
    assert!(!w.checkpoint().unwrap().unchanged);
}

#[test]
fn an_incomplete_copy_is_never_installed() {
    let env = Env::new();
    let branch = Uuid::new_v4();
    let v = env.rw("a", branch, 1, None);
    let nm = v
        .create(ROOT_INO, b"node_modules", Kind::Dir, 0o755)
        .unwrap()
        .ino;
    file(&v, nm, b"dep.js", b"x");
    let mut e = v.export_local().unwrap();
    let mut i = Import::new(&env.state("b"), branch);
    assert!(!pump(&mut e, &mut i, 1 << 20).0);
    assert!(e.finish(&v).is_err(), "only once it's read-only");
    assert!(!install(&env.state("b"), branch).unwrap());
    assert!(
        !env.state("b")
            .join("staged")
            .join(branch.to_string())
            .exists()
    );
}
