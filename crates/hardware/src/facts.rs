//! What the hardware is: read from sysfs, `/proc` and DMI on Linux, `sysctl`
//! and `system_profiler` on macOS.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use anastro_api_types::hardware::{
    CpuFacts, DiskFacts, DiskKind, GpuFacts, HardwareFacts, MemoryFacts, MemoryModule, NicFacts,
    SystemFacts, Volume,
};

/// The CPU features placement may ask for (`cpu:<feature>`): x86 `flags`
/// and Arm `Features` as `/proc/cpuinfo` names them.
pub const NOTABLE_FEATURES: &[&str] = &[
    "avx",
    "avx2",
    "fma",
    "f16c",
    "bmi2",
    "aes",
    "vaes",
    "sha_ni",
    "avx512f",
    "avx512bw",
    "avx512vl",
    "avx512_vnni",
    "avx512_bf16",
    "avx512_fp16",
    "amx_tile",
    "amx_bf16",
    "amx_int8",
    "asimd",
    "asimddp",
    "sha2",
    "sha3",
    "sve",
    "sve2",
    "i8mm",
    "bf16",
    "atomics",
];

/// A role's directory, whose filesystem and disks the report names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoleDir {
    pub role: String,
    pub path: PathBuf,
}

impl RoleDir {
    pub fn new(role: &str, path: impl Into<PathBuf>) -> Self {
        Self {
            role: role.into(),
            path: path.into(),
        }
    }
}

/// Where Linux keeps what's read: `/` but in tests.
#[derive(Debug, Clone)]
pub struct Sys {
    pub root: PathBuf,
}

impl Default for Sys {
    fn default() -> Self {
        Self { root: "/".into() }
    }
}

impl Sys {
    fn path(&self, p: &str) -> PathBuf {
        self.root.join(p.trim_start_matches('/'))
    }

    fn read(&self, p: &str) -> Option<String> {
        read_trimmed(&self.path(p))
    }

    fn dirs(&self, p: &str) -> Vec<(String, PathBuf)> {
        let mut out: Vec<_> = std::fs::read_dir(self.path(p))
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| (e.file_name().to_string_lossy().into_owned(), e.path()))
            .collect();
        out.sort();
        out
    }
}

fn read_trimmed(p: &Path) -> Option<String> {
    let s = std::fs::read_to_string(p).ok()?;
    let s = s.trim().trim_matches('\0').trim();
    (!s.is_empty()).then(|| s.to_owned())
}

fn link_name(p: &Path) -> Option<String> {
    std::fs::read_link(p)
        .ok()?
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
}

/// Output of root-only and slow commands, read once per process: modules
/// don't change without a reboot.
#[derive(Debug, Clone, Default)]
pub struct Dmi {
    pub memory: Option<String>,
    pub memory_array: Option<String>,
    pub processor: Option<String>,
}

impl Dmi {
    pub async fn read() -> Self {
        let run = |t: &'static str| async move {
            let out = tokio::process::Command::new("dmidecode")
                .args(["-t", t])
                .output()
                .await
                .ok()?;
            out.status
                .success()
                .then(|| String::from_utf8_lossy(&out.stdout).into_owned())
        };
        Self {
            memory: run("17").await,
            memory_array: run("16").await,
            processor: run("4").await,
        }
    }
}

/// Linux: everything but what needs a command run each time.
pub async fn linux(sys: &Sys, dmi: &Dmi, roles: &[RoleDir]) -> HardwareFacts {
    let cpuinfo = sys.read("/proc/cpuinfo").unwrap_or_default();
    let mut cpu = cpu_from_cpuinfo(&cpuinfo, std::env::consts::ARCH);
    if cpu.model.is_empty()
        && let Some(v) = dmi.processor.as_deref().and_then(dmi_processor_version)
    {
        cpu.model = v;
    }
    topology(sys, &mut cpu);
    let mut memory = MemoryFacts {
        total_bytes: sys
            .read("/proc/meminfo")
            .and_then(|m| meminfo_total(&m))
            .unwrap_or(0),
        ..Default::default()
    };
    if let Some(d) = &dmi.memory {
        memory.modules = memory_modules(d);
    }
    memory.kind = memory.modules.iter().find_map(|m| m.kind.clone());
    memory.speed_mts = memory
        .modules
        .iter()
        .filter_map(|m| m.configured_mts.or(m.speed_mts))
        .max();
    memory.ecc = dmi.memory_array.as_deref().and_then(ecc);
    let mut disks = disks(sys);
    let volumes = volumes(sys, roles, &disks);
    for d in &mut disks {
        d.roles = volumes
            .iter()
            .filter(|v| v.disks.contains(&d.name))
            .map(|v| v.role.clone())
            .collect();
    }
    HardwareFacts {
        system: system(sys).await,
        cpu,
        memory,
        disks,
        volumes,
        gpus: gpus(sys).await,
        network: nics(sys),
    }
}

async fn system(sys: &Sys) -> SystemFacts {
    let dmi = |f: &str| {
        sys.read(&format!("/sys/class/dmi/id/{f}"))
            .filter(|v| !placeholder(v))
    };
    let os = sys
        .read("/etc/os-release")
        .and_then(|r| {
            r.lines()
                .find_map(|l| l.strip_prefix("PRETTY_NAME="))
                .map(|v| v.trim_matches('"').to_owned())
        })
        .unwrap_or_else(|| "Linux".into());
    let virtualized = tokio::process::Command::new("systemd-detect-virt")
        .arg("--vm")
        .output()
        .await
        .ok()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned())
        .filter(|v| !v.is_empty() && v != "none");
    SystemFacts {
        vendor: dmi("sys_vendor"),
        product: dmi("product_name"),
        board: dmi("board_name"),
        bios: dmi("bios_version"),
        virtualized,
        os,
        kernel: sys.read("/proc/sys/kernel/osrelease"),
    }
}

/// DMI's fillers for a field nobody set.
fn placeholder(v: &str) -> bool {
    let l = v.to_ascii_lowercase();
    l.is_empty()
        || l == "unknown"
        || l == "none"
        || l == "not specified"
        || l == "not available"
        || l.contains("to be filled")
        || l.contains("default string")
        || l == "system product name"
        || l == "system manufacturer"
        || l == "0x0000"
}

pub fn cpu_from_cpuinfo(cpuinfo: &str, arch: &str) -> CpuFacts {
    let field = |name: &str| {
        cpuinfo.lines().find_map(|l| {
            let (k, v) = l.split_once(':')?;
            (k.trim() == name).then(|| v.trim().to_owned())
        })
    };
    let threads = cpuinfo
        .lines()
        .filter(|l| l.split(':').next().is_some_and(|k| k.trim() == "processor"))
        .count()
        .max(1) as u32;
    let flags: BTreeSet<&str> = cpuinfo
        .lines()
        .filter_map(|l| l.split_once(':'))
        .filter(|(k, _)| matches!(k.trim(), "flags" | "Features"))
        .flat_map(|(_, v)| v.split_whitespace())
        .collect();
    let features = NOTABLE_FEATURES
        .iter()
        .filter(|f| flags.contains(*f))
        .map(|f| (*f).to_owned())
        .collect();
    let (vendor, model) = match field("vendor_id").as_deref() {
        Some("GenuineIntel") => ("intel".into(), field("model name").unwrap_or_default()),
        Some("AuthenticAMD") | Some("HygonGenuine") => {
            ("amd".into(), field("model name").unwrap_or_default())
        }
        Some(other) => (
            other.to_ascii_lowercase(),
            field("model name").unwrap_or_default(),
        ),
        None => {
            let implementer = field("CPU implementer").unwrap_or_default();
            let part = field("CPU part").unwrap_or_default();
            let (vendor, model) = arm_part(&implementer, &part);
            (
                vendor,
                field("model name")
                    .filter(|m| !m.is_empty())
                    .unwrap_or(model),
            )
        }
    };
    CpuFacts {
        vendor,
        model,
        arch: arch.into(),
        sockets: 1,
        cores: threads,
        threads,
        numa_nodes: 1,
        features,
        ..Default::default()
    }
}

/// Arm's `CPU implementer` and `CPU part`, as a vendor and model.
fn arm_part(implementer: &str, part: &str) -> (String, String) {
    let num = |s: &str| u32::from_str_radix(s.trim_start_matches("0x"), 16).ok();
    let vendor = match num(implementer) {
        Some(0x41) => "arm",
        Some(0x61) => "apple",
        Some(0x51) => "qualcomm",
        Some(0x48) => "hisilicon",
        Some(0xc0) => "ampere",
        Some(0x4e) => "nvidia",
        Some(0x46) => "fujitsu",
        _ => "arm",
    };
    let model = match (vendor, num(part)) {
        ("arm", Some(0xd08)) => "Cortex-A72",
        ("arm", Some(0xd0b)) => "Cortex-A76",
        ("arm", Some(0xd0c)) => "Neoverse N1",
        ("arm", Some(0xd40)) => "Neoverse V1",
        ("arm", Some(0xd49)) => "Neoverse N2",
        ("arm", Some(0xd4f)) => "Neoverse V2",
        ("arm", Some(0xd8e)) => "Neoverse N3",
        ("arm", Some(0xd84)) => "Neoverse V3",
        ("ampere", Some(0xac3)) => "AmpereOne",
        ("apple", Some(0x22 | 0x23 | 0x24 | 0x25 | 0x28 | 0x29)) => "M1",
        ("apple", Some(0x32 | 0x33 | 0x34 | 0x35 | 0x38 | 0x39)) => "M2",
        ("apple", Some(0x48 | 0x49)) => "M3",
        ("apple", Some(0x52 | 0x53)) => "M4",
        _ => "",
    };
    let model = if model.is_empty() {
        format!("{vendor} part {part}")
    } else if vendor == "apple" {
        format!("Apple {model}")
    } else {
        model.to_owned()
    };
    (vendor.into(), model)
}

fn dmi_processor_version(dmi: &str) -> Option<String> {
    dmi.lines()
        .find_map(|l| l.trim().strip_prefix("Version:"))
        .map(|v| v.trim().to_owned())
        .filter(|v| !placeholder(v))
}

/// Sockets, cores, clocks, caches and NUMA nodes from sysfs.
fn topology(sys: &Sys, cpu: &mut CpuFacts) {
    let mut packages = BTreeSet::new();
    let mut cores = BTreeSet::new();
    let mut max_khz = None::<u64>;
    let mut threads = 0;
    for (name, dir) in sys.dirs("/sys/devices/system/cpu") {
        let Some(n) = name.strip_prefix("cpu") else {
            continue;
        };
        if n.parse::<u32>().is_err() {
            continue;
        }
        threads += 1;
        let pkg = read_trimmed(&dir.join("topology/physical_package_id"));
        let core = read_trimmed(&dir.join("topology/core_id"));
        if let Some(p) = &pkg {
            packages.insert(p.clone());
        }
        if let (Some(p), Some(c)) = (pkg, core) {
            cores.insert((p, c));
        }
        if let Some(k) =
            read_trimmed(&dir.join("cpufreq/cpuinfo_max_freq")).and_then(|v| v.parse().ok())
        {
            max_khz = Some(max_khz.map_or(k, |m: u64| m.max(k)));
        }
    }
    if threads > 0 {
        cpu.threads = threads;
    }
    if !packages.is_empty() {
        cpu.sockets = packages.len() as u32;
    }
    cpu.cores = if cores.is_empty() {
        cpu.threads
    } else {
        cores.len() as u32
    };
    cpu.max_mhz = max_khz.map(|k| (k / 1000) as u32);
    for (_, dir) in sys.dirs("/sys/devices/system/cpu/cpu0/cache") {
        let level = read_trimmed(&dir.join("level"));
        let kind = read_trimmed(&dir.join("type"));
        let size = read_trimmed(&dir.join("size")).and_then(|s| cache_kib(&s));
        match (level.as_deref(), kind.as_deref()) {
            (Some("2"), Some("Unified" | "Data")) => cpu.l2_kib = size,
            (Some("3"), _) => cpu.l3_kib = size,
            _ => {}
        }
    }
    let numa = sys
        .dirs("/sys/devices/system/node")
        .iter()
        .filter(|(n, _)| {
            n.strip_prefix("node")
                .is_some_and(|i| i.parse::<u32>().is_ok())
        })
        .count();
    cpu.numa_nodes = numa.max(1) as u32;
    // Hybrid Intel: the kernel lists each kind's CPUs.
    let hybrid = |kind: &str| {
        sys.read(&format!("/sys/devices/{kind}/cpus"))
            .map(|r| cpu_list(&r).len() as u32)
    };
    if let (Some(p), Some(e)) = (hybrid("cpu_core"), hybrid("cpu_atom")) {
        cpu.performance_cores = Some(p);
        cpu.efficiency_cores = Some(e);
    }
}

fn cache_kib(s: &str) -> Option<u64> {
    let s = s.trim();
    if let Some(k) = s.strip_suffix('K') {
        k.parse().ok()
    } else if let Some(m) = s.strip_suffix('M') {
        m.parse::<u64>().ok().map(|m| m * 1024)
    } else {
        s.parse::<u64>().ok().map(|b| b / 1024)
    }
}

/// `0-3,8-11` as the CPUs in it.
fn cpu_list(s: &str) -> Vec<u32> {
    s.trim()
        .split(',')
        .filter(|p| !p.is_empty())
        .flat_map(|p| match p.split_once('-') {
            Some((a, b)) => match (a.parse::<u32>(), b.parse::<u32>()) {
                (Ok(a), Ok(b)) if a <= b => (a..=b).collect(),
                _ => Vec::new(),
            },
            None => p.parse().into_iter().collect(),
        })
        .collect()
}

pub fn meminfo_total(meminfo: &str) -> Option<u64> {
    meminfo
        .lines()
        .find_map(|l| l.strip_prefix("MemTotal:"))
        .and_then(|v| v.trim().strip_suffix("kB")?.trim().parse::<u64>().ok())
        .map(|kb| kb * 1024)
}

/// `dmidecode -t 17`: the modules installed.
pub fn memory_modules(dmi: &str) -> Vec<MemoryModule> {
    let mut out = Vec::new();
    for block in dmi.split("\n\n") {
        if !block.contains("Memory Device") {
            continue;
        }
        let f: BTreeMap<&str, &str> = block
            .lines()
            .filter_map(|l| l.trim().split_once(':'))
            .map(|(k, v)| (k.trim(), v.trim()))
            .collect();
        let Some(size) = f.get("Size").and_then(|s| dmi_size(s)) else {
            continue;
        };
        let text = |k: &str| f.get(k).map(|v| v.to_string()).filter(|v| !placeholder(v));
        let kind = text("Type").filter(|t| !matches!(t.as_str(), "RAM" | "Other" | "DRAM"));
        out.push(MemoryModule {
            locator: text("Locator").unwrap_or_default(),
            size_bytes: size,
            kind,
            speed_mts: f.get("Speed").and_then(|s| mts(s)),
            configured_mts: f
                .get("Configured Memory Speed")
                .or(f.get("Configured Clock Speed"))
                .and_then(|s| mts(s)),
            manufacturer: text("Manufacturer"),
            part: text("Part Number"),
        });
    }
    out
}

fn dmi_size(s: &str) -> Option<u64> {
    let mut it = s.split_whitespace();
    let n: u64 = it.next()?.parse().ok()?;
    let shift = match it.next()? {
        "kB" | "KB" => 10,
        "MB" => 20,
        "GB" => 30,
        "TB" => 40,
        _ => return None,
    };
    (n > 0).then(|| n << shift)
}

fn mts(s: &str) -> Option<u32> {
    let mut it = s.split_whitespace();
    let n: u32 = it.next()?.parse().ok()?;
    matches!(it.next(), Some("MT/s" | "MHz")).then_some(n)
}

/// `dmidecode -t 16`: whether the memory has ECC.
pub fn ecc(dmi: &str) -> Option<bool> {
    let kinds: Vec<&str> = dmi
        .lines()
        .filter_map(|l| l.trim().strip_prefix("Error Correction Type:"))
        .map(str::trim)
        .filter(|v| !matches!(*v, "Unknown" | "Other"))
        .collect();
    if kinds.is_empty() {
        return None;
    }
    Some(kinds.iter().any(|k| *k != "None"))
}

fn disks(sys: &Sys) -> Vec<DiskFacts> {
    let mut out = Vec::new();
    for (name, dir) in sys.dirs("/sys/block") {
        if ["loop", "ram", "zram", "dm-", "md", "nbd", "sr", "fd"]
            .iter()
            .any(|p| name.starts_with(p))
        {
            continue;
        }
        let sectors: u64 = read_trimmed(&dir.join("size"))
            .and_then(|s| s.parse().ok())
            .unwrap_or(0);
        if sectors == 0 {
            continue;
        }
        let dev = dir.join("device");
        let model = read_trimmed(&dev.join("model"));
        let driver = link_name(&dev.join("driver"));
        let rotational = read_trimmed(&dir.join("queue/rotational")).as_deref() == Some("1");
        let virtual_model = model.as_deref().is_some_and(|m| {
            let m = m.to_ascii_uppercase();
            ["QEMU", "VBOX", "VIRTUAL", "VMWARE", "MSFT"]
                .iter()
                .any(|v| m.contains(v))
        });
        let kind = if name.starts_with("vd")
            || name.starts_with("xvd")
            || driver.as_deref() == Some("virtio_blk")
            || virtual_model
        {
            DiskKind::Virtual
        } else if name.starts_with("nvme") {
            DiskKind::Nvme
        } else if rotational {
            DiskKind::Hdd
        } else {
            DiskKind::Ssd
        };
        out.push(DiskFacts {
            name,
            kind,
            size_bytes: sectors * 512,
            model,
            serial: read_trimmed(&dev.join("serial")),
            firmware: read_trimmed(&dev.join("firmware_rev")).or(read_trimmed(&dev.join("rev"))),
            roles: Vec::new(),
        });
    }
    out
}

fn volumes(sys: &Sys, roles: &[RoleDir], disks: &[DiskFacts]) -> Vec<Volume> {
    let mounts = sys.read("/proc/self/mounts").unwrap_or_default();
    roles
        .iter()
        .filter_map(|r| {
            let path = sys.path(&r.path.to_string_lossy());
            let st = rustix::fs::statvfs(&path).ok()?;
            let size = st.f_blocks * st.f_frsize;
            let free = st.f_bavail * st.f_frsize;
            let mut found = BTreeSet::new();
            if let Ok(meta) = std::fs::metadata(&path) {
                use std::os::unix::fs::MetadataExt;
                let (major, minor) = dev_numbers(meta.dev());
                block_disks(sys, major, minor, &mut found, 0);
            }
            let names: BTreeSet<&str> = disks.iter().map(|d| d.name.as_str()).collect();
            Some(Volume {
                role: r.role.clone(),
                path: r.path.to_string_lossy().into_owned(),
                filesystem: filesystem(&mounts, &r.path),
                size_bytes: size,
                free_bytes: free,
                disks: found
                    .into_iter()
                    .filter(|d| names.contains(d.as_str()))
                    .collect(),
            })
        })
        .collect()
}

/// The disks under a device: through partitions, device-mapper and RAID
/// members, and a loop device's backing file.
fn block_disks(sys: &Sys, major: u64, minor: u64, out: &mut BTreeSet<String>, depth: u32) {
    if depth > 8 {
        return;
    }
    if major == 0 {
        return;
    }
    let Ok(dir) = std::fs::canonicalize(sys.path(&format!("/sys/dev/block/{major}:{minor}")))
    else {
        return;
    };
    let name = dir
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    if dir.join("partition").exists() {
        if let Some(parent) = dir.parent().and_then(|p| p.file_name()) {
            out.insert(parent.to_string_lossy().into_owned());
        }
        return;
    }
    if name.starts_with("loop") {
        if let Some(file) = read_trimmed(&dir.join("loop/backing_file"))
            && let Ok(meta) = std::fs::metadata(sys.path(&file))
        {
            use std::os::unix::fs::MetadataExt;
            let (major, minor) = dev_numbers(meta.dev());
            block_disks(sys, major, minor, out, depth + 1);
        }
        return;
    }
    let slaves: Vec<_> = std::fs::read_dir(dir.join("slaves"))
        .into_iter()
        .flatten()
        .flatten()
        .collect();
    if slaves.is_empty() {
        out.insert(name);
        return;
    }
    for s in slaves {
        let Some(dev) = read_trimmed(&s.path().join("dev")) else {
            continue;
        };
        let Some((ma, mi)) = dev.split_once(':') else {
            continue;
        };
        if let (Ok(ma), Ok(mi)) = (ma.parse(), mi.parse()) {
            block_disks(sys, ma, mi, out, depth + 1);
        }
    }
}

/// Linux's `dev_t` as major and minor numbers.
fn dev_numbers(dev: u64) -> (u64, u64) {
    (
        ((dev >> 32) & 0xffff_f000) | ((dev >> 8) & 0x0fff),
        ((dev >> 12) & 0xffff_ff00) | (dev & 0xff),
    )
}

/// The type of the filesystem `path` is on, from `/proc/self/mounts`.
pub fn filesystem(mounts: &str, path: &Path) -> Option<String> {
    mounts
        .lines()
        .filter_map(|l| {
            let mut f = l.split_whitespace();
            let _src = f.next()?;
            let at = f.next()?.replace("\\040", " ");
            let fs = f.next()?;
            path.starts_with(&at).then(|| (at.len(), fs.to_owned()))
        })
        .max_by_key(|(len, _)| *len)
        .map(|(_, fs)| fs)
}

async fn gpus(sys: &Sys) -> Vec<GpuFacts> {
    let mut out = Vec::new();
    for (addr, dir) in sys.dirs("/sys/bus/pci/devices") {
        let class = read_trimmed(&dir.join("class")).unwrap_or_default();
        if !class.starts_with("0x03") {
            continue;
        }
        let vendor_id = read_trimmed(&dir.join("vendor")).unwrap_or_default();
        let vendor = match vendor_id.as_str() {
            "0x10de" => "nvidia",
            "0x1002" => "amd",
            "0x8086" => "intel",
            // Hypervisors' display adapters.
            "0x1af4" | "0x1234" | "0x1b36" | "0x15ad" | "0x1414" | "0x1013" | "0x80ee" => {
                continue;
            }
            other => other,
        }
        .to_owned();
        let device = read_trimmed(&dir.join("device")).unwrap_or_default();
        let name = lspci_name(&addr)
            .await
            .unwrap_or_else(|| format!("{vendor} device {device}"));
        let memory_bytes =
            read_trimmed(&dir.join("mem_info_vram_total")).and_then(|v| v.parse().ok());
        out.push(GpuFacts {
            vendor,
            name,
            pci_address: Some(addr.clone()),
            driver: link_name(&dir.join("driver")),
            memory_bytes,
            cores: None,
        });
    }
    if out.iter().any(|g| g.vendor == "nvidia")
        && let Some(smi) = nvidia_smi().await
    {
        for g in out.iter_mut().filter(|g| g.vendor == "nvidia") {
            let addr = g
                .pci_address
                .clone()
                .unwrap_or_default()
                .to_ascii_lowercase();
            if let Some((name, mem)) = smi.get(&addr) {
                g.name.clone_from(name);
                g.memory_bytes = Some(*mem);
            }
        }
    }
    out
}

async fn lspci_name(addr: &str) -> Option<String> {
    let out = tokio::process::Command::new("lspci")
        .args(["-mm", "-s", addr])
        .output()
        .await
        .ok()?;
    if !out.status.success() {
        return None;
    }
    // `00:02.0 "VGA compatible controller" "Intel Corporation" "Device name" ...`
    let text = String::from_utf8_lossy(&out.stdout);
    let quoted: Vec<&str> = text.split('"').skip(1).step_by(2).collect();
    match (quoted.get(1), quoted.get(2)) {
        (Some(v), Some(d)) => Some(format!("{v} {d}")),
        _ => None,
    }
}

/// `nvidia-smi`'s name and memory per PCI address (`0000:01:00.0`).
async fn nvidia_smi() -> Option<BTreeMap<String, (String, u64)>> {
    let out = tokio::process::Command::new("nvidia-smi")
        .args([
            "--query-gpu=pci.bus_id,name,memory.total",
            "--format=csv,noheader,nounits",
        ])
        .output()
        .await
        .ok()?;
    if !out.status.success() {
        return None;
    }
    Some(
        String::from_utf8_lossy(&out.stdout)
            .lines()
            .filter_map(|l| {
                let mut f = l.split(',').map(str::trim);
                let bus = f.next()?.to_ascii_lowercase();
                let name = f.next()?.to_owned();
                let mib: u64 = f.next()?.parse().ok()?;
                // nvidia-smi pads the domain to 8 digits.
                let bus = bus.strip_prefix("0000").unwrap_or(&bus).to_owned();
                Some((bus, (name, mib << 20)))
            })
            .collect(),
    )
}

fn nics(sys: &Sys) -> Vec<NicFacts> {
    sys.dirs("/sys/class/net")
        .into_iter()
        .filter(|(_, dir)| dir.join("device").exists())
        .map(|(name, dir)| {
            let up = read_trimmed(&dir.join("operstate")).as_deref() == Some("up");
            NicFacts {
                speed_mbps: read_trimmed(&dir.join("speed"))
                    .and_then(|s| s.parse::<i64>().ok())
                    .filter(|s| *s > 0)
                    .map(|s| s as u32),
                driver: link_name(&dir.join("device/driver")),
                up,
                name,
            }
        })
        .collect()
}

/// macOS: `sysctl` and `system_profiler`.
pub async fn macos(roles: &[RoleDir]) -> HardwareFacts {
    let sysctl = |name: &'static str| async move {
        let out = tokio::process::Command::new("/usr/sbin/sysctl")
            .args(["-n", name])
            .output()
            .await
            .ok()?;
        let v = String::from_utf8_lossy(&out.stdout).trim().to_owned();
        (out.status.success() && !v.is_empty()).then_some(v)
    };
    let num = |v: Option<String>| v.and_then(|v| v.parse::<u64>().ok());
    let hw = profiler("SPHardwareDataType").await;
    let hw = hw.as_ref().and_then(|v| v["SPHardwareDataType"].get(0));
    let s =
        |v: Option<&serde_json::Value>, k: &str| v.and_then(|v| v[k].as_str()).map(str::to_owned);
    let model = sysctl("machdep.cpu.brand_string")
        .await
        .or_else(|| s(hw, "chip_type"))
        .unwrap_or_default();
    let arch = std::env::consts::ARCH;
    let vendor = if model.starts_with("Apple") {
        "apple"
    } else if model.contains("Intel") {
        "intel"
    } else {
        "unknown"
    };
    let mut features = Vec::new();
    for (key, name) in [
        ("hw.optional.avx2_0", "avx2"),
        ("hw.optional.avx512f", "avx512f"),
        ("hw.optional.arm.FEAT_SHA3", "sha3"),
        ("hw.optional.arm.FEAT_BF16", "bf16"),
        ("hw.optional.arm.FEAT_I8MM", "i8mm"),
    ] {
        if sysctl(key).await.as_deref() == Some("1") {
            features.push(name.to_owned());
        }
    }
    if arch == "aarch64" {
        features.insert(0, "asimd".into());
    }
    let threads = num(sysctl("hw.logicalcpu").await).unwrap_or(1) as u32;
    let cpu = CpuFacts {
        vendor: vendor.into(),
        model,
        arch: arch.into(),
        sockets: num(sysctl("hw.packages").await).unwrap_or(1) as u32,
        cores: num(sysctl("hw.physicalcpu").await).unwrap_or(threads.into()) as u32,
        threads,
        performance_cores: num(sysctl("hw.perflevel0.physicalcpu").await).map(|n| n as u32),
        efficiency_cores: num(sysctl("hw.perflevel1.physicalcpu").await).map(|n| n as u32),
        max_mhz: num(sysctl("hw.cpufrequency_max").await).map(|hz| (hz / 1_000_000) as u32),
        l2_kib: num(sysctl("hw.l2cachesize").await).map(|b| b / 1024),
        l3_kib: num(sysctl("hw.l3cachesize").await).map(|b| b / 1024),
        numa_nodes: 1,
        features,
    };
    let mem = profiler("SPMemoryDataType").await;
    let kind = mem.as_ref().and_then(|m| {
        let m = &m["SPMemoryDataType"][0];
        m["dimm_type"]
            .as_str()
            .or_else(|| m["_items"][0]["dimm_type"].as_str())
            .map(str::to_owned)
    });
    let memory = MemoryFacts {
        total_bytes: num(sysctl("hw.memsize").await).unwrap_or(0),
        kind,
        ..Default::default()
    };
    let gpus = profiler("SPDisplaysDataType")
        .await
        .and_then(|v| v["SPDisplaysDataType"].as_array().cloned())
        .unwrap_or_default()
        .iter()
        .map(|g| GpuFacts {
            vendor: g["spdisplays_vendor"]
                .as_str()
                .map(|v| v.trim_start_matches("sppci_vendor_").to_ascii_lowercase())
                .unwrap_or_else(|| vendor.into()),
            name: g["sppci_model"].as_str().unwrap_or("GPU").to_owned(),
            cores: g["sppci_cores"].as_str().and_then(|c| c.parse().ok()),
            ..Default::default()
        })
        .collect();
    let disks: Vec<DiskFacts> = profiler("SPNVMeDataType")
        .await
        .and_then(|v| v["SPNVMeDataType"].as_array().cloned())
        .unwrap_or_default()
        .iter()
        .flat_map(|c| c["_items"].as_array().cloned().unwrap_or_default())
        .map(|d| DiskFacts {
            name: d["bsd_name"].as_str().unwrap_or("disk0").to_owned(),
            kind: DiskKind::Nvme,
            size_bytes: d["size_in_bytes"].as_u64().unwrap_or(0),
            model: d["device_model"].as_str().map(str::to_owned),
            serial: d["device_serial"].as_str().map(str::to_owned),
            firmware: d["device_revision"].as_str().map(str::to_owned),
            roles: Vec::new(),
        })
        .collect();
    let volumes = roles
        .iter()
        .filter_map(|r| {
            let st = rustix::fs::statvfs(&r.path).ok()?;
            Some(Volume {
                role: r.role.clone(),
                path: r.path.to_string_lossy().into_owned(),
                filesystem: Some("apfs".into()),
                size_bytes: st.f_blocks * st.f_frsize,
                free_bytes: st.f_bavail * st.f_frsize,
                // The internal SSD: APFS containers hide which.
                disks: disks.first().map(|d| d.name.clone()).into_iter().collect(),
            })
        })
        .collect();
    let os = tokio::process::Command::new("/usr/bin/sw_vers")
        .arg("-productVersion")
        .output()
        .await
        .ok()
        .map(|o| format!("macOS {}", String::from_utf8_lossy(&o.stdout).trim()))
        .unwrap_or_else(|| "macOS".into());
    HardwareFacts {
        system: SystemFacts {
            vendor: Some("Apple".into()),
            product: s(hw, "machine_model"),
            board: s(hw, "machine_name"),
            bios: s(hw, "boot_rom_version"),
            virtualized: (sysctl("kern.hv_vmm_present").await.as_deref() == Some("1"))
                .then(|| "apple".into()),
            os,
            kernel: sysctl("kern.osrelease").await,
        },
        cpu,
        memory,
        disks,
        volumes,
        gpus,
        network: Vec::new(),
    }
}

async fn profiler(kind: &str) -> Option<serde_json::Value> {
    let out = tokio::process::Command::new("/usr/sbin/system_profiler")
        .args([kind, "-json"])
        .output()
        .await
        .ok()?;
    serde_json::from_slice(&out.stdout).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    const XEON: &str = "processor\t: 0\nvendor_id\t: GenuineIntel\nmodel name\t: Intel(R) Xeon(R) Gold 6338 CPU @ 2.00GHz\nflags\t\t: fpu sse avx avx2 avx512f avx512bw sha_ni aes hypervisor\n\nprocessor\t: 1\nvendor_id\t: GenuineIntel\nmodel name\t: Intel(R) Xeon(R) Gold 6338 CPU @ 2.00GHz\nflags\t\t: fpu sse avx avx2 avx512f avx512bw sha_ni aes hypervisor\n";

    #[test]
    fn reads_x86_cpuinfo() {
        let c = cpu_from_cpuinfo(XEON, "x86_64");
        assert_eq!(c.vendor, "intel");
        assert_eq!(c.model, "Intel(R) Xeon(R) Gold 6338 CPU @ 2.00GHz");
        assert_eq!(c.threads, 2);
        assert_eq!(
            c.features,
            ["avx", "avx2", "aes", "sha_ni", "avx512f", "avx512bw"]
        );
    }

    #[test]
    fn names_arm_parts() {
        let c = cpu_from_cpuinfo(
            "processor\t: 0\nFeatures\t: fp asimd aes sha2 atomics sve\nCPU implementer\t: 0x41\nCPU part\t: 0xd0c\n",
            "aarch64",
        );
        assert_eq!(
            (c.vendor.as_str(), c.model.as_str()),
            ("arm", "Neoverse N1")
        );
        assert_eq!(c.features, ["aes", "asimd", "sha2", "sve", "atomics"]);
        let apple = cpu_from_cpuinfo(
            "processor\t: 0\nCPU implementer\t: 0x61\nCPU part\t: 0x039\n",
            "aarch64",
        );
        assert_eq!(apple.model, "Apple M2");
        let odd = cpu_from_cpuinfo(
            "processor\t: 0\nCPU implementer\t: 0x41\nCPU part\t: 0xfff\n",
            "aarch64",
        );
        assert_eq!(odd.model, "arm part 0xfff");
    }

    #[test]
    fn reads_memory_modules_and_ecc() {
        let dmi = "Handle 0x0040, DMI type 17, 92 bytes\nMemory Device\n\tSize: 32 GB\n\tLocator: DIMM_A1\n\tType: DDR5\n\tSpeed: 5600 MT/s\n\tManufacturer: Samsung\n\tPart Number: M321R4GA3BB6-CQKET\n\tConfigured Memory Speed: 4800 MT/s\n\nHandle 0x0041, DMI type 17, 92 bytes\nMemory Device\n\tSize: No Module Installed\n\tLocator: DIMM_A2\n\tType: Unknown\n\nHandle 0x0042, DMI type 17, 40 bytes\nMemory Device\n\tSize: 8192 MB\n\tLocator: DIMM 0\n\tType: RAM\n\tSpeed: Unknown\n\tManufacturer: QEMU\n\tPart Number: Not Specified\n";
        let m = memory_modules(dmi);
        assert_eq!(m.len(), 2);
        assert_eq!(m[0].size_bytes, 32 << 30);
        assert_eq!(m[0].kind.as_deref(), Some("DDR5"));
        assert_eq!(
            (m[0].speed_mts, m[0].configured_mts),
            (Some(5600), Some(4800))
        );
        assert_eq!(m[0].part.as_deref(), Some("M321R4GA3BB6-CQKET"));
        assert_eq!(m[1].size_bytes, 8 << 30);
        assert_eq!(m[1].kind, None);
        assert_eq!(m[1].part, None);
        assert_eq!(
            ecc("Physical Memory Array\n\tError Correction Type: Multi-bit ECC\n"),
            Some(true)
        );
        assert_eq!(
            ecc("Physical Memory Array\n\tError Correction Type: None\n"),
            Some(false)
        );
        assert_eq!(ecc(""), None);
    }

    #[test]
    fn finds_a_paths_filesystem() {
        let mounts = "/dev/root / ext4 rw 0 0\n/dev/nvme1n1 /var/lib/anastro-vms xfs rw 0 0\ntmpfs /run tmpfs rw 0 0\n";
        assert_eq!(
            filesystem(mounts, Path::new("/var/lib/anastro-vms")).as_deref(),
            Some("xfs")
        );
        assert_eq!(
            filesystem(mounts, Path::new("/var/lib/postgresql")).as_deref(),
            Some("ext4")
        );
    }

    #[test]
    fn reads_sysfs() {
        let root = tempfile::tempdir().unwrap();
        let w = |p: &str, v: &str| {
            let p = root.path().join(p);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, v).unwrap();
        };
        for (cpu, core) in [(0, 0), (1, 0), (2, 1), (3, 1)] {
            w(
                &format!("sys/devices/system/cpu/cpu{cpu}/topology/physical_package_id"),
                "0\n",
            );
            w(
                &format!("sys/devices/system/cpu/cpu{cpu}/topology/core_id"),
                &format!("{core}\n"),
            );
            w(
                &format!("sys/devices/system/cpu/cpu{cpu}/cpufreq/cpuinfo_max_freq"),
                "5700000\n",
            );
        }
        w("sys/devices/system/cpu/cpu0/cache/index2/level", "2");
        w("sys/devices/system/cpu/cpu0/cache/index2/type", "Unified");
        w("sys/devices/system/cpu/cpu0/cache/index2/size", "1024K");
        w("sys/devices/system/cpu/cpu0/cache/index3/level", "3");
        w("sys/devices/system/cpu/cpu0/cache/index3/type", "Unified");
        w("sys/devices/system/cpu/cpu0/cache/index3/size", "32768K");
        w("sys/devices/system/node/node0/cpulist", "0-3");
        w("sys/block/nvme0n1/size", "3907029168");
        w("sys/block/nvme0n1/queue/rotational", "0");
        w(
            "sys/block/nvme0n1/device/model",
            "Samsung SSD 990 PRO 2TB\n",
        );
        w("sys/block/nvme0n1/device/serial", "S7KHNJ0X123456\n");
        w("sys/block/sda/size", "1000");
        w("sys/block/sda/queue/rotational", "1");
        w("sys/block/vda/size", "1000");
        w("sys/block/loop0/size", "1000");
        w("sys/class/net/eth0/device/vendor", "0x8086");
        w("sys/class/net/eth0/operstate", "up");
        w("sys/class/net/eth0/speed", "2500");
        w("sys/class/net/anbr0/operstate", "up");
        let sys = Sys {
            root: root.path().into(),
        };
        let mut cpu = cpu_from_cpuinfo(XEON, "x86_64");
        topology(&sys, &mut cpu);
        assert_eq!((cpu.sockets, cpu.cores, cpu.threads), (1, 2, 4));
        assert_eq!(cpu.max_mhz, Some(5700));
        assert_eq!((cpu.l2_kib, cpu.l3_kib), (Some(1024), Some(32768)));
        assert_eq!(cpu.numa_nodes, 1);
        let d = disks(&sys);
        let kinds: Vec<_> = d.iter().map(|d| (d.name.as_str(), d.kind)).collect();
        assert_eq!(
            kinds,
            [
                ("nvme0n1", DiskKind::Nvme),
                ("sda", DiskKind::Hdd),
                ("vda", DiskKind::Virtual)
            ]
        );
        assert_eq!(d[0].size_bytes, 3907029168 * 512);
        assert_eq!(d[0].model.as_deref(), Some("Samsung SSD 990 PRO 2TB"));
        let n = nics(&sys);
        assert_eq!(n.len(), 1);
        assert_eq!(
            (n[0].name.as_str(), n[0].speed_mbps, n[0].up),
            ("eth0", Some(2500), true)
        );
    }

    #[test]
    fn parses_cpu_lists() {
        assert_eq!(cpu_list("0-3,8,10-11\n"), [0, 1, 2, 3, 8, 10, 11]);
        assert_eq!(cache_kib("2M"), Some(2048));
    }
}
