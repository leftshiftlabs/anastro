//! The root-owned runner inside a Tart guest exports its leased volume to
//! that guest's non-admin user through loopback NFSv3.
use crate::runner::{Attached, Frontend};
use anastro_dwfs_engine::Volume;
use anyhow::Context;
use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

trait System: Send + Sync {
    fn mounted(&self, path: &Path) -> anyhow::Result<bool>;
    fn detach_stale(&self, path: &Path) -> anyhow::Result<()>;
    fn sync(&self) -> anyhow::Result<()>;
}
struct Mac;
impl System for Mac {
    fn mounted(&self, path: &Path) -> anyhow::Result<bool> {
        let output = std::process::Command::new("/sbin/mount")
            .args(["-t", "nfs"])
            .output()?;
        anyhow::ensure!(output.status.success(), "listing NFS mounts failed");
        let output = String::from_utf8(output.stdout)?;
        match mount_source(&output, path) {
            Some(source) => {
                anyhow::ensure!(
                    source == "127.0.0.1:/",
                    "{} has a foreign NFS export",
                    path.display()
                );
                Ok(true)
            }
            None => Ok(false),
        }
    }
    fn detach_stale(&self, path: &Path) -> anyhow::Result<()> {
        // This process holds the state-directory lock and the old server is
        // dead. A normal unmount can wait forever for its lost NFS replies.
        let status = std::process::Command::new("/sbin/umount")
            .arg("-f")
            .arg(path)
            .status()?;
        anyhow::ensure!(
            status.success(),
            "detaching stale NFS mount {} failed",
            path.display()
        );
        Ok(())
    }
    fn sync(&self) -> anyhow::Result<()> {
        anyhow::ensure!(
            std::process::Command::new("/bin/sync").status()?.success(),
            "sync failed"
        );
        Ok(())
    }
}

fn mount_source<'a>(output: &'a str, path: &Path) -> Option<&'a str> {
    output.lines().find_map(|line| {
        let (source, rest) = line.split_once(" on ")?;
        let (point, _) = rest.rsplit_once(" (")?;
        (Path::new(point) == path).then_some(source)
    })
}

struct Registry {
    file: PathBuf,
    lock: Mutex<()>,
}
impl Registry {
    fn update(&self, path: &Path, keep: bool) -> anyhow::Result<()> {
        let _guard = self.lock.lock().expect("NFS registry");
        let mut paths = self.read()?;
        if keep {
            paths.insert(path.to_owned());
        } else {
            paths.remove(path);
        }
        anastro_iroh_transport::write_atomic(&self.file, &serde_json::to_vec(&paths)?, 0o600)?;
        Ok(())
    }
    fn read(&self) -> anyhow::Result<BTreeSet<PathBuf>> {
        match std::fs::read(&self.file) {
            Ok(bytes) => {
                serde_json::from_slice(&bytes).context("reading NFS mount recovery registry")
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(BTreeSet::new()),
            Err(e) => Err(e.into()),
        }
    }
}

pub struct Nfs {
    uid: u32,
    handle: tokio::runtime::Handle,
    registry: Arc<Registry>,
    system: Arc<dyn System>,
}
impl Nfs {
    pub fn new(uid: u32, state: &Path, handle: tokio::runtime::Handle) -> Self {
        Self {
            uid,
            handle,
            registry: Arc::new(Registry {
                file: state.join("nfs-mounts.json"),
                lock: Mutex::new(()),
            }),
            system: Arc::new(Mac),
        }
    }
}
impl Frontend for Nfs {
    fn prepare(&self, path: &Path) -> anyhow::Result<()> {
        // Inspect the mount table before stat/read_dir: those can block on a
        // dead NFS server. Never detach a mount this state directory did not create.
        if self.system.mounted(path)? {
            anyhow::ensure!(
                self.registry.read()?.contains(path),
                "{} already has an unowned NFS mount",
                path.display()
            );
            self.system.detach_stale(path)?;
        }
        self.registry.update(path, false)?;
        std::fs::create_dir_all(path)?;
        anyhow::ensure!(
            std::fs::read_dir(path)?.next().is_none(),
            "NFS mountpoint must be empty"
        );
        Ok(())
    }
    fn attach(
        &self,
        volume: Arc<Volume>,
        path: &Path,
        _: &str,
    ) -> anyhow::Result<Arc<dyn Attached>> {
        // Persist intent before mount_nfs. A crash at any later step remains
        // recoverable even if the kernel mounted before the command returned.
        self.registry.update(path, true)?;
        let mount = self
            .handle
            .block_on(anastro_dwfs_frontends::nfs::mount(volume, path, self.uid))?;
        Ok(Arc::new(Mounted {
            path: path.to_owned(),
            handle: self.handle.clone(),
            mount: Mutex::new(Some(mount)),
            registry: self.registry.clone(),
            system: self.system.clone(),
        }))
    }
}
struct Mounted {
    path: PathBuf,
    handle: tokio::runtime::Handle,
    mount: Mutex<Option<anastro_dwfs_frontends::nfs::NfsMount>>,
    registry: Arc<Registry>,
    system: Arc<dyn System>,
}
impl Attached for Mounted {
    fn sync(&self) -> anyhow::Result<()> {
        self.system.sync()
    }
    fn detach(&self) -> anyhow::Result<()> {
        let mut mount = self.mount.lock().expect("NFS mount");
        if let Some(m) = mount.as_mut() {
            self.handle.block_on(m.unmount())?;
        }
        *mount = None;
        if let Err(e) = self.registry.update(&self.path, false) {
            // The kernel is detached. A leftover intent is safe to clear on
            // the next prepare and must not prevent sealing accepted writes.
            tracing::warn!(error = %e, "clearing NFS recovery intent");
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    struct Fake {
        mounted: AtomicBool,
        fail: AtomicBool,
        detached: AtomicUsize,
    }
    impl System for Fake {
        fn mounted(&self, _: &Path) -> anyhow::Result<bool> {
            Ok(self.mounted.load(Ordering::SeqCst))
        }
        fn detach_stale(&self, _: &Path) -> anyhow::Result<()> {
            anyhow::ensure!(!self.fail.load(Ordering::SeqCst), "busy");
            self.mounted.store(false, Ordering::SeqCst);
            self.detached.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }
        fn sync(&self) -> anyhow::Result<()> {
            Ok(())
        }
    }
    #[tokio::test]
    async fn stale_mount_recovery_is_scoped_and_retries_without_discarding_intent() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("workspace");
        let system = Arc::new(Fake {
            mounted: AtomicBool::new(true),
            fail: AtomicBool::new(true),
            detached: AtomicUsize::new(0),
        });
        let mut frontend = Nfs::new(501, dir.path(), tokio::runtime::Handle::current());
        frontend.system = system.clone();
        assert!(frontend.prepare(&path).is_err());
        assert_eq!(system.detached.load(Ordering::SeqCst), 0);
        frontend.registry.update(&path, true).unwrap();
        assert!(frontend.prepare(&path).is_err());
        assert!(frontend.registry.read().unwrap().contains(&path));
        system.fail.store(false, Ordering::SeqCst);
        frontend.prepare(&path).unwrap();
        assert_eq!(system.detached.load(Ordering::SeqCst), 1);
        assert!(!frontend.registry.read().unwrap().contains(&path));
        std::fs::write(path.join("keep"), b"local file").unwrap();
        assert!(frontend.prepare(&path).is_err());
        assert_eq!(std::fs::read(path.join("keep")).unwrap(), b"local file");
    }
    #[test]
    fn mount_table_handles_spaces_and_identifies_foreign_exports() {
        let table =
            "127.0.0.1:/ on /Users/anastro/work space (nfs, nodev)\nremote:/ on /elsewhere (nfs)\n";
        assert_eq!(
            mount_source(table, Path::new("/Users/anastro/work space")),
            Some("127.0.0.1:/")
        );
        assert_eq!(
            mount_source(table, Path::new("/elsewhere")),
            Some("remote:/")
        );
        assert_eq!(mount_source(table, Path::new("/absent")), None);
    }
}
