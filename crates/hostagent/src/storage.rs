//! Where machines' disks live (§2.3): `node.worker.vm_disk`, formatted on
//! first use and mounted at the VM directory; or, without one (single-node
//! clusters only), a fixed-size filesystem image on `EPHEMERAL`, which caps
//! what machines can take from the node's own disk.

use std::{
    collections::{HashMap, HashSet},
    os::unix::ffi::OsStrExt,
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

    let info = std::fs::read("/proc/self/mountinfo")?;
    let nodev = parse_mount_nodev(&info, &canonical, pinned.identity.mount_id)?;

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
    mount_point: Vec<u8>,
    nodev: bool,
}

fn parse_mount_nodev(
    info: &[u8],
    target: &Path,
    resolved_mount_id: u64,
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
        validate_device(fields[2], line_number)?;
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
    let resolved = mounts.get(&resolved_mount_id).with_context(|| {
        format!(
            "mount ID {resolved_mount_id} for {} is absent from mountinfo",
            target.display()
        )
    })?;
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
    ensure!(
        !field.is_empty() && field.iter().all(u8::is_ascii_digit),
        "malformed mountinfo line {line_number}: invalid {name}"
    );
    field.iter().try_fold(0_u64, |value, digit| {
        value
            .checked_mul(10)
            .and_then(|value| value.checked_add(u64::from(*digit - b'0')))
            .with_context(|| format!("malformed mountinfo line {line_number}: {name} overflow"))
    })
}

fn validate_device(field: &[u8], line_number: usize) -> anyhow::Result<()> {
    let mut parts = field.split(|byte| *byte == b':');
    let major = parts.next().unwrap_or_default();
    let minor = parts.next().unwrap_or_default();
    ensure!(
        !major.is_empty()
            && major.iter().all(u8::is_ascii_digit)
            && !minor.is_empty()
            && minor.iter().all(u8::is_ascii_digit)
            && parts.next().is_none(),
        "malformed mountinfo line {line_number}: invalid device number"
    );
    Ok(())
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
    use std::{ffi::OsStr, os::unix::ffi::OsStrExt, path::Path};

    use super::parse_mount_nodev;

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

    fn mount(arguments: &[&str], target: &Path) {
        let status = std::process::Command::new("mount")
            .args(arguments)
            .arg(target)
            .status()
            .unwrap();
        assert!(status.success(), "mount {arguments:?} {target:?} failed");
    }
}
