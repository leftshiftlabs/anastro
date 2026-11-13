//! Where machines' disks live (§2.3): `node.worker.vm_disk`, formatted on
//! first use and mounted at the VM directory; or, without one (single-node
//! clusters only), a fixed-size filesystem image on `EPHEMERAL`, which caps
//! what machines can take from the node's own disk.

use std::{collections::HashSet, os::unix::ffi::OsStrExt, path::Path};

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
    let dir = dir.canonicalize()?;
    let info = std::fs::read("/proc/self/mountinfo")?;
    parse_mount_nodev(&info, &dir)
}

fn parse_mount_nodev(info: &[u8], target: &Path) -> anyhow::Result<Option<bool>> {
    let mut mount_ids = HashSet::new();
    let mut matches = Vec::new();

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
        ensure!(
            mount_ids.insert(mount_id),
            "ambiguous mountinfo line {line_number}: duplicate mount ID"
        );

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

        if mount_point == target.as_os_str().as_bytes() {
            matches.push((
                mount_id,
                parent_id,
                options
                    .split(|byte| *byte == b',')
                    .any(|option| option == b"nodev"),
            ));
        }
    }

    if matches.is_empty() {
        return Ok(None);
    }

    // An overmount's parent is the mount it covers. The visible mount is the
    // only matching mount that no other matching mount covers.
    let covered = matches
        .iter()
        .map(|(_, parent_id, _)| *parent_id)
        .collect::<HashSet<_>>();
    let mut visible = matches
        .iter()
        .filter(|(mount_id, _, _)| !covered.contains(mount_id));
    let nodev = visible.next().map(|(_, _, nodev)| *nodev);
    ensure!(
        nodev.is_some() && visible.next().is_none(),
        "ambiguous mountinfo: no unique topmost mount for {}",
        target.display()
    );
    Ok(nodev)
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
    fn stacked_mount_uses_visible_top_entry() {
        let info = b"29 1 8:1 / / rw,relatime - ext4 /dev/root rw\n\
                     30 29 8:2 / /srv/vms rw,nodev - ext4 /dev/lower rw\n\
                     31 30 8:3 / /srv/vms rw,relatime - ext4 /dev/visible rw,nodev\n";

        assert_eq!(
            parse_mount_nodev(info, Path::new("/srv/vms")).unwrap(),
            Some(false)
        );
    }

    #[test]
    fn duplicate_mountpoints_keep_the_final_mount_options() {
        let info = b"40 1 0:40 / /srv/vms rw - tmpfs tmpfs rw,nodev\n\
                     41 40 0:41 / /srv/vms rw - tmpfs tmpfs rw,nodev\n\
                     42 41 0:42 / /srv/vms rw,nodev - tmpfs tmpfs rw\n";

        assert_eq!(
            parse_mount_nodev(info, Path::new("/srv/vms")).unwrap(),
            Some(true)
        );
    }

    #[test]
    fn decodes_all_mountinfo_path_escapes() {
        let info =
            b"50 1 0:50 / /vm\\040dir\\011tab\\012line\\134slash rw,nodev - tmpfs tmpfs rw\n";
        let path = target(b"/vm dir\ttab\nline\\slash");

        assert_eq!(parse_mount_nodev(info, path).unwrap(), Some(true));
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
                parse_mount_nodev(info, Path::new("/srv/vms")).is_err(),
                "accepted malformed mountinfo: {}",
                String::from_utf8_lossy(info)
            );
        }
    }

    #[test]
    fn rejects_duplicate_mount_ids_as_ambiguous() {
        let info = b"70 1 8:1 / /srv/vms rw,nodev - ext4 /dev/sda rw\n\
                     070 1 8:2 / /srv/vms rw - ext4 /dev/sdb rw\n";

        assert!(parse_mount_nodev(info, Path::new("/srv/vms")).is_err());
    }

    #[test]
    fn rejects_mountpoint_stacks_without_a_unique_top() {
        let info = b"75 1 8:1 / /srv/vms rw,nodev - ext4 /dev/sda rw\n\
                     76 1 8:2 / /srv/vms rw - ext4 /dev/sdb rw\n";

        assert!(parse_mount_nodev(info, Path::new("/srv/vms")).is_err());
    }

    #[test]
    fn matches_only_the_exact_mountpoint() {
        let info = b"80 1 0:80 / /srv/vm-old rw,nodev - tmpfs tmpfs rw\n\
                     81 1 0:81 / /backup/srv/vm rw,nodev - tmpfs tmpfs rw\n\
                     82 1 0:82 / /srv/vm/child rw,nodev - tmpfs tmpfs rw\n";

        assert_eq!(parse_mount_nodev(info, Path::new("/srv/vm")).unwrap(), None);
    }

    #[test]
    fn reads_nodev_only_from_per_mount_options() {
        let per_mount = b"90 1 8:1 / /srv/vms rw,nodev - ext4 /dev/sda rw,dev\n";
        let superblock = b"91 1 8:1 / /srv/vms rw,dev - ext4 /dev/sda rw,nodev\n";

        assert_eq!(
            parse_mount_nodev(per_mount, Path::new("/srv/vms")).unwrap(),
            Some(true)
        );
        assert_eq!(
            parse_mount_nodev(superblock, Path::new("/srv/vms")).unwrap(),
            Some(false)
        );
    }

    #[test]
    fn parses_realistic_mountinfo_with_optional_fields() {
        let info = b"25 24 0:22 / /proc rw,nosuid,nodev,noexec,relatime shared:5 - proc proc rw\n\
                     36 25 0:32 / /run/user/1000 rw,nosuid,nodev,relatime shared:17 master:1 propagate_from:2 - tmpfs tmpfs rw,size=1024k,mode=700,uid=1000,gid=1000\n\
                     52 25 8:17 /var/lib/vms /var/lib/anastro\\040host/vms rw,relatime - ext4 /dev/nvme0n1p1 rw,errors=remount-ro\n";

        assert_eq!(
            parse_mount_nodev(info, Path::new("/run/user/1000")).unwrap(),
            Some(true)
        );
        assert_eq!(
            parse_mount_nodev(info, Path::new("/var/lib/anastro host/vms")).unwrap(),
            Some(false)
        );
    }
}
