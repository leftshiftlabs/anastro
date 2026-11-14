//! Where machines' disks live (§2.3): `node.worker.vm_disk`, formatted on
//! first use and mounted at the VM directory; or, without one (single-node
//! clusters only), a fixed-size filesystem image on `EPHEMERAL`, which caps
//! what machines can take from the node's own disk.

use std::{
    collections::{HashMap, HashSet},
    io::Read,
    os::{fd::AsFd, unix::ffi::OsStrExt},
    path::Path,
};

use anyhow::{Context, bail, ensure};
use tokio::process::Command;

use crate::command;

/// Mount `vm_disk` (or the capped image) at `vm_dir`, unless something is
/// mounted there already.
pub async fn prepare(
    vm_dir: &Path,
    vm_disk: Option<&Path>,
    cap: Option<&str>,
) -> anyhow::Result<()> {
    std::fs::create_dir_all(vm_dir)?;
    if vm_disk.is_none() && cap.is_none() {
        return Ok(());
    }
    if let Some(nodev) = mount_nodev(vm_dir)? {
        if !nodev {
            command(
                Command::new("mount")
                    .args(["-o", "remount,nodev"])
                    .arg(vm_dir),
            )
            .await
            .with_context(|| format!("remounting {} nodev", vm_dir.display()))?;
            anyhow::ensure!(
                mount_nodev(vm_dir)? == Some(true),
                "{} remained mounted without nodev",
                vm_dir.display()
            );
        }
        return Ok(());
    }
    let (source, loop_) = match (vm_disk, cap) {
        (Some(disk), _) => (disk.to_owned(), false),
        (None, Some(cap)) => {
            let image = vm_dir.with_extension("img");
            if !image.exists() {
                let parent = image.parent().unwrap_or(Path::new("/"));
                let total = crate::inventory::disk_bytes(parent).await?;
                let size = crate::inventory::cap(total, Some(cap)).context("--vm-dir-cap")?;
                let tmp = image.with_extension("tmp");
                std::fs::File::create(&tmp)?.set_len(size)?;
                mkfs(&tmp).await?;
                std::fs::rename(&tmp, &image)?;
                tracing::info!(image = %image.display(), size, "made the machines' capped filesystem");
            }
            (image, true)
        }
        (None, None) => unreachable!(),
    };
    if !loop_ {
        let fs = Command::new("blkid")
            .args(["-o", "value", "-s", "TYPE"])
            .arg(&source)
            .output()
            .await?;
        // Only a disk with no filesystem at all is formatted.
        if String::from_utf8_lossy(&fs.stdout).trim().is_empty() {
            tracing::warn!(disk = %source.display(), "formatting vm_disk");
            mkfs(&source).await?;
        }
    }
    let mut cmd = Command::new("mount");
    if loop_ {
        cmd.args(["-o", "loop,nodev"]);
    } else {
        cmd.args(["-o", "nodev"]);
    }
    command(cmd.arg(&source).arg(vm_dir))
        .await
        .with_context(|| format!("mounting {} at {}", source.display(), vm_dir.display()))?;
    anyhow::ensure!(
        mount_nodev(vm_dir)? == Some(true),
        "{} was mounted without nodev",
        vm_dir.display()
    );
    Ok(())
}

async fn mkfs(target: &Path) -> anyhow::Result<()> {
    command(
        Command::new("mkfs.ext4")
            .args(["-q", "-F", "-L", "anastro-vms"])
            .arg(target),
    )
    .await
    .with_context(|| format!("formatting {}", target.display()))
}

/// Whether `dir` is a mount point, and if so whether that mount is `nodev`.
fn mount_nodev(dir: &Path) -> anyhow::Result<Option<bool>> {
    let pinned = PinnedDirectory::open(dir)
        .with_context(|| format!("opening {} for mount verification", dir.display()))?;
    let canonical = dir.canonicalize()?;
    let canonical_pin = PinnedDirectory::open(&canonical)?;
    ensure!(
        pinned.identity == canonical_pin.identity,
        "{} changed while resolving its canonical path",
        dir.display()
    );

    let info = read_trusted_mountinfo()?;
    let nodev = parse_mount_nodev(&info, &canonical, pinned.identity)?;

    // Catch an overmount or path replacement during the mountinfo read.
    // mount(8) remains path-based, so no descriptor can make the later
    // remount atomic with this check. In production the target and its
    // configuration are root-controlled; changing the mount after this
    // check also requires CAP_SYS_ADMIN.
    let recheck = PinnedDirectory::open(dir)?;
    ensure!(
        pinned.identity == recheck.identity,
        "{} changed during mount verification",
        dir.display()
    );
    Ok(nodev)
}

const MAX_MOUNTINFO_BYTES: usize = 64 * 1024 * 1024;
const NSFS_MAGIC: rustix::fs::FsWord = 0x6e73_6673;

/// Read this thread's mount table through a pinned procfs mount. Every path
/// component below the procfs root is opened with `RESOLVE_NO_XDEV`, so a
/// bind mount cannot substitute a PID directory or `mountinfo` file. The
/// second pass catches replacements of `/proc`, mount namespace changes, and
/// overmounts installed after the first descriptors were opened.
fn read_trusted_mountinfo() -> anyhow::Result<Vec<u8>> {
    read_trusted_mountinfo_from(Path::new("/proc"), || {})
}

fn read_trusted_mountinfo_from(
    proc_path: &Path,
    after_read: impl FnOnce(),
) -> anyhow::Result<Vec<u8>> {
    let proc = PinnedProcfs::open(proc_path)?;
    let mut reader = std::fs::File::from(rustix::io::dup(&proc.mountinfo.fd)?);
    let mut info = Vec::new();
    reader
        .by_ref()
        .take(MAX_MOUNTINFO_BYTES as u64 + 1)
        .read_to_end(&mut info)
        .context("reading pinned procfs mountinfo")?;
    ensure!(
        info.len() <= MAX_MOUNTINFO_BYTES,
        "procfs mountinfo exceeds the {MAX_MOUNTINFO_BYTES}-byte safety limit"
    );

    after_read();
    proc.revalidate(proc_path)?;
    Ok(info)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct FileIdentity {
    mount_id: u64,
    device_major: u32,
    device_minor: u32,
    inode: u64,
    file_type: rustix::fs::FileType,
}

struct PinnedProcEntry {
    fd: std::os::fd::OwnedFd,
    identity: FileIdentity,
}

impl PinnedProcEntry {
    fn from_fd(
        fd: std::os::fd::OwnedFd,
        expected_type: rustix::fs::FileType,
    ) -> anyhow::Result<Self> {
        let identity = file_identity(&fd)?;
        ensure!(
            identity.file_type == expected_type,
            "procfs entry has unexpected file type {:?}",
            identity.file_type
        );
        ensure_procfs(&fd)?;
        Ok(Self { fd, identity })
    }

    fn revalidate(&self, name: &str) -> anyhow::Result<()> {
        ensure_procfs(&self.fd)?;
        ensure!(
            file_identity(&self.fd)? == self.identity,
            "pinned procfs {name} changed during mount verification"
        );
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct NamespaceIdentity {
    device: u64,
    inode: u64,
}

struct PinnedMountNamespace {
    fd: std::os::fd::OwnedFd,
    identity: NamespaceIdentity,
}

impl PinnedMountNamespace {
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

struct PinnedProcfs {
    root: PinnedProcEntry,
    thread: PinnedProcEntry,
    namespace_dir: PinnedProcEntry,
    mountinfo: PinnedProcEntry,
    namespace_link: FileIdentity,
    namespace: PinnedMountNamespace,
    thread_path: String,
}

impl PinnedProcfs {
    fn open(proc_path: &Path) -> anyhow::Result<Self> {
        use rustix::fs::{Mode, OFlags};

        let root = PinnedProcEntry::from_fd(
            rustix::fs::open(
                proc_path,
                OFlags::PATH | OFlags::DIRECTORY | OFlags::CLOEXEC | OFlags::NOFOLLOW,
                Mode::empty(),
            )
            .with_context(|| format!("opening procfs root {}", proc_path.display()))?,
            rustix::fs::FileType::Directory,
        )
        .with_context(|| format!("{} is not a usable procfs root", proc_path.display()))?;

        let tid = rustix::thread::gettid().as_raw_nonzero().get();
        let thread_path = format!("{}/task/{tid}", std::process::id());
        let thread = open_proc_entry(
            &root,
            &thread_path,
            OFlags::PATH | OFlags::DIRECTORY,
            rustix::fs::FileType::Directory,
        )
        .context("opening the current thread in pinned procfs")?;
        let namespace_dir = open_proc_entry(
            &thread,
            "ns",
            OFlags::PATH | OFlags::DIRECTORY,
            rustix::fs::FileType::Directory,
        )
        .context("opening the current thread's procfs namespace directory")?;
        let (namespace_link, namespace) = pin_mount_namespace(&namespace_dir, root.identity)?;
        let mountinfo = open_proc_entry(
            &thread,
            "mountinfo",
            OFlags::RDONLY,
            rustix::fs::FileType::RegularFile,
        )
        .context("opening the current thread's pinned procfs mountinfo")?;

        Ok(Self {
            root,
            thread,
            namespace_dir,
            mountinfo,
            namespace_link,
            namespace,
            thread_path,
        })
    }

    fn revalidate(&self, proc_path: &Path) -> anyhow::Result<()> {
        use rustix::fs::{Mode, OFlags};

        self.root.revalidate("root")?;
        self.thread.revalidate("thread directory")?;
        self.namespace_dir.revalidate("namespace directory")?;
        self.mountinfo.revalidate("mountinfo")?;
        self.namespace.revalidate()?;

        let current_root = PinnedProcEntry::from_fd(
            rustix::fs::open(
                proc_path,
                OFlags::PATH | OFlags::DIRECTORY | OFlags::CLOEXEC | OFlags::NOFOLLOW,
                Mode::empty(),
            )
            .with_context(|| format!("reopening procfs root {}", proc_path.display()))?,
            rustix::fs::FileType::Directory,
        )
        .with_context(|| format!("{} stopped being a usable procfs root", proc_path.display()))?;
        let current_thread = open_proc_entry(
            &current_root,
            &self.thread_path,
            OFlags::PATH | OFlags::DIRECTORY,
            rustix::fs::FileType::Directory,
        )?;
        let current_namespace_dir = open_proc_entry(
            &current_thread,
            "ns",
            OFlags::PATH | OFlags::DIRECTORY,
            rustix::fs::FileType::Directory,
        )?;
        let (current_link, current_namespace) =
            pin_mount_namespace(&current_namespace_dir, current_root.identity)?;
        ensure!(
            current_link == self.namespace_link
                && current_namespace.identity == self.namespace.identity,
            "mount namespace changed during mount verification"
        );
        ensure!(
            current_root.identity == self.root.identity,
            "procfs root changed during mount verification"
        );
        ensure!(
            current_thread.identity == self.thread.identity,
            "procfs thread directory changed during mount verification"
        );
        ensure!(
            current_namespace_dir.identity == self.namespace_dir.identity,
            "procfs namespace directory changed during mount verification"
        );
        let current_mountinfo = open_proc_entry(
            &current_thread,
            "mountinfo",
            OFlags::RDONLY,
            rustix::fs::FileType::RegularFile,
        )?;
        ensure!(
            current_mountinfo.identity == self.mountinfo.identity,
            "procfs mountinfo changed during mount verification"
        );
        Ok(())
    }
}

fn open_proc_entry(
    parent: &PinnedProcEntry,
    path: &str,
    flags: rustix::fs::OFlags,
    expected_type: rustix::fs::FileType,
) -> anyhow::Result<PinnedProcEntry> {
    use rustix::fs::{Mode, OFlags, ResolveFlags};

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
    let entry = PinnedProcEntry::from_fd(fd, expected_type)?;
    ensure!(
        entry.identity.mount_id == parent.identity.mount_id,
        "procfs entry {path} crosses into another mount"
    );
    Ok(entry)
}

fn pin_mount_namespace(
    namespace_dir: &PinnedProcEntry,
    proc_root: FileIdentity,
) -> anyhow::Result<(FileIdentity, PinnedMountNamespace)> {
    use rustix::fs::{AtFlags, FileType, Mode, OFlags};

    let link_before = file_identity_at(&namespace_dir.fd, "mnt", AtFlags::SYMLINK_NOFOLLOW)?;
    ensure!(
        link_before.file_type == FileType::Symlink
            && link_before.mount_id == proc_root.mount_id
            && link_before.device_major == proc_root.device_major
            && link_before.device_minor == proc_root.device_minor,
        "procfs mount namespace link is overmounted or substituted"
    );
    let target = rustix::fs::readlinkat(&namespace_dir.fd, "mnt", Vec::new())?;
    let advertised_inode = parse_namespace_link(target.to_bytes())?;
    ensure!(
        file_identity_at(&namespace_dir.fd, "mnt", AtFlags::SYMLINK_NOFOLLOW)? == link_before,
        "procfs mount namespace link changed while being read"
    );

    // Following this procfs magic link is safe after its no-follow identity and
    // target have been pinned. An overmounted namespace fd has a different
    // procfs link identity; a timed swap must also match the advertised nsfs
    // inode, which remains allocated while this descriptor is held.
    let fd = rustix::fs::openat(
        &namespace_dir.fd,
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
        identity.inode == advertised_inode,
        "procfs mount namespace link resolved to a different namespace"
    );
    ensure!(
        file_identity_at(&namespace_dir.fd, "mnt", AtFlags::SYMLINK_NOFOLLOW)? == link_before,
        "procfs mount namespace link changed while being opened"
    );
    Ok((link_before, PinnedMountNamespace { fd, identity }))
}

fn parse_namespace_link(target: &[u8]) -> anyhow::Result<u64> {
    let inode = target
        .strip_prefix(b"mnt:[")
        .and_then(|target| target.strip_suffix(b"]"))
        .context("procfs mount namespace link has an unexpected target")?;
    parse_decimal(inode, 20, "procfs mount namespace inode")
}

fn namespace_identity(fd: impl AsFd) -> anyhow::Result<NamespaceIdentity> {
    let stat = rustix::fs::fstat(fd)?;
    Ok(NamespaceIdentity {
        device: stat.st_dev as u64,
        inode: stat.st_ino as u64,
    })
}

fn ensure_procfs(fd: impl AsFd) -> anyhow::Result<()> {
    ensure!(
        rustix::fs::fstatfs(fd)?.f_type == rustix::fs::PROC_SUPER_MAGIC,
        "mount topology source is not procfs"
    );
    Ok(())
}

fn file_identity(fd: impl AsFd) -> anyhow::Result<FileIdentity> {
    use rustix::fs::{AtFlags, StatxFlags};

    let stat = rustix::fs::statx(
        fd,
        "",
        AtFlags::EMPTY_PATH,
        StatxFlags::MNT_ID | StatxFlags::BASIC_STATS,
    )?;
    identity_from_statx(&stat)
}

fn file_identity_at(
    parent: impl AsFd,
    path: &str,
    flags: rustix::fs::AtFlags,
) -> anyhow::Result<FileIdentity> {
    use rustix::fs::StatxFlags;

    let stat = rustix::fs::statx(
        parent,
        path,
        flags,
        StatxFlags::MNT_ID | StatxFlags::BASIC_STATS,
    )?;
    identity_from_statx(&stat)
}

fn identity_from_statx(stat: &rustix::fs::Statx) -> anyhow::Result<FileIdentity> {
    use rustix::fs::{FileType, StatxFlags};

    let mask = StatxFlags::from_bits_retain(stat.stx_mask);
    ensure!(
        mask.contains(StatxFlags::MNT_ID),
        "kernel does not support statx STATX_MNT_ID (Linux 5.8 or newer required)"
    );
    ensure!(
        mask.contains(StatxFlags::INO) && mask.contains(StatxFlags::TYPE),
        "kernel statx response omitted required identity fields"
    );
    Ok(FileIdentity {
        mount_id: stat.stx_mnt_id,
        device_major: stat.stx_dev_major,
        device_minor: stat.stx_dev_minor,
        inode: stat.stx_ino,
        file_type: FileType::from_raw_mode(stat.stx_mode.into()),
    })
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct DirectoryIdentity {
    mount_id: u64,
    device_major: u32,
    device_minor: u32,
    inode: u64,
}

struct PinnedDirectory {
    _fd: std::os::fd::OwnedFd,
    identity: DirectoryIdentity,
}

impl PinnedDirectory {
    fn open(path: &Path) -> anyhow::Result<Self> {
        use rustix::fs::{AtFlags, Mode, OFlags, StatxFlags};

        let fd = rustix::fs::open(
            path,
            OFlags::PATH | OFlags::DIRECTORY | OFlags::CLOEXEC | OFlags::NOFOLLOW,
            Mode::empty(),
        )?;
        let stat = rustix::fs::statx(
            &fd,
            "",
            AtFlags::EMPTY_PATH,
            StatxFlags::MNT_ID | StatxFlags::BASIC_STATS,
        )?;
        let mask = StatxFlags::from_bits_retain(stat.stx_mask);
        ensure!(
            mask.contains(StatxFlags::MNT_ID),
            "kernel does not support statx STATX_MNT_ID (Linux 5.8 or newer required)"
        );
        ensure!(
            mask.contains(StatxFlags::INO),
            "kernel statx response omitted the directory inode"
        );
        Ok(Self {
            _fd: fd,
            identity: DirectoryIdentity {
                mount_id: stat.stx_mnt_id,
                device_major: stat.stx_dev_major,
                device_minor: stat.stx_dev_minor,
                inode: stat.stx_ino,
            },
        })
    }
}

#[derive(Debug)]
struct MountRecord {
    parent_id: u64,
    device_major: u32,
    device_minor: u32,
    mount_point: Vec<u8>,
    nodev: bool,
}

fn parse_mount_nodev(
    info: &[u8],
    target: &Path,
    target_identity: DirectoryIdentity,
) -> anyhow::Result<Option<bool>> {
    ensure!(
        target.is_absolute(),
        "mount verification target must be absolute"
    );
    let mut mounts = HashMap::new();

    ensure!(!info.is_empty(), "malformed mountinfo: empty file");
    let info = info.strip_suffix(b"\n").unwrap_or(info);
    ensure!(!info.is_empty(), "malformed mountinfo line 1: empty line");

    for (line_index, line) in info.split(|byte| *byte == b'\n').enumerate() {
        let line_number = line_index + 1;
        ensure!(
            !line.is_empty(),
            "malformed mountinfo line {line_number}: empty line"
        );
        let fields = line.split(|byte| *byte == b' ').collect::<Vec<_>>();
        ensure!(
            fields.iter().all(|field| !field.is_empty()),
            "malformed mountinfo line {line_number}: empty field"
        );

        let separator = fields
            .iter()
            .enumerate()
            .skip(6)
            .find_map(|(index, field)| (*field == b"-").then_some(index))
            .with_context(|| {
                format!("malformed mountinfo line {line_number}: missing separator")
            })?;
        ensure!(
            separator >= 6 && fields.len() == separator + 4,
            "malformed mountinfo line {line_number}: wrong number of mandatory fields"
        );
        let mount_id = parse_mount_id(fields[0], line_number, "mount ID")?;
        let parent_id = parse_mount_id(fields[1], line_number, "parent ID")?;
        let (device_major, device_minor) = parse_device(fields[2], line_number)?;
        let root = decode_mountinfo_path(fields[3], line_number)?;
        let mount_point = decode_mountinfo_path(fields[4], line_number)?;
        ensure!(
            root.starts_with(b"/") && mount_point.starts_with(b"/"),
            "malformed mountinfo line {line_number}: root and mount point must be absolute"
        );
        let options = fields[5];
        ensure!(
            options
                .split(|byte| *byte == b',')
                .all(|option| !option.is_empty()),
            "malformed mountinfo line {line_number}: empty mount option"
        );

        ensure!(
            mounts
                .insert(
                    mount_id,
                    MountRecord {
                        parent_id,
                        device_major,
                        device_minor,
                        mount_point,
                        nodev: options
                            .split(|byte| *byte == b',')
                            .any(|option| option == b"nodev"),
                    },
                )
                .is_none(),
            "ambiguous mountinfo line {line_number}: duplicate mount ID"
        );
    }

    validate_mount_graph(&mounts)?;
    let resolved_mount_id = target_identity.mount_id;
    let resolved = mounts.get(&resolved_mount_id).with_context(|| {
        format!(
            "mount ID {resolved_mount_id} for {} is absent from mountinfo",
            target.display()
        )
    })?;
    ensure!(
        (resolved.device_major, resolved.device_minor)
            == (target_identity.device_major, target_identity.device_minor),
        "mount ID {resolved_mount_id} has device number inconsistent with the target"
    );
    let target = target.as_os_str().as_bytes();
    ensure!(
        path_is_at_or_below(target, &resolved.mount_point),
        "mount ID {resolved_mount_id} has mount point inconsistent with the target"
    );
    Ok((resolved.mount_point == target).then_some(resolved.nodev))
}

fn validate_mount_graph(mounts: &HashMap<u64, MountRecord>) -> anyhow::Result<()> {
    let mut complete = HashSet::new();
    for &start in mounts.keys() {
        let mut chain = HashSet::new();
        let mut current = start;
        while !complete.contains(&current) {
            ensure!(
                chain.insert(current),
                "malformed mountinfo: parent cycle containing mount ID {current}"
            );
            let record = &mounts[&current];
            if record.parent_id == current || !mounts.contains_key(&record.parent_id) {
                break;
            }
            current = record.parent_id;
        }
        complete.extend(chain);
    }
    Ok(())
}

fn path_is_at_or_below(path: &[u8], ancestor: &[u8]) -> bool {
    ancestor == b"/"
        || path == ancestor
        || path
            .strip_prefix(ancestor)
            .is_some_and(|suffix| suffix.starts_with(b"/"))
}

fn parse_mount_id(field: &[u8], line_number: usize, name: &str) -> anyhow::Result<u64> {
    let value = parse_decimal(field, 20, &format!("mountinfo line {line_number} {name}"))?;
    ensure!(
        value != 0,
        "malformed mountinfo line {line_number}: invalid {name}"
    );
    Ok(value)
}

fn parse_device(field: &[u8], line_number: usize) -> anyhow::Result<(u32, u32)> {
    let mut parts = field.split(|byte| *byte == b':');
    let major = parts.next().unwrap_or_default();
    let minor = parts.next().unwrap_or_default();
    ensure!(
        parts.next().is_none(),
        "malformed mountinfo line {line_number}: invalid device number"
    );
    let major = parse_decimal(
        major,
        10,
        &format!("mountinfo line {line_number} device major"),
    )?;
    let minor = parse_decimal(
        minor,
        10,
        &format!("mountinfo line {line_number} device minor"),
    )?;
    Ok((
        u32::try_from(major).with_context(|| {
            format!("malformed mountinfo line {line_number}: device major overflow")
        })?,
        u32::try_from(minor).with_context(|| {
            format!("malformed mountinfo line {line_number}: device minor overflow")
        })?,
    ))
}

fn parse_decimal(field: &[u8], max_digits: usize, name: &str) -> anyhow::Result<u64> {
    ensure!(
        !field.is_empty()
            && field.len() <= max_digits
            && field.iter().all(u8::is_ascii_digit)
            && (field.len() == 1 || field[0] != b'0'),
        "invalid {name}"
    );
    field.iter().try_fold(0_u64, |value, digit| {
        value
            .checked_mul(10)
            .and_then(|value| value.checked_add(u64::from(*digit - b'0')))
            .with_context(|| format!("{name} overflow"))
    })
}

fn decode_mountinfo_path(field: &[u8], line_number: usize) -> anyhow::Result<Vec<u8>> {
    let mut decoded = Vec::with_capacity(field.len());
    let mut rest = field;

    while let Some((&byte, tail)) = rest.split_first() {
        if byte != b'\\' {
            ensure!(
                !matches!(byte, b'\0' | b'\t' | b'\n' | b' '),
                "malformed mountinfo line {line_number}: unescaped path byte"
            );
            decoded.push(byte);
            rest = tail;
            continue;
        }

        let (escape, tail) = if rest.len() >= 4 {
            rest.split_at(4)
        } else {
            bail!("malformed mountinfo line {line_number}: truncated path escape");
        };
        decoded.push(match escape {
            b"\\040" => b' ',
            b"\\011" => b'\t',
            b"\\012" => b'\n',
            b"\\134" => b'\\',
            _ => bail!("malformed mountinfo line {line_number}: invalid path escape"),
        });
        rest = tail;
    }

    Ok(decoded)
}

#[cfg(test)]
mod tests {
    use std::{
        ffi::OsStr,
        os::unix::{ffi::OsStrExt, fs::symlink},
        path::Path,
    };

    use super::DirectoryIdentity;

    fn parse_mount_nodev(
        info: &[u8],
        target: &Path,
        mount_id: u64,
    ) -> anyhow::Result<Option<bool>> {
        let mount_id = mount_id.to_string();
        let device = info
            .split(|byte| *byte == b'\n')
            .find_map(|line| {
                let mut fields = line.split(|byte| *byte == b' ');
                (fields.next() == Some(mount_id.as_bytes()))
                    .then(|| fields.nth(1))
                    .flatten()
            })
            .and_then(|field| {
                let mut parts = field.split(|byte| *byte == b':');
                Some((
                    std::str::from_utf8(parts.next()?).ok()?.parse().ok()?,
                    std::str::from_utf8(parts.next()?).ok()?.parse().ok()?,
                ))
            })
            .unwrap_or((0, 0));
        super::parse_mount_nodev(
            info,
            target,
            DirectoryIdentity {
                mount_id: mount_id.parse().unwrap(),
                device_major: device.0,
                device_minor: device.1,
                inode: 0,
            },
        )
    }

    fn target(bytes: &[u8]) -> &Path {
        Path::new(OsStr::from_bytes(bytes))
    }

    #[test]
    fn kernel_mount_id_selects_visible_exact_stack_entry() {
        let info = b"29 1 8:1 / / rw,relatime - ext4 /dev/root rw\n\
                     30 29 8:2 / /srv/vms rw,nodev - ext4 /dev/lower rw\n\
                     31 30 8:3 / /srv/vms rw,relatime - ext4 /dev/visible rw,nodev\n";

        assert_eq!(
            parse_mount_nodev(info, Path::new("/srv/vms"), 31).unwrap(),
            Some(false)
        );
    }

    #[test]
    fn three_layer_exact_stack_uses_kernel_selected_mount() {
        let info = b"40 1 0:40 / /srv/vms rw - tmpfs tmpfs rw,nodev\n\
                     41 40 0:41 / /srv/vms rw - tmpfs tmpfs rw,nodev\n\
                     42 41 0:42 / /srv/vms rw,nodev - tmpfs tmpfs rw\n";

        assert_eq!(
            parse_mount_nodev(info, Path::new("/srv/vms"), 42).unwrap(),
            Some(true)
        );
    }

    #[test]
    fn hidden_descendant_cannot_attest_visible_ancestor() {
        let info = b"1 1 8:1 / / rw - ext4 /dev/root rw\n\
                     10 1 0:10 / /srv rw - tmpfs lower rw\n\
                     11 10 0:11 / /srv/vms rw,nodev - tmpfs hidden rw\n\
                     12 10 0:12 / /srv rw - tmpfs visible rw\n";

        assert_eq!(
            parse_mount_nodev(info, Path::new("/srv/vms"), 12).unwrap(),
            None
        );
    }

    #[test]
    fn target_on_ancestor_mount_is_not_a_mountpoint() {
        let info = b"1 1 8:1 / / rw,nodev - ext4 /dev/root rw\n\
                     10 1 0:10 / /srv rw,nodev - tmpfs tmpfs rw\n";

        assert_eq!(
            parse_mount_nodev(info, Path::new("/srv/vms"), 10).unwrap(),
            None
        );
    }

    #[test]
    fn accepts_root_self_parent_and_chroot_missing_parent() {
        let root = b"1 1 8:1 / / rw,nodev - ext4 /dev/root rw\n";
        assert_eq!(
            parse_mount_nodev(root, Path::new("/"), 1).unwrap(),
            Some(true)
        );

        let chroot = b"10 999 8:1 /jail / rw - ext4 /dev/root rw\n\
                       11 10 0:11 / /vms rw,nodev - tmpfs tmpfs rw\n";
        assert_eq!(
            parse_mount_nodev(chroot, Path::new("/vms"), 11).unwrap(),
            Some(true)
        );
    }

    #[test]
    fn decodes_non_utf8_and_all_mountinfo_path_escapes() {
        let info =
            b"50 1 0:50 / /vm\\040dir\\011tab\\012line\\134slash\xff rw,nodev - tmpfs tmpfs rw\n";
        let path = target(b"/vm dir\ttab\nline\\slash\xff");

        assert_eq!(parse_mount_nodev(info, path, 50).unwrap(), Some(true));
    }

    #[test]
    fn rejects_malformed_lines_and_escapes() {
        let malformed: &[&[u8]] = &[
            b"",
            b"60 1 8:1 / /srv/vms rw,nodev ext4 /dev/sda rw\n",
            b"60 1 8:1 / /srv/vms rw,nodev - ext4 /dev/sda\n",
            b"60 1 8:1 / /srv/vms rw,nodev - ext4 /dev/sda rw extra\n",
            b"60 1 8:1 / /srv/vms rw,nodev - ext4 /dev/sda rw\n\n",
            b"id 1 8:1 / /srv/vms rw,nodev - ext4 /dev/sda rw\n",
            b"60 1 8 / /srv/vms rw,nodev - ext4 /dev/sda rw\n",
            b"60 1 8:1 / /srv/vms\\04 rw,nodev - ext4 /dev/sda rw\n",
            b"60 1 8:1 / /srv/vms\\041 rw,nodev - ext4 /dev/sda rw\n",
            b"60 1 8:1 / /srv/vms rw,,nodev - ext4 /dev/sda rw\n",
        ];

        for info in malformed {
            assert!(
                parse_mount_nodev(info, Path::new("/srv/vms"), 60).is_err(),
                "accepted malformed mountinfo: {}",
                String::from_utf8_lossy(info)
            );
        }
    }

    #[test]
    fn rejects_duplicate_mount_ids_as_ambiguous() {
        let info = b"70 1 8:1 / /srv/vms rw,nodev - ext4 /dev/sda rw\n\
                     070 1 8:2 / /srv/vms rw - ext4 /dev/sdb rw\n";

        assert!(parse_mount_nodev(info, Path::new("/srv/vms"), 70).is_err());
    }

    #[test]
    fn rejects_missing_overflowed_and_inconsistent_kernel_mount_ids() {
        let info = b"75 75 8:1 / / rw - ext4 /dev/sda rw\n\
                     76 75 8:2 / /srv rw - ext4 /dev/sdb rw\n";
        assert!(parse_mount_nodev(info, Path::new("/srv/vms"), 77).is_err());
        assert!(parse_mount_nodev(info, Path::new("/other"), 76).is_err());

        let overflow = b"18446744073709551616 1 8:1 / / rw - ext4 /dev/sda rw\n";
        assert!(parse_mount_nodev(overflow, Path::new("/"), u64::MAX).is_err());
    }

    #[test]
    fn rejects_oversized_numbers_and_selected_device_mismatch() {
        let oversized_mount = b"111111111111111111111 1 8:1 / / rw - ext4 /dev/root rw\n";
        assert!(parse_mount_nodev(oversized_mount, Path::new("/"), 1).is_err());

        let oversized_major = b"1 1 11111111111:1 / / rw - ext4 /dev/root rw\n";
        assert!(parse_mount_nodev(oversized_major, Path::new("/"), 1).is_err());

        let oversized_minor = b"1 1 8:11111111111 / / rw - ext4 /dev/root rw\n";
        assert!(parse_mount_nodev(oversized_minor, Path::new("/"), 1).is_err());

        let overflowing_device = b"1 1 4294967296:1 / / rw - ext4 /dev/root rw\n";
        assert!(parse_mount_nodev(overflowing_device, Path::new("/"), 1).is_err());

        let info = b"1 1 8:1 / / rw,nodev - ext4 /dev/root rw\n";
        assert!(
            super::parse_mount_nodev(
                info,
                Path::new("/"),
                DirectoryIdentity {
                    mount_id: 1,
                    device_major: 8,
                    device_minor: 2,
                    inode: 1,
                },
            )
            .is_err()
        );
    }

    #[test]
    fn rejects_malformed_parent_graph() {
        let cycle = b"80 81 0:80 / /a rw - tmpfs tmpfs rw\n\
                      81 80 0:81 / /b rw - tmpfs tmpfs rw\n";

        assert!(parse_mount_nodev(cycle, Path::new("/a"), 80).is_err());
    }

    #[test]
    fn reads_nodev_only_from_per_mount_options() {
        let per_mount = b"90 1 8:1 / /srv/vms rw,nodev - ext4 /dev/sda rw,dev\n";
        let superblock = b"91 1 8:1 / /srv/vms rw,dev - ext4 /dev/sda rw,nodev\n";

        assert_eq!(
            parse_mount_nodev(per_mount, Path::new("/srv/vms"), 90).unwrap(),
            Some(true)
        );
        assert_eq!(
            parse_mount_nodev(superblock, Path::new("/srv/vms"), 91).unwrap(),
            Some(false)
        );
    }

    #[test]
    fn parses_realistic_mountinfo_with_optional_fields() {
        let info = b"25 24 0:22 / /proc rw,nosuid,nodev,noexec,relatime shared:5 - proc proc rw\n\
                     36 25 0:32 / /run/user/1000 rw,nosuid,nodev,relatime shared:17 master:1 propagate_from:2 - tmpfs tmpfs rw,size=1024k,mode=700,uid=1000,gid=1000\n\
                     52 25 8:17 /var/lib/vms /var/lib/anastro\\040host/vms rw,relatime - ext4 /dev/nvme0n1p1 rw,errors=remount-ro\n";

        assert_eq!(
            parse_mount_nodev(info, Path::new("/run/user/1000"), 36).unwrap(),
            Some(true)
        );
        assert_eq!(
            parse_mount_nodev(info, Path::new("/var/lib/anastro host/vms"), 52).unwrap(),
            Some(false)
        );
    }

    #[test]
    fn linux_namespace_hidden_ancestor_uses_visible_mount_id() {
        const CHILD: &str = "ANASTRO_MOUNT_ID_NAMESPACE_CHILD";
        if std::env::var_os(CHILD).is_some() {
            let temp = tempfile::tempdir().unwrap();
            let lower = temp.path().join("lower");
            let upper = temp.path().join("upper");
            std::fs::create_dir_all(&lower).unwrap();
            std::fs::create_dir_all(&upper).unwrap();
            mount(&["-t", "tmpfs", "-o", "dev", "tmpfs"], &lower);
            assert_eq!(super::mount_nodev(&lower).unwrap(), Some(false));
            std::fs::create_dir(lower.join("vms")).unwrap();
            mount(&["-t", "tmpfs", "-o", "nodev", "tmpfs"], &lower.join("vms"));
            assert_eq!(super::mount_nodev(&lower.join("vms")).unwrap(), Some(true));
            mount(&["-t", "tmpfs", "-o", "dev", "tmpfs"], &upper);
            std::fs::create_dir(upper.join("vms")).unwrap();
            mount(&["--bind", upper.to_str().unwrap()], &lower);

            assert_eq!(super::mount_nodev(&lower).unwrap(), Some(false));
            assert_eq!(super::mount_nodev(&lower.join("vms")).unwrap(), None);
            return;
        }

        let output = match std::process::Command::new("unshare")
            .args(["--user", "--map-root-user", "--mount"])
            .arg(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "storage::tests::linux_namespace_hidden_ancestor_uses_visible_mount_id",
                "--nocapture",
            ])
            .env(CHILD, "1")
            .output()
        {
            Ok(output) => output,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                eprintln!("skipping mount namespace test: unshare is unavailable");
                return;
            }
            Err(error) => panic!("starting unshare: {error}"),
        };
        let stderr = String::from_utf8_lossy(&output.stderr);
        if !output.status.success()
            && (stderr.contains("Operation not permitted") || stderr.contains("Permission denied"))
        {
            eprintln!("skipping mount namespace test: {}", stderr);
            return;
        }
        assert!(
            output.status.success(),
            "namespace child failed:\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }

    #[test]
    fn linux_namespace_rejects_forged_procfs_topology() {
        const CHILD: &str = "ANASTRO_MOUNTINFO_PROVENANCE_CHILD";
        if std::env::var_os(CHILD).is_some() {
            forged_procfs_topology_child();
            return;
        }

        let output = match std::process::Command::new("unshare")
            .args([
                "--user",
                "--map-root-user",
                "--mount",
                "--propagation",
                "private",
            ])
            .arg(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "storage::tests::linux_namespace_rejects_forged_procfs_topology",
                "--nocapture",
            ])
            .env(CHILD, "1")
            .output()
        {
            Ok(output) => output,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                eprintln!("skipping mount namespace test: unshare is unavailable");
                return;
            }
            Err(error) => panic!("starting unshare: {error}"),
        };
        let stderr = String::from_utf8_lossy(&output.stderr);
        if !output.status.success()
            && (stderr.contains("Operation not permitted") || stderr.contains("Permission denied"))
        {
            eprintln!("skipping mount namespace test: {stderr}");
            return;
        }
        assert!(
            output.status.success(),
            "namespace child failed:\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&output.stdout),
            stderr
        );
    }

    fn forged_procfs_topology_child() {
        let temp = tempfile::tempdir().unwrap();
        let target = temp.path().join("unsafe");
        std::fs::create_dir(&target).unwrap();
        mount(&["-t", "tmpfs", "-o", "dev", "tmpfs"], &target);
        assert_eq!(super::mount_nodev(&target).unwrap(), Some(false));

        let identity = super::PinnedDirectory::open(&target).unwrap().identity;
        let forged = temp.path().join("forged-mountinfo");
        std::fs::write(
            &forged,
            format!(
                "{id} {id} {major}:{minor} / {target} rw,nodev,nosuid,noexec - tmpfs tmpfs rw\n",
                id = identity.mount_id,
                major = identity.device_major,
                minor = identity.device_minor,
                target = target.display(),
            ),
        )
        .unwrap();
        let proc_process_mountinfo = Path::new("/proc")
            .join(std::process::id().to_string())
            .join("mountinfo");
        let proc_thread_dir = Path::new("/proc")
            .join(std::process::id().to_string())
            .join("task")
            .join(rustix::thread::gettid().as_raw_nonzero().get().to_string());
        let proc_thread_mountinfo = proc_thread_dir.join("mountinfo");

        // Reproduce the original exploit exactly. The forged process-level
        // mountinfo says the live dev mount is nodev; the verifier now reads
        // the pinned current-thread entry and returns the real unsafe state.
        mount(
            &["--bind", forged.to_str().unwrap()],
            &proc_process_mountinfo,
        );
        assert_eq!(super::mount_nodev(&target).unwrap(), Some(false));
        unmount(&proc_process_mountinfo);

        // The path actually consumed by the new verifier is protected by
        // RESOLVE_NO_XDEV and rejects the same substitution.
        mount(
            &["--bind", forged.to_str().unwrap()],
            &proc_thread_mountinfo,
        );
        assert!(super::mount_nodev(&target).is_err());
        unmount(&proc_thread_mountinfo);

        let error = super::read_trusted_mountinfo_from(Path::new("/proc"), || {
            mount(
                &["--bind", forged.to_str().unwrap()],
                &proc_thread_mountinfo,
            );
        })
        .unwrap_err();
        assert!(
            format!("{error:#}").contains("securely opening procfs entry mountinfo"),
            "unexpected concurrent-replacement error: {error:#}"
        );
        unmount(&proc_thread_mountinfo);

        let proc_link = temp.path().join("proc-link");
        symlink("/proc", &proc_link).unwrap();
        assert!(super::read_trusted_mountinfo_from(&proc_link, || {}).is_err());

        let error = super::read_trusted_mountinfo_from(Path::new("/proc"), || {
            #[allow(deprecated)]
            rustix::thread::unshare(rustix::thread::UnshareFlags::NEWNS).unwrap();
        })
        .unwrap_err();
        assert!(
            format!("{error:#}").contains("mount namespace changed"),
            "unexpected namespace-change error: {error:#}"
        );

        let error = super::read_trusted_mountinfo_from(temp.path(), || {}).unwrap_err();
        assert!(
            format!("{error:#}").contains("not a usable procfs root"),
            "unexpected non-procfs error: {error:#}"
        );

        // Keep this last because the current thread disappears from this
        // procfs view until the disposable namespace exits.
        let fake_proc = temp.path().join("fake-proc");
        std::fs::create_dir(&fake_proc).unwrap();
        mount(&["--bind", fake_proc.to_str().unwrap()], &proc_thread_dir);
        let error = super::read_trusted_mountinfo().unwrap_err();
        assert!(
            format!("{error:#}").contains("opening the current thread in pinned procfs"),
            "unexpected procfs-overmount error: {error:#}"
        );
    }

    fn mount(arguments: &[&str], target: &Path) {
        let status = std::process::Command::new("mount")
            .args(arguments)
            .arg(target)
            .status()
            .unwrap();
        assert!(status.success(), "mount {arguments:?} {target:?} failed");
    }

    fn unmount(target: &Path) {
        let status = std::process::Command::new("umount")
            .arg(target)
            .status()
            .unwrap();
        assert!(status.success(), "umount {target:?} failed");
    }
}
