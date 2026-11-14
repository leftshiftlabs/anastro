//! Pinned, fail-closed access to the current thread's Linux mount table.

use std::io::Read;
use std::os::fd::{AsFd, OwnedFd};
use std::path::Path;

use anyhow::{Context, ensure};
use rustix::fs::{AtFlags, FileType, Mode, OFlags, ResolveFlags, StatxFlags};

const MAX_BYTES: usize = 64 * 1024 * 1024;
const NSFS_MAGIC: rustix::fs::FsWord = 0x6e73_6673;

/// Read the calling thread's mount table from a pinned and revalidated procfs.
///
/// Every ordinary component below `/proc` is opened with `openat2(2)` using
/// `RESOLVE_NO_XDEV | RESOLVE_NO_SYMLINKS`. The procfs mount, task directory,
/// mountinfo file, and mount namespace are all revalidated after the bounded
/// read. This intentionally requires Linux 5.8 or newer for `STATX_MNT_ID`.
pub fn read() -> anyhow::Result<Vec<u8>> {
    let pinned = Procfs::open(Path::new("/proc"))?;
    let mut reader = std::fs::File::from(rustix::io::dup(&pinned.mountinfo.fd)?);
    let mut bytes = Vec::new();
    reader
        .by_ref()
        .take(MAX_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .context("reading pinned procfs mountinfo")?;
    ensure!(
        bytes.len() <= MAX_BYTES,
        "procfs mountinfo exceeds the {MAX_BYTES}-byte safety limit"
    );
    pinned.revalidate(Path::new("/proc"))?;
    Ok(bytes)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Identity {
    mount_id: u64,
    device_major: u32,
    device_minor: u32,
    inode: u64,
    file_type: FileType,
}

struct Entry {
    fd: OwnedFd,
    identity: Identity,
}

impl Entry {
    fn new(fd: OwnedFd, expected: FileType) -> anyhow::Result<Self> {
        ensure_procfs(&fd)?;
        let identity = identity(&fd)?;
        ensure!(
            identity.file_type == expected,
            "procfs entry has unexpected file type {:?}",
            identity.file_type
        );
        Ok(Self { fd, identity })
    }

    fn revalidate(&self, description: &str) -> anyhow::Result<()> {
        ensure_procfs(&self.fd)?;
        ensure!(
            identity(&self.fd)? == self.identity,
            "pinned procfs {description} changed during mount verification"
        );
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct NamespaceIdentity {
    device: u64,
    inode: u64,
}

struct Namespace {
    fd: OwnedFd,
    identity: NamespaceIdentity,
}

impl Namespace {
    fn revalidate(&self) -> anyhow::Result<()> {
        ensure!(
            rustix::fs::fstatfs(&self.fd)?.f_type == NSFS_MAGIC,
            "pinned mount namespace descriptor is not nsfs"
        );
        ensure!(
            namespace_identity(&self.fd)? == self.identity,
            "mount namespace changed during mount verification"
        );
        Ok(())
    }
}

struct Procfs {
    root: Entry,
    task: Entry,
    namespace_dir: Entry,
    mountinfo: Entry,
    namespace_link: Identity,
    namespace: Namespace,
    task_path: String,
}

impl Procfs {
    fn open(path: &Path) -> anyhow::Result<Self> {
        let root = Entry::new(
            rustix::fs::open(
                path,
                OFlags::PATH | OFlags::DIRECTORY | OFlags::CLOEXEC | OFlags::NOFOLLOW,
                Mode::empty(),
            )
            .with_context(|| format!("opening procfs root {}", path.display()))?,
            FileType::Directory,
        )?;
        let tid = rustix::thread::gettid().as_raw_nonzero().get();
        let task_path = format!("{}/task/{tid}", std::process::id());
        let task = open_entry(
            &root,
            &task_path,
            OFlags::PATH | OFlags::DIRECTORY,
            FileType::Directory,
        )?;
        let namespace_dir = open_entry(
            &task,
            "ns",
            OFlags::PATH | OFlags::DIRECTORY,
            FileType::Directory,
        )?;
        let (namespace_link, namespace) = pin_namespace(&namespace_dir, root.identity)?;
        let mountinfo = open_entry(&task, "mountinfo", OFlags::RDONLY, FileType::RegularFile)?;
        Ok(Self {
            root,
            task,
            namespace_dir,
            mountinfo,
            namespace_link,
            namespace,
            task_path,
        })
    }

    fn revalidate(&self, path: &Path) -> anyhow::Result<()> {
        self.root.revalidate("root")?;
        self.task.revalidate("task directory")?;
        self.namespace_dir.revalidate("namespace directory")?;
        self.mountinfo.revalidate("mountinfo")?;
        self.namespace.revalidate()?;

        let current = Self::open(path)?;
        ensure!(
            current.root.identity == self.root.identity,
            "procfs root changed during mount verification"
        );
        ensure!(
            current.task_path == self.task_path && current.task.identity == self.task.identity,
            "procfs task directory changed during mount verification"
        );
        ensure!(
            current.namespace_dir.identity == self.namespace_dir.identity
                && current.namespace_link == self.namespace_link
                && current.namespace.identity == self.namespace.identity,
            "mount namespace changed during mount verification"
        );
        ensure!(
            current.mountinfo.identity == self.mountinfo.identity,
            "procfs mountinfo changed during mount verification"
        );
        Ok(())
    }
}

fn open_entry(
    parent: &Entry,
    path: &str,
    flags: OFlags,
    expected: FileType,
) -> anyhow::Result<Entry> {
    let fd = rustix::fs::openat2(
        &parent.fd,
        path,
        flags | OFlags::CLOEXEC | OFlags::NOFOLLOW,
        Mode::empty(),
        ResolveFlags::BENEATH | ResolveFlags::NO_XDEV | ResolveFlags::NO_SYMLINKS,
    )
    .with_context(|| {
        format!(
            "securely opening procfs entry {path} with openat2 RESOLVE_NO_XDEV \
             (Linux 5.8+ and an allowed openat2 syscall are required)"
        )
    })?;
    let entry = Entry::new(fd, expected)?;
    ensure!(
        entry.identity.mount_id == parent.identity.mount_id,
        "procfs entry {path} crosses into another mount"
    );
    Ok(entry)
}

fn pin_namespace(directory: &Entry, proc_root: Identity) -> anyhow::Result<(Identity, Namespace)> {
    let before = identity_at(&directory.fd, "mnt", AtFlags::SYMLINK_NOFOLLOW)?;
    ensure!(
        before.file_type == FileType::Symlink
            && before.mount_id == proc_root.mount_id
            && before.device_major == proc_root.device_major
            && before.device_minor == proc_root.device_minor,
        "procfs mount namespace link is overmounted or substituted"
    );
    let target = rustix::fs::readlinkat(&directory.fd, "mnt", Vec::new())?;
    let advertised = parse_namespace_link(target.to_bytes())?;
    ensure!(
        identity_at(&directory.fd, "mnt", AtFlags::SYMLINK_NOFOLLOW)? == before,
        "procfs mount namespace link changed while being read"
    );
    let fd = rustix::fs::openat(
        &directory.fd,
        "mnt",
        OFlags::RDONLY | OFlags::CLOEXEC,
        Mode::empty(),
    )?;
    ensure!(
        rustix::fs::fstatfs(&fd)?.f_type == NSFS_MAGIC,
        "procfs mount namespace link did not resolve to nsfs"
    );
    let identity = namespace_identity(&fd)?;
    ensure!(
        identity.inode == advertised,
        "procfs mount namespace link resolved to a different namespace"
    );
    ensure!(
        identity_at(&directory.fd, "mnt", AtFlags::SYMLINK_NOFOLLOW)? == before,
        "procfs mount namespace link changed while being opened"
    );
    Ok((before, Namespace { fd, identity }))
}

fn parse_namespace_link(target: &[u8]) -> anyhow::Result<u64> {
    let inode = target
        .strip_prefix(b"mnt:[")
        .and_then(|value| value.strip_suffix(b"]"))
        .context("procfs mount namespace link has an unexpected target")?;
    ensure!(!inode.is_empty() && inode.len() <= 20);
    inode.iter().try_fold(0_u64, |value, digit| {
        ensure!(digit.is_ascii_digit());
        value
            .checked_mul(10)
            .and_then(|value| value.checked_add(u64::from(*digit - b'0')))
            .context("procfs mount namespace inode overflow")
    })
}

fn ensure_procfs(fd: impl AsFd) -> anyhow::Result<()> {
    ensure!(
        rustix::fs::fstatfs(fd)?.f_type == rustix::fs::PROC_SUPER_MAGIC,
        "mount topology source is not procfs"
    );
    Ok(())
}

fn namespace_identity(fd: impl AsFd) -> anyhow::Result<NamespaceIdentity> {
    let stat = rustix::fs::fstat(fd)?;
    Ok(NamespaceIdentity {
        device: stat.st_dev as u64,
        inode: stat.st_ino as u64,
    })
}

fn identity(fd: impl AsFd) -> anyhow::Result<Identity> {
    identity_at(fd, "", AtFlags::EMPTY_PATH)
}

fn identity_at(parent: impl AsFd, path: &str, flags: AtFlags) -> anyhow::Result<Identity> {
    let stat = rustix::fs::statx(
        parent,
        path,
        flags,
        StatxFlags::MNT_ID | StatxFlags::BASIC_STATS,
    )?;
    let mask = StatxFlags::from_bits_retain(stat.stx_mask);
    ensure!(
        mask.contains(StatxFlags::MNT_ID),
        "kernel does not support statx STATX_MNT_ID (Linux 5.8 or newer required)"
    );
    ensure!(
        mask.contains(StatxFlags::INO) && mask.contains(StatxFlags::TYPE),
        "kernel statx response omitted required identity fields"
    );
    Ok(Identity {
        mount_id: stat.stx_mnt_id,
        device_major: stat.stx_dev_major,
        device_minor: stat.stx_dev_minor,
        inode: stat.stx_ino,
        file_type: FileType::from_raw_mode(stat.stx_mode.into()),
    })
}
