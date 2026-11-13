use std::io::{Read, Seek, Write};
use std::os::fd::{AsRawFd, OwnedFd};
use std::path::Path;

use anyhow::Context;
use rustix::fs::{AtFlags, FileType, Mode, OFlags, Stat};
use sha2::{Digest, Sha256};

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

/// Largest existing file accepted for an optimistic `WriteFile` comparison.
pub const WRITE_HASH_MAX: usize = 64 << 20;

#[derive(Debug, PartialEq, Eq)]
pub enum ConditionalWrite {
    Written,
    Conflict(Option<String>),
}

/// Atomically replace a regular file only if its stable contents have the
/// expected hash. The directory walk, compared file, and commit point all use
/// pinned descriptors. An atomic exchange makes the object displaced at the
/// commit point available for a second identity and content check.
pub fn write_file_if_hash(
    workspace: &Path,
    rel: &str,
    expected: &str,
    data: &[u8],
) -> anyhow::Result<ConditionalWrite> {
    write_file_if_hash_inner(
        workspace,
        rel,
        expected,
        data,
        ConditionalWriteOptions {
            max: WRITE_HASH_MAX,
            require_nodev: true,
            after_hash: || {},
            after_exchange: || {},
        },
    )
}

#[cfg(test)]
pub(crate) fn write_file_if_hash_for_test(
    workspace: &Path,
    rel: &str,
    expected: &str,
    data: &[u8],
    max: usize,
    after_hash: impl FnOnce(),
    after_exchange: impl FnOnce(),
) -> anyhow::Result<ConditionalWrite> {
    write_file_if_hash_inner(
        workspace,
        rel,
        expected,
        data,
        ConditionalWriteOptions {
            max,
            require_nodev: false,
            after_hash,
            after_exchange,
        },
    )
}

struct ConditionalWriteOptions<AfterHash, AfterExchange> {
    max: usize,
    require_nodev: bool,
    after_hash: AfterHash,
    after_exchange: AfterExchange,
}

fn write_file_if_hash_inner<AfterHash: FnOnce(), AfterExchange: FnOnce()>(
    workspace: &Path,
    rel: &str,
    expected: &str,
    data: &[u8],
    options: ConditionalWriteOptions<AfterHash, AfterExchange>,
) -> anyhow::Result<ConditionalWrite> {
    let ConditionalWriteOptions {
        max,
        require_nodev,
        after_hash,
        after_exchange,
    } = options;
    with_secret_parent(workspace, rel, false, |parent, name| {
        let parent_stat = rustix::fs::fstat(parent)?;
        let (fd, initial) = match open_regular_at_for_write(parent, name, require_nodev) {
            Ok(opened) => opened,
            Err(error)
                if error.downcast_ref::<rustix::io::Errno>() == Some(&rustix::io::Errno::NOENT) =>
            {
                return Ok(ConditionalWrite::Conflict(None));
            }
            Err(error) => return Err(error),
        };
        let mut original = std::fs::File::from(fd);
        let actual = hash_stable(&mut original, &initial, max)?;
        if actual != expected.to_ascii_lowercase() {
            return Ok(ConditionalWrite::Conflict(Some(actual)));
        }

        after_hash();
        let (temporary, replacement) = create_write_temporary(parent, &initial, data)?;
        if let Err(error) = exchange(parent, temporary.as_str(), name) {
            let _ = rustix::fs::unlinkat(parent, temporary.as_str(), AtFlags::empty());
            return Err(error).context("atomically exchanging the compared file");
        }

        after_exchange();
        let verify = (|| {
            let displaced =
                rustix::fs::statat(parent, temporary.as_str(), AtFlags::SYMLINK_NOFOLLOW)?;
            same_file(&initial, &displaced)
                .context("write target changed before the atomic exchange")?;
            let committed_hash = hash_stable(&mut original, &initial, max)
                .context("write target changed while committing")?;
            anyhow::ensure!(
                committed_hash == actual,
                "write target contents changed while committing"
            );
            ensure_path_points_to(workspace, rel, &parent_stat, &replacement)?;
            Ok(())
        })();

        if let Err(error) = verify {
            rollback_exchange(parent, name, temporary.as_str(), &replacement);
            return Err(error);
        }
        // The exchange is the commit point. A concurrent permission change can
        // prevent cleanup, but must not turn an already committed save into an
        // error that the caller may retry.
        let _ = rustix::fs::unlinkat(parent, temporary.as_str(), AtFlags::empty());
        Ok(ConditionalWrite::Written)
    })
}

fn open_regular_at_for_write(
    parent: &OwnedFd,
    name: &str,
    require_nodev: bool,
) -> anyhow::Result<(OwnedFd, Stat)> {
    #[cfg(target_os = "macos")]
    return open_regular_at_darwin(parent, name, require_nodev);
    #[cfg(not(target_os = "macos"))]
    {
        let _ = require_nodev;
        open_regular_at(parent, name)
    }
}

fn hash_stable(file: &mut std::fs::File, initial: &Stat, max: usize) -> anyhow::Result<String> {
    anyhow::ensure!(
        initial.st_size >= 0 && initial.st_size as u64 <= max as u64,
        "write comparison target is too large (maximum {max} bytes)"
    );
    ensure_dense(file, initial)?;
    file.seek(std::io::SeekFrom::Start(0))?;
    let sentinel = u64::try_from(max)
        .ok()
        .and_then(|max| max.checked_add(1))
        .context("write comparison limit is too large")?;
    let mut reader = (&mut *file).take(sentinel);
    let mut digest = Sha256::new();
    let mut total = 0_usize;
    let mut chunk = [0_u8; 64 << 10];
    loop {
        let read = reader.read(&mut chunk)?;
        if read == 0 {
            break;
        }
        total = total
            .checked_add(read)
            .context("write comparison size overflow")?;
        digest.update(&chunk[..read]);
    }
    anyhow::ensure!(
        total <= max,
        "write comparison target grew too large while reading (maximum {max} bytes)"
    );
    anyhow::ensure!(
        total as u64 == initial.st_size as u64,
        "write comparison target changed size while reading"
    );
    let final_stat = rustix::fs::fstat(&*file)?;
    same_file(initial, &final_stat)?;
    anyhow::ensure!(
        final_stat.st_size == initial.st_size,
        "write comparison target changed size while reading"
    );
    ensure_dense(file, &final_stat)?;
    Ok(data_encoding::HEXLOWER.encode(&digest.finalize()))
}

fn ensure_dense(file: &std::fs::File, stat: &Stat) -> anyhow::Result<()> {
    if stat.st_size == 0 {
        return Ok(());
    }
    let data = match rustix::fs::seek(file, rustix::fs::SeekFrom::Data(0)) {
        Ok(data) => data,
        Err(rustix::io::Errno::NXIO) => anyhow::bail!("write comparison target is sparse"),
        Err(error) => {
            return Err(error).context("checking write comparison target allocation");
        }
    };
    let hole = rustix::fs::seek(file, rustix::fs::SeekFrom::Hole(0))
        .context("checking write comparison target allocation")?;
    anyhow::ensure!(
        data == 0 && hole >= stat.st_size as u64,
        "write comparison target is sparse"
    );
    Ok(())
}

fn create_write_temporary(
    parent: &OwnedFd,
    original: &Stat,
    data: &[u8],
) -> anyhow::Result<(String, Stat)> {
    static IDS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    for _ in 0..128 {
        let id = IDS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let name = format!(".anastro-save-{}-{id}.tmp", std::process::id());
        let fd = match rustix::fs::openat(
            parent,
            name.as_str(),
            OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::CLOEXEC | OFlags::NOFOLLOW,
            Mode::from_bits_truncate((original.st_mode as u32 & 0o7777) as _),
        ) {
            Ok(fd) => fd,
            Err(rustix::io::Errno::EXIST) => continue,
            Err(error) => return Err(error).context("creating a temporary saved file"),
        };
        let result: anyhow::Result<Stat> = (|| {
            let mut file = std::fs::File::from(fd);
            file.write_all(data)?;
            rustix::fs::fchmod(
                &file,
                Mode::from_bits_truncate((original.st_mode as u32 & 0o7777) as _),
            )?;
            Ok(rustix::fs::fstat(&file)?)
        })();
        match result {
            Ok(stat) => return Ok((name, stat)),
            Err(error) => {
                let _ = rustix::fs::unlinkat(parent, name.as_str(), AtFlags::empty());
                return Err(error).context("writing a temporary saved file");
            }
        }
    }
    anyhow::bail!("cannot allocate a unique temporary saved-file name")
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn exchange(parent: &OwnedFd, left: &str, right: &str) -> anyhow::Result<()> {
    rustix::fs::renameat_with(
        parent,
        left,
        parent,
        right,
        rustix::fs::RenameFlags::EXCHANGE,
    )?;
    Ok(())
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn exchange(_parent: &OwnedFd, _left: &str, _right: &str) -> anyhow::Result<()> {
    anyhow::bail!("atomic conditional writes are unsupported on this operating system")
}

fn ensure_path_points_to(
    workspace: &Path,
    rel: &str,
    expected_parent: &Stat,
    expected_target: &Stat,
) -> anyhow::Result<()> {
    with_secret_parent(workspace, rel, false, |parent, name| {
        same_object(expected_parent, &rustix::fs::fstat(parent)?)
            .context("write target parent changed while committing")?;
        let target = rustix::fs::statat(parent, name, AtFlags::SYMLINK_NOFOLLOW)?;
        same_file(expected_target, &target).context("write target path changed while committing")
    })
}

fn rollback_exchange(parent: &OwnedFd, name: &str, temporary: &str, replacement: &Stat) {
    let target_is_replacement = rustix::fs::statat(parent, name, AtFlags::SYMLINK_NOFOLLOW)
        .is_ok_and(|stat| same_file(replacement, &stat).is_ok());
    if target_is_replacement {
        let _ = exchange(parent, name, temporary);
    }
    let _ = rustix::fs::unlinkat(parent, temporary, AtFlags::empty());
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
            && same_object(expected, actual).is_ok(),
        "workspace input changed while opening"
    );
    Ok(())
}

fn same_object(expected: &Stat, actual: &Stat) -> anyhow::Result<()> {
    anyhow::ensure!(
        actual.st_dev == expected.st_dev && actual.st_ino == expected.st_ino,
        "filesystem object changed"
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

    #[test]
    fn conditional_write_rejects_special_files_and_repeated_fifos_without_blocking() {
        use std::os::unix::net::UnixListener;
        use std::time::{Duration, Instant};

        let workspace = tempfile::tempdir().unwrap();
        assert!(
            std::process::Command::new("/usr/bin/mkfifo")
                .arg(workspace.path().join("fifo"))
                .status()
                .unwrap()
                .success()
        );
        let _socket = UnixListener::bind(workspace.path().join("socket")).unwrap();
        std::fs::create_dir(workspace.path().join("directory")).unwrap();
        std::fs::write(workspace.path().join("regular"), b"old").unwrap();
        std::os::unix::fs::symlink("regular", workspace.path().join("symlink")).unwrap();

        let started = Instant::now();
        for _ in 0..100 {
            let error = write_file_if_hash_for_test(
                workspace.path(),
                "fifo",
                "irrelevant",
                b"new",
                1024,
                || {},
                || {},
            )
            .unwrap_err();
            assert!(
                error.to_string().contains("isn't a regular file"),
                "{error}"
            );
        }
        assert!(started.elapsed() < Duration::from_secs(2));

        for name in ["socket", "directory", "symlink"] {
            assert!(
                write_file_if_hash_for_test(
                    workspace.path(),
                    name,
                    "irrelevant",
                    b"new",
                    1024,
                    || {},
                    || {},
                )
                .is_err(),
                "{name}"
            );
        }

        let error = write_file_if_hash_for_test(
            Path::new("/dev"),
            "null",
            "irrelevant",
            b"new",
            1024,
            || {},
            || {},
        )
        .unwrap_err();
        assert!(
            error.to_string().contains("isn't a regular file"),
            "{error}"
        );
    }

    #[test]
    fn conditional_write_enforces_boundary_and_rejects_sparse_files() {
        let workspace = tempfile::tempdir().unwrap();
        assert_eq!(WRITE_HASH_MAX, 64 << 20);
        let boundary = vec![b'x'; WRITE_HASH_MAX];
        std::fs::write(workspace.path().join("boundary"), &boundary).unwrap();
        assert_eq!(
            write_file_if_hash_for_test(
                workspace.path(),
                "boundary",
                &crate::files::sha256_hex(&boundary),
                b"new",
                WRITE_HASH_MAX,
                || {},
                || {},
            )
            .unwrap(),
            ConditionalWrite::Written
        );
        assert_eq!(
            std::fs::read(workspace.path().join("boundary")).unwrap(),
            b"new"
        );

        let oversized = std::fs::File::create(workspace.path().join("oversized")).unwrap();
        oversized.set_len(WRITE_HASH_MAX as u64 + 1).unwrap();
        let error = write_file_if_hash_for_test(
            workspace.path(),
            "oversized",
            "irrelevant",
            b"new",
            WRITE_HASH_MAX,
            || {},
            || {},
        )
        .unwrap_err();
        assert_eq!(
            error.to_string(),
            format!(
                "write comparison target is too large (maximum {} bytes)",
                WRITE_HASH_MAX
            )
        );

        let sparse = std::fs::File::create(workspace.path().join("sparse")).unwrap();
        sparse.set_len(1024).unwrap();
        let error = write_file_if_hash_for_test(
            workspace.path(),
            "sparse",
            "irrelevant",
            b"new",
            1024,
            || {},
            || {},
        )
        .unwrap_err();
        assert_eq!(error.to_string(), "write comparison target is sparse");
    }

    #[test]
    fn conditional_write_rolls_back_final_and_parent_replacement() {
        let workspace = tempfile::tempdir().unwrap();
        let parent = workspace.path().join("parent");
        std::fs::create_dir(&parent).unwrap();
        std::fs::write(parent.join("input"), b"original").unwrap();
        let expected = crate::files::sha256_hex(b"original");

        let error = write_file_if_hash_for_test(
            workspace.path(),
            "parent/input",
            &expected,
            b"ours",
            1024,
            || {
                std::fs::rename(parent.join("input"), parent.join("moved")).unwrap();
                std::fs::write(parent.join("input"), b"replacement").unwrap();
            },
            || {},
        )
        .unwrap_err();
        assert!(
            error
                .to_string()
                .contains("changed before the atomic exchange"),
            "{error}"
        );
        assert_eq!(std::fs::read(parent.join("input")).unwrap(), b"replacement");
        assert_eq!(std::fs::read(parent.join("moved")).unwrap(), b"original");

        std::fs::write(parent.join("input"), b"original").unwrap();
        let error = write_file_if_hash_for_test(
            workspace.path(),
            "parent/input",
            &expected,
            b"ours",
            1024,
            || {
                std::fs::rename(&parent, workspace.path().join("old-parent")).unwrap();
                std::fs::create_dir(&parent).unwrap();
                std::fs::write(parent.join("input"), b"replacement").unwrap();
            },
            || {},
        )
        .unwrap_err();
        assert!(error.to_string().contains("parent changed"), "{error}");
        assert_eq!(std::fs::read(parent.join("input")).unwrap(), b"replacement");
        assert_eq!(
            std::fs::read(workspace.path().join("old-parent/input")).unwrap(),
            b"original"
        );
    }

    #[test]
    fn conditional_write_rejects_growth_and_truncation_at_commit() {
        for (name, original, mutate) in [
            ("growth", b"old".as_slice(), b"old-extra".as_slice()),
            ("truncation", b"original".as_slice(), b"cut".as_slice()),
        ] {
            let workspace = tempfile::tempdir().unwrap();
            let input = workspace.path().join("input");
            let alias = workspace.path().join("alias");
            std::fs::write(&input, original).unwrap();
            std::fs::hard_link(&input, &alias).unwrap();
            let expected = crate::files::sha256_hex(original);
            let error = write_file_if_hash_for_test(
                workspace.path(),
                "input",
                &expected,
                b"ours",
                1024,
                || {},
                || std::fs::write(&alias, mutate).unwrap(),
            )
            .unwrap_err();
            assert!(
                error.to_string().contains("changed while committing"),
                "{name}: {error}"
            );
            assert_eq!(std::fs::read(&input).unwrap(), mutate, "{name}");
        }
    }

    #[test]
    fn conditional_write_does_not_overwrite_a_post_exchange_replacement() {
        let workspace = tempfile::tempdir().unwrap();
        let input = workspace.path().join("input");
        let moved = workspace.path().join("moved");
        std::fs::write(&input, b"original").unwrap();
        let expected = crate::files::sha256_hex(b"original");
        let error = write_file_if_hash_for_test(
            workspace.path(),
            "input",
            &expected,
            b"ours",
            1024,
            || {},
            || {
                std::fs::rename(&input, &moved).unwrap();
                std::fs::write(&input, b"replacement").unwrap();
            },
        )
        .unwrap_err();
        assert!(error.to_string().contains("path changed"), "{error}");
        assert_eq!(std::fs::read(&input).unwrap(), b"replacement");
        assert_eq!(std::fs::read(&moved).unwrap(), b"ours");
    }
}
