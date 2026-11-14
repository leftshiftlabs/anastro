#[cfg(any(target_os = "linux", target_os = "macos"))]
use std::collections::HashSet;
use std::path::Path;

use anastro_agent_proto::WORKSPACE_MOUNT_POLICY;

pub(crate) fn options() -> String {
    WORKSPACE_MOUNT_POLICY.join(",")
}

#[cfg(target_os = "linux")]
pub(crate) fn verify(path: &Path) -> anyhow::Result<()> {
    use std::os::unix::ffi::OsStrExt;

    use rustix::fs::{AtFlags, Mode, OFlags, StatxFlags};

    let path = path.canonicalize()?;
    let fd = rustix::fs::open(
        &path,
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
    anyhow::ensure!(
        mask.contains(StatxFlags::MNT_ID),
        "kernel did not report a mount ID for {}",
        path.display()
    );

    let mountinfo = anastro_agent_proto::mountinfo::read()?;
    let mut matching = None;
    for (line_number, line) in mountinfo.split(|byte| *byte == b'\n').enumerate() {
        if line.is_empty() {
            continue;
        }
        let fields: Vec<_> = line.split(|byte| *byte == b' ').collect();
        anyhow::ensure!(
            fields.len() >= 10 && fields.iter().all(|field| !field.is_empty()),
            "malformed mountinfo line {}",
            line_number + 1
        );
        let id = parse_id(fields[0])
            .with_context(|| format!("malformed mount ID on mountinfo line {}", line_number + 1))?;
        let device = parse_device(fields[2]).with_context(|| {
            format!(
                "malformed device number on mountinfo line {}",
                line_number + 1
            )
        })?;
        if id != stat.stx_mnt_id {
            continue;
        }
        anyhow::ensure!(matching.is_none(), "mountinfo repeats mount ID {id}");
        let point = decode_path(fields[4])
            .with_context(|| format!("malformed path on mountinfo line {}", line_number + 1))?;
        let options: HashSet<_> = fields[5].split(|byte| *byte == b',').collect();
        anyhow::ensure!(
            options.iter().all(|option| !option.is_empty()),
            "malformed options on mountinfo line {}",
            line_number + 1
        );
        matching = Some((point, device, options));
    }

    let (point, device, effective) = matching
        .with_context(|| format!("mount ID {} is absent from mountinfo", stat.stx_mnt_id))?;
    anyhow::ensure!(
        device == (stat.stx_dev_major, stat.stx_dev_minor),
        "mount ID {} has device number inconsistent with {}",
        stat.stx_mnt_id,
        path.display()
    );
    anyhow::ensure!(
        point.as_slice() == path.as_os_str().as_bytes(),
        "{} is not the root of mount ID {}",
        path.display(),
        stat.stx_mnt_id
    );
    let recheck = rustix::fs::open(
        &path,
        OFlags::PATH | OFlags::DIRECTORY | OFlags::CLOEXEC | OFlags::NOFOLLOW,
        Mode::empty(),
    )?;
    let recheck = rustix::fs::statx(
        &recheck,
        "",
        AtFlags::EMPTY_PATH,
        StatxFlags::MNT_ID | StatxFlags::BASIC_STATS,
    )?;
    anyhow::ensure!(
        (
            recheck.stx_mnt_id,
            recheck.stx_dev_major,
            recheck.stx_dev_minor,
            recheck.stx_ino
        ) == (
            stat.stx_mnt_id,
            stat.stx_dev_major,
            stat.stx_dev_minor,
            stat.stx_ino
        ),
        "{} changed during mount policy attestation",
        path.display()
    );
    require(&effective, &path)
}

#[cfg(target_os = "macos")]
pub(crate) fn verify(path: &Path) -> anyhow::Result<()> {
    let output = std::process::Command::new("/sbin/mount")
        .args(["-t", "nfs"])
        .output()?;
    anyhow::ensure!(output.status.success(), "listing NFS mounts failed");
    let output = String::from_utf8(output.stdout)?;
    let effective = macos_effective_options(&output, path)
        .with_context(|| format!("{} is absent from the NFS mount table", path.display()))?;
    for required in WORKSPACE_MOUNT_POLICY {
        anyhow::ensure!(
            effective.contains(required),
            "{} is missing required mount option {required}",
            path.display()
        );
    }
    Ok(())
}

/// Elsewhere (iOS, Windows) the frontends mount nothing, so no mount can
/// pass the policy.
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub(crate) fn verify(path: &Path) -> anyhow::Result<()> {
    anyhow::bail!(
        "workspace mounts aren't supported on this platform: {}",
        path.display()
    )
}

#[cfg(target_os = "macos")]
fn macos_effective_options<'a>(output: &'a str, path: &Path) -> Option<HashSet<&'a str>> {
    output.lines().find_map(|line| {
        let (_, rest) = line.split_once(" on ")?;
        let (point, options) = rest.rsplit_once(" (")?;
        if Path::new(point) != path {
            return None;
        }
        let options = options.strip_suffix(')')?;
        Some(options.split(", ").collect::<HashSet<_>>())
    })
}

#[cfg(target_os = "linux")]
fn require(effective: &HashSet<&[u8]>, path: &Path) -> anyhow::Result<()> {
    for required in WORKSPACE_MOUNT_POLICY {
        anyhow::ensure!(
            effective.contains(required.as_bytes()),
            "{} is missing required mount option {required}",
            path.display()
        );
    }
    Ok(())
}

#[cfg(target_os = "linux")]
fn parse_id(field: &[u8]) -> anyhow::Result<u64> {
    anyhow::ensure!(!field.is_empty() && field.iter().all(u8::is_ascii_digit));
    field.iter().try_fold(0_u64, |value, digit| {
        value
            .checked_mul(10)
            .and_then(|value| value.checked_add(u64::from(*digit - b'0')))
            .context("mount ID overflow")
    })
}

#[cfg(target_os = "linux")]
fn parse_device(field: &[u8]) -> anyhow::Result<(u32, u32)> {
    let mut parts = field.split(|byte| *byte == b':');
    let major = parts.next().context("missing device major")?;
    let minor = parts.next().context("missing device minor")?;
    anyhow::ensure!(parts.next().is_none(), "too many device components");
    Ok((
        u32::try_from(parse_id(major)?)?,
        u32::try_from(parse_id(minor)?)?,
    ))
}

#[cfg(target_os = "linux")]
fn decode_path(field: &[u8]) -> anyhow::Result<Vec<u8>> {
    let mut decoded = Vec::with_capacity(field.len());
    let mut index = 0;
    while index < field.len() {
        if field[index] != b'\\' {
            decoded.push(field[index]);
            index += 1;
            continue;
        }
        anyhow::ensure!(index + 4 <= field.len(), "truncated escape");
        decoded.push(match &field[index..index + 4] {
            b"\\040" => b' ',
            b"\\011" => b'\t',
            b"\\012" => b'\n',
            b"\\134" => b'\\',
            _ => anyhow::bail!("invalid escape"),
        });
        index += 4;
    }
    Ok(decoded)
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
use anyhow::Context;

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;

    #[test]
    fn finds_effective_nfs_options_for_a_path_with_spaces() {
        let output = "127.0.0.1:/ on /Users/anastro/work space (nfs, nodev, nosuid, noexec)\n\
                      remote:/ on /elsewhere (nfs, nodev)\n";
        let effective =
            macos_effective_options(output, Path::new("/Users/anastro/work space")).unwrap();
        for required in WORKSPACE_MOUNT_POLICY {
            assert!(effective.contains(required));
        }
    }
}
