//! What each node's hardware is, how healthy it is, and how fast (§2.4).

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use time::OffsetDateTime;
use utoipa::{IntoParams, ToSchema};

/// Benchmarks of another version aren't comparable: a new one re-runs them.
pub const BENCHMARK_VERSION: u32 = 1;

/// One node's report, as `machined` keeps it (`/run/anastro/hardware.json`).
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct HardwareReport {
    pub node: String,
    #[serde(with = "time::serde::rfc3339")]
    pub collected_at: OffsetDateTime,
    pub facts: HardwareFacts,
    pub health: HardwareHealth,
    /// The last benchmark, if one ran on this hardware.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub benchmark: Option<Benchmark>,
    /// `benchmark` is missing, or ran on other hardware or another version.
    #[serde(default)]
    pub benchmark_stale: bool,
    #[serde(default)]
    pub benchmark_status: BenchmarkStatus,
    /// What identifies this hardware: CPU, memory modules and disks.
    pub fingerprint: String,
    /// What a worker derives from it for placement, e.g. `cpu:avx512f`,
    /// `disk:nvme`, `mem:ecc`.
    #[serde(default)]
    pub capabilities: Vec<String>,
    /// The OS release the node runs (`IMAGE_VERSION`), if it's an image.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image_version: Option<String>,
    /// The Anastro commit the reporting service was built from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub git_sha: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, ToSchema)]
pub struct HardwareFacts {
    pub system: SystemFacts,
    pub cpu: CpuFacts,
    pub memory: MemoryFacts,
    #[serde(default)]
    pub disks: Vec<DiskFacts>,
    /// The filesystems the node's roles keep their data on.
    #[serde(default)]
    pub volumes: Vec<Volume>,
    #[serde(default)]
    pub gpus: Vec<GpuFacts>,
    #[serde(default)]
    pub network: Vec<NicFacts>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, ToSchema)]
pub struct SystemFacts {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vendor: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub product: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub board: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bios: Option<String>,
    /// The hypervisor the node itself runs under (`kvm`, `vmware`, ...);
    /// unset on bare metal.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub virtualized: Option<String>,
    pub os: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kernel: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, ToSchema)]
pub struct CpuFacts {
    /// `intel`, `amd`, `apple`, `arm`, ...
    pub vendor: String,
    pub model: String,
    /// `x86_64` or `aarch64`.
    pub arch: String,
    pub sockets: u32,
    /// Physical cores, all sockets.
    pub cores: u32,
    /// Hardware threads, all sockets.
    pub threads: u32,
    /// Apple silicon and hybrid x86: performance and efficiency cores.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub performance_cores: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub efficiency_cores: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_mhz: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub l2_kib: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub l3_kib: Option<u64>,
    pub numa_nodes: u32,
    /// The instruction set extensions that matter for placement, e.g.
    /// `avx2`, `avx512f`, `amx_tile`, `sha_ni`, `sve2`.
    #[serde(default)]
    pub features: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, ToSchema)]
pub struct MemoryFacts {
    pub total_bytes: u64,
    /// `DDR5`, `LPDDR5`, ... (from the modules, as root).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    /// The fastest configured speed among the modules, in MT/s.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub speed_mts: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ecc: Option<bool>,
    #[serde(default)]
    pub modules: Vec<MemoryModule>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct MemoryModule {
    pub locator: String,
    pub size_bytes: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    /// Rated speed, MT/s.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub speed_mts: Option<u32>,
    /// The speed it runs at, MT/s.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub configured_mts: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub manufacturer: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub part: Option<String>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum DiskKind {
    Nvme,
    Ssd,
    Hdd,
    /// A hypervisor's disk (virtio, ...): what's behind it is unknown.
    Virtual,
    #[default]
    Unknown,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, ToSchema)]
pub struct DiskFacts {
    /// `nvme0n1`, `sda`.
    pub name: String,
    pub kind: DiskKind,
    pub size_bytes: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub serial: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub firmware: Option<String>,
    /// The roles whose volumes are on it.
    #[serde(default)]
    pub roles: Vec<String>,
}

/// A role's data and the filesystem holding it.
#[derive(Debug, Clone, Default, Serialize, Deserialize, ToSchema)]
pub struct Volume {
    /// `system` (EPHEMERAL), `vm_disk`, `postgres` or `objects`.
    pub role: String,
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub filesystem: Option<String>,
    pub size_bytes: u64,
    pub free_bytes: u64,
    /// The disks it's on, by `DiskFacts::name`.
    #[serde(default)]
    pub disks: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, ToSchema)]
pub struct GpuFacts {
    /// `nvidia`, `amd`, `intel`, `apple`, or the PCI vendor ID.
    pub vendor: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pci_address: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub driver: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory_bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cores: Option<u32>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, ToSchema)]
pub struct NicFacts {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub driver: Option<String>,
    /// Negotiated link speed; unset while down or unknown.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub speed_mbps: Option<u32>,
    pub up: bool,
}

#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, ToSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum HardwareStatus {
    /// Nothing reports health here (no SMART on a virtual disk, say).
    #[default]
    Unknown,
    Ok,
    Warn,
    Failing,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, ToSchema)]
pub struct HardwareHealth {
    /// The worst of the parts'.
    pub status: HardwareStatus,
    #[serde(default)]
    pub reasons: Vec<String>,
    #[serde(default, with = "time::serde::rfc3339::option")]
    pub checked_at: Option<OffsetDateTime>,
    #[serde(default)]
    pub disks: Vec<DiskHealth>,
    /// ECC errors the kernel counted (EDAC), when it has a memory controller
    /// driver.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory_corrected_errors: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory_uncorrected_errors: Option<u64>,
    /// Times the CPU throttled for heat since boot, all packages.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cpu_throttle_events: Option<u64>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, ToSchema)]
pub struct DiskHealth {
    pub disk: String,
    pub status: HardwareStatus,
    #[serde(default)]
    pub reasons: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub smart_passed: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub temperature_c: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub power_on_hours: Option<u64>,
    /// NVMe: the share of its rated endurance used; can pass 100.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub percentage_used: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub available_spare_pct: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub media_errors: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub critical_warning: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reallocated_sectors: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_sectors: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data_written_bytes: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct Benchmark {
    pub version: u32,
    /// `HardwareReport::fingerprint` when it ran.
    pub fingerprint: String,
    #[serde(with = "time::serde::rfc3339")]
    pub started_at: OffsetDateTime,
    pub duration_ms: u64,
    pub cpu: CpuBenchmark,
    pub memory: MemoryBenchmark,
    #[serde(default)]
    pub volumes: Vec<VolumeBenchmark>,
}

/// A fixed integer workload (fill, sort and sum 1 MiB), the same everywhere.
#[derive(Debug, Clone, Default, Serialize, Deserialize, ToSchema)]
pub struct CpuBenchmark {
    /// Rounds a second on one thread.
    pub single_thread: f64,
    /// Rounds a second on every thread.
    pub multi_thread: f64,
    pub threads: u32,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, ToSchema)]
pub struct MemoryBenchmark {
    /// Copy bandwidth on every thread, GB/s read plus written (as STREAM).
    pub copy_gbs: f64,
    /// A dependent random load, beyond the caches.
    pub latency_ns: f64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, ToSchema)]
pub struct VolumeBenchmark {
    /// The roles on this filesystem.
    pub roles: Vec<String>,
    pub path: String,
    /// The test bypassed the page cache (`O_DIRECT`); without it, reads are
    /// the cache's.
    pub direct: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seq_read_mbs: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seq_write_mbs: Option<f64>,
    /// 4 KiB at queue depth 32.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rand_read_iops: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rand_write_iops: Option<f64>,
    /// A 4 KiB write and `fsync`, one at a time: what a database commit waits.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fsync_p50_us: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fsync_p99_us: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum BenchmarkState {
    #[default]
    Idle,
    Running,
    /// The last request wasn't run: machines were running and it wasn't
    /// forced.
    Refused,
    Failed,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, ToSchema)]
pub struct BenchmarkStatus {
    pub state: BenchmarkState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    /// The last request `machined` took, so it isn't taken twice.
    #[serde(default, with = "time::serde::rfc3339::option")]
    pub request: Option<OffsetDateTime>,
    #[serde(default, with = "time::serde::rfc3339::option")]
    pub updated_at: Option<OffsetDateTime>,
}

/// A request to benchmark a node.
#[derive(Debug, Clone, Default, Serialize, Deserialize, ToSchema, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct BenchmarkRequest {
    /// Run even while machines run on the node; they slow it, and it them.
    #[serde(default)]
    pub force: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct HardwareListQuery {
    /// Include each node's full report, not just its summary.
    #[serde(default)]
    pub details: bool,
}

/// A node's hardware in the cluster API.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct NodeHardware {
    pub node: String,
    #[serde(with = "time::serde::rfc3339")]
    pub reported_at: OffsetDateTime,
    pub summary: HardwareSummary,
    /// Everything collected; in lists only with `details`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub report: Option<HardwareReport>,
    /// A benchmark is asked for and not taken yet.
    #[serde(default, with = "time::serde::rfc3339::option")]
    pub benchmark_requested_at: Option<OffsetDateTime>,
}

/// The short form, for lists and agents choosing a host.
#[derive(Debug, Clone, Default, Serialize, Deserialize, ToSchema)]
pub struct HardwareSummary {
    /// `AMD Ryzen 9 7950X, 16 cores / 32 threads, 5.7 GHz`.
    pub cpu: String,
    /// `64 GiB DDR5-5600 ECC`.
    pub memory: String,
    /// One line per volume: `vm_disk: NVMe Samsung 990 PRO 2TB, 1.2 TiB free`.
    pub disks: Vec<String>,
    #[serde(default)]
    pub gpus: Vec<String>,
    pub health: HardwareStatus,
    #[serde(default)]
    pub health_reasons: Vec<String>,
    /// Each measure over the cluster's median for it, higher is better (a
    /// latency's inverse): `cpu_single`, `cpu_multi`, `memory_bandwidth`,
    /// `memory_latency`, and per volume role `<role>_seq_read`,
    /// `<role>_rand_read`, `<role>_fsync`. Only measures two or more nodes
    /// have.
    #[serde(default)]
    pub scores: BTreeMap<String, f64>,
    #[serde(default)]
    pub benchmark_stale: bool,
    /// The OS release the node runs, from its report.
    #[serde(default)]
    pub image_version: Option<String>,
    /// The Anastro commit the node runs, from its report.
    #[serde(default)]
    pub git_sha: Option<String>,
}
