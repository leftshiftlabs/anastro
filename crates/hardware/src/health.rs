//! How healthy the hardware is: SMART for disks, EDAC for memory, and the
//! CPU's thermal throttling.

use std::collections::BTreeMap;
use std::time::Duration;

use anastro_api_types::hardware::{
    DiskHealth, DiskKind, HardwareFacts, HardwareHealth, HardwareStatus,
};
use time::OffsetDateTime;

use crate::facts::Sys;

const SMARTCTL: Duration = Duration::from_secs(30);

pub async fn collect(sys: &Sys, facts: &HardwareFacts) -> HardwareHealth {
    let mut disks = Vec::new();
    let smartctl = which("smartctl");
    for d in &facts.disks {
        disks.push(if d.kind == DiskKind::Virtual {
            DiskHealth {
                disk: d.name.clone(),
                reasons: vec!["a virtual disk: the hypervisor's has no SMART here".into()],
                ..Default::default()
            }
        } else if !smartctl {
            DiskHealth {
                disk: d.name.clone(),
                reasons: vec!["smartctl isn't installed".into()],
                ..Default::default()
            }
        } else {
            match smart(&d.name).await {
                Ok(json) => disk_health(&d.name, &json),
                Err(e) => DiskHealth {
                    disk: d.name.clone(),
                    reasons: vec![e],
                    ..Default::default()
                },
            }
        });
    }
    let (ce, ue) = edac(sys);
    let throttle = throttle_events(sys);
    let mut h = HardwareHealth {
        status: HardwareStatus::Unknown,
        reasons: Vec::new(),
        checked_at: Some(OffsetDateTime::now_utc()),
        disks,
        memory_corrected_errors: ce,
        memory_uncorrected_errors: ue,
        cpu_throttle_events: throttle,
    };
    summarize(&mut h);
    h
}

/// The overall status and reasons from the parts'.
pub fn summarize(h: &mut HardwareHealth) {
    let mut status = HardwareStatus::Unknown;
    let mut reasons = Vec::new();
    for d in &h.disks {
        status = status.max(d.status);
        if d.status >= HardwareStatus::Warn {
            reasons.extend(d.reasons.iter().map(|r| format!("{}: {r}", d.disk)));
        }
    }
    match (h.memory_corrected_errors, h.memory_uncorrected_errors) {
        (_, Some(ue)) if ue > 0 => {
            status = status.max(HardwareStatus::Failing);
            reasons.push(format!("memory: {ue} uncorrected ECC errors"));
        }
        (Some(ce), _) if ce > 0 => {
            status = status.max(HardwareStatus::Warn);
            reasons.push(format!("memory: {ce} corrected ECC errors"));
        }
        (Some(_), Some(_)) => status = status.max(HardwareStatus::Ok),
        _ => {}
    }
    h.status = status;
    h.reasons = reasons;
}

fn which(cmd: &str) -> bool {
    std::env::var_os("PATH")
        .is_some_and(|p| std::env::split_paths(&p).any(|d| d.join(cmd).is_file()))
}

async fn smart(disk: &str) -> Result<serde_json::Value, String> {
    let dev = if cfg!(target_os = "macos") {
        disk.to_owned()
    } else {
        format!("/dev/{disk}")
    };
    let out = tokio::time::timeout(
        SMARTCTL,
        tokio::process::Command::new("smartctl")
            .args(["--json", "-a", &dev])
            .output(),
    )
    .await
    .map_err(|_| "smartctl timed out".to_owned())?
    .map_err(|e| format!("running smartctl: {e}"))?;
    // Its exit status is a bitmask that's nonzero for a disk with a logged
    // error: the JSON says what's wrong.
    serde_json::from_slice(&out.stdout).map_err(|e| format!("smartctl's output: {e}"))
}

/// One disk's health from `smartctl --json -a`.
pub fn disk_health(disk: &str, j: &serde_json::Value) -> DiskHealth {
    let u = |v: &serde_json::Value| v.as_u64();
    let nvme = &j["nvme_smart_health_information_log"];
    let ata = |id: u64| {
        j["ata_smart_attributes"]["table"]
            .as_array()?
            .iter()
            .find(|a| a["id"].as_u64() == Some(id))
            .and_then(|a| a["raw"]["value"].as_u64())
    };
    let mut d = DiskHealth {
        disk: disk.into(),
        smart_passed: j["smart_status"]["passed"].as_bool(),
        temperature_c: j["temperature"]["current"].as_i64(),
        power_on_hours: u(&j["power_on_time"]["hours"]),
        percentage_used: u(&nvme["percentage_used"]),
        available_spare_pct: u(&nvme["available_spare"]),
        media_errors: u(&nvme["media_errors"]),
        critical_warning: u(&nvme["critical_warning"]),
        reallocated_sectors: ata(5),
        pending_sectors: ata(197),
        // NVMe counts units of 1000 512-byte sectors.
        data_written_bytes: u(&nvme["data_units_written"]).map(|n| n * 512_000),
        ..Default::default()
    };
    let read_anything =
        d.smart_passed.is_some() || d.critical_warning.is_some() || d.reallocated_sectors.is_some();
    if !read_anything {
        let msg = j["smartctl"]["messages"]
            .as_array()
            .and_then(|m| m.first())
            .and_then(|m| m["string"].as_str())
            .unwrap_or("no SMART data");
        d.reasons.push(msg.to_owned());
        return d;
    }
    let mut status = HardwareStatus::Ok;
    let mut flag = |s: HardwareStatus, why: String| {
        status = status.max(s);
        d.reasons.push(why);
    };
    if d.smart_passed == Some(false) {
        flag(
            HardwareStatus::Failing,
            "SMART overall health check failed".into(),
        );
    }
    if let Some(w) = d.critical_warning.filter(|w| *w != 0) {
        flag(
            HardwareStatus::Failing,
            format!("NVMe critical warning {w:#x}"),
        );
    }
    if let (Some(spare), Some(threshold)) =
        (d.available_spare_pct, u(&nvme["available_spare_threshold"]))
        && spare < threshold
    {
        flag(
            HardwareStatus::Failing,
            format!("spare blocks {spare}%, below the {threshold}% threshold"),
        );
    }
    match d.percentage_used {
        Some(p) if p >= 100 => flag(
            HardwareStatus::Failing,
            format!("rated endurance used up ({p}%)"),
        ),
        Some(p) if p >= 90 => flag(
            HardwareStatus::Warn,
            format!("{p}% of rated endurance used"),
        ),
        _ => {}
    }
    if let Some(n) = d.media_errors.filter(|n| *n > 0) {
        flag(HardwareStatus::Warn, format!("{n} media errors"));
    }
    if let Some(n) = d.reallocated_sectors.filter(|n| *n > 0) {
        flag(HardwareStatus::Warn, format!("{n} reallocated sectors"));
    }
    if let Some(n) = d.pending_sectors.filter(|n| *n > 0) {
        flag(
            HardwareStatus::Warn,
            format!("{n} sectors pending reallocation"),
        );
    }
    if let Some(t) = d.temperature_c.filter(|t| *t >= 70) {
        flag(HardwareStatus::Warn, format!("running hot ({t} °C)"));
    }
    d.status = status;
    d
}

/// Corrected and uncorrected ECC errors, where an EDAC driver counts them.
fn edac(sys: &Sys) -> (Option<u64>, Option<u64>) {
    let mcs: Vec<_> = std::fs::read_dir(sys.root.join("sys/devices/system/edac/mc"))
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with("mc"))
        .collect();
    if mcs.is_empty() {
        return (None, None);
    }
    let sum = |f: &str| {
        mcs.iter()
            .filter_map(|m| std::fs::read_to_string(m.path().join(f)).ok())
            .filter_map(|v| v.trim().parse::<u64>().ok())
            .sum()
    };
    (Some(sum("ce_count")), Some(sum("ue_count")))
}

/// Package throttle events since boot, per package once.
fn throttle_events(sys: &Sys) -> Option<u64> {
    let mut per_package: BTreeMap<String, u64> = BTreeMap::new();
    for e in std::fs::read_dir(sys.root.join("sys/devices/system/cpu"))
        .into_iter()
        .flatten()
        .flatten()
    {
        let p = e.path();
        let Some(n) = std::fs::read_to_string(p.join("thermal_throttle/package_throttle_count"))
            .ok()
            .and_then(|v| v.trim().parse::<u64>().ok())
        else {
            continue;
        };
        let pkg = std::fs::read_to_string(p.join("topology/physical_package_id"))
            .unwrap_or_default()
            .trim()
            .to_owned();
        let e = per_package.entry(pkg).or_default();
        *e = (*e).max(n);
    }
    (!per_package.is_empty()).then(|| per_package.values().sum())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_healthy_nvme() {
        let d = disk_health(
            "nvme0n1",
            &json!({
                "smart_status": {"passed": true},
                "temperature": {"current": 41},
                "power_on_time": {"hours": 5321},
                "nvme_smart_health_information_log": {
                    "critical_warning": 0, "available_spare": 100,
                    "available_spare_threshold": 10, "percentage_used": 3,
                    "media_errors": 0, "data_units_written": 2000
                }
            }),
        );
        assert_eq!(d.status, HardwareStatus::Ok);
        assert!(d.reasons.is_empty());
        assert_eq!(d.data_written_bytes, Some(1_024_000_000));
        assert_eq!(d.power_on_hours, Some(5321));
    }

    #[test]
    fn a_worn_nvme_and_a_failing_hdd() {
        let worn = disk_health(
            "nvme1n1",
            &json!({
                "smart_status": {"passed": true},
                "nvme_smart_health_information_log": {
                    "critical_warning": 0, "available_spare": 100,
                    "available_spare_threshold": 10, "percentage_used": 93,
                    "media_errors": 2
                }
            }),
        );
        assert_eq!(worn.status, HardwareStatus::Warn);
        assert_eq!(
            worn.reasons,
            ["93% of rated endurance used", "2 media errors"]
        );
        let hdd = disk_health(
            "sda",
            &json!({
                "smart_status": {"passed": false},
                "ata_smart_attributes": {"table": [
                    {"id": 5, "raw": {"value": 48}},
                    {"id": 197, "raw": {"value": 0}}
                ]}
            }),
        );
        assert_eq!(hdd.status, HardwareStatus::Failing);
        assert_eq!(hdd.reallocated_sectors, Some(48));
        assert_eq!(hdd.pending_sectors, Some(0));
    }

    #[test]
    fn no_smart_is_unknown() {
        let d = disk_health(
            "sdb",
            &json!({"smartctl": {"messages": [{"string": "Unable to detect device type", "severity": "error"}]}}),
        );
        assert_eq!(d.status, HardwareStatus::Unknown);
        assert_eq!(d.reasons, ["Unable to detect device type"]);
    }

    #[test]
    fn the_worst_part_wins() {
        let mut h = HardwareHealth {
            disks: vec![
                DiskHealth {
                    disk: "a".into(),
                    status: HardwareStatus::Ok,
                    ..Default::default()
                },
                DiskHealth {
                    disk: "b".into(),
                    status: HardwareStatus::Warn,
                    reasons: vec!["2 media errors".into()],
                    ..Default::default()
                },
            ],
            memory_corrected_errors: Some(0),
            memory_uncorrected_errors: Some(1),
            ..Default::default()
        };
        summarize(&mut h);
        assert_eq!(h.status, HardwareStatus::Failing);
        assert_eq!(
            h.reasons,
            ["b: 2 media errors", "memory: 1 uncorrected ECC errors"]
        );
    }
}
