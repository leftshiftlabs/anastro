//! PID 1 of the guest image. The image's root is read-only (erofs); init
//! puts a writable overlay over it, upper layer on the machine's own disk
//! (`/dev/vdb`, formatted on first boot) or, without one, in memory, so the
//! machine looks like an ordinary Linux box whose changes outside the
//! workspace stay on its host. The workspace is the host's virtiofs share
//! (§13.15). Then it starts the agent, restarts it if it dies, and reaps
//! orphans.
//!
//! Kernel command line: `anastro.disk=<dev>` (default `/dev/vdb`),
//! `anastro.hostname=<name>`, `anastro.dns=<ip>[,<ip>...]`. The network is the
//! kernel's own `ip=` configuration, which also brings up `lo`: without it,
//! not even that is up.

use std::collections::{HashMap, HashSet};
use std::ffi::CString;
use std::fs;
use std::io::{self, Read, Seek};
use std::os::unix::fs::symlink;
use std::path::Path;
use std::time::Duration;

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

    if let Err(e) = register_image() {
        log(format!("init: registering the image's store paths: {e:#}"));
    }

    mkdir(WORKSPACE)?;
    if let Err(e) = mount_fs("workspace", WORKSPACE, "virtiofs", MountFlags::NODEV, "") {
        log(format!("init: no workspace: {e:#}"));
    }
    Ok(())
}

fn nodev_noexec() -> MountFlags {
    MountFlags::NOSUID | MountFlags::NODEV | MountFlags::NOEXEC
}

/// Mounts, accepting an existing mount only when it is the one requested.
fn mount_fs(
    src: &str,
    target: &str,
    fstype: &str,
    flags: MountFlags,
    data: &str,
) -> anyhow::Result<()> {
    finish_mount(
        mnt(src, target, fstype, flags, data),
        src,
        target,
        fstype,
        flags,
        || fs::read_to_string("/proc/self/mountinfo"),
        |remount_flags| remnt(target, remount_flags, data),
    )
}

fn finish_mount(
    result: rustix::io::Result<()>,
    src: &str,
    target: &str,
    fstype: &str,
    flags: MountFlags,
    mut mountinfo: impl FnMut() -> io::Result<String>,
    remount: impl FnOnce(MountFlags) -> rustix::io::Result<()>,
) -> anyhow::Result<()> {
    match result {
        Ok(()) => Ok(()),
        Err(Errno::BUSY) => {
            let info = mountinfo().context("reading /proc/self/mountinfo")?;
            let mounts = parse_mountinfo(&info)?;
            let existing = existing_mount(&mounts, src, target, fstype)
                .context("checking the existing mount")?;
            if has_security_flags(existing, flags) {
                return Ok(());
            }

            let remount_flags = recorded_mount_flags(existing) | flags;
            remount(remount_flags)
                .with_context(|| format!("remounting {target} with its required security flags"))?;
            let info = mountinfo().context("rereading /proc/self/mountinfo after remount")?;
            verify_existing_mount(&info, src, target, fstype, flags)
                .context("checking the remounted filesystem")
        }
        Err(e) => Err(e).with_context(|| format!("mounting {fstype} on {target}")),
    }
}

#[derive(Debug)]
struct MountInfo {
    id: u64,
    parent_id: u64,
    point: String,
    options: String,
    fstype: String,
    source: String,
    super_options: String,
}

fn verify_existing_mount(
    mountinfo: &str,
    src: &str,
    target: &str,
    fstype: &str,
    flags: MountFlags,
) -> anyhow::Result<()> {
    let mounts = parse_mountinfo(mountinfo)?;
    let mount = existing_mount(&mounts, src, target, fstype)?;
    require_security_flags(mount, flags)
}

fn existing_mount<'a>(
    mounts: &'a [MountInfo],
    src: &str,
    target: &str,
    fstype: &str,
) -> anyhow::Result<&'a MountInfo> {
    let at_target: Vec<_> = mounts
        .iter()
        .filter(|mount| mount.point == target)
        .collect();
    anyhow::ensure!(
        !at_target.is_empty(),
        "mount returned EBUSY, but {target} is not a mount point"
    );

    // Linux makes a mount stacked at the same point a child of the mount it
    // hides. Do not rely on mountinfo line or mount-ID order to find the one
    // visible through `target`.
    let top: Vec<_> = at_target
        .iter()
        .copied()
        .filter(|mount| !at_target.iter().any(|other| other.parent_id == mount.id))
        .collect();
    anyhow::ensure!(
        top.len() == 1,
        "mount state for {target} has {} topmost exact mounts",
        top.len()
    );
    let mount = top[0];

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
        let parent_id: u64 = fields[1]
            .parse()
            .with_context(|| format!("mountinfo line {} has a bad parent ID", line_number + 1))?;
        anyhow::ensure!(
            ids.insert(id),
            "mountinfo line {} repeats mount ID {id}",
            line_number + 1
        );
        // Validate both path fields even though only the mount point is used.
        // A malformed hidden record must not make a lower mount look topmost.
        let _root = unescape_mountinfo(fields[3])
            .with_context(|| format!("mountinfo line {} has a bad root", line_number + 1))?;
        mounts.push(MountInfo {
            id,
            parent_id,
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

    fn busy_mount(
        mountinfo: &str,
        src: &str,
        target: &str,
        fstype: &str,
        flags: MountFlags,
    ) -> anyhow::Result<()> {
        finish_mount(
            Err(Errno::BUSY),
            src,
            target,
            fstype,
            flags,
            || Ok(mountinfo.to_owned()),
            |_| Ok(()),
        )
    }

    #[test]
    fn fresh_mount_does_not_read_mountinfo() {
        finish_mount(
            Ok(()),
            "workspace",
            "/workspace",
            "virtiofs",
            MountFlags::NODEV,
            || panic!("a successful mount must not read mountinfo"),
            |_| panic!("a successful mount must not remount"),
        )
        .unwrap();
    }

    #[test]
    fn busy_mount_accepts_requested_security_flags() {
        let info = "36 25 0:32 / /workspace rw,nosuid,nodev,noexec - virtiofs workspace rw\n";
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
        let info = "36 25 0:32 / /workspace rw,nosuid,noexec - virtiofs workspace rw\n";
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
    fn busy_devtmpfs_is_remounted_without_losing_existing_flags() {
        let before = "36 25 0:32 / /dev rw,noexec,relatime - devtmpfs devtmpfs rw,lazytime\n";
        let after = "36 25 0:32 / /dev rw,nosuid,noexec,relatime - devtmpfs devtmpfs rw,lazytime\n";
        let mut mountinfo = [before, after].into_iter();
        let mut remounted_with = None;
        finish_mount(
            Err(Errno::BUSY),
            "devtmpfs",
            "/dev",
            "devtmpfs",
            MountFlags::NOSUID,
            || Ok(mountinfo.next().unwrap().to_owned()),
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
        let top_insecure = "48 36 0:33 / /workspace rw - virtiofs workspace rw\n";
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
        let top_secure = "48 36 0:33 / /workspace rw,nodev - virtiofs workspace rw\n";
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
        let info = "36 25 0:32 / /work\\04xspace rw,nodev - virtiofs workspace rw\n";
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
        let info = "36 25 0:32 / /work\\040space\\134dir rw,nodev - virtiofs host\\040share rw\n";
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
        let wrong_filesystem = "36 25 0:32 / /workspace rw,nodev - tmpfs workspace rw\n";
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

        let wrong_source = "36 25 0:32 / /workspace rw,nodev - virtiofs other-share rw\n";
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
}
