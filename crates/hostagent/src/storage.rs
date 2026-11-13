//! Where machines' disks live (§2.3): `node.worker.vm_disk`, formatted on
//! first use and mounted at the VM directory; or, without one (single-node
//! clusters only), a fixed-size filesystem image on `EPHEMERAL`, which caps
//! what machines can take from the node's own disk.

use std::path::Path;

use anyhow::Context;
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
    let info = std::fs::read_to_string("/proc/self/mountinfo")?;
    for line in info.lines() {
        let mut fields = line.split(' ');
        let Some(mount_point) = fields.nth(4) else {
            continue;
        };
        let Some(options) = fields.next() else {
            continue;
        };
        if Path::new(&mount_point.replace("\\040", " ")) == dir {
            return Ok(Some(options.split(',').any(|option| option == "nodev")));
        }
    }
    Ok(None)
}
