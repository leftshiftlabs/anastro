//! `anastrod objects-prepare`, before Garage starts (as root): its data
//! directory on `node.storage.objects_disk`, formatted if it has no
//! filesystem and mounted, or a directory on the node's own disk (§12.5).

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
        && !mounted(dir)?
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
        run(Command::new("mount")
            .args(["-o", "nodev,nosuid,noexec"])
            .arg(disk)
            .arg(dir))
        .await?;
        tracing::info!(disk = %disk.display(), dir = %dir.display(), "mounted objects_disk");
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

/// Whether something is mounted at `dir`.
fn mounted(dir: &Path) -> anyhow::Result<bool> {
    let dir = dir.canonicalize()?;
    let info = std::fs::read_to_string("/proc/self/mountinfo").context("mountinfo")?;
    Ok(info
        .lines()
        .filter_map(|l| l.split(' ').nth(4))
        .any(|m| Path::new(&m.replace("\\040", " ")) == dir))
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
