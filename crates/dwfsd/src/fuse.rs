//! The FUSE frontend on Linux hosts (§13.15), as the runner attaches it.

use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anastro_dwfs_engine::Volume;
use anastro_dwfs_frontends::fuse::{self, FuseMount, MountOptions};
use anyhow::Context;
use rustix::mount::{UnmountFlags, unmount};

use crate::runner::{Attached, Frontend};

/// The mounts' type in `/proc/self/mountinfo`.
const FSTYPE: &str = "fuse.dwfs";

#[derive(Debug, Clone)]
pub struct Fuse {
    pub threads: usize,
}

impl Frontend for Fuse {
    fn prepare(&self, path: &Path) -> anyhow::Result<()> {
        let dead = match std::fs::metadata(path) {
            Err(e) if e.raw_os_error() == Some(rustix::io::Errno::NOTCONN.raw_os_error()) => true,
            Ok(md) => path
                .parent()
                .and_then(|p| std::fs::metadata(p).ok())
                .is_some_and(|p| p.dev() != md.dev()),
            Err(_) => false,
        };
        if dead {
            tracing::warn!(path = %path.display(), "something is mounted there already; detaching it");
            unmount(path, UnmountFlags::DETACH)
                .with_context(|| format!("unmounting {}", path.display()))?;
        }
        std::fs::create_dir_all(path).with_context(|| format!("creating {}", path.display()))
    }

    fn attach(
        &self,
        vol: Arc<Volume>,
        path: &Path,
        name: &str,
    ) -> anyhow::Result<Arc<dyn Attached>> {
        let m = fuse::mount(
            vol,
            path,
            &MountOptions {
                fs_name: name.to_owned(),
                threads: self.threads,
                allow_other: true,
            },
        )
        .with_context(|| format!("mounting FUSE at {}", path.display()))?;
        // The connection's number in fusectl is the mount's device minor.
        let conn = std::fs::metadata(path)
            .ok()
            .map(|md| rustix::fs::minor(md.dev()));
        Ok(Arc::new(Mounted {
            path: path.to_owned(),
            conn,
            mount: Mutex::new(Some(m)),
        }))
    }
}

/// How long an unmount waits for the request threads to end.
const JOIN: Duration = Duration::from_secs(5);

struct Mounted {
    path: PathBuf,
    conn: Option<u32>,
    mount: Mutex<Option<FuseMount>>,
}

impl Mounted {
    /// Fail every request still to come on the connection, so its threads
    /// end: `/sys/fs/fuse/connections/<n>/abort`, where fusectl is mounted.
    fn abort(&self) {
        let Some(n) = self.conn else { return };
        let abort = Path::new("/sys/fs/fuse/connections")
            .join(n.to_string())
            .join("abort");
        match std::fs::write(&abort, b"1") {
            Ok(()) => tracing::info!(path = %self.path.display(), "aborted the FUSE connection"),
            Err(e) => {
                tracing::warn!(path = %self.path.display(), error = %e, "aborting the FUSE connection; it ends when dwfsd exits")
            }
        }
    }
}

impl Attached for Mounted {
    fn sync(&self) -> anyhow::Result<()> {
        let root = std::fs::File::open(&self.path)?;
        rustix::fs::syncfs(&root)?;
        Ok(())
    }

    fn detach(&self) -> anyhow::Result<()> {
        let Some(m) = self.mount.lock().expect("mount").take() else {
            return Ok(());
        };
        // The request threads end only once the kernel lets go of the
        // filesystem, and a copy of the mount in another mount namespace
        // (a `virtiofsd` still running, sandboxed in its own) holds it
        // after the unmount here succeeds: don't wait on that for ever.
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(m.unmount());
        });
        match rx.recv_timeout(JOIN) {
            Ok(Ok(())) => {}
            Ok(Err(e)) => {
                // Still in use here: detach it, and the kernel lets go
                // once the last file closes.
                tracing::warn!(path = %self.path.display(), error = %e, "unmounting; detaching instead");
                unmount(&self.path, UnmountFlags::DETACH)
                    .with_context(|| format!("detaching {}", self.path.display()))?;
            }
            Err(_) => {
                tracing::warn!(path = %self.path.display(), "unmounted, but still mounted in another mount namespace");
                self.abort();
            }
        }
        Ok(())
    }
}

/// Detach the mounts a previous `dwfsd` left: their connection died with it.
pub fn detach_stale() {
    let Ok(info) = std::fs::read_to_string("/proc/self/mountinfo") else {
        return;
    };
    for line in info.lines() {
        let Some((pre, post)) = line.split_once(" - ") else {
            continue;
        };
        if post.split(' ').next() != Some(FSTYPE) {
            continue;
        }
        let Some(point) = pre.split(' ').nth(4) else {
            continue;
        };
        let point = unescape(point);
        match unmount(point.as_str(), UnmountFlags::DETACH) {
            Ok(()) => tracing::info!(path = point, "detached a mount from a previous run"),
            Err(e) => tracing::warn!(path = point, error = %e, "detaching a stale mount"),
        }
    }
}

/// mountinfo escapes space, tab, newline and backslash as `\ooo`.
fn unescape(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'\\'
            && i + 3 < b.len()
            && let Some(v) = std::str::from_utf8(&b[i + 1..i + 4])
                .ok()
                .and_then(|o| u8::from_str_radix(o, 8).ok())
        {
            out.push(v);
            i += 4;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod tests {
    #[test]
    fn unescapes_mountinfo() {
        assert_eq!(super::unescape(r"/a\040b/c"), "/a b/c");
        assert_eq!(super::unescape("/plain"), "/plain");
    }
}
