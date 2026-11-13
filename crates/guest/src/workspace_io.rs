use std::path::Path;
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

    let directory_flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW;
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
            OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW,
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

/// Read through opened directories, never through a symlink out of the workspace.
pub fn read_file(workspace: &Path, rel: &str) -> anyhow::Result<Vec<u8>> {
    use std::io::Read;
    with_secret_parent(workspace, rel, false, |parent, name| {
        let fd = rustix::fs::openat(
            parent,
            name,
            rustix::fs::OFlags::RDONLY | rustix::fs::OFlags::NOFOLLOW,
            rustix::fs::Mode::empty(),
        )?;
        let mut data = Vec::new();
        std::fs::File::from(fd)
            .take(8 << 20)
            .read_to_end(&mut data)?;
        Ok(data)
    })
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
        assert!(read_file(&ws, "linked/secret").is_err());
        assert!(write_file(&ws, "../outside/secret", 0o600, "no").is_err());
        std::os::unix::fs::symlink(root.join("outside/secret"), ws.join("secret")).unwrap();
        write_file(&ws, "secret", 0o640, "inside").unwrap();
        assert_eq!(read_file(&ws, "secret").unwrap(), b"inside");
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
}
