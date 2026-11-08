//! The FUSE frontend on Linux hosts (§13.15), as the runner attaches it.

use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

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
        Ok(Arc::new(Mounted {
            path: path.to_owned(),
            mount: Mutex::new(Some(m)),
        }))
    }
}

struct Mounted {
    path: PathBuf,
    mount: Mutex<Option<FuseMount>>,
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
        if let Err(e) = m.unmount() {
            // Still in use (a `virtiofsd` that hasn't exited): detach it,
            // and the kernel lets go once the last file closes.
            tracing::warn!(path = %self.path.display(), error = %e, "unmounting; detaching instead");
            unmount(&self.path, UnmountFlags::DETACH)
                .with_context(|| format!("detaching {}", self.path.display()))?;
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
