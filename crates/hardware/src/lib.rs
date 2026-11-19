//! Each node's hardware, its health and benchmarks (§2.4): `machined`
//! collects them into `/run/anastro/hardware.json`, and `apid`, the host
//! agent and the objects gateway publish that to the cluster.

pub mod bench;
pub mod facts;
pub mod health;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anastro_api_types::hardware::{
    BENCHMARK_VERSION, Benchmark, BenchmarkState, BenchmarkStatus, DiskKind, HardwareFacts,
    HardwareHealth, HardwareReport, HardwareSummary,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use time::OffsetDateTime;

pub use facts::{RoleDir, Sys};

/// Where `machined` keeps the node's report, readable by every service.
pub const REPORT: &str = "/run/anastro/hardware.json";
/// Where root's services (the host agent) ask for a benchmark.
pub const ROOT_REQUEST: &str = "/run/anastro/hardware-request.json";
/// `apid`'s and the objects gateway's, in their runtime directories.
pub const APID_REQUEST: &str = "/run/anastro-apid/hardware-request.json";
pub const OBJECTS_REQUEST: &str = "/run/anastro-objects/hardware-request.json";

const TICK: Duration = Duration::from_secs(5);
const FACTS_EVERY: Duration = Duration::from_secs(60);
const HEALTH_EVERY: Duration = Duration::from_secs(15 * 60);

/// A request for a benchmark, passed to `machined` as a file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileRequest {
    #[serde(with = "time::serde::rfc3339")]
    pub requested_at: OffsetDateTime,
    #[serde(default)]
    pub force: bool,
}

pub fn read_request(path: &Path) -> Option<FileRequest> {
    serde_json::from_slice(&std::fs::read(path).ok()?).ok()
}

pub fn write_request(path: &Path, req: &FileRequest) -> std::io::Result<()> {
    write_atomic(path, &serde_json::to_vec(req).expect("serializes"), 0o600)
}

pub fn read_report(path: &Path) -> Option<HardwareReport> {
    serde_json::from_slice(&std::fs::read(path).ok()?).ok()
}

fn write_atomic(path: &Path, bytes: &[u8], mode: u32) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, bytes)?;
    std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(mode))?;
    std::fs::rename(&tmp, path)
}

/// This platform's facts.
pub async fn facts(sys: &Sys, dmi: &facts::Dmi, roles: &[RoleDir]) -> HardwareFacts {
    if cfg!(target_os = "macos") {
        facts::macos(roles).await
    } else {
        facts::linux(sys, dmi, roles).await
    }
}

/// What identifies the hardware: a benchmark of other hardware is stale.
pub fn fingerprint(f: &HardwareFacts) -> String {
    let mut disks: Vec<_> = f
        .disks
        .iter()
        .map(|d| {
            format!(
                "{}|{}|{}",
                d.model.as_deref().unwrap_or(""),
                d.serial.as_deref().unwrap_or(&d.name),
                d.size_bytes
            )
        })
        .collect();
    disks.sort();
    let modules: Vec<_> = f
        .memory
        .modules
        .iter()
        .map(|m| {
            format!(
                "{}|{}|{}|{:?}",
                m.locator,
                m.size_bytes,
                m.part.as_deref().unwrap_or(""),
                m.configured_mts
            )
        })
        .collect();
    let mut h = Sha256::new();
    h.update(format!(
        "{}\n{}\n{}\n{}\n",
        f.cpu.vendor,
        f.cpu.model,
        f.cpu.threads,
        // Rounded: the kernel's MemTotal moves with its own reservations.
        f.memory.total_bytes >> 30,
    ));
    h.update(modules.join("\n"));
    h.update("\n\n");
    h.update(disks.join("\n"));
    data_encoding::HEXLOWER.encode(&h.finalize()[..8])
}

/// What placement may ask a worker for (§2.4): `cpu:<vendor>` and
/// `cpu:<feature>`, `mem:ecc`, and `disk:<kind>` of the disks under
/// `vm_disk`.
pub fn capabilities(f: &HardwareFacts) -> Vec<String> {
    let mut caps = Vec::new();
    if !f.cpu.vendor.is_empty() && f.cpu.vendor != "unknown" {
        caps.push(format!("cpu:{}", f.cpu.vendor));
    }
    caps.extend(f.cpu.features.iter().map(|x| format!("cpu:{x}")));
    if f.memory.ecc == Some(true) {
        caps.push("mem:ecc".into());
    }
    for v in f.volumes.iter().filter(|v| v.role == "vm_disk") {
        for d in f.disks.iter().filter(|d| v.disks.contains(&d.name)) {
            let kind = match d.kind {
                DiskKind::Nvme => "disk:nvme",
                DiskKind::Ssd => "disk:ssd",
                DiskKind::Hdd => "disk:hdd",
                DiskKind::Virtual | DiskKind::Unknown => continue,
            };
            caps.push(kind.into());
        }
    }
    caps.dedup();
    caps
}

fn stale(b: Option<&Benchmark>, fingerprint: &str) -> bool {
    b.is_none_or(|b| b.version != BENCHMARK_VERSION || b.fingerprint != fingerprint)
}

pub fn report(
    node: &str,
    facts: HardwareFacts,
    health: HardwareHealth,
    benchmark: Option<Benchmark>,
    status: BenchmarkStatus,
) -> HardwareReport {
    let fingerprint = fingerprint(&facts);
    HardwareReport {
        node: node.into(),
        collected_at: OffsetDateTime::now_utc(),
        capabilities: capabilities(&facts),
        benchmark_stale: stale(benchmark.as_ref(), &fingerprint),
        facts,
        health,
        benchmark,
        benchmark_status: status,
        fingerprint,
        image_version: image_version(),
        git_sha: option_env!("ANASTRO_GIT_SHA").map(Into::into),
    }
}

/// `IMAGE_VERSION` from os-release: the OS release a node image runs.
pub fn image_version() -> Option<String> {
    std::fs::read_to_string("/etc/os-release")
        .ok()?
        .lines()
        .find_map(|l| l.strip_prefix("IMAGE_VERSION="))
        .map(|v| v.trim_matches('"').to_owned())
}

/// A report without `machined`: a macOS worker's host agent, or a test.
/// It has no benchmark.
pub async fn local(node: &str, roles: &[RoleDir]) -> HardwareReport {
    let sys = Sys::default();
    let dmi = if cfg!(target_os = "linux") {
        facts::Dmi::read().await
    } else {
        facts::Dmi::default()
    };
    let f = facts(&sys, &dmi, roles).await;
    let h = health::collect(&sys, &f).await;
    report(
        node,
        f,
        h,
        None,
        BenchmarkStatus {
            message: Some("benchmarks run under machined".into()),
            ..Default::default()
        },
    )
}

/// The measures scores compare, and whether higher is better.
fn measures(r: &HardwareReport) -> BTreeMap<String, (f64, bool)> {
    let mut m = BTreeMap::new();
    let Some(b) = r.benchmark.as_ref().filter(|_| !r.benchmark_stale) else {
        return m;
    };
    let mut put = |k: String, v: Option<f64>, higher: bool| {
        if let Some(v) = v.filter(|v| *v > 0.0) {
            m.insert(k, (v, higher));
        }
    };
    put("cpu_single".into(), Some(b.cpu.single_thread), true);
    put("cpu_multi".into(), Some(b.cpu.multi_thread), true);
    put("memory_bandwidth".into(), Some(b.memory.copy_gbs), true);
    put("memory_latency".into(), Some(b.memory.latency_ns), false);
    for v in &b.volumes {
        for role in &v.roles {
            put(format!("{role}_seq_read"), v.seq_read_mbs, true);
            put(format!("{role}_rand_read"), v.rand_read_iops, true);
            put(format!("{role}_fsync"), v.fsync_p50_us, false);
        }
    }
    m
}

/// Each node's measures over the cluster's median, higher better; only
/// measures at least two nodes have.
pub fn scores(reports: &[&HardwareReport]) -> BTreeMap<String, BTreeMap<String, f64>> {
    let all: Vec<_> = reports.iter().map(|r| (&r.node, measures(r))).collect();
    let mut by_measure: BTreeMap<String, Vec<f64>> = BTreeMap::new();
    for (_, m) in &all {
        for (k, (v, _)) in m {
            by_measure.entry(k.clone()).or_default().push(*v);
        }
    }
    let medians: BTreeMap<String, f64> = by_measure
        .into_iter()
        .filter(|(_, v)| v.len() >= 2)
        .map(|(k, mut v)| {
            v.sort_by(f64::total_cmp);
            let n = v.len();
            let mid = if n % 2 == 1 {
                v[n / 2]
            } else {
                (v[n / 2 - 1] + v[n / 2]) / 2.0
            };
            (k, mid)
        })
        .collect();
    all.into_iter()
        .map(|(node, m)| {
            let s = m
                .iter()
                .filter_map(|(k, (v, higher))| {
                    let med = medians.get(k)?;
                    let r = if *higher { v / med } else { med / v };
                    Some((k.clone(), (r * 100.0).round() / 100.0))
                })
                .collect();
            (node.clone(), s)
        })
        .collect()
}

pub fn bytes(n: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    let mut v = n as f64;
    let mut i = 0;
    while v >= 1024.0 && i < UNITS.len() - 1 {
        v /= 1024.0;
        i += 1;
    }
    if v >= 10.0 || i == 0 {
        format!("{v:.0} {}", UNITS[i])
    } else {
        format!("{v:.1} {}", UNITS[i])
    }
}

pub fn summary(r: &HardwareReport, scores: BTreeMap<String, f64>) -> HardwareSummary {
    let f = &r.facts;
    let c = &f.cpu;
    let mut cpu = if c.model.is_empty() {
        format!("{} CPU", c.vendor)
    } else {
        c.model.clone()
    };
    if c.sockets > 1 {
        cpu.push_str(&format!(" ×{}", c.sockets));
    }
    cpu.push_str(&format!(", {} cores / {} threads", c.cores, c.threads));
    if let (Some(p), Some(e)) = (c.performance_cores, c.efficiency_cores) {
        cpu.push_str(&format!(" ({p}P + {e}E)"));
    }
    if let Some(mhz) = c.max_mhz {
        cpu.push_str(&format!(", {:.1} GHz", f64::from(mhz) / 1000.0));
    }
    let mut memory = format!("{} GiB", (f.memory.total_bytes + (1 << 29)) >> 30);
    match (&f.memory.kind, f.memory.speed_mts) {
        (Some(k), Some(s)) => memory.push_str(&format!(" {k}-{s}")),
        (Some(k), None) => memory.push_str(&format!(" {k}")),
        _ => {}
    }
    if f.memory.ecc == Some(true) {
        memory.push_str(" ECC");
    }
    let disks = f
        .volumes
        .iter()
        .map(|v| {
            let on: Vec<String> = f
                .disks
                .iter()
                .filter(|d| v.disks.contains(&d.name))
                .map(|d| {
                    let kind = match d.kind {
                        DiskKind::Nvme => "NVMe",
                        DiskKind::Ssd => "SSD",
                        DiskKind::Hdd => "HDD",
                        DiskKind::Virtual => "virtual",
                        DiskKind::Unknown => "disk",
                    };
                    match &d.model {
                        Some(m) => format!("{kind} {m}"),
                        None => format!("{kind} {}", bytes(d.size_bytes)),
                    }
                })
                .collect();
            let on = if on.is_empty() {
                v.filesystem.clone().unwrap_or_else(|| "unknown".into())
            } else {
                on.join(" + ")
            };
            format!(
                "{}: {on}, {} free of {}",
                v.role,
                bytes(v.free_bytes),
                bytes(v.size_bytes)
            )
        })
        .collect();
    let gpus = f
        .gpus
        .iter()
        .map(|g| match (g.memory_bytes, g.cores) {
            (Some(m), _) => format!("{} ({})", g.name, bytes(m)),
            (None, Some(n)) => format!("{} ({n} cores)", g.name),
            _ => g.name.clone(),
        })
        .collect();
    HardwareSummary {
        cpu,
        memory,
        disks,
        gpus,
        health: r.health.status,
        health_reasons: r.health.reasons.clone(),
        scores,
        benchmark_stale: r.benchmark_stale,
        image_version: r.image_version.clone(),
        git_sha: r.git_sha.clone(),
    }
}

#[derive(Serialize, Deserialize)]
struct Cache {
    benchmark: Benchmark,
}

/// Does the node run machines? A benchmark then waits unless forced.
async fn machines_running() -> bool {
    tokio::process::Command::new("systemctl")
        .args([
            "list-units",
            "--plain",
            "--no-legend",
            "--state=active",
            "anastro-vm-*",
        ])
        .output()
        .await
        .is_ok_and(|o| o.status.success() && !o.stdout.trim_ascii().is_empty())
}

type RolesFn = Box<dyn Fn() -> Vec<RoleDir> + Send + Sync>;
type EnrollFn = Box<dyn Fn() -> bool + Send + Sync>;

/// `machined`'s collector.
pub struct Collector {
    node: String,
    sys: Sys,
    roles: RolesFn,
    /// Whether to run the first benchmark by itself now: a node without a
    /// host agent, which asks for it before taking machines.
    enroll: EnrollFn,
    report_path: PathBuf,
    cache_path: PathBuf,
    request_paths: Vec<PathBuf>,
    dmi: facts::Dmi,
    state: Mutex<HardwareReport>,
    running: Arc<tokio::sync::Mutex<()>>,
}

pub struct Options {
    pub node: String,
    pub roles: RolesFn,
    pub enroll: EnrollFn,
    pub report_path: PathBuf,
    pub cache_path: PathBuf,
    pub request_paths: Vec<PathBuf>,
}

impl Collector {
    pub async fn new(o: Options) -> Arc<Self> {
        let sys = Sys::default();
        let dmi = if cfg!(target_os = "linux") {
            facts::Dmi::read().await
        } else {
            facts::Dmi::default()
        };
        let roles = (o.roles)();
        let f = facts(&sys, &dmi, &roles).await;
        // Health (smartctl) can take a while: the first round checks it.
        let h = HardwareHealth::default();
        let cached = std::fs::read(&o.cache_path)
            .ok()
            .and_then(|b| serde_json::from_slice::<Cache>(&b).ok())
            .map(|c| c.benchmark);
        let state = report(&o.node, f, h, cached, BenchmarkStatus::default());
        let c = Arc::new(Self {
            node: o.node,
            sys,
            roles: o.roles,
            enroll: o.enroll,
            report_path: o.report_path,
            cache_path: o.cache_path,
            request_paths: o.request_paths,
            dmi,
            state: Mutex::new(state),
            running: Arc::new(tokio::sync::Mutex::new(())),
        });
        c.write();
        c
    }

    pub fn report(&self) -> HardwareReport {
        self.state.lock().unwrap().clone()
    }

    fn write(&self) {
        let r = self.report();
        let bytes = serde_json::to_vec_pretty(&r).expect("serializes");
        if let Err(e) = write_atomic(&self.report_path, &bytes, 0o644) {
            tracing::warn!(path = %self.report_path.display(), error = %e, "writing the hardware report");
        }
    }

    fn update(&self, f: impl FnOnce(&mut HardwareReport)) {
        {
            let mut s = self.state.lock().unwrap();
            f(&mut s);
            let fresh = report(
                &self.node,
                std::mem::take(&mut s.facts),
                std::mem::take(&mut s.health),
                s.benchmark.take(),
                std::mem::take(&mut s.benchmark_status),
            );
            *s = fresh;
        }
        self.write();
    }

    /// Facts again; `true` if they changed.
    async fn refresh_facts(&self) -> bool {
        let f = facts(&self.sys, &self.dmi, &(self.roles)()).await;
        let changed = {
            let s = self.state.lock().unwrap();
            let mut a = serde_json::to_value(&s.facts).unwrap_or_default();
            let mut b = serde_json::to_value(&f).unwrap_or_default();
            // Free space moves all the time: not a change worth a write.
            for v in [&mut a, &mut b] {
                if let Some(vols) = v["volumes"].as_array_mut() {
                    for vol in vols {
                        vol["free_bytes"] = 0.into();
                    }
                }
            }
            a != b
        };
        if changed {
            self.update(|s| s.facts = f);
        }
        changed
    }

    async fn refresh_health(&self) {
        let f = self.report().facts;
        let h = health::collect(&self.sys, &f).await;
        let before = self.report().health.status;
        if h.status != before {
            tracing::warn!(from = ?before, to = ?h.status, reasons = ?h.reasons, "hardware health changed");
        }
        // Free space too, with health's rarer write.
        let f = facts(&self.sys, &self.dmi, &(self.roles)()).await;
        self.update(|s| {
            s.health = h;
            s.facts = f;
        });
    }

    /// Start a benchmark in the background, unless one runs.
    pub fn start(self: &Arc<Self>, force: bool, request: Option<OffsetDateTime>) -> bool {
        let Ok(guard) = self.running.clone().try_lock_owned() else {
            return false;
        };
        let c = self.clone();
        tokio::spawn(async move { c.benchmark(force, request, guard).await });
        true
    }

    async fn benchmark(
        &self,
        force: bool,
        request: Option<OffsetDateTime>,
        _guard: tokio::sync::OwnedMutexGuard<()>,
    ) {
        let now = Some(OffsetDateTime::now_utc());
        let keep = |s: &HardwareReport| s.benchmark_status.request.max(request);
        if !force && machines_running().await {
            tracing::info!("not benchmarking: machines are running here");
            self.update(|s| {
                s.benchmark_status = BenchmarkStatus {
                    state: BenchmarkState::Refused,
                    message: Some("machines are running here: force it to run anyway".into()),
                    request: keep(s),
                    updated_at: now,
                };
            });
            return;
        }
        self.update(|s| {
            s.benchmark_status = BenchmarkStatus {
                state: BenchmarkState::Running,
                message: None,
                request: keep(s),
                updated_at: now,
            };
        });
        self.refresh_facts().await;
        let r = self.report();
        tracing::info!("benchmarking the node's hardware");
        let b = bench::run(&r.fingerprint, r.facts.memory.total_bytes, &(self.roles)()).await;
        tracing::info!(
            ms = b.duration_ms,
            cpu = b.cpu.single_thread,
            memory = b.memory.copy_gbs,
            "benchmarked"
        );
        let saved = serde_json::to_vec_pretty(&Cache {
            benchmark: b.clone(),
        })
        .map_err(std::io::Error::other)
        .and_then(|bytes| write_atomic(&self.cache_path, &bytes, 0o644));
        if let Err(e) = saved {
            tracing::warn!(path = %self.cache_path.display(), error = %e, "saving the benchmark");
        }
        let errors: Vec<String> = b
            .volumes
            .iter()
            .filter_map(|v| Some(format!("{}: {}", v.path, v.error.as_ref()?)))
            .collect();
        self.update(|s| {
            s.benchmark = Some(b);
            s.benchmark_status = BenchmarkStatus {
                state: BenchmarkState::Idle,
                message: (!errors.is_empty()).then(|| errors.join("; ")),
                request: keep(s),
                updated_at: Some(OffsetDateTime::now_utc()),
            };
        });
    }

    /// The newest request in the request files that's not been taken.
    fn pending(&self) -> Option<FileRequest> {
        let taken = self.report().benchmark_status.request;
        self.request_paths
            .iter()
            .filter_map(|p| read_request(p))
            .filter(|r| taken.is_none_or(|t| r.requested_at > t))
            .max_by_key(|r| r.requested_at)
    }

    pub fn spawn(self: Arc<Self>) {
        tokio::spawn(async move {
            self.refresh_health().await;
            let mut facts_at = tokio::time::Instant::now();
            let mut health_at = tokio::time::Instant::now();
            let mut enrolled = false;
            loop {
                tokio::time::sleep(TICK).await;
                if let Some(req) = self.pending() {
                    self.start(req.force, Some(req.requested_at));
                } else if !enrolled && self.report().benchmark_stale && (self.enroll)() {
                    enrolled = true;
                    self.start(false, None);
                }
                if facts_at.elapsed() >= FACTS_EVERY {
                    facts_at = tokio::time::Instant::now();
                    self.refresh_facts().await;
                }
                if health_at.elapsed() >= HEALTH_EVERY {
                    health_at = tokio::time::Instant::now();
                    self.refresh_health().await;
                }
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use anastro_api_types::hardware::{
        CpuBenchmark, CpuFacts, DiskFacts, MemoryBenchmark, MemoryFacts, Volume, VolumeBenchmark,
    };

    fn facts() -> HardwareFacts {
        HardwareFacts {
            cpu: CpuFacts {
                vendor: "amd".into(),
                model: "AMD Ryzen 9 7950X 16-Core Processor".into(),
                arch: "x86_64".into(),
                sockets: 1,
                cores: 16,
                threads: 32,
                max_mhz: Some(5881),
                numa_nodes: 1,
                features: vec!["avx2".into(), "avx512f".into()],
                ..Default::default()
            },
            memory: MemoryFacts {
                total_bytes: (64 << 30) - (300 << 20),
                kind: Some("DDR5".into()),
                speed_mts: Some(5600),
                ecc: Some(true),
                modules: Vec::new(),
            },
            disks: vec![DiskFacts {
                name: "nvme0n1".into(),
                kind: DiskKind::Nvme,
                size_bytes: 2_000_398_934_016,
                model: Some("Samsung SSD 990 PRO 2TB".into()),
                serial: Some("S7KH".into()),
                ..Default::default()
            }],
            volumes: vec![Volume {
                role: "vm_disk".into(),
                path: "/var/lib/anastro-vms".into(),
                filesystem: Some("ext4".into()),
                size_bytes: 1 << 40,
                free_bytes: 600 << 30,
                disks: vec!["nvme0n1".into()],
            }],
            ..Default::default()
        }
    }

    fn bench(fp: &str, cpu: f64, fsync: f64) -> Benchmark {
        Benchmark {
            version: BENCHMARK_VERSION,
            fingerprint: fp.into(),
            started_at: OffsetDateTime::UNIX_EPOCH,
            duration_ms: 1,
            cpu: CpuBenchmark {
                single_thread: cpu,
                multi_thread: cpu * 16.0,
                threads: 32,
            },
            memory: MemoryBenchmark {
                copy_gbs: 50.0,
                latency_ns: 90.0,
            },
            volumes: vec![VolumeBenchmark {
                roles: vec!["vm_disk".into()],
                fsync_p50_us: Some(fsync),
                ..Default::default()
            }],
        }
    }

    #[test]
    fn derives_capabilities() {
        assert_eq!(
            capabilities(&facts()),
            ["cpu:amd", "cpu:avx2", "cpu:avx512f", "mem:ecc", "disk:nvme"]
        );
    }

    #[test]
    fn a_benchmark_of_other_hardware_is_stale() {
        let f = facts();
        let fp = fingerprint(&f);
        let r = report(
            "a",
            f.clone(),
            Default::default(),
            Some(bench(&fp, 1.0, 1.0)),
            Default::default(),
        );
        assert!(!r.benchmark_stale);
        let mut other = f.clone();
        other.disks[0].serial = Some("another".into());
        let r = report(
            "a",
            other,
            Default::default(),
            Some(bench(&fp, 1.0, 1.0)),
            Default::default(),
        );
        assert!(r.benchmark_stale);
        let mut old = bench(&fp, 1.0, 1.0);
        old.version = BENCHMARK_VERSION - 1;
        assert!(report("a", f, Default::default(), Some(old), Default::default()).benchmark_stale);
    }

    #[test]
    fn scores_compare_with_the_median() {
        let f = facts();
        let fp = fingerprint(&f);
        let mk = |node: &str, cpu, fsync| {
            report(
                node,
                f.clone(),
                Default::default(),
                Some(bench(&fp, cpu, fsync)),
                Default::default(),
            )
        };
        let (a, b, c) = (
            mk("a", 100.0, 20.0),
            mk("b", 200.0, 40.0),
            mk("c", 400.0, 80.0),
        );
        let lone = report("d", f.clone(), Default::default(), None, Default::default());
        let s = scores(&[&a, &b, &c, &lone]);
        assert_eq!(s["a"]["cpu_single"], 0.5);
        assert_eq!(s["c"]["cpu_single"], 2.0);
        // Lower latency scores higher.
        assert_eq!(s["a"]["vm_disk_fsync"], 2.0);
        assert_eq!(s["b"]["memory_bandwidth"], 1.0);
        assert!(s["d"].is_empty());
    }

    #[test]
    fn summarizes() {
        let f = facts();
        let r = report("a", f, Default::default(), None, Default::default());
        let s = summary(&r, BTreeMap::new());
        assert_eq!(
            s.cpu,
            "AMD Ryzen 9 7950X 16-Core Processor, 16 cores / 32 threads, 5.9 GHz"
        );
        assert_eq!(s.memory, "64 GiB DDR5-5600 ECC");
        assert_eq!(
            s.disks,
            ["vm_disk: NVMe Samsung SSD 990 PRO 2TB, 600 GiB free of 1.0 TiB"]
        );
        assert!(s.benchmark_stale);
    }
}
