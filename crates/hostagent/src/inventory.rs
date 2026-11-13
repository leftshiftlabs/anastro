//! What this host offers (§2.3, §9.6): its compute within
//! `node.worker.max_cpu`/`max_memory`, the space on `vm_disk`, the hypervisor,
//! and the CPU it passes to guests, which decides where a machine may
//! live-move.

use std::path::Path;

use anastro_agent_proto::Resources;
use anyhow::{Context, bail};
use sha2::{Digest, Sha256};
use tokio::process::Command;

/// `/dev/kvm` is there and usable (§2.3, validation).
pub fn check_kvm() -> anyhow::Result<()> {
    std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open("/dev/kvm")
        .map(drop)
        .context("the worker role needs /dev/kvm (hardware virtualization, or nested virtualization in a VM)")
}

pub fn cpus() -> u32 {
    std::thread::available_parallelism().map_or(1, |n| n.get() as u32)
}

#[cfg(target_os = "macos")]
pub fn memory_bytes() -> anyhow::Result<u64> {
    let out = std::process::Command::new("/usr/sbin/sysctl")
        .args(["-n", "hw.memsize"])
        .output()?;
    anyhow::ensure!(out.status.success(), "sysctl hw.memsize failed");
    String::from_utf8_lossy(&out.stdout)
        .trim()
        .parse()
        .context("hw.memsize")
}

#[cfg(not(target_os = "macos"))]
pub fn memory_bytes() -> anyhow::Result<u64> {
    let meminfo = std::fs::read_to_string("/proc/meminfo").context("reading /proc/meminfo")?;
    meminfo
        .lines()
        .find_map(|l| l.strip_prefix("MemTotal:"))
        .and_then(|v| v.trim().strip_suffix("kB")?.trim().parse::<u64>().ok())
        .map(|kb| kb * 1024)
        .context("/proc/meminfo: no MemTotal")
}

/// The size of the filesystem holding `dir`.
pub async fn disk_bytes(dir: &Path) -> anyhow::Result<u64> {
    let out = Command::new("df").arg("-Pk").arg(dir).output().await?;
    anyhow::ensure!(out.status.success(), "df {}", dir.display());
    let text = String::from_utf8_lossy(&out.stdout);
    text.lines()
        .nth(1)
        .and_then(|l| l.split_whitespace().nth(1)?.parse::<u64>().ok())
        .map(|kb| kb * 1024)
        .context("df: unexpected output")
}

/// What machines may use of `total`: `limit` is a share (`"50%"`) or an
/// amount (`"8"` CPUs, `"32G"` of memory).
pub fn cap(total: u64, limit: Option<&str>) -> anyhow::Result<u64> {
    let Some(limit) = limit.map(str::trim) else {
        return Ok(total);
    };
    if let Some(pct) = limit.strip_suffix('%') {
        let pct: f64 = pct.trim().parse().with_context(|| format!("{limit:?}"))?;
        if !(0.0..=100.0).contains(&pct) {
            bail!("{limit:?}: not a share of the host");
        }
        return Ok((total as f64 * pct / 100.0) as u64);
    }
    Ok(size(limit)?.min(total))
}

/// `32G`, `512M`, `2Ti`, `1024`: binary units.
pub fn size(s: &str) -> anyhow::Result<u64> {
    let s = s.trim();
    let digits = s.find(|c: char| !c.is_ascii_digit()).unwrap_or(s.len());
    let (n, unit) = s.split_at(digits);
    let n: u64 = n.parse().with_context(|| format!("{s:?}: not a size"))?;
    let shift = match unit.trim().trim_end_matches(['B', 'i']) {
        "" => 0,
        "K" | "k" => 10,
        "M" => 20,
        "G" => 30,
        "T" => 40,
        _ => bail!("{s:?}: unknown unit"),
    };
    n.checked_mul(1 << shift)
        .with_context(|| format!("{s:?}: too large"))
}

/// What machines here may use altogether.
pub async fn capacity(
    vm_dir: &Path,
    max_cpu: Option<&str>,
    max_memory: Option<&str>,
) -> anyhow::Result<Resources> {
    Ok(Resources {
        cpus: cap(u64::from(cpus()), max_cpu).context("max_cpu")?.max(1) as u32,
        memory_bytes: cap(memory_bytes()?, max_memory).context("max_memory")?,
        disk_bytes: disk_bytes(vm_dir).await?,
    })
}

/// The CPU model and features guests see, as a group name: hosts in one
/// group can take each other's machines live (§9.6).
pub fn migration_group(arch: &str, cpuinfo: &str) -> String {
    let field = |names: &[&str]| -> Vec<String> {
        let mut seen: Vec<String> = cpuinfo
            .lines()
            .filter_map(|l| l.split_once(':'))
            .filter(|(k, _)| names.contains(&k.trim()))
            .map(|(_, v)| v.trim().to_owned())
            .collect();
        seen.sort();
        seen.dedup();
        seen
    };
    // x86: vendor, family, model, flags. Arm: implementer, part, variant, features.
    let model = field(&[
        "vendor_id",
        "cpu family",
        "model",
        "model name",
        "CPU implementer",
        "CPU architecture",
        "CPU variant",
        "CPU part",
    ]);
    let mut features: Vec<&str> = Vec::new();
    let lists = field(&["flags", "Features"]);
    for l in &lists {
        features.extend(l.split_whitespace());
    }
    features.sort_unstable();
    features.dedup();
    let mut h = Sha256::new();
    h.update(model.join("\n"));
    h.update("\n\n");
    h.update(features.join(" "));
    let digest = data_encoding::HEXLOWER.encode(&h.finalize()[..6]);
    format!("{arch}-{digest}")
}

/// `cloud-hypervisor v54.0`.
pub async fn hypervisor(cloud_hypervisor: &str) -> anyhow::Result<String> {
    let out = Command::new(cloud_hypervisor)
        .arg("--version")
        .output()
        .await
        .with_context(|| format!("running {cloud_hypervisor} --version"))?;
    anyhow::ensure!(out.status.success(), "{cloud_hypervisor} --version failed");
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn caps() {
        assert_eq!(cap(16, Some("50%")).unwrap(), 8);
        assert_eq!(cap(16, Some("4")).unwrap(), 4);
        assert_eq!(cap(16, Some("40")).unwrap(), 16);
        assert_eq!(cap(16 << 30, Some("8G")).unwrap(), 8 << 30);
        assert_eq!(cap(16 << 30, Some("512MiB")).unwrap(), 512 << 20);
        assert_eq!(cap(10, None).unwrap(), 10);
        assert!(cap(10, Some("150%")).is_err());
        assert!(cap(10, Some("lots")).is_err());
    }

    #[test]
    fn migration_groups_follow_the_cpu() {
        let a = "processor\t: 0\nvendor_id\t: GenuineIntel\nmodel name\t: Xeon\nflags\t\t: sse avx avx2\n\nprocessor\t: 1\nvendor_id\t: GenuineIntel\nmodel name\t: Xeon\nflags\t\t: avx2 sse avx\n";
        let b = a.replace("avx2", "avx512f");
        let g = migration_group("x86_64", a);
        assert!(
            g.starts_with("x86_64-") && g.len() == "x86_64-".len() + 12,
            "{g}"
        );
        assert_eq!(
            g,
            migration_group("x86_64", &a.replace("processor\t: 1", "processor\t: 7"))
        );
        assert_ne!(g, migration_group("x86_64", &b));
        let arm = "processor\t: 0\nFeatures\t: fp asimd aes\nCPU implementer\t: 0x61\nCPU part\t: 0x039\n";
        assert_ne!(
            migration_group("aarch64", arm),
            migration_group("aarch64", &arm.replace("0x039", "0x038"))
        );
    }
}
