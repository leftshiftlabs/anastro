//! How fast the hardware is: a CPU and a memory benchmark in this process,
//! the same code on every node, and fio on each volume.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anastro_api_types::hardware::{
    BENCHMARK_VERSION, Benchmark, CpuBenchmark, MemoryBenchmark, VolumeBenchmark,
};
use time::OffsetDateTime;

use crate::facts::RoleDir;

const CPU_SECONDS: Duration = Duration::from_secs(2);
/// fio's whole run on one volume.
const FIO_TIMEOUT: Duration = Duration::from_secs(150);
const MIB: u64 = 1 << 20;

pub async fn run(fingerprint: &str, memory_bytes: u64, roles: &[RoleDir]) -> Benchmark {
    let started_at = OffsetDateTime::now_utc();
    let t = Instant::now();
    let (cpu, memory) = tokio::task::spawn_blocking(move || (cpu(), memory(memory_bytes)))
        .await
        .expect("the benchmark thread");
    let mut volumes = Vec::new();
    for (roles, path) in distinct(roles) {
        volumes.push(volume(roles, &path).await);
    }
    Benchmark {
        version: BENCHMARK_VERSION,
        fingerprint: fingerprint.into(),
        started_at,
        duration_ms: t.elapsed().as_millis() as u64,
        cpu,
        memory,
        volumes,
    }
}

/// One directory per filesystem, with every role on it.
fn distinct(roles: &[RoleDir]) -> Vec<(Vec<String>, PathBuf)> {
    use std::os::unix::fs::MetadataExt;
    let mut by_dev: BTreeMap<u64, (Vec<String>, PathBuf)> = BTreeMap::new();
    for r in roles {
        let Ok(meta) = std::fs::metadata(&r.path) else {
            continue;
        };
        by_dev
            .entry(meta.dev())
            .or_insert_with(|| (Vec::new(), r.path.clone()))
            .0
            .push(r.role.clone());
    }
    by_dev.into_values().collect()
}

/// One round: fill 1 MiB with a xorshift sequence, sort it, sum it.
fn round(buf: &mut [u32], seed: u32) -> u64 {
    let mut x = seed | 1;
    for v in buf.iter_mut() {
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        *v = x;
    }
    buf.sort_unstable();
    buf.iter()
        .step_by(97)
        .fold(0u64, |a, v| a.wrapping_add(u64::from(*v)))
}

fn rounds_for(d: Duration, seed: u32) -> (u64, Duration) {
    let mut buf = vec![0u32; 256 * 1024];
    let t = Instant::now();
    let mut n = 0;
    let mut sum = 0u64;
    while t.elapsed() < d {
        sum = sum.wrapping_add(round(&mut buf, seed.wrapping_add(n as u32)));
        n += 1;
    }
    std::hint::black_box(sum);
    (n, t.elapsed())
}

fn cpu() -> CpuBenchmark {
    let threads = std::thread::available_parallelism().map_or(1, |n| n.get()) as u32;
    let (n, d) = rounds_for(CPU_SECONDS, 1);
    let single_thread = n as f64 / d.as_secs_f64();
    let t = Instant::now();
    let total: u64 = std::thread::scope(|s| {
        let handles: Vec<_> = (0..threads)
            .map(|i| s.spawn(move || rounds_for(CPU_SECONDS, i + 1).0))
            .collect();
        handles.into_iter().map(|h| h.join().unwrap_or(0)).sum()
    });
    CpuBenchmark {
        single_thread: round2(single_thread),
        multi_thread: round2(total as f64 / t.elapsed().as_secs_f64()),
        threads,
    }
}

fn memory(total: u64) -> MemoryBenchmark {
    // Beyond any cache, within a small node's memory.
    let size = (total / 32).clamp(64 * MIB, 512 * MIB) as usize;
    let threads = std::thread::available_parallelism().map_or(1, |n| n.get());
    let src = vec![1u8; size];
    let mut dst = vec![0u8; size];
    let chunk = size.div_ceil(threads);
    let mut best = f64::MAX;
    for _ in 0..5 {
        let t = Instant::now();
        std::thread::scope(|s| {
            for (d, c) in dst.chunks_mut(chunk).zip(src.chunks(chunk)) {
                s.spawn(move || d.copy_from_slice(c));
            }
        });
        best = best.min(t.elapsed().as_secs_f64());
        std::hint::black_box(&dst);
    }
    drop((src, dst));
    MemoryBenchmark {
        copy_gbs: round2(2.0 * size as f64 / best / 1e9),
        latency_ns: round2(latency(size / 8)),
    }
}

/// A dependent load through one random cycle over `n` slots (Sattolo's
/// shuffle), so no prefetcher guesses the next.
fn latency(n: usize) -> f64 {
    let mut next: Vec<usize> = (0..n).collect();
    let mut x: u64 = 0x9e37_79b9_7f4a_7c15;
    for i in (1..n).rev() {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        let j = (x % i as u64) as usize;
        next.swap(i, j);
    }
    let steps = 5_000_000;
    let mut at = 0;
    let t = Instant::now();
    for _ in 0..steps {
        at = next[at];
    }
    std::hint::black_box(at);
    t.elapsed().as_nanos() as f64 / f64::from(steps)
}

fn round2(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}

async fn volume(roles: Vec<String>, dir: &Path) -> VolumeBenchmark {
    let mut out = VolumeBenchmark {
        roles,
        path: dir.to_string_lossy().into_owned(),
        ..Default::default()
    };
    let free = rustix::fs::statvfs(dir)
        .map(|s| s.f_bavail * s.f_frsize)
        .unwrap_or(0);
    let size = (free / 10).min(1024 * MIB);
    if size < 256 * MIB {
        out.error = Some(format!(
            "too little free space to test ({} MiB)",
            free / MIB
        ));
        return out;
    }
    let file = dir.join(".anastro-benchmark");
    let mut result = fio(&file, size, true).await;
    if result.is_err() {
        // tmpfs, overlayfs and some FUSE filesystems refuse O_DIRECT.
        result = fio(&file, size, false).await.map(|r| (r.0, false));
    }
    std::fs::remove_file(&file).ok();
    std::fs::remove_file(file.with_extension("fio")).ok();
    match result {
        Ok((json, direct)) => {
            out.direct = direct;
            apply_fio(&mut out, &json);
        }
        Err(e) => out.error = Some(e),
    }
    out
}

fn job(file: &Path, size: u64, direct: bool) -> String {
    let engine = if cfg!(target_os = "linux") {
        "libaio"
    } else {
        "posixaio"
    };
    format!(
        "[global]\nfilename={}\nsize={size}\nioengine={engine}\ndirect={}\ntime_based=1\nruntime=4\n\
         [seq-write]\nrw=write\nbs=1M\niodepth=16\nstonewall\n\
         [seq-read]\nrw=read\nbs=1M\niodepth=16\nstonewall\n\
         [rand-read]\nrw=randread\nbs=4k\niodepth=32\nstonewall\n\
         [rand-write]\nrw=randwrite\nbs=4k\niodepth=32\nstonewall\n\
         [fsync]\nrw=write\nbs=4k\niodepth=1\nfsync=1\nstonewall\n",
        file.display(),
        u8::from(direct),
    )
}

async fn fio(file: &Path, size: u64, direct: bool) -> Result<(serde_json::Value, bool), String> {
    let jobfile = file.with_extension("fio");
    std::fs::write(&jobfile, job(file, size, direct)).map_err(|e| format!("{e}"))?;
    let out = tokio::time::timeout(
        FIO_TIMEOUT,
        tokio::process::Command::new("fio")
            .arg("--output-format=json")
            .arg(&jobfile)
            .kill_on_drop(true)
            .output(),
    )
    .await
    .map_err(|_| "fio timed out".to_owned())?
    .map_err(|e| format!("running fio: {e}"))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        return Err(format!(
            "fio: {}",
            err.lines().last().unwrap_or("failed").trim()
        ));
    }
    let json: serde_json::Value =
        serde_json::from_slice(&out.stdout).map_err(|e| format!("fio's output: {e}"))?;
    Ok((json, direct))
}

pub fn apply_fio(out: &mut VolumeBenchmark, json: &serde_json::Value) {
    let Some(jobs) = json["jobs"].as_array() else {
        out.error = Some("fio reported no jobs".into());
        return;
    };
    let mut errors = Vec::new();
    for j in jobs {
        let name = j["jobname"].as_str().unwrap_or_default();
        if j["error"].as_u64().is_some_and(|e| e != 0) {
            errors.push(format!("{name}: error {}", j["error"]));
            continue;
        }
        let mbs = |side: &str| j[side]["bw"].as_f64().map(|kib| round2(kib * 1024.0 / 1e6));
        let iops = |side: &str| j[side]["iops"].as_f64().map(|v| v.round());
        let pct = |p: &str| {
            j["sync"]["lat_ns"]["percentile"][p]
                .as_f64()
                .or_else(|| j["write"]["clat_ns"]["percentile"][p].as_f64())
                .map(|ns| round2(ns / 1000.0))
        };
        match name {
            "seq-write" => out.seq_write_mbs = mbs("write"),
            "seq-read" => out.seq_read_mbs = mbs("read"),
            "rand-read" => out.rand_read_iops = iops("read"),
            "rand-write" => out.rand_write_iops = iops("write"),
            "fsync" => {
                out.fsync_p50_us = pct("50.000000");
                out.fsync_p99_us = pct("99.000000");
            }
            _ => {}
        }
    }
    if !errors.is_empty() {
        out.error = Some(errors.join("; "));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn reads_fio() {
        let mut v = VolumeBenchmark::default();
        apply_fio(
            &mut v,
            &json!({"jobs": [
                {"jobname": "seq-write", "error": 0, "write": {"bw": 2_000_000, "iops": 1953.1}},
                {"jobname": "seq-read", "error": 0, "read": {"bw": 3_000_000, "iops": 2929.6}},
                {"jobname": "rand-read", "error": 0, "read": {"bw": 1, "iops": 401_234.6}},
                {"jobname": "rand-write", "error": 0, "write": {"bw": 1, "iops": 301_000.2}},
                {"jobname": "fsync", "error": 0, "write": {"bw": 1, "iops": 1},
                 "sync": {"total_ios": 10, "lat_ns": {"percentile": {"50.000000": 32128, "99.000000": 77312}}}}
            ]}),
        );
        assert_eq!(v.seq_write_mbs, Some(2048.0));
        assert_eq!(v.seq_read_mbs, Some(3072.0));
        assert_eq!(v.rand_read_iops, Some(401_235.0));
        assert_eq!(v.rand_write_iops, Some(301_000.0));
        assert_eq!((v.fsync_p50_us, v.fsync_p99_us), (Some(32.13), Some(77.31)));
        assert_eq!(v.error, None);
    }

    #[test]
    fn rounds_are_the_same_everywhere() {
        let mut a = vec![0u32; 1024];
        let mut b = vec![0u32; 1024];
        assert_eq!(round(&mut a, 7), round(&mut b, 7));
        assert!(a.windows(2).all(|w| w[0] <= w[1]));
    }

    #[test]
    fn latency_walks_one_cycle() {
        assert!(latency(1 << 12) > 0.0);
    }
}
