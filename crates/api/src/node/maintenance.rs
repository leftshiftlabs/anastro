//! Maintenance mode (§3.4): what `machined` serves while the node has no config.
//! Anyone who can reach the node may look at it and hand it a first config; the
//! config has to vouch for itself (§4.4), and the node takes only one. Booted
//! from the installer, it then installs itself to the config's disk (§3.4).

use std::path::{Path, PathBuf};
use std::sync::Arc;

use anastro_api_types::{
    DiskInfo, InterfaceInfo, MaintenanceApplied, MaintenanceInfo, Problem, SignedConfig,
};
use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use tokio::process::Command;
use tokio::sync::Notify;
use utoipa::OpenApi;
use utoipa_axum::{router::OpenApiRouter, routes};

use super::ConfigStore;
use super::config::reboot_soon;
use super::install::install;
use crate::ApiError;

#[derive(Clone)]
pub struct Maintenance {
    pub endpoint_id: String,
    pub store: Arc<ConfigStore>,
    /// Woken once the node has adopted a config.
    pub adopted: Arc<Notify>,
    /// Booted from the installer: what it installs (the image's payload).
    pub install: Option<PathBuf>,
}

#[derive(OpenApi)]
#[openapi(
    info(title = "Anastro maintenance API", description = "Served by machined over iroh (anastro/node/1) while a node has no config (§3.4)."),
    tags((name = "maintenance", description = "A node waiting for its first config")),
    components(schemas(anastro_api_types::Problem))
)]
struct MaintenanceDoc;

pub fn router() -> OpenApiRouter<Maintenance> {
    OpenApiRouter::with_openapi(MaintenanceDoc::openapi())
        .routes(routes!(info))
        .routes(routes!(adopt))
}

/// The node's version, disks and network interfaces.
#[utoipa::path(
    get,
    path = "/v1/maintenance",
    tag = "maintenance",
    operation_id = "maintenance_info",
    extensions(("x-roles" = json!(["public"]))),
    responses((status = 200, body = MaintenanceInfo))
)]
async fn info(State(m): State<Maintenance>) -> Json<MaintenanceInfo> {
    Json(MaintenanceInfo {
        endpoint_id: m.endpoint_id,
        version: env!("CARGO_PKG_VERSION").into(),
        git_sha: option_env!("ANASTRO_GIT_SHA").map(Into::into),
        hostname: read("/proc/sys/kernel/hostname").unwrap_or_default(),
        disks: disks(),
        interfaces: interfaces().await,
        installer: m.install.is_some(),
        kvm: kvm(),
        memory_bytes: super::services::memory_total(Path::new(MEMINFO)).unwrap_or_default(),
    })
}

const MEMINFO: &str = "/proc/meminfo";

/// `/dev/kvm` opens, so machines can run here.
pub fn kvm() -> bool {
    std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open("/dev/kvm")
        .is_ok()
}

/// What a first config needs of the hardware (§2.3, validation): the worker
/// role needs `/dev/kvm`, and enough memory for `max_memory` beside
/// Postgres's reservation and the OS.
pub fn preflight(cfg: &anastro_config::Config) -> Result<(), String> {
    let Some(node) = &cfg.node else {
        return Ok(());
    };
    if !node.roles.contains(&anastro_config::Role::Worker) {
        return Ok(());
    }
    if !kvm() {
        return Err(format!(
            "{} has the worker role, but /dev/kvm doesn't open here: turn on hardware virtualization (or nested virtualization in a VM)",
            node.name
        ));
    }
    let total = super::services::memory_total(Path::new(MEMINFO)).map_err(|e| format!("{e:#}"))?;
    let converged = node.roles.contains(&anastro_config::Role::Controlplane);
    super::services::workload_memory(cfg, converged, total)
        .map(drop)
        .map_err(|e| format!("{e:#}"))
}

/// Give the node its first config. It must be signed by one of the operator
/// keys it lists; the node then leaves maintenance mode and starts its services.
/// Booted from the installer, it first installs itself to the config's
/// `node.install_disk` and reboots into it.
#[utoipa::path(
    post,
    path = "/v1/maintenance/config",
    tag = "maintenance",
    operation_id = "maintenance_apply",
    extensions(("x-roles" = json!(["public"]))),
    request_body = SignedConfig,
    responses(
        (status = 200, description = "Adopted; the node is starting, or installed and rebooting", body = MaintenanceApplied),
        (status = 403, description = "Not signed by an operator key it lists", body = Problem),
        (status = 409, description = "The node already has a config", body = Problem),
        (status = 422, description = "Not a valid config, or not for this hardware: the worker role without /dev/kvm or enough memory", body = Problem),
        (status = 500, description = "Installing failed; the node keeps no config", body = Problem),
    )
)]
async fn adopt(
    State(m): State<Maintenance>,
    Json(signed): Json<SignedConfig>,
) -> Result<Json<MaintenanceApplied>, ApiError> {
    let cfg = m.store.adopt(signed)?;
    if let Err(why) = preflight(&cfg) {
        m.store.forget().ok();
        return Err(ApiError::new(StatusCode::UNPROCESSABLE_ENTITY, why));
    }
    let node = cfg
        .node
        .as_ref()
        .map(|n| n.name.clone())
        .unwrap_or_default();
    tracing::info!(node, "adopted a first config over the maintenance API");
    let installed_to = match &m.install {
        Some(payload) => match install(&cfg, payload).await {
            Ok(disk) => Some(disk.display().to_string()),
            Err(e) => {
                tracing::error!(error = format!("{e:#}"), "installing");
                m.store.forget().ok();
                return Err(ApiError::new(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    format!("installing: {e:#}"),
                ));
            }
        },
        None => None,
    };
    let rebooting = installed_to.is_some();
    if rebooting {
        reboot_soon();
    }
    m.adopted.notify_one();
    Ok(Json(MaintenanceApplied {
        node,
        installed_to,
        rebooting,
    }))
}

fn read(path: impl AsRef<Path>) -> Option<String> {
    let s = std::fs::read_to_string(path).ok()?;
    let s = s.trim();
    (!s.is_empty()).then(|| s.to_owned())
}

fn disks() -> Vec<DiskInfo> {
    let Ok(entries) = std::fs::read_dir("/sys/block") else {
        return Vec::new();
    };
    let by_id: Vec<(String, std::path::PathBuf)> = std::fs::read_dir("/dev/disk/by-id")
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            Some((
                e.path().display().to_string(),
                e.path().canonicalize().ok()?,
            ))
        })
        .collect();
    let mut disks: Vec<DiskInfo> = entries
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            if ["loop", "ram", "zram", "dm-", "sr", "fd", "mtdblock"]
                .iter()
                .any(|p| name.starts_with(p))
            {
                return None;
            }
            let sys = e.path();
            let dev = Path::new("/dev").join(&name);
            let mut ids: Vec<String> = by_id
                .iter()
                .filter(|(_, target)| *target == dev)
                .map(|(link, _)| link.clone())
                .collect();
            ids.sort();
            Some(DiskInfo {
                size: read(sys.join("size"))
                    .and_then(|s| s.parse::<u64>().ok())
                    .map_or(0, |sectors| sectors * 512),
                model: read(sys.join("device/model")),
                serial: read(sys.join("serial")).or_else(|| read(sys.join("device/serial"))),
                by_id: ids,
                name,
            })
        })
        .collect();
    disks.sort_by(|a, b| a.name.cmp(&b.name));
    disks
}

async fn interfaces() -> Vec<InterfaceInfo> {
    let Ok(out) = Command::new("ip")
        .args(["-j", "addr", "show"])
        .output()
        .await
    else {
        return Vec::new();
    };
    let Ok(links) = serde_json::from_slice::<Vec<serde_json::Value>>(&out.stdout) else {
        return Vec::new();
    };
    links
        .iter()
        .filter(|l| l["link_type"] != "loopback")
        .map(|l| InterfaceInfo {
            name: l["ifname"].as_str().unwrap_or_default().into(),
            mac: l["address"].as_str().map(Into::into),
            addresses: l["addr_info"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|a| Some(format!("{}/{}", a["local"].as_str()?, a["prefixlen"])))
                .collect(),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn worker_role_needs_kvm() {
        let cfg = |roles: &str| -> anastro_config::Config {
            toml::from_str(&format!(
                "[cluster]\nname = \"t\"\nid = \"c_1\"\ncontrol_plane = [\"n1\"]\n[node]\nname = \"n1\"\nroles = [{roles}]\ninstall_disk = \"/dev/vda\"\n"
            ))
            .unwrap()
        };
        assert_eq!(preflight(&cfg("\"controlplane\"")), Ok(()));
        let worker = preflight(&cfg("\"controlplane\", \"worker\""));
        if !kvm() {
            assert!(worker.unwrap_err().contains("/dev/kvm"));
        }
    }
}
