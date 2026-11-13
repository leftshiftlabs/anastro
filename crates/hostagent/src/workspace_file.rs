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
    let fd = rustix::fs::openat(
        &dir,
        &components[components.len() - 1],
        OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW | OFlags::NONBLOCK,
        Mode::empty(),
    )?;
    let stat = rustix::fs::fstat(&fd)?;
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
