//! Installing (§3.4): booted from the installer, a node writes the image to its
//! `node.install_disk` with systemd-repart (the installer's payload: the ESP,
//! store slots A and B, and /var holding the node's key and config), fills slot
//! A with the system's store paths from its own store, makes the disk the first
//! boot entry, and reboots into it.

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
    fill_store(&partition(&name, 2)?, payload).await?;
    boot_entry(&name).await;
    tracing::info!(disk = %disk.display(), "installed");
    Ok(disk)
}

/// Slot A: an erofs of the installed system's closure, streamed from the
/// installer's own store, which holds it.
async fn fill_store(slot: &Path, payload: &Path) -> anyhow::Result<()> {
    let paths = std::fs::read_to_string(payload.join("store-paths"))
        .context("reading the installer's store paths")?;
    let names: Vec<&str> = paths
        .lines()
        .filter_map(|p| p.strip_prefix("/nix/store/"))
        .collect();
    let mut tar = Command::new("tar")
        .args(["-C", "/nix/store", "-cf", "-", "--"])
        .args(&names)
        .stdout(std::process::Stdio::piped())
        .spawn()
        .context("running tar")?;
    let stdout: std::process::Stdio = tar
        .stdout
        .take()
        .context("tar's output")?
        .try_into()
        .context("tar's output")?;
    let mkfs = Command::new("mkfs.erofs")
        .args(["--tar=f", "-zlz4hc", "-T0", "-Uclear"])
        .arg(slot)
        .stdin(stdout)
        .output();
    let (mkfs, tar) = tokio::join!(mkfs, tar.wait());
    let mkfs = mkfs.context("running mkfs.erofs")?;
    ensure!(
        mkfs.status.success(),
        "mkfs.erofs: {}",
        String::from_utf8_lossy(&mkfs.stderr).trim()
    );
    ensure!(tar.context("running tar")?.success(), "tar failed");
    Ok(())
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
