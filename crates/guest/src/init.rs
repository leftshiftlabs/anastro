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

use std::collections::HashMap;
use std::ffi::CString;
use std::fs;
use std::io::{self, Read, Seek};
use std::os::unix::fs::symlink;
use std::path::Path;
use std::time::Duration;

use anyhow::Context;
use rustix::io::Errno;
use rustix::mount::{MountFlags, UnmountFlags, mount, mount_move, unmount};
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
    if let Err(e) = mount_fs("workspace", WORKSPACE, "virtiofs", MountFlags::empty(), "") {
        log(format!("init: no workspace: {e:#}"));
    }
    Ok(())
}

fn nodev_noexec() -> MountFlags {
    MountFlags::NOSUID | MountFlags::NODEV | MountFlags::NOEXEC
}

/// Mounts, taking an existing mount there as done.
fn mount_fs(
    src: &str,
    target: &str,
    fstype: &str,
    flags: MountFlags,
    data: &str,
) -> anyhow::Result<()> {
    match mnt(src, target, fstype, flags, data) {
        Ok(()) | Err(Errno::BUSY) => Ok(()),
        Err(e) => Err(e).with_context(|| format!("mounting {fstype} on {target}")),
    }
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
