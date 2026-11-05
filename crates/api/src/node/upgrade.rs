//! A/B upgrades (§9.3): machined downloads a release that one of the
//! cluster's operator keys signed (`SHA256SUMS.sig` over `SHA256SUMS`) and
//! checks every file against the sums; systemd-sysupdate then writes the
//! checked copy's store into the inactive slot and its UKI onto the ESP with
//! three boot tries, and the node reboots into it. The new version is kept once
//! it's healthy (the image's `anastro-healthy` unit); otherwise systemd-boot
//! falls back on its own.

use std::path::{Path, PathBuf};

use anastro_api_types::{Problem, ReleaseSignature, UpgradeRequest, UpgradeResult};
use anastro_config::apply::release_message;
use anyhow::Context as _;
use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use sha2::{Digest, Sha256};
use tokio::io::AsyncWriteExt;
use tokio::process::Command;
use utoipa_axum::{router::OpenApiRouter, routes};

use super::NodeState;
use super::config::{hand_off, reboot_soon, verify_signature};
use super::services::Layout;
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
        (status = 403, description = "The release isn't signed by one of the node's operator keys", body = Problem),
        (status = 409, description = "This node can't be upgraded", body = Problem),
        (status = 502, description = "Fetching, checking or writing the release failed", body = Problem),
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
    let trusted = state
        .config
        .config()
        .map(|c| c.cluster.operator_keys)
        .unwrap_or_default();
    let release = layout.downloads.join(&req.version);
    tracing::info!(from = ?from, to = req.version, url = req.url, "upgrading");
    let written = async {
        fetch(&req.url, &req.version, &release, &trusted).await?;
        write(layout, &release, &disk, &req.version).await
    }
    .await;
    std::fs::remove_dir_all(&release).ok();
    written?;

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

/// Download the release into `dir` and check it: `SHA256SUMS` signed by one
/// of `trusted`, and the UKI and store image it lists, by their sums.
async fn fetch(url: &str, version: &str, dir: &Path, trusted: &[String]) -> Result<(), ApiError> {
    let url = url.trim_end_matches('/');
    let http = reqwest::Client::new();
    let get = |name: &str| {
        let req = http.get(format!("{url}/{name}"));
        let name = name.to_owned();
        async move {
            req.send()
                .await
                .and_then(reqwest::Response::error_for_status)
                .map_err(|e| {
                    ApiError::new(StatusCode::BAD_GATEWAY, format!("fetching {name}: {e}"))
                })
        }
    };
    let sums = get("SHA256SUMS")
        .await?
        .bytes()
        .await
        .map_err(bad_gateway)?;
    let sig = get("SHA256SUMS.sig").await.map_err(|e| {
        ApiError::new(
            StatusCode::FORBIDDEN,
            format!("the release isn't signed ({e}); sign it with `anastroctl release sign`"),
        )
    })?;
    let sig: ReleaseSignature = sig
        .json()
        .await
        .map_err(|e| ApiError::new(StatusCode::FORBIDDEN, format!("SHA256SUMS.sig: {e}")))?;
    verify_signature(
        trusted,
        &sig.signer,
        &sig.signature,
        &release_message(&sums),
        "release's SHA256SUMS",
    )?;
    let sums = String::from_utf8_lossy(&sums);

    std::fs::create_dir_all(dir).map_err(internal)?;
    for name in [
        format!("anastro_{version}.efi"),
        format!("anastro_{version}.store.raw"),
    ] {
        let want = sums
            .lines()
            .find_map(|l| {
                let (hash, file) = l.split_once(char::is_whitespace)?;
                (file.trim_start().trim_start_matches('*') == name)
                    .then(|| hash.to_ascii_lowercase())
            })
            .ok_or_else(|| {
                ApiError::new(
                    StatusCode::BAD_GATEWAY,
                    format!("{name} isn't in the release's SHA256SUMS"),
                )
            })?;
        let mut resp = get(&name).await?;
        let mut file = tokio::fs::File::create(dir.join(&name))
            .await
            .map_err(internal)?;
        let mut hash = Sha256::new();
        while let Some(chunk) = resp.chunk().await.map_err(bad_gateway)? {
            hash.update(&chunk);
            file.write_all(&chunk).await.map_err(internal)?;
        }
        file.flush().await.map_err(internal)?;
        let got = data_encoding::HEXLOWER.encode(&hash.finalize());
        if got != want {
            return Err(ApiError::new(
                StatusCode::BAD_GATEWAY,
                format!("{name} doesn't match the release's SHA256SUMS"),
            ));
        }
    }
    Ok(())
}

/// Write the checked release with systemd-sysupdate.
async fn write(
    layout: &Layout,
    release: &Path,
    disk: &Path,
    version: &str,
) -> Result<(), ApiError> {
    let dir = layout.run_dir.join("sysupdate.d");
    write_transfers(&dir, release, disk).map_err(internal)?;
    let out = Command::new(&layout.sysupdate)
        .arg(format!("--definitions={}", dir.display()))
        .args(["update", version])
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
    Ok(())
}

fn internal(e: impl std::fmt::Display) -> ApiError {
    ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, e.to_string())
}

fn bad_gateway(e: impl std::fmt::Display) -> ApiError {
    ApiError::new(StatusCode::BAD_GATEWAY, e.to_string())
}

fn write_transfers(dir: &Path, release: &Path, disk: &Path) -> anyhow::Result<()> {
    std::fs::create_dir_all(dir)?;
    let release = release.display();
    std::fs::write(
        dir.join("10-uki.transfer"),
        format!(
            "[Transfer]\nProtectVersion=%A\n\n\
             [Source]\nType=regular-file\nPath={release}\nMatchPattern=anastro_@v.efi\n\n\
             [Target]\nType=regular-file\nPath=/EFI/Linux\nPathRelativeTo=esp\n\
             MatchPattern=anastro_@v+@l-@d.efi anastro_@v.efi\n\
             Mode=0444\nTriesLeft=3\nTriesDone=0\nInstancesMax=2\n"
        ),
    )?;
    std::fs::write(
        dir.join("20-store.transfer"),
        format!(
            "[Transfer]\nProtectVersion=%A\n\n\
             [Source]\nType=regular-file\nPath={release}\nMatchPattern=anastro_@v.store.raw\n\n\
             [Target]\nType=partition\nPath={}\nMatchPattern=anastro_@v\n\
             MatchPartitionType=usr\nReadOnly=1\nInstancesMax=2\n",
            disk.display()
        ),
    )?;
    Ok(())
}
