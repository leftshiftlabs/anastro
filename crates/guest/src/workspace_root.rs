//! An attested, descriptor-pinned workspace root.
//!
//! The production agent opens the workspace once, before it accepts a guest
//! request. Runtime filesystem work duplicates that descriptor; it never
//! resolves the workspace pathname again. A live move which needs another
//! mount must restart the agent, or add a quiesced swap above this API. There
//! is deliberately no implicit re-attestation path here.

#[cfg(test)]
use std::os::fd::AsRawFd;
use std::os::fd::OwnedFd;
use std::path::Path;
use std::sync::Arc;

use anyhow::Context;
use rustix::fs::{FileType, Mode, OFlags};

#[derive(Clone)]
pub struct WorkspaceRoot(Arc<Inner>);

impl std::fmt::Debug for WorkspaceRoot {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_tuple("WorkspaceRoot")
            .finish_non_exhaustive()
    }
}

struct Inner {
    fd: OwnedFd,
    identity: Identity,
}

enum Identity {
    Production(ProductionIdentity),
    Fixture(FixtureIdentity),
}

#[derive(Clone, Copy)]
struct FixtureIdentity {
    device: u64,
}

#[cfg(target_os = "linux")]
struct ProductionIdentity {
    mount_id: u64,
    device: u64,
    root: String,
    mountpoint: String,
    filesystem: String,
    source: String,
}

#[cfg(target_os = "macos")]
struct ProductionIdentity {
    device: u64,
    filesystem: String,
    source: String,
    mountpoint: String,
}

impl WorkspaceRoot {
    /// Open and attest the workspace expected in a production guest.
    pub fn open_production(path: &Path) -> anyhow::Result<Self> {
        let fd = open_root(path)?;
        ensure_cloexec(&fd)?;
        let identity = ProductionIdentity::attest(&fd, path)?;
        Ok(Self(Arc::new(Inner {
            fd,
            identity: Identity::Production(identity),
        })))
    }

    /// A non-production root used by unit tests and fake guests. It still pins
    /// the root descriptor and enforces device boundaries.
    #[doc(hidden)]
    pub fn open_fixture(path: &Path) -> anyhow::Result<Self> {
        let fd = open_root(path)?;
        ensure_cloexec(&fd)?;
        let stat = rustix::fs::fstat(&fd)?;
        ensure_directory(&stat)?;
        Ok(Self(Arc::new(Inner {
            fd,
            identity: Identity::Fixture(FixtureIdentity {
                device: stat.st_dev as u64,
            }),
        })))
    }

    /// Duplicate the pinned root for one operation. Production descriptors are
    /// rechecked against their immutable mount record before use. A detached,
    /// moved, remounted, or otherwise changed root fails closed.
    pub fn duplicate(&self) -> anyhow::Result<OwnedFd> {
        let fd = rustix::io::fcntl_dupfd_cloexec(&self.0.fd, 0)
            .context("duplicating the pinned workspace root")?;
        self.attest_descriptor(&fd)?;
        Ok(fd)
    }

    /// Require a traversed descriptor to remain on the pinned root mount.
    pub(crate) fn attest_descriptor(&self, fd: &OwnedFd) -> anyhow::Result<()> {
        ensure_cloexec(fd)?;
        let stat = rustix::fs::fstat(fd)?;
        match &self.0.identity {
            Identity::Production(identity) => identity.verify(fd, stat.st_dev as u64),
            Identity::Fixture(identity) => {
                anyhow::ensure!(
                    stat.st_dev as u64 == identity.device,
                    "workspace traversal crossed a device boundary"
                );
                Ok(())
            }
        }
    }

    #[cfg(test)]
    fn raw_fd(&self) -> i32 {
        self.0.fd.as_raw_fd()
    }
}

fn open_root(path: &Path) -> anyhow::Result<OwnedFd> {
    #[cfg(target_os = "linux")]
    let flags = OFlags::PATH | OFlags::DIRECTORY | OFlags::CLOEXEC | OFlags::NOFOLLOW;
    #[cfg(not(target_os = "linux"))]
    let flags =
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC | OFlags::NOFOLLOW | OFlags::NONBLOCK;
    rustix::fs::open(path, flags, Mode::empty())
        .with_context(|| format!("opening workspace root {}", path.display()))
}

fn ensure_directory(stat: &rustix::fs::Stat) -> anyhow::Result<()> {
    anyhow::ensure!(
        FileType::from_raw_mode(stat.st_mode) == FileType::Directory,
        "workspace root isn't a directory"
    );
    Ok(())
}

fn ensure_cloexec(fd: &OwnedFd) -> anyhow::Result<()> {
    anyhow::ensure!(
        rustix::io::fcntl_getfd(fd)?.contains(rustix::io::FdFlags::CLOEXEC),
        "workspace root descriptor is not close-on-exec"
    );
    Ok(())
}

#[cfg(target_os = "linux")]
impl ProductionIdentity {
    fn attest(fd: &OwnedFd, path: &Path) -> anyhow::Result<Self> {
        let stat = rustix::fs::fstat(fd)?;
        ensure_directory(&stat)?;
        let mount_id = descriptor_mount_id(fd)?;
        let mounts = crate::init::read_mountinfo()?;
        let mount = mounts
            .iter()
            .find(|mount| mount.id == mount_id)
            .context("workspace mount ID is absent from /proc/self/mountinfo")?;
        let expected = path
            .to_str()
            .context("workspace mountpoint is not valid UTF-8")?;
        anyhow::ensure!(
            mount.point == expected,
            "workspace mount ID {mount_id} is at {}, expected {expected}",
            mount.point
        );
        anyhow::ensure!(
            mount.root == "/",
            "workspace mount root is {}, expected /",
            mount.root
        );
        anyhow::ensure!(
            mount.fstype == "virtiofs",
            "workspace filesystem is {}, expected virtiofs",
            mount.fstype
        );
        anyhow::ensure!(
            mount.source == "workspace",
            "workspace mount source is {}, expected workspace",
            mount.source
        );
        require_security_flags(&mount.options)?;
        require_descriptor_security_flags(fd)?;
        Ok(Self {
            mount_id,
            device: stat.st_dev as u64,
            root: mount.root.clone(),
            mountpoint: mount.point.clone(),
            filesystem: mount.fstype.clone(),
            source: mount.source.clone(),
        })
    }

    fn verify(&self, fd: &OwnedFd, device: u64) -> anyhow::Result<()> {
        anyhow::ensure!(device == self.device, "pinned workspace device changed");
        anyhow::ensure!(
            descriptor_mount_id(fd)? == self.mount_id,
            "pinned workspace mount ID changed"
        );
        let mounts = crate::init::read_mountinfo()?;
        let mount = mounts
            .iter()
            .find(|mount| mount.id == self.mount_id)
            .context("pinned workspace mount was detached")?;
        anyhow::ensure!(
            mount.root == self.root
                && mount.point == self.mountpoint
                && mount.fstype == self.filesystem
                && mount.source == self.source,
            "pinned workspace mount provenance changed"
        );
        require_security_flags(&mount.options)?;
        require_descriptor_security_flags(fd)
    }
}

#[cfg(target_os = "linux")]
fn descriptor_mount_id(fd: &OwnedFd) -> anyhow::Result<u64> {
    use rustix::fs::{AtFlags, StatxFlags};

    let stat = rustix::fs::statx(
        fd,
        "",
        AtFlags::EMPTY_PATH | AtFlags::NO_AUTOMOUNT,
        StatxFlags::BASIC_STATS | StatxFlags::MNT_ID,
    )
    .context("reading the workspace mount ID")?;
    anyhow::ensure!(
        stat.stx_mask & StatxFlags::MNT_ID.bits() != 0,
        "the kernel did not return a workspace mount ID"
    );
    Ok(stat.stx_mnt_id)
}

#[cfg(target_os = "linux")]
fn require_security_flags(options: &str) -> anyhow::Result<()> {
    for required in ["nodev", "nosuid", "noexec"] {
        anyhow::ensure!(
            options.split(',').any(|option| option == required),
            "workspace mount is missing required option {required}"
        );
    }
    Ok(())
}

#[cfg(target_os = "linux")]
fn require_descriptor_security_flags(fd: &OwnedFd) -> anyhow::Result<()> {
    use rustix::fs::StatVfsMountFlags;

    let flags = rustix::fs::fstatvfs(fd)?.f_flag;
    for (required, name) in [
        (StatVfsMountFlags::NODEV, "nodev"),
        (StatVfsMountFlags::NOSUID, "nosuid"),
        (StatVfsMountFlags::NOEXEC, "noexec"),
    ] {
        anyhow::ensure!(flags.contains(required), "workspace descriptor lost {name}");
    }
    Ok(())
}

#[cfg(target_os = "macos")]
impl ProductionIdentity {
    fn attest(fd: &OwnedFd, path: &Path) -> anyhow::Result<Self> {
        let stat = rustix::fs::fstat(fd)?;
        ensure_directory(&stat)?;
        let filesystem = darwin_mount(fd)?;
        let expected = path
            .to_str()
            .context("workspace mountpoint is not valid UTF-8")?;
        anyhow::ensure!(
            filesystem.filesystem == "nfs",
            "workspace filesystem is {}, expected nfs",
            filesystem.filesystem
        );
        anyhow::ensure!(
            filesystem.source == "127.0.0.1:/",
            "workspace mount source is {}, expected 127.0.0.1:/",
            filesystem.source
        );
        anyhow::ensure!(
            filesystem.mountpoint == expected,
            "workspace is mounted at {}, expected {expected}",
            filesystem.mountpoint
        );
        Ok(Self {
            device: stat.st_dev as u64,
            filesystem: filesystem.filesystem,
            source: filesystem.source,
            mountpoint: filesystem.mountpoint,
        })
    }

    fn verify(&self, fd: &OwnedFd, device: u64) -> anyhow::Result<()> {
        anyhow::ensure!(
            device == self.device,
            "workspace traversal crossed the pinned device"
        );
        let filesystem = darwin_mount(fd)?;
        anyhow::ensure!(
            filesystem.filesystem == self.filesystem
                && filesystem.source == self.source
                && filesystem.mountpoint == self.mountpoint,
            "workspace traversal crossed the pinned mount provenance"
        );
        Ok(())
    }
}

#[cfg(target_os = "macos")]
struct DarwinMount {
    filesystem: String,
    source: String,
    mountpoint: String,
}

#[cfg(target_os = "macos")]
fn darwin_mount(fd: &OwnedFd) -> anyhow::Result<DarwinMount> {
    const MNT_NODEV: u32 = 0x0000_0010;
    const MNT_NOEXEC: u32 = 0x0000_0004;
    const MNT_NOSUID: u32 = 0x0000_0008;

    let stat = rustix::fs::fstatfs(fd)?;
    for (required, name) in [
        (MNT_NODEV, "nodev"),
        (MNT_NOSUID, "nosuid"),
        (MNT_NOEXEC, "noexec"),
    ] {
        anyhow::ensure!(
            stat.f_flags as u32 & required != 0,
            "workspace mount is missing required option {name}"
        );
    }
    Ok(DarwinMount {
        filesystem: c_field(&stat.f_fstypename)?,
        source: c_field(&stat.f_mntfromname)?,
        mountpoint: c_field(&stat.f_mntonname)?,
    })
}

#[cfg(target_os = "macos")]
fn c_field<const N: usize>(field: &[i8; N]) -> anyhow::Result<String> {
    let end = field.iter().position(|byte| *byte == 0).unwrap_or(N);
    let bytes: Vec<_> = field[..end].iter().map(|byte| *byte as u8).collect();
    String::from_utf8(bytes).context("mount provenance is not valid UTF-8")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fixture_root_survives_path_replacement_and_is_close_on_exec() {
        let parent = tempfile::tempdir().unwrap();
        let path = parent.path().join("workspace");
        let parked = parent.path().join("parked");
        std::fs::create_dir(&path).unwrap();
        std::fs::write(path.join("inside"), b"original").unwrap();
        let root = WorkspaceRoot::open_fixture(&path).unwrap();

        std::fs::rename(&path, &parked).unwrap();
        std::fs::create_dir(&path).unwrap();
        std::fs::write(path.join("inside"), b"replacement").unwrap();

        let fd = root.duplicate().unwrap();
        let mut file = rustix::fs::openat(
            &fd,
            "inside",
            OFlags::RDONLY | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .map(std::fs::File::from)
        .unwrap();
        use std::io::Read;
        let mut contents = Vec::new();
        file.read_to_end(&mut contents).unwrap();
        assert_eq!(contents, b"original");
        assert_eq!(std::fs::read(path.join("inside")).unwrap(), b"replacement");

        let inherited = if cfg!(target_os = "linux") {
            format!("/proc/self/fd/{}", root.raw_fd())
        } else {
            format!("/dev/fd/{}", root.raw_fd())
        };
        let status = std::process::Command::new("/bin/sh")
            .args(["-c", "test ! -e \"$1\"", "sh", inherited.as_str()])
            .status()
            .unwrap();
        assert!(status.success(), "child inherited workspace descriptor");
    }
}
