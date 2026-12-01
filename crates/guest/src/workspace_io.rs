use std::io::{self, Read, Seek, Write};
#[cfg(target_os = "macos")]
use std::os::fd::AsRawFd;
use std::os::fd::OwnedFd;
#[cfg(any(test, feature = "test-fixtures", target_os = "macos"))]
use std::path::Path;

use anyhow::Context;
use rustix::fs::{AtFlags, FileType, Mode, OFlags, Stat};
use sha2::{Digest, Sha256};

use crate::workspace_root::WorkspaceRoot;

/// The unprivileged account that owns files created by the privileged agent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WorkspaceOwner {
    pub uid: u32,
    pub gid: u32,
}

/// A file secret, inside the workspace, with its mode from the start.
pub fn write_file(
    workspace: &WorkspaceRoot,
    rel: &str,
    mode: u32,
    value: &str,
) -> anyhow::Result<()> {
    write_file_owned(workspace, rel, mode, value, None)
}

pub fn write_file_owned(
    workspace: &WorkspaceRoot,
    rel: &str,
    mode: u32,
    value: &str,
    owner: Option<WorkspaceOwner>,
) -> anyhow::Result<()> {
    with_secret_parent(workspace, rel, true, owner, |parent, name| {
        write_file_at(parent, name, mode, value, owner)
    })
}

/// Remove a file secret without resolving any part of its recorded path through
/// a symlink.
pub fn remove_file(workspace: &WorkspaceRoot, rel: &str) -> anyhow::Result<()> {
    with_secret_parent(workspace, rel, false, None, remove_file_at)
}

/// Open each parent from the descriptor for the one before it. Once opened, a
/// directory remains the operation's parent even if the machine renames it and
/// puts a symlink in its old place.
fn with_secret_parent<T>(
    workspace: &WorkspaceRoot,
    rel: &str,
    create: bool,
    owner: Option<WorkspaceOwner>,
    operation: impl FnOnce(&std::os::fd::OwnedFd, &str) -> anyhow::Result<T>,
) -> anyhow::Result<T> {
    use anyhow::Context;
    use rustix::fs::Mode;

    let parts: Vec<_> = rel.split('/').collect();
    anyhow::ensure!(
        !rel.starts_with('/')
            && parts
                .iter()
                .all(|part| !part.is_empty() && *part != "." && *part != ".."),
        "{rel:?} isn't inside the workspace"
    );
    let (&name, parents) = parts.split_last().expect("a valid path has a file name");

    let mut parent = workspace.duplicate()?;
    for component in parents {
        match open_directory_component(workspace, &parent, component) {
            Ok(next) => parent = next,
            Err(e)
                if create
                    && e.downcast_ref::<rustix::io::Errno>() == Some(&rustix::io::Errno::NOENT) =>
            {
                let created = match rustix::fs::mkdirat(&parent, *component, Mode::from(0o777)) {
                    Ok(()) => true,
                    // The machine may have created the entry after openat.
                    Err(e) if e == rustix::io::Errno::EXIST => false,
                    Err(e) => return Err(e).context("creating a secret file directory"),
                };
                parent = open_directory_component(workspace, &parent, component)
                    .context("opening a newly created secret file directory")?;
                if created {
                    set_owner(&parent, owner)?;
                }
            }
            Err(e) => return Err(e).context("opening a secret file directory"),
        }
    }
    operation(&parent, name)
}

#[cfg(target_os = "linux")]
fn open_directory_component(
    _workspace: &WorkspaceRoot,
    parent: &OwnedFd,
    component: &str,
) -> anyhow::Result<OwnedFd> {
    use rustix::fs::ResolveFlags;

    rustix::fs::openat2(
        parent,
        component,
        OFlags::PATH | OFlags::DIRECTORY | OFlags::CLOEXEC | OFlags::NOFOLLOW,
        Mode::empty(),
        ResolveFlags::BENEATH | ResolveFlags::NO_XDEV | ResolveFlags::NO_SYMLINKS,
    )
    .context("opening a workspace directory")
}

#[cfg(not(target_os = "linux"))]
fn open_directory_component(
    workspace: &WorkspaceRoot,
    parent: &OwnedFd,
    component: &str,
) -> anyhow::Result<OwnedFd> {
    let fd = rustix::fs::openat(
        parent,
        component,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC | OFlags::NOFOLLOW | OFlags::NONBLOCK,
        Mode::empty(),
    )
    .context("opening a workspace directory")?;
    workspace.attest_descriptor(&fd)?;
    Ok(fd)
}

/// Atomically put a new regular file at `name`. `renameat` replaces the final
/// directory entry itself, so a symlink there is never followed.
fn write_file_at(
    parent: &std::os::fd::OwnedFd,
    name: &str,
    mode: u32,
    value: &str,
    owner: Option<WorkspaceOwner>,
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
        set_owner(&fd, owner).context("setting a secret file's owner")?;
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
pub fn read_file(workspace: &WorkspaceRoot, rel: &str, max: usize) -> anyhow::Result<Vec<u8>> {
    with_secret_parent(workspace, rel, false, None, |parent, name| {
        let (fd, stat) = open_regular_at(workspace, parent, name)?;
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

/// Atomically replace or create an editor-written regular file. Every lookup
/// and mutation after opening `workspace` is relative to pinned directory
/// descriptors. Symlinks and nested mounts are rejected rather than resolved.
pub fn write_file_unconditionally(
    workspace: &WorkspaceRoot,
    rel: &str,
    data: &[u8],
) -> anyhow::Result<()> {
    write_file_unconditionally_owned(workspace, rel, data, None)
}

pub fn write_file_unconditionally_owned(
    workspace: &WorkspaceRoot,
    rel: &str,
    data: &[u8],
    owner: Option<WorkspaceOwner>,
) -> anyhow::Result<()> {
    write_file_unconditionally_inner(workspace, rel, data, owner, || {}, || {})
}

#[cfg(feature = "test-fixtures")]
#[doc(hidden)]
pub fn write_file_unconditionally_on_fixture(
    workspace: &Path,
    rel: &str,
    data: &[u8],
) -> anyhow::Result<()> {
    write_file_unconditionally(&WorkspaceRoot::open_fixture(workspace)?, rel, data)
}

#[cfg(test)]
fn write_file_unconditionally_for_test(
    workspace: &Path,
    rel: &str,
    data: &[u8],
    after_lookup: impl FnOnce(),
    after_commit: impl FnOnce(),
) -> anyhow::Result<()> {
    let workspace = WorkspaceRoot::open_fixture(workspace)?;
    write_file_unconditionally_inner(&workspace, rel, data, None, after_lookup, after_commit)
}

fn write_file_unconditionally_inner<AfterLookup: FnOnce(), AfterCommit: FnOnce()>(
    workspace: &WorkspaceRoot,
    rel: &str,
    data: &[u8],
    owner: Option<WorkspaceOwner>,
    after_lookup: AfterLookup,
    after_commit: AfterCommit,
) -> anyhow::Result<()> {
    let workspace_fd = workspace.duplicate()?;
    let (parent, name) = open_parent_beneath(workspace, &workspace_fd, rel)?;
    let parent_stat = rustix::fs::fstat(&parent)?;
    let initial = match stat_regular_at(workspace, &parent, &name, rel) {
        Ok(stat) => Some(stat),
        Err(error)
            if error.downcast_ref::<rustix::io::Errno>() == Some(&rustix::io::Errno::NOENT) =>
        {
            None
        }
        Err(error) => return Err(error),
    };

    after_lookup();
    let mode = initial.as_ref().map_or(0o666, permission_mode);
    let replacement_owner = owner.map(|default| {
        initial.as_ref().map_or(default, |stat| WorkspaceOwner {
            uid: stat.st_uid,
            gid: stat.st_gid,
        })
    });
    let (temporary, replacement) =
        create_editor_temporary(&parent, mode, initial.is_some(), data, replacement_owner)?;

    let commit = if initial.is_some() {
        exchange(&parent, temporary.as_str(), &name)
            .context("atomically replacing the editor write target")
    } else {
        create_without_replacing(&parent, temporary.as_str(), &name)
            .context("atomically creating the editor write target")
    };
    if let Err(error) = commit {
        unlink_if_same(&parent, temporary.as_str(), &replacement);
        return Err(error);
    }

    after_commit();
    let verify = (|| {
        if let Some(initial) = &initial {
            let displaced =
                rustix::fs::statat(&parent, temporary.as_str(), AtFlags::SYMLINK_NOFOLLOW)?;
            same_file(initial, &displaced)
                .context("editor write target changed before the atomic replacement")?;
        }
        ensure_path_points_to_fd(workspace, &workspace_fd, rel, &parent_stat, &replacement)?;
        Ok(())
    })();

    if let Err(error) = verify {
        if initial.is_some() {
            rollback_editor_exchange(&parent, &name, temporary.as_str(), &replacement);
        } else {
            unlink_if_same(&parent, &name, &replacement);
        }
        return Err(error);
    }

    if let Some(initial) = &initial {
        unlink_if_same(&parent, temporary.as_str(), initial);
    }
    Ok(())
}

fn split_relative(rel: &str) -> anyhow::Result<(String, &str)> {
    let parts: Vec<_> = rel.split('/').collect();
    anyhow::ensure!(
        !rel.starts_with('/')
            && parts
                .iter()
                .all(|part| !part.is_empty() && *part != "." && *part != ".."),
        "{rel:?} isn't inside the workspace"
    );
    let (&name, parents) = parts.split_last().expect("a valid path has a file name");
    Ok((parents.join("/"), name))
}

fn open_parent_beneath(
    root: &WorkspaceRoot,
    workspace: &OwnedFd,
    rel: &str,
) -> anyhow::Result<(OwnedFd, String)> {
    let (parents, name) = split_relative(rel)?;
    let parent = open_directory_beneath(root, workspace, &parents)?;
    Ok((parent, name.to_owned()))
}

#[cfg(target_os = "linux")]
fn open_directory_beneath(
    _root: &WorkspaceRoot,
    workspace: &OwnedFd,
    rel: &str,
) -> anyhow::Result<OwnedFd> {
    use rustix::fs::ResolveFlags;

    if rel.is_empty() {
        return Ok(rustix::io::fcntl_dupfd_cloexec(workspace, 0)?);
    }
    let flags = OFlags::PATH | OFlags::DIRECTORY | OFlags::CLOEXEC | OFlags::NOFOLLOW;
    rustix::fs::openat2(
        workspace,
        rel,
        flags,
        Mode::empty(),
        ResolveFlags::BENEATH | ResolveFlags::NO_XDEV | ResolveFlags::NO_SYMLINKS,
    )
    .context("opening editor write parent beneath the workspace")
}

#[cfg(not(target_os = "linux"))]
fn open_directory_beneath(
    root: &WorkspaceRoot,
    workspace: &OwnedFd,
    rel: &str,
) -> anyhow::Result<OwnedFd> {
    let mut current = rustix::io::fcntl_dupfd_cloexec(workspace, 0)?;
    if rel.is_empty() {
        return Ok(current);
    }
    let flags =
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC | OFlags::NOFOLLOW | OFlags::NONBLOCK;
    for component in rel.split('/') {
        let next = rustix::fs::openat(&current, component, flags, Mode::empty())
            .context("opening editor write parent beneath the workspace")?;
        root.attest_descriptor(&next)?;
        current = next;
    }
    Ok(current)
}

fn stat_regular_at(
    _workspace: &WorkspaceRoot,
    parent: &OwnedFd,
    name: &str,
    rel: &str,
) -> anyhow::Result<Stat> {
    #[cfg(target_os = "linux")]
    {
        use rustix::fs::ResolveFlags;

        let observed = rustix::fs::statat(parent, name, AtFlags::SYMLINK_NOFOLLOW)?;
        ensure_editor_target_regular(&observed, rel)?;
        let pinned = rustix::fs::openat2(
            parent,
            name,
            OFlags::PATH | OFlags::CLOEXEC | OFlags::NOFOLLOW,
            Mode::empty(),
            ResolveFlags::BENEATH | ResolveFlags::NO_XDEV | ResolveFlags::NO_SYMLINKS,
        )?;
        let stat = rustix::fs::fstat(&pinned)?;
        same_file(&observed, &stat).context("editor write target changed during mode lookup")?;
        Ok(stat)
    }
    #[cfg(not(target_os = "linux"))]
    {
        const O_EVTONLY: u32 = 0x0000_8000;
        let pinned = rustix::fs::openat(
            parent,
            name,
            OFlags::from_bits_retain(O_EVTONLY)
                | OFlags::CLOEXEC
                | OFlags::NOFOLLOW
                | OFlags::NONBLOCK,
            Mode::empty(),
        )?;
        _workspace.attest_descriptor(&pinned)?;
        let stat = rustix::fs::fstat(&pinned)?;
        ensure_editor_target_regular(&stat, rel)?;
        Ok(stat)
    }
}

fn ensure_editor_target_regular(stat: &Stat, rel: &str) -> anyhow::Result<()> {
    let kind = FileType::from_raw_mode(stat.st_mode);
    if kind == FileType::Directory {
        return Err(
            io::Error::new(io::ErrorKind::InvalidInput, format!("{rel} is a directory")).into(),
        );
    }
    if kind == FileType::Symlink {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("editor writes do not follow the symlink at {rel}"),
        )
        .into());
    }
    anyhow::ensure!(
        kind == FileType::RegularFile,
        "write target isn't a regular file"
    );
    Ok(())
}

fn permission_mode(stat: &Stat) -> u32 {
    #[cfg(target_os = "linux")]
    {
        stat.st_mode & 0o7777
    }
    #[cfg(not(target_os = "linux"))]
    {
        stat.st_mode as u32 & 0o7777
    }
}

fn create_editor_temporary(
    parent: &OwnedFd,
    mode: u32,
    preserve_mode: bool,
    data: &[u8],
    owner: Option<WorkspaceOwner>,
) -> anyhow::Result<(String, Stat)> {
    static IDS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    for _ in 0..128 {
        let id = IDS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let name = format!(".anastro-editor-save-{}-{id}.tmp", std::process::id());
        let fd = match rustix::fs::openat(
            parent,
            name.as_str(),
            OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::CLOEXEC | OFlags::NOFOLLOW,
            Mode::from_bits_truncate(mode as _),
        ) {
            Ok(fd) => fd,
            Err(rustix::io::Errno::EXIST) => continue,
            Err(error) => return Err(error).context("creating a temporary editor file"),
        };
        let identity = rustix::fs::fstat(&fd).context("identifying a temporary editor file")?;
        let result: anyhow::Result<Stat> = (|| {
            set_owner(&fd, owner).context("setting an editor file's owner")?;
            let mut file = std::fs::File::from(fd);
            file.write_all(data)?;
            if preserve_mode {
                rustix::fs::fchmod(&file, Mode::from_bits_truncate(mode as _))?;
            }
            file.sync_all().context("syncing a temporary editor file")?;
            Ok(rustix::fs::fstat(&file)?)
        })();
        match result {
            Ok(stat) => return Ok((name, stat)),
            Err(error) => {
                unlink_if_same(parent, name.as_str(), &identity);
                return Err(error).context("writing a temporary editor file");
            }
        }
    }
    anyhow::bail!("cannot allocate a unique temporary editor-file name")
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn create_without_replacing(parent: &OwnedFd, temporary: &str, name: &str) -> anyhow::Result<()> {
    rustix::fs::renameat_with(
        parent,
        temporary,
        parent,
        name,
        rustix::fs::RenameFlags::NOREPLACE,
    )?;
    Ok(())
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn create_without_replacing(
    _parent: &OwnedFd,
    _temporary: &str,
    _name: &str,
) -> anyhow::Result<()> {
    anyhow::bail!("atomic editor file creation is unsupported on this operating system")
}

fn ensure_path_points_to_fd(
    root: &WorkspaceRoot,
    workspace: &OwnedFd,
    rel: &str,
    expected_parent: &Stat,
    expected_target: &Stat,
) -> anyhow::Result<()> {
    let (parent, name) = open_parent_beneath(root, workspace, rel)?;
    same_object(expected_parent, &rustix::fs::fstat(&parent)?)
        .context("editor write target parent changed while committing")?;
    let target = rustix::fs::statat(&parent, name, AtFlags::SYMLINK_NOFOLLOW)?;
    same_file(expected_target, &target).context("editor write target path changed while committing")
}

fn unlink_if_same(parent: &OwnedFd, name: &str, expected: &Stat) {
    if rustix::fs::statat(parent, name, AtFlags::SYMLINK_NOFOLLOW)
        .is_ok_and(|stat| same_file(expected, &stat).is_ok())
    {
        let _ = rustix::fs::unlinkat(parent, name, AtFlags::empty());
    }
}

fn rollback_editor_exchange(parent: &OwnedFd, name: &str, temporary: &str, replacement: &Stat) {
    let target_is_replacement = rustix::fs::statat(parent, name, AtFlags::SYMLINK_NOFOLLOW)
        .is_ok_and(|stat| same_file(replacement, &stat).is_ok());
    if target_is_replacement && exchange(parent, name, temporary).is_ok() {
        unlink_if_same(parent, temporary, replacement);
    }
}

/// Atomically replace a regular file only if its stable contents have the
/// expected hash. The directory walk, compared file, and commit point all use
/// pinned descriptors. An atomic exchange makes the object displaced at the
/// commit point available for a second identity and content check.
pub fn write_file_if_hash(
    workspace: &WorkspaceRoot,
    rel: &str,
    expected: &str,
    data: &[u8],
) -> anyhow::Result<ConditionalWrite> {
    write_file_if_hash_owned(workspace, rel, expected, data, None)
}

pub fn write_file_if_hash_owned(
    workspace: &WorkspaceRoot,
    rel: &str,
    expected: &str,
    data: &[u8],
    owner: Option<WorkspaceOwner>,
) -> anyhow::Result<ConditionalWrite> {
    write_file_if_hash_inner(
        workspace,
        rel,
        expected,
        data,
        ConditionalWriteOptions {
            max: WRITE_HASH_MAX,
            owner,
            after_hash: || {},
            after_exchange: || {},
        },
    )
}

#[cfg(feature = "test-fixtures")]
#[doc(hidden)]
pub fn write_file_if_hash_on_fixture(
    workspace: &Path,
    rel: &str,
    expected: &str,
    data: &[u8],
) -> anyhow::Result<ConditionalWrite> {
    write_file_if_hash_inner(
        &WorkspaceRoot::open_fixture(workspace)?,
        rel,
        expected,
        data,
        ConditionalWriteOptions {
            max: WRITE_HASH_MAX,
            owner: None,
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
    let workspace = WorkspaceRoot::open_fixture(workspace)?;
    write_file_if_hash_inner(
        &workspace,
        rel,
        expected,
        data,
        ConditionalWriteOptions {
            max,
            owner: None,
            after_hash,
            after_exchange,
        },
    )
}

#[cfg(test)]
pub(crate) fn write_file_if_hash_with_root_for_test(
    workspace: &WorkspaceRoot,
    rel: &str,
    expected: &str,
    data: &[u8],
    max: usize,
) -> anyhow::Result<ConditionalWrite> {
    write_file_if_hash_inner(
        workspace,
        rel,
        expected,
        data,
        ConditionalWriteOptions {
            max,
            owner: None,
            after_hash: || {},
            after_exchange: || {},
        },
    )
}

struct ConditionalWriteOptions<AfterHash, AfterExchange> {
    max: usize,
    owner: Option<WorkspaceOwner>,
    after_hash: AfterHash,
    after_exchange: AfterExchange,
}

fn write_file_if_hash_inner<AfterHash: FnOnce(), AfterExchange: FnOnce()>(
    workspace: &WorkspaceRoot,
    rel: &str,
    expected: &str,
    data: &[u8],
    options: ConditionalWriteOptions<AfterHash, AfterExchange>,
) -> anyhow::Result<ConditionalWrite> {
    let ConditionalWriteOptions {
        max,
        owner,
        after_hash,
        after_exchange,
    } = options;
    with_secret_parent(workspace, rel, false, None, |parent, name| {
        let parent_stat = rustix::fs::fstat(parent)?;
        let (fd, initial) = match open_regular_at_for_write(workspace, parent, name) {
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
        let replacement_owner = owner.map(|_| WorkspaceOwner {
            uid: initial.st_uid,
            gid: initial.st_gid,
        });
        let (temporary, replacement) =
            create_write_temporary(parent, &initial, data, replacement_owner)?;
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
    workspace: &WorkspaceRoot,
    parent: &OwnedFd,
    name: &str,
) -> anyhow::Result<(OwnedFd, Stat)> {
    #[cfg(target_os = "macos")]
    return open_regular_at_darwin(workspace, parent, name);
    #[cfg(not(target_os = "macos"))]
    {
        open_regular_at(workspace, parent, name)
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
    owner: Option<WorkspaceOwner>,
) -> anyhow::Result<(String, Stat)> {
    static IDS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    for _ in 0..128 {
        let id = IDS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let name = format!(".anastro-save-{}-{id}.tmp", std::process::id());
        let fd = match rustix::fs::openat(
            parent,
            name.as_str(),
            OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::CLOEXEC | OFlags::NOFOLLOW,
            Mode::from_bits_truncate(permission_mode(original) as _),
        ) {
            Ok(fd) => fd,
            Err(rustix::io::Errno::EXIST) => continue,
            Err(error) => return Err(error).context("creating a temporary saved file"),
        };
        let result: anyhow::Result<Stat> = (|| {
            set_owner(&fd, owner).context("setting a saved file's owner")?;
            let mut file = std::fs::File::from(fd);
            file.write_all(data)?;
            rustix::fs::fchmod(
                &file,
                Mode::from_bits_truncate(permission_mode(original) as _),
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

fn set_owner(fd: &impl std::os::fd::AsFd, owner: Option<WorkspaceOwner>) -> anyhow::Result<()> {
    if let Some(owner) = owner {
        let (uid, gid) = (
            Some(rustix::fs::Uid::from_raw(owner.uid)),
            Some(rustix::fs::Gid::from_raw(owner.gid)),
        );
        // Directories are O_PATH descriptors on Linux, which fchown refuses.
        #[cfg(target_os = "linux")]
        rustix::fs::chownat(fd, "", uid, gid, AtFlags::EMPTY_PATH)?;
        #[cfg(not(target_os = "linux"))]
        rustix::fs::fchown(fd, uid, gid)?;
    }
    Ok(())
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
    workspace: &WorkspaceRoot,
    rel: &str,
    expected_parent: &Stat,
    expected_target: &Stat,
) -> anyhow::Result<()> {
    with_secret_parent(workspace, rel, false, None, |parent, name| {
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
    // The caller reserves `max` response bytes before this allocation. Keep
    // the Vec's capacity at that exact bound rather than letting read_to_end
    // grow it geometrically past the reservation. A stack byte detects a file
    // that grew after fstat without enlarging the response allocation.
    let mut file = std::fs::File::from(fd);
    let mut data = vec![0; max];
    let mut read = 0;
    while read < max {
        match file.read(&mut data[read..]) {
            Ok(0) => break,
            Ok(bytes) => read += bytes,
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error.into()),
        }
    }
    let mut sentinel = [0];
    let grew = loop {
        match file.read(&mut sentinel) {
            Ok(bytes) => break bytes != 0,
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error.into()),
        }
    };
    anyhow::ensure!(
        !grew,
        "workspace input grew too large while reading (maximum {max} bytes)"
    );
    data.truncate(read);
    Ok(data)
}

#[cfg(target_os = "linux")]
fn open_regular_at(
    _workspace: &WorkspaceRoot,
    parent: &OwnedFd,
    name: &str,
) -> anyhow::Result<(OwnedFd, Stat)> {
    use rustix::fs::ResolveFlags;

    let readable = rustix::fs::openat2(
        parent,
        name,
        OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW | OFlags::NONBLOCK,
        Mode::empty(),
        ResolveFlags::BENEATH | ResolveFlags::NO_XDEV | ResolveFlags::NO_SYMLINKS,
    )?;
    let stat = rustix::fs::fstat(&readable)?;
    ensure_regular(&stat)?;
    Ok((readable, stat))
}

#[cfg(target_os = "macos")]
fn open_regular_at(
    workspace: &WorkspaceRoot,
    parent: &OwnedFd,
    name: &str,
) -> anyhow::Result<(OwnedFd, Stat)> {
    open_regular_at_darwin(workspace, parent, name)
}

#[cfg(target_os = "macos")]
fn open_regular_at_darwin(
    workspace: &WorkspaceRoot,
    parent: &OwnedFd,
    name: &str,
) -> anyhow::Result<(OwnedFd, Stat)> {
    // Darwin has no O_PATH. Check the pinned parent mount before touching the
    // final entry. XNU's MNT_NODEV check then rejects a device node before its
    // driver open callback. O_EVTONLY takes a non-reading vnode reference and
    // O_NONBLOCK keeps FIFO lookup from waiting for a peer. /dev/fd reopens
    // that pinned vnode, not the mutable directory entry.
    const O_EVTONLY: u32 = 0x0000_8000;
    workspace.attest_descriptor(parent)?;
    let pinned = rustix::fs::openat(
        parent,
        name,
        OFlags::from_bits_retain(O_EVTONLY) | OFlags::CLOEXEC | OFlags::NOFOLLOW | OFlags::NONBLOCK,
        Mode::empty(),
    )?;
    let stat = rustix::fs::fstat(&pinned)?;
    ensure_regular(&stat)?;
    workspace.attest_descriptor(&pinned)?;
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
    let workspace = WorkspaceRoot::open_fixture(workspace)?;
    #[cfg(target_os = "macos")]
    return with_secret_parent(&workspace, rel, false, None, |parent, name| {
        let (fd, stat) = open_regular_at_darwin(&workspace, parent, name)?;
        read_bounded(fd, &stat, max)
    });
    #[cfg(not(target_os = "macos"))]
    read_file(&workspace, rel, max)
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn open_regular_at(
    _workspace: &WorkspaceRoot,
    parent: &OwnedFd,
    name: &str,
) -> anyhow::Result<(OwnedFd, Stat)> {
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

    fn fixture(path: &Path) -> WorkspaceRoot {
        WorkspaceRoot::open_fixture(path).unwrap()
    }

    fn write_file_unconditionally_for_fixture(
        path: &Path,
        rel: &str,
        data: &[u8],
    ) -> anyhow::Result<()> {
        write_file_unconditionally(&fixture(path), rel, data)
    }

    #[test]
    fn file_secrets_never_follow_symlinks_or_parent_traversal() {
        let root = std::env::temp_dir().join(format!("anastro-guest-io-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("workspace")).unwrap();
        std::fs::create_dir_all(root.join("outside")).unwrap();
        let ws = root.join("workspace");
        let workspace = fixture(&ws);
        std::fs::write(root.join("outside/secret"), "outside").unwrap();
        std::os::unix::fs::symlink(root.join("outside"), ws.join("linked")).unwrap();
        assert!(write_file(&workspace, "linked/secret", 0o600, "no").is_err());
        assert!(read_file(&workspace, "linked/secret", 1024).is_err());
        assert!(write_file(&workspace, "../outside/secret", 0o600, "no").is_err());
        std::os::unix::fs::symlink(root.join("outside/secret"), ws.join("secret")).unwrap();
        write_file(&workspace, "secret", 0o640, "inside").unwrap();
        #[cfg(not(target_os = "macos"))]
        assert_eq!(read_file(&workspace, "secret", 1024).unwrap(), b"inside");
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
        remove_file(&workspace, "secret").unwrap();
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn privileged_writer_assigns_the_workspace_owner_without_losing_atomicity() {
        use std::os::unix::fs::MetadataExt;

        let workspace = tempfile::tempdir().unwrap();
        let root = fixture(workspace.path());
        let owner = WorkspaceOwner {
            uid: rustix::process::getuid().as_raw(),
            gid: rustix::process::getgid().as_raw(),
        };

        write_file_owned(&root, "nested/secret", 0o600, "secret", Some(owner)).unwrap();
        write_file_unconditionally_owned(&root, "editor", b"first", Some(owner)).unwrap();
        std::fs::write(workspace.path().join("conditional"), b"old").unwrap();
        let existing = std::fs::symlink_metadata(workspace.path().join("conditional")).unwrap();
        assert_eq!(
            write_file_if_hash_owned(
                &root,
                "conditional",
                &crate::files::sha256_hex(b"old"),
                b"new",
                Some(owner),
            )
            .unwrap(),
            ConditionalWrite::Written
        );

        for relative in ["nested", "nested/secret", "editor"] {
            let metadata = std::fs::symlink_metadata(workspace.path().join(relative)).unwrap();
            assert_eq!((metadata.uid(), metadata.gid()), (owner.uid, owner.gid));
        }
        // A replaced file keeps its owner. BSDs give a new file its directory's
        // group, so that isn't necessarily the writer's.
        let replaced = std::fs::symlink_metadata(workspace.path().join("conditional")).unwrap();
        assert_eq!(
            (replaced.uid(), replaced.gid()),
            (existing.uid(), existing.gid())
        );
        assert_eq!(
            std::fs::read(workspace.path().join("editor")).unwrap(),
            b"first"
        );
        assert_eq!(
            std::fs::read(workspace.path().join("conditional")).unwrap(),
            b"new"
        );
        assert_eq!(std::fs::read_dir(workspace.path()).unwrap().count(), 3);
    }

    #[test]
    fn every_operation_stays_on_the_pinned_root_after_path_replacement() {
        let parent = tempfile::tempdir().unwrap();
        let workspace_path = parent.path().join("workspace");
        let original_path = parent.path().join("original-workspace");
        std::fs::create_dir_all(workspace_path.join("dir")).unwrap();
        std::fs::write(workspace_path.join("read"), b"original").unwrap();
        std::fs::write(workspace_path.join("remove"), b"original").unwrap();
        std::fs::write(workspace_path.join("conditional"), b"old").unwrap();
        std::fs::write(workspace_path.join("editor"), b"old").unwrap();
        let workspace = fixture(&workspace_path);

        std::fs::rename(&workspace_path, &original_path).unwrap();
        std::fs::create_dir_all(workspace_path.join("dir")).unwrap();
        for name in ["read", "remove", "conditional", "editor"] {
            std::fs::write(workspace_path.join(name), b"OUTSIDE").unwrap();
        }
        std::fs::write(workspace_path.join("dir/secret"), b"OUTSIDE").unwrap();

        assert_eq!(read_file(&workspace, "read", 64).unwrap(), b"original");
        write_file(&workspace, "dir/secret", 0o600, "pinned").unwrap();
        remove_file(&workspace, "remove").unwrap();
        write_file_unconditionally(&workspace, "editor", b"pinned").unwrap();
        assert_eq!(
            write_file_if_hash_with_root_for_test(
                &workspace,
                "conditional",
                &crate::files::sha256_hex(b"old"),
                b"pinned",
                64,
            )
            .unwrap(),
            ConditionalWrite::Written
        );

        assert_eq!(
            std::fs::read(original_path.join("dir/secret")).unwrap(),
            b"pinned"
        );
        assert!(!original_path.join("remove").exists());
        assert_eq!(
            std::fs::read(original_path.join("editor")).unwrap(),
            b"pinned"
        );
        assert_eq!(
            std::fs::read(original_path.join("conditional")).unwrap(),
            b"pinned"
        );
        for name in ["read", "remove", "conditional", "editor"] {
            assert_eq!(
                std::fs::read(workspace_path.join(name)).unwrap(),
                b"OUTSIDE"
            );
        }
        assert_eq!(
            std::fs::read(workspace_path.join("dir/secret")).unwrap(),
            b"OUTSIDE"
        );
    }

    #[test]
    fn bounded_reads_accept_the_limit_and_reject_the_sentinel_byte() {
        let workspace = tempfile::tempdir().unwrap();
        std::fs::write(workspace.path().join("input"), vec![b'x'; 1024]).unwrap();
        let exact = read_file_for_test(workspace.path(), "input", 1024).unwrap();
        assert_eq!(exact, vec![b'x'; 1024]);
        assert_eq!(exact.capacity(), 1024);
        std::fs::write(workspace.path().join("input"), b"small").unwrap();
        let small = read_file_for_test(workspace.path(), "input", 1024).unwrap();
        assert_eq!(small, b"small");
        assert_eq!(
            small.capacity(),
            1024,
            "the allocation matches the caller's response reservation"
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
        let root = fixture(workspace.path());
        with_secret_parent(&root, "input", false, None, |parent, name| {
            let (fd, stat) = open_regular_at(&root, parent, name)?;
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
            read_file(&fixture(Path::new("/dev")), "null", 1)
                .unwrap_err()
                .to_string(),
            "workspace input isn't a regular file"
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn darwin_pinned_read_survives_parent_and_final_replacement() {
        let root = tempfile::tempdir().unwrap();
        let workspace = root.path().join("workspace");
        std::fs::create_dir_all(workspace.join("parent")).unwrap();
        std::fs::write(workspace.join("parent/input"), b"original").unwrap();
        let root = fixture(&workspace);

        with_secret_parent(&root, "parent/input", false, None, |parent, name| {
            let (fd, stat) = open_regular_at_darwin(&root, parent, name)?;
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
        let root = fixture(workspace.path());
        with_secret_parent(&root, "input", false, None, |parent, name| {
            let (fd, _) = open_regular_at_darwin(&root, parent, name)?;
            let flags = rustix::io::fcntl_getfd(&fd)?;
            anyhow::ensure!(flags.contains(rustix::io::FdFlags::CLOEXEC));
            Ok(())
        })
        .unwrap();

        let filesystem = rustix::fs::statfs(workspace.path()).unwrap();
        if filesystem.f_flags as u32 & 0x10 == 0 {
            let error = WorkspaceRoot::open_production(workspace.path()).unwrap_err();
            assert!(
                error.to_string().contains("workspace mount is missing")
                    || error.to_string().contains("workspace filesystem"),
                "{error}"
            );
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn conditional_write_rejects_a_non_nodev_workspace() {
        let workspace = tempfile::tempdir().unwrap();
        let file = workspace.path().join("input");
        std::fs::write(&file, b"old").unwrap();

        let filesystem = rustix::fs::statfs(workspace.path()).unwrap();
        if filesystem.f_flags as u32 & 0x10 != 0 {
            eprintln!("skipping: the test temporary directory is mounted nodev");
            return;
        }

        let error = WorkspaceRoot::open_production(workspace.path()).unwrap_err();
        assert!(
            error.to_string().contains("workspace mount is missing")
                || error.to_string().contains("workspace filesystem"),
            "{error}"
        );
        assert_eq!(std::fs::read(&file).unwrap(), b"old");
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

    #[test]
    fn unconditional_write_preserves_mode_and_replaces_only_the_workspace_hardlink() {
        use std::os::unix::fs::PermissionsExt;

        let root = tempfile::tempdir().unwrap();
        let workspace = root.path().join("workspace");
        let outside = root.path().join("outside");
        std::fs::create_dir(&workspace).unwrap();
        std::fs::create_dir(&outside).unwrap();
        let outside_file = outside.join("file");
        let workspace_file = workspace.join("file");
        std::fs::write(&outside_file, b"OUTSIDE").unwrap();
        std::fs::set_permissions(&outside_file, std::fs::Permissions::from_mode(0o751)).unwrap();
        std::fs::hard_link(&outside_file, &workspace_file).unwrap();

        write_file_unconditionally_for_fixture(&workspace, "file", b"PWNED").unwrap();

        assert_eq!(std::fs::read(&outside_file).unwrap(), b"OUTSIDE");
        assert_eq!(std::fs::read(&workspace_file).unwrap(), b"PWNED");
        assert_eq!(
            std::fs::metadata(&workspace_file)
                .unwrap()
                .permissions()
                .mode()
                & 0o7777,
            0o751
        );
        assert_eq!(std::fs::read_dir(&workspace).unwrap().count(), 1);
    }

    #[test]
    fn unconditional_write_parent_swap_rolls_back_without_touching_outside() {
        let root = tempfile::tempdir().unwrap();
        let workspace = root.path().join("workspace");
        let parent = workspace.join("parent");
        let parked = workspace.join("parked-parent");
        let outside = root.path().join("outside");
        std::fs::create_dir_all(&parent).unwrap();
        std::fs::create_dir(&outside).unwrap();
        std::fs::write(parent.join("file"), b"ORIGINAL").unwrap();
        std::fs::write(outside.join("file"), b"OUTSIDE").unwrap();

        let error = write_file_unconditionally_for_test(
            &workspace,
            "parent/file",
            b"PWNED",
            || {
                std::fs::rename(&parent, &parked).unwrap();
                std::os::unix::fs::symlink(&outside, &parent).unwrap();
            },
            || {},
        )
        .unwrap_err();

        assert!(
            error.to_string().contains("workspace")
                || error.to_string().contains("parent")
                || error.downcast_ref::<rustix::io::Errno>().is_some(),
            "{error:#}"
        );
        assert_eq!(std::fs::read(outside.join("file")).unwrap(), b"OUTSIDE");
        assert_eq!(std::fs::read(parked.join("file")).unwrap(), b"ORIGINAL");
        assert_eq!(std::fs::read_dir(&parked).unwrap().count(), 1);
    }

    #[test]
    fn unconditional_write_missing_target_swap_fails_without_touching_outside() {
        let root = tempfile::tempdir().unwrap();
        let workspace = root.path().join("workspace");
        let outside = root.path().join("outside");
        std::fs::create_dir(&workspace).unwrap();
        std::fs::create_dir(&outside).unwrap();
        std::fs::write(outside.join("file"), b"OUTSIDE").unwrap();

        let error = write_file_unconditionally_for_test(
            &workspace,
            "file",
            b"PWNED",
            || std::os::unix::fs::symlink(outside.join("file"), workspace.join("file")).unwrap(),
            || {},
        )
        .unwrap_err();

        assert!(
            error.downcast_ref::<rustix::io::Errno>().is_some(),
            "{error:#}"
        );
        assert_eq!(std::fs::read(outside.join("file")).unwrap(), b"OUTSIDE");
        assert!(
            std::fs::symlink_metadata(workspace.join("file"))
                .unwrap()
                .is_symlink()
        );
        assert_eq!(std::fs::read_dir(&workspace).unwrap().count(), 1);
    }

    #[test]
    fn unconditional_write_rejects_special_files_without_blocking() {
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
        std::fs::write(workspace.path().join("regular"), b"original").unwrap();
        std::os::unix::fs::symlink("regular", workspace.path().join("symlink")).unwrap();

        let started = Instant::now();
        for _ in 0..100 {
            assert!(
                write_file_unconditionally_for_fixture(workspace.path(), "fifo", b"PWNED").is_err()
            );
        }
        for name in ["socket", "directory", "symlink"] {
            assert!(
                write_file_unconditionally_for_fixture(workspace.path(), name, b"PWNED").is_err(),
                "{name}"
            );
        }
        assert!(
            write_file_unconditionally_for_fixture(Path::new("/dev"), "null", b"PWNED").is_err()
        );
        assert!(started.elapsed() < Duration::from_secs(2));
        assert_eq!(
            std::fs::read(workspace.path().join("regular")).unwrap(),
            b"original"
        );
    }

    #[test]
    fn unconditional_write_does_not_overwrite_a_post_exchange_substitution() {
        let root = tempfile::tempdir().unwrap();
        let workspace = root.path().join("workspace");
        let outside = root.path().join("outside");
        let input = workspace.join("input");
        let moved = workspace.join("moved");
        std::fs::create_dir(&workspace).unwrap();
        std::fs::create_dir(&outside).unwrap();
        std::fs::write(&input, b"ORIGINAL").unwrap();
        std::fs::write(outside.join("input"), b"OUTSIDE").unwrap();

        let error = write_file_unconditionally_for_test(
            &workspace,
            "input",
            b"PWNED",
            || {},
            || {
                std::fs::rename(&input, &moved).unwrap();
                std::os::unix::fs::symlink(outside.join("input"), &input).unwrap();
            },
        )
        .unwrap_err();

        assert!(error.to_string().contains("path changed"), "{error:#}");
        assert_eq!(std::fs::read(outside.join("input")).unwrap(), b"OUTSIDE");
        assert_eq!(std::fs::read(&moved).unwrap(), b"PWNED");
        assert!(std::fs::symlink_metadata(&input).unwrap().is_symlink());
        let recovered_original = std::fs::read_dir(&workspace)
            .unwrap()
            .filter_map(Result::ok)
            .find(|entry| {
                entry
                    .file_name()
                    .to_string_lossy()
                    .starts_with(".anastro-editor-save-")
            })
            .expect("the displaced original is retained when rollback is unsafe");
        assert_eq!(
            std::fs::read(recovered_original.path()).unwrap(),
            b"ORIGINAL"
        );
    }

    #[test]
    fn unconditional_write_parent_symlink_swap_stress_never_changes_outside() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, Ordering};

        let root = tempfile::tempdir().unwrap();
        let workspace = root.path().join("workspace");
        let parent = workspace.join("parent");
        let parked = workspace.join("parked-parent");
        let outside = root.path().join("outside");
        std::fs::create_dir_all(&parent).unwrap();
        std::fs::create_dir(&outside).unwrap();
        std::fs::write(parent.join("file"), b"ORIGINAL").unwrap();
        std::fs::write(outside.join("file"), b"OUTSIDE").unwrap();

        let stop = Arc::new(AtomicBool::new(false));
        let attacker_stop = Arc::clone(&stop);
        let attacker_parent = parent.clone();
        let attacker_parked = parked.clone();
        let attacker_outside = outside.clone();
        let attacker = std::thread::spawn(move || {
            while !attacker_stop.load(Ordering::Relaxed) {
                if std::fs::rename(&attacker_parent, &attacker_parked).is_err() {
                    std::thread::yield_now();
                    continue;
                }
                if std::os::unix::fs::symlink(&attacker_outside, &attacker_parent).is_ok() {
                    std::thread::yield_now();
                    let _ = std::fs::remove_file(&attacker_parent);
                }
                let _ = std::fs::rename(&attacker_parked, &attacker_parent);
            }
            if std::fs::symlink_metadata(&attacker_parent).is_ok_and(|meta| meta.is_symlink()) {
                let _ = std::fs::remove_file(&attacker_parent);
            }
            if attacker_parked.exists() && !attacker_parent.exists() {
                std::fs::rename(&attacker_parked, &attacker_parent).unwrap();
            }
        });

        for _ in 0..4096 {
            let _ = write_file_unconditionally_for_fixture(&workspace, "parent/file", b"PWNED");
        }
        stop.store(true, Ordering::Relaxed);
        attacker.join().unwrap();

        assert_eq!(std::fs::read(outside.join("file")).unwrap(), b"OUTSIDE");
        let real_parent = if parent.is_dir() { &parent } else { &parked };
        assert!(std::fs::read_dir(real_parent).unwrap().all(|entry| {
            !entry
                .unwrap()
                .file_name()
                .to_string_lossy()
                .starts_with(".anastro-editor-save-")
        }));
    }
}
