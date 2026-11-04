//! Maintenance mode (§3.4): what `machined` serves while the node has no config.
//! Anyone who can reach the node may look at it and hand it a first config; the
//! config has to vouch for itself (§4.4), and the node takes only one.

use std::path::Path;
use std::sync::Arc;

use anastro_api_types::{DiskInfo, InterfaceInfo, MaintenanceInfo, Problem, SignedConfig};
use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use tokio::process::Command;
use tokio::sync::Notify;
use utoipa::OpenApi;
use utoipa_axum::{router::OpenApiRouter, routes};

use super::ConfigStore;
use crate::ApiError;

#[derive(Clone)]
pub struct Maintenance {
    pub endpoint_id: String,
    pub store: Arc<ConfigStore>,
    /// Woken once the node has adopted a config.
    pub adopted: Arc<Notify>,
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
    })
}

/// Give the node its first config. It must be signed by one of the operator
/// keys it lists; the node then leaves maintenance mode and starts its services.
#[utoipa::path(
    post,
    path = "/v1/maintenance/config",
    tag = "maintenance",
    operation_id = "maintenance_apply",
    extensions(("x-roles" = json!(["public"]))),
    request_body = SignedConfig,
    responses(
        (status = 204, description = "Adopted; the node is starting"),
        (status = 403, description = "Not signed by an operator key it lists", body = Problem),
        (status = 409, description = "The node already has a config", body = Problem),
        (status = 422, description = "Not a valid config", body = Problem),
    )
)]
async fn adopt(
    State(m): State<Maintenance>,
    Json(signed): Json<SignedConfig>,
) -> Result<StatusCode, ApiError> {
    let cfg = m.store.adopt(signed)?;
    tracing::info!(
        node = cfg.node.as_ref().map(|n| n.name.as_str()),
        "adopted a first config over the maintenance API"
    );
    m.adopted.notify_one();
    Ok(StatusCode::NO_CONTENT)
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
