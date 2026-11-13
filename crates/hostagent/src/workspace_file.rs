//! Bounded reads of untrusted files in a machine's workspace.

use std::ffi::OsString;
use std::io::Read;
use std::os::fd::OwnedFd;
use std::path::{Component, Path};

use anyhow::Context;
use rustix::fs::{FileType, Mode, OFlags};

/// The most `.dwfs.toml` the host agent will parse.
pub const CONFIG_MAX: usize = 1 << 20;
/// The most of one hook input the host agent will hash.
pub const WHEN_MAX: usize = 64 << 20;
/// The most rebuild state the host agent will parse.
pub const NOTES_MAX: usize = 1 << 20;

/// Open the workspace itself without following a replacement symlink.
pub fn open_workspace(workspace: &Path) -> anyhow::Result<OwnedFd> {
    Ok(rustix::fs::openat(
        rustix::fs::CWD,
        workspace,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC | OFlags::NOFOLLOW | OFlags::NONBLOCK,
        Mode::empty(),
    )?)
}

fn components(path: &str) -> anyhow::Result<Vec<OsString>> {
    let mut out = Vec::new();
    for component in Path::new(path).components() {
        match component {
            Component::Normal(c) => out.push(c.to_os_string()),
            // Absolute paths were historically interpreted from the workspace root.
            Component::RootDir | Component::CurDir => {}
            Component::ParentDir | Component::Prefix(_) => {
                anyhow::bail!("path escapes workspace")
            }
        }
    }
    anyhow::ensure!(!out.is_empty(), "empty workspace path");
    Ok(out)
}

/// Read a regular file relative to an already-open workspace. Every component
/// is opened from its parent descriptor, and no symlink is followed.
pub fn read_at(workspace: &OwnedFd, path: &str, max: usize) -> anyhow::Result<Vec<u8>> {
    let components = components(path)?;
    let mut dir = workspace.try_clone()?;
    for component in &components[..components.len() - 1] {
        dir = rustix::fs::openat(
            &dir,
            component,
            OFlags::RDONLY
                | OFlags::DIRECTORY
                | OFlags::CLOEXEC
                | OFlags::NOFOLLOW
                | OFlags::NONBLOCK,
            Mode::empty(),
        )?;
    }
    let (fd, stat) = open_regular_at(&dir, &components[components.len() - 1])?;
    anyhow::ensure!(
        FileType::from_raw_mode(stat.st_mode) == FileType::RegularFile,
        "workspace input isn't a regular file"
    );
    anyhow::ensure!(
        stat.st_size >= 0 && stat.st_size as u64 <= max as u64,
        "workspace input is too large"
    );

    let mut bytes = Vec::with_capacity(stat.st_size as usize);
    std::fs::File::from(fd)
        .take(max as u64 + 1)
        .read_to_end(&mut bytes)?;
    anyhow::ensure!(
        bytes.len() <= max,
        "workspace input grew too large while reading"
    );
    Ok(bytes)
}

/// Pin and classify the final inode before asking the kernel for a readable
/// handle. On Linux, opening `/proc/self/fd/N` follows the kernel's pinned
/// descriptor reference, not the mutable workspace name.
#[cfg(target_os = "linux")]
fn open_regular_at(dir: &OwnedFd, name: &OsString) -> anyhow::Result<(OwnedFd, rustix::fs::Stat)> {
    use std::os::fd::AsRawFd;

    let pinned = rustix::fs::openat(
        dir,
        name,
        OFlags::PATH | OFlags::CLOEXEC | OFlags::NOFOLLOW,
        Mode::empty(),
    )?;
    let stat = rustix::fs::fstat(&pinned)?;
    anyhow::ensure!(
        FileType::from_raw_mode(stat.st_mode) == FileType::RegularFile,
        "workspace input isn't a regular file"
    );
    let proc_fd = Path::new("/proc/self/fd").join(pinned.as_raw_fd().to_string());
    let readable = rustix::fs::open(
        proc_fd,
        OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NONBLOCK,
        Mode::empty(),
    )
    .context("reopening pinned workspace input through /proc/self/fd")?;
    let readable_stat = rustix::fs::fstat(&readable)?;
    anyhow::ensure!(
        FileType::from_raw_mode(readable_stat.st_mode) == FileType::RegularFile
            && readable_stat.st_dev == stat.st_dev
            && readable_stat.st_ino == stat.st_ino,
        "workspace input changed while opening"
    );
    Ok((readable, stat))
}

/// macOS has no `O_PATH`; retain the descriptor-relative no-follow open and
/// classify the resulting descriptor before reading.
#[cfg(not(target_os = "linux"))]
fn open_regular_at(dir: &OwnedFd, name: &OsString) -> anyhow::Result<(OwnedFd, rustix::fs::Stat)> {
    let fd = rustix::fs::openat(
        dir,
        name,
        OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW | OFlags::NONBLOCK,
        Mode::empty(),
    )?;
    let stat = rustix::fs::fstat(&fd)?;
    anyhow::ensure!(
        FileType::from_raw_mode(stat.st_mode) == FileType::RegularFile,
        "workspace input isn't a regular file"
    );
    Ok((fd, stat))
}

/// Open a workspace, then read one of its files under the same policy as
/// [`read_at`].
pub fn read(workspace: &Path, path: &str, max: usize) -> anyhow::Result<Vec<u8>> {
    let workspace = open_workspace(workspace)?;
    read_at(&workspace, path, max)
}

/// Read a bounded workspace file as UTF-8.
pub fn read_string(workspace: &Path, path: &str, max: usize) -> anyhow::Result<String> {
    String::from_utf8(read(workspace, path, max)?).context("workspace input isn't UTF-8")
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    #[test]
    fn rejects_device_node_before_read_open() {
        let dir = tempfile::tempdir().unwrap();
        let root = open_workspace(dir.path()).unwrap();
        let made = rustix::fs::mknodat(
            &root,
            "device",
            FileType::CharacterDevice,
            Mode::RUSR | Mode::WUSR,
            // No Linux driver owns major zero. This checks the ordering
            // without invoking an arbitrary host device callback.
            rustix::fs::makedev(0, 0),
        );
        if let Err(error) = made {
            assert_eq!(
                error,
                rustix::io::Errno::PERM,
                "creating test device: {error}"
            );
            eprintln!("skipping device-node test without CAP_MKNOD");
            return;
        }

        let error = read_at(&root, "device", 1024).unwrap_err();
        assert_eq!(error.to_string(), "workspace input isn't a regular file");
    }

    #[test]
    fn readable_handle_is_close_on_exec() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("input"), "contents").unwrap();
        let root = open_workspace(dir.path()).unwrap();
        let (readable, _) = open_regular_at(&root, &OsString::from("input")).unwrap();

        let flags = rustix::io::fcntl_getfd(&readable).unwrap();
        assert!(flags.contains(rustix::io::FdFlags::CLOEXEC));
    }
}
