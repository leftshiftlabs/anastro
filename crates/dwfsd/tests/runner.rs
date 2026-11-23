//! The runner against a control plane in memory, writing through the
//! volume (no kernel): checkpoints, links, uploads in order, unmounting,
//! another host mounting the head, restarts, and fencing.

mod common;

use std::sync::Arc;

use anastro_agent_proto::CheckpointLink;
use anastro_agent_proto::dwfsd::MountRequest;
use anastro_dwfs_engine::Volume;
use anastro_dwfs_engine::model::{Kind, ROOT_INO};
use anastro_dwfsd::runner::Runner;
use axum::http::StatusCode;
use common::{Direct, Fake, settings, until};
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
        vol.write(ino, 0, data).map(drop)
    })
    .await
    .unwrap()
    .unwrap();
}

async fn read(vol: Arc<Volume>, name: &'static str) -> Vec<u8> {
    tokio::task::spawn_blocking(move || {
        let a = vol.lookup(ROOT_INO, name.as_bytes())?;
        vol.read(a.ino, 0, a.size as u32)
    })
    .await
    .unwrap()
    .unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn checkpoint_syncs_a_writer_after_the_runner_frontend_boundary() {
    use anastro_dwfsd::runner::{Attached, Frontend};
    use std::io::{self, Write};
    use std::path::Path;
    use std::sync::mpsc::{Receiver, SyncSender, sync_channel};
    use std::sync::{Mutex, OnceLock};
    use tracing_subscriber::fmt::MakeWriter;

    #[derive(Clone, Default)]
    struct TraceOutput(Arc<Mutex<Vec<u8>>>);
    struct TraceWriter(TraceOutput);
    impl Write for TraceWriter {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.0.0.lock().unwrap().extend_from_slice(bytes);
            Ok(bytes.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    impl<'a> MakeWriter<'a> for TraceOutput {
        type Writer = TraceWriter;

        fn make_writer(&'a self) -> Self::Writer {
            TraceWriter(self.clone())
        }
    }

    struct BoundaryFrontend {
        after_sync: SyncSender<()>,
        writer_done: Arc<Mutex<Receiver<()>>>,
    }
    struct BoundaryClient {
        after_sync: SyncSender<()>,
        writer_done: Arc<Mutex<Receiver<()>>>,
    }
    impl Frontend for BoundaryFrontend {
        fn prepare(&self, path: &Path) -> anyhow::Result<()> {
            std::fs::create_dir_all(path)?;
            Ok(())
        }

        fn attach(&self, _: Arc<Volume>, _: &Path, _: &str) -> anyhow::Result<Arc<dyn Attached>> {
            Ok(Arc::new(BoundaryClient {
                after_sync: self.after_sync.clone(),
                writer_done: self.writer_done.clone(),
            }))
        }
    }
    impl Attached for BoundaryClient {
        fn sync(&self) -> anyhow::Result<()> {
            // This marks the instant after the runner's syncfs call. Admit a
            // direct volume writer before checkpoint can take the state lock.
            self.after_sync.send(())?;
            self.writer_done.lock().unwrap().recv()?;
            Ok(())
        }

        fn detach(&self) -> anyhow::Result<()> {
            Ok(())
        }
    }

    static TRACE: OnceLock<TraceOutput> = OnceLock::new();
    let trace = TRACE.get_or_init(|| {
        let output = TraceOutput::default();
        tracing::subscriber::set_global_default(
            tracing_subscriber::fmt()
                .with_ansi(false)
                .with_env_filter("anastro_dwfs_engine::seal=trace,anastro_dwfs_engine::store=trace")
                .with_writer(output.clone())
                .finish(),
        )
        .expect("the runner test process installs one tracing subscriber");
        output
    });
    trace.0.lock().unwrap().clear();

    let (after_sync_tx, after_sync_rx) = sync_channel(0);
    let (writer_done_tx, writer_done_rx) = sync_channel(0);
    let dir = tempfile::tempdir().unwrap();
    let fake = Fake::new(&dir.path().join("bucket"));
    let runner = Runner::new(
        fake.clone(),
        Arc::new(BoundaryFrontend {
            after_sync: after_sync_tx,
            writer_done: Arc::new(Mutex::new(writer_done_rx)),
        }),
        settings(&dir.path().join("writer")),
    );
    let machine = Uuid::new_v4();
    runner.mount(machine, req(&fake, dir.path())).await.unwrap();
    let volume = runner.volume(machine).unwrap();

    let checkpoint = tokio::spawn({
        let runner = runner.clone();
        async move { runner.checkpoint(machine, None).await }
    });
    tokio::task::spawn_blocking(move || after_sync_rx.recv().unwrap())
        .await
        .unwrap();
    write(
        volume,
        "after-syncfs",
        b"must be durable before its journal",
    )
    .await;
    writer_done_tx.send(()).unwrap();
    checkpoint.await.unwrap().unwrap();

    let branch = fake.branch.to_string();
    let log = String::from_utf8(trace.0.lock().unwrap().clone()).unwrap();
    let operations: Vec<&str> = log
        .lines()
        .filter(|line| line.contains(&branch) && line.contains("durability boundary"))
        .filter_map(|line| {
            ["FileSync", "DirectorySync", "Rename"]
                .into_iter()
                .find(|operation| line.contains(&format!("operation={operation}")))
        })
        .collect();
    assert!(
        operations.starts_with(&["FileSync", "DirectorySync", "FileSync"]),
        "data, its directory entry, and then the journal: {operations:?}\n{log}"
    );
}

fn req(fake: &Fake, dir: &std::path::Path) -> MountRequest {
    MountRequest {
        workspace: fake.spec(),
        path: dir.join("mnt").display().to_string(),
        staged: false,
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn checkpoints_upload_in_order_and_mount_elsewhere() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Fake::new(&dir.path().join("bucket"));
    let host_a = Runner::new(
        fake.clone(),
        Arc::new(Direct),
        settings(&dir.path().join("a")),
    );
    let machine = Uuid::new_v4();

    let m = host_a.mount(machine, req(&fake, dir.path())).await.unwrap();
    assert_eq!(
        (m.branch, m.epoch, m.head.as_deref()),
        (fake.branch, 1, None)
    );
    // Idempotent: the same mount, not a second lease.
    let again = host_a.mount(machine, req(&fake, dir.path())).await.unwrap();
    assert_eq!(again.session, m.session);
    // Another machine can't mount the same branch here.
    let e = host_a
        .mount(Uuid::new_v4(), req(&fake, &dir.path().join("x")))
        .await
        .unwrap_err();
    assert_eq!(e.status, StatusCode::CONFLICT);

    let vol = host_a.volume(machine).unwrap();
    write(vol.clone(), "a.txt", b"one").await;
    let link = CheckpointLink {
        thread: Uuid::new_v4(),
        entry: "c/1".into(),
        machine,
    };
    let c1 = host_a
        .checkpoint(machine, Some(link.clone()))
        .await
        .unwrap();
    assert_eq!(c1.parent, None);
    assert_eq!(fake.head().as_deref(), Some(c1.snapshot.as_str()));
    assert_eq!(
        fake.state.lock().unwrap().links,
        [(c1.snapshot.clone(), api_link(&link))]
    );
    until("the first snapshot to be portable", || {
        fake.portable(&c1.snapshot)
    })
    .await;

    // Nothing changed: the same snapshot, and the link still names it.
    let link2 = CheckpointLink {
        entry: "c/2".into(),
        ..link.clone()
    };
    let c2 = host_a
        .checkpoint(machine, Some(link2.clone()))
        .await
        .unwrap();
    assert_eq!(
        (c2.parent.as_deref(), c2.snapshot.as_str()),
        (Some(c1.snapshot.as_str()), c1.snapshot.as_str())
    );
    assert_eq!(fake.state.lock().unwrap().links.len(), 2);

    // Unmounting checkpoints, then lets the lease go once it's uploaded.
    write(vol.clone(), "b.txt", b"two").await;
    let big: &'static [u8] = Vec::leak(vec![7; 256 << 10]);
    write(vol.clone(), "big", big).await;
    let last = host_a.unmount(machine, true).await.unwrap().unwrap();
    assert_eq!(last.parent.as_deref(), Some(c1.snapshot.as_str()));
    assert!(host_a.list().is_empty());
    until("the lease to be released", || fake.released()).await;
    assert!(fake.portable(&last.snapshot));
    drop(vol);

    // Another host mounts the head from the store alone.
    let host_b = Runner::new(
        fake.clone(),
        Arc::new(Direct),
        settings(&dir.path().join("b")),
    );
    let m = host_b.mount(machine, req(&fake, dir.path())).await.unwrap();
    assert_eq!(
        (m.epoch, m.head.as_deref()),
        (2, Some(last.snapshot.as_str()))
    );
    // The head's prefetch hints are fetched before anything reads them.
    let cache = dir.path().join(format!("b/orgs/{}/cache", fake.org));
    until("the prefetch hints to be fetched", || files(&cache) > 0).await;
    let vol = host_b.volume(machine).unwrap();
    assert_eq!(read(vol.clone(), "a.txt").await, b"one");
    assert_eq!(read(vol.clone(), "b.txt").await, b"two");
    assert_eq!(read(vol, "big").await, big);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_live_move_hands_the_workspace_over_in_its_pause() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Fake::new(&dir.path().join("bucket"));
    let host_a = Runner::new(
        fake.clone(),
        Arc::new(Direct),
        settings(&dir.path().join("a")),
    );
    let machine = Uuid::new_v4();
    host_a.mount(machine, req(&fake, dir.path())).await.unwrap();
    let vol = host_a.volume(machine).unwrap();
    write(vol.clone(), "a.txt", b"before").await;

    // While it runs: everything so far Portable, the lease kept.
    let first = host_a.handover(machine, false).await.unwrap();
    let head = first.head.clone().unwrap();
    assert!(fake.portable(&head));
    assert!(!fake.released());
    write(vol.clone(), "b.txt", b"in the last round").await;

    // In the pause: the rest sealed, committed and uploaded, then the lease
    // goes, and the mount turns read-only.
    let last = host_a.handover(machine, true).await.unwrap();
    let head = last.head.clone().unwrap();
    assert_ne!(Some(&head), first.head.as_ref());
    assert!(fake.portable(&head), "Portable before the lease goes");
    assert!(fake.released());
    let m = host_a.get(machine).unwrap();
    assert!(m.handed_over && m.paused);
    assert!(vol.is_read_only());
    assert_eq!(
        host_a.checkpoint(machine, None).await.unwrap_err().status,
        StatusCode::CONFLICT
    );
    // Again: nothing more to do.
    assert_eq!(
        host_a.handover(machine, true).await.unwrap().head,
        Some(head.clone())
    );

    // The target mounts what the pause sealed, under a new epoch.
    let host_b = Runner::new(
        fake.clone(),
        Arc::new(Direct),
        settings(&dir.path().join("b")),
    );
    let mb = host_b
        .mount(machine, req(&fake, &dir.path().join("b")))
        .await
        .unwrap();
    assert_eq!((mb.epoch, mb.head.as_deref()), (2, Some(head.as_str())));
    let vb = host_b.volume(machine).unwrap();
    assert_eq!(read(vb.clone(), "b.txt").await, b"in the last round");

    // The old host's mount goes without a checkpoint or a second release.
    assert!(host_a.unmount(machine, true).await.unwrap().is_none());
    assert!(host_a.list().is_empty());
    assert_eq!(fake.head().as_deref(), Some(head.as_str()));
}

fn files(dir: &std::path::Path) -> usize {
    std::fs::read_dir(dir).map_or(0, |d| {
        d.flatten()
            .map(|e| match e.file_type() {
                Ok(t) if t.is_dir() => files(&e.path()),
                _ => 1,
            })
            .sum()
    })
}

fn api_link(l: &CheckpointLink) -> anastro_api_types::dwfs::CheckpointLink {
    anastro_api_types::dwfs::CheckpointLink {
        thread: l.thread,
        entry: l.entry.clone(),
        machine: l.machine,
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_restart_commits_what_it_sealed() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Fake::new(&dir.path().join("bucket"));
    let state = dir.path().join("a");
    let machine = Uuid::new_v4();
    let sealed = {
        let r = Runner::new(fake.clone(), Arc::new(Direct), settings(&state));
        r.mount(machine, req(&fake, dir.path())).await.unwrap();
        write(r.volume(machine).unwrap(), "a.txt", b"before the crash").await;
        fake.state.lock().unwrap().away = true;
        let e = r.checkpoint(machine, None).await.unwrap_err();
        assert_eq!(e.status, StatusCode::BAD_GATEWAY, "{e}");
        assert_eq!(fake.head(), None);
        r.shutdown().await;
        fake.state.lock().unwrap().away = false;
        anastro_dwfs_engine::Volume::local_head(&state, fake.branch)
            .unwrap()
            .unwrap()
    };

    // Same host, new process: the seal commits, and gets uploaded.
    let r = Runner::new(fake.clone(), Arc::new(Direct), settings(&state));
    let m = r.mount(machine, req(&fake, dir.path())).await.unwrap();
    assert_eq!(m.head, Some(sealed.to_string()));
    until("the seal to be portable", || {
        fake.portable(&sealed.to_string())
    })
    .await;
    assert_eq!(
        read(r.volume(machine).unwrap(), "a.txt").await,
        b"before the crash"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_fenced_mount_turns_read_only() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Fake::new(&dir.path().join("bucket"));
    let r = Runner::new(
        fake.clone(),
        Arc::new(Direct),
        settings(&dir.path().join("a")),
    );
    let machine = Uuid::new_v4();
    r.mount(machine, req(&fake, dir.path())).await.unwrap();
    let vol = r.volume(machine).unwrap();
    write(vol.clone(), "a.txt", b"x").await;
    r.checkpoint(machine, None).await.unwrap();

    fake.fence();
    until("the renewal to see the fence", || {
        r.get(machine).unwrap().fenced
    })
    .await;
    assert!(vol.is_read_only());
    let e = r.checkpoint(machine, None).await.unwrap_err();
    assert_eq!(e.status, StatusCode::CONFLICT);
    // Unmounting a fenced mount still works; there's nothing to save.
    assert!(r.unmount(machine, true).await.unwrap().is_none());
}

#[tokio::test(flavor = "multi_thread")]
async fn writes_pause_while_the_lease_cant_be_renewed() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Fake::new(&dir.path().join("bucket"));
    let r = Runner::new(
        fake.clone(),
        Arc::new(Direct),
        settings(&dir.path().join("a")),
    );
    let machine = Uuid::new_v4();
    r.mount(machine, req(&fake, dir.path())).await.unwrap();
    let vol = r.volume(machine).unwrap();

    fake.state.lock().unwrap().away = true;
    until("writes to pause", || r.get(machine).unwrap().paused).await;
    assert!(vol.is_read_only());
    fake.state.lock().unwrap().away = false;
    until("writes to resume", || !r.get(machine).unwrap().paused).await;
    assert!(!vol.is_read_only());
    write(vol, "a.txt", b"x").await;
}

/// Emulate a final kernel write during detach, after the earlier flush barrier.
/// It must be in the final seal, and a failed detach must retain the live mount.
#[tokio::test(flavor = "multi_thread")]
async fn unmount_and_shutdown_preserve_failed_detaches_and_final_writes() {
    use anastro_dwfsd::runner::{Attached, Frontend};
    use std::path::Path;
    struct LastWrite;
    struct Client(Arc<Volume>, std::sync::atomic::AtomicBool);
    impl Frontend for LastWrite {
        fn prepare(&self, _: &Path) -> anyhow::Result<()> {
            Ok(())
        }
        fn attach(&self, v: Arc<Volume>, _: &Path, _: &str) -> anyhow::Result<Arc<dyn Attached>> {
            Ok(Arc::new(Client(
                v,
                std::sync::atomic::AtomicBool::new(true),
            )))
        }
    }
    impl Attached for Client {
        fn sync(&self) -> anyhow::Result<()> {
            Ok(())
        }
        fn detach(&self) -> anyhow::Result<()> {
            if self.1.swap(false, std::sync::atomic::Ordering::SeqCst) {
                anyhow::bail!("mount is busy");
            }
            let ino = self.0.create(ROOT_INO, b"last", Kind::File, 0o600)?.ino;
            self.0.write(ino, 0, b"accepted before detach finished")?;
            Ok(())
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let fake = Fake::new(&dir.path().join("bucket"));
    let runner = Runner::new(
        fake.clone(),
        Arc::new(LastWrite),
        settings(&dir.path().join("writer")),
    );
    let id = Uuid::new_v4();
    runner.mount(id, req(&fake, dir.path())).await.unwrap();
    assert!(runner.unmount(id, true).await.is_err());
    assert!(runner.get(id).is_some(), "failed detach keeps the writer");
    write(runner.volume(id).unwrap(), "retry", b"still writable").await;
    runner.unmount(id, true).await.unwrap();
    runner.finish_uploads(fake.branch).await.unwrap();
    let reader = Runner::new(
        fake.clone(),
        Arc::new(Direct),
        settings(&dir.path().join("reader")),
    );
    reader.mount(id, req(&fake, dir.path())).await.unwrap();
    assert_eq!(
        read(reader.volume(id).unwrap(), "last").await,
        b"accepted before detach finished"
    );
    assert_eq!(
        read(reader.volume(id).unwrap(), "retry").await,
        b"still writable"
    );
    reader.shutdown().await;

    let fake = Fake::new(&dir.path().join("shutdown-bucket"));
    let state = dir.path().join("shutdown-writer");
    let runner = Runner::new(fake.clone(), Arc::new(LastWrite), settings(&state));
    runner.mount(id, req(&fake, dir.path())).await.unwrap();
    assert!(
        !runner.shutdown().await,
        "daemon must not exit while detach fails"
    );
    write(runner.volume(id).unwrap(), "retry", b"still writable").await;
    assert!(
        runner.shutdown().await,
        "daemon can exit after detach succeeds"
    );
    assert!(fake.head().is_some(), "shutdown commits the final seal");
    let recovered = Runner::new(fake.clone(), Arc::new(Direct), settings(&state));
    recovered.mount(id, req(&fake, dir.path())).await.unwrap();
    assert_eq!(
        read(recovered.volume(id).unwrap(), "last").await,
        b"accepted before detach finished"
    );
    assert_eq!(
        read(recovered.volume(id).unwrap(), "retry").await,
        b"still writable"
    );
    recovered.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stalled_renewal_stops_writes_at_pause_after() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Fake::new(&dir.path().join("bucket"));
    let runner = Runner::new(
        fake.clone(),
        Arc::new(Direct),
        settings(&dir.path().join("writer")),
    );
    let id = Uuid::new_v4();
    runner.mount(id, req(&fake, dir.path())).await.unwrap();
    fake.state.lock().unwrap().stall_renew = true;
    tokio::time::timeout(std::time::Duration::from_secs(4), async {
        loop {
            if runner.get(id).unwrap().paused {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("stalled request must not defer the write fence");
    let vol = runner.volume(id).unwrap();
    assert!(vol.is_read_only());
    assert!(
        vol.create(ROOT_INO, b"forbidden", Kind::File, 0o600)
            .is_err()
    );
    fake.state.lock().unwrap().stall_renew = false;
    until("renewal to resume writes", || {
        !runner.get(id).unwrap().paused
    })
    .await;
    runner.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_live_move_brings_the_local_layer() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Fake::new(&dir.path().join("bucket"));
    let host_a = Runner::new(
        fake.clone(),
        Arc::new(Direct),
        settings(&dir.path().join("a")),
    );
    let host_b = Runner::new(
        fake.clone(),
        Arc::new(Direct),
        settings(&dir.path().join("b")),
    );
    let machine = Uuid::new_v4();
    host_a.mount(machine, req(&fake, dir.path())).await.unwrap();
    let vol = host_a.volume(machine).unwrap();
    let (nm, dep) = tokio::task::spawn_blocking({
        let vol = vol.clone();
        move || -> anastro_dwfs_engine::Result<_> {
            let nm = vol.create(ROOT_INO, b"node_modules", Kind::Dir, 0o755)?.ino;
            let dep = vol.create(nm, b"dep.js", Kind::File, 0o644)?.ino;
            vol.write(dep, 0, b"module.exports = 1")?;
            Ok((nm, dep))
        }
    })
    .await
    .unwrap()
    .unwrap();
    let branch = fake.branch;

    // The rest of it isn't asked for before the handover.
    assert_eq!(
        host_a
            .export_local(machine, false, true)
            .await
            .unwrap_err()
            .status,
        StatusCode::CONFLICT
    );
    host_a.handover(machine, false).await.unwrap();
    let mut restart = true;
    loop {
        let chunk = host_a.export_local(machine, restart, false).await.unwrap();
        restart = false;
        if chunk.is_empty() {
            break;
        }
        assert!(!host_b.import_local(branch, chunk.into()).await.unwrap());
    }
    tokio::task::spawn_blocking({
        let vol = vol.clone();
        move || -> anastro_dwfs_engine::Result<()> {
            vol.write(dep, 0, b"module.exports = 2")?;
            let late = vol.create(nm, b"late.js", Kind::File, 0o644)?.ino;
            vol.write(late, 0, b"written after the copy").map(drop)
        }
    })
    .await
    .unwrap()
    .unwrap();

    host_a.handover(machine, true).await.unwrap();
    let mut complete = false;
    loop {
        let chunk = host_a.export_local(machine, false, true).await.unwrap();
        if chunk.is_empty() {
            break;
        }
        complete = host_b.import_local(branch, chunk.into()).await.unwrap();
    }
    assert!(complete);

    let mut staged = req(&fake, &dir.path().join("b"));
    staged.staged = true;
    host_b.mount(machine, staged).await.unwrap();
    let vb = host_b.volume(machine).unwrap();
    let (dep_b, late) = tokio::task::spawn_blocking(move || -> anastro_dwfs_engine::Result<_> {
        let nm_b = vb.lookup(ROOT_INO, b"node_modules")?.ino;
        let dep_b = vb.lookup(nm_b, b"dep.js")?.ino;
        let late = vb.lookup(nm_b, b"late.js")?.ino;
        Ok(((dep_b, vb.read(dep_b, 0, 64)?), vb.read(late, 0, 64)?))
    })
    .await
    .unwrap()
    .unwrap();
    assert_eq!(
        dep_b,
        (dep, b"module.exports = 2".to_vec()),
        "the same inode, as written last"
    );
    assert_eq!(late, b"written after the copy");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_mount_not_from_a_move_drops_what_was_staged() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Fake::new(&dir.path().join("bucket"));
    let host_a = Runner::new(
        fake.clone(),
        Arc::new(Direct),
        settings(&dir.path().join("a")),
    );
    let host_b = Runner::new(
        fake.clone(),
        Arc::new(Direct),
        settings(&dir.path().join("b")),
    );
    let machine = Uuid::new_v4();
    host_a.mount(machine, req(&fake, dir.path())).await.unwrap();
    write(host_a.volume(machine).unwrap(), "a.txt", b"shared").await;
    let chunk = host_a.export_local(machine, true, false).await.unwrap();
    host_b
        .import_local(fake.branch, chunk.into())
        .await
        .unwrap();
    host_a.unmount(machine, true).await.unwrap();
    until("the lease to be released", || fake.released()).await;

    host_b
        .mount(machine, req(&fake, &dir.path().join("b")))
        .await
        .unwrap();
    assert_eq!(
        read(host_b.volume(machine).unwrap(), "a.txt").await,
        b"shared"
    );
    assert!(
        !dir.path()
            .join("b/staged")
            .join(fake.branch.to_string())
            .exists()
    );
}
