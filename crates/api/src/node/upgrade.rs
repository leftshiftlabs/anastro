//! A/B upgrades (§9.3): systemd-sysupdate writes a release's store into the
//! inactive slot and its UKI onto the ESP with three boot tries, then the node
//! reboots into it. The new version is kept once it's healthy (the image's
//! `anastro-healthy` unit); otherwise systemd-boot falls back on its own.

use std::path::{Path, PathBuf};

use anastro_api_types::{Problem, UpgradeRequest, UpgradeResult};
use anyhow::Context as _;
use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use tokio::process::Command;
use utoipa_axum::{router::OpenApiRouter, routes};

use super::NodeState;
use super::config::{hand_off, reboot_soon};
use super::system::image_version;
use crate::ApiError;

pub fn router() -> OpenApiRouter<NodeState> {
    OpenApiRouter::new().routes(routes!(upgrade))
}

/// Move this node to another image version and reboot into it.
#[utoipa::path(
    post,
    path = "/v1/upgrade",
    tag = "system",
    operation_id = "upgrade",
    extensions(("x-roles" = json!(["cluster:admin"]))),
    request_body = UpgradeRequest,
    responses(
        (status = 200, body = UpgradeResult),
        (status = 409, description = "This node can't be upgraded", body = Problem),
        (status = 502, description = "Fetching or writing the release failed", body = Problem),
    )
)]
async fn upgrade(
    State(state): State<NodeState>,
    Json(req): Json<UpgradeRequest>,
) -> Result<Json<UpgradeResult>, ApiError> {
    let layout = state.layout.as_ref().ok_or_else(|| {
        ApiError::new(
            StatusCode::CONFLICT,
            "machined doesn't manage this node, so it can't upgrade it",
        )
    })?;
    if req.version.is_empty()
        || !req
            .version
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '.')
    {
        return Err(ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "version: letters, digits and dots",
        ));
    }
    let _applying = state.config.applying.lock().await;
    let from = image_version();
    if from.as_deref() == Some(req.version.as_str()) {
        return Ok(Json(UpgradeResult {
            node: state.node.clone(),
            from,
            to: req.version,
            actions: vec!["already runs this version".into()],
            rebooting: false,
        }));
    }

    let disk = store_disk().await.map_err(|e| {
        ApiError::new(
            StatusCode::CONFLICT,
            format!("finding the boot disk: {e:#}"),
        )
    })?;
    let dir = layout.run_dir.join("sysupdate.d");
    write_transfers(&dir, &req.url, &disk)
        .map_err(|e| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}")))?;
    tracing::info!(from = ?from, to = req.version, url = req.url, "upgrading");
    // Verified by SHA256SUMS only, for now: signed releases come later (§3.1).
    let out = Command::new(&layout.sysupdate)
        .arg(format!("--definitions={}", dir.display()))
        .args(["--verify=no", "update", &req.version])
        .output()
        .await
        .map_err(|e| {
            ApiError::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("systemd-sysupdate: {e}"),
            )
        })?;
    if !out.status.success() {
        return Err(ApiError::new(
            StatusCode::BAD_GATEWAY,
            format!(
                "systemd-sysupdate: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            ),
        ));
    }

    let mut actions = vec![format!(
        "wrote version {} to the inactive slot",
        req.version
    )];
    actions.extend(hand_off(&state).await?);
    actions.push(format!("rebooting into version {}", req.version));
    tracing::warn!(to = req.version, "rebooting into the new version");
    reboot_soon();
    Ok(Json(UpgradeResult {
        node: state.node.clone(),
        from,
        to: req.version,
        actions,
        rebooting: true,
    }))
}

/// The disk holding the store slots: the one under /nix/store (the root is a
/// tmpfs, so systemd-sysupdate can't find it on its own).
pub(super) async fn store_disk() -> anyhow::Result<PathBuf> {
    let source = Command::new("findmnt")
        .args(["-no", "SOURCE", "/nix/store"])
        .output()
        .await?;
    let source = String::from_utf8(source.stdout)?.trim().to_owned();
    anyhow::ensure!(!source.is_empty(), "/nix/store isn't a mount");
    // /sys/class/block/vda2 -> .../block/vda/vda2: the parent is the disk.
    let part = Path::new(&source)
        .file_name()
        .context("the store's source has no name")?;
    let parent = std::fs::canonicalize(Path::new("/sys/class/block").join(part))?
        .parent()
        .and_then(|p| p.file_name())
        .map(|n| n.to_string_lossy().into_owned())
        .with_context(|| format!("{source} has no parent disk"))?;
    Ok(Path::new("/dev").join(parent))
}

fn write_transfers(dir: &Path, url: &str, disk: &Path) -> anyhow::Result<()> {
    std::fs::create_dir_all(dir)?;
    let url = url.trim_end_matches('/');
    std::fs::write(
        dir.join("10-uki.transfer"),
        format!(
            "[Transfer]\nProtectVersion=%A\n\n\
             [Source]\nType=url-file\nPath={url}\nMatchPattern=anastro_@v.efi\n\n\
             [Target]\nType=regular-file\nPath=/EFI/Linux\nPathRelativeTo=esp\n\
             MatchPattern=anastro_@v+@l-@d.efi anastro_@v.efi\n\
             Mode=0444\nTriesLeft=3\nTriesDone=0\nInstancesMax=2\n"
        ),
    )?;
    std::fs::write(
        dir.join("20-store.transfer"),
        format!(
            "[Transfer]\nProtectVersion=%A\n\n\
             [Source]\nType=url-file\nPath={url}\nMatchPattern=anastro_@v.store.raw\n\n\
             [Target]\nType=partition\nPath={}\nMatchPattern=anastro_@v\n\
             MatchPartitionType=usr\nReadOnly=1\nInstancesMax=2\n",
            disk.display()
        ),
    )?;
    Ok(())
}
