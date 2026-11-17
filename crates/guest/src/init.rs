//! PID 1 of the guest image. The image's root is read-only (erofs); init
//! puts a writable overlay over it, upper layer on the machine's own disk
//! (`/dev/vdb`, formatted on first boot) or, without one, in memory, so the
//! machine looks like an ordinary Linux box whose changes outside the
//! workspace stay on its host. The workspace is the host's virtiofs share
//! (§13.15). Then it starts the agent, restarts it if it dies, and reaps
//! orphans.
//!
//! Kernel command line: `anastro.disk=<dev>` (default `/dev/vdb`),
//! `anastro.hostname=<name>`, `anastro.dns=<ip>[,<ip>...]`, and
//! `anastro.ca=<base64 DER>`, the machine's package firewall CA, which init
//! adds to the system's trusted certificates (`docs/package-firewall.md`).
//! The network is the kernel's own `ip=` configuration, which also brings up
//! `lo`: without it, not even that is up.

use std::collections::{HashMap, HashSet};
use std::ffi::{CString, OsString};
use std::fs;
use std::io::{self, Read, Seek};
use std::os::fd::{AsRawFd, OwnedFd};
use std::os::unix::fs::symlink;
use std::path::Path;
use std::time::Duration;

use anastro_agent_proto::WORKSPACE_MOUNT_POLICY;
use anyhow::Context;
use rustix::io::Errno;
use rustix::mount::{MountFlags, UnmountFlags, mount, mount_move, mount_remount, unmount};
use rustix::process::{WaitOptions, chroot, pivot_root, wait};

use crate::agent::{WORKSPACE, log};

const RW: &str = "/.anastro/rw";
const NEW_ROOT: &str = "/.anastro/root";

pub fn run() -> ! {
    if let Err(e) = setup() {
        // An agent on a read-only root is still more use than a hung VM.
        log(format!("init: {e:#}"));
    }
    let exe = std::env::current_exe().unwrap_or_else(|_| "/usr/bin/anastro-guest".into());
    loop {
        let agent = match std::process::Command::new(&exe).spawn() {
            Ok(child) => child.id() as i32,
            Err(e) => {
                log(format!("init: starting the agent: {e}"));
                std::thread::sleep(Duration::from_secs(1));
                continue;
            }
        };
        loop {
            match wait(WaitOptions::empty()) {
                Ok(Some((pid, status))) if pid.as_raw_nonzero().get() == agent => {
                    log(format!(
                        "init: the agent exited ({status:?}); restarting it"
                    ));
                    break;
                }
                Ok(_) => {}
                Err(Errno::INTR) => {}
                Err(e) => {
                    log(format!("init: wait: {e}"));
                    std::thread::sleep(Duration::from_secs(1));
                    break;
                }
            }
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}

fn setup() -> anyhow::Result<()> {
    mount_fs("proc", "/proc", "proc", nodev_noexec(), "")?;
    // The kernel mounts it itself with CONFIG_DEVTMPFS_MOUNT.
    mount_fs("devtmpfs", "/dev", "devtmpfs", MountFlags::NOSUID, "")?;
    let cmdline = cmdline()?;

    if let Err(e) = overlay_root(&cmdline) {
        log(format!(
            "init: no writable root, the image's is read-only: {e:#}"
        ));
    }

    mount_fs("proc", "/proc", "proc", nodev_noexec(), "")?;
    mount_fs("sysfs", "/sys", "sysfs", nodev_noexec(), "")?;
    mount_fs("devtmpfs", "/dev", "devtmpfs", MountFlags::NOSUID, "")?;
    mkdir("/dev/pts")?;
    mount_fs(
        "devpts",
        "/dev/pts",
        "devpts",
        MountFlags::NOSUID | MountFlags::NOEXEC,
        "gid=5,mode=620,ptmxmode=666",
    )?;
    mkdir("/dev/shm")?;
    mount_fs("tmpfs", "/dev/shm", "tmpfs", nodev_noexec(), "mode=1777")?;
    mount_fs("tmpfs", "/run", "tmpfs", nodev_noexec(), "mode=755")?;
    mount_fs(
        "tmpfs",
        "/tmp",
        "tmpfs",
        MountFlags::NOSUID | MountFlags::NODEV,
        "mode=1777",
    )?;
    let _ = mount_fs("cgroup2", "/sys/fs/cgroup", "cgroup2", nodev_noexec(), "");
    for (link, target) in [
        ("/dev/fd", "/proc/self/fd"),
        ("/dev/stdin", "/proc/self/fd/0"),
        ("/dev/stdout", "/proc/self/fd/1"),
        ("/dev/stderr", "/proc/self/fd/2"),
    ] {
        let _ = symlink(target, link);
    }

    if let Some(name) = cmdline.get("anastro.hostname") {
        rustix::system::sethostname(name.as_bytes())?;
        let _ = fs::write("/etc/hostname", format!("{name}\n"));
        let _ = fs::write(
            "/etc/hosts",
            format!("127.0.0.1 localhost\n::1 localhost\n127.0.1.1 {name}\n"),
        );
    }
    if let Some(dns) = cmdline.get("anastro.dns") {
        let conf: String = dns
            .split(',')
            .map(|ip| format!("nameserver {ip}\n"))
            .collect();
        let _ = fs::write("/etc/resolv.conf", conf);
    }
    if let Err(e) = trust_egress_ca(cmdline.get("anastro.ca").map(String::as_str)) {
        log(format!("init: the package firewall's CA: {e:#}"));
    }

    if let Err(e) = register_image() {
        log(format!("init: registering the image's store paths: {e:#}"));
    }

    mkdir(WORKSPACE)?;
    if let Err(e) = mount_fs(
        "workspace",
        WORKSPACE,
        "virtiofs",
        workspace_mount_flags(),
        "",
    ) {
        log(format!("init: no workspace: {e:#}"));
    }
    Ok(())
}

fn nodev_noexec() -> MountFlags {
    MountFlags::NOSUID | MountFlags::NODEV | MountFlags::NOEXEC
}

fn workspace_mount_flags() -> MountFlags {
    WORKSPACE_MOUNT_POLICY
        .into_iter()
        .fold(MountFlags::empty(), |flags, option| {
            flags
                | match option {
                    "nodev" => MountFlags::NODEV,
                    "nosuid" => MountFlags::NOSUID,
                    "noexec" => MountFlags::NOEXEC,
                    _ => unreachable!("unknown workspace mount policy option"),
                }
        })
}

/// Mounts, accepting an existing mount only when it is the one requested.
fn mount_fs(
    src: &str,
    target: &str,
    fstype: &str,
    flags: MountFlags,
    data: &str,
) -> anyhow::Result<()> {
    let target =
        MountTarget::open(target).with_context(|| format!("opening {target} for mount"))?;
    mount_pinned_fs(&target, src, target.display(), fstype, flags, data)
}

fn mount_pinned_fs(
    target: &MountTarget,
    src: &str,
    display_target: &str,
    fstype: &str,
    flags: MountFlags,
    data: &str,
) -> anyhow::Result<()> {
    let request = MountRequest {
        src,
        display_target,
        fstype,
        flags,
    };
    finish_mount(
        target.mnt(src, fstype, flags, data),
        target,
        request,
        || {
            String::from_utf8(anastro_agent_proto::mountinfo::read()?)
                .context("procfs mountinfo is not UTF-8")
        },
        |remount_flags| target.remnt(remount_flags, data),
    )
}

#[derive(Clone, Copy)]
struct MountRequest<'a> {
    src: &'a str,
    display_target: &'a str,
    fstype: &'a str,
    flags: MountFlags,
}

fn finish_mount(
    result: rustix::io::Result<()>,
    target: &MountTarget,
    request: MountRequest<'_>,
    mut mountinfo: impl FnMut() -> anyhow::Result<String>,
    remount: impl FnOnce(MountFlags) -> rustix::io::Result<()>,
) -> anyhow::Result<()> {
    let MountRequest {
        src,
        display_target,
        fstype,
        flags,
    } = request;
    match result {
        Ok(()) => {
            let (live_fd, identity) = target
                .live()
                .with_context(|| format!("opening the mounted target {display_target}"))?;
            target
                .ensure_mount_root_at(&live_fd, identity)
                .with_context(|| format!("checking the mounted target {display_target}"))?;
            let info = mountinfo().context("reading /proc/self/mountinfo after mount")?;
            let (_, rechecked) = target
                .live()
                .with_context(|| format!("reopening the mounted target {display_target}"))?;
            anyhow::ensure!(
                rechecked == identity,
                "mounted target {display_target} changed during verification"
            );
            verify_existing_mount(&info, src, display_target, fstype, flags, identity)
                .context("checking the mounted filesystem")
        }
        Err(Errno::BUSY) => {
            let identity = target.identity().with_context(|| {
                format!("identifying the resolved mount target {display_target}")
            })?;
            target
                .ensure_mount_root(identity)
                .with_context(|| format!("checking the resolved mount target {display_target}"))?;
            let info = mountinfo().context("reading /proc/self/mountinfo")?;
            let mounts = parse_mountinfo(&info)?;
            target.ensure_identity(identity).with_context(|| {
                format!("rechecking the resolved mount target {display_target}")
            })?;
            let existing = existing_mount(&mounts, src, display_target, fstype, identity)
                .context("checking the existing mount")?;
            if has_security_flags(existing, flags) {
                return Ok(());
            }

            let remount_flags = recorded_mount_flags(existing) | flags;
            remount(remount_flags).with_context(|| {
                format!("remounting {display_target} with its required security flags")
            })?;
            let identity = target
                .identity()
                .with_context(|| format!("identifying the remounted target {display_target}"))?;
            target
                .ensure_mount_root(identity)
                .with_context(|| format!("checking the remounted target {display_target}"))?;
            let info = mountinfo().context("rereading /proc/self/mountinfo after remount")?;
            target
                .ensure_identity(identity)
                .with_context(|| format!("rechecking the remounted target {display_target}"))?;
            verify_existing_mount(&info, src, display_target, fstype, flags, identity)
                .context("checking the remounted filesystem")
        }
        Err(e) => Err(e).with_context(|| format!("mounting {fstype} on {display_target}")),
    }
}

#[derive(Clone, Debug)]
pub(crate) struct MountInfo {
    pub(crate) id: u64,
    device_major: u32,
    device_minor: u32,
    pub(crate) root: String,
    pub(crate) point: String,
    pub(crate) options: String,
    pub(crate) fstype: String,
    pub(crate) source: String,
    super_options: String,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct MountIdentity {
    mount_id: u64,
    device_major: u32,
    device_minor: u32,
    inode: u64,
}

struct MountTarget {
    fd: OwnedFd,
    parent: OwnedFd,
    name: OsString,
    identity: MountIdentity,
    display: String,
}

impl MountTarget {
    /// Resolves every symlink once and pins the directory before mount(2).
    fn open(path: &str) -> anyhow::Result<Self> {
        use rustix::fs::{Mode, OFlags};

        let fd = rustix::fs::open(
            path,
            OFlags::PATH | OFlags::DIRECTORY | OFlags::CLOEXEC,
            Mode::empty(),
        )?;
        let identity = Self::identity_for(&fd)?;
        let resolved = if Path::new("/proc/self/fd").is_dir() {
            fs::read_link(format!("/proc/self/fd/{}", fd.as_raw_fd()))?
        } else {
            // The first procfs mount runs before proc exposes descriptor
            // links. PID 1 is still single-threaded and the identity check
            // below rejects a path exchange during this fallback.
            fs::canonicalize(path)?
        };
        let name = resolved
            .file_name()
            .map_or_else(|| OsString::from("."), std::ffi::OsStr::to_owned);
        let parent = rustix::fs::openat(
            &fd,
            "..",
            OFlags::PATH | OFlags::DIRECTORY | OFlags::CLOEXEC,
            Mode::empty(),
        )?;
        let visible = rustix::fs::openat(
            &parent,
            &name,
            OFlags::PATH | OFlags::DIRECTORY | OFlags::CLOEXEC,
            Mode::empty(),
        )?;
        anyhow::ensure!(
            Self::identity_for(&visible)? == identity,
            "resolved mount target changed while it was pinned"
        );
        Ok(Self {
            fd,
            parent,
            name,
            identity,
            display: path.to_owned(),
        })
    }

    fn display(&self) -> &str {
        &self.display
    }

    fn proc_path(&self) -> String {
        format!("/proc/self/fd/{}", self.fd.as_raw_fd())
    }

    fn mnt(
        &self,
        src: &str,
        fstype: &str,
        flags: MountFlags,
        data: &str,
    ) -> rustix::io::Result<()> {
        self.at_target(|path| mnt(src, path, fstype, flags, data))
    }

    fn remnt(&self, flags: MountFlags, data: &str) -> rustix::io::Result<()> {
        self.at_target(|path| remnt(path, flags, data))
    }

    fn at_target<T>(
        &self,
        operation: impl FnOnce(&str) -> rustix::io::Result<T>,
    ) -> rustix::io::Result<T> {
        let proc_path = self.proc_path();
        if Path::new("/proc/self/fd").is_dir() {
            return operation(&proc_path);
        }

        // The first procfs mount has no /proc/self/fd yet. PID 1 is still
        // single-threaded here, so use fchdir to make "." resolve from the
        // pinned descriptor and restore the old working directory afterward.
        use rustix::fs::{Mode, OFlags};

        let old_cwd = rustix::fs::open(
            ".",
            OFlags::PATH | OFlags::DIRECTORY | OFlags::CLOEXEC,
            Mode::empty(),
        )?;
        rustix::process::fchdir(&self.fd)?;
        let result = operation(".");
        rustix::process::fchdir(old_cwd)?;
        result
    }

    fn identity(&self) -> anyhow::Result<MountIdentity> {
        Self::identity_for(&self.fd)
    }

    /// Reopen the resolved final component through its pinned parent so a
    /// mount added after `self.fd` was opened is selected rather than the
    /// covered mount still referenced by that descriptor.
    fn live(&self) -> anyhow::Result<(OwnedFd, MountIdentity)> {
        use rustix::fs::{Mode, OFlags};

        let fd = rustix::fs::openat(
            &self.parent,
            &self.name,
            OFlags::PATH | OFlags::DIRECTORY | OFlags::CLOEXEC,
            Mode::empty(),
        )?;
        let identity = Self::identity_for(&fd)?;
        Ok((fd, identity))
    }

    fn ensure_identity(&self, live: MountIdentity) -> anyhow::Result<()> {
        anyhow::ensure!(
            self.identity == live,
            "resolved mount target changed from {:?} to {:?}",
            self.identity,
            live
        );
        Ok(())
    }

    fn ensure_mount_root(&self, live: MountIdentity) -> anyhow::Result<()> {
        self.ensure_mount_root_at(&self.fd, live)
    }

    fn ensure_mount_root_at(&self, fd: &OwnedFd, live: MountIdentity) -> anyhow::Result<()> {
        use rustix::fs::{Mode, OFlags};

        let parent = rustix::fs::openat(
            fd,
            "..",
            OFlags::PATH | OFlags::DIRECTORY | OFlags::CLOEXEC,
            Mode::empty(),
        )?;
        let parent = Self::identity_for(&parent)?;
        anyhow::ensure!(
            live.mount_id != parent.mount_id || live == parent,
            "resolved target {} is not a mount root",
            self.display
        );
        Ok(())
    }

    fn identity_for(fd: &OwnedFd) -> anyhow::Result<MountIdentity> {
        use rustix::fs::{AtFlags, StatxFlags};

        let stat = rustix::fs::statx(
            fd,
            "",
            AtFlags::EMPTY_PATH,
            StatxFlags::MNT_ID | StatxFlags::BASIC_STATS,
        )?;
        let mask = StatxFlags::from_bits_retain(stat.stx_mask);
        anyhow::ensure!(
            mask.contains(StatxFlags::MNT_ID),
            "kernel statx response omitted the mount ID"
        );
        anyhow::ensure!(
            mask.contains(StatxFlags::INO),
            "kernel statx response omitted the directory inode"
        );
        Ok(MountIdentity {
            mount_id: stat.stx_mnt_id,
            device_major: stat.stx_dev_major,
            device_minor: stat.stx_dev_minor,
            inode: stat.stx_ino,
        })
    }
}

fn verify_existing_mount(
    mountinfo: &str,
    src: &str,
    target: &str,
    fstype: &str,
    flags: MountFlags,
    identity: MountIdentity,
) -> anyhow::Result<()> {
    let mounts = parse_mountinfo(mountinfo)?;
    let mount = existing_mount(&mounts, src, target, fstype, identity)?;
    require_security_flags(mount, flags)
}

fn existing_mount<'a>(
    mounts: &'a [MountInfo],
    src: &str,
    target: &str,
    fstype: &str,
    identity: MountIdentity,
) -> anyhow::Result<&'a MountInfo> {
    let mount_id = identity.mount_id;
    let matching_id: Vec<_> = mounts.iter().filter(|mount| mount.id == mount_id).collect();
    anyhow::ensure!(
        matching_id.len() == 1,
        "resolved target {target} has {} mountinfo records for mount ID {mount_id}",
        matching_id.len()
    );
    let mount = matching_id[0];

    anyhow::ensure!(
        (mount.device_major, mount.device_minor) == (identity.device_major, identity.device_minor),
        "resolved target {target} has device {}:{}, expected {}:{}",
        mount.device_major,
        mount.device_minor,
        identity.device_major,
        identity.device_minor
    );

    anyhow::ensure!(
        mount.fstype == fstype,
        "{target} has filesystem {}, expected {fstype}",
        mount.fstype
    );
    anyhow::ensure!(
        mount.source == src,
        "{target} has source {}, expected {src}",
        mount.source
    );

    Ok(mount)
}

fn has_security_flags(mount: &MountInfo, flags: MountFlags) -> bool {
    let options: HashSet<_> = mount.options.split(',').collect();
    security_flags()
        .iter()
        .all(|(required, name)| !flags.contains(*required) || options.contains(name))
}

fn require_security_flags(mount: &MountInfo, flags: MountFlags) -> anyhow::Result<()> {
    let options: HashSet<_> = mount.options.split(',').collect();
    for (required, name) in security_flags() {
        anyhow::ensure!(
            !flags.contains(required) || options.contains(name),
            "{} is missing required mount option {name}",
            mount.point
        );
    }
    Ok(())
}

fn security_flags() -> [(MountFlags, &'static str); 5] {
    [
        (MountFlags::RDONLY, "ro"),
        (MountFlags::NOSUID, "nosuid"),
        (MountFlags::NODEV, "nodev"),
        (MountFlags::NOEXEC, "noexec"),
        (MountFlags::NOSYMFOLLOW, "nosymfollow"),
    ]
}

fn recorded_mount_flags(mount: &MountInfo) -> MountFlags {
    mount
        .options
        .split(',')
        .chain(mount.super_options.split(','))
        .fold(MountFlags::empty(), |flags, option| {
            flags
                | match option {
                    "ro" => MountFlags::RDONLY,
                    "nosuid" => MountFlags::NOSUID,
                    "nodev" => MountFlags::NODEV,
                    "noexec" => MountFlags::NOEXEC,
                    "nosymfollow" => MountFlags::NOSYMFOLLOW,
                    "noatime" => MountFlags::NOATIME,
                    "nodiratime" => MountFlags::NODIRATIME,
                    "relatime" => MountFlags::RELATIME,
                    "strictatime" => MountFlags::STRICTATIME,
                    "sync" => MountFlags::SYNCHRONOUS,
                    "dirsync" => MountFlags::DIRSYNC,
                    "mand" => MountFlags::PERMIT_MANDATORY_FILE_LOCKING,
                    "lazytime" => MountFlags::LAZYTIME,
                    _ => MountFlags::empty(),
                }
        })
}

pub(crate) fn read_mountinfo() -> anyhow::Result<Vec<MountInfo>> {
    let input =
        fs::read_to_string("/proc/self/mountinfo").context("reading /proc/self/mountinfo")?;
    parse_mountinfo(&input)
}

fn parse_mountinfo(input: &str) -> anyhow::Result<Vec<MountInfo>> {
    let mut mounts = Vec::new();
    let mut ids = HashSet::new();
    for (line_number, line) in input.lines().enumerate() {
        let fields: Vec<_> = line.split_ascii_whitespace().collect();
        let separator = fields.iter().position(|field| *field == "-");
        let Some(separator) = separator else {
            anyhow::bail!("mountinfo line {} has no separator", line_number + 1);
        };
        anyhow::ensure!(
            separator >= 6 && fields.len() == separator + 4,
            "mountinfo line {} has the wrong number of fields",
            line_number + 1
        );
        let id: u64 = fields[0]
            .parse()
            .with_context(|| format!("mountinfo line {} has a bad mount ID", line_number + 1))?;
        let _parent_id: u64 = fields[1]
            .parse()
            .with_context(|| format!("mountinfo line {} has a bad parent ID", line_number + 1))?;
        let (device_major, device_minor) = parse_mountinfo_device(fields[2])
            .with_context(|| format!("mountinfo line {} has a bad device", line_number + 1))?;
        anyhow::ensure!(
            ids.insert(id),
            "mountinfo line {} repeats mount ID {id}",
            line_number + 1
        );
        // Validate both path fields even though only the mount point is used.
        // A malformed hidden record must not make a lower mount look topmost.
        let root = unescape_mountinfo(fields[3])
            .with_context(|| format!("mountinfo line {} has a bad root", line_number + 1))?;
        mounts.push(MountInfo {
            id,
            device_major,
            device_minor,
            root,
            point: unescape_mountinfo(fields[4]).with_context(|| {
                format!("mountinfo line {} has a bad mount point", line_number + 1)
            })?,
            options: fields[5].to_owned(),
            fstype: unescape_mountinfo(fields[separator + 1]).with_context(|| {
                format!(
                    "mountinfo line {} has a bad filesystem type",
                    line_number + 1
                )
            })?,
            source: unescape_mountinfo(fields[separator + 2])
                .with_context(|| format!("mountinfo line {} has a bad source", line_number + 1))?,
            super_options: fields[separator + 3].to_owned(),
        });
    }
    Ok(mounts)
}

fn parse_mountinfo_device(field: &str) -> anyhow::Result<(u32, u32)> {
    let (major, minor) = field
        .split_once(':')
        .context("device number has no separator")?;
    anyhow::ensure!(
        !minor.contains(':'),
        "device number has too many components"
    );
    Ok((major.parse()?, minor.parse()?))
}

fn unescape_mountinfo(field: &str) -> anyhow::Result<String> {
    let input = field.as_bytes();
    let mut output = Vec::with_capacity(input.len());
    let mut i = 0;
    while i < input.len() {
        if input[i] != b'\\' {
            output.push(input[i]);
            i += 1;
            continue;
        }
        anyhow::ensure!(i + 3 < input.len(), "truncated escape");
        let octal = &input[i + 1..i + 4];
        anyhow::ensure!(
            octal.iter().all(|byte| matches!(byte, b'0'..=b'7')),
            "invalid escape"
        );
        output.push((octal[0] - b'0') * 64 + (octal[1] - b'0') * 8 + (octal[2] - b'0'));
        i += 4;
    }
    String::from_utf8(output).context("escape produces invalid UTF-8")
}

fn mnt(
    src: &str,
    target: &str,
    fstype: &str,
    flags: MountFlags,
    data: &str,
) -> rustix::io::Result<()> {
    let data = CString::new(data).map_err(|_| Errno::INVAL)?;
    mount(src, target, fstype, flags, Some(data.as_c_str()))
}

fn remnt(target: &str, flags: MountFlags, data: &str) -> rustix::io::Result<()> {
    let data = CString::new(data).map_err(|_| Errno::INVAL)?;
    mount_remount(target, flags, data.as_c_str())
}

fn mkdir(path: &str) -> anyhow::Result<()> {
    match fs::create_dir_all(path) {
        Ok(()) => Ok(()),
        Err(e) => Err(e).with_context(|| format!("creating {path}")),
    }
}

fn cmdline() -> anyhow::Result<HashMap<String, String>> {
    let raw = fs::read_to_string("/proc/cmdline").context("reading /proc/cmdline")?;
    Ok(raw
        .split_whitespace()
        .filter_map(|kv| kv.split_once('='))
        .map(|(k, v)| (k.to_owned(), v.to_owned()))
        .collect())
}

/// The trusted certificates everything reads (`SSL_CERT_FILE`,
/// `NODE_EXTRA_CA_CERTS`, ...): in the image, a link to its CA bundle.
const CA_BUNDLE: &str = "/etc/ssl/certs/ca-certificates.crt";
const IMAGE_CA_BUNDLE: &str = "/nix/var/nix/gcroots/cacert/etc/ssl/certs/ca-bundle.crt";

/// `base` with `der` appended, PEM.
fn with_ca(base: &str, der: &[u8]) -> String {
    let b64 = data_encoding::BASE64.encode(der);
    let mut out = base.trim_end().to_owned();
    out.push_str(
        "\n\n# Anastro package firewall (this machine's own)\n-----BEGIN CERTIFICATE-----\n",
    );
    for line in b64.as_bytes().chunks(64) {
        out.push_str(std::str::from_utf8(line).unwrap_or_default());
        out.push('\n');
    }
    out.push_str("-----END CERTIFICATE-----\n");
    out
}

/// The machine's CA added to the image's trusted certificates, or, without
/// one, the image's again (a boot before may have added one).
fn trust_egress_ca(ca: Option<&str>) -> anyhow::Result<()> {
    let base = Path::new(IMAGE_CA_BUNDLE);
    let Some(ca) = ca else {
        if fs::symlink_metadata(CA_BUNDLE).is_ok_and(|m| m.is_file()) && base.exists() {
            fs::remove_file(CA_BUNDLE)?;
            symlink(IMAGE_CA_BUNDLE, CA_BUNDLE)?;
        }
        return Ok(());
    };
    let der = data_encoding::BASE64
        .decode(ca.as_bytes())
        .context("anastro.ca: not base64")?;
    let bundle = fs::read_to_string(base).with_context(|| format!("reading {IMAGE_CA_BUNDLE}"))?;
    let tmp = format!("{CA_BUNDLE}.tmp");
    fs::write(&tmp, with_ca(&bundle, &der))?;
    fs::rename(&tmp, CA_BUNDLE)?;
    Ok(())
}

/// Makes `/` an overlay of the image's root, and moves into it.
fn overlay_root(cmdline: &HashMap<String, String>) -> anyhow::Result<()> {
    let disk = cmdline
        .get("anastro.disk")
        .map_or("/dev/vdb", String::as_str);
    if Path::new(disk).exists() {
        if !is_ext4(disk)? {
            log(format!("init: formatting {disk}"));
            let status = std::process::Command::new("mkfs.ext4")
                .args(["-q", "-F", "-L", "anastro", disk])
                .status()
                .context("running mkfs.ext4")?;
            anyhow::ensure!(status.success(), "mkfs.ext4 {disk}: {status}");
        }
        mnt(disk, RW, "ext4", MountFlags::NOATIME, "")
            .with_context(|| format!("mounting {disk}"))?;
    } else {
        mnt("tmpfs", RW, "tmpfs", MountFlags::empty(), "mode=755")
            .context("mounting a tmpfs for the root's changes")?;
    }
    for d in ["upper", "work"] {
        mkdir(&format!("{RW}/{d}"))?;
    }
    mnt(
        "overlay",
        NEW_ROOT,
        "overlay",
        MountFlags::empty(),
        format!("lowerdir=/,upperdir={RW}/upper,workdir={RW}/work").as_str(),
    )
    .context("mounting the overlay")?;
    // Still reachable from the new root, for `df` and syncfs.
    mount_move(RW, format!("{NEW_ROOT}{RW}").as_str()).context("moving the upper layer")?;
    std::env::set_current_dir(NEW_ROOT)?;
    pivot_root(".", ".anastro/old").context("pivot_root")?;
    chroot(".")?;
    std::env::set_current_dir("/")?;
    unmount("/.anastro/old", UnmountFlags::DETACH).context("detaching the old root")?;
    Ok(())
}

/// Nix's database is on the machine's disk once Nix has written to it, so on
/// the first boot of another image (an update, another environment) it lacks
/// the new image's paths and still has the old one's. Registers the new ones,
/// then, without waiting (it may fetch), drops the paths that are gone, fetches
/// again those the disk's own still need, and keeps the image's registration
/// beside the database, to know it's done. Until Nix writes, the database is
/// the image's own.
fn register_image() -> anyhow::Result<()> {
    const IMAGE: &str = "/etc/nix/registration";
    if !Path::new(&format!("{RW}/upper/nix/var/nix/db/db.sqlite")).exists() {
        return Ok(());
    }
    let image = match fs::read(IMAGE) {
        Ok(b) => b,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e).context(IMAGE),
    };
    if fs::read("/nix/var/nix/db/registration").is_ok_and(|loaded| loaded == image) {
        return Ok(());
    }
    log("init: registering the image's store paths with Nix");
    let status = std::process::Command::new("nix-store")
        .arg("--load-db")
        .stdin(fs::File::open(IMAGE)?)
        .status()
        .context("running nix-store --load-db")?;
    anyhow::ensure!(status.success(), "nix-store --load-db: {status}");
    // An orphan once it's started: the loop in `run` reaps it.
    std::process::Command::new("sh")
        .env("PATH", "/usr/bin")
        .args([
            "-c",
            "nix-store --verify --repair && cp /etc/nix/registration /nix/var/nix/db/registration",
        ])
        .spawn()
        .context("running nix-store --verify")?;
    Ok(())
}

/// The ext2/3/4 superblock's magic, 0xEF53 at byte 1080.
fn is_ext4(dev: &str) -> anyhow::Result<bool> {
    let mut f = fs::File::open(dev).with_context(|| format!("opening {dev}"))?;
    f.seek(io::SeekFrom::Start(1080))?;
    let mut magic = [0u8; 2];
    match f.read_exact(&mut magic) {
        Ok(()) => Ok(magic == [0x53, 0xef]),
        Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => Ok(false),
        Err(e) => Err(e.into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_ca_goes_after_the_images() {
        let bundle = with_ca(
            "-----BEGIN CERTIFICATE-----\nAAAA\n-----END CERTIFICATE-----\n",
            &[1u8; 100],
        );
        assert!(bundle.starts_with(
            "-----BEGIN CERTIFICATE-----\nAAAA\n-----END CERTIFICATE-----\n\n# Anastro"
        ));
        let ours = bundle
            .rsplit("-----BEGIN CERTIFICATE-----\n")
            .next()
            .unwrap();
        let b64: String = ours
            .lines()
            .take_while(|l| !l.starts_with("-----"))
            .collect();
        assert_eq!(
            data_encoding::BASE64.decode(b64.as_bytes()).unwrap(),
            [1u8; 100]
        );
        assert!(ours.lines().all(|l| l.len() <= 64));
    }

    const LIVE_ID: &str = "LIVE_ID";

    fn test_target() -> MountTarget {
        MountTarget::open("/").unwrap()
    }

    fn live_mountinfo(template: &str, target: &MountTarget) -> String {
        template
            .replace(LIVE_ID, &target.identity.mount_id.to_string())
            .replace(
                "LIVE_DEVICE",
                &format!(
                    "{}:{}",
                    target.identity.device_major, target.identity.device_minor
                ),
            )
    }

    fn busy_mount(
        mountinfo: &str,
        src: &str,
        target: &str,
        fstype: &str,
        flags: MountFlags,
    ) -> anyhow::Result<()> {
        let target_handle = test_target();
        let mountinfo = live_mountinfo(mountinfo, &target_handle);
        let request = MountRequest {
            src,
            display_target: target,
            fstype,
            flags,
        };
        finish_mount(
            Err(Errno::BUSY),
            &target_handle,
            request,
            || Ok(mountinfo.to_owned()),
            |_| Ok(()),
        )
    }

    #[test]
    fn fresh_mount_attests_effective_security_flags() {
        let target = test_target();
        let info = live_mountinfo(
            "LIVE_ID 25 LIVE_DEVICE / /workspace rw,nosuid,nodev,noexec - virtiofs workspace rw\n",
            &target,
        );
        let request = MountRequest {
            src: "workspace",
            display_target: "/workspace",
            fstype: "virtiofs",
            flags: workspace_mount_flags(),
        };
        finish_mount(
            Ok(()),
            &target,
            request,
            || Ok(info.to_owned()),
            |_| panic!("a successful mount must not remount"),
        )
        .unwrap();
    }

    #[test]
    fn fresh_mount_fails_closed_when_noexec_is_not_effective() {
        let target = test_target();
        let info = live_mountinfo(
            "LIVE_ID 25 LIVE_DEVICE / /workspace rw,nosuid,nodev - virtiofs workspace rw\n",
            &target,
        );
        let request = MountRequest {
            src: "workspace",
            display_target: "/workspace",
            fstype: "virtiofs",
            flags: workspace_mount_flags(),
        };
        let error = finish_mount(
            Ok(()),
            &target,
            request,
            || Ok(info.to_owned()),
            |_| panic!("a successful mount must not remount"),
        )
        .unwrap_err();
        assert!(format!("{error:#}").contains("missing required mount option noexec"));
    }

    #[test]
    fn busy_mount_accepts_requested_security_flags() {
        let info =
            "LIVE_ID 25 LIVE_DEVICE / /workspace rw,nosuid,nodev,noexec - virtiofs workspace rw\n";
        busy_mount(
            info,
            "workspace",
            "/workspace",
            "virtiofs",
            MountFlags::NOSUID | MountFlags::NODEV | MountFlags::NOEXEC,
        )
        .unwrap();
    }

    #[test]
    fn busy_mount_rejects_missing_nodev() {
        let info = "LIVE_ID 25 LIVE_DEVICE / /workspace rw,nosuid,noexec - virtiofs workspace rw\n";
        let error = busy_mount(
            info,
            "workspace",
            "/workspace",
            "virtiofs",
            MountFlags::NODEV,
        )
        .unwrap_err();
        assert!(format!("{error:#}").contains("missing required mount option nodev"));
    }

    #[test]
    fn busy_workspace_mount_rejects_missing_nosuid_or_noexec() {
        for (info, missing) in [
            (
                "LIVE_ID 25 LIVE_DEVICE / /workspace rw,nodev,noexec - virtiofs workspace rw\n",
                "nosuid",
            ),
            (
                "LIVE_ID 25 LIVE_DEVICE / /workspace rw,nodev,nosuid - virtiofs workspace rw\n",
                "noexec",
            ),
        ] {
            let error = busy_mount(
                info,
                "workspace",
                "/workspace",
                "virtiofs",
                workspace_mount_flags(),
            )
            .unwrap_err();
            assert!(
                format!("{error:#}").contains(&format!("missing required mount option {missing}"))
            );
        }
    }

    #[test]
    fn busy_devtmpfs_is_remounted_without_losing_existing_flags() {
        let target = test_target();
        let before = live_mountinfo(
            "LIVE_ID 25 LIVE_DEVICE / /dev rw,noexec,relatime - devtmpfs devtmpfs rw,lazytime\n",
            &target,
        );
        let after = live_mountinfo(
            "LIVE_ID 25 LIVE_DEVICE / /dev rw,nosuid,noexec,relatime - devtmpfs devtmpfs rw,lazytime\n",
            &target,
        );
        let mut mountinfo = [before, after].into_iter();
        let mut remounted_with = None;
        let request = MountRequest {
            src: "devtmpfs",
            display_target: "/dev",
            fstype: "devtmpfs",
            flags: MountFlags::NOSUID,
        };
        finish_mount(
            Err(Errno::BUSY),
            &target,
            request,
            || Ok(mountinfo.next().unwrap()),
            |flags| {
                remounted_with = Some(flags);
                Ok(())
            },
        )
        .unwrap();
        let flags = remounted_with.unwrap();
        assert!(flags.contains(MountFlags::NOSUID));
        assert!(flags.contains(MountFlags::NOEXEC));
        assert!(flags.contains(MountFlags::RELATIME));
        assert!(flags.contains(MountFlags::LAZYTIME));
    }

    #[test]
    fn busy_mount_checks_the_top_of_a_stack() {
        let lower_secure = "36 25 0:32 / /workspace rw,nodev - virtiofs workspace rw\n";
        let top_insecure = "LIVE_ID 36 LIVE_DEVICE / /workspace rw - virtiofs workspace rw\n";
        let error = busy_mount(
            &format!("{top_insecure}{lower_secure}"),
            "workspace",
            "/workspace",
            "virtiofs",
            MountFlags::NODEV,
        )
        .unwrap_err();
        assert!(format!("{error:#}").contains("missing required mount option nodev"));

        let lower_insecure = "36 25 0:32 / /workspace rw - virtiofs workspace rw\n";
        let top_secure = "LIVE_ID 36 LIVE_DEVICE / /workspace rw,nodev - virtiofs workspace rw\n";
        busy_mount(
            &format!("{top_secure}{lower_insecure}"),
            "workspace",
            "/workspace",
            "virtiofs",
            MountFlags::NODEV,
        )
        .unwrap();
    }

    #[test]
    fn busy_mount_rejects_malformed_mountinfo() {
        let info = "LIVE_ID 25 LIVE_DEVICE / /work\\04xspace rw,nodev - virtiofs workspace rw\n";
        let error = busy_mount(
            info,
            "workspace",
            "/workspace",
            "virtiofs",
            MountFlags::NODEV,
        )
        .unwrap_err();
        assert!(format!("{error:#}").contains("bad mount point"));
    }

    #[test]
    fn busy_mount_decodes_mountinfo_escapes() {
        let info = "LIVE_ID 25 LIVE_DEVICE / /work\\040space\\134dir rw,nodev - virtiofs host\\040share rw\n";
        busy_mount(
            info,
            "host share",
            "/work space\\dir",
            "virtiofs",
            MountFlags::NODEV,
        )
        .unwrap();
    }

    #[test]
    fn busy_mount_rejects_wrong_filesystem_or_source() {
        let wrong_filesystem =
            "LIVE_ID 25 LIVE_DEVICE / /workspace rw,nodev - tmpfs workspace rw\n";
        assert!(
            format!(
                "{:#}",
                busy_mount(
                    wrong_filesystem,
                    "workspace",
                    "/workspace",
                    "virtiofs",
                    MountFlags::NODEV,
                )
                .unwrap_err()
            )
            .contains("has filesystem tmpfs")
        );

        let wrong_source =
            "LIVE_ID 25 LIVE_DEVICE / /workspace rw,nodev - virtiofs other-share rw\n";
        assert!(
            format!(
                "{:#}",
                busy_mount(
                    wrong_source,
                    "workspace",
                    "/workspace",
                    "virtiofs",
                    MountFlags::NODEV,
                )
                .unwrap_err()
            )
            .contains("has source other-share")
        );
    }

    #[test]
    fn busy_mount_rejects_matching_id_with_wrong_device() {
        let error = busy_mount(
            "LIVE_ID 25 4294967295:4294967295 / /workspace rw,nodev,nosuid,noexec - virtiofs workspace rw\n",
            "workspace",
            "/workspace",
            "virtiofs",
            workspace_mount_flags(),
        )
        .unwrap_err();
        assert!(format!("{error:#}").contains("has device"));
    }

    #[test]
    fn linux_namespace_attests_the_resolved_mount_target() {
        const CHILD: &str = "ANASTRO_RESOLVED_MOUNT_NAMESPACE_CHILD";
        if std::env::var_os(CHILD).is_some() {
            resolved_mount_namespace_child();
            return;
        }

        let output = match std::process::Command::new("unshare")
            .args(["--mount", "--fork"])
            .arg(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "init::tests::linux_namespace_attests_the_resolved_mount_target",
                "--nocapture",
            ])
            .env(CHILD, "1")
            .output()
        {
            Ok(output) => output,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                eprintln!("skipping mount namespace test: unshare is unavailable");
                return;
            }
            Err(error) => panic!("starting mount namespace: {error}"),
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

    fn resolved_mount_namespace_child() {
        let status = std::process::Command::new("mount")
            .args(["--make-rprivate", "/"])
            .status()
            .unwrap();
        assert!(status.success(), "making the test namespace private failed");

        // Do not let TempDir recursively walk mounted devtmpfs directories:
        // every devtmpfs mount shares the kernel's device superblock.
        let root = tempfile::tempdir().unwrap().keep();
        let root = root.as_path();
        let hidden = root.join("hidden");
        let cover = root.join("cover");
        let final_destination = root.join("final-destination");
        let intermediate_destination = root.join("intermediate-destination");
        for path in [
            hidden.join("final"),
            hidden.join("through/request"),
            cover.clone(),
            final_destination.clone(),
            intermediate_destination.join("request"),
        ] {
            fs::create_dir_all(path).unwrap();
        }

        mount_devtmpfs(&hidden.join("final"), nodev_noexec());
        mount_devtmpfs(&hidden.join("through/request"), nodev_noexec());
        let hidden_final = mount_target(&hidden.join("final"));
        let hidden_intermediate = mount_target(&hidden.join("through/request"));

        mount_devtmpfs(&final_destination, MountFlags::empty());
        mount_devtmpfs(
            &intermediate_destination.join("request"),
            MountFlags::empty(),
        );
        symlink(&final_destination, cover.join("final")).unwrap();
        symlink(&intermediate_destination, cover.join("through")).unwrap();
        rustix::mount::mount_bind(&cover, &hidden).unwrap();

        for (requested, hidden_target) in [
            (hidden.join("final"), hidden_final),
            (hidden.join("through/request"), hidden_intermediate),
        ] {
            let resolved = mount_target(&requested);
            assert_ne!(resolved.identity.mount_id, hidden_target.identity.mount_id);
            assert_eq!(
                (
                    resolved.identity.device_major,
                    resolved.identity.device_minor
                ),
                (
                    hidden_target.identity.device_major,
                    hidden_target.identity.device_minor
                ),
                "the regression must use the same devtmpfs superblock"
            );
            mount_pinned_fs(
                &resolved,
                "devtmpfs",
                requested.to_str().unwrap(),
                "devtmpfs",
                MountFlags::NODEV,
                "",
            )
            .unwrap();
            assert_mount_option(&resolved, "nodev");
        }

        stacked_devtmpfs_uses_the_visible_mount(root);
        source_and_type_must_match(root);
        replacement_after_resolution_uses_the_pin(root);
        attest_virtiofs_if_mounted(root);
    }

    fn stacked_devtmpfs_uses_the_visible_mount(root: &Path) {
        let stack = root.join("stack");
        let insecure = root.join("stack-insecure");
        fs::create_dir_all(&stack).unwrap();
        fs::create_dir_all(&insecure).unwrap();
        mount_devtmpfs(&stack, MountFlags::NODEV);
        let lower = mount_target(&stack);
        mount_devtmpfs(&insecure, MountFlags::empty());
        rustix::mount::mount_bind(&insecure, &stack).unwrap();
        let top = mount_target(&stack);
        assert_ne!(lower.identity.mount_id, top.identity.mount_id);
        assert_mount_lacks_option(&top, "nodev");

        mount_pinned_fs(
            &top,
            "devtmpfs",
            stack.to_str().unwrap(),
            "devtmpfs",
            MountFlags::NODEV,
            "",
        )
        .unwrap();
        assert_mount_option(&top, "nodev");
    }

    fn source_and_type_must_match(root: &Path) {
        let secure = root.join("secure-existing");
        fs::create_dir_all(&secure).unwrap();
        mount_devtmpfs(&secure, MountFlags::NODEV);
        let target = mount_target(&secure);
        let mount_id = target.identity.mount_id;
        mount_pinned_fs(
            &target,
            "devtmpfs",
            secure.to_str().unwrap(),
            "devtmpfs",
            MountFlags::NODEV,
            "",
        )
        .unwrap();
        assert_eq!(target.identity().unwrap().mount_id, mount_id);

        let error = verify_live_busy_mount(
            &target,
            "wrong-source",
            secure.to_str().unwrap(),
            "devtmpfs",
            MountFlags::NODEV,
        )
        .unwrap_err();
        assert!(format!("{error:#}").contains("has source devtmpfs"));

        let wrong_type = root.join("wrong-type");
        fs::create_dir_all(&wrong_type).unwrap();
        mount_tmpfs(&wrong_type, MountFlags::NODEV);
        let target = mount_target(&wrong_type);
        let error = verify_live_busy_mount(
            &target,
            "devtmpfs",
            wrong_type.to_str().unwrap(),
            "devtmpfs",
            MountFlags::NODEV,
        )
        .unwrap_err();
        assert!(format!("{error:#}").contains("has filesystem tmpfs"));

        let child = wrong_type.join("child");
        fs::create_dir(&child).unwrap();
        let target = mount_target(&child);
        let error = verify_live_busy_mount(
            &target,
            "tmpfs",
            child.to_str().unwrap(),
            "tmpfs",
            MountFlags::NODEV,
        )
        .unwrap_err();
        assert!(format!("{error:#}").contains("is not a mount root"));
    }

    fn verify_live_busy_mount(
        target: &MountTarget,
        src: &str,
        display_target: &str,
        fstype: &str,
        flags: MountFlags,
    ) -> anyhow::Result<()> {
        let request = MountRequest {
            src,
            display_target,
            fstype,
            flags,
        };
        finish_mount(
            Err(Errno::BUSY),
            target,
            request,
            || Ok(fs::read_to_string("/proc/self/mountinfo")?),
            |_| panic!("a mismatched live mount must not be remounted"),
        )
    }

    fn replacement_after_resolution_uses_the_pin(root: &Path) {
        let first = root.join("replacement-first");
        let second = root.join("replacement-second");
        let requested = root.join("replacement-requested");
        let replacement = root.join("replacement-new-link");
        fs::create_dir_all(&first).unwrap();
        fs::create_dir_all(&second).unwrap();
        mount_devtmpfs(&first, MountFlags::empty());
        mount_devtmpfs(&second, MountFlags::empty());
        symlink(&first, &requested).unwrap();
        let pinned = mount_target(&requested);

        symlink(&second, &replacement).unwrap();
        let requested_for_thread = requested.clone();
        let replacement_for_thread = replacement.clone();
        std::thread::spawn(move || {
            fs::rename(replacement_for_thread, requested_for_thread).unwrap();
        })
        .join()
        .unwrap();

        mount_pinned_fs(
            &pinned,
            "devtmpfs",
            requested.to_str().unwrap(),
            "devtmpfs",
            MountFlags::NODEV,
            "",
        )
        .unwrap();
        assert_mount_option(&mount_target(&first), "nodev");
        assert_mount_lacks_option(&mount_target(&second), "nodev");
    }

    fn attest_virtiofs_if_mounted(root: &Path) {
        let mounts = parse_mountinfo(&fs::read_to_string("/proc/self/mountinfo").unwrap()).unwrap();
        let Some(mount) = mounts.into_iter().find(|mount| mount.fstype == "virtiofs") else {
            eprintln!("no virtiofs mount is available in this namespace");
            return;
        };
        let requested = root.join("virtiofs-link");
        symlink(&mount.point, &requested).unwrap();
        let target = mount_target(&requested);
        mount_pinned_fs(
            &target,
            &mount.source,
            requested.to_str().unwrap(),
            "virtiofs",
            MountFlags::NODEV,
            "",
        )
        .unwrap();
        assert_mount_option(&target, "nodev");
    }

    fn mount_target(path: &Path) -> MountTarget {
        MountTarget::open(path.to_str().unwrap()).unwrap()
    }

    fn mount_devtmpfs(path: &Path, flags: MountFlags) {
        mnt("devtmpfs", path.to_str().unwrap(), "devtmpfs", flags, "").unwrap();
    }

    fn mount_tmpfs(path: &Path, flags: MountFlags) {
        mnt("tmpfs", path.to_str().unwrap(), "tmpfs", flags, "").unwrap();
    }

    fn live_mount(target: &MountTarget) -> MountInfo {
        parse_mountinfo(&fs::read_to_string("/proc/self/mountinfo").unwrap())
            .unwrap()
            .into_iter()
            .find(|mount| mount.id == target.identity.mount_id)
            .unwrap()
    }

    fn assert_mount_option(target: &MountTarget, option: &str) {
        let mount = live_mount(target);
        assert!(
            mount.options.split(',').any(|value| value == option),
            "mount {} lacks {option}: {mount:?}",
            target.display()
        );
    }

    fn assert_mount_lacks_option(target: &MountTarget, option: &str) {
        let mount = live_mount(target);
        assert!(
            !mount.options.split(',').any(|value| value == option),
            "mount {} unexpectedly has {option}: {mount:?}",
            target.display()
        );
    }
}
