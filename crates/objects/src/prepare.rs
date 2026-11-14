//! `anastrod objects-prepare`, before Garage starts (as root, in a unit of
//! its own so the mount is the node's, not one service's): its data
//! directory on `node.storage.objects_disk`, formatted if it has no
//! filesystem and mounted, or a directory on the node's own disk (§12.5).
//! What Garage already keeps in the directory (its node key, layout and
//! data, from before the disk) moves onto the disk the first time.

use std::path::{Path, PathBuf};

use anyhow::{Context, bail};
use tokio::process::Command;

#[derive(clap::Args, Debug)]
pub struct PrepareArgs {
    /// `node.storage.objects_disk`.
    #[arg(long, env = "ANASTRO_OBJECTS_DISK")]
    pub disk: Option<PathBuf>,
    /// Where Garage keeps its metadata (`meta/`) and data (`data/`).
    #[arg(
        long,
        env = "ANASTRO_OBJECTS_DATA",
        default_value = "/var/lib/anastro-garage"
    )]
    pub dir: PathBuf,
    /// Who Garage runs as.
    #[arg(long, default_value = "garage")]
    pub owner: String,
}

pub async fn prepare(args: PrepareArgs) -> anyhow::Result<()> {
    let dir = &args.dir;
    std::fs::create_dir_all(dir)?;
    if let Some(disk) = &args.disk
        && !mounted_from(dir, disk)?
    {
        let fs = Command::new("blkid")
            .args(["-o", "value", "-s", "TYPE"])
            .arg(disk)
            .output()
            .await
            .context("blkid")?;
        // Only a disk with no filesystem at all is formatted.
        if String::from_utf8_lossy(&fs.stdout).trim().is_empty() {
            tracing::warn!(disk = %disk.display(), "formatting objects_disk");
            run(Command::new("mkfs.ext4")
                .args(["-q", "-F", "-L", "anastro-objects"])
                .arg(disk))
            .await?;
        }
        // Bring along what's in the directory now, onto a disk that holds
        // nothing of Garage's yet.
        let staging = dir.with_extension("moving");
        std::fs::create_dir_all(&staging)?;
        run(Command::new("mount")
            .args(["-o", "nodev,nosuid,noexec"])
            .arg(disk)
            .arg(&staging))
        .await?;
        let fresh = !staging.join("meta").exists();
        let copied = if fresh && dir.join("meta").exists() {
            run(Command::new("cp")
                .args(["-a", "--"])
                .arg(dir.join("meta"))
                .arg(dir.join("data"))
                .arg(&staging))
            .await
        } else {
            Ok(())
        };
        run(Command::new("umount").arg(&staging)).await?;
        std::fs::remove_dir(&staging).ok();
        copied?;
        run(Command::new("mount")
            .args(["-o", "nodev,nosuid,noexec"])
            .arg(disk)
            .arg(dir))
        .await?;
        tracing::info!(disk = %disk.display(), dir = %dir.display(), moved = fresh, "mounted objects_disk");
    }
    for sub in ["meta", "data"] {
        std::fs::create_dir_all(dir.join(sub))?;
    }
    run(Command::new("chown")
        .arg(format!("{0}:{0}", args.owner))
        .arg(dir)
        .arg(dir.join("meta"))
        .arg(dir.join("data")))
    .await?;
    Ok(())
}

/// Whether `disk` is what's mounted at `dir`: the directory's filesystem
/// is the disk's device. (A bind mount of the directory onto itself, as a
/// unit's ReadWritePaths makes, is a mount point too, of the wrong disk.)
fn mounted_from(dir: &Path, disk: &Path) -> anyhow::Result<bool> {
    use std::os::unix::fs::MetadataExt;
    let device = std::fs::metadata(disk.canonicalize()?)
        .with_context(|| format!("{}", disk.display()))?
        .rdev();
    Ok(std::fs::metadata(dir)?.dev() == device)
}

async fn run(cmd: &mut Command) -> anyhow::Result<()> {
    let out = cmd.output().await.with_context(|| format!("{cmd:?}"))?;
    if !out.status.success() {
        bail!(
            "{cmd:?}: {}: {}",
            out.status,
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(())
}
