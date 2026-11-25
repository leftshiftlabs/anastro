//! Where machines' disks live (§2.3): `node.worker.vm_disk`, formatted on
//! first use and mounted at the VM directory; or, without one (single-node
//! clusters only), a fixed-size filesystem image on `EPHEMERAL`, which caps
//! what machines can take from the node's own disk.

use std::{
    collections::{HashMap, HashSet},
    fs::File,
    io::Read,
    os::fd::{AsFd, AsRawFd},
    os::unix::ffi::OsStrExt,
    os::unix::fs::MetadataExt,
    path::Path,
    process::{Child, ChildStdin, Stdio},
    thread,
    time::Duration,
};

use anastro_agent_proto::WORKSPACE_MOUNT_POLICY;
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
    if let Some(security) = mount_policy(vm_dir)? {
        if !security.compliant() {
            set_mount_security(vm_dir, MountSecurityFlags::REQUIRED).with_context(|| {
                format!(
                    "remounting {} with the workspace mount policy",
                    vm_dir.display()
                )
            })?;
            let remounted = mount_policy(vm_dir)?
                .with_context(|| format!("{} stopped being a mount point", vm_dir.display()))?;
            ensure!(
                remounted.compliant(),
                "{} remained mounted without {}",
                vm_dir.display(),
                remounted.missing().join(",")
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
    let policy = WORKSPACE_MOUNT_POLICY.join(",");
    if loop_ {
        cmd.args(["-o", &format!("loop,{policy}")]);
    } else {
        cmd.args(["-o", &policy]);
    }
    command(cmd.arg(&source).arg(vm_dir))
        .await
        .with_context(|| format!("mounting {} at {}", source.display(), vm_dir.display()))?;
    let mounted = mount_policy(vm_dir)?
        .with_context(|| format!("{} is not a mount point after mounting", vm_dir.display()))?;
    ensure!(
        mounted.compliant(),
        "{} was mounted without {}",
        vm_dir.display(),
        mounted.missing().join(",")
    );
    Ok(())
}

/// Move this single-threaded process into a mount namespace where the kernel
/// has locked the required flags on the prepared storage mount.
///
/// Linux locks security flags while copying mounts into a mount namespace
/// owned by a less-privileged user namespace. The launcher joins that mount
/// namespace from the initial user namespace, where the kernel refuses to
/// clear those flags. The launcher then drops CAP_SYS_ADMIN so it also cannot
/// replace the attested mount. Call this before creating runtime threads:
/// `setns(2)` changes only the calling thread's mount namespace.
pub fn lock_prepared_mount(vm_dir: &Path) -> anyhow::Result<()> {
    enter_locked_mount_namespace(&[(vm_dir, MountSecurityFlags::REQUIRED)])
        .with_context(|| format!("locking mount security for {}", vm_dir.display()))?;
    drop_mount_authority()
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

/// The effective per-mount security options when `dir` is a mount point.
fn mount_policy(dir: &Path) -> anyhow::Result<Option<MountSecurity>> {
    let (pinned, policy) = pinned_mount_policy(dir)?;
    drop(pinned);
    Ok(policy)
}

fn pinned_exact_mount(dir: &Path) -> anyhow::Result<Option<PinnedDirectory>> {
    let (pinned, policy) = pinned_mount_policy(dir)?;
    Ok(policy.map(|_| pinned))
}

fn pinned_mount_policy(dir: &Path) -> anyhow::Result<(PinnedDirectory, Option<MountSecurity>)> {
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
    let security = parse_mount_security(&info, &canonical, pinned.identity)?;

    // Catch an overmount or path replacement during the mountinfo read. The
    // returned descriptor pins the exact mount selected by the kernel.
    let recheck = PinnedDirectory::open(dir)?;
    ensure!(
        pinned.identity == recheck.identity,
        "{} changed during mount verification",
        dir.display()
    );
    Ok((pinned, security))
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
struct MountSecurityFlags(u64);

impl MountSecurityFlags {
    // Linux ST_* values returned by fstatvfs(2).
    const RDONLY: Self = Self(0x1);
    const NOSUID: Self = Self(0x2);
    const NODEV: Self = Self(0x4);
    const NOEXEC: Self = Self(0x8);
    const NOATIME: Self = Self(0x400);
    const NODIRATIME: Self = Self(0x800);
    const RELATIME: Self = Self(0x1000);
    const NOSYMFOLLOW: Self = Self(0x2000);
    const REQUIRED: Self = Self(Self::NOSUID.0 | Self::NODEV.0 | Self::NOEXEC.0);

    fn contains(self, other: Self) -> bool {
        self.0 & other.0 == other.0
    }
}

impl std::ops::BitOr for MountSecurityFlags {
    type Output = Self;

    fn bitor(self, rhs: Self) -> Self::Output {
        Self(self.0 | rhs.0)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct DirectoryIdentity {
    mount_id: u64,
    device_major: u32,
    device_minor: u32,
    inode: u64,
}

struct PinnedDirectory {
    fd: std::os::fd::OwnedFd,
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
            fd,
            identity: DirectoryIdentity {
                mount_id: stat.stx_mnt_id,
                device_major: stat.stx_dev_major,
                device_minor: stat.stx_dev_minor,
                inode: stat.stx_ino,
            },
        })
    }

    fn security(&self) -> anyhow::Result<MountSecurityFlags> {
        let flags = rustix::fs::fstatvfs(&self.fd)?.f_flag;
        Ok(MountSecurityFlags(flags.bits()))
    }
}

fn set_mount_security(path: &Path, required: MountSecurityFlags) -> anyhow::Result<()> {
    let pinned = pinned_exact_mount(path)?
        .with_context(|| format!("{} is not a mount point", path.display()))?;
    set_mount_security_fd(&pinned, required)?;
    ensure!(
        pinned.security()?.contains(required),
        "{} did not retain required mount security flags",
        path.display()
    );
    Ok(())
}

fn set_mount_security_fd(
    pinned: &PinnedDirectory,
    required: MountSecurityFlags,
) -> anyhow::Result<()> {
    let security = pinned.security()? | required;
    let mut flags = rustix::mount::MountFlags::BIND;
    for (security_flag, mount_flag) in [
        (
            MountSecurityFlags::RDONLY,
            rustix::mount::MountFlags::RDONLY,
        ),
        (
            MountSecurityFlags::NOSUID,
            rustix::mount::MountFlags::NOSUID,
        ),
        (MountSecurityFlags::NODEV, rustix::mount::MountFlags::NODEV),
        (
            MountSecurityFlags::NOEXEC,
            rustix::mount::MountFlags::NOEXEC,
        ),
        (
            MountSecurityFlags::NOATIME,
            rustix::mount::MountFlags::NOATIME,
        ),
        (
            MountSecurityFlags::NODIRATIME,
            rustix::mount::MountFlags::NODIRATIME,
        ),
        (
            MountSecurityFlags::RELATIME,
            rustix::mount::MountFlags::RELATIME,
        ),
        (
            MountSecurityFlags::NOSYMFOLLOW,
            rustix::mount::MountFlags::NOSYMFOLLOW,
        ),
    ] {
        if security.contains(security_flag) {
            flags |= mount_flag;
        }
    }
    // Resolving this procfs magic link selects the mount pinned by this
    // process's O_PATH descriptor, not a pathname an attacker can exchange.
    let target = format!("/proc/{}/fd/{}", std::process::id(), pinned.fd.as_raw_fd());
    rustix::mount::mount_remount(target, flags, "")
        .context("setting mount security flags on pinned mount")
}

fn enter_locked_mount_namespace(mounts: &[(&Path, MountSecurityFlags)]) -> anyhow::Result<()> {
    // setns(2) rejects a mount-namespace change while this thread shares its
    // fs_struct with another thread. Give the launcher thread its own copy;
    // runtime threads created later inherit the locked namespace from it.
    nix::sched::unshare(nix::sched::CloneFlags::CLONE_FS)
        .context("unsharing mount namespace state")?;
    let original_namespace = File::open("/proc/thread-self/ns/mnt")?;
    let mut last_error = None;

    // Pin each selected mount once. Flag-only remounts affect these mount
    // objects but cannot redirect the descriptors to a different pathname.
    // mountinfo is used only for exact-mount selection, never as the source of
    // security flags.
    let mut pinned_mounts = Vec::with_capacity(mounts.len());
    for (path, required) in mounts {
        let mut pinned = None;
        for _ in 0..256 {
            match pinned_exact_mount(path)
                .with_context(|| format!("pinning {} before namespace copy", path.display()))
            {
                Ok(Some(candidate)) => {
                    pinned = Some(candidate);
                    break;
                }
                Ok(None) => {
                    last_error = Some(anyhow::anyhow!("{} is not a mount point", path.display()));
                }
                Err(error) => last_error = Some(error),
            }
        }
        let pinned = pinned.ok_or_else(|| {
            last_error
                .take()
                .unwrap_or_else(|| anyhow::anyhow!("failed to pin {}", path.display()))
        })?;
        // Shared here, each is a slave in the less-privileged copy: what is
        // mounted under it later (dwfsd's workspaces) appears there too, and
        // nothing mounted there comes back.
        let target = format!("/proc/{}/fd/{}", std::process::id(), pinned.fd.as_raw_fd());
        rustix::mount::mount_change(target, rustix::mount::MountPropagationFlags::SHARED)
            .with_context(|| format!("sharing {} before namespace copy", path.display()))?;
        pinned_mounts.push((*path, *required, pinned));
    }

    // A concurrent privileged remount can win between the pinned remount and the
    // namespace copy. The copied view is checked after the kernel locks it;
    // retry a bounded number of times, then fail closed.
    for _ in 0..256 {
        let prepared = pinned_mounts.iter().try_for_each(|(_, required, pinned)| {
            set_mount_security_fd(pinned, *required)?;
            ensure!(
                pinned.security()?.contains(*required),
                "pinned mount did not retain required security flags"
            );
            Ok::<_, anyhow::Error>(())
        });
        if let Err(error) = prepared {
            last_error = Some(error);
            continue;
        }

        let namespace = NamespaceChild::spawn()?;
        let enter = rustix::thread::move_into_link_name_space(
            namespace.fd.as_fd(),
            Some(rustix::thread::LinkNameSpaceType::Mount),
        );
        namespace.finish()?;
        enter.context("entering locked mount namespace")?;

        let attestation = pinned_mounts.iter().try_for_each(|(path, required, _)| {
            let policy = mount_policy(path)
                .with_context(|| format!("attesting {} after namespace copy", path.display()))?
                .with_context(|| format!("{} stopped being a mount point", path.display()))?;
            ensure!(
                policy.contains(*required),
                "{} lost required mount options {} during namespace copy",
                path.display(),
                policy.missing_required(*required).join(",")
            );
            let actual = effective_mount_security(path)
                .with_context(|| format!("checking kernel mount flags for {}", path.display()))?
                .with_context(|| format!("{} stopped being a mount point", path.display()))?;
            ensure!(
                actual.contains(*required),
                "{} lost required mount security flags during namespace copy",
                path.display()
            );
            Ok::<_, anyhow::Error>(())
        });
        match attestation {
            Ok(()) => return Ok(()),
            Err(error) => last_error = Some(error),
        }

        rustix::thread::move_into_link_name_space(
            original_namespace.as_fd(),
            Some(rustix::thread::LinkNameSpaceType::Mount),
        )
        .context("restoring original mount namespace after failed attestation")?;
    }

    Err(last_error.unwrap_or_else(|| anyhow::anyhow!("mount security attestation failed")))
}

fn drop_mount_authority() -> anyhow::Result<()> {
    use rustix::thread::{CapabilitySet, capabilities, set_capabilities};

    let capability = CapabilitySet::SYS_ADMIN;
    if rustix::thread::capability_is_in_bounding_set(capability)? {
        rustix::thread::remove_capability_from_bounding_set(capability)
            .context("dropping CAP_SYS_ADMIN from the bounding set")?;
    }
    rustix::thread::configure_capability_in_ambient_set(capability, false)
        .context("dropping ambient CAP_SYS_ADMIN")?;

    let mut sets = capabilities(None)?;
    sets.effective.remove(capability);
    sets.permitted.remove(capability);
    sets.inheritable.remove(capability);
    set_capabilities(None, sets).context("dropping CAP_SYS_ADMIN")?;

    let sets = capabilities(None)?;
    ensure!(
        !sets.effective.contains(capability)
            && !sets.permitted.contains(capability)
            && !sets.inheritable.contains(capability)
            && !rustix::thread::capability_is_in_bounding_set(capability)?,
        "CAP_SYS_ADMIN remained available after storage preparation"
    );
    Ok(())
}

fn effective_mount_security(path: &Path) -> anyhow::Result<Option<MountSecurityFlags>> {
    pinned_exact_mount(path)?
        .map(|pinned| pinned.security())
        .transpose()
}

struct NamespaceChild {
    child: Child,
    stdin: Option<ChildStdin>,
    fd: File,
}

impl NamespaceChild {
    fn spawn() -> anyhow::Result<Self> {
        let current = std::fs::metadata("/proc/thread-self/ns/mnt")?;
        let mut child = std::process::Command::new("unshare")
            .args([
                "--user",
                "--map-root-user",
                "--mount",
                "--propagation",
                "unchanged",
                "--",
                "sh",
                "-c",
                "IFS= read -r _ || :",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .context("starting locked mount namespace helper")?;
        let stdin = child.stdin.take();

        for _ in 0..1000 {
            if let Some(status) = child.try_wait()? {
                let output = child.wait_with_output()?;
                bail!(
                    "mount namespace helper exited {status}: {}",
                    String::from_utf8_lossy(&output.stderr).trim()
                );
            }
            let path = format!("/proc/{}/ns/mnt", child.id());
            if let Ok(fd) = File::open(&path) {
                let metadata = fd.metadata()?;
                if (metadata.dev(), metadata.ino()) != (current.dev(), current.ino()) {
                    return Ok(Self { child, stdin, fd });
                }
            }
            thread::sleep(Duration::from_millis(1));
        }

        drop(stdin);
        let output = child.wait_with_output()?;
        bail!(
            "mount namespace helper did not become ready: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        )
    }

    fn finish(mut self) -> anyhow::Result<()> {
        drop(self.stdin.take());
        let output = self.child.wait_with_output()?;
        ensure!(
            output.status.success(),
            "mount namespace helper exited {}: {}",
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        );
        Ok(())
    }
}

#[derive(Debug)]
struct MountRecord {
    parent_id: u64,
    device_major: u32,
    device_minor: u32,
    mount_point: Vec<u8>,
    security: MountSecurity,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct MountSecurity {
    effective: [bool; WORKSPACE_MOUNT_POLICY.len()],
}

impl MountSecurity {
    fn compliant(self) -> bool {
        self.effective.into_iter().all(|effective| effective)
    }

    fn contains(self, required: MountSecurityFlags) -> bool {
        self.missing_required(required).is_empty()
    }

    fn missing(self) -> Vec<&'static str> {
        self.missing_required(MountSecurityFlags::REQUIRED)
    }

    fn missing_required(self, required: MountSecurityFlags) -> Vec<&'static str> {
        WORKSPACE_MOUNT_POLICY
            .into_iter()
            .zip(self.effective)
            .filter_map(|(option, effective)| {
                let flag = match option {
                    "nodev" => MountSecurityFlags::NODEV,
                    "nosuid" => MountSecurityFlags::NOSUID,
                    "noexec" => MountSecurityFlags::NOEXEC,
                    _ => unreachable!("unknown workspace mount policy option"),
                };
                (required.contains(flag) && !effective).then_some(option)
            })
            .collect()
    }
}

fn parse_mount_security(
    info: &[u8],
    target: &Path,
    target_identity: DirectoryIdentity,
) -> anyhow::Result<Option<MountSecurity>> {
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

        let options: HashSet<_> = options.split(|byte| *byte == b',').collect();
        ensure!(
            mounts
                .insert(
                    mount_id,
                    MountRecord {
                        parent_id,
                        device_major,
                        device_minor,
                        mount_point,
                        security: MountSecurity {
                            effective: WORKSPACE_MOUNT_POLICY
                                .map(|option| options.contains(option.as_bytes())),
                        },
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
    Ok((resolved.mount_point == target).then_some(resolved.security))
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
        fs::OpenOptions,
        os::unix::{
            ffi::OsStrExt,
            fs::{PermissionsExt, symlink},
            process::CommandExt,
        },
        path::{Path, PathBuf},
        process::{Child, Stdio},
        thread,
        time::Duration,
    };

    use super::{
        DirectoryIdentity, MountSecurity, MountSecurityFlags, drop_mount_authority,
        effective_mount_security, enter_locked_mount_namespace,
    };

    fn parse_mount_security(
        info: &[u8],
        target: &Path,
        mount_id: u64,
    ) -> anyhow::Result<Option<MountSecurity>> {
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
        super::parse_mount_security(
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

    const SECURE: MountSecurity = MountSecurity {
        effective: [true, true, true],
    };

    const INSECURE: MountSecurity = MountSecurity {
        effective: [false, false, false],
    };

    fn target(bytes: &[u8]) -> &Path {
        Path::new(OsStr::from_bytes(bytes))
    }

    #[test]
    fn kernel_mount_id_selects_visible_exact_stack_entry() {
        let info = b"29 1 8:1 / / rw,relatime - ext4 /dev/root rw\n\
                     30 29 8:2 / /srv/vms rw,nodev - ext4 /dev/lower rw\n\
                     31 30 8:3 / /srv/vms rw,relatime - ext4 /dev/visible rw,nodev\n";

        assert_eq!(
            parse_mount_security(info, Path::new("/srv/vms"), 31).unwrap(),
            Some(INSECURE)
        );
    }

    #[test]
    fn three_layer_exact_stack_uses_kernel_selected_mount() {
        let info = b"40 1 0:40 / /srv/vms rw - tmpfs tmpfs rw,nodev,nosuid,noexec\n\
                     41 40 0:41 / /srv/vms rw - tmpfs tmpfs rw,nodev,nosuid,noexec\n\
                     42 41 0:42 / /srv/vms rw,nodev,nosuid,noexec - tmpfs tmpfs rw\n";

        assert_eq!(
            parse_mount_security(info, Path::new("/srv/vms"), 42).unwrap(),
            Some(SECURE)
        );
    }

    #[test]
    fn hidden_descendant_cannot_attest_visible_ancestor() {
        let info = b"1 1 8:1 / / rw - ext4 /dev/root rw\n\
                     10 1 0:10 / /srv rw - tmpfs lower rw\n\
                     11 10 0:11 / /srv/vms rw,nodev - tmpfs hidden rw\n\
                     12 10 0:12 / /srv rw - tmpfs visible rw\n";

        assert_eq!(
            parse_mount_security(info, Path::new("/srv/vms"), 12).unwrap(),
            None
        );
    }

    #[test]
    fn target_on_ancestor_mount_is_not_a_mountpoint() {
        let info = b"1 1 8:1 / / rw,nodev - ext4 /dev/root rw\n\
                     10 1 0:10 / /srv rw,nodev - tmpfs tmpfs rw\n";

        assert_eq!(
            parse_mount_security(info, Path::new("/srv/vms"), 10).unwrap(),
            None
        );
    }

    #[test]
    fn accepts_root_self_parent_and_chroot_missing_parent() {
        let root = b"1 1 8:1 / / rw,nodev,nosuid,noexec - ext4 /dev/root rw\n";
        assert_eq!(
            parse_mount_security(root, Path::new("/"), 1).unwrap(),
            Some(SECURE)
        );

        let chroot = b"10 999 8:1 /jail / rw - ext4 /dev/root rw\n\
                       11 10 0:11 / /vms rw,nodev,nosuid,noexec - tmpfs tmpfs rw\n";
        assert_eq!(
            parse_mount_security(chroot, Path::new("/vms"), 11).unwrap(),
            Some(SECURE)
        );
    }

    #[test]
    fn decodes_non_utf8_and_all_mountinfo_path_escapes() {
        let info =
            b"50 1 0:50 / /vm\\040dir\\011tab\\012line\\134slash\xff rw,nodev,nosuid,noexec - tmpfs tmpfs rw\n";
        let path = target(b"/vm dir\ttab\nline\\slash\xff");

        assert_eq!(parse_mount_security(info, path, 50).unwrap(), Some(SECURE));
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
                parse_mount_security(info, Path::new("/srv/vms"), 60).is_err(),
                "accepted malformed mountinfo: {}",
                String::from_utf8_lossy(info)
            );
        }
    }

    #[test]
    fn rejects_duplicate_mount_ids_as_ambiguous() {
        let info = b"70 1 8:1 / /srv/vms rw,nodev - ext4 /dev/sda rw\n\
                     070 1 8:2 / /srv/vms rw - ext4 /dev/sdb rw\n";

        assert!(parse_mount_security(info, Path::new("/srv/vms"), 70).is_err());
    }

    #[test]
    fn rejects_missing_overflowed_and_inconsistent_kernel_mount_ids() {
        let info = b"75 75 8:1 / / rw - ext4 /dev/sda rw\n\
                     76 75 8:2 / /srv rw - ext4 /dev/sdb rw\n";
        assert!(parse_mount_security(info, Path::new("/srv/vms"), 77).is_err());
        assert!(parse_mount_security(info, Path::new("/other"), 76).is_err());

        let overflow = b"18446744073709551616 1 8:1 / / rw - ext4 /dev/sda rw\n";
        assert!(parse_mount_security(overflow, Path::new("/"), u64::MAX).is_err());
    }

    #[test]
    fn rejects_oversized_numbers_and_selected_device_mismatch() {
        let oversized_mount = b"111111111111111111111 1 8:1 / / rw - ext4 /dev/root rw\n";
        assert!(parse_mount_security(oversized_mount, Path::new("/"), 1).is_err());

        let oversized_major = b"1 1 11111111111:1 / / rw - ext4 /dev/root rw\n";
        assert!(parse_mount_security(oversized_major, Path::new("/"), 1).is_err());

        let oversized_minor = b"1 1 8:11111111111 / / rw - ext4 /dev/root rw\n";
        assert!(parse_mount_security(oversized_minor, Path::new("/"), 1).is_err());

        let overflowing_device = b"1 1 4294967296:1 / / rw - ext4 /dev/root rw\n";
        assert!(parse_mount_security(overflowing_device, Path::new("/"), 1).is_err());

        let info = b"1 1 8:1 / / rw,nodev - ext4 /dev/root rw\n";
        assert!(
            super::parse_mount_security(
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

        assert!(parse_mount_security(cycle, Path::new("/a"), 80).is_err());
    }

    #[test]
    fn reads_the_full_policy_only_from_per_mount_options() {
        let per_mount =
            b"90 1 8:1 / /srv/vms rw,nodev,nosuid,noexec - ext4 /dev/sda rw,dev,suid,exec\n";
        let superblock =
            b"91 1 8:1 / /srv/vms rw,dev,suid,exec - ext4 /dev/sda rw,nodev,nosuid,noexec\n";
        let partial = b"92 1 8:1 / /srv/vms rw,nodev,nosuid - ext4 /dev/sda rw,noexec\n";

        assert_eq!(
            parse_mount_security(per_mount, Path::new("/srv/vms"), 90).unwrap(),
            Some(SECURE)
        );
        assert_eq!(
            parse_mount_security(superblock, Path::new("/srv/vms"), 91).unwrap(),
            Some(INSECURE)
        );
        assert_eq!(
            parse_mount_security(partial, Path::new("/srv/vms"), 92).unwrap(),
            Some(MountSecurity {
                effective: [true, true, false],
            })
        );
    }

    #[test]
    fn parses_realistic_mountinfo_with_optional_fields() {
        let info = b"25 24 0:22 / /proc rw,nosuid,nodev,noexec,relatime shared:5 - proc proc rw\n\
                     36 25 0:32 / /run/user/1000 rw,nosuid,nodev,relatime shared:17 master:1 propagate_from:2 - tmpfs tmpfs rw,size=1024k,mode=700,uid=1000,gid=1000\n\
                     52 25 8:17 /var/lib/vms /var/lib/anastro\\040host/vms rw,relatime - ext4 /dev/nvme0n1p1 rw,errors=remount-ro\n";

        assert_eq!(
            parse_mount_security(info, Path::new("/run/user/1000"), 36).unwrap(),
            Some(MountSecurity {
                effective: [true, true, false],
            })
        );
        assert_eq!(
            parse_mount_security(info, Path::new("/var/lib/anastro host/vms"), 52).unwrap(),
            Some(INSECURE)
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
            assert!(!super::mount_policy(&lower).unwrap().unwrap().compliant());
            std::fs::create_dir(lower.join("vms")).unwrap();
            mount(
                &["-t", "tmpfs", "-o", "nodev,nosuid,noexec", "tmpfs"],
                &lower.join("vms"),
            );
            assert!(
                super::mount_policy(&lower.join("vms"))
                    .unwrap()
                    .unwrap()
                    .compliant()
            );
            mount(&["-t", "tmpfs", "-o", "dev", "tmpfs"], &upper);
            std::fs::create_dir(upper.join("vms")).unwrap();
            mount(&["--bind", upper.to_str().unwrap()], &lower);

            assert!(!super::mount_policy(&lower).unwrap().unwrap().compliant());
            assert_eq!(super::mount_policy(&lower.join("vms")).unwrap(), None);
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
    #[ignore = "requires a privileged disposable Linux container"]
    fn privileged_remount_races_cannot_drop_locked_security_flags() {
        const CHILD: &str = "ANASTRO_MOUNT_SECURITY_BEHAVIOR_CHILD";
        if std::env::var_os(CHILD).is_some() {
            assert_eq!(rustix::process::geteuid().as_raw(), 65534);
            return;
        }

        assert_eq!(
            rustix::process::geteuid().as_raw(),
            0,
            "test must run as root"
        );
        let temp = tempfile::tempdir().unwrap();
        std::fs::set_permissions(temp.path(), std::fs::Permissions::from_mode(0o755)).unwrap();
        let nodev = temp.path().join("nodev");
        let noexec = temp.path().join("noexec");
        let nosuid = temp.path().join("nosuid");
        let combined = temp.path().join("combined");
        for path in [&nodev, &noexec, &nosuid, &combined] {
            std::fs::create_dir(path).unwrap();
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        mount(&["-t", "tmpfs", "-o", "nodev,exec,suid", "tmpfs"], &nodev);
        mount(&["-t", "tmpfs", "-o", "dev,noexec,suid", "tmpfs"], &noexec);
        mount(&["-t", "tmpfs", "-o", "dev,exec,nosuid", "tmpfs"], &nosuid);
        mount(&["-t", "tmpfs", "-o", "dev,exec,suid", "tmpfs"], &combined);

        let identity = super::PinnedDirectory::open(&combined).unwrap().identity;
        let forged = temp.path().join("forged-mountinfo");
        std::fs::write(
            &forged,
            format!(
                "{id} {id} {major}:{minor} / {target} rw,nodev,nosuid,noexec - tmpfs tmpfs rw\n",
                id = identity.mount_id,
                major = identity.device_major,
                minor = identity.device_minor,
                target = combined.display(),
            ),
        )
        .unwrap();
        let process_mountinfo = PathBuf::from(format!("/proc/{}/mountinfo", std::process::id()));
        mount(&["--bind", forged.to_str().unwrap()], &process_mountinfo);
        assert!(
            !super::mount_policy(&combined).unwrap().unwrap().compliant(),
            "a forged process-level mountinfo file hid an unsafe live mount"
        );

        let device = nodev.join("null");
        let status = std::process::Command::new("mknod")
            .arg(&device)
            .args(["c", "1", "3"])
            .status()
            .unwrap();
        assert!(status.success(), "creating device node failed");

        let executable = std::env::current_exe().unwrap();
        let noexec_binary = noexec.join("test-bin");
        let nosuid_binary = nosuid.join("test-bin");
        std::fs::copy(&executable, &noexec_binary).unwrap();
        std::fs::copy(&executable, &nosuid_binary).unwrap();
        std::fs::set_permissions(&noexec_binary, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::set_permissions(&nosuid_binary, std::fs::Permissions::from_mode(0o4755)).unwrap();

        let stop = temp.path().join("keep-remounting");
        std::fs::write(&stop, b"").unwrap();
        mount(&["--make-shared"], &nodev);
        mount(&["--make-private"], &nodev);
        let _remounts = RemountLoop::start(&stop, &nodev, &noexec, &nosuid, &combined);

        enter_locked_mount_namespace(&[
            (&nodev, MountSecurityFlags::NODEV),
            (&noexec, MountSecurityFlags::NOEXEC),
            (&nosuid, MountSecurityFlags::NOSUID),
            (&combined, MountSecurityFlags::REQUIRED),
        ])
        .unwrap();

        thread::sleep(Duration::from_millis(200));
        assert_security(&nodev, MountSecurityFlags::NODEV);
        assert_security(&noexec, MountSecurityFlags::NOEXEC);
        assert_security(&nosuid, MountSecurityFlags::NOSUID);
        assert_security(&combined, MountSecurityFlags::REQUIRED);
        assert!(super::mount_policy(&combined).unwrap().unwrap().compliant());

        assert!(!remount(&nodev, "remount,bind,dev"));
        assert!(!remount(&noexec, "remount,bind,exec"));
        assert!(!remount(&nosuid, "remount,bind,suid"));
        assert!(!remount(&combined, "remount,bind,dev,suid,exec"));

        let _ = std::process::Command::new("mount")
            .arg("--make-shared")
            .arg(&nodev)
            .status();
        let _ = std::process::Command::new("mount")
            .arg("--make-private")
            .arg(&nodev)
            .status();
        assert_security(&nodev, MountSecurityFlags::NODEV);

        let nested = std::process::Command::new("unshare")
            .args([
                "--user",
                "--map-root-user",
                "--mount",
                "--propagation",
                "unchanged",
                "mount",
                "-o",
                "remount,bind,dev",
            ])
            .arg(&nodev)
            .status()
            .unwrap();
        assert!(!nested.success(), "nested user namespace removed nodev");

        drop_mount_authority().unwrap();
        assert!(!remount(&nodev, "remount,bind,dev"));
        let overmount = std::process::Command::new("mount")
            .args(["-t", "tmpfs", "tmpfs"])
            .arg(&nodev)
            .status()
            .unwrap();
        assert!(
            !overmount.success(),
            "hostagent retained authority to replace the attested mount"
        );

        let device_error = OpenOptions::new()
            .read(true)
            .write(true)
            .open(&device)
            .unwrap_err();
        assert_eq!(device_error.kind(), std::io::ErrorKind::PermissionDenied);

        let noexec_error = std::process::Command::new(&noexec_binary)
            .args([
                "--exact",
                "storage::tests::privileged_remount_races_cannot_drop_locked_security_flags",
            ])
            .status()
            .unwrap_err();
        assert_eq!(noexec_error.kind(), std::io::ErrorKind::PermissionDenied);

        let output = std::process::Command::new(&nosuid_binary)
            .args([
                "--exact",
                "storage::tests::privileged_remount_races_cannot_drop_locked_security_flags",
            ])
            .env(CHILD, "1")
            .uid(65534)
            .gid(65534)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "nosuid behavior child failed:\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }

    struct RemountLoop {
        child: Child,
        stop: PathBuf,
    }

    impl RemountLoop {
        fn start(stop: &Path, nodev: &Path, noexec: &Path, nosuid: &Path, combined: &Path) -> Self {
            let script = r#"
while test -e "$1"; do
    mount -o remount,bind,dev "$2" || exit 10
    mount -o remount,bind,exec "$3" || exit 11
    mount -o remount,bind,suid "$4" || exit 12
    mount -o remount,bind,dev,suid,exec "$5" || exit 13
    mount -o remount,bind,nodev "$2" || exit 15
    mount -o remount,bind,noexec "$3" || exit 16
    mount -o remount,bind,nosuid "$4" || exit 17
    mount -o remount,bind,nodev,nosuid,noexec "$5" || exit 18
    sleep 0.01
done
"#;
            let child = std::process::Command::new("sh")
                .arg("-c")
                .arg(script)
                .arg("remount-loop")
                .arg(stop)
                .arg(nodev)
                .arg(noexec)
                .arg(nosuid)
                .arg(combined)
                .stdout(Stdio::null())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap();
            Self {
                child,
                stop: stop.to_owned(),
            }
        }
    }

    impl Drop for RemountLoop {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.stop);
            let status = self.child.wait().expect("waiting for remount loop");
            assert!(status.success(), "remount loop failed: {status}");
        }
    }

    fn assert_security(path: &Path, required: MountSecurityFlags) {
        assert!(
            effective_mount_security(path)
                .unwrap()
                .expect("path must remain a mount point")
                .contains(required),
            "{} lost {required:?}",
            path.display()
        );
    }

    fn remount(path: &Path, options: &str) -> bool {
        std::process::Command::new("mount")
            .args(["-o", options])
            .arg(path)
            .status()
            .unwrap()
            .success()
    }

    /// dwfsd mounts each workspace under the locked mount after the host
    /// agent has entered its copy; the host agent reads them there.
    #[cfg(target_os = "linux")]
    #[test]
    fn privileged_later_mounts_reach_the_locked_namespace_and_none_leave_it() {
        const CHILD: &str = "ANASTRO_MOUNT_PROPAGATION_CHILD";
        if std::env::var_os(CHILD).is_none() {
            if !running_as_root() {
                eprintln!("skipping privileged mount propagation test: root is required");
                return;
            }
            let output = std::process::Command::new("unshare")
                .args(["--mount", "--propagation", "private"])
                .arg(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "storage::tests::privileged_later_mounts_reach_the_locked_namespace_and_none_leave_it",
                    "--nocapture",
                ])
                .env(CHILD, "1")
                .output()
                .expect("starting the disposable mount namespace");
            assert!(
                output.status.success(),
                "namespace child failed:\nstdout:\n{}\nstderr:\n{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            return;
        }

        use std::os::fd::AsRawFd;
        if let Ok(entries) = std::fs::read_dir("/run/docker/netns") {
            for entry in entries.flatten() {
                let _ = std::process::Command::new("umount")
                    .arg("--lazy")
                    .arg(entry.path())
                    .status();
            }
        }
        let temp = tempfile::tempdir().unwrap();
        std::fs::set_permissions(temp.path(), std::fs::Permissions::from_mode(0o755)).unwrap();
        let vms = temp.path().join("vms");
        std::fs::create_dir(&vms).unwrap();
        mount(&["-t", "tmpfs", "-o", "nodev,nosuid,noexec", "tmpfs"], &vms);
        for d in ["later", "inside"] {
            std::fs::create_dir(vms.join(d)).unwrap();
        }
        let original = std::fs::File::open("/proc/thread-self/ns/mnt").unwrap();
        let original_path = format!("/proc/{}/fd/{}", std::process::id(), original.as_raw_fd());

        enter_locked_mount_namespace(&[(&vms, MountSecurityFlags::REQUIRED)]).unwrap();

        // Mounted where dwfsd runs, after the copy.
        let status = std::process::Command::new("nsenter")
            .arg(format!("--mount={original_path}"))
            .args(["mount", "-t", "tmpfs", "tmpfs"])
            .arg(vms.join("later"))
            .status()
            .unwrap();
        assert!(status.success(), "mounting in the original namespace");
        let seen = std::process::Command::new("mountpoint")
            .arg("-q")
            .arg(vms.join("later"))
            .status()
            .unwrap();
        assert!(
            seen.success(),
            "the later mount isn't in the locked namespace"
        );

        // Mounted in the copy: the original never sees it.
        mount(&["-t", "tmpfs", "tmpfs"], &vms.join("inside"));
        let status = std::process::Command::new("nsenter")
            .arg(format!("--mount={original_path}"))
            .arg("mountpoint")
            .arg("-q")
            .arg(vms.join("inside"))
            .status()
            .unwrap();
        assert!(
            !status.success(),
            "a mount in the locked namespace leaked out"
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn privileged_bind_remount_enforces_workspace_policy_on_one_mount() {
        const CHILD: &str = "ANASTRO_MOUNT_POLICY_NAMESPACE_CHILD";
        if std::env::var_os(CHILD).is_some() {
            privileged_policy_child();
            return;
        }
        if !running_as_root() {
            eprintln!("skipping privileged mount policy test: root is required");
            return;
        }

        let output = std::process::Command::new("unshare")
            .args(["--mount", "--propagation", "private"])
            .arg(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "storage::tests::privileged_bind_remount_enforces_workspace_policy_on_one_mount",
                "--nocapture",
            ])
            .env(CHILD, "1")
            .output()
            .expect("starting the disposable mount namespace");
        assert!(
            output.status.success(),
            "namespace child failed:\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }

    #[cfg(target_os = "linux")]
    fn privileged_policy_child() {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        use std::os::unix::process::CommandExt;

        assert!(running_as_root(), "namespace child must run as root");
        // A Colima VM can expose Docker network namespace handles whose
        // mountinfo roots are `net:[id]`, which the production parser rejects
        // as malformed. They are unrelated to hostagent storage, so detach
        // them from this disposable namespace before exercising attestation.
        if let Ok(entries) = std::fs::read_dir("/run/docker/netns") {
            for entry in entries.flatten() {
                let _ = std::process::Command::new("umount")
                    .arg("--lazy")
                    .arg(entry.path())
                    .status();
            }
        }
        let temp = tempfile::tempdir().unwrap();
        std::fs::set_permissions(temp.path(), std::fs::Permissions::from_mode(0o755)).unwrap();
        let source = temp.path().join("source");
        let target = temp.path().join("target");
        let direct = temp.path().join("direct");
        std::fs::create_dir_all(&source).unwrap();
        std::fs::create_dir_all(&target).unwrap();
        std::fs::create_dir_all(&direct).unwrap();
        mount(
            &["-t", "tmpfs", "-o", "mode=0777,dev,suid,exec", "tmpfs"],
            &source,
        );
        mount(
            &["-t", "tmpfs", "-o", "mode=0777,dev,suid,exec", "tmpfs"],
            &direct,
        );
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(super::prepare(
                &direct,
                Some(Path::new("/unused-existing-mount-source")),
                None,
            ))
            .unwrap();
        assert!(super::mount_policy(&direct).unwrap().unwrap().compliant());

        let setuid = source.join("setuid-id");
        std::fs::copy("/usr/bin/id", &setuid).unwrap();
        std::fs::set_permissions(&setuid, std::fs::Permissions::from_mode(0o4755)).unwrap();
        let binary = source.join("ordinary-binary");
        std::fs::copy("/usr/bin/true", &binary).unwrap();
        std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o755)).unwrap();
        let script = source.join("ordinary-script");
        std::fs::write(&script, b"#!/bin/sh\nprintf script-ran\n").unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        let device = source.join("null-device");
        let status = std::process::Command::new("mknod")
            .arg(&device)
            .args(["c", "1", "3"])
            .status()
            .unwrap();
        assert!(status.success(), "creating the character device failed");
        std::fs::set_permissions(&device, std::fs::Permissions::from_mode(0o666)).unwrap();

        mount(&["--bind", source.to_str().unwrap()], &target);
        assert_eq!(
            std::fs::metadata(&source).unwrap().dev(),
            std::fs::metadata(&target).unwrap().dev(),
            "the bind views must use the same superblock"
        );
        assert_ne!(
            super::PinnedDirectory::open(&source)
                .unwrap()
                .identity
                .mount_id,
            super::PinnedDirectory::open(&target)
                .unwrap()
                .identity
                .mount_id,
            "the bind target must be a distinct mount"
        );

        let mut id = std::process::Command::new(&setuid);
        id.arg("-u").uid(65534).gid(65534);
        let output = id.output().expect("executing setuid binary on source");
        assert!(output.status.success());
        assert_eq!(output.stdout, b"0\n", "source mount must begin suid+exec");
        let mut ordinary_binary = std::process::Command::new(&binary);
        ordinary_binary.uid(65534).gid(65534);
        assert!(ordinary_binary.status().unwrap().success());
        let mut ordinary_script = std::process::Command::new(&script);
        ordinary_script.uid(65534).gid(65534);
        let output = ordinary_script.output().unwrap();
        assert!(output.status.success());
        assert_eq!(output.stdout, b"script-ran");

        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(super::prepare(
                &target,
                Some(Path::new("/unused-existing-mount-source")),
                None,
            ))
            .unwrap();

        assert!(super::mount_policy(&target).unwrap().unwrap().compliant());
        assert!(
            !super::mount_policy(&source).unwrap().unwrap().compliant(),
            "the bind remount must not change the source mount"
        );

        for executable in [
            target.join("setuid-id"),
            target.join("ordinary-binary"),
            target.join("ordinary-script"),
        ] {
            let mut command = std::process::Command::new(executable);
            command.uid(65534).gid(65534);
            let error = command.output().unwrap_err();
            assert_eq!(error.kind(), std::io::ErrorKind::PermissionDenied);
        }

        mount(&["-o", "remount,bind,nodev,nosuid,exec"], &target);
        assert_eq!(
            super::mount_policy(&target).unwrap(),
            Some(super::MountSecurity {
                effective: [true, true, false],
            })
        );
        let mut id = std::process::Command::new(target.join("setuid-id"));
        id.arg("-u").uid(65534).gid(65534);
        let output = id.output().expect("executing through nosuid mount");
        assert!(output.status.success());
        assert_eq!(output.stdout, b"65534\n");

        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(super::prepare(
                &target,
                Some(Path::new("/unused-existing-mount-source")),
                None,
            ))
            .unwrap();
        assert!(super::mount_policy(&target).unwrap().unwrap().compliant());

        let mut source_device = std::process::Command::new("head");
        source_device
            .args(["-c", "1"])
            .arg(&device)
            .uid(65534)
            .gid(65534);
        assert!(source_device.status().unwrap().success());
        let mut target_device = std::process::Command::new("head");
        target_device
            .args(["-c", "1"])
            .arg(target.join("null-device"))
            .uid(65534)
            .gid(65534);
        assert!(!target_device.status().unwrap().success());

        let mut normal_io = std::process::Command::new("/bin/sh");
        normal_io
            .args([
                "-c",
                "printf normal-io > \"$TARGET/data\" && cat \"$TARGET/data\"",
            ])
            .env("TARGET", &target)
            .uid(65534)
            .gid(65534);
        let output = normal_io.output().unwrap();
        assert!(output.status.success());
        assert_eq!(output.stdout, b"normal-io");
    }

    #[cfg(target_os = "linux")]
    fn running_as_root() -> bool {
        std::fs::read_to_string("/proc/self/status")
            .ok()
            .and_then(|status| {
                status
                    .lines()
                    .find(|line| line.starts_with("Uid:"))
                    .and_then(|line| line.split_ascii_whitespace().nth(1))
                    .and_then(|uid| uid.parse::<u32>().ok())
            })
            == Some(0)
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
        assert!(!super::mount_policy(&target).unwrap().unwrap().compliant());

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
        assert!(!super::mount_policy(&target).unwrap().unwrap().compliant());
        unmount(&proc_process_mountinfo);

        // The path actually consumed by the new verifier is protected by
        // RESOLVE_NO_XDEV and rejects the same substitution.
        mount(
            &["--bind", forged.to_str().unwrap()],
            &proc_thread_mountinfo,
        );
        assert!(super::mount_policy(&target).is_err());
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
