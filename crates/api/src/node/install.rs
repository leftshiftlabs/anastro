//! Installing (§3.4): booted from the installer, a node writes the image to its
//! `node.install_disk` with systemd-repart (the installer's payload: the ESP,
//! store slots A and B, and /var holding the node's key and config, encrypted
//! with a key the machine's TPM seals to the Secure Boot state and the image's
//! signed PCR 11 policy). Slot A is
//! the installer's own store and hash partitions, block for block, under the
//! UUIDs the installed UKI finds them by; the ESP's files are the installer
//! ESP's `/anastro`. It then makes the disk the first boot entry, and reboots
//! into it. Booted from the installer ISO, both come from the ISO instead: its
//! store and hash tree as the initrd attached them, and its own `/anastro`.

use std::path::{Path, PathBuf};

use anastro_config::Config;
use anyhow::{Context as _, bail, ensure};
use tokio::process::Command;

use super::upgrade::{boot_disk, boot_partition};

/// Where the installer ISO's initrd mounts its filesystem (nix/modules/image.nix).
const ISO: &str = "/run/anastro-iso";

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
    if let Ok(booted) = boot_disk() {
        ensure!(
            booted != disk,
            "node.install_disk: {wanted} is the installer's own disk"
        );
    }

    ensure!(
        Path::new("/sys/class/tpm/tpm0").exists(),
        "this machine has no TPM: /var's key is sealed by it"
    );

    let slot = SlotA::booted()?;
    let work = std::env::temp_dir().join("anastro-install");
    std::fs::remove_dir_all(&work).ok();
    let defs = work.join("repart.d");
    std::fs::create_dir_all(&defs)?;
    for entry in std::fs::read_dir(payload.join("repart.d"))? {
        let entry = entry?;
        std::fs::copy(entry.path(), defs.join(entry.file_name()))?;
    }
    // The installer ESP, mounted below; or the ISO, which holds the same files.
    let iso = Path::new(ISO);
    let from_iso = iso.join("anastro").is_dir();
    let esp = if from_iso {
        iso.to_path_buf()
    } else {
        let esp = work.join("esp");
        std::fs::create_dir_all(&esp)?;
        esp
    };
    append(
        &defs.join("00-esp.conf"),
        &format!("CopyFiles={}/anastro:/", esp.display()),
    )?;
    append(
        &defs.join("10-store-verity-a.conf"),
        &format!("CopyBlocks={}\nUUID={}", slot.hash_from, slot.hash),
    )?;
    append(
        &defs.join("20-store-a.conf"),
        &format!("CopyBlocks={}\nUUID={}", slot.data_from, slot.data),
    )?;

    // How /var's key is sealed: to PCR 7, and to the image's signed PCR 11
    // policy when it has one (the payload's systemd-repart options).
    let tpm2 = std::fs::read_to_string(payload.join("tpm2-args"))
        .context("reading the payload's tpm2-args")?;

    tracing::warn!(disk = %disk.display(), "installing: erasing the disk");
    if !from_iso {
        run(Command::new("mount")
            .args(["-o", "ro"])
            .arg(boot_partition()?)
            .arg(&esp))
        .await?;
    }
    let written = run(Command::new("systemd-repart")
        .arg(format!("--definitions={}", defs.display()))
        .args(["--dry-run=no", "--empty=force", "--discard=no"])
        .args(tpm2.lines())
        .arg(&disk))
    .await;
    let finished = async {
        written?;
        run(Command::new("udevadm").arg("settle")).await?;
        boot_entry(&name, &esp.join("anastro")).await;
        anyhow::Ok(())
    }
    .await;
    if !from_iso {
        run(Command::new("umount").arg(&esp)).await?;
    }
    finished?;
    tracing::info!(disk = %disk.display(), "installed");
    Ok(disk)
}

/// Slot A's devices: the store's (data) and its hash tree's, as the
/// installer booted them (systemd.verity_usr_{data,hash}=: PARTUUID=… for the
/// installer's partitions, the ISO's loop devices by path) and the UUIDs the
/// installed UKI finds them by: its usrhash= halves.
struct SlotA {
    data_from: String,
    hash_from: String,
    data: String,
    hash: String,
}

impl SlotA {
    fn booted() -> anyhow::Result<Self> {
        let cmdline = std::fs::read_to_string("/proc/cmdline")?;
        let arg = |key: &str| {
            cmdline
                .split_whitespace()
                .find_map(|w| w.strip_prefix(key))
                .map(str::to_owned)
                .with_context(|| format!("not booted with {key}… on the kernel command line"))
        };
        let usrhash = arg("usrhash=")?;
        ensure!(
            usrhash.len() == 64 && usrhash.chars().all(|c| c.is_ascii_hexdigit()),
            "usrhash= isn't a SHA-256 root hash"
        );
        let uuid = |h: &str| {
            format!(
                "{}-{}-{}-{}-{}",
                &h[0..8],
                &h[8..12],
                &h[12..16],
                &h[16..20],
                &h[20..32]
            )
        };
        let device = |key: &str| {
            arg(key).map(|v| match v.strip_prefix("PARTUUID=") {
                Some(uuid) => format!("/dev/disk/by-partuuid/{uuid}"),
                None => v,
            })
        };
        Ok(Self {
            data_from: device("systemd.verity_usr_data=")?,
            hash_from: device("systemd.verity_usr_hash=")?,
            data: uuid(&usrhash[..32]),
            hash: uuid(&usrhash[32..]),
        })
    }
}

fn append(path: &Path, lines: &str) -> std::io::Result<()> {
    use std::io::Write as _;
    let mut f = std::fs::OpenOptions::new().append(true).open(path)?;
    writeln!(f, "{lines}")
}

/// Put the installed disk's systemd-boot first in the firmware's boot order,
/// ahead of the installer. bootctl copies the system's own systemd-boot,
/// which isn't signed for Secure Boot, so the image's (from `image_esp`, the
/// installed ESP's files) goes back over it. Without EFI variables the disk
/// still boots by the removable-media path, so that's only a warning.
async fn boot_entry(disk: &str, image_esp: &Path) {
    let result = async {
        let esp = partition(disk, 1)?;
        let dir = std::env::temp_dir().join("anastro-esp");
        std::fs::create_dir_all(&dir)?;
        run(Command::new("mount").arg(&esp).arg(&dir)).await?;
        let installed = async {
            run(Command::new("bootctl")
                .arg(format!("--esp-path={}", dir.display()))
                .arg("install"))
            .await?;
            for entry in std::fs::read_dir(image_esp.join("EFI/BOOT"))? {
                let name = entry?.file_name().to_string_lossy().into_owned();
                // BOOTAA64.EFI: systemd-bootaa64.efi.
                let Some(arch) = name
                    .strip_prefix("BOOT")
                    .and_then(|n| n.strip_suffix(".EFI"))
                else {
                    continue;
                };
                let from = image_esp.join("EFI/BOOT").join(&name);
                std::fs::copy(&from, dir.join("EFI/BOOT").join(&name))?;
                std::fs::copy(
                    &from,
                    dir.join("EFI/systemd")
                        .join(format!("systemd-boot{}.efi", arch.to_ascii_lowercase())),
                )?;
            }
            anyhow::Ok(())
        }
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
