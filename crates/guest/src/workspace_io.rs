use std::io::Read;
use std::os::fd::{AsRawFd, OwnedFd};
use std::path::Path;

use anyhow::Context;
use rustix::fs::{FileType, Mode, OFlags, Stat};

/// A file secret, inside the workspace, with its mode from the start.
pub fn write_file(workspace: &Path, rel: &str, mode: u32, value: &str) -> anyhow::Result<()> {
    with_secret_parent(workspace, rel, true, |parent, name| {
        write_file_at(parent, name, mode, value)
    })
}

/// Remove a file secret without resolving any part of its recorded path through
/// a symlink.
pub fn remove_file(workspace: &Path, rel: &str) -> anyhow::Result<()> {
    with_secret_parent(workspace, rel, false, remove_file_at)
}

/// Open each parent from the descriptor for the one before it. Once opened, a
/// directory remains the operation's parent even if the machine renames it and
/// puts a symlink in its old place.
fn with_secret_parent<T>(
    workspace: &Path,
    rel: &str,
    create: bool,
    operation: impl FnOnce(&std::os::fd::OwnedFd, &str) -> anyhow::Result<T>,
) -> anyhow::Result<T> {
    use anyhow::Context;
    use rustix::fs::{Mode, OFlags};

    let parts: Vec<_> = rel.split('/').collect();
    anyhow::ensure!(
        !rel.starts_with('/')
            && parts
                .iter()
                .all(|part| !part.is_empty() && *part != "." && *part != ".."),
        "{rel:?} isn't inside the workspace"
    );
    let (&name, parents) = parts.split_last().expect("a valid path has a file name");

    let directory_flags =
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC | OFlags::NOFOLLOW | OFlags::NONBLOCK;
    let mut parent = rustix::fs::open(workspace, directory_flags, Mode::empty())
        .with_context(|| format!("opening workspace {}", workspace.display()))?;
    for component in parents {
        match rustix::fs::openat(&parent, *component, directory_flags, Mode::empty()) {
            Ok(next) => parent = next,
            Err(e) if create && e == rustix::io::Errno::NOENT => {
                match rustix::fs::mkdirat(&parent, *component, Mode::from(0o777)) {
                    Ok(()) => {}
                    // The machine may have created the entry after openat.
                    Err(e) if e == rustix::io::Errno::EXIST => {}
                    Err(e) => return Err(e).context("creating a secret file directory"),
                }
                parent = rustix::fs::openat(&parent, *component, directory_flags, Mode::empty())
                    .context("opening a newly created secret file directory")?;
            }
            Err(e) => return Err(e).context("opening a secret file directory"),
        }
    }
    operation(&parent, name)
}

/// Atomically put a new regular file at `name`. `renameat` replaces the final
/// directory entry itself, so a symlink there is never followed.
fn write_file_at(
    parent: &std::os::fd::OwnedFd,
    name: &str,
    mode: u32,
    value: &str,
) -> anyhow::Result<()> {
    use anyhow::Context;
    use rustix::fs::{AtFlags, Mode, OFlags};
    use std::io::Write;

    static IDS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let temporary = format!(
        ".anastro-secret-{}-{}.tmp",
        std::process::id(),
        IDS.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    );
    let result = (|| {
        let fd = rustix::fs::openat(
            parent,
            temporary.as_str(),
            OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::CLOEXEC | OFlags::NOFOLLOW,
            Mode::from_bits_truncate(mode as _),
        )
        .context("creating a temporary secret file")?;
        rustix::fs::fchmod(&fd, Mode::from_bits_truncate(mode as _))
            .context("setting a secret file's mode")?;
        let mut file = std::fs::File::from(fd);
        file.write_all(value.as_bytes())
            .context("writing a temporary secret file")?;
        file.sync_all().context("syncing a temporary secret file")?;
        drop(file);
        rustix::fs::renameat(parent, temporary.as_str(), parent, name)
            .context("replacing a secret file")?;
        Ok(())
    })();
    if result.is_err() {
        let _ = rustix::fs::unlinkat(parent, temporary.as_str(), AtFlags::empty());
    }
    result
}

fn remove_file_at(parent: &std::os::fd::OwnedFd, name: &str) -> anyhow::Result<()> {
    rustix::fs::unlinkat(parent, name, rustix::fs::AtFlags::empty())?;
    Ok(())
}

/// Read a bounded regular file through opened directories, never through a
/// symlink out of the workspace.
pub fn read_file(workspace: &Path, rel: &str, max: usize) -> anyhow::Result<Vec<u8>> {
    with_secret_parent(workspace, rel, false, |parent, name| {
        let (fd, stat) = open_regular_at(parent, name)?;
        read_bounded(fd, &stat, max)
    })
}

fn read_bounded(fd: OwnedFd, stat: &Stat, max: usize) -> anyhow::Result<Vec<u8>> {
    anyhow::ensure!(
        stat.st_size >= 0 && stat.st_size as u64 <= max as u64,
        "workspace input is too large (maximum {max} bytes)"
    );
    let mut data = Vec::with_capacity(stat.st_size as usize);
    let sentinel = u64::try_from(max)
        .ok()
        .and_then(|max| max.checked_add(1))
        .context("workspace input limit is too large")?;
    std::fs::File::from(fd)
        .take(sentinel)
        .read_to_end(&mut data)?;
    anyhow::ensure!(
        data.len() <= max,
        "workspace input grew too large while reading (maximum {max} bytes)"
    );
    Ok(data)
}

#[cfg(target_os = "linux")]
fn open_regular_at(parent: &OwnedFd, name: &str) -> anyhow::Result<(OwnedFd, Stat)> {
    let pinned = rustix::fs::openat(
        parent,
        name,
        OFlags::PATH | OFlags::CLOEXEC | OFlags::NOFOLLOW,
        Mode::empty(),
    )?;
    let stat = rustix::fs::fstat(&pinned)?;
    ensure_regular(&stat)?;
    let path = Path::new("/proc/self/fd").join(pinned.as_raw_fd().to_string());
    let readable = rustix::fs::open(
        path,
        OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NONBLOCK,
        Mode::empty(),
    )
    .context("reopening pinned workspace input")?;
    same_file(&stat, &rustix::fs::fstat(&readable)?)?;
    Ok((readable, stat))
}

#[cfg(target_os = "macos")]
fn open_regular_at(parent: &OwnedFd, name: &str) -> anyhow::Result<(OwnedFd, Stat)> {
    open_regular_at_darwin(parent, name, true)
}

#[cfg(target_os = "macos")]
fn open_regular_at_darwin(
    parent: &OwnedFd,
    name: &str,
    require_nodev: bool,
) -> anyhow::Result<(OwnedFd, Stat)> {
    // Darwin has no O_PATH. Check the pinned parent mount before touching the
    // final entry. XNU's MNT_NODEV check then rejects a device node before its
    // driver open callback. O_EVTONLY takes a non-reading vnode reference and
    // O_NONBLOCK keeps FIFO lookup from waiting for a peer. /dev/fd reopens
    // that pinned vnode, not the mutable directory entry.
    const O_EVTONLY: u32 = 0x0000_8000;
    const MNT_NODEV: u32 = 0x0000_0010;
    if require_nodev {
        let filesystem = rustix::fs::fstatfs(parent)?;
        anyhow::ensure!(
            filesystem.f_flags as u32 & MNT_NODEV != 0,
            "workspace filesystem isn't mounted nodev"
        );
    }
    let pinned = rustix::fs::openat(
        parent,
        name,
        OFlags::from_bits_retain(O_EVTONLY) | OFlags::CLOEXEC | OFlags::NOFOLLOW | OFlags::NONBLOCK,
        Mode::empty(),
    )?;
    let stat = rustix::fs::fstat(&pinned)?;
    ensure_regular(&stat)?;
    if require_nodev {
        let filesystem = rustix::fs::fstatfs(&pinned)?;
        anyhow::ensure!(
            filesystem.f_flags as u32 & MNT_NODEV != 0,
            "workspace filesystem isn't mounted nodev"
        );
    }
    let path = Path::new("/dev/fd").join(pinned.as_raw_fd().to_string());
    let readable = rustix::fs::open(
        path,
        OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NONBLOCK,
        Mode::empty(),
    )
    .context("reopening pinned workspace input")?;
    same_file(&stat, &rustix::fs::fstat(&readable)?)?;
    Ok((readable, stat))
}

#[cfg(test)]
fn read_file_for_test(workspace: &Path, rel: &str, max: usize) -> anyhow::Result<Vec<u8>> {
    #[cfg(target_os = "macos")]
    return with_secret_parent(workspace, rel, false, |parent, name| {
        let (fd, stat) = open_regular_at_darwin(parent, name, false)?;
        read_bounded(fd, &stat, max)
    });
    #[cfg(not(target_os = "macos"))]
    read_file(workspace, rel, max)
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn open_regular_at(parent: &OwnedFd, name: &str) -> anyhow::Result<(OwnedFd, Stat)> {
    let readable = rustix::fs::openat(
        parent,
        name,
        OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW | OFlags::NONBLOCK,
        Mode::empty(),
    )?;
    let stat = rustix::fs::fstat(&readable)?;
    ensure_regular(&stat)?;
    Ok((readable, stat))
}

fn ensure_regular(stat: &Stat) -> anyhow::Result<()> {
    anyhow::ensure!(
        FileType::from_raw_mode(stat.st_mode) == FileType::RegularFile,
        "workspace input isn't a regular file"
    );
    Ok(())
}

fn same_file(expected: &Stat, actual: &Stat) -> anyhow::Result<()> {
    anyhow::ensure!(
        FileType::from_raw_mode(actual.st_mode) == FileType::RegularFile
            && actual.st_dev == expected.st_dev
            && actual.st_ino == expected.st_ino,
        "workspace input changed while opening"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_secrets_never_follow_symlinks_or_parent_traversal() {
        let root = std::env::temp_dir().join(format!("anastro-guest-io-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("workspace")).unwrap();
        std::fs::create_dir_all(root.join("outside")).unwrap();
        let ws = root.join("workspace");
        std::fs::write(root.join("outside/secret"), "outside").unwrap();
        std::os::unix::fs::symlink(root.join("outside"), ws.join("linked")).unwrap();
        assert!(write_file(&ws, "linked/secret", 0o600, "no").is_err());
        assert!(read_file(&ws, "linked/secret", 1024).is_err());
        assert!(write_file(&ws, "../outside/secret", 0o600, "no").is_err());
        std::os::unix::fs::symlink(root.join("outside/secret"), ws.join("secret")).unwrap();
        write_file(&ws, "secret", 0o640, "inside").unwrap();
        #[cfg(not(target_os = "macos"))]
        assert_eq!(read_file(&ws, "secret", 1024).unwrap(), b"inside");
        assert_eq!(
            std::fs::read(root.join("outside/secret")).unwrap(),
            b"outside"
        );
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(ws.join("secret"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o640
        );
        remove_file(&ws, "secret").unwrap();
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn bounded_reads_accept_the_limit_and_reject_the_sentinel_byte() {
        let workspace = tempfile::tempdir().unwrap();
        std::fs::write(workspace.path().join("input"), vec![b'x'; 1024]).unwrap();
        assert_eq!(
            read_file_for_test(workspace.path(), "input", 1024).unwrap(),
            vec![b'x'; 1024]
        );
        std::fs::write(workspace.path().join("input"), vec![b'x'; 1025]).unwrap();
        assert!(
            read_file_for_test(workspace.path(), "input", 1024)
                .unwrap_err()
                .to_string()
                .contains("too large")
        );
    }

    #[test]
    fn growth_after_metadata_is_rejected() {
        use std::io::Write;

        let workspace = tempfile::tempdir().unwrap();
        let path = workspace.path().join("input");
        std::fs::write(&path, vec![b'x'; 1024]).unwrap();
        with_secret_parent(workspace.path(), "input", false, |parent, name| {
            #[cfg(target_os = "macos")]
            let (fd, stat) = open_regular_at_darwin(parent, name, false)?;
            #[cfg(not(target_os = "macos"))]
            let (fd, stat) = open_regular_at(parent, name)?;
            std::fs::OpenOptions::new()
                .append(true)
                .open(&path)?
                .write_all(b"y")?;
            let error = read_bounded(fd, &stat, 1024).unwrap_err();
            anyhow::ensure!(error.to_string().contains("grew too large"), "{error}");
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn regular_hard_links_are_readable() {
        let workspace = tempfile::tempdir().unwrap();
        std::fs::write(workspace.path().join("original"), b"contents").unwrap();
        std::fs::hard_link(
            workspace.path().join("original"),
            workspace.path().join("linked"),
        )
        .unwrap();
        assert_eq!(
            read_file_for_test(workspace.path(), "linked", 1024).unwrap(),
            b"contents"
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn darwin_fifo_socket_directory_symlink_and_device_are_rejected_without_blocking() {
        use std::os::unix::net::UnixListener;
        use std::time::{Duration, Instant};

        let workspace = tempfile::tempdir().unwrap();
        let outside = tempfile::NamedTempFile::new().unwrap();
        assert!(
            std::process::Command::new("/usr/bin/mkfifo")
                .arg(workspace.path().join("fifo"))
                .status()
                .unwrap()
                .success()
        );
        let _socket = UnixListener::bind(workspace.path().join("socket")).unwrap();
        std::fs::create_dir(workspace.path().join("directory")).unwrap();
        std::os::unix::fs::symlink(outside.path(), workspace.path().join("symlink")).unwrap();

        let started = Instant::now();
        for name in ["fifo", "socket", "directory", "symlink"] {
            assert!(read_file_for_test(workspace.path(), name, 1024).is_err());
        }
        assert!(started.elapsed() < Duration::from_secs(1));

        // stat does not open the device. This proves the classifier rejects
        // it, while the production read proves nodev is required before the
        // final O_EVTONLY open can reach a driver callback.
        let error = ensure_regular(&rustix::fs::stat("/dev/null").unwrap()).unwrap_err();
        assert_eq!(error.to_string(), "workspace input isn't a regular file");
        assert_eq!(
            read_file(Path::new("/dev"), "null", 1)
                .unwrap_err()
                .to_string(),
            "workspace filesystem isn't mounted nodev"
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn darwin_pinned_read_survives_parent_and_final_replacement() {
        let root = tempfile::tempdir().unwrap();
        let workspace = root.path().join("workspace");
        std::fs::create_dir_all(workspace.join("parent")).unwrap();
        std::fs::write(workspace.join("parent/input"), b"original").unwrap();

        with_secret_parent(&workspace, "parent/input", false, |parent, name| {
            let (fd, stat) = open_regular_at_darwin(parent, name, false)?;
            std::fs::rename(workspace.join("parent"), workspace.join("old-parent"))?;
            std::fs::create_dir(workspace.join("parent"))?;
            std::fs::write(workspace.join("parent/input"), b"replacement")?;
            std::fs::rename(
                workspace.join("old-parent/input"),
                workspace.join("old-parent/renamed"),
            )?;
            assert_eq!(read_bounded(fd, &stat, 1024)?, b"original");
            Ok(())
        })
        .unwrap();
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn darwin_readable_descriptor_is_close_on_exec_and_mount_policy_fails_closed() {
        let workspace = tempfile::tempdir().unwrap();
        std::fs::write(workspace.path().join("input"), b"contents").unwrap();
        with_secret_parent(workspace.path(), "input", false, |parent, name| {
            let (fd, _) = open_regular_at_darwin(parent, name, false)?;
            let flags = rustix::io::fcntl_getfd(&fd)?;
            anyhow::ensure!(flags.contains(rustix::io::FdFlags::CLOEXEC));
            Ok(())
        })
        .unwrap();

        let filesystem = rustix::fs::statfs(workspace.path()).unwrap();
        if filesystem.f_flags as u32 & 0x10 == 0 {
            assert_eq!(
                read_file(workspace.path(), "input", 1024)
                    .unwrap_err()
                    .to_string(),
                "workspace filesystem isn't mounted nodev"
            );
        }
    }
}
