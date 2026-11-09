//! A microVM's workspace on a DWFS FUSE mount, as on a host (§13.15): the
//! guest image boots under Cloud Hypervisor with `virtiofsd` sharing the
//! mount, reads what the host wrote, writes without fsyncing, and the
//! checkpoint barrier (the guest's `sync`, then `syncfs()` on the mount)
//! puts it all in the snapshot, which a fresh runner mounts again.
//!
//! Built static (`--target <arch>-unknown-linux-musl`, `+crt-static`) and run
//! in the KVM test image (`anastro-kvm:dev`, `nix/guest/kvm.sh`), which also
//! needs FUSE and the right to mount:
//!
//! ```text
//! docker run --rm --device /dev/kvm --device /dev/fuse --cap-add ALL \
//!   --security-opt apparmor=unconfined -v <dir>:/work:ro anastro-kvm:dev /work/kvm_check
//! ```

#[cfg(not(target_os = "linux"))]
fn main() {
    eprintln!("Linux only");
}

#[cfg(target_os = "linux")]
#[tokio::main]
async fn main() -> anyhow::Result<()> {
    linux::main().await
}

#[cfg(target_os = "linux")]
mod linux {
    use std::collections::BTreeMap;
    use std::path::{Path, PathBuf};
    use std::sync::Arc;

    use anastro_dwfs_engine::crypto::{Key32, VolumeKeys};
    use anastro_dwfs_engine::ids::SnapshotId;
    use anastro_dwfs_engine::pack::PackSize;
    use anastro_dwfs_engine::remote::Remote;
    use anastro_dwfs_engine::volume::{CacheLimits, DEFAULT_COMPACT_AT};
    use anastro_dwfs_engine::{Mode, Owner, Volume, VolumeOptions};
    use anastro_dwfs_frontends::fuse::{self, MountOptions};
    use anastro_guest::agent_proto::ExecRequest;
    use anastro_guest::agent_proto::guest::GuestRequest;
    use anastro_guest::testvm::{TestVm, VmConfig};
    use anyhow::{Context, ensure};
    use uuid::Uuid;

    struct Runner {
        dir: PathBuf,
        org: Uuid,
        lineage: Uuid,
        lmk: Key32,
        ock: Key32,
    }

    impl Runner {
        fn remote(&self) -> anyhow::Result<Remote> {
            Ok(Remote::local(
                &self.dir.join("bucket"),
                self.org,
                tokio::runtime::Handle::current(),
            )?)
        }

        fn volume(
            &self,
            state: &str,
            mode: Mode,
            base: Option<SnapshotId>,
        ) -> anyhow::Result<Arc<Volume>> {
            let rw = matches!(mode, Mode::ReadWrite { .. });
            Ok(Arc::new(Volume::mount(VolumeOptions {
                state_dir: self.dir.join(state),
                org: self.org,
                lineage: self.lineage,
                mode,
                base,
                keys: VolumeKeys::new(&self.lmk, rw.then_some(&self.ock)),
                remote: Some(self.remote()?),
                locations: None,
                pack_size: PackSize::default(),
                cache: CacheLimits {
                    memory_bytes: 16 << 20,
                    disk_bytes: 256 << 20,
                },
                owner: Owner { uid: 0, gid: 0 },
                compact_journal_at: DEFAULT_COMPACT_AT,
            })?))
        }
    }

    fn cmd(command: &str) -> ExecRequest {
        ExecRequest {
            command: command.into(),
            env: BTreeMap::new(),
            cwd: None,
            timeout_secs: Some(60),
            session: None,
        }
    }

    async fn sh(vm: &TestVm, command: &str) -> anyhow::Result<String> {
        let r = vm.exec(cmd(command)).await?;
        ensure!(r.code == Some(0), "{command}: {r:?}");
        Ok(r.stdout)
    }

    pub async fn main() -> anyhow::Result<()> {
        let dir = PathBuf::from(
            std::env::var("ANASTRO_KVM_DIR").unwrap_or_else(|_| "/tmp/dwfs-kvm".into()),
        );
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir)?;
        let r = Runner {
            dir: dir.clone(),
            org: Uuid::new_v4(),
            lineage: Uuid::new_v4(),
            lmk: Key32::generate(),
            ock: Key32::generate(),
        };
        let branch = Uuid::new_v4();
        let vol = r.volume("a", Mode::ReadWrite { branch, epoch: 1 }, None)?;
        let ws = dir.join("ws");
        std::fs::create_dir_all(&ws)?;
        let mount = {
            let (vol, ws) = (vol.clone(), ws.clone());
            tokio::task::spawn_blocking(move || {
                fuse::mount(vol, &ws, &MountOptions::default()).context("mounting FUSE")
            })
            .await??
        };
        let big: Vec<u8> = (0..(3 << 20)).map(|i: u32| (i * 31 % 253) as u8).collect();
        std::fs::write(ws.join("from-host.bin"), &big)?;
        std::fs::write(ws.join("hello.txt"), "from the host\n")?;
        println!("ok mounted at {}", ws.display());

        let mut cfg = VmConfig::from_env(dir.join("run"))?;
        cfg.workspace = Some(ws.clone());
        let mut vm = TestVm::boot(&cfg).await?;
        println!("ok boot with the workspace on dwfs");

        let result = checks(&r, &vm, &vol, &ws, &big).await;
        if let Err(e) = &result {
            eprintln!("FAILED: {e:#}\n--- console ---\n{}", vm.console());
        }
        let _ = vm.call(&GuestRequest::Shutdown).await;
        let _ = vm.wait(std::time::Duration::from_secs(20)).await;
        drop(vm);
        // As `dwfsd` does: a `virtiofsd` still exiting holds the mount, so
        // detach it.
        tokio::task::spawn_blocking(move || {
            if mount.unmount().is_err() {
                rustix::mount::unmount(&ws, rustix::mount::UnmountFlags::DETACH)?;
            }
            anyhow::Ok(())
        })
        .await??;
        println!("ok unmounted");
        result
    }

    async fn checks(
        r: &Runner,
        vm: &TestVm,
        vol: &Arc<Volume>,
        ws: &Path,
        big: &[u8],
    ) -> anyhow::Result<()> {
        ensure!(sh(vm, "cat /workspace/hello.txt").await? == "from the host\n");
        let size = sh(vm, "wc -c < /workspace/from-host.bin").await?;
        ensure!(size.trim() == big.len().to_string(), "{size}");
        println!("ok the guest reads what the host wrote");

        // Written without fsync: the guest's page cache holds it until `sync`.
        sh(
            vm,
            "mkdir -p /workspace/src && echo 'fn main() {}' > /workspace/src/main.rs \
             && cp /workspace/from-host.bin /workspace/copy.bin \
             && ln -s src/main.rs /workspace/link && mv /workspace/hello.txt /workspace/src/",
        )
        .await?;
        let t0 = std::time::Instant::now();
        vm.call(&GuestRequest::Sync).await?;
        let root = std::fs::File::open(ws)?;
        let vol2 = vol.clone();
        let sealed = tokio::task::spawn_blocking(move || {
            rustix::fs::syncfs(&root)?;
            vol2.checkpoint().map_err(anyhow::Error::from)
        })
        .await??;
        println!(
            "ok checkpoint {} ({} ms: guest sync, syncfs, seal)",
            sealed.snapshot_id,
            t0.elapsed().as_millis()
        );
        vol.store()
            .upload(&sealed.snapshot_id, &r.remote()?)
            .await?;

        // A fresh runner, read-only from the snapshot.
        let fresh = r.volume("b", Mode::ReadOnly, Some(sealed.snapshot_id))?;
        let ro = r.dir.join("ro");
        std::fs::create_dir_all(&ro)?;
        let m = {
            let ro = ro.clone();
            tokio::task::spawn_blocking(move || fuse::mount(fresh, &ro, &MountOptions::default()))
                .await??
        };
        ensure!(
            std::fs::read(ro.join("copy.bin"))? == big,
            "copy.bin differs"
        );
        ensure!(std::fs::read_to_string(ro.join("src/main.rs"))? == "fn main() {}\n");
        ensure!(std::fs::read_to_string(ro.join("src/hello.txt"))? == "from the host\n");
        ensure!(std::fs::read_link(ro.join("link"))? == Path::new("src/main.rs"));
        ensure!(!ro.join("hello.txt").exists());
        tokio::task::spawn_blocking(move || m.unmount()).await??;
        println!("ok the snapshot has what the guest wrote");
        Ok(())
    }
}
