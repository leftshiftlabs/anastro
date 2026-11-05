//! Installing (§3.4): booted from the installer, a node writes the image to its
//! `node.install_disk` with systemd-repart (the installer's payload: the ESP,
//! store slot A, an empty slot B, and /var holding the node's key and config),
//! makes it the first boot entry, and reboots into it.

use std::path::{Path, PathBuf};

use anastro_config::Config;
use anyhow::{Context as _, bail, ensure};
use tokio::process::Command;

use super::upgrade::store_disk;

/// Install to the config's `install_disk`; the disk it went to.
pub async fn install(cfg: &Config, payload: &Path) -> anyhow::Result<PathBuf> {
    let wanted = &cfg
        .node
        .as_ref()
        .context("the config is for no node")?
        .install_disk;
    let disk = std::fs::canonicalize(wanted)
        .with_context(|| format!("node.install_disk: no disk {wanted}"))?;
    let name = disk
        .file_name()
        .context("node.install_disk has no name")?
        .to_string_lossy()
        .into_owned();
    let sys = Path::new("/sys/class/block").join(&name);
    ensure!(
        sys.exists(),
        "node.install_disk: {wanted} isn't a block device"
    );
    ensure!(
        !sys.join("partition").exists(),
        "node.install_disk: {wanted} is a partition; give the whole disk"
    );
    if let Ok(booted) = store_disk().await {
        ensure!(
            booted != disk,
            "node.install_disk: {wanted} is the installer's own disk"
        );
    }

    tracing::warn!(disk = %disk.display(), "installing: erasing the disk");
    run(Command::new("systemd-repart")
        .arg(format!(
            "--definitions={}",
            payload.join("repart.d").display()
        ))
        .args(["--dry-run=no", "--empty=force", "--discard=no"])
        .arg(&disk))
    .await?;
    run(Command::new("udevadm").arg("settle")).await?;
    boot_entry(&name).await;
    tracing::info!(disk = %disk.display(), "installed");
    Ok(disk)
}

/// Put the installed disk's systemd-boot first in the firmware's boot order,
/// ahead of the installer. Without EFI variables the disk still boots by the
/// removable-media path, so that's only a warning.
async fn boot_entry(disk: &str) {
    let result = async {
        let esp = partition(disk, 1)?;
        let dir = std::env::temp_dir().join("anastro-esp");
        std::fs::create_dir_all(&dir)?;
        run(Command::new("mount").arg(&esp).arg(&dir)).await?;
        let installed = run(Command::new("bootctl")
            .arg(format!("--esp-path={}", dir.display()))
            .arg("install"))
        .await;
        run(Command::new("umount").arg(&dir)).await?;
        installed
    }
    .await;
    if let Err(e) = result {
        tracing::warn!(
            error = format!("{e:#}"),
            "adding a boot entry for the installed disk"
        );
    }
}

fn partition(disk: &str, number: u32) -> anyhow::Result<PathBuf> {
    for entry in std::fs::read_dir(Path::new("/sys/class/block").join(disk))? {
        let entry = entry?;
        let Ok(n) = std::fs::read_to_string(entry.path().join("partition")) else {
            continue;
        };
        if n.trim() == number.to_string() {
            return Ok(Path::new("/dev").join(entry.file_name()));
        }
    }
    bail!("{disk} has no partition {number}")
}

async fn run(cmd: &mut Command) -> anyhow::Result<()> {
    let name = cmd.as_std().get_program().to_string_lossy().into_owned();
    let out = cmd
        .output()
        .await
        .with_context(|| format!("running {name}"))?;
    ensure!(
        out.status.success(),
        "{name}: {}",
        String::from_utf8_lossy(&out.stderr).trim()
    );
    Ok(())
}
