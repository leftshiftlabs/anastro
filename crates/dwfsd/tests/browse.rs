//! `Fs.Diff` and reads on a runner (§13.11): with the machine's mounted
//! volume, which reads what isn't Portable yet; and on another host under
//! read-only leases it releases after, caching what it computed, sealed.

mod common;

use std::sync::Arc;

use anastro_agent_proto::dwfsd::{DiffRequest, MountRequest, ReadRequest};
use anastro_api_types::machines::{FsChangeKind, FsKind};
use anastro_dwfs_engine::Volume;
use anastro_dwfs_engine::model::{Kind, ROOT_INO};
use anastro_dwfsd::runner::Runner;
use axum::http::StatusCode;
use common::{Direct, Fake, settings, until};
use data_encoding::BASE64;
use uuid::Uuid;

async fn write(vol: Arc<Volume>, name: &'static str, data: &'static [u8]) {
    tokio::task::spawn_blocking(move || {
        let ino = match vol.lookup(ROOT_INO, name.as_bytes()) {
            Ok(a) => a.ino,
            Err(_) => {
                vol.create(ROOT_INO, name.as_bytes(), Kind::File, 0o644)?
                    .ino
            }
        };
        vol.setattr(
            ino,
            anastro_dwfs_engine::SetAttr {
                size: Some(0),
                ..Default::default()
            },
        )?;
        vol.write(ino, 0, data).map(drop)
    })
    .await
    .unwrap()
    .unwrap();
}

/// The fake's read-only leases have epoch 0.
fn ro_released(fake: &Fake) -> bool {
    let st = fake.state.lock().unwrap();
    st.leases.values().filter(|l| l.0 == 0).all(|l| l.1)
}

#[tokio::test(flavor = "multi_thread")]
async fn diffs_and_reads_on_the_machines_host_and_on_another() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Fake::new(&dir.path().join("bucket"));
    let host = Runner::new(
        fake.clone(),
        Arc::new(Direct),
        settings(&dir.path().join("a")),
    );
    let machine = Uuid::new_v4();
    let req = MountRequest {
        workspace: fake.spec(),
        path: dir.path().join("mnt").display().to_string(),
        staged: false,
    };
    host.mount(machine, req).await.unwrap();
    let vol = host.volume(machine).unwrap();
    write(vol.clone(), "a.txt", b"one\ntwo\n").await;
    write(vol.clone(), "bin", b"\0\x01").await;
    let one = host.checkpoint(machine, None).await.unwrap().snapshot;
    write(vol.clone(), "a.txt", b"one\n2\n").await;
    write(vol.clone(), "b.txt", b"new\n").await;
    until("portable", || fake.portable(&one)).await;
    fake.state.lock().unwrap().hold_portable = true;
    let two = host.checkpoint(machine, None).await.unwrap().snapshot;

    let diff = |machine, patch| DiffRequest {
        from: one.clone(),
        to: two.clone(),
        machine,
        patch,
        ignore_whitespace: false,
        path: None,
    };
    // The machine's own host, before `two` is Portable.
    let d = host.diff(diff(Some(machine), true)).await.unwrap();
    let changes: Vec<_> = d
        .changes
        .iter()
        .map(|c| (c.path.as_str(), c.change, c.kind))
        .collect();
    assert_eq!(
        changes,
        [
            ("a.txt", FsChangeKind::Modified, FsKind::File),
            ("b.txt", FsChangeKind::Added, FsKind::File),
        ]
    );
    assert_eq!(d.changes[0].size_before, Some(8));
    assert_eq!(
        d.diff,
        "--- a/a.txt\n+++ b/a.txt\n@@ -1,2 +1,2 @@\n one\n-two\n+2\n--- /dev/null\n+++ b/b.txt\n@@ -0,0 +1 @@\n+new\n"
    );
    assert!(!d.truncated);
    assert_eq!(fake.state.lock().unwrap().ro_leases, 0, "no lease needed");
    let f = host
        .read(ReadRequest {
            fs_id: one.clone(),
            path: "/a.txt".into(),
            machine: Some(machine),
            limit: 4,
            search: None,
            grep: None,
        })
        .await
        .unwrap();
    assert_eq!(f.content.as_deref(), Some(BASE64.encode(b"one\n").as_str()));
    assert!(f.truncated);

    // Another host has no mount: read-only leases, which need Portable
    // snapshots.
    let other = Runner::new(
        fake.clone(),
        Arc::new(Direct),
        settings(&dir.path().join("b")),
    );
    let e = other.diff(diff(None, true)).await.unwrap_err();
    assert_eq!(e.status, StatusCode::CONFLICT, "{e}");
    fake.state.lock().unwrap().hold_portable = false;
    until("portable", || fake.portable(&two)).await;
    let d2 = other.diff(diff(None, true)).await.unwrap();
    assert_eq!(d2, d);
    assert!(ro_released(&fake), "the read-only leases are released");
    let n = fake.state.lock().unwrap().ro_leases;
    assert_eq!(n, 2 + 1, "one refused, then one per snapshot");

    // Cached, sealed: nothing of the files is in plaintext on disk.
    let cache = dir.path().join("b/diffs").join(fake.lineage.to_string());
    let files: Vec<_> = std::fs::read_dir(&cache).unwrap().collect();
    assert_eq!(files.len(), 1);
    let sealed = std::fs::read(files[0].as_ref().unwrap().path()).unwrap();
    assert!(!sealed.windows(5).any(|w| w == b"b.txt"));
    assert_eq!(other.diff(diff(None, true)).await.unwrap(), d);
    let plain = other.diff(diff(None, false)).await.unwrap();
    assert_eq!((plain.diff.as_str(), plain.changes.len()), ("", 2));

    let root = other
        .read(ReadRequest {
            fs_id: two.clone(),
            path: String::new(),
            machine: None,
            limit: 1 << 20,
            search: None,
            grep: None,
        })
        .await
        .unwrap();
    assert_eq!(root.kind, FsKind::Dir);
    let names: Vec<_> = root
        .entries
        .unwrap()
        .into_iter()
        .map(|e| (e.name, e.size))
        .collect();
    assert_eq!(
        names,
        [("a.txt".into(), 6), ("b.txt".into(), 4), ("bin".into(), 2)]
    );
    let e = other
        .read(ReadRequest {
            fs_id: two.clone(),
            path: "nope".into(),
            machine: None,
            limit: 10,
            search: None,
            grep: None,
        })
        .await
        .unwrap_err();
    assert_eq!(e.status, StatusCode::NOT_FOUND);
    let e = other
        .diff(DiffRequest {
            from: "x".into(),
            to: two.clone(),
            machine: None,
            patch: false,
            ignore_whitespace: false,
            path: None,
        })
        .await
        .unwrap_err();
    assert_eq!(e.status, StatusCode::BAD_REQUEST);
    assert!(ro_released(&fake));

    // Ignoring whitespace, a file whose lines differ only in it has no hunks.
    write(vol.clone(), "a.txt", b"one\n  2\t\n").await;
    write(vol.clone(), "b.txt", b"new\nline\n").await;
    let three = host.checkpoint(machine, None).await.unwrap().snapshot;
    let ws = |ignore_whitespace| DiffRequest {
        from: two.clone(),
        to: three.clone(),
        machine: Some(machine),
        patch: true,
        ignore_whitespace,
        path: None,
    };
    let exact = host.diff(ws(false)).await.unwrap();
    assert!(
        exact
            .diff
            .starts_with("--- a/a.txt\n+++ b/a.txt\n@@ -1,2 +1,2 @@\n one\n-2\n+  2\t\n")
    );
    let ignored = host.diff(ws(true)).await.unwrap();
    assert_eq!(
        ignored.diff,
        "--- a/a.txt\n+++ b/a.txt\n--- a/b.txt\n+++ b/b.txt\n@@ -1 +1,2 @@\n new\n+line\n"
    );
    assert_eq!(ignored.changes, exact.changes);
    assert_eq!(host.diff(ws(false)).await.unwrap(), exact, "cached apart");

    // One file's change, and its part of the diff.
    let one_file = host
        .diff(DiffRequest {
            path: Some("b.txt".into()),
            ..ws(false)
        })
        .await
        .unwrap();
    assert_eq!(one_file.changes, exact.changes[1..]);
    assert_eq!(
        one_file.diff,
        "--- a/b.txt\n+++ b/b.txt\n@@ -1 +1,2 @@\n new\n+line\n"
    );
    let none = host
        .diff(DiffRequest {
            path: Some("nope".into()),
            ..ws(false)
        })
        .await
        .unwrap();
    assert_eq!((none.changes.len(), none.diff.as_str()), (0, ""));

    // A search: names containing it at any depth, shallowest first.
    let v = vol.clone();
    tokio::task::spawn_blocking(move || {
        let src = v.create(ROOT_INO, b"src", Kind::Dir, 0o755)?.ino;
        let lib = v.create(src, b"Lib", Kind::Dir, 0o755)?.ino;
        v.create(lib, b"a.txt", Kind::File, 0o644)?;
        v.create(src, b"main.rs", Kind::File, 0o644).map(drop)
    })
    .await
    .unwrap()
    .unwrap();
    let four = host.checkpoint(machine, None).await.unwrap().snapshot;
    let search = |path: &str, q: &str| ReadRequest {
        fs_id: four.clone(),
        path: path.into(),
        machine: Some(machine),
        limit: 10,
        search: Some(q.into()),
        grep: None,
    };
    let found = |e: anastro_api_types::machines::FsEntry| {
        e.entries
            .unwrap()
            .into_iter()
            .map(|e| (e.name, e.kind))
            .collect::<Vec<_>>()
    };
    let hits = host.read(search("", "A.TXT")).await.unwrap();
    assert!(!hits.truncated);
    assert_eq!(
        found(hits),
        [
            ("a.txt".into(), FsKind::File),
            ("src/Lib/a.txt".into(), FsKind::File)
        ]
    );
    assert_eq!(
        found(host.read(search("src", "lib")).await.unwrap()),
        [("Lib".into(), FsKind::Dir)]
    );
    assert_eq!(
        found(host.read(search("", "src/m")).await.unwrap()),
        [("src/main.rs".into(), FsKind::File)]
    );

    // A content search: the lines of text files, with where each match is.
    let grep = |pattern: &str, case_sensitive, whole_word, regex| ReadRequest {
        fs_id: four.clone(),
        path: String::new(),
        machine: Some(machine),
        limit: 0,
        search: None,
        grep: Some(anastro_agent_proto::dwfsd::Grep {
            pattern: pattern.into(),
            case_sensitive,
            whole_word,
            regex,
        }),
    };
    let lines = |g: anastro_api_types::machines::FsGrep| {
        assert!(!g.truncated);
        g.matches
            .into_iter()
            .map(|m| {
                let r: Vec<_> = m.ranges.iter().map(|r| (r.start, r.end)).collect();
                (m.path, m.line, m.text, r)
            })
            .collect::<Vec<_>>()
    };
    assert_eq!(
        lines(host.grep(grep("NE", false, false, false)).await.unwrap()),
        [
            ("a.txt".into(), 1, "one".into(), vec![(1, 3)]),
            ("b.txt".into(), 1, "new".into(), vec![(0, 2)]),
            ("b.txt".into(), 2, "line".into(), vec![(2, 4)]),
        ]
    );
    assert!(
        lines(host.grep(grep("NE", true, false, false)).await.unwrap()).is_empty(),
        "match case"
    );
    assert_eq!(
        lines(host.grep(grep("line", false, true, false)).await.unwrap()),
        [("b.txt".into(), 2, "line".into(), vec![(0, 4)])]
    );
    assert_eq!(
        lines(host.grep(grep(r"^\s+2", false, false, true)).await.unwrap()),
        [("a.txt".into(), 2, "  2\t".into(), vec![(0, 3)])]
    );
    let e = host.grep(grep("(", false, false, true)).await.unwrap_err();
    assert_eq!(e.status, StatusCode::BAD_REQUEST);
}
