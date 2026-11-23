//! The runner with its FUSE frontend, through a real kernel: what's
//! written at the mount path is in the snapshot a checkpoint commits, and
//! another host mounts it from the store. Needs `/dev/fuse` and the right to
//! mount; skipped without them.

#![cfg(target_os = "linux")]

mod common;

use std::fs;
use std::path::Path;
use std::sync::Arc;

use anastro_agent_proto::dwfsd::MountRequest;
use anastro_dwfsd::fuse::Fuse;
use anastro_dwfsd::runner::Runner;
use common::{Fake, settings, until};
use uuid::Uuid;

#[tokio::test(flavor = "multi_thread")]
async fn a_machine_workspace_through_fuse_moves_hosts() {
    if !Path::new("/dev/fuse").exists() {
        eprintln!("skipping: no /dev/fuse");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let fake = Fake::new(&dir.path().join("bucket"));
    let fuse = Arc::new(Fuse { threads: 4 });
    let machine = Uuid::new_v4();
    let req = |at: &str| MountRequest {
        workspace: fake.spec(),
        path: dir.path().join(at).display().to_string(),
        staged: false,
    };

    let a = Runner::new(fake.clone(), fuse.clone(), settings(&dir.path().join("a")));
    if let Err(e) = a.mount(machine, req("ws-a")).await {
        eprintln!("skipping: can't mount FUSE here: {e}");
        return;
    }
    let root = dir.path().join("ws-a");
    fs::create_dir_all(root.join("repo/.git")).unwrap();
    fs::write(root.join("repo/README.md"), b"# hello\n").unwrap();
    fs::write(root.join("repo/.git/HEAD"), b"ref: refs/heads/main\n").unwrap();
    let c1 = a.checkpoint(machine, None).await.unwrap();
    assert_eq!(fake.head().as_deref(), Some(c1.snapshot.as_str()));

    // Written by a long-lived process that never closes its file: the
    // barrier still gets it into the next snapshot.
    let mut log = fs::File::create(root.join("server.log")).unwrap();
    std::io::Write::write_all(&mut log, b"listening on :3000\n").unwrap();
    let c2 = a.checkpoint(machine, None).await.unwrap();
    assert_eq!(c2.parent.as_deref(), Some(c1.snapshot.as_str()));
    drop(log);

    a.unmount(machine, true).await.unwrap();
    assert!(
        fs::read_dir(&root).unwrap().next().is_none(),
        "the path is an empty directory again"
    );
    until("the lease to be released", || fake.released()).await;

    let b = Runner::new(fake.clone(), fuse, settings(&dir.path().join("b")));
    let m = b.mount(machine, req("ws-b")).await.unwrap();
    assert_eq!(m.head.as_deref(), Some(c2.snapshot.as_str()));
    let root = dir.path().join("ws-b");
    assert_eq!(fs::read(root.join("repo/README.md")).unwrap(), b"# hello\n");
    assert_eq!(
        fs::read(root.join("server.log")).unwrap(),
        b"listening on :3000\n"
    );
    b.unmount(machine, false).await.unwrap();
}

/// A `virtiofsd` sandboxed in a mount namespace of its own holds a copy of
/// the mount: the unmount here succeeds, but the kernel keeps the
/// filesystem (and its request threads) until that copy goes. An unmount,
/// or `dwfsd` stopping, mustn't wait for it.
#[tokio::test(flavor = "multi_thread")]
async fn an_unmount_doesnt_wait_on_a_copy_in_another_mount_namespace() {
    if !Path::new("/dev/fuse").exists() {
        eprintln!("skipping: no /dev/fuse");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let fake = Fake::new(&dir.path().join("bucket"));
    let runner = Runner::new(
        fake.clone(),
        Arc::new(Fuse { threads: 2 }),
        settings(&dir.path().join("state")),
    );
    let machine = Uuid::new_v4();
    let path = dir.path().join("ws");
    let req = MountRequest {
        workspace: fake.spec(),
        path: path.display().to_string(),
        staged: false,
    };
    if let Err(e) = runner.mount(machine, req).await {
        eprintln!("skipping: can't mount FUSE here: {e}");
        return;
    }
    fs::write(path.join("a"), b"a").unwrap();
    let Ok(mut holder) = std::process::Command::new("unshare")
        .args(["--mount", "--propagation", "private", "sleep", "120"])
        .spawn()
    else {
        eprintln!("skipping: no unshare");
        runner.unmount(machine, false).await.unwrap();
        return;
    };
    // Its copy of the mounts exists once it runs sleep.
    let pid = holder.id();
    until("the namespace", || {
        fs::read_link(format!("/proc/{pid}/exe"))
            .is_ok_and(|e| e.file_name().is_some_and(|n| n == "sleep"))
    })
    .await;

    let started = std::time::Instant::now();
    let c = tokio::time::timeout(
        std::time::Duration::from_secs(30),
        runner.unmount(machine, true),
    )
    .await
    .expect("the unmount returned")
    .unwrap();
    assert!(started.elapsed() < std::time::Duration::from_secs(20));
    assert_eq!(fake.head(), c.map(|c| c.snapshot));
    assert!(
        fs::read_dir(&path).unwrap().next().is_none(),
        "unmounted here"
    );
    holder.kill().unwrap();
    holder.wait().unwrap();
}
