//! A/B upgrades (§9.3): machined downloads a release that one of the
//! cluster's operator keys signed (`SHA256SUMS.sig` over `SHA256SUMS`, or the
//! same signature sent with the request; for a project release, a signature
//! over its manifest, which says where each file is and what it hashes to) and
//! checks every file against the sums; systemd-sysupdate then writes the
//! checked copy's store and hash partitions into the inactive slot and its
//! UKI onto the ESP with three boot tries, and the node reboots into it. The new version is kept once
//! it's healthy (the image's `anastro-healthy` unit); otherwise systemd-boot
//! falls back on its own.

use std::collections::VecDeque;
use std::io::{self, Read as _};
use std::os::fd::{AsFd as _, OwnedFd};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anastro_api_types::{Problem, ReleaseSignature, UpgradeRequest, UpgradeResult};
use anastro_config::ReleaseDownload;
use anastro_config::apply::{
    RELEASE_SECURITY_FILE, ReleaseSecurity, release_message, validate_release_security,
};
use anastro_config::published::{
    MAX_MANIFEST_BYTES, PublishedFile, PublishedRelease, manifest_message, parse_published_release,
};
use anastro_config::release::{
    MAX_RELEASE_GENERATION, MAX_UKI_BYTES, expected_architecture, parse_release_manifest,
};
use anyhow::Context as _;
use axum::Json;
use axum::extract::State;
use axum::http::{StatusCode, Version, header};
use futures::{StreamExt as _, stream};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncRead, AsyncReadExt as _, AsyncWriteExt};
use tokio::process::Command;
use utoipa_axum::{router::OpenApiRouter, routes};

use super::NodeState;
use super::config::{hand_off, reboot_soon, verify_signature};
use super::services::Layout;
use super::system::image_version;
use crate::ApiError;

const CURRENT_RELEASE_SECURITY: &str = "/etc/anastro/production-image";
const RELEASE_FLOOR_FILE: &str = "release-floor.json";
const MAX_RELEASE_STATE_BYTES: usize = 4096;
const SYSUPDATE_OUTPUT_TAIL_BYTES: usize = 64 * 1024;

#[derive(Clone, Copy)]
struct UpgradeDeadline(tokio::time::Instant);

impl UpgradeDeadline {
    fn after(duration: Duration) -> Self {
        Self(tokio::time::Instant::now() + duration)
    }

    fn expired(self) -> bool {
        tokio::time::Instant::now() >= self.0
    }
}

struct CancelUpgradeOnDrop(Arc<AtomicBool>);

impl Drop for CancelUpgradeOnDrop {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Release);
    }
}

#[derive(Clone, Copy)]
enum StagingPhase {
    Copy,
    Hash,
    Other,
}

struct StagingControl {
    deadline: UpgradeDeadline,
    cancelled: Arc<AtomicBool>,
    #[cfg(test)]
    hook: Option<Arc<StagingTestHook>>,
}

impl StagingControl {
    fn checkpoint(&self, _phase: StagingPhase) -> anyhow::Result<()> {
        self.check()?;
        #[cfg(test)]
        if let Some(hook) = &self.hook {
            hook.checkpoint(_phase);
        }
        self.check()
    }

    fn check(&self) -> anyhow::Result<()> {
        anyhow::ensure!(
            !self.cancelled.load(Ordering::Acquire),
            "upgrade was cancelled while staging"
        );
        anyhow::ensure!(
            !self.deadline.expired(),
            "upgrade exceeded its total time limit while staging"
        );
        Ok(())
    }

    fn force_copy(&self) -> bool {
        #[cfg(test)]
        {
            self.hook.as_ref().is_some_and(|hook| hook.force_copy)
        }
        #[cfg(not(test))]
        {
            false
        }
    }
}

#[cfg(test)]
struct StagingTestHook {
    force_copy: bool,
    copy_delay: Duration,
    hash_delay: Duration,
    copy_started: AtomicBool,
    hash_started: AtomicBool,
}

#[cfg(test)]
impl StagingTestHook {
    fn checkpoint(&self, phase: StagingPhase) {
        let delay = match phase {
            StagingPhase::Copy => {
                self.copy_started.store(true, Ordering::Release);
                self.copy_delay
            }
            StagingPhase::Hash => {
                self.hash_started.store(true, Ordering::Release);
                self.hash_delay
            }
            StagingPhase::Other => return,
        };
        if !delay.is_zero() {
            std::thread::sleep(delay);
        }
    }
}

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
        (status = 409, description = "This node can't be upgraded, or etcd would lose quorum while it reboots", body = Problem),
        (status = 502, description = "Fetching, checking or writing the release failed", body = Problem),
        (status = 507, description = "The staging filesystem lacks the configured free-space reserve", body = Problem),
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
    if !super::services::image_security_ok() {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "this production node has not passed Secure Boot and PCR policy verification",
        ));
    }
    let version = ReleaseVersion::parse(&req.version).map_err(|message| {
        ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            format!("version: {message}"),
        )
    })?;
    let _applying = state.config.applying.lock().await;
    let from = image_version();
    let running = from
        .as_deref()
        .map(parse_persisted_release_version)
        .transpose()
        .map_err(internal)?;
    if running.as_ref() == Some(&version) {
        return Ok(Json(UpgradeResult {
            node: state.node.clone(),
            from,
            to: req.version,
            actions: vec!["already runs this version".into()],
            rebooting: false,
        }));
    }

    let admission = AdmissionFloor::load(
        Path::new(CURRENT_RELEASE_SECURITY),
        &layout.release_floor,
        from.as_deref(),
    )
    .map_err(|error| {
        ApiError::new(
            StatusCode::CONFLICT,
            format!("release freshness floor is unavailable: {error:#}"),
        )
    })?;

    let disk = boot_disk().map_err(|e| {
        ApiError::new(
            StatusCode::CONFLICT,
            format!("finding the boot disk: {e:#}"),
        )
    })?;
    let config = state.config.config().unwrap_or_default();
    let trusted = &config.cluster.operator_keys;
    let secure_boot_certificate = read_image_trust("ANASTRO_SECURE_BOOT_CERTIFICATE")?;
    let pcr_public_key = read_image_trust("ANASTRO_PCR_PUBLIC_KEY")?;
    let architecture = expected_architecture().map_err(internal)?;
    let trust = ReleaseTrust {
        operator_keys: trusted,
        ml_dsa: config.cluster.ml_dsa(),
        secure_boot_certificate: &secure_boot_certificate,
        pcr_public_key: &pcr_public_key,
        architecture,
    };
    let source = match req.manifest.as_deref() {
        Some(manifest) => ReleaseSource::Manifest(admit_manifest(
            &trust,
            manifest,
            req.signature.as_ref(),
            &version,
        )?),
        None => ReleaseSource::Directory {
            base: release_url(&req.url)?,
            signature: req.signature.as_ref(),
        },
    };
    let limits = DownloadLimits::from(&config.upgrade.download);
    let deadline = UpgradeDeadline::after(limits.total_timeout);
    let release = ReleaseDirectory::create(&layout.downloads, &version).map_err(internal)?;
    tracing::info!(from = ?from, to = req.version, url = req.url, manifest = req.manifest.is_some(), "upgrading");
    let verified = match fetch(
        &source, &version, &release, &limits, &trust, &admission, deadline,
    )
    .await
    {
        Ok(verified) => verified,
        Err(error) => {
            if let Err(cleanup_error) = release.cleanup() {
                tracing::error!(error = %cleanup_error, version = req.version, "cleaning up a failed upgrade download");
            }
            return Err(error);
        }
    };
    let (written, cleaned) = write(
        layout,
        release,
        verified,
        &limits,
        &disk,
        version.as_str(),
        deadline,
    )
    .await;
    if let Err(error) = &cleaned {
        tracing::error!(error = %error, version = req.version, "cleaning up an upgrade release");
    }
    written?;
    cleaned.map_err(internal)?;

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

pub(super) fn read_image_trust(variable: &str) -> Result<Vec<u8>, ApiError> {
    let path = std::env::var_os(variable)
        .ok_or_else(|| internal(format!("{variable} is not configured for this image")))?;
    let metadata = std::fs::symlink_metadata(&path).map_err(internal)?;
    if !metadata.file_type().is_file() || metadata.len() > 1 << 20 {
        return Err(internal(format!(
            "{variable} must name a regular file no larger than 1 MiB"
        )));
    }
    let file = std::fs::File::open(path).map_err(internal)?;
    let mut bytes = Vec::with_capacity(metadata.len() as usize);
    file.take((1 << 20) + 1)
        .read_to_end(&mut bytes)
        .map_err(internal)?;
    if bytes.len() > 1 << 20 {
        return Err(internal(format!("{variable} exceeds its 1 MiB limit")));
    }
    Ok(bytes)
}

/// The partition systemd-boot booted from: its ESP.
pub(super) fn boot_partition() -> anyhow::Result<PathBuf> {
    let var = std::fs::read(
        "/sys/firmware/efi/efivars/LoaderDevicePartUUID-4a67b082-0a4c-41cf-b6c7-440b29bb8c4f",
    )
    .context("systemd-boot didn't say which partition it booted from")?;
    // Four bytes of attributes, then the UUID in UTF-16.
    let chars: Vec<u16> = var
        .get(4..)
        .unwrap_or_default()
        .as_chunks::<2>()
        .0
        .iter()
        .map(|c| u16::from_le_bytes([c[0], c[1]]))
        .take_while(|&c| c != 0)
        .collect();
    let uuid = String::from_utf16(&chars)?.to_ascii_lowercase();
    let link = Path::new("/dev/disk/by-partuuid").join(&uuid);
    std::fs::canonicalize(&link).with_context(|| format!("no partition {uuid}"))
}

/// The disk the node booted from, which holds its store slots (the root is a
/// tmpfs, so systemd-sysupdate can't find it on its own; and an installer's
/// copy of the store may be on another).
pub(super) fn boot_disk() -> anyhow::Result<PathBuf> {
    let part = boot_partition()?;
    // /sys/class/block/vda1 -> .../block/vda/vda1: the parent is the disk.
    let name = part.file_name().context("the boot partition has no name")?;
    let parent = std::fs::canonicalize(Path::new("/sys/class/block").join(name))?
        .parent()
        .and_then(|p| p.file_name())
        .map(|n| n.to_string_lossy().into_owned())
        .with_context(|| format!("{} has no parent disk", part.display()))?;
    Ok(Path::new("/dev").join(parent))
}

/// A release version is also a directory entry and part of several artifact
/// names. Keep it ASCII and path-free so every consumer sees the same name.
#[derive(Clone, Debug, Eq, PartialEq)]
struct ReleaseVersion(String);

impl ReleaseVersion {
    fn parse(raw: &str) -> Result<Self, &'static str> {
        let bytes = raw.as_bytes();
        if bytes.is_empty() {
            return Err("must not be empty");
        }
        if bytes.len() > 128 {
            return Err("must be at most 128 ASCII characters");
        }
        if !raw.is_ascii() {
            return Err("must contain only ASCII characters");
        }
        if !bytes[0].is_ascii_alphanumeric() || !bytes[bytes.len() - 1].is_ascii_alphanumeric() {
            return Err("must start and end with a letter or digit");
        }
        if !bytes
            .iter()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'+'))
        {
            return Err("may contain only letters, digits, dots, hyphens and plus signs");
        }
        if raw.split('.').any(str::is_empty) {
            return Err("must not contain empty or dot-only components");
        }
        if raw.bytes().filter(|byte| *byte == b'+').count() > 1 {
            return Err("must not contain more than one plus sign");
        }
        Ok(Self(raw.to_owned()))
    }

    fn as_str(&self) -> &str {
        &self.0
    }
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
struct ReleaseOrder {
    epoch: u64,
    generation: u64,
}

impl ReleaseOrder {
    fn checked(epoch: u64, generation: u64) -> anyhow::Result<Self> {
        anyhow::ensure!(
            (1..=256).contains(&epoch),
            "release epoch must be between 1 and 256"
        );
        anyhow::ensure!(
            (1..=MAX_RELEASE_GENERATION).contains(&generation),
            "release generation must be between 1 and {MAX_RELEASE_GENERATION}"
        );
        Ok(Self { epoch, generation })
    }
}

#[derive(Debug, serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
struct CurrentReleaseSecurity {
    format: u8,
    version: String,
    epoch: u64,
    generation: u64,
}

impl CurrentReleaseSecurity {
    fn parse(bytes: &[u8]) -> anyhow::Result<Self> {
        anyhow::ensure!(
            bytes.len() <= MAX_RELEASE_STATE_BYTES,
            "current-image release security metadata exceeds {MAX_RELEASE_STATE_BYTES} bytes"
        );
        let value: Self = serde_json::from_slice(bytes)
            .context("parsing current-image release security metadata")?;
        anyhow::ensure!(
            serde_json::to_vec(&value)? == bytes,
            "current-image release security metadata is not canonical compact JSON"
        );
        anyhow::ensure!(
            value.format == 1,
            "unsupported current-image release security format"
        );
        ReleaseVersion::parse(&value.version)
            .map_err(|error| anyhow::anyhow!("current-image release version: {error}"))?;
        ReleaseOrder::checked(value.epoch, value.generation)?;
        Ok(value)
    }

    fn order(&self) -> ReleaseOrder {
        ReleaseOrder {
            epoch: self.epoch,
            generation: self.generation,
        }
    }
}

#[derive(Clone, Debug, serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
struct BlessedReleaseFloor {
    format: u8,
    version: String,
    epoch: u64,
    generation: u64,
    uki_sha256: String,
}

impl BlessedReleaseFloor {
    fn parse(bytes: &[u8]) -> anyhow::Result<Self> {
        anyhow::ensure!(
            bytes.len() <= MAX_RELEASE_STATE_BYTES,
            "release floor exceeds {MAX_RELEASE_STATE_BYTES} bytes"
        );
        let value: Self = serde_json::from_slice(bytes).context("parsing release floor")?;
        anyhow::ensure!(
            serde_json::to_vec(&value)? == bytes,
            "release floor is not canonical compact JSON"
        );
        anyhow::ensure!(value.format == 1, "unsupported release floor format");
        ReleaseVersion::parse(&value.version)
            .map_err(|error| anyhow::anyhow!("release floor version: {error}"))?;
        ReleaseOrder::checked(value.epoch, value.generation)?;
        anyhow::ensure!(
            value.uki_sha256.len() == 64
                && value
                    .uki_sha256
                    .bytes()
                    .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase()),
            "release floor has an invalid UKI SHA-256 digest"
        );
        Ok(value)
    }

    fn order(&self) -> ReleaseOrder {
        ReleaseOrder {
            epoch: self.epoch,
            generation: self.generation,
        }
    }
}

#[derive(Debug)]
struct AdmissionFloor {
    current: CurrentReleaseSecurity,
    blessed: Option<BlessedReleaseFloor>,
}

impl AdmissionFloor {
    fn load(
        current_path: &Path,
        floor_path: &Path,
        running_version: Option<&str>,
    ) -> anyhow::Result<Self> {
        let current = read_current_release_security(current_path)?;
        anyhow::ensure!(
            running_version == Some(current.version.as_str()),
            "immutable release version {:?} does not match the running image version {:?}",
            current.version,
            running_version
        );
        let blessed = read_blessed_release_floor(floor_path)?;
        if let Some(blessed) = &blessed
            && blessed.order() == current.order()
        {
            anyhow::ensure!(
                blessed.version == current.version,
                "current image reuses blessed epoch {} generation {} for different artifacts",
                current.epoch,
                current.generation
            );
        }
        Ok(Self { current, blessed })
    }

    #[cfg(test)]
    fn for_test(current: ReleaseOrder, blessed: Option<ReleaseOrder>) -> Self {
        let image = |order: ReleaseOrder| CurrentReleaseSecurity {
            format: 1,
            version: format!("{}-{}", order.epoch, order.generation),
            epoch: order.epoch,
            generation: order.generation,
        };
        Self {
            current: image(current),
            blessed: blessed.map(|order| BlessedReleaseFloor {
                format: 1,
                version: format!("{}-{}", order.epoch, order.generation),
                epoch: order.epoch,
                generation: order.generation,
                uki_sha256: "0".repeat(64),
            }),
        }
    }

    /// The newest release this node runs or has blessed: it takes only
    /// newer ones.
    fn floor(&self) -> (ReleaseOrder, &str) {
        match &self.blessed {
            Some(blessed) if blessed.order() > self.current.order() => {
                (blessed.order(), &blessed.version)
            }
            _ => (self.current.order(), &self.current.version),
        }
    }

    fn check(&self, candidate: &ReleaseSecurity) -> Result<(), String> {
        let order = ReleaseOrder::checked(candidate.epoch, candidate.generation)
            .map_err(|error| error.to_string())?;
        let (floor, version) = self.floor();
        if order < floor {
            return Err(format!(
                "release {} (epoch {} generation {}) is older than {version} (epoch {} generation {}), \
                 which this node has already run: nodes never go back to an earlier release",
                candidate.version, order.epoch, order.generation, floor.epoch, floor.generation
            ));
        }
        if order == floor {
            return Err(format!(
                "release {} has the same epoch {} and generation {} as {version}, which this node \
                 has already run: it's refused as a replay",
                candidate.version, order.epoch, order.generation
            ));
        }
        Ok(())
    }
}

/// The newest release this node runs or has blessed, for `/v1/version`.
pub(super) fn release_floor(layout: &Layout) -> Option<anastro_api_types::ReleaseFloor> {
    let admission = AdmissionFloor::load(
        Path::new(CURRENT_RELEASE_SECURITY),
        &layout.release_floor,
        image_version().as_deref(),
    )
    .ok()?;
    let (order, version) = admission.floor();
    Some(anastro_api_types::ReleaseFloor {
        version: version.to_owned(),
        epoch: order.epoch,
        generation: order.generation,
    })
}

fn read_current_release_security(path: &Path) -> anyhow::Result<CurrentReleaseSecurity> {
    let resolved = std::fs::canonicalize(path)
        .with_context(|| format!("resolving immutable metadata {}", path.display()))?;
    if !cfg!(test) {
        anyhow::ensure!(
            resolved.starts_with("/nix/store/"),
            "current-image release security metadata is not in the immutable Nix store"
        );
    }
    let metadata = std::fs::metadata(&resolved)
        .with_context(|| format!("checking immutable metadata {}", resolved.display()))?;
    use std::os::unix::fs::MetadataExt as _;
    anyhow::ensure!(
        metadata.is_file(),
        "current-image release security metadata is not a file"
    );
    anyhow::ensure!(
        owner_is_trusted(metadata.uid()),
        "current-image release security metadata has an untrusted owner"
    );
    anyhow::ensure!(
        metadata.mode() & 0o022 == 0,
        "current-image release security metadata is writable by group or other users"
    );
    anyhow::ensure!(
        metadata.len() <= MAX_RELEASE_STATE_BYTES as u64,
        "current-image release security metadata is oversized"
    );
    let bytes = std::fs::read(&resolved)
        .with_context(|| format!("reading immutable metadata {}", resolved.display()))?;
    CurrentReleaseSecurity::parse(&bytes)
}

fn open_release_floor_parent(path: &Path) -> anyhow::Result<OwnedFd> {
    anyhow::ensure!(
        path.file_name()
            .is_some_and(|name| name == RELEASE_FLOOR_FILE),
        "release floor must be named {RELEASE_FLOOR_FILE}"
    );
    let parent = path
        .parent()
        .context("release floor has no parent directory")?;
    open_secure_directory(parent)
}

fn read_blessed_release_floor(path: &Path) -> anyhow::Result<Option<BlessedReleaseFloor>> {
    use rustix::fs::FlockOperation;

    let parent = open_release_floor_parent(path)?;
    rustix::fs::flock(&parent, FlockOperation::LockShared)
        .context("locking release floor directory")?;
    read_blessed_release_floor_at(&parent)
}

fn read_blessed_release_floor_at(parent: &OwnedFd) -> anyhow::Result<Option<BlessedReleaseFloor>> {
    use rustix::fs::{FileType, Mode, OFlags};

    let file = match rustix::fs::openat(
        parent,
        RELEASE_FLOOR_FILE,
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    ) {
        Ok(file) => file,
        Err(error) if error == rustix::io::Errno::NOENT => return Ok(None),
        Err(error) => return Err(error).context("opening release floor"),
    };
    let stat = rustix::fs::fstat(&file)?;
    anyhow::ensure!(
        FileType::from_raw_mode(stat.st_mode) == FileType::RegularFile,
        "release floor is not a regular file"
    );
    anyhow::ensure!(
        owner_is_trusted(stat.st_uid),
        "release floor has an untrusted owner"
    );
    anyhow::ensure!(
        stat.st_mode & 0o7777 == 0o600,
        "release floor mode is not 0600"
    );
    anyhow::ensure!(stat.st_nlink == 1, "release floor has hard links");
    anyhow::ensure!(
        u64::try_from(stat.st_size).is_ok_and(|size| size <= MAX_RELEASE_STATE_BYTES as u64),
        "release floor is oversized"
    );
    let mut bytes = Vec::with_capacity(usize::try_from(stat.st_size).unwrap_or(0));
    std::fs::File::from(file)
        .take(MAX_RELEASE_STATE_BYTES as u64 + 1)
        .read_to_end(&mut bytes)?;
    anyhow::ensure!(
        bytes.len() <= MAX_RELEASE_STATE_BYTES,
        "release floor is oversized"
    );
    Ok(Some(BlessedReleaseFloor::parse(&bytes)?))
}

/// Record the running release after `systemd-bless-boot` has made its boot
/// successful. The fixed image metadata supplies ordering; the booted UKI hash
/// binds that order to the artifact that actually reached the health gate.
pub fn bless_release(
    current_metadata: &Path,
    floor_path: &Path,
    booted_uki: &Path,
) -> anyhow::Result<()> {
    let mut sync_parent = sync_directory;
    bless_release_inner(
        current_metadata,
        floor_path,
        booted_uki,
        false,
        &mut sync_parent,
    )
}

fn bless_release_inner<F>(
    current_metadata: &Path,
    floor_path: &Path,
    booted_uki: &Path,
    simulate_storage_full: bool,
    sync_parent: &mut F,
) -> anyhow::Result<()>
where
    F: FnMut(&OwnedFd) -> io::Result<()>,
{
    use rustix::fs::{FileType, FlockOperation, Mode, OFlags};
    use std::io::Write as _;

    let current = read_current_release_security(current_metadata)?;
    let expected_uki = format!("anastro_{}.efi", current.version);
    anyhow::ensure!(
        booted_uki
            .file_name()
            .is_some_and(|name| name == expected_uki.as_str()),
        "booted UKI path does not match immutable release metadata"
    );
    let uki = rustix::fs::open(
        booted_uki,
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .context("opening booted UKI")?;
    let stat = rustix::fs::fstat(&uki)?;
    anyhow::ensure!(
        FileType::from_raw_mode(stat.st_mode) == FileType::RegularFile,
        "booted UKI is not a regular file"
    );
    anyhow::ensure!(
        u64::try_from(stat.st_size).is_ok_and(|size| size <= MAX_UKI_BYTES as u64),
        "booted UKI is oversized"
    );
    let mut hash = Sha256::new();
    let mut reader = std::fs::File::from(uki).take(MAX_UKI_BYTES as u64 + 1);
    let mut buffer = [0_u8; 64 << 10];
    loop {
        let read = reader.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        hash.update(&buffer[..read]);
    }
    let next = BlessedReleaseFloor {
        format: 1,
        version: current.version,
        epoch: current.epoch,
        generation: current.generation,
        uki_sha256: data_encoding::HEXLOWER.encode(&hash.finalize()),
    };

    let parent = open_release_floor_parent(floor_path)?;
    rustix::fs::flock(&parent, FlockOperation::LockExclusive)
        .context("locking release floor directory")?;
    if let Some(existing) = read_blessed_release_floor_at(&parent)? {
        if existing.order() > next.order() {
            anyhow::bail!(
                "stale boot at epoch {} generation {} cannot replace blessed floor epoch {} generation {}",
                next.epoch,
                next.generation,
                existing.epoch,
                existing.generation
            );
        }
        if existing.order() == next.order() {
            anyhow::ensure!(
                existing.version == next.version && existing.uki_sha256 == next.uki_sha256,
                "epoch {} generation {} is already bound to different boot artifacts",
                next.epoch,
                next.generation
            );
            sync_parent(&parent).context("syncing release floor directory")?;
            return Ok(());
        }
    }

    let bytes = serde_json::to_vec(&next)?;
    let temporary = format!(".release-floor-{}.partial", uuid::Uuid::new_v4());
    let result = (|| -> anyhow::Result<()> {
        let file = rustix::fs::openat(
            &parent,
            temporary.as_str(),
            OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::from(0o600),
        )
        .context("creating release floor temporary file")?;
        let mut file = std::fs::File::from(file);
        if simulate_storage_full {
            return Err(io::Error::from_raw_os_error(
                rustix::io::Errno::NOSPC.raw_os_error(),
            ))
            .context("writing release floor");
        }
        file.write_all(&bytes).context("writing release floor")?;
        file.sync_all().context("syncing release floor")?;
        let stat = rustix::fs::fstat(&file)?;
        anyhow::ensure!(
            owner_is_trusted(stat.st_uid),
            "new release floor has an untrusted owner"
        );
        anyhow::ensure!(
            stat.st_mode & 0o7777 == 0o600,
            "new release floor mode is not 0600"
        );
        anyhow::ensure!(stat.st_nlink == 1, "new release floor has hard links");
        rustix::fs::renameat(&parent, temporary.as_str(), &parent, RELEASE_FLOOR_FILE)
            .context("publishing release floor")?;
        sync_parent(&parent).context("syncing release floor directory")?;
        Ok(())
    })();
    if result.is_err() {
        let _ = rustix::fs::unlinkat(&parent, temporary.as_str(), rustix::fs::AtFlags::empty());
    }
    result
}

fn parse_persisted_release_version(raw: &str) -> anyhow::Result<ReleaseVersion> {
    ReleaseVersion::parse(raw)
        .map_err(|error| anyhow::anyhow!("persisted release version {raw:?}: {error}"))
}

const PARTIAL_PREFIX: &str = ".anastro-download-";
const PARTIAL_SUFFIX: &str = ".partial";
const SYSUPDATE_STAGING_ROOT: &str = ".anastro-sysupdate";
const SYSUPDATE_STAGING_PREFIX: &str = "release-";
const SYSUPDATE_STAGING_PARTIAL_SUFFIX: &str = ".partial";

#[derive(Clone, Debug)]
struct VerifiedArtifact {
    name: String,
    hash: String,
    max_bytes: u64,
}

#[derive(Clone, Debug)]
struct VerifiedRelease {
    artifacts: Vec<VerifiedArtifact>,
}

/// An opened release directory and its opened downloads parent. All mutation
/// stays relative to these descriptors, even if their pathnames are replaced.
struct ReleaseDirectory {
    downloads: OwnedFd,
    directory: OwnedFd,
    #[cfg(test)]
    downloads_path: PathBuf,
    version: ReleaseVersion,
}

impl ReleaseDirectory {
    fn create(downloads_path: &Path, version: &ReleaseVersion) -> anyhow::Result<Self> {
        use rustix::fs::{Mode, OFlags};

        let downloads = open_or_create_directory(downloads_path)
            .with_context(|| format!("opening downloads directory {}", downloads_path.display()))?;

        // A failed earlier attempt may have left a partial release. Its name
        // is persisted state, so parse it again at this trust boundary.
        cleanup_untrusted_release(&downloads, version.as_str())?;
        rustix::fs::mkdirat(&downloads, version.as_str(), Mode::from(0o700))
            .context("creating the release directory")?;
        let directory = rustix::fs::openat(
            &downloads,
            version.as_str(),
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .context("opening the release directory")?;
        refuse_mount(&downloads, version.as_str(), &directory)?;
        remove_stale_partials(&directory)?;

        Ok(Self {
            downloads,
            directory,
            #[cfg(test)]
            downloads_path: downloads_path.to_owned(),
            version: version.clone(),
        })
    }

    #[cfg(test)]
    fn path(&self) -> PathBuf {
        self.downloads_path.join(self.version.as_str())
    }

    #[cfg(test)]
    fn create_file(&self, name: &str) -> anyhow::Result<std::fs::File> {
        use rustix::fs::{Mode, OFlags};

        anyhow::ensure!(
            expected_release_file(&self.version, name).is_some(),
            "{name:?} isn't an expected release artifact"
        );
        let fd = rustix::fs::openat(
            &self.directory,
            name,
            OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::from(0o600),
        )
        .with_context(|| format!("creating release artifact {name}"))?;
        Ok(fd.into())
    }

    fn create_partial_file(&self) -> anyhow::Result<(PartialFile, std::fs::File)> {
        use rustix::fs::{Mode, OFlags};

        for _ in 0..16 {
            let name = format!("{PARTIAL_PREFIX}{}{PARTIAL_SUFFIX}", uuid::Uuid::new_v4());
            match rustix::fs::openat(
                &self.directory,
                name.as_str(),
                OFlags::RDWR | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                Mode::from(0o600),
            ) {
                Ok(file) => {
                    let partial = PartialFile {
                        directory: rustix::io::fcntl_dupfd_cloexec(&self.directory, 0)?,
                        name,
                        live: true,
                    };
                    return Ok((partial, file.into()));
                }
                Err(error) if error == rustix::io::Errno::EXIST => continue,
                Err(error) => return Err(error).context("creating a staged release artifact"),
            }
        }
        anyhow::bail!("could not allocate a unique staged release artifact name")
    }

    fn cleanup(self) -> anyhow::Result<()> {
        let version = parse_persisted_release_version(self.version.as_str())?;
        quarantine_and_remove(&self.downloads, &version, Some(&self.directory))
    }
}

/// A verified copy in a root-owned tree that is outside the attacker-writable
/// download directory. systemd 262 canonicalizes a source path and reopens it
/// later, including from systemd-import, so an fd or procfd pathname alone is
/// not a security boundary.
struct StagedRelease {
    root: OwnedFd,
    directory: OwnedFd,
    path: PathBuf,
    name: String,
    live: bool,
}

impl StagedRelease {
    fn create(
        downloads_path: &Path,
        release: &ReleaseDirectory,
        verified: &VerifiedRelease,
        limits: &DownloadLimits,
        control: &StagingControl,
    ) -> anyhow::Result<Self> {
        use rustix::fs::{FlockOperation, Mode, OFlags};

        control.checkpoint(StagingPhase::Other)?;
        anyhow::ensure!(
            verified.artifacts.len() == 3,
            "verified release has the wrong artifact count"
        );
        let parent_path = downloads_path
            .parent()
            .context("downloads directory has no parent for private staging")?;
        let parent = open_secure_directory(parent_path)?;
        match rustix::fs::mkdirat(&parent, SYSUPDATE_STAGING_ROOT, Mode::from(0o700)) {
            Ok(()) => sync_directory(&parent)?,
            Err(error) if error == rustix::io::Errno::EXIST => {}
            Err(error) => return Err(error).context("creating private sysupdate staging root"),
        }
        let root = rustix::fs::openat(
            &parent,
            SYSUPDATE_STAGING_ROOT,
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .context("opening private sysupdate staging root")?;
        refuse_mount(&parent, SYSUPDATE_STAGING_ROOT, &root)?;
        verify_private_directory_mode(&root, &[0o500, 0o700], "sysupdate staging root")?;
        rustix::fs::flock(&root, FlockOperation::LockExclusive)
            .context("locking private sysupdate staging root")?;
        // Lock before making the root writable. Otherwise a concurrent
        // upgrade could change it to 0700 while sysupdate is still reopening
        // paths from the first upgrade.
        rustix::fs::fchmod(&root, Mode::from(0o700))?;
        remove_stale_sysupdate_stages(&root, &release.version)?;

        let id = uuid::Uuid::new_v4();
        let final_name = format!("{SYSUPDATE_STAGING_PREFIX}{id}");
        let partial_name = format!("{final_name}{SYSUPDATE_STAGING_PARTIAL_SUFFIX}");
        rustix::fs::mkdirat(&root, partial_name.as_str(), Mode::from(0o700))
            .context("creating private sysupdate staging directory")?;
        let directory = rustix::fs::openat(
            &root,
            partial_name.as_str(),
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .context("opening private sysupdate staging directory")?;
        refuse_mount(&root, partial_name.as_str(), &directory)?;
        verify_private_directory(&directory, 0o700, "sysupdate staging directory")?;

        let root_path = parent_path.join(SYSUPDATE_STAGING_ROOT);
        let mut staged = Self {
            root,
            directory,
            path: root_path.join(&partial_name),
            name: partial_name,
            live: true,
        };
        for artifact in &verified.artifacts {
            staged.copy_artifact(release, artifact, limits.min_free_bytes, control)?;
        }
        sync_directory(&staged.directory)?;
        rustix::fs::fchmod(&staged.directory, Mode::from(0o500))?;
        sync_directory(&staged.directory)?;
        staged.verify(verified, control)?;
        rustix::fs::renameat(
            &staged.root,
            staged.name.as_str(),
            &staged.root,
            final_name.as_str(),
        )
        .context("publishing private sysupdate staging directory")?;
        sync_directory(&staged.root)?;
        staged.name = final_name;
        staged.path = root_path.join(&staged.name);
        same_directory_entry(&staged.root, &staged.name, &staged.directory)?;
        rustix::fs::fchmod(&staged.root, Mode::from(0o500))?;
        sync_directory(&staged.root)?;
        staged.verify(verified, control)?;
        Ok(staged)
    }

    fn copy_artifact(
        &self,
        release: &ReleaseDirectory,
        artifact: &VerifiedArtifact,
        min_free_bytes: u64,
        control: &StagingControl,
    ) -> anyhow::Result<()> {
        use rustix::fs::{Mode, OFlags};

        anyhow::ensure!(
            matches!(
                expected_release_file(&release.version, &artifact.name),
                Some(ReleaseFile::Uki | ReleaseFile::Store | ReleaseFile::Verity)
            ),
            "unexpected sysupdate artifact {:?}",
            artifact.name
        );
        let source = rustix::fs::openat(
            &release.directory,
            artifact.name.as_str(),
            OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .with_context(|| format!("opening verified artifact {}", artifact.name))?;
        verify_release_artifact(&source, artifact)?;
        let destination = rustix::fs::openat(
            &self.directory,
            artifact.name.as_str(),
            OFlags::RDWR | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::from(0o600),
        )
        .with_context(|| format!("creating staged artifact {}", artifact.name))?;

        control.checkpoint(StagingPhase::Other)?;
        let reflinked = !control.force_copy() && reflink(&destination, &source)?;
        if !reflinked {
            let source_stat = rustix::fs::fstat(&source)?;
            let source_size = u64::try_from(source_stat.st_size)
                .context("verified artifact has a negative size")?;
            reserve_staging_space(&self.root, source_size, min_free_bytes, &artifact.name)?;
            copy_sparse(&source, &destination, source_size, control)?;
        }
        let destination_file = std::fs::File::from(destination);
        destination_file.sync_all()?;
        rustix::fs::fchmod(&destination_file, Mode::from(0o400))?;
        destination_file.sync_all()?;
        verify_staged_artifact(destination_file.as_fd(), artifact, control)?;
        Ok(())
    }

    fn verify(&self, verified: &VerifiedRelease, control: &StagingControl) -> anyhow::Result<()> {
        use rustix::fs::{Mode, OFlags};

        verify_private_directory_mode(&self.root, &[0o500, 0o700], "sysupdate staging root")?;
        same_directory_entry(&self.root, &self.name, &self.directory)?;
        verify_private_directory(
            &self.directory,
            0o500,
            "published sysupdate staging directory",
        )?;
        validate_release_layout_subset(&self.directory, verified)?;
        for artifact in &verified.artifacts {
            let file = rustix::fs::openat(
                &self.directory,
                artifact.name.as_str(),
                OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                Mode::empty(),
            )?;
            verify_staged_artifact(file.as_fd(), artifact, control)?;
        }
        Ok(())
    }

    fn cleanup(mut self) -> anyhow::Result<()> {
        let result = self.remove();
        if result.is_ok() {
            self.live = false;
        }
        result
    }

    fn remove(&mut self) -> anyhow::Result<()> {
        rustix::fs::fchmod(&self.root, rustix::fs::Mode::from(0o700))?;
        remove_sysupdate_stage(&self.root, &self.name, Some(&self.directory))?;
        Ok(sync_directory(&self.root)?)
    }
}

impl Drop for StagedRelease {
    fn drop(&mut self) {
        if self.live {
            let _ = self.remove();
        }
    }
}

fn open_secure_directory(path: &Path) -> anyhow::Result<OwnedFd> {
    use rustix::fs::{Mode, OFlags};

    anyhow::ensure!(path.is_absolute(), "private staging path must be absolute");
    let mut directory = rustix::fs::open(
        "/",
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    )?;
    verify_secure_ancestor(&directory, Path::new("/"))?;
    for component in path.components() {
        let name = match component {
            Component::RootDir | Component::CurDir => continue,
            Component::Normal(name) => name,
            Component::ParentDir | Component::Prefix(_) => {
                anyhow::bail!("private staging path must not contain parent or platform prefixes")
            }
        };
        directory = rustix::fs::openat(
            &directory,
            name,
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .with_context(|| format!("opening secure staging ancestor {}", path.display()))?;
        verify_secure_ancestor(&directory, path)?;
    }
    Ok(directory)
}

fn owner_is_trusted(uid: u32) -> bool {
    if cfg!(test) {
        uid == 0 || uid == rustix::process::geteuid().as_raw()
    } else {
        uid == 0 && rustix::process::geteuid().is_root()
    }
}

fn verify_secure_ancestor(directory: &OwnedFd, path: &Path) -> anyhow::Result<()> {
    use rustix::fs::FileType;

    let stat = rustix::fs::fstat(directory)?;
    anyhow::ensure!(
        FileType::from_raw_mode(stat.st_mode) == FileType::Directory,
        "secure staging ancestor {} is not a directory",
        path.display()
    );
    anyhow::ensure!(
        owner_is_trusted(stat.st_uid),
        "secure staging ancestor {} has an untrusted owner",
        path.display()
    );
    anyhow::ensure!(
        stat.st_mode & 0o022 == 0,
        "secure staging ancestor {} is group- or world-writable",
        path.display()
    );
    Ok(())
}

fn verify_private_directory(
    directory: &OwnedFd,
    mode: rustix::fs::RawMode,
    what: &str,
) -> anyhow::Result<()> {
    verify_private_directory_mode(directory, &[mode], what)
}

fn verify_private_directory_mode(
    directory: &OwnedFd,
    modes: &[rustix::fs::RawMode],
    what: &str,
) -> anyhow::Result<()> {
    use rustix::fs::FileType;

    let stat = rustix::fs::fstat(directory)?;
    anyhow::ensure!(
        FileType::from_raw_mode(stat.st_mode) == FileType::Directory,
        "{what} is not a directory"
    );
    anyhow::ensure!(
        owner_is_trusted(stat.st_uid),
        "{what} has an untrusted owner"
    );
    anyhow::ensure!(
        modes.contains(&(stat.st_mode & 0o7777)),
        "{what} has an unsafe mode {:o}",
        stat.st_mode & 0o7777,
    );
    anyhow::ensure!(stat.st_nlink >= 2, "{what} has an invalid link count");
    Ok(())
}

fn verify_release_artifact(file: &OwnedFd, artifact: &VerifiedArtifact) -> anyhow::Result<()> {
    use rustix::fs::FileType;

    let stat = rustix::fs::fstat(file)?;
    anyhow::ensure!(
        FileType::from_raw_mode(stat.st_mode) == FileType::RegularFile,
        "{} is not a regular file",
        artifact.name
    );
    anyhow::ensure!(
        owner_is_trusted(stat.st_uid),
        "{} has an untrusted owner",
        artifact.name
    );
    anyhow::ensure!(
        stat.st_mode & 0o022 == 0,
        "{} is group- or world-writable",
        artifact.name
    );
    anyhow::ensure!(stat.st_nlink == 1, "{} has hard links", artifact.name);
    anyhow::ensure!(
        u64::try_from(stat.st_size).is_ok_and(|size| size <= artifact.max_bytes),
        "{} exceeds its {}-byte limit",
        artifact.name,
        artifact.max_bytes
    );
    Ok(())
}

fn verify_staged_artifact(
    file: std::os::fd::BorrowedFd<'_>,
    artifact: &VerifiedArtifact,
    control: &StagingControl,
) -> anyhow::Result<()> {
    use rustix::fs::FileType;
    use std::io::{Read as _, Seek as _};

    let before = rustix::fs::fstat(file)?;
    anyhow::ensure!(
        FileType::from_raw_mode(before.st_mode) == FileType::RegularFile,
        "staged {} is not a regular file",
        artifact.name
    );
    anyhow::ensure!(
        owner_is_trusted(before.st_uid),
        "staged {} has an untrusted owner",
        artifact.name
    );
    anyhow::ensure!(
        before.st_mode & 0o7777 == 0o400,
        "staged {} is not mode 0400",
        artifact.name
    );
    anyhow::ensure!(
        before.st_nlink == 1,
        "staged {} has hard links",
        artifact.name
    );
    anyhow::ensure!(
        u64::try_from(before.st_size).is_ok_and(|size| size <= artifact.max_bytes),
        "staged {} exceeds its {}-byte limit",
        artifact.name,
        artifact.max_bytes
    );
    let mut reader = std::fs::File::from(rustix::io::fcntl_dupfd_cloexec(file, 0)?);
    reader.rewind()?;
    let mut hash = Sha256::new();
    let mut bytes = 0_u64;
    let mut buffer = vec![0_u8; 1024 * 1024];
    loop {
        control.checkpoint(StagingPhase::Hash)?;
        let read = reader.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        bytes = bytes
            .checked_add(read as u64)
            .context("staged artifact size overflow")?;
        anyhow::ensure!(
            bytes <= artifact.max_bytes,
            "staged {} exceeds its {}-byte limit",
            artifact.name,
            artifact.max_bytes
        );
        hash.update(&buffer[..read]);
    }
    let after = rustix::fs::fstat(file)?;
    anyhow::ensure!(
        before.st_dev == after.st_dev
            && before.st_ino == after.st_ino
            && before.st_size == after.st_size
            && before.st_mtime == after.st_mtime
            && before.st_mtime_nsec == after.st_mtime_nsec,
        "staged {} changed while it was hashed",
        artifact.name
    );
    let actual = data_encoding::HEXLOWER.encode(&hash.finalize());
    anyhow::ensure!(
        actual == artifact.hash,
        "staged {} does not match signed SHA256SUMS",
        artifact.name
    );
    Ok(())
}

#[cfg(target_os = "linux")]
fn reflink(destination: &OwnedFd, source: &OwnedFd) -> anyhow::Result<bool> {
    match rustix::fs::ioctl_ficlone(destination, source) {
        Ok(()) => Ok(true),
        Err(
            rustix::io::Errno::XDEV
            | rustix::io::Errno::NOTSUP
            | rustix::io::Errno::INVAL
            | rustix::io::Errno::NOSYS,
        ) => Ok(false),
        Err(error) => Err(error).context("reflinking a sysupdate artifact"),
    }
}

#[cfg(not(target_os = "linux"))]
fn reflink(_destination: &OwnedFd, _source: &OwnedFd) -> anyhow::Result<bool> {
    Ok(false)
}

fn reserve_staging_space(
    directory: &OwnedFd,
    bytes: u64,
    min_free_bytes: u64,
    name: &str,
) -> anyhow::Result<()> {
    let stats = rustix::fs::fstatvfs(directory)?;
    let available = stats.f_bavail.saturating_mul(stats.f_frsize);
    let required = min_free_bytes
        .checked_add(bytes)
        .context("staging reservation overflow")?;
    anyhow::ensure!(
        available >= required,
        "staging {name} needs {bytes} bytes plus the {min_free_bytes}-byte free-space reserve, but only {available} bytes are available"
    );
    Ok(())
}

fn copy_sparse(
    source: &OwnedFd,
    destination: &OwnedFd,
    size: u64,
    control: &StagingControl,
) -> anyhow::Result<()> {
    use std::io::{Read as _, Seek as _, SeekFrom, Write as _};

    let mut source = std::fs::File::from(rustix::io::fcntl_dupfd_cloexec(source, 0)?);
    let mut destination = std::fs::File::from(rustix::io::fcntl_dupfd_cloexec(destination, 0)?);
    let mut buffer = vec![0_u8; 1024 * 1024];
    let mut copied = 0_u64;
    loop {
        control.checkpoint(StagingPhase::Copy)?;
        let read = source.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        copied = copied
            .checked_add(read as u64)
            .context("artifact size overflow while copying")?;
        anyhow::ensure!(copied <= size, "artifact grew while it was copied");
        if buffer[..read].iter().all(|byte| *byte == 0) {
            destination.seek(SeekFrom::Current(read as i64))?;
        } else {
            destination.write_all(&buffer[..read])?;
        }
    }
    anyhow::ensure!(copied == size, "artifact changed size while it was copied");
    destination.set_len(size)?;
    Ok(())
}

fn validate_release_layout_subset(
    directory: &OwnedFd,
    verified: &VerifiedRelease,
) -> anyhow::Result<()> {
    use rustix::fs::{AtFlags, FileType};

    let mut seen = vec![false; verified.artifacts.len()];
    for entry in rustix::fs::Dir::read_from(directory)? {
        let entry = entry?;
        let name = entry.file_name();
        if name.to_bytes() == b"." || name.to_bytes() == b".." {
            continue;
        }
        let text = name.to_str().context("staged artifact name is not UTF-8")?;
        let index = verified
            .artifacts
            .iter()
            .position(|artifact| artifact.name == text)
            .with_context(|| format!("unexpected staged artifact {text:?}"))?;
        anyhow::ensure!(!seen[index], "duplicate staged artifact {text:?}");
        seen[index] = true;
        let stat = rustix::fs::statat(directory, name, AtFlags::SYMLINK_NOFOLLOW)?;
        anyhow::ensure!(
            FileType::from_raw_mode(stat.st_mode) == FileType::RegularFile,
            "staged artifact {text:?} is not a regular file"
        );
    }
    anyhow::ensure!(
        seen.into_iter().all(|value| value),
        "private sysupdate stage is incomplete"
    );
    Ok(())
}

fn remove_stale_sysupdate_stages(root: &OwnedFd, version: &ReleaseVersion) -> anyhow::Result<()> {
    let mut names = Vec::new();
    for entry in rustix::fs::Dir::read_from(root)? {
        let entry = entry?;
        let name = entry.file_name();
        if name.to_bytes() == b"." || name.to_bytes() == b".." {
            continue;
        }
        let name = name
            .to_str()
            .context("sysupdate staging entry name is not UTF-8")?;
        anyhow::ensure!(
            valid_sysupdate_stage_name(name),
            "unexpected entry in private sysupdate staging root"
        );
        names.push(name.to_owned());
    }
    for name in names {
        remove_sysupdate_stage(root, &name, None)
            .with_context(|| format!("removing stale sysupdate stage for {}", version.as_str()))?;
    }
    Ok(())
}

fn valid_sysupdate_stage_name(name: &str) -> bool {
    let id = name
        .strip_prefix(SYSUPDATE_STAGING_PREFIX)
        .and_then(|name| {
            name.strip_suffix(SYSUPDATE_STAGING_PARTIAL_SUFFIX)
                .or(Some(name))
        });
    id.is_some_and(|id| uuid::Uuid::parse_str(id).is_ok())
}

fn remove_sysupdate_stage(
    root: &OwnedFd,
    name: &str,
    expected: Option<&OwnedFd>,
) -> anyhow::Result<()> {
    use rustix::fs::{AtFlags, FileType, Mode, OFlags};

    anyhow::ensure!(
        valid_sysupdate_stage_name(name),
        "invalid sysupdate staging name"
    );
    let directory = match rustix::fs::openat(
        root,
        name,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    ) {
        Ok(directory) => directory,
        Err(error) if error == rustix::io::Errno::NOENT => return Ok(()),
        Err(error) => return Err(error).context("opening sysupdate stage for cleanup"),
    };
    refuse_mount(root, name, &directory)?;
    if let Some(expected) = expected {
        same_directory(expected, &directory)?;
    }
    verify_secure_ancestor(&directory, Path::new(name))?;
    rustix::fs::fchmod(&directory, Mode::from(0o700))?;
    for entry in rustix::fs::Dir::read_from(&directory)? {
        let entry = entry?;
        let entry_name = entry.file_name();
        if entry_name.to_bytes() == b"." || entry_name.to_bytes() == b".." {
            continue;
        }
        let stat = rustix::fs::statat(&directory, entry_name, AtFlags::SYMLINK_NOFOLLOW)?;
        anyhow::ensure!(
            FileType::from_raw_mode(stat.st_mode) == FileType::RegularFile,
            "unexpected non-file in sysupdate stage"
        );
        anyhow::ensure!(stat.st_nlink == 1, "hard-linked file in sysupdate stage");
        rustix::fs::unlinkat(&directory, entry_name, AtFlags::empty())?;
    }
    same_directory_entry(root, name, &directory)?;
    rustix::fs::unlinkat(root, name, AtFlags::REMOVEDIR)?;
    Ok(())
}

#[derive(Debug)]
struct PartialFile {
    directory: OwnedFd,
    name: String,
    live: bool,
}

impl Drop for PartialFile {
    fn drop(&mut self) {
        if self.live {
            let _ = rustix::fs::unlinkat(
                &self.directory,
                self.name.as_str(),
                rustix::fs::AtFlags::empty(),
            );
        }
    }
}

#[derive(Debug)]
struct StagedDownload {
    partial: PartialFile,
    file: std::fs::File,
    hash: String,
    size: u64,
}

impl StagedDownload {
    fn read(&self) -> io::Result<Vec<u8>> {
        use std::io::{Read as _, Seek as _};

        let mut file = self.file.try_clone()?;
        file.rewind()?;
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes)?;
        Ok(bytes)
    }

    fn read_limited(&self, max: usize) -> io::Result<Vec<u8>> {
        let length = self.file.metadata()?.len();
        if length > max as u64 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("artifact exceeds its {max}-byte verification limit"),
            ));
        }
        self.read()
    }

    fn publish(mut self, release: &ReleaseDirectory, name: &str) -> Result<(), ApiError> {
        if expected_release_file(&release.version, name).is_none() {
            return Err(internal(format!(
                "{name:?} isn't an expected release artifact"
            )));
        }
        same_directory(&self.partial.directory, &release.directory).map_err(internal)?;
        rustix::fs::renameat_with(
            &self.partial.directory,
            self.partial.name.as_str(),
            &release.directory,
            name,
            rustix::fs::RenameFlags::NOREPLACE,
        )
        .with_context(|| format!("publishing release artifact {name}"))
        .map_err(internal)?;
        self.partial.live = false;
        sync_directory(&release.directory).map_err(internal)
    }
}

/// Walk the configured path from a descriptor, creating missing components.
/// A symlink in any component is rejected by `O_NOFOLLOW`.
fn open_or_create_directory(path: &Path) -> anyhow::Result<OwnedFd> {
    use rustix::fs::{Mode, OFlags};

    let start = if path.is_absolute() {
        Path::new("/")
    } else {
        Path::new(".")
    };
    let mut directory = rustix::fs::open(
        start,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    )?;
    for component in path.components() {
        let name = match component {
            Component::RootDir | Component::CurDir => continue,
            Component::Normal(name) => name,
            Component::ParentDir | Component::Prefix(_) => {
                anyhow::bail!("downloads directory must not contain parent or platform prefixes")
            }
        };
        match rustix::fs::openat(
            &directory,
            name,
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
        ) {
            Ok(next) => directory = next,
            Err(error) if error == rustix::io::Errno::NOENT => {
                match rustix::fs::mkdirat(&directory, name, Mode::from(0o700)) {
                    Ok(()) => {}
                    Err(error) if error == rustix::io::Errno::EXIST => {}
                    Err(error) => return Err(error.into()),
                }
                directory = rustix::fs::openat(
                    &directory,
                    name,
                    OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                    Mode::empty(),
                )?;
            }
            Err(error) => return Err(error.into()),
        }
    }
    Ok(directory)
}

fn cleanup_untrusted_release(downloads: &OwnedFd, raw_version: &str) -> anyhow::Result<()> {
    let version = parse_persisted_release_version(raw_version)?;
    quarantine_and_remove(downloads, &version, None)
}

fn quarantine_and_remove(
    downloads: &OwnedFd,
    version: &ReleaseVersion,
    expected: Option<&OwnedFd>,
) -> anyhow::Result<()> {
    use rustix::fs::{AtFlags, Mode, OFlags};

    let directory = match rustix::fs::openat(
        downloads,
        version.as_str(),
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    ) {
        Ok(directory) => directory,
        Err(error) if error == rustix::io::Errno::NOENT => return Ok(()),
        Err(error) => return Err(error).context("opening a release for cleanup"),
    };
    refuse_mount(downloads, version.as_str(), &directory)?;
    if let Some(expected) = expected {
        same_directory(expected, &directory)
            .context("the release directory was replaced before cleanup")?;
    }

    let quarantine = format!(".anastro-release-quarantine-{}", uuid::Uuid::new_v4());
    rustix::fs::renameat(downloads, version.as_str(), downloads, quarantine.as_str())
        .context("moving the release into quarantine")?;
    let quarantined = rustix::fs::openat(
        downloads,
        quarantine.as_str(),
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .context("opening the quarantined release")?;
    same_directory(&directory, &quarantined)
        .context("the quarantined release directory was replaced")?;
    remove_stale_partials(&quarantined)?;
    validate_release_layout(&quarantined, version)?;
    same_directory_entry(downloads, &quarantine, &quarantined)
        .context("the quarantined release is no longer a direct child")?;

    let entries =
        rustix::fs::Dir::read_from(&quarantined).context("reading the quarantined release")?;
    for entry in entries {
        let entry = entry.context("reading a quarantined release entry")?;
        let name = entry.file_name();
        if name.to_bytes() == b"." || name.to_bytes() == b".." {
            continue;
        }
        rustix::fs::unlinkat(&quarantined, name, AtFlags::empty())
            .context("removing a quarantined release artifact")?;
    }
    same_directory(&directory, &quarantined)
        .context("the quarantined release directory changed during cleanup")?;
    same_directory_entry(downloads, &quarantine, &quarantined)
        .context("the quarantine entry was replaced before removal")?;
    rustix::fs::unlinkat(downloads, quarantine.as_str(), AtFlags::REMOVEDIR)
        .context("removing the quarantined release directory")?;
    Ok(())
}

fn remove_stale_partials(directory: &OwnedFd) -> anyhow::Result<()> {
    use rustix::fs::{AtFlags, FileType};

    let entries = rustix::fs::Dir::read_from(directory).context("reading staged artifacts")?;
    for entry in entries {
        let entry = entry.context("reading a staged artifact")?;
        let name = entry.file_name();
        let bytes = name.to_bytes();
        if !bytes.starts_with(PARTIAL_PREFIX.as_bytes())
            || !bytes.ends_with(PARTIAL_SUFFIX.as_bytes())
        {
            continue;
        }
        let stat = rustix::fs::statat(directory, name, AtFlags::SYMLINK_NOFOLLOW)
            .context("checking a stale staged artifact")?;
        let kind = FileType::from_raw_mode(stat.st_mode);
        if kind.is_file() || kind.is_symlink() {
            match rustix::fs::unlinkat(directory, name, AtFlags::empty()) {
                Ok(()) => {}
                Err(error) if error == rustix::io::Errno::NOENT => {}
                Err(error) => {
                    return Err(error).context("removing a stale staged artifact");
                }
            }
        }
    }
    Ok(())
}

fn sync_directory(directory: &OwnedFd) -> io::Result<()> {
    std::fs::File::from(rustix::io::fcntl_dupfd_cloexec(directory, 0)?).sync_all()
}

fn same_directory(left: &OwnedFd, right: &OwnedFd) -> anyhow::Result<()> {
    let left = rustix::fs::fstat(left)?;
    let right = rustix::fs::fstat(right)?;
    anyhow::ensure!(
        left.st_dev == right.st_dev && left.st_ino == right.st_ino,
        "directory identity does not match"
    );
    Ok(())
}

fn same_directory_entry(parent: &OwnedFd, name: &str, directory: &OwnedFd) -> anyhow::Result<()> {
    use rustix::fs::AtFlags;

    let entry = rustix::fs::statat(parent, name, AtFlags::SYMLINK_NOFOLLOW)?;
    let opened = rustix::fs::fstat(directory)?;
    anyhow::ensure!(
        entry.st_dev == opened.st_dev && entry.st_ino == opened.st_ino,
        "directory entry identity does not match"
    );
    Ok(())
}

fn refuse_mount(parent: &OwnedFd, name: &str, child: &OwnedFd) -> anyhow::Result<()> {
    let parent_stat = rustix::fs::fstat(parent)?;
    let child_stat = rustix::fs::fstat(child)?;
    anyhow::ensure!(
        parent_stat.st_dev == child_stat.st_dev,
        "release directory is a mount point"
    );
    #[cfg(target_os = "linux")]
    {
        use rustix::fs::{AtFlags, StatxAttributes, StatxFlags};

        let stat = rustix::fs::statx(
            parent,
            name,
            AtFlags::NO_AUTOMOUNT | AtFlags::SYMLINK_NOFOLLOW,
            StatxFlags::empty(),
        )
        .context("checking whether the release directory is a mount point")?;
        anyhow::ensure!(
            !stat
                .stx_attributes_mask
                .contains(StatxAttributes::MOUNT_ROOT)
                || !stat.stx_attributes.contains(StatxAttributes::MOUNT_ROOT),
            "release directory is a mount point"
        );
    }
    #[cfg(not(target_os = "linux"))]
    let _ = name;
    Ok(())
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum ReleaseFile {
    Uki,
    Store,
    Verity,
    Security,
    Manifest,
    Signature,
}

fn expected_release_file(version: &ReleaseVersion, name: &str) -> Option<ReleaseFile> {
    if name == "SHA256SUMS" {
        return Some(ReleaseFile::Manifest);
    }
    if name == "SHA256SUMS.sig" {
        return Some(ReleaseFile::Signature);
    }
    if name == RELEASE_SECURITY_FILE {
        return Some(ReleaseFile::Security);
    }
    if name == format!("anastro_{}.efi", version.as_str()) {
        return Some(ReleaseFile::Uki);
    }
    let prefix = format!("anastro_{}_", version.as_str());
    let rest = name.strip_prefix(&prefix)?;
    let (uuid, kind) = rest.rsplit_once('.')?;
    let (uuid, kind) = if kind == "raw" {
        uuid.rsplit_once('.')?
    } else {
        return None;
    };
    uuid::Uuid::parse_str(uuid).ok()?;
    match kind {
        "store" => Some(ReleaseFile::Store),
        "verity" => Some(ReleaseFile::Verity),
        _ => None,
    }
}

fn validate_release_layout(directory: &OwnedFd, version: &ReleaseVersion) -> anyhow::Result<()> {
    use rustix::fs::{AtFlags, FileType};

    let mut seen = [false; 6];
    let entries = rustix::fs::Dir::read_from(directory)?;
    for entry in entries {
        let entry = entry?;
        let name = entry.file_name();
        if name.to_bytes() == b"." || name.to_bytes() == b".." {
            continue;
        }
        let text = name
            .to_str()
            .map_err(|_| anyhow::anyhow!("release artifact name isn't UTF-8"))?;
        let kind = expected_release_file(version, text)
            .with_context(|| format!("unexpected release artifact {text:?}"))?;
        let index = match kind {
            ReleaseFile::Uki => 0,
            ReleaseFile::Store => 1,
            ReleaseFile::Verity => 2,
            ReleaseFile::Security => 3,
            ReleaseFile::Manifest => 4,
            ReleaseFile::Signature => 5,
        };
        anyhow::ensure!(!seen[index], "duplicate release artifact kind {text:?}");
        seen[index] = true;
        let stat = rustix::fs::statat(directory, name, AtFlags::SYMLINK_NOFOLLOW)?;
        anyhow::ensure!(
            FileType::from_raw_mode(stat.st_mode) == FileType::RegularFile,
            "release artifact {text:?} isn't a regular file"
        );
    }
    Ok(())
}

#[derive(Clone, Copy)]
struct DownloadLimits {
    max_artifact_bytes: u64,
    max_release_bytes: u64,
    max_manifest_bytes: u64,
    min_free_bytes: u64,
    connect_timeout: Duration,
    first_byte_timeout: Duration,
    idle_timeout: Duration,
    total_timeout: Duration,
    max_redirects: usize,
    max_concurrent: usize,
    max_headers: usize,
    max_header_bytes: usize,
}

impl From<&ReleaseDownload> for DownloadLimits {
    fn from(value: &ReleaseDownload) -> Self {
        fn duration(value: &str, fallback: Duration, max: Duration) -> Duration {
            humantime::parse_duration(value)
                .unwrap_or(fallback)
                .clamp(Duration::from_millis(1), max)
        }

        Self {
            max_artifact_bytes: value.max_artifact_bytes.clamp(1, 64 << 30),
            max_release_bytes: value.max_release_bytes.clamp(1, 128 << 30),
            max_manifest_bytes: value.max_manifest_bytes.clamp(1, 8 << 20),
            min_free_bytes: value.min_free_bytes.clamp(1, 1 << 40),
            connect_timeout: duration(
                &value.connect_timeout,
                Duration::from_secs(10),
                Duration::from_secs(60),
            ),
            first_byte_timeout: duration(
                &value.first_byte_timeout,
                Duration::from_secs(30),
                Duration::from_secs(120),
            ),
            idle_timeout: duration(
                &value.idle_timeout,
                Duration::from_secs(30),
                Duration::from_secs(300),
            ),
            total_timeout: duration(
                &value.total_timeout,
                Duration::from_secs(60 * 60),
                Duration::from_secs(4 * 60 * 60),
            ),
            max_redirects: value.max_redirects.clamp(0, 5),
            max_concurrent: value.max_concurrent.clamp(1, 4),
            max_headers: value.max_headers.clamp(1, 128),
            max_header_bytes: value.max_header_bytes.clamp(1, 64 << 10),
        }
    }
}

trait FreeSpace: Send + Sync {
    fn available(&self, directory: &OwnedFd) -> io::Result<u64>;
}

struct FilesystemFreeSpace;

impl FreeSpace for FilesystemFreeSpace {
    fn available(&self, directory: &OwnedFd) -> io::Result<u64> {
        let stats = rustix::fs::fstatvfs(directory).map_err(io::Error::from)?;
        Ok(stats.f_bavail.saturating_mul(stats.f_frsize))
    }
}

struct DownloadContext {
    total_bytes: AtomicU64,
    reserved_disk: AtomicU64,
    reservation_lock: Mutex<()>,
    write_lock: tokio::sync::Mutex<()>,
    free_space: Arc<dyn FreeSpace>,
}

impl DownloadContext {
    fn new(free_space: Arc<dyn FreeSpace>) -> Arc<Self> {
        Arc::new(Self {
            total_bytes: AtomicU64::new(0),
            reserved_disk: AtomicU64::new(0),
            reservation_lock: Mutex::new(()),
            write_lock: tokio::sync::Mutex::new(()),
            free_space,
        })
    }

    fn count(&self, bytes: u64, limit: u64, name: &str) -> Result<(), ApiError> {
        self.total_bytes
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |current| {
                current.checked_add(bytes).filter(|total| *total <= limit)
            })
            .map(|_| ())
            .map_err(|_| {
                bad_gateway(format!(
                    "fetching {name}: release exceeds its {limit}-byte limit"
                ))
            })
    }

    fn reserve(
        self: &Arc<Self>,
        directory: &OwnedFd,
        bytes: u64,
        minimum_free: u64,
        name: &str,
    ) -> Result<DiskReservation, ApiError> {
        let _lock = self.reservation_lock.lock().expect("reservation lock");
        let already = self.reserved_disk.load(Ordering::Relaxed);
        let required = already
            .checked_add(bytes)
            .and_then(|value| value.checked_add(minimum_free))
            .ok_or_else(|| internal("release disk reservation overflow"))?;
        let free = self.free_space.available(directory).map_err(internal)?;
        if free < required {
            return Err(insufficient_storage(format!(
                "staging {name}: {free} bytes free, {required} required"
            )));
        }
        self.reserved_disk.store(already + bytes, Ordering::Relaxed);
        Ok(DiskReservation {
            context: Arc::clone(self),
            bytes,
        })
    }

    fn check_free(&self, directory: &OwnedFd, required: u64, name: &str) -> Result<(), ApiError> {
        let free = self.free_space.available(directory).map_err(internal)?;
        if free < required {
            return Err(insufficient_storage(format!(
                "staging {name}: only {free} bytes remain free; next write requires {required}"
            )));
        }
        Ok(())
    }
}

struct DiskReservation {
    context: Arc<DownloadContext>,
    bytes: u64,
}

impl Drop for DiskReservation {
    fn drop(&mut self) {
        self.context
            .reserved_disk
            .fetch_sub(self.bytes, Ordering::Relaxed);
    }
}

/// Download the release into `release` and verify its signature, artifact
/// hashes, and signed-image policy before publishing any staged file.
struct ReleaseTrust<'a> {
    operator_keys: &'a [String],
    ml_dsa: anastro_config::MlDsaPolicy<'a>,
    secure_boot_certificate: &'a [u8],
    pcr_public_key: &'a [u8],
    architecture: &'a str,
}

struct ReleaseChecks<'a> {
    trust: &'a ReleaseTrust<'a>,
    admission: &'a AdmissionFloor,
}

/// Where a release's files come from.
enum ReleaseSource<'a> {
    /// A directory: each file at `base/<name>`, `SHA256SUMS` signed by
    /// `SHA256SUMS.sig` there, or by `signature`.
    Directory {
        base: reqwest::Url,
        signature: Option<&'a ReleaseSignature>,
    },
    /// A project release: each file where its manifest, which an operator
    /// key signed, says, with the SHA-256 and size it says.
    Manifest(PublishedRelease),
}

impl ReleaseSource<'_> {
    fn locate(&self, name: &str) -> Result<(FileLocation<'_>, Option<&PublishedFile>), ApiError> {
        match self {
            Self::Directory { base, .. } => {
                let url = base
                    .join(name)
                    .map_err(|error| bad_gateway(format!("fetching {name}: {error}")))?;
                let location = FileLocation {
                    url,
                    redirects: Redirects::SameOrigin(base),
                };
                Ok((location, None))
            }
            Self::Manifest(manifest) => {
                let file = manifest
                    .file(name)
                    .ok_or_else(|| bad_gateway(format!("{name} isn't in the release manifest")))?;
                let location = FileLocation {
                    url: manifest_file_url(&file.url)?,
                    redirects: Redirects::AnyHttps,
                };
                Ok((location, Some(file)))
            }
        }
    }
}

/// Admit a project release's manifest: signed by one of the node's operator
/// keys, sound, and for the version asked for and this node's architecture.
fn admit_manifest(
    trust: &ReleaseTrust<'_>,
    manifest: &str,
    signature: Option<&ReleaseSignature>,
    version: &ReleaseVersion,
) -> Result<PublishedRelease, ApiError> {
    let unprocessable = |message: String| ApiError::new(StatusCode::UNPROCESSABLE_ENTITY, message);
    let signature = signature.ok_or_else(|| {
        ApiError::new(
            StatusCode::FORBIDDEN,
            "a release manifest must come with an operator key's signature over it",
        )
    })?;
    if manifest.len() > MAX_MANIFEST_BYTES {
        return Err(unprocessable(format!(
            "the release manifest is over {MAX_MANIFEST_BYTES} bytes"
        )));
    }
    verify_signature(
        trust.operator_keys,
        trust.ml_dsa,
        &signature.signer,
        &signature.signature,
        signature.pq.as_ref(),
        &manifest_message(manifest.as_bytes()),
        "release manifest",
    )?;
    let release = parse_published_release(manifest.as_bytes()).map_err(unprocessable)?;
    if release.version != version.as_str() {
        return Err(unprocessable(format!(
            "the release manifest is for version {}, not {}",
            release.version,
            version.as_str()
        )));
    }
    if release.arch != trust.architecture {
        return Err(unprocessable(format!(
            "the release manifest is for {}, not this node's {}",
            release.arch, trust.architecture
        )));
    }
    for file in &release.files {
        manifest_file_url(&file.url)?;
    }
    Ok(release)
}

fn manifest_file_url(url: &str) -> Result<reqwest::Url, ApiError> {
    let parsed = reqwest::Url::parse(url)
        .map_err(|error| bad_gateway(format!("release manifest URL {url}: {error}")))?;
    if parsed.scheme() != "https"
        || parsed.host_str().is_none()
        || !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.fragment().is_some()
    {
        return Err(bad_gateway(format!(
            "release manifest URL {url} must be https, without credentials or a fragment"
        )));
    }
    Ok(parsed)
}

async fn fetch(
    source: &ReleaseSource<'_>,
    version: &ReleaseVersion,
    release: &ReleaseDirectory,
    limits: &DownloadLimits,
    trust: &ReleaseTrust<'_>,
    admission: &AdmissionFloor,
    deadline: UpgradeDeadline,
) -> Result<VerifiedRelease, ApiError> {
    remove_stale_partials(&release.directory).map_err(internal)?;
    let http = release_client(limits)?;
    let context = DownloadContext::new(Arc::new(FilesystemFreeSpace));
    let checks = ReleaseChecks { trust, admission };
    let operation = fetch_bounded(&http, source, version, release, limits, context, &checks);
    tokio::time::timeout_at(deadline.0, operation)
        .await
        .map_err(|_| bad_gateway("upgrade exceeded its total time limit while downloading"))?
}

/// Fetch `name` from `source`. A file a manifest lists must have the size
/// and SHA-256 it says.
async fn fetch_file(
    http: &reqwest::Client,
    source: &ReleaseSource<'_>,
    name: &str,
    release: &ReleaseDirectory,
    max_bytes: u64,
    limits: &DownloadLimits,
    context: Arc<DownloadContext>,
) -> Result<StagedDownload, ApiError> {
    let (location, listed) = source.locate(name)?;
    let max_bytes = listed.map_or(max_bytes, |file| max_bytes.min(file.size));
    let staged = download(http, location, name, release, max_bytes, limits, context).await?;
    if let Some(file) = listed
        && (staged.size != file.size || staged.hash != file.sha256)
    {
        return Err(bad_gateway(format!(
            "{name} doesn't match the release manifest"
        )));
    }
    Ok(staged)
}

async fn fetch_bounded(
    http: &reqwest::Client,
    source: &ReleaseSource<'_>,
    version: &ReleaseVersion,
    release: &ReleaseDirectory,
    limits: &DownloadLimits,
    context: Arc<DownloadContext>,
    checks: &ReleaseChecks<'_>,
) -> Result<VerifiedRelease, ApiError> {
    let trust = checks.trust;
    let sums_file = fetch_file(
        http,
        source,
        "SHA256SUMS",
        release,
        limits.max_manifest_bytes,
        limits,
        Arc::clone(&context),
    )
    .await?;
    let sums = sums_file.read().map_err(internal)?;
    // A manifest's operator signature, checked before anything was fetched,
    // covers SHA256SUMS through its hash.
    let sig_file = match source {
        ReleaseSource::Manifest(_) => None,
        ReleaseSource::Directory { signature, .. } => {
            let (sig, sig_file) = match signature {
                Some(sig) => ((*sig).clone(), None),
                None => {
                    let sig_file = fetch_file(
                        http,
                        source,
                        "SHA256SUMS.sig",
                        release,
                        limits.max_manifest_bytes,
                        limits,
                        Arc::clone(&context),
                    )
                    .await
                    .map_err(|error| {
                        ApiError::new(
                            StatusCode::FORBIDDEN,
                            format!(
                                "the release isn't signed ({error}); sign it with `anastroctl cluster release sign`"
                            ),
                        )
                    })?;
                    let sig: ReleaseSignature = serde_json::from_slice(
                        &sig_file.read().map_err(internal)?,
                    )
                    .map_err(|error| {
                        ApiError::new(StatusCode::FORBIDDEN, format!("SHA256SUMS.sig: {error}"))
                    })?;
                    (sig, Some(sig_file))
                }
            };
            verify_signature(
                trust.operator_keys,
                trust.ml_dsa,
                &sig.signer,
                &sig.signature,
                sig.pq.as_ref(),
                &release_message(&sums),
                "release's SHA256SUMS",
            )?;
            sig_file
        }
    };

    let entries = parse_release_manifest(&sums)
        .map_err(|error| bad_gateway(format!("release SHA256SUMS: {error}")))?;
    if let ReleaseSource::Manifest(manifest) = source {
        for (name, hash) in entries.entries() {
            if let Some(file) = manifest.file(name)
                && file.sha256 != hash
            {
                return Err(bad_gateway(format!(
                    "the release manifest and SHA256SUMS disagree about {name}"
                )));
            }
        }
    }
    let prefix = format!("anastro_{}_", version.as_str());
    let image = |kind: &str| {
        let suffix = format!(".{kind}.raw");
        entries
            .entries()
            .find(|(file, _)| {
                file.strip_prefix(&prefix)
                    .and_then(|rest| rest.strip_suffix(&suffix))
                    .is_some_and(|uuid| uuid::Uuid::parse_str(uuid).is_ok())
            })
            .map(|(file, _)| file.to_string())
            .unwrap_or_else(|| format!("{prefix}<uuid>{suffix}"))
    };
    let names = [
        format!("anastro_{}.efi", version.as_str()),
        image("store"),
        image("verity"),
        RELEASE_SECURITY_FILE.to_owned(),
    ];
    let wanted = names
        .into_iter()
        .map(|name| {
            let hash = entries
                .get(&name)
                .map(str::to_owned)
                .ok_or_else(|| bad_gateway(format!("{name} isn't in the release's SHA256SUMS")))?;
            let max_bytes = if name == RELEASE_SECURITY_FILE {
                limits.max_manifest_bytes
            } else {
                limits.max_artifact_bytes
            };
            Ok((name, hash, max_bytes))
        })
        .collect::<Result<Vec<_>, ApiError>>()?;

    let verified = VerifiedRelease {
        artifacts: wanted
            .iter()
            .filter(|(name, _, _)| name != RELEASE_SECURITY_FILE)
            .map(|(name, hash, max_bytes)| VerifiedArtifact {
                name: name.clone(),
                hash: hash.clone(),
                max_bytes: *max_bytes,
            })
            .collect(),
    };
    let downloads = stream::iter(wanted.into_iter().map(|(name, wanted_hash, max_bytes)| {
        let context = Arc::clone(&context);
        async move {
            let staged =
                fetch_file(http, source, &name, release, max_bytes, limits, context).await?;
            if staged.hash != wanted_hash {
                return Err(bad_gateway(format!(
                    "{name} doesn't match the release's SHA256SUMS"
                )));
            }
            Ok((name, staged))
        }
    }))
    .buffer_unordered(limits.max_concurrent);
    tokio::pin!(downloads);
    let mut artifacts = Vec::new();
    while let Some(result) = downloads.next().await {
        artifacts.push(result?);
    }

    let security = artifacts
        .iter()
        .find(|(name, _)| name == RELEASE_SECURITY_FILE)
        .expect("required security artifact was downloaded")
        .1
        .read()
        .map_err(internal)?;
    let uki = artifacts
        .iter()
        .find(|(name, _)| name == &format!("anastro_{}.efi", version.as_str()))
        .expect("required UKI was downloaded")
        .1
        .read_limited(MAX_UKI_BYTES)
        .map_err(|error| bad_gateway(format!("release UKI: {error}")))?;
    let security = validate_release_security(
        &sums,
        &security,
        &uki,
        trust.secure_boot_certificate,
        trust.pcr_public_key,
        Some(version.as_str()),
        Some(trust.architecture),
    )
    .map_err(|error| bad_gateway(format!("release image security: {error}")))?;
    checks.admission.check(&security).map_err(|error| {
        ApiError::new(
            StatusCode::CONFLICT,
            format!("release freshness check failed: {error}"),
        )
    })?;

    sums_file.publish(release, "SHA256SUMS")?;
    if let Some(sig_file) = sig_file {
        sig_file.publish(release, "SHA256SUMS.sig")?;
    }
    for (name, staged) in artifacts {
        staged.publish(release, &name)?;
    }
    Ok(verified)
}

/// Which redirects a download follows.
#[derive(Clone, Copy)]
enum Redirects<'a> {
    /// Within the release directory's origin.
    SameOrigin(&'a reqwest::Url),
    /// To any https origin, as release assets on GitHub do. Their hashes are
    /// signed, so where they come from doesn't matter.
    AnyHttps,
}

struct FileLocation<'a> {
    url: reqwest::Url,
    redirects: Redirects<'a>,
}

fn check_redirect(
    redirects: Redirects<'_>,
    next: &reqwest::Url,
    name: &str,
) -> Result<(), ApiError> {
    if next.fragment().is_some() {
        return Err(bad_gateway(format!(
            "fetching {name}: release redirect contains a fragment"
        )));
    }
    if !next.username().is_empty() || next.password().is_some() {
        return Err(bad_gateway(format!(
            "fetching {name}: release redirect contains credentials"
        )));
    }
    match redirects {
        Redirects::SameOrigin(base) if !same_origin(base, next) => Err(bad_gateway(format!(
            "fetching {name}: release redirect leaves its origin"
        ))),
        Redirects::AnyHttps if next.scheme() != "https" || next.host_str().is_none() => Err(
            bad_gateway(format!("fetching {name}: release redirect leaves https")),
        ),
        _ => Ok(()),
    }
}

async fn download(
    http: &reqwest::Client,
    location: FileLocation<'_>,
    name: &str,
    release: &ReleaseDirectory,
    max_bytes: u64,
    limits: &DownloadLimits,
    context: Arc<DownloadContext>,
) -> Result<StagedDownload, ApiError> {
    let FileLocation {
        url: mut artifact_url,
        redirects: policy,
    } = location;
    let first_byte_deadline = tokio::time::Instant::now() + limits.first_byte_timeout;
    let mut redirects = 0_usize;
    let (response, declared) = loop {
        let response =
            tokio::time::timeout_at(first_byte_deadline, http.get(artifact_url.clone()).send())
                .await
                .map_err(|_| bad_gateway(format!("fetching {name}: first-byte timeout")))?
                .map_err(|error| bad_gateway(format!("fetching {name}: {error}")))?;
        let declared = check_response_headers(&response, limits, name)?;

        if !is_release_redirect(response.status()) {
            break (response, declared);
        }
        let location = single_header(&response, header::LOCATION, name, "Location")?
            .ok_or_else(|| bad_gateway(format!("fetching {name}: redirect has no Location")))?;
        let location = location.to_str().map_err(|_| {
            bad_gateway(format!(
                "fetching {name}: redirect Location is not valid UTF-8"
            ))
        })?;
        let next = artifact_url.join(location).map_err(|error| {
            bad_gateway(format!(
                "fetching {name}: invalid redirect Location: {error}"
            ))
        })?;
        check_redirect(policy, &next, name)?;
        if redirects >= limits.max_redirects {
            return Err(bad_gateway(format!(
                "fetching {name}: too many release redirects"
            )));
        }

        // Do not consume a redirect body. Dropping it prevents an attacker
        // from making an unbounded body part of redirect processing.
        drop(response);
        artifact_url = next;
        redirects += 1;
    };
    if response.status() != StatusCode::OK {
        return Err(bad_gateway(format!(
            "fetching {name}: expected HTTP 200 OK, got {}",
            response.status()
        )));
    }
    let mut response = response;
    if let Some(length) = declared
        && length > max_bytes
    {
        return Err(bad_gateway(format!(
            "fetching {name}: Content-Length {length} exceeds the {max_bytes}-byte limit"
        )));
    }
    if let Some(length) = declared {
        let current = context.total_bytes.load(Ordering::Relaxed);
        if current
            .checked_add(length)
            .is_none_or(|total| total > limits.max_release_bytes)
        {
            return Err(bad_gateway(format!(
                "fetching {name}: Content-Length would exceed the {}-byte release limit",
                limits.max_release_bytes
            )));
        }
    }

    let reservation = declared.unwrap_or(max_bytes);
    let _reservation =
        context.reserve(&release.directory, reservation, limits.min_free_bytes, name)?;
    let (partial, file) = release.create_partial_file().map_err(internal)?;
    let mut writer = tokio::fs::File::from_std(file);
    let mut bytes = 0_u64;
    let mut hash = Sha256::new();
    loop {
        let chunk = tokio::time::timeout(limits.idle_timeout, response.chunk())
            .await
            .map_err(|_| bad_gateway(format!("fetching {name}: idle timeout")))?
            .map_err(|error| bad_gateway(format!("fetching {name}: {error}")))?;
        let Some(chunk) = chunk else { break };
        let chunk_bytes = u64::try_from(chunk.len()).unwrap_or(u64::MAX);
        bytes = bytes
            .checked_add(chunk_bytes)
            .filter(|total| *total <= max_bytes)
            .ok_or_else(|| {
                bad_gateway(format!(
                    "fetching {name}: body exceeds the {max_bytes}-byte limit"
                ))
            })?;
        context.count(chunk_bytes, limits.max_release_bytes, name)?;
        hash.update(&chunk);
        let _write = context.write_lock.lock().await;
        context.check_free(
            &release.directory,
            limits.min_free_bytes.saturating_add(chunk_bytes),
            name,
        )?;
        writer.write_all(&chunk).await.map_err(internal)?;
    }
    if let Some(declared) = declared
        && bytes != declared
    {
        return Err(bad_gateway(format!(
            "fetching {name}: received {bytes} of {declared} declared bytes"
        )));
    }
    writer.flush().await.map_err(internal)?;
    writer.sync_all().await.map_err(internal)?;
    let file = writer.into_std().await;
    Ok(StagedDownload {
        partial,
        file,
        hash: data_encoding::HEXLOWER.encode(&hash.finalize()),
        size: bytes,
    })
}

fn release_url(url: &str) -> Result<reqwest::Url, ApiError> {
    let mut url =
        reqwest::Url::parse(url).map_err(|error| bad_gateway(format!("release URL: {error}")))?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err(bad_gateway("release URL must use http or https"));
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(bad_gateway("release URL must not contain credentials"));
    }
    if url.fragment().is_some() {
        return Err(bad_gateway("release URL must not contain a fragment"));
    }
    url.set_query(None);
    if !url.path().ends_with('/') {
        let path = format!("{}/", url.path());
        url.set_path(&path);
    }
    Ok(url)
}

fn release_client(limits: &DownloadLimits) -> Result<reqwest::Client, ApiError> {
    release_client_builder(limits)
        .build()
        .map_err(|error| internal(format!("release HTTP client: {error}")))
}

fn release_client_builder(limits: &DownloadLimits) -> reqwest::ClientBuilder {
    reqwest::Client::builder()
        .no_proxy()
        .no_gzip()
        .no_brotli()
        .no_deflate()
        .no_zstd()
        .retry(reqwest::retry::never())
        .redirect(reqwest::redirect::Policy::none())
        .referer(false)
        .connect_timeout(limits.connect_timeout)
        // Keep parser caps finite but above every configurable product limit.
        // check_response_headers applies the exact configured limits.
        .http1_max_headers(128)
        .http2_max_header_list_size((64 << 10) + (128 * 32))
        .pool_max_idle_per_host(limits.max_concurrent)
}

fn is_release_redirect(status: StatusCode) -> bool {
    matches!(
        status,
        StatusCode::MOVED_PERMANENTLY
            | StatusCode::FOUND
            | StatusCode::SEE_OTHER
            | StatusCode::TEMPORARY_REDIRECT
            | StatusCode::PERMANENT_REDIRECT
    )
}

fn same_origin(base: &reqwest::Url, next: &reqwest::Url) -> bool {
    next.username().is_empty()
        && next.password().is_none()
        && matches!(next.scheme(), "http" | "https")
        && next.scheme() == base.scheme()
        && next.host_str() == base.host_str()
        && next.port_or_known_default() == base.port_or_known_default()
}

fn single_header<'a>(
    response: &'a reqwest::Response,
    header: header::HeaderName,
    name: &str,
    display: &str,
) -> Result<Option<&'a header::HeaderValue>, ApiError> {
    let mut values = response.headers().get_all(header).iter();
    let value = values.next();
    if values.next().is_some() {
        return Err(bad_gateway(format!(
            "fetching {name}: response has duplicate {display} headers"
        )));
    }
    Ok(value)
}

fn check_response_headers(
    response: &reqwest::Response,
    limits: &DownloadLimits,
    name: &str,
) -> Result<Option<u64>, ApiError> {
    if !matches!(
        response.version(),
        Version::HTTP_10 | Version::HTTP_11 | Version::HTTP_2
    ) {
        return Err(bad_gateway(format!(
            "fetching {name}: unsupported HTTP response version"
        )));
    }
    if response.headers().iter().count() > limits.max_headers {
        return Err(bad_gateway(format!("fetching {name}: too many headers")));
    }
    let bytes = response
        .headers()
        .iter()
        .try_fold(0_usize, |total, (key, value)| {
            total
                .checked_add(key.as_str().len())?
                .checked_add(value.as_bytes().len())
        });
    if bytes.is_none_or(|bytes| bytes > limits.max_header_bytes) {
        return Err(bad_gateway(format!(
            "fetching {name}: response headers exceed the {}-byte limit",
            limits.max_header_bytes
        )));
    }
    let content_length = single_header(response, header::CONTENT_LENGTH, name, "Content-Length")?;
    let transfer_encoding = single_header(
        response,
        header::TRANSFER_ENCODING,
        name,
        "Transfer-Encoding",
    )?;
    if content_length.is_some() && transfer_encoding.is_some() {
        return Err(bad_gateway(format!(
            "fetching {name}: response has both Content-Length and Transfer-Encoding"
        )));
    }
    if let Some(value) = transfer_encoding {
        let encoding = value.to_str().map_err(|_| {
            bad_gateway(format!(
                "fetching {name}: Transfer-Encoding is not valid UTF-8"
            ))
        })?;
        if response.version() != Version::HTTP_11 || !encoding.eq_ignore_ascii_case("chunked") {
            return Err(bad_gateway(format!(
                "fetching {name}: unsupported Transfer-Encoding"
            )));
        }
    }
    if response.headers().contains_key(header::CONTENT_ENCODING) {
        return Err(bad_gateway(format!(
            "fetching {name}: unsupported Content-Encoding"
        )));
    }
    content_length
        .map(|value| {
            let bytes = value.as_bytes();
            if bytes.is_empty() || !bytes.iter().all(u8::is_ascii_digit) {
                return Err(bad_gateway(format!(
                    "fetching {name}: invalid Content-Length"
                )));
            }
            value
                .to_str()
                .ok()
                .and_then(|value| value.parse::<u64>().ok())
                .ok_or_else(|| bad_gateway(format!("fetching {name}: invalid Content-Length")))
        })
        .transpose()
}

/// Write the checked release with systemd-sysupdate.
async fn write(
    layout: &Layout,
    release: ReleaseDirectory,
    verified: VerifiedRelease,
    limits: &DownloadLimits,
    disk: &Path,
    version: &str,
    deadline: UpgradeDeadline,
) -> (Result<(), ApiError>, anyhow::Result<()>) {
    let sysupdate = layout.sysupdate.clone();
    let definitions = layout.run_dir.join("sysupdate.d");
    let downloads = layout.downloads.clone();
    let disk = disk.to_owned();
    let version = version.to_owned();
    let limits = *limits;
    let cancelled = Arc::new(AtomicBool::new(false));
    let _cancel_on_drop = CancelUpgradeOnDrop(Arc::clone(&cancelled));
    let (mut sender, receiver) = tokio::sync::oneshot::channel();
    tokio::spawn(async move {
        let release = Arc::new(release);
        let verified = Arc::new(verified);
        let staging_release = Arc::clone(&release);
        let staging_verified = Arc::clone(&verified);
        let staging_cancelled = Arc::clone(&cancelled);
        let staging = tokio::task::spawn_blocking(move || {
            let control = StagingControl {
                deadline,
                cancelled: staging_cancelled,
                #[cfg(test)]
                hook: None,
            };
            StagedRelease::create(
                &downloads,
                &staging_release,
                &staging_verified,
                &limits,
                &control,
            )
        })
        .await;
        let staged = match staging {
            Ok(result) => result,
            Err(error) => Err(anyhow::anyhow!("staging worker failed: {error}")),
        };
        let written = match staged {
            Ok(staged) => {
                let result = run_sysupdate(
                    &sysupdate,
                    &definitions,
                    &staged,
                    &disk,
                    &version,
                    &mut sender,
                    deadline,
                )
                .await;
                let cleanup = staged.cleanup();
                result.and_then(|()| cleanup.map_err(internal))
            }
            Err(_) if deadline.expired() => Err(bad_gateway(
                "upgrade exceeded its total time limit while staging",
            )),
            Err(error) => Err(internal(format!("staging the verified release: {error:#}"))),
        };
        let cleaned = Arc::try_unwrap(release)
            .map_err(|_| anyhow::anyhow!("staging worker kept the release directory open"))
            .and_then(ReleaseDirectory::cleanup);
        let _ = sender.send((written, cleaned));
    });
    receiver.await.unwrap_or_else(|_| {
        (
            Err(internal("the sysupdate supervisor stopped unexpectedly")),
            Err(anyhow::anyhow!("release cleanup result was lost")),
        )
    })
}

async fn run_sysupdate(
    sysupdate: &Path,
    definitions: &Path,
    release: &StagedRelease,
    disk: &Path,
    version: &str,
    completion: &mut tokio::sync::oneshot::Sender<(Result<(), ApiError>, anyhow::Result<()>)>,
    deadline: UpgradeDeadline,
) -> Result<(), ApiError> {
    use rustix::process::{Pid, Signal};

    verify_private_directory(&release.root, 0o500, "locked sysupdate staging root")
        .map_err(internal)?;
    write_transfers(definitions, &release.path, disk).map_err(internal)?;
    if completion.is_closed() {
        return Err(internal("systemd-sysupdate was cancelled before spawn"));
    }
    if deadline.expired() {
        return Err(bad_gateway(
            "upgrade exceeded its total time limit before systemd-sysupdate",
        ));
    }
    let mut child = Command::new(sysupdate)
        .arg(format!("--definitions={}", definitions.display()))
        .args(["update", version])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true)
        .process_group(0)
        .spawn()
        .map_err(|e| {
            ApiError::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("systemd-sysupdate: {e}"),
            )
        })?;
    let pid = child
        .id()
        .and_then(|pid| Pid::from_raw(pid as i32))
        .ok_or_else(|| internal("systemd-sysupdate has no process id"))?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| internal("systemd-sysupdate has no stdout pipe"))?;
    let stderr = child
        .stderr
        .take()
        .ok_or_else(|| internal("systemd-sysupdate has no stderr pipe"))?;
    let stdout = tokio::spawn(read_output_tail(stdout));
    let stderr = tokio::spawn(read_output_tail(stderr));
    enum SysupdateWait {
        Exited(io::Result<std::process::ExitStatus>),
        Cancelled,
        Deadline,
    }
    let outcome = tokio::select! {
        status = child.wait() => SysupdateWait::Exited(status),
        () = completion.closed() => SysupdateWait::Cancelled,
        () = tokio::time::sleep_until(deadline.0) => SysupdateWait::Deadline,
    };
    let status = match outcome {
        SysupdateWait::Exited(status) => status.map_err(internal)?,
        SysupdateWait::Cancelled => {
            terminate_and_reap(&mut child, pid)
                .await
                .map_err(internal)?;
            finish_output_tail(stdout).await.map_err(internal)?;
            finish_output_tail(stderr).await.map_err(internal)?;
            return Err(internal("systemd-sysupdate was cancelled"));
        }
        SysupdateWait::Deadline => {
            terminate_and_reap(&mut child, pid)
                .await
                .map_err(internal)?;
            finish_output_tail(stdout).await.map_err(internal)?;
            finish_output_tail(stderr).await.map_err(internal)?;
            return Err(bad_gateway(
                "upgrade exceeded its total time limit in systemd-sysupdate",
            ));
        }
    };
    if rustix::process::test_kill_process_group(pid).is_ok() {
        let _ = rustix::process::kill_process_group(pid, Signal::KILL);
        wait_for_process_group(pid).await.map_err(internal)?;
        finish_output_tail(stdout).await.map_err(internal)?;
        finish_output_tail(stderr).await.map_err(internal)?;
        return Err(internal("systemd-sysupdate left a helper running"));
    }
    let _stdout = finish_output_tail(stdout).await.map_err(internal)?;
    let stderr = finish_output_tail(stderr).await.map_err(internal)?;
    if !status.success() {
        return Err(ApiError::new(
            StatusCode::BAD_GATEWAY,
            format!(
                "systemd-sysupdate: {}",
                String::from_utf8_lossy(&stderr).trim()
            ),
        ));
    }
    Ok(())
}

async fn terminate_and_reap(
    child: &mut tokio::process::Child,
    pid: rustix::process::Pid,
) -> anyhow::Result<()> {
    use rustix::process::Signal;

    let _ = rustix::process::kill_process_group(pid, Signal::TERM);
    let graceful = async {
        child
            .wait()
            .await
            .context("waiting for systemd-sysupdate")?;
        wait_for_process_group(pid).await
    };
    if tokio::time::timeout(Duration::from_secs(5), graceful)
        .await
        .is_ok_and(|result| result.is_ok())
    {
        return Ok(());
    }

    let _ = rustix::process::kill_process_group(pid, Signal::KILL);
    child
        .wait()
        .await
        .context("reaping systemd-sysupdate after SIGKILL")?;
    wait_for_process_group(pid).await
}

async fn read_output_tail(mut reader: impl AsyncRead + Unpin) -> io::Result<Vec<u8>> {
    let mut tail = VecDeque::with_capacity(SYSUPDATE_OUTPUT_TAIL_BYTES);
    let mut buffer = [0_u8; 8192];
    loop {
        let read = reader.read(&mut buffer).await?;
        if read == 0 {
            break;
        }
        let bytes = &buffer[..read];
        if bytes.len() >= SYSUPDATE_OUTPUT_TAIL_BYTES {
            tail.clear();
            tail.extend(&bytes[bytes.len() - SYSUPDATE_OUTPUT_TAIL_BYTES..]);
            continue;
        }
        let excess = tail
            .len()
            .saturating_add(bytes.len())
            .saturating_sub(SYSUPDATE_OUTPUT_TAIL_BYTES);
        tail.drain(..excess);
        tail.extend(bytes);
    }
    Ok(tail.into())
}

async fn finish_output_tail(
    mut task: tokio::task::JoinHandle<io::Result<Vec<u8>>>,
) -> anyhow::Result<Vec<u8>> {
    tokio::select! {
        result = &mut task => result.context("joining a systemd-sysupdate output reader")?.map_err(Into::into),
        () = tokio::time::sleep(Duration::from_secs(1)) => {
            task.abort();
            let _ = task.await;
            anyhow::bail!("systemd-sysupdate output pipe remained open after process cleanup")
        }
    }
}

async fn wait_for_process_group(pid: rustix::process::Pid) -> anyhow::Result<()> {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        match rustix::process::test_kill_process_group(pid) {
            Err(error) if error == rustix::io::Errno::SRCH => return Ok(()),
            Ok(()) | Err(_) if tokio::time::Instant::now() < deadline => {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            Ok(()) => anyhow::bail!("systemd-sysupdate process group {pid} did not exit"),
            Err(error) => {
                return Err(error).context("checking the systemd-sysupdate process group");
            }
        }
    }
}

fn internal(e: impl std::fmt::Display) -> ApiError {
    ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, e.to_string())
}

fn bad_gateway(e: impl std::fmt::Display) -> ApiError {
    ApiError::new(StatusCode::BAD_GATEWAY, e.to_string())
}

fn insufficient_storage(e: impl std::fmt::Display) -> ApiError {
    ApiError::new(StatusCode::INSUFFICIENT_STORAGE, e.to_string())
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
        dir.join("15-verity.transfer"),
        format!(
            "[Transfer]\nProtectVersion=%A\n\n\
             [Source]\nType=regular-file\nPath={release}\nMatchPattern=anastro_@v_@u.verity.raw\n\n\
             [Target]\nType=partition\nPath={}\nMatchPattern=anastro_@v_verity\n\
             MatchPartitionType=usr-verity\nReadOnly=1\nInstancesMax=2\n",
            disk.display()
        ),
    )?;
    std::fs::write(
        dir.join("20-store.transfer"),
        format!(
            "[Transfer]\nProtectVersion=%A\n\n\
             [Source]\nType=regular-file\nPath={release}\nMatchPattern=anastro_@v_@u.store.raw\n\n\
             [Target]\nType=partition\nPath={}\nMatchPattern=anastro_@v\n\
             MatchPartitionType=usr\nReadOnly=1\nInstancesMax=2\n",
            disk.display()
        ),
    )?;
    Ok(())
}

#[cfg(test)]
struct SecureTestDirectory {
    parent: OwnedFd,
    directory: OwnedFd,
    path: PathBuf,
    name: String,
    live: bool,
}

#[cfg(test)]
impl SecureTestDirectory {
    fn create() -> anyhow::Result<Self> {
        use rustix::fs::{Mode, OFlags};

        let parent_path = std::env::current_dir().context("finding the test working directory")?;
        let parent = open_secure_directory(&parent_path)
            .context("the test working directory must have secure ancestors")?;
        for _ in 0..16 {
            let name = format!(".anastro-secure-test-{}", uuid::Uuid::new_v4());
            match rustix::fs::mkdirat(&parent, name.as_str(), Mode::from(0o700)) {
                Ok(()) => {
                    let directory = rustix::fs::openat(
                        &parent,
                        name.as_str(),
                        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                        Mode::empty(),
                    )?;
                    refuse_mount(&parent, &name, &directory)?;
                    same_directory_entry(&parent, &name, &directory)?;
                    verify_private_directory(&directory, 0o700, "secure test ancestor")?;
                    let path = parent_path.join(&name);
                    open_secure_directory(&path)
                        .context("validating every secure test ancestor")?;
                    return Ok(Self {
                        parent,
                        directory,
                        path,
                        name,
                        live: true,
                    });
                }
                Err(error) if error == rustix::io::Errno::EXIST => continue,
                Err(error) => return Err(error).context("creating a secure test ancestor"),
            }
        }
        anyhow::bail!("could not allocate a secure test ancestor")
    }

    fn path(&self) -> &Path {
        &self.path
    }

    fn create_directory(&self, name: &str) -> anyhow::Result<OwnedFd> {
        use rustix::fs::{Mode, OFlags};

        anyhow::ensure!(
            Path::new(name).components().count() == 1
                && matches!(
                    Path::new(name).components().next(),
                    Some(Component::Normal(_))
                ),
            "secure test child must be a single normal path component"
        );
        rustix::fs::mkdirat(&self.directory, name, Mode::from(0o700))?;
        let child = rustix::fs::openat(
            &self.directory,
            name,
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
        )?;
        rustix::fs::fchmod(&child, Mode::from(0o700))?;
        refuse_mount(&self.directory, name, &child)?;
        same_directory_entry(&self.directory, name, &child)?;
        verify_private_directory(&child, 0o700, "secure test child")?;
        Ok(child)
    }

    fn cleanup(mut self) -> anyhow::Result<()> {
        let result = self.remove();
        if result.is_ok() {
            self.live = false;
        }
        result
    }

    fn remove(&mut self) -> anyhow::Result<()> {
        use rustix::fs::AtFlags;

        same_directory_entry(&self.parent, &self.name, &self.directory)?;
        remove_secure_test_contents(&self.directory)?;
        same_directory_entry(&self.parent, &self.name, &self.directory)?;
        rustix::fs::unlinkat(&self.parent, self.name.as_str(), AtFlags::REMOVEDIR)?;
        Ok(())
    }
}

#[cfg(test)]
impl Drop for SecureTestDirectory {
    fn drop(&mut self) {
        if self.live {
            let _ = self.remove();
        }
    }
}

#[cfg(test)]
fn remove_secure_test_contents(directory: &OwnedFd) -> anyhow::Result<()> {
    use rustix::fs::{AtFlags, FileType, Mode, OFlags};

    let stat = rustix::fs::fstat(directory)?;
    anyhow::ensure!(
        FileType::from_raw_mode(stat.st_mode) == FileType::Directory,
        "secure test cleanup target is not a directory"
    );
    anyhow::ensure!(
        owner_is_trusted(stat.st_uid),
        "secure test cleanup target has an untrusted owner"
    );
    rustix::fs::fchmod(directory, Mode::from(0o700))?;
    for entry in rustix::fs::Dir::read_from(directory)? {
        let entry = entry?;
        let name = entry.file_name();
        if name.to_bytes() == b"." || name.to_bytes() == b".." {
            continue;
        }
        let stat = rustix::fs::statat(directory, name, AtFlags::SYMLINK_NOFOLLOW)?;
        if FileType::from_raw_mode(stat.st_mode) == FileType::Directory {
            let text = name
                .to_str()
                .context("secure test entry name is not UTF-8")?;
            let child = rustix::fs::openat(
                directory,
                name,
                OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                Mode::empty(),
            )?;
            refuse_mount(directory, text, &child)?;
            same_directory_entry(directory, text, &child)?;
            remove_secure_test_contents(&child)?;
            same_directory_entry(directory, text, &child)?;
            rustix::fs::unlinkat(directory, name, AtFlags::REMOVEDIR)?;
        } else {
            rustix::fs::unlinkat(directory, name, AtFlags::empty())?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::io::Write as _;
    use std::os::unix::fs::{PermissionsExt as _, symlink};

    use super::*;

    const UUID: &str = "01234567-89ab-cdef-0123-456789abcdef";

    fn version() -> ReleaseVersion {
        ReleaseVersion::parse("1.2.3-rc.1+build.7").unwrap()
    }

    fn artifact(version: &ReleaseVersion, kind: &str) -> String {
        format!("anastro_{}_{UUID}.{kind}.raw", version.as_str())
    }

    fn temp_root(temp: &tempfile::TempDir) -> PathBuf {
        temp.path().canonicalize().unwrap()
    }

    fn write_artifacts(release: &ReleaseDirectory) {
        for name in [
            format!("anastro_{}.efi", release.version.as_str()),
            artifact(&release.version, "store"),
            artifact(&release.version, "verity"),
        ] {
            release
                .create_file(&name)
                .unwrap()
                .write_all(b"release")
                .unwrap();
        }
    }

    fn verified_artifacts(release: &ReleaseDirectory) -> VerifiedRelease {
        VerifiedRelease {
            artifacts: [
                format!("anastro_{}.efi", release.version.as_str()),
                artifact(&release.version, "store"),
                artifact(&release.version, "verity"),
            ]
            .into_iter()
            .map(|name| VerifiedArtifact {
                name,
                hash: data_encoding::HEXLOWER.encode(&Sha256::digest(b"release")),
                max_bytes: 1024,
            })
            .collect(),
        }
    }

    fn staging_limits() -> DownloadLimits {
        DownloadLimits {
            max_artifact_bytes: 1024,
            max_release_bytes: 4096,
            max_manifest_bytes: 1024,
            min_free_bytes: 1,
            connect_timeout: Duration::from_secs(1),
            first_byte_timeout: Duration::from_secs(1),
            idle_timeout: Duration::from_secs(1),
            total_timeout: Duration::from_secs(1),
            max_redirects: 0,
            max_concurrent: 1,
            max_headers: 16,
            max_header_bytes: 1024,
        }
    }

    fn staging_control() -> StagingControl {
        StagingControl {
            deadline: UpgradeDeadline::after(Duration::from_secs(30)),
            cancelled: Arc::new(AtomicBool::new(false)),
            hook: None,
        }
    }

    fn upgrade_layout(root: &Path, sysupdate: &Path) -> Layout {
        Layout {
            run_dir: root.join("run"),
            agents_token: "test-token".into(),
            secrets_dir: root.join("secrets"),
            postgres_bin: root.join("postgres/bin"),
            postgres_majors: std::collections::BTreeMap::new(),
            postgres_conf: root.join("postgresql.conf"),
            postgres_state: root.join("postgres-state.json"),
            post_bootstrap: root.join("post-bootstrap"),
            walg: root.join("walg"),
            sysupdate: sysupdate.to_owned(),
            downloads: root.join("downloads"),
            release_floor: root.join("release-floor.json"),
            restore_hold: root.join("restore-hold"),
            unit_dir: root.join("units"),
            network_dir: root.join("network"),
            apid_control: root.join("apid-control"),
            meminfo: root.join("meminfo"),
            dwfsd: false,
            egress: false,
            patroni_watchdog: false,
        }
    }

    fn staging_hook(
        force_copy: bool,
        copy_delay: Duration,
        hash_delay: Duration,
    ) -> Arc<StagingTestHook> {
        Arc::new(StagingTestHook {
            force_copy,
            copy_delay,
            hash_delay,
            copy_started: AtomicBool::new(false),
            hash_started: AtomicBool::new(false),
        })
    }

    async fn wait_for_staging_phase(started: &AtomicBool) {
        tokio::time::timeout(Duration::from_secs(2), async {
            while !started.load(Ordering::Acquire) {
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        })
        .await
        .expect("staging worker did not reach the injected slow phase");
    }

    fn security_at(epoch: u64, generation: u64, uki_sha256: &str) -> ReleaseSecurity {
        ReleaseSecurity {
            format: 3,
            version: "candidate".into(),
            secure_boot: true,
            pcrs: vec![7, 11],
            epoch,
            generation,
            policy_refs: (1..=epoch)
                .map(|value| format!("anastro-epoch-{value}"))
                .collect(),
            uki: "anastro_candidate.efi".into(),
            uki_sha256: uki_sha256.into(),
            architecture: "x86_64".into(),
            secure_boot_certificate_sha256: "1".repeat(64),
            pcr_public_key_sha256: "2".repeat(64),
        }
    }

    fn order(epoch: u64, generation: u64) -> ReleaseOrder {
        ReleaseOrder { epoch, generation }
    }

    #[test]
    fn admission_enforces_lexicographic_epoch_and_generation() {
        let floor = AdmissionFloor::for_test(order(4, 9), Some(order(4, 12)));
        assert!(
            floor
                .check(&security_at(3, MAX_RELEASE_GENERATION, &"a".repeat(64)))
                .unwrap_err()
                .contains("is older than")
        );
        assert!(
            floor
                .check(&security_at(4, 11, &"b".repeat(64)))
                .unwrap_err()
                .contains("is older than")
        );
        assert!(
            floor
                .check(&security_at(4, 12, &"c".repeat(64)))
                .unwrap_err()
                .contains("replay")
        );
        floor.check(&security_at(4, 13, &"d".repeat(64))).unwrap();
        // A higher epoch resets generation because ordering is (epoch, generation).
        floor.check(&security_at(5, 1, &"e".repeat(64))).unwrap();
    }

    #[test]
    fn equal_generation_with_different_artifacts_is_still_a_replay() {
        let floor = AdmissionFloor::for_test(order(2, 7), None);
        let first = security_at(2, 7, &"a".repeat(64));
        let different = security_at(2, 7, &"b".repeat(64));
        assert!(floor.check(&first).is_err());
        assert!(floor.check(&different).is_err());
    }

    fn blessing_fixture(
        root: &SecureTestDirectory,
        version: &str,
        epoch: u64,
        generation: u64,
        uki: &[u8],
    ) -> (PathBuf, PathBuf, PathBuf) {
        let current = root.path().join("production-image");
        let metadata = CurrentReleaseSecurity {
            format: 1,
            version: version.into(),
            epoch,
            generation,
        };
        write_test_file(
            &root.directory,
            "production-image",
            &serde_json::to_vec(&metadata).unwrap(),
        );
        let booted_name = format!("anastro_{version}.efi");
        let booted = root.path().join(&booted_name);
        write_test_file(&root.directory, &booted_name, uki);
        let floor = root.path().join(RELEASE_FLOOR_FILE);
        (current, floor, booted)
    }

    fn write_test_file(parent: &OwnedFd, name: &str, contents: &[u8]) {
        use rustix::fs::{Mode, OFlags};

        let file = rustix::fs::openat(
            parent,
            name,
            OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::from(0o600),
        )
        .unwrap();
        rustix::fs::fchmod(&file, Mode::from(0o600)).unwrap();
        std::fs::File::from(file).write_all(contents).unwrap();
    }

    fn write_floor(parent: &OwnedFd, floor: &BlessedReleaseFloor) {
        write_test_file(
            parent,
            RELEASE_FLOOR_FILE,
            &serde_json::to_vec(floor).unwrap(),
        );
    }

    #[test]
    fn blessing_is_atomic_durable_and_idempotent_after_a_crash_boundary() {
        let root = SecureTestDirectory::create().unwrap();
        let (current, floor, booted) = blessing_fixture(&root, "2", 3, 8, b"booted-uki");

        // Download, staging, reboot request, or a crash before blessing never creates the floor.
        assert!(read_blessed_release_floor(&floor).unwrap().is_none());
        bless_release(&current, &floor, &booted).unwrap();
        let first = std::fs::read(&floor).unwrap();
        assert_eq!(
            std::fs::metadata(&floor).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert!(std::fs::read_dir(root.path()).unwrap().all(|entry| {
            !entry
                .unwrap()
                .file_name()
                .to_string_lossy()
                .ends_with(".partial")
        }));

        // A crash after systemd blessed the boot is retried on the next boot.
        bless_release(&current, &floor, &booted).unwrap();
        assert_eq!(std::fs::read(&floor).unwrap(), first);
        root.cleanup().unwrap();
    }

    #[test]
    fn retry_syncs_a_visible_equal_floor_after_post_rename_sync_failure() {
        use rustix::fs::FlockOperation;

        let root = SecureTestDirectory::create().unwrap();
        let (current, floor, booted) = blessing_fixture(&root, "2", 3, 8, b"booted-uki");
        let attempts = Cell::new(0);
        let failures_remaining = Cell::new(1);
        let mut sync_parent = |directory: &OwnedFd| {
            attempts.set(attempts.get() + 1);

            // The exclusive lock must cover the durability proof on both the
            // publishing attempt and the equal-floor retry.
            let contender = open_release_floor_parent(&floor).unwrap();
            assert!(
                rustix::fs::flock(&contender, FlockOperation::NonBlockingLockExclusive).is_err()
            );

            if failures_remaining.get() > 0 {
                failures_remaining.set(failures_remaining.get() - 1);
                Err(io::Error::from_raw_os_error(
                    rustix::io::Errno::IO.raw_os_error(),
                ))
            } else {
                sync_directory(directory)
            }
        };

        let error =
            bless_release_inner(&current, &floor, &booted, false, &mut sync_parent).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("syncing release floor directory"),
            "{error:#}"
        );
        assert_eq!(attempts.get(), 1);
        let visible = read_blessed_release_floor(&floor).unwrap().unwrap();
        assert_eq!(visible.order(), order(3, 8));

        // This models reopening after the failed call or a crash. The visible
        // equal floor is not success until the parent directory sync succeeds.
        bless_release_inner(&current, &floor, &booted, false, &mut sync_parent).unwrap();
        assert_eq!(attempts.get(), 2);
        root.cleanup().unwrap();
    }

    #[test]
    fn repeated_equal_floor_sync_failures_remain_errors() {
        let root = SecureTestDirectory::create().unwrap();
        let (current, floor, booted) = blessing_fixture(&root, "2", 3, 8, b"booted-uki");
        let attempts = Cell::new(0);
        let failures_remaining = Cell::new(2);
        let mut sync_parent = |directory: &OwnedFd| {
            attempts.set(attempts.get() + 1);
            if failures_remaining.get() > 0 {
                failures_remaining.set(failures_remaining.get() - 1);
                Err(io::Error::from_raw_os_error(
                    rustix::io::Errno::IO.raw_os_error(),
                ))
            } else {
                sync_directory(directory)
            }
        };

        for expected_attempts in 1..=2 {
            let error = bless_release_inner(&current, &floor, &booted, false, &mut sync_parent)
                .unwrap_err();
            assert!(
                error
                    .to_string()
                    .contains("syncing release floor directory"),
                "{error:#}"
            );
            assert_eq!(attempts.get(), expected_attempts);
            assert!(read_blessed_release_floor(&floor).unwrap().is_some());
        }

        bless_release_inner(&current, &floor, &booted, false, &mut sync_parent).unwrap();
        assert_eq!(attempts.get(), 3);
        root.cleanup().unwrap();
    }

    #[test]
    fn conflicting_equal_floor_fails_before_directory_sync() {
        let root = SecureTestDirectory::create().unwrap();
        let (current, floor, booted) = blessing_fixture(&root, "2", 3, 8, b"booted-uki");
        let conflicting = BlessedReleaseFloor {
            format: 1,
            version: "different".into(),
            epoch: 3,
            generation: 8,
            uki_sha256: "f".repeat(64),
        };
        write_floor(&root.directory, &conflicting);
        let attempts = Cell::new(0);
        let mut sync_parent = |_directory: &OwnedFd| {
            attempts.set(attempts.get() + 1);
            Ok(())
        };

        let error =
            bless_release_inner(&current, &floor, &booted, false, &mut sync_parent).unwrap_err();
        assert!(error.to_string().contains("different boot artifacts"));
        assert_eq!(attempts.get(), 0);
        root.cleanup().unwrap();
    }

    #[test]
    fn floor_symlinks_and_torn_state_fail_closed() {
        let root = SecureTestDirectory::create().unwrap();
        let (current, floor, booted) = blessing_fixture(&root, "2", 2, 2, b"uki");
        let outside = root.path().join("outside");
        write_test_file(&root.directory, "outside", b"keep");
        symlink(&outside, &floor).unwrap();
        assert!(bless_release(&current, &floor, &booted).is_err());
        assert_eq!(std::fs::read(&outside).unwrap(), b"keep");

        std::fs::remove_file(&floor).unwrap();
        write_test_file(
            &root.directory,
            RELEASE_FLOOR_FILE,
            br#"{"format":1,"version":"2""#,
        );
        assert!(read_blessed_release_floor(&floor).is_err());
        assert!(bless_release(&current, &floor, &booted).is_err());
        root.cleanup().unwrap();
    }

    #[test]
    fn disk_full_before_publish_preserves_the_previous_floor() {
        let root = SecureTestDirectory::create().unwrap();
        let (current, floor, booted) = blessing_fixture(&root, "2", 2, 3, b"new-uki");
        let previous = BlessedReleaseFloor {
            format: 1,
            version: "1".into(),
            epoch: 2,
            generation: 2,
            uki_sha256: "a".repeat(64),
        };
        write_floor(&root.directory, &previous);
        let before = std::fs::read(&floor).unwrap();

        let mut sync_parent = sync_directory;
        let error =
            bless_release_inner(&current, &floor, &booted, true, &mut sync_parent).unwrap_err();
        assert_eq!(
            error
                .root_cause()
                .downcast_ref::<io::Error>()
                .unwrap()
                .raw_os_error(),
            Some(rustix::io::Errno::NOSPC.raw_os_error())
        );
        assert_eq!(std::fs::read(&floor).unwrap(), before);
        assert!(std::fs::read_dir(root.path()).unwrap().all(|entry| {
            !entry
                .unwrap()
                .file_name()
                .to_string_lossy()
                .ends_with(".partial")
        }));
        root.cleanup().unwrap();
    }

    #[test]
    fn open_floor_descriptor_survives_parent_path_replacement() {
        let root = SecureTestDirectory::create().unwrap();
        let state = root.path().join("state");
        let state_directory = root.create_directory("state").unwrap();
        let original = BlessedReleaseFloor {
            format: 1,
            version: "2".into(),
            epoch: 2,
            generation: 4,
            uki_sha256: "a".repeat(64),
        };
        write_floor(&state_directory, &original);
        let directory = open_secure_directory(&state).unwrap();

        let moved = root.path().join("state-moved");
        rustix::fs::renameat(&root.directory, "state", &root.directory, "state-moved").unwrap();
        let replacement_directory = root.create_directory("state").unwrap();
        let replacement = BlessedReleaseFloor {
            generation: 1,
            uki_sha256: "b".repeat(64),
            ..original.clone()
        };
        write_floor(&replacement_directory, &replacement);

        let read = read_blessed_release_floor_at(&directory).unwrap().unwrap();
        assert_eq!(read.generation, 4);
        assert_eq!(read.uki_sha256, "a".repeat(64));
        assert!(moved.is_dir());
        root.cleanup().unwrap();
    }

    #[test]
    fn stale_boot_cannot_bless_over_a_newer_floor() {
        let root = SecureTestDirectory::create().unwrap();
        let (current, floor, booted) = blessing_fixture(&root, "old", 1, 2, b"old-uki");
        let newer = BlessedReleaseFloor {
            format: 1,
            version: "new".into(),
            epoch: 1,
            generation: 9,
            uki_sha256: "f".repeat(64),
        };
        write_floor(&root.directory, &newer);
        let before = std::fs::read(&floor).unwrap();

        let error = bless_release(&current, &floor, &booted).unwrap_err();
        assert!(error.to_string().contains("stale boot"), "{error:#}");
        assert_eq!(std::fs::read(&floor).unwrap(), before);
        root.cleanup().unwrap();
    }

    #[test]
    fn concurrent_blessing_writers_do_not_lose_or_corrupt_the_floor() {
        let root = SecureTestDirectory::create().unwrap();
        let (current, floor, booted) = blessing_fixture(&root, "4", 2, 10, b"same-uki");
        let barrier = Arc::new(std::sync::Barrier::new(3));
        let mut writers = Vec::new();
        for _ in 0..2 {
            let current = current.clone();
            let floor = floor.clone();
            let booted = booted.clone();
            let barrier = Arc::clone(&barrier);
            writers.push(std::thread::spawn(move || {
                barrier.wait();
                bless_release(&current, &floor, &booted)
            }));
        }
        barrier.wait();
        for writer in writers {
            writer.join().unwrap().unwrap();
        }
        let floor = read_blessed_release_floor(&floor).unwrap().unwrap();
        assert_eq!(floor.order(), order(2, 10));
        assert_eq!(
            floor.uki_sha256,
            data_encoding::HEXLOWER.encode(&Sha256::digest(b"same-uki"))
        );
        root.cleanup().unwrap();
    }

    #[test]
    fn accepts_supported_release_versions() {
        for version in [
            "1",
            "2026",
            "1.2.3",
            "v1.2.3",
            "2026.11.13-rc.1",
            "1.2.3-alpha+build.7",
        ] {
            assert_eq!(ReleaseVersion::parse(version).unwrap().as_str(), version);
        }
    }

    #[test]
    fn rejects_path_and_option_shaped_release_versions() {
        for version in [
            "",
            ".",
            "..",
            "../1",
            "1/../2",
            "/var/lib/anastro",
            r"..\1",
            r"C:\release",
            "-1.2.3",
            "--version",
            "%2e%2e",
            "1%2f2",
            "1..2",
            "1.",
            ".1",
            "1 2",
            "1+build+other",
            "\u{ff0e}\u{ff0e}",
            "1\u{2215}2",
            "1\u{ff0f}2",
            "1\u{ff3c}2",
        ] {
            assert!(
                ReleaseVersion::parse(version).is_err(),
                "accepted malicious version {version:?}"
            );
        }
    }

    #[test]
    fn cleanup_removes_only_a_valid_direct_child() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp_root(&temp);
        let downloads = root.join("downloads");
        let release = ReleaseDirectory::create(&downloads, &version()).unwrap();
        let release_path = release.path();
        write_artifacts(&release);

        release.cleanup().unwrap();

        assert!(!release_path.exists());
        assert!(downloads.exists());
        assert!(root.exists());
    }

    #[test]
    fn persisted_malicious_versions_cannot_select_a_parent() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp_root(&temp);
        let downloads_path = root.join("downloads");
        let downloads = open_or_create_directory(&downloads_path).unwrap();
        let sentinel = root.join("sentinel");
        std::fs::write(&sentinel, "keep").unwrap();

        for malicious in ["..", ".", "../sentinel", "/", r"..\sentinel", "%2e%2e"] {
            assert!(cleanup_untrusted_release(&downloads, malicious).is_err());
        }

        assert_eq!(std::fs::read_to_string(sentinel).unwrap(), "keep");
        assert!(downloads_path.exists());
    }

    #[test]
    fn symlinked_release_child_is_refused() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp_root(&temp);
        let downloads = root.join("downloads");
        let outside = root.join("outside");
        std::fs::create_dir_all(&downloads).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        let sentinel = outside.join("sentinel");
        std::fs::write(&sentinel, "keep").unwrap();
        symlink(&outside, downloads.join("1")).unwrap();

        assert!(
            ReleaseDirectory::create(&downloads, &ReleaseVersion::parse("1").unwrap()).is_err()
        );
        assert_eq!(std::fs::read_to_string(sentinel).unwrap(), "keep");
    }

    #[test]
    fn symlinked_downloads_parent_is_refused() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp_root(&temp);
        let real = root.join("real");
        let linked = root.join("linked");
        std::fs::create_dir(&real).unwrap();
        symlink(&real, &linked).unwrap();

        assert!(ReleaseDirectory::create(&linked.join("downloads"), &version()).is_err());
        assert!(!real.join("downloads").exists());
    }

    #[test]
    fn symlinked_artifact_is_quarantined_but_never_followed() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp_root(&temp);
        let downloads = root.join("downloads");
        let release = ReleaseDirectory::create(&downloads, &version()).unwrap();
        let outside = root.join("outside");
        std::fs::write(&outside, "keep").unwrap();
        symlink(
            &outside,
            release
                .path()
                .join(format!("anastro_{}.efi", release.version.as_str())),
        )
        .unwrap();

        assert!(release.cleanup().is_err());
        assert_eq!(std::fs::read_to_string(outside).unwrap(), "keep");
        assert!(std::fs::read_dir(&downloads).unwrap().any(|entry| {
            entry
                .unwrap()
                .file_name()
                .to_string_lossy()
                .starts_with(".anastro-release-quarantine-")
        }));
    }

    #[test]
    fn swapped_release_directory_is_not_deleted() {
        let temp = tempfile::tempdir().unwrap();
        let downloads = temp_root(&temp).join("downloads");
        let release = ReleaseDirectory::create(&downloads, &version()).unwrap();
        write_artifacts(&release);
        let saved = downloads.join("saved");
        std::fs::rename(release.path(), &saved).unwrap();
        std::fs::create_dir(downloads.join(release.version.as_str())).unwrap();
        let replacement = downloads
            .join(release.version.as_str())
            .join(format!("anastro_{}.efi", release.version.as_str()));
        std::fs::write(&replacement, "replacement").unwrap();

        assert!(release.cleanup().is_err());
        assert!(saved.exists());
        assert_eq!(std::fs::read_to_string(replacement).unwrap(), "replacement");
    }

    #[test]
    fn replacing_the_downloads_path_does_not_redirect_cleanup() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp_root(&temp);
        let downloads = root.join("downloads");
        let moved = root.join("moved-downloads");
        let outside = root.join("outside");
        let release = ReleaseDirectory::create(&downloads, &version()).unwrap();
        write_artifacts(&release);
        std::fs::rename(&downloads, &moved).unwrap();
        std::fs::create_dir(&outside).unwrap();
        let sentinel = outside.join("sentinel");
        std::fs::write(&sentinel, "keep").unwrap();
        symlink(&outside, &downloads).unwrap();

        release.cleanup().unwrap();

        assert_eq!(std::fs::read_to_string(sentinel).unwrap(), "keep");
        assert!(!moved.join(version().as_str()).exists());
    }

    #[test]
    fn nested_or_unexpected_layout_is_never_recursively_removed() {
        let temp = tempfile::tempdir().unwrap();
        let downloads = temp_root(&temp).join("downloads");
        let release = ReleaseDirectory::create(&downloads, &version()).unwrap();
        let nested = release.path().join("nested");
        std::fs::create_dir(&nested).unwrap();
        std::fs::write(nested.join("sentinel"), "keep").unwrap();

        assert!(release.cleanup().is_err());
        let quarantined = std::fs::read_dir(downloads)
            .unwrap()
            .map(Result::unwrap)
            .find(|entry| {
                entry
                    .file_name()
                    .to_string_lossy()
                    .starts_with(".anastro-release-quarantine-")
            })
            .unwrap()
            .path();
        assert_eq!(
            std::fs::read_to_string(quarantined.join("nested/sentinel")).unwrap(),
            "keep"
        );
    }

    #[test]
    fn fake_sysupdate_child() {
        let Some(definitions) = std::env::var_os("ANASTRO_FAKE_SYSUPDATE_DEFINITIONS") else {
            return;
        };
        let definitions = PathBuf::from(definitions);
        let mut source = None;
        for transfer in ["10-uki.transfer", "15-verity.transfer", "20-store.transfer"] {
            let text = std::fs::read_to_string(definitions.join(transfer)).unwrap();
            let path = text
                .lines()
                .find_map(|line| line.strip_prefix("Path="))
                .unwrap();
            assert_eq!(source.get_or_insert_with(|| path.to_owned()), path);
        }

        let source = PathBuf::from(source.unwrap());
        for name in [
            format!("anastro_{}.efi", version().as_str()),
            artifact(&version(), "store"),
            artifact(&version(), "verity"),
        ] {
            assert_eq!(std::fs::read(source.join(name)).unwrap(), b"release");
        }
        std::fs::write(definitions.join("observed"), b"verified release").unwrap();
    }

    #[tokio::test]
    async fn sysupdate_reads_the_pinned_directory_after_a_path_swap() {
        let temp = SecureTestDirectory::create().unwrap();
        let root = temp.path().to_owned();
        let downloads = root.join("downloads");
        let moved = root.join("moved-downloads");
        let release = ReleaseDirectory::create(&downloads, &version()).unwrap();
        write_artifacts(&release);
        let verified = verified_artifacts(&release);
        let staged = StagedRelease::create(
            &downloads,
            &release,
            &verified,
            &staging_limits(),
            &staging_control(),
        )
        .unwrap();

        std::fs::rename(&downloads, &moved).unwrap();
        let replacement = downloads.join(version().as_str());
        std::fs::create_dir_all(&replacement).unwrap();
        for name in [
            format!("anastro_{}.efi", version().as_str()),
            artifact(&version(), "store"),
            artifact(&version(), "verity"),
        ] {
            std::fs::write(replacement.join(name), b"unverified replacement").unwrap();
        }
        let parked = root.join("parked-attacker-downloads");
        let parked_release = parked.join(version().as_str());
        std::fs::create_dir_all(&parked_release).unwrap();
        for name in [
            format!("anastro_{}.efi", version().as_str()),
            artifact(&version(), "store"),
            artifact(&version(), "verity"),
        ] {
            std::fs::write(parked_release.join(name), b"other unverified replacement").unwrap();
        }

        let helper = root.join("test-helper");
        symlink(std::env::current_exe().unwrap(), &helper).unwrap();
        let sysupdate = root.join("fake-sysupdate");
        std::fs::write(
            &sysupdate,
            "#!/bin/sh\n\
             set -eu\n\
             test \"$2\" = update\n\
             sleep 0.05\n\
             export ANASTRO_FAKE_SYSUPDATE_DEFINITIONS=\"${1#--definitions=}\"\n\
             exec \"$(dirname \"$0\")/test-helper\" --exact \
             node::upgrade::tests::fake_sysupdate_child --nocapture\n",
        )
        .unwrap();
        std::fs::set_permissions(&sysupdate, std::fs::Permissions::from_mode(0o700)).unwrap();
        let definitions = root.join("run/sysupdate.d");
        let swapping = Arc::new(std::sync::atomic::AtomicBool::new(true));
        let swap_flag = Arc::clone(&swapping);
        let swap_downloads = downloads.clone();
        let mut parked_path = parked;
        let mut scratch_path = root.join("attacker-swap-scratch");
        let swapper = std::thread::spawn(move || {
            while swap_flag.load(Ordering::Relaxed) {
                std::fs::rename(&swap_downloads, &scratch_path).unwrap();
                std::fs::rename(&parked_path, &swap_downloads).unwrap();
                std::mem::swap(&mut parked_path, &mut scratch_path);
            }
            parked_path
        });

        let (mut completion, receiver) = tokio::sync::oneshot::channel();
        run_sysupdate(
            &sysupdate,
            &definitions,
            &staged,
            Path::new("/dev/fake-disk"),
            version().as_str(),
            &mut completion,
            UpgradeDeadline::after(Duration::from_secs(30)),
        )
        .await
        .unwrap();
        drop(receiver);
        swapping.store(false, Ordering::Relaxed);
        swapper.join().unwrap();

        assert_eq!(
            std::fs::read_to_string(definitions.join("observed")).unwrap(),
            "verified release"
        );
        staged.cleanup().unwrap();
        release.cleanup().unwrap();
        temp.cleanup().unwrap();
    }

    #[tokio::test]
    async fn cancelling_sysupdate_kills_and_waits_for_its_helper_group() {
        let temp = SecureTestDirectory::create().unwrap();
        let root = temp.path().to_owned();
        let downloads = root.join("downloads");
        let release = ReleaseDirectory::create(&downloads, &version()).unwrap();
        write_artifacts(&release);
        let verified = verified_artifacts(&release);
        let staged = StagedRelease::create(
            &downloads,
            &release,
            &verified,
            &staging_limits(),
            &staging_control(),
        )
        .unwrap();
        let sysupdate = root.join("fake-sysupdate");
        std::fs::write(
            &sysupdate,
            "#!/bin/sh\n\
             set -eu\n\
             definitions=${1#--definitions=}\n\
             (sleep 1; printf escaped > \"$definitions/helper-escaped\") &\n\
             printf started > \"$definitions/started\"\n\
             wait\n",
        )
        .unwrap();
        std::fs::set_permissions(&sysupdate, std::fs::Permissions::from_mode(0o700)).unwrap();
        let definitions = root.join("run/sysupdate.d");
        let started = definitions.join("started");
        let escaped = definitions.join("helper-escaped");
        let (mut completion, receiver) = tokio::sync::oneshot::channel();
        let release_version = version();
        let error = {
            let operation = run_sysupdate(
                &sysupdate,
                &definitions,
                &staged,
                Path::new("/dev/fake-disk"),
                release_version.as_str(),
                &mut completion,
                UpgradeDeadline::after(Duration::from_secs(30)),
            );
            tokio::pin!(operation);
            loop {
                tokio::select! {
                    result = &mut operation => panic!("sysupdate exited before cancellation: {result:?}"),
                    () = tokio::time::sleep(Duration::from_millis(10)) => {
                        if started.exists() { break; }
                    }
                }
            }
            drop(receiver);
            operation.as_mut().await.unwrap_err()
        };
        assert!(error.detail.unwrap().contains("cancelled"));
        tokio::time::sleep(Duration::from_millis(1100)).await;
        assert!(!escaped.exists());
        assert!(staged.path.exists());
        staged.cleanup().unwrap();
        release.cleanup().unwrap();
        temp.cleanup().unwrap();
    }

    #[tokio::test]
    async fn upgrade_deadline_terminates_sysupdate_and_removes_staging() {
        let temp = SecureTestDirectory::create().unwrap();
        let root = temp.path().to_owned();
        let sysupdate = root.join("fake-sysupdate");
        let layout = upgrade_layout(&root, &sysupdate);
        let release = ReleaseDirectory::create(&layout.downloads, &version()).unwrap();
        let release_path = release.path();
        write_artifacts(&release);
        let verified = verified_artifacts(&release);
        std::fs::write(
            &sysupdate,
            "#!/bin/sh\n\
             set -eu\n\
             definitions=${1#--definitions=}\n\
             printf started > \"$definitions/started\"\n\
             (sleep 4; printf escaped > \"$definitions/helper-escaped\") &\n\
             wait\n",
        )
        .unwrap();
        std::fs::set_permissions(&sysupdate, std::fs::Permissions::from_mode(0o700)).unwrap();

        let (written, cleaned) = write(
            &layout,
            release,
            verified,
            &staging_limits(),
            Path::new("/dev/fake-disk"),
            version().as_str(),
            // Room for staging on a slow machine; the helper outlives it.
            UpgradeDeadline::after(Duration::from_secs(3)),
        )
        .await;

        let error = written.unwrap_err();
        assert!(
            error
                .detail
                .as_deref()
                .is_some_and(|detail| detail.contains("total time limit in systemd-sysupdate")),
            "{error:?}"
        );
        cleaned.unwrap();
        assert!(layout.run_dir.join("sysupdate.d/started").exists());
        assert!(!release_path.exists());
        let staging_root = root.join(SYSUPDATE_STAGING_ROOT);
        assert_eq!(std::fs::read_dir(staging_root).unwrap().count(), 0);
        tokio::time::sleep(Duration::from_millis(4100)).await;
        assert!(!layout.run_dir.join("sysupdate.d/helper-escaped").exists());
        temp.cleanup().unwrap();
    }

    async fn cancellation_stops_slow_staging(hash_phase: bool) {
        let temp = SecureTestDirectory::create().unwrap();
        let root = temp.path().to_owned();
        let downloads = root.join("downloads");
        let release = Arc::new(ReleaseDirectory::create(&downloads, &version()).unwrap());
        write_artifacts(&release);
        let verified = verified_artifacts(&release);
        let hook = if hash_phase {
            staging_hook(true, Duration::ZERO, Duration::from_millis(200))
        } else {
            staging_hook(true, Duration::from_millis(200), Duration::ZERO)
        };
        let cancelled = Arc::new(AtomicBool::new(false));
        let cancel_on_drop = CancelUpgradeOnDrop(Arc::clone(&cancelled));
        let worker_release = Arc::clone(&release);
        let worker_cancelled = Arc::clone(&cancelled);
        let worker_hook = Arc::clone(&hook);
        let worker = tokio::task::spawn_blocking(move || {
            let control = StagingControl {
                deadline: UpgradeDeadline::after(Duration::from_secs(30)),
                cancelled: worker_cancelled,
                hook: Some(worker_hook),
            };
            StagedRelease::create(
                &downloads,
                &worker_release,
                &verified,
                &staging_limits(),
                &control,
            )
        });

        let started = if hash_phase {
            &hook.hash_started
        } else {
            &hook.copy_started
        };
        wait_for_staging_phase(started).await;
        drop(cancel_on_drop);
        let error = match worker.await.unwrap() {
            Ok(_) => panic!("staging completed after cancellation"),
            Err(error) => error,
        };
        assert!(error.to_string().contains("cancelled"), "{error:#}");
        let staging_root = root.join(SYSUPDATE_STAGING_ROOT);
        assert_eq!(std::fs::read_dir(staging_root).unwrap().count(), 0);
        let release = match Arc::try_unwrap(release) {
            Ok(release) => release,
            Err(_) => panic!("staging worker kept the release directory open"),
        };
        release.cleanup().unwrap();
        temp.cleanup().unwrap();
    }

    #[tokio::test]
    async fn cancellation_during_slow_copy_removes_partial_stage() {
        cancellation_stops_slow_staging(false).await;
    }

    #[tokio::test]
    async fn cancellation_during_slow_hash_removes_partial_stage() {
        cancellation_stops_slow_staging(true).await;
    }

    #[tokio::test]
    async fn sysupdate_output_is_kept_as_fixed_size_tails() {
        let temp = SecureTestDirectory::create().unwrap();
        let root = temp.path().to_owned();
        let downloads = root.join("downloads");
        let release = ReleaseDirectory::create(&downloads, &version()).unwrap();
        write_artifacts(&release);
        let verified = verified_artifacts(&release);
        let staged = StagedRelease::create(
            &downloads,
            &release,
            &verified,
            &staging_limits(),
            &staging_control(),
        )
        .unwrap();
        let sysupdate = root.join("fake-sysupdate");
        std::fs::write(
            &sysupdate,
            "#!/bin/sh\n\
             set -eu\n\
             printf stderr-start >&2\n\
             i=0\n\
             while [ \"$i\" -lt 9000 ]; do\n\
               printf 'stdout-%08d-xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx\\n' \"$i\"\n\
               printf 'stderr-%08d-xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx\\n' \"$i\" >&2\n\
               i=$((i + 1))\n\
             done\n\
             printf stderr-tail-marker >&2\n\
             exit 7\n",
        )
        .unwrap();
        std::fs::set_permissions(&sysupdate, std::fs::Permissions::from_mode(0o700)).unwrap();
        let definitions = root.join("run/sysupdate.d");
        let (mut completion, receiver) = tokio::sync::oneshot::channel();

        let error = run_sysupdate(
            &sysupdate,
            &definitions,
            &staged,
            Path::new("/dev/fake-disk"),
            version().as_str(),
            &mut completion,
            UpgradeDeadline::after(Duration::from_secs(30)),
        )
        .await
        .unwrap_err();
        let detail = error.detail.unwrap();
        assert!(detail.ends_with("stderr-tail-marker"), "{detail}");
        assert!(!detail.contains("stderr-start"), "{detail}");
        assert!(detail.len() <= SYSUPDATE_OUTPUT_TAIL_BYTES + 32);
        drop(receiver);
        staged.cleanup().unwrap();
        release.cleanup().unwrap();
        temp.cleanup().unwrap();
    }

    #[tokio::test]
    async fn output_tail_reader_discards_the_prefix() {
        let (mut writer, reader) = tokio::io::duplex(SYSUPDATE_OUTPUT_TAIL_BYTES * 4);
        let mut input = vec![b'a'; SYSUPDATE_OUTPUT_TAIL_BYTES * 3];
        input.extend(std::iter::repeat_n(b'z', SYSUPDATE_OUTPUT_TAIL_BYTES));
        let writing = tokio::spawn(async move {
            writer.write_all(&input).await.unwrap();
        });
        let tail = read_output_tail(reader).await.unwrap();
        writing.await.unwrap();
        assert_eq!(tail, vec![b'z'; SYSUPDATE_OUTPUT_TAIL_BYTES]);
    }
}

#[cfg(test)]
mod download_tests {
    use std::collections::HashMap;
    use std::os::unix::fs::{PermissionsExt as _, symlink};

    use anastro_iroh_transport::SecretKey;
    use axum::body::Body;
    use axum::extract::State as AxumState;
    use axum::http::{Request, Response};
    use axum::routing::get;
    use tokio::net::TcpListener;
    use tokio::task::JoinHandle;

    use super::*;

    struct FixedFree(u64);

    impl FreeSpace for FixedFree {
        fn available(&self, _directory: &OwnedFd) -> io::Result<u64> {
            Ok(self.0)
        }
    }

    fn limits() -> DownloadLimits {
        let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
        DownloadLimits {
            max_artifact_bytes: 8,
            max_release_bytes: 512,
            max_manifest_bytes: 512,
            min_free_bytes: 1,
            connect_timeout: Duration::from_millis(100),
            first_byte_timeout: Duration::from_millis(100),
            idle_timeout: Duration::from_millis(100),
            total_timeout: Duration::from_secs(2),
            max_redirects: 2,
            max_concurrent: 2,
            max_headers: 16,
            max_header_bytes: 1024,
        }
    }

    fn order(epoch: u64, generation: u64) -> ReleaseOrder {
        ReleaseOrder { epoch, generation }
    }

    fn test_release(temp: &tempfile::TempDir) -> ReleaseDirectory {
        ReleaseDirectory::create(
            &temp.path().canonicalize().unwrap().join("downloads"),
            &ReleaseVersion::parse("7").unwrap(),
        )
        .unwrap()
    }

    async fn raw_server(
        chunks: Vec<(Duration, Vec<u8>)>,
        connections: usize,
    ) -> (reqwest::Url, JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let task = tokio::spawn(async move {
            for _ in 0..connections {
                let Ok((mut socket, _)) = listener.accept().await else {
                    return;
                };
                let mut request = [0_u8; 2048];
                let _ = socket.read(&mut request).await;
                for (delay, bytes) in &chunks {
                    tokio::time::sleep(*delay).await;
                    if socket.write_all(bytes).await.is_err() {
                        break;
                    }
                }
                let _ = socket.shutdown().await;
            }
        });
        (
            reqwest::Url::parse(&format!("http://{address}/")).unwrap(),
            task,
        )
    }

    async fn raw_sequence_server(
        responses: Vec<Vec<(Duration, Vec<u8>)>>,
    ) -> (reqwest::Url, JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let task = tokio::spawn(async move {
            for chunks in responses {
                let Ok((mut socket, _)) = listener.accept().await else {
                    return;
                };
                let mut request = [0_u8; 2048];
                let _ = socket.read(&mut request).await;
                for (delay, bytes) in chunks {
                    tokio::time::sleep(delay).await;
                    if socket.write_all(&bytes).await.is_err() {
                        break;
                    }
                }
                let _ = socket.shutdown().await;
            }
        });
        (
            reqwest::Url::parse(&format!("http://{address}/")).unwrap(),
            task,
        )
    }

    async fn hanging_redirect_server() -> (reqwest::Url, JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let task = tokio::spawn(async move {
            let (mut redirect, _) = listener.accept().await.unwrap();
            let mut request = [0_u8; 2048];
            let _ = redirect.read(&mut request).await;
            redirect
                .write_all(
                    b"HTTP/1.1 302 Found\r\nLocation: /final\r\nContent-Length: 1000000\r\nConnection: close\r\n\r\n",
                )
                .await
                .unwrap();

            let (mut terminal, _) = listener.accept().await.unwrap();
            let _ = terminal.read(&mut request).await;
            terminal
                .write_all(&response(
                    "Content-Length: 8\r\nConnection: close\r\n",
                    b"12345678",
                ))
                .await
                .unwrap();
            let _ = terminal.shutdown().await;
            drop(redirect);
        });
        (
            reqwest::Url::parse(&format!("http://{address}/")).unwrap(),
            task,
        )
    }

    fn response_with_status(status: &str, headers: &str, body: &[u8]) -> Vec<u8> {
        let mut response = format!("HTTP/1.1 {status}\r\n{headers}\r\n").into_bytes();
        response.extend_from_slice(body);
        response
    }

    fn response(headers: &str, body: &[u8]) -> Vec<u8> {
        response_with_status("200 OK", headers, body)
    }

    async fn test_download(
        base: &reqwest::Url,
        release: &ReleaseDirectory,
        limits: &DownloadLimits,
        free: u64,
    ) -> Result<StagedDownload, ApiError> {
        let client = release_client(limits).unwrap();
        let context = DownloadContext::new(Arc::new(FixedFree(free)));
        let location = FileLocation {
            url: base.join("artifact").unwrap(),
            redirects: Redirects::SameOrigin(base),
        };
        download(
            &client,
            location,
            "artifact",
            release,
            limits.max_artifact_bytes,
            limits,
            context,
        )
        .await
    }

    async fn raw_rejection(response: Vec<u8>) -> String {
        let (base, server) = raw_server(vec![(Duration::ZERO, response)], 1).await;
        let temp = tempfile::tempdir().unwrap();
        let release = test_release(&temp);
        let message = error(test_download(&base, &release, &limits(), 1024).await);
        assert!(partials(&release).is_empty());
        server.abort();
        message
    }

    fn error(result: Result<StagedDownload, ApiError>) -> String {
        result.unwrap_err().detail.unwrap()
    }

    fn partials(release: &ReleaseDirectory) -> Vec<PathBuf> {
        std::fs::read_dir(release.path())
            .unwrap()
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .filter(|path| {
                path.file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .starts_with(PARTIAL_PREFIX)
            })
            .collect()
    }

    #[test]
    fn total_release_byte_budget_cannot_be_exceeded() {
        let context = DownloadContext::new(Arc::new(FixedFree(1024)));
        context.count(8, 8, "first").unwrap();
        let error = context.count(1, 8, "second").unwrap_err();
        assert!(error.detail.unwrap().contains("8-byte limit"));
    }

    #[tokio::test]
    async fn rejects_oversized_content_length_before_staging() {
        let (base, server) = raw_server(
            vec![(Duration::ZERO, response("Content-Length: 9\r\n", b""))],
            1,
        )
        .await;
        let temp = tempfile::tempdir().unwrap();
        let release = test_release(&temp);
        let message = error(test_download(&base, &release, &limits(), 1024).await);
        assert!(message.contains("Content-Length 9 exceeds the 8-byte limit"));
        assert!(partials(&release).is_empty());
        server.abort();
    }

    #[tokio::test]
    async fn rejects_oversized_unknown_length_body_and_removes_partial() {
        let body = b"9\r\n123456789\r\n0\r\n\r\n";
        let (base, server) = raw_server(
            vec![(
                Duration::ZERO,
                response("Transfer-Encoding: chunked\r\n", body),
            )],
            1,
        )
        .await;
        let temp = tempfile::tempdir().unwrap();
        let release = test_release(&temp);
        let message = error(test_download(&base, &release, &limits(), 1024).await);
        assert!(message.contains("body exceeds the 8-byte limit"));
        assert!(partials(&release).is_empty());
        server.abort();
    }

    #[tokio::test]
    async fn accepts_http_200_at_the_exact_boundary() {
        let body = b"12345678";
        let (base, server) = raw_server(
            vec![(Duration::ZERO, response("Content-Length: 8\r\n", body))],
            1,
        )
        .await;
        let temp = tempfile::tempdir().unwrap();
        let release = test_release(&temp);
        let staged = test_download(&base, &release, &limits(), 1024)
            .await
            .unwrap();
        assert_eq!(staged.read().unwrap(), body);
        assert_eq!(
            staged.hash,
            data_encoding::HEXLOWER.encode(&Sha256::digest(body))
        );
        drop(staged);
        assert!(partials(&release).is_empty());
        server.abort();
    }

    #[tokio::test]
    async fn rejects_every_non_ok_terminal_status() {
        for (code, status) in [
            (101, "101 Switching Protocols"),
            (204, "204 No Content"),
            (206, "206 Partial Content"),
            (300, "300 Multiple Choices"),
            (304, "304 Not Modified"),
            (305, "305 Use Proxy"),
            (306, "306 Unused"),
        ] {
            let body = b"12345678";
            let message = raw_rejection(response_with_status(
                status,
                "Content-Length: 8\r\nConnection: close\r\n",
                body,
            ))
            .await;

            assert!(
                message.contains(&format!("expected HTTP 200 OK, got {code}")),
                "status {status}: {message}"
            );
        }
    }

    #[tokio::test]
    async fn first_byte_deadline_stops_slow_headers() {
        let (base, server) = raw_server(
            vec![
                (Duration::ZERO, b"HTTP/1.1 200 OK\r\n".to_vec()),
                (
                    Duration::from_millis(80),
                    b"Content-Length: 0\r\n\r\n".to_vec(),
                ),
            ],
            1,
        )
        .await;
        let temp = tempfile::tempdir().unwrap();
        let release = test_release(&temp);
        let mut limits = limits();
        limits.first_byte_timeout = Duration::from_millis(20);
        let message = error(test_download(&base, &release, &limits, 1024).await);
        assert!(message.contains("first-byte timeout"), "{message}");
        server.abort();
    }

    #[tokio::test]
    async fn idle_deadline_stops_a_stalled_body() {
        let (base, server) = raw_server(
            vec![
                (
                    Duration::ZERO,
                    response("Transfer-Encoding: chunked\r\n", b""),
                ),
                (Duration::from_millis(80), b"0\r\n\r\n".to_vec()),
            ],
            1,
        )
        .await;
        let temp = tempfile::tempdir().unwrap();
        let release = test_release(&temp);
        let mut limits = limits();
        limits.idle_timeout = Duration::from_millis(20);
        let message = error(test_download(&base, &release, &limits, 1024).await);
        assert!(message.contains("idle timeout"), "{message}");
        assert!(partials(&release).is_empty());
        server.abort();
    }

    #[tokio::test]
    async fn redirect_limit_stops_a_loop() {
        let redirect = b"HTTP/1.1 302 Found\r\nLocation: /loop\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec();
        let (base, server) = raw_server(vec![(Duration::ZERO, redirect)], 6).await;
        let temp = tempfile::tempdir().unwrap();
        let release = test_release(&temp);
        let message = error(test_download(&base, &release, &limits(), 1024).await);
        assert!(message.contains("too many release redirects"), "{message}");
        server.abort();
    }

    #[tokio::test]
    async fn cross_origin_redirect_is_rejected() {
        let (other, other_server) = raw_server(
            vec![(Duration::ZERO, response("Content-Length: 0\r\n", b""))],
            1,
        )
        .await;
        let redirect = format!(
            "HTTP/1.1 302 Found\r\nLocation: {other}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
        )
        .into_bytes();
        let (base, server) = raw_server(vec![(Duration::ZERO, redirect)], 1).await;
        let temp = tempfile::tempdir().unwrap();
        let release = test_release(&temp);
        let message = error(test_download(&base, &release, &limits(), 1024).await);
        assert!(
            message.contains("release redirect leaves its origin"),
            "{message}"
        );
        server.abort();
        other_server.abort();
    }

    #[tokio::test]
    async fn bounded_same_origin_redirect_is_accepted() {
        let first = b"HTTP/1.1 302 Found\r\nLocation: /one\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec();
        let second = b"HTTP/1.1 307 Temporary Redirect\r\nLocation: final\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec();
        let body = b"12345678";
        let (base, server) = raw_sequence_server(vec![
            vec![(Duration::ZERO, first)],
            vec![(Duration::ZERO, second)],
            vec![(
                Duration::ZERO,
                response("Content-Length: 8\r\nConnection: close\r\n", body),
            )],
        ])
        .await;
        let temp = tempfile::tempdir().unwrap();
        let release = test_release(&temp);

        let staged = test_download(&base, &release, &limits(), 1024)
            .await
            .unwrap();

        assert_eq!(staged.read().unwrap(), body);
        server.await.unwrap();
    }

    #[tokio::test]
    async fn every_allowed_redirect_status_is_accepted() {
        for status in [
            "301 Moved Permanently",
            "302 Found",
            "303 See Other",
            "307 Temporary Redirect",
            "308 Permanent Redirect",
        ] {
            let redirect = response_with_status(
                status,
                "Location: /final\r\nContent-Length: 0\r\nConnection: close\r\n",
                b"",
            );
            let body = b"12345678";
            let (base, server) = raw_sequence_server(vec![
                vec![(Duration::ZERO, redirect)],
                vec![(
                    Duration::ZERO,
                    response("Content-Length: 8\r\nConnection: close\r\n", body),
                )],
            ])
            .await;
            let temp = tempfile::tempdir().unwrap();
            let release = test_release(&temp);

            let staged = test_download(&base, &release, &limits(), 1024)
                .await
                .unwrap();

            assert_eq!(staged.read().unwrap(), body, "status {status}");
            server.await.unwrap();
        }
    }

    #[tokio::test]
    async fn redirect_body_is_not_drained() {
        let (base, server) = hanging_redirect_server().await;
        let temp = tempfile::tempdir().unwrap();
        let release = test_release(&temp);
        let mut limits = limits();
        limits.first_byte_timeout = Duration::from_secs(1);

        let staged = tokio::time::timeout(
            Duration::from_secs(2),
            test_download(&base, &release, &limits, 1024),
        )
        .await
        .expect("redirect body was drained")
        .unwrap();

        assert_eq!(staged.read().unwrap(), b"12345678");
        server.await.unwrap();
    }

    #[tokio::test]
    async fn first_byte_deadline_is_shared_by_redirects() {
        let redirect = b"HTTP/1.1 302 Found\r\nLocation: /next\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec();
        let (base, server) = raw_sequence_server(vec![
            vec![(Duration::from_millis(35), redirect.clone())],
            vec![(Duration::from_millis(35), redirect)],
            vec![(
                Duration::from_millis(35),
                response("Content-Length: 0\r\nConnection: close\r\n", b""),
            )],
        ])
        .await;
        let temp = tempfile::tempdir().unwrap();
        let release = test_release(&temp);
        let mut limits = limits();
        limits.first_byte_timeout = Duration::from_millis(80);

        let message = error(test_download(&base, &release, &limits, 1024).await);

        assert!(message.contains("first-byte timeout"), "{message}");
        server.abort();
    }

    #[tokio::test]
    async fn oversized_intermediate_header_bytes_are_rejected_by_configured_limit() {
        let redirect = format!(
            "HTTP/1.1 302 Found\r\nLocation: /final\r\nX-Pad: {}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            "x".repeat(128)
        )
        .into_bytes();
        let (base, server) = raw_sequence_server(vec![
            vec![(Duration::ZERO, redirect)],
            vec![(
                Duration::ZERO,
                response("Content-Length: 0\r\nConnection: close\r\n", b""),
            )],
        ])
        .await;
        let temp = tempfile::tempdir().unwrap();
        let release = test_release(&temp);
        let mut limits = limits();
        limits.max_header_bytes = 64;

        let message = error(test_download(&base, &release, &limits, 1024).await);

        assert!(message.contains("response headers exceed the 64-byte limit"));
        server.abort();
    }

    #[tokio::test]
    async fn too_many_intermediate_headers_are_rejected_by_configured_limit() {
        let redirect = b"HTTP/1.1 302 Found\r\nLocation: /final\r\nX-One: 1\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec();
        let (base, server) = raw_sequence_server(vec![
            vec![(Duration::ZERO, redirect)],
            vec![(
                Duration::ZERO,
                response("Content-Length: 0\r\nConnection: close\r\n", b""),
            )],
        ])
        .await;
        let temp = tempfile::tempdir().unwrap();
        let release = test_release(&temp);
        let mut limits = limits();
        limits.max_headers = 3;

        let message = error(test_download(&base, &release, &limits, 1024).await);

        assert!(message.contains("too many headers"), "{message}");
        server.abort();
    }

    #[tokio::test]
    async fn redirect_with_credentials_is_rejected() {
        let (base, server) = raw_server(
            vec![(
                Duration::ZERO,
                b"HTTP/1.1 302 Found\r\nLocation: http://user:secret@example.com/final\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec(),
            )],
            1,
        )
        .await;
        let temp = tempfile::tempdir().unwrap();
        let release = test_release(&temp);

        let message = error(test_download(&base, &release, &limits(), 1024).await);

        assert!(
            message.contains("redirect contains credentials"),
            "{message}"
        );
        server.abort();
    }

    #[test]
    fn initial_release_url_with_a_fragment_is_rejected() {
        for url in [
            "https://updates.example/releases#part",
            "https://updates.example/releases#",
        ] {
            let message = release_url(url).unwrap_err().detail.unwrap();
            assert!(message.contains("release URL must not contain a fragment"));
        }
    }

    #[tokio::test]
    async fn redirect_fragments_are_rejected_before_origin_and_hop_checks() {
        for location in [
            "http://example.invalid/final#absolute",
            "/final#relative",
            "#fragment-only",
        ] {
            let redirect = format!(
                "HTTP/1.1 302 Found\r\nLocation: {location}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            )
            .into_bytes();
            let (base, server) = raw_server(vec![(Duration::ZERO, redirect)], 1).await;
            let temp = tempfile::tempdir().unwrap();
            let release = test_release(&temp);
            let mut limits = limits();
            limits.max_redirects = 0;

            let message = error(test_download(&base, &release, &limits, 1024).await);

            assert!(
                message.contains("release redirect contains a fragment"),
                "{location:?}: {message}"
            );
            server.await.unwrap();
        }
    }

    #[test]
    fn redirect_origin_normalization_matches_effective_origin() {
        let base = reqwest::Url::parse("http://example.com/releases/").unwrap();
        let same = reqwest::Url::parse("http://example.com:80/next").unwrap();
        let credentials = reqwest::Url::parse("http://user:pass@example.com:80/next").unwrap();
        let other_scheme = reqwest::Url::parse("https://example.com/next").unwrap();
        let other_port = reqwest::Url::parse("http://example.com:81/next").unwrap();
        let non_http = reqwest::Url::parse("file://example.com/next").unwrap();

        assert!(same_origin(&base, &same));
        assert!(!same_origin(&base, &credentials));
        assert!(!same_origin(&base, &other_scheme));
        assert!(!same_origin(&base, &other_port));
        assert!(!same_origin(&base, &non_http));
    }

    #[tokio::test]
    async fn malformed_and_non_http_redirect_locations_are_rejected() {
        for location in ["http://[::1", "file://example.com/release"] {
            let redirect = format!(
                "HTTP/1.1 302 Found\r\nLocation: {location}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            )
            .into_bytes();
            let (base, server) = raw_server(vec![(Duration::ZERO, redirect)], 1).await;
            let temp = tempfile::tempdir().unwrap();
            let release = test_release(&temp);

            let message = error(test_download(&base, &release, &limits(), 1024).await);

            assert!(
                message.contains("invalid redirect Location")
                    || message.contains("release redirect leaves its origin"),
                "{message}"
            );
            server.abort();
        }
    }

    #[tokio::test]
    async fn duplicate_location_is_rejected_before_redirect_processing() {
        let message = raw_rejection(
            b"HTTP/1.1 302 Found\r\nLocation: /one\r\nLocation: /two\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec(),
        )
        .await;
        assert!(message.contains("duplicate Location headers"), "{message}");
    }

    #[tokio::test]
    async fn duplicate_content_length_is_rejected() {
        let message = raw_rejection(
            b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec(),
        )
        .await;
        assert!(
            message.contains("duplicate Content-Length headers"),
            "{message}"
        );
    }

    #[tokio::test]
    async fn conflicting_framing_is_rejected() {
        let message = raw_rejection(
            b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n0\r\n\r\n".to_vec(),
        )
        .await;
        assert!(
            message.contains("both Content-Length and Transfer-Encoding")
                || message.contains("fetching artifact:"),
            "{message}"
        );
    }

    #[tokio::test]
    async fn unsupported_transfer_and_content_encodings_are_rejected() {
        let transfer = raw_rejection(
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: gzip\r\nConnection: close\r\n\r\n".to_vec(),
        )
        .await;
        assert!(
            transfer.contains("unsupported Transfer-Encoding"),
            "{transfer}"
        );

        let content = raw_rejection(
            b"HTTP/1.1 200 OK\r\nContent-Encoding: gzip\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec(),
        )
        .await;
        assert!(
            content.contains("unsupported Content-Encoding"),
            "{content}"
        );
    }

    #[tokio::test]
    async fn malformed_headers_and_unsupported_response_versions_are_rejected() {
        let malformed = raw_rejection(
            b"HTTP/1.1 200 OK\r\nBad Header: value\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec(),
        )
        .await;
        assert!(malformed.contains("fetching artifact:"), "{malformed}");

        let version = raw_rejection(b"HTTP/0.9 200 OK\r\n\r\n".to_vec()).await;
        assert!(version.contains("fetching artifact:"), "{version}");
    }

    #[tokio::test]
    async fn rejects_a_truncated_fixed_length_body() {
        let (base, server) = raw_server(
            vec![(Duration::ZERO, response("Content-Length: 8\r\n", b"short"))],
            1,
        )
        .await;
        let temp = tempfile::tempdir().unwrap();
        let release = test_release(&temp);
        assert!(
            test_download(&base, &release, &limits(), 1024)
                .await
                .is_err()
        );
        assert!(partials(&release).is_empty());
        server.abort();
    }

    #[tokio::test]
    async fn refuses_staging_when_disk_reservation_cannot_be_met() {
        let (base, server) = raw_server(
            vec![(
                Duration::ZERO,
                response("Content-Length: 8\r\n", b"12345678"),
            )],
            1,
        )
        .await;
        let temp = tempfile::tempdir().unwrap();
        let release = test_release(&temp);
        let message = error(test_download(&base, &release, &limits(), 8).await);
        assert!(message.contains("8 bytes free, 9 required"));
        assert!(partials(&release).is_empty());
        server.abort();
    }

    #[tokio::test]
    async fn cancellation_removes_the_open_partial_file() {
        let (base, server) = raw_server(
            vec![
                (
                    Duration::ZERO,
                    response("Transfer-Encoding: chunked\r\n", b""),
                ),
                (Duration::from_secs(5), b"1\r\nx\r\n0\r\n\r\n".to_vec()),
            ],
            1,
        )
        .await;
        let temp = tempfile::tempdir().unwrap();
        let release = test_release(&temp);
        let mut limits = limits();
        limits.idle_timeout = Duration::from_secs(10);
        let result = tokio::time::timeout(
            Duration::from_millis(30),
            test_download(&base, &release, &limits, 1024),
        )
        .await;
        assert!(result.is_err());
        assert!(partials(&release).is_empty());
        server.abort();
    }

    #[tokio::test]
    async fn total_deadline_cancels_the_release_and_removes_partial_files() {
        let (base, server) = raw_server(
            vec![
                (
                    Duration::ZERO,
                    response("Transfer-Encoding: chunked\r\n", b""),
                ),
                (Duration::from_secs(5), b"1\r\nx\r\n0\r\n\r\n".to_vec()),
            ],
            1,
        )
        .await;
        let temp = tempfile::tempdir().unwrap();
        let release = test_release(&temp);
        let mut limits = limits();
        limits.idle_timeout = Duration::from_secs(10);
        limits.total_timeout = Duration::from_millis(30);
        let trust = ReleaseTrust {
            operator_keys: &[],
            ml_dsa: Default::default(),
            secure_boot_certificate: b"",
            pcr_public_key: b"",
            architecture: "x86_64",
        };
        let admission = AdmissionFloor::for_test(
            ReleaseOrder {
                epoch: 1,
                generation: 1,
            },
            None,
        );

        let source = ReleaseSource::Directory {
            base: base.clone(),
            signature: None,
        };
        let error = fetch(
            &source,
            &ReleaseVersion::parse("7").unwrap(),
            &release,
            &limits,
            &trust,
            &admission,
            UpgradeDeadline::after(limits.total_timeout),
        )
        .await
        .unwrap_err();

        assert!(
            error
                .detail
                .unwrap()
                .contains("upgrade exceeded its total time limit while downloading")
        );
        assert!(partials(&release).is_empty());
        server.abort();
    }

    #[test]
    fn stale_partials_are_removed_without_following_symlinks() {
        let temp = tempfile::tempdir().unwrap();
        let release = test_release(&temp);
        let stale = release
            .path()
            .join(format!("{PARTIAL_PREFIX}old{PARTIAL_SUFFIX}"));
        std::fs::write(&stale, b"partial").unwrap();
        let target = temp.path().join("outside");
        std::fs::write(&target, b"keep").unwrap();
        let link = release
            .path()
            .join(format!("{PARTIAL_PREFIX}link{PARTIAL_SUFFIX}"));
        symlink(&target, &link).unwrap();

        remove_stale_partials(&release.directory).unwrap();

        assert!(!stale.exists());
        assert!(!link.exists());
        assert_eq!(std::fs::read(target).unwrap(), b"keep");
    }

    #[tokio::test]
    async fn content_encoding_is_rejected() {
        let body = b"not-gzip";
        let (base, server) = raw_server(
            vec![(
                Duration::ZERO,
                response("Content-Length: 8\r\nContent-Encoding: gzip\r\n", body),
            )],
            1,
        )
        .await;
        let temp = tempfile::tempdir().unwrap();
        let release = test_release(&temp);
        let message = error(test_download(&base, &release, &limits(), 1024).await);
        assert!(
            message.contains("unsupported Content-Encoding"),
            "{message}"
        );
        assert!(partials(&release).is_empty());
        server.abort();
    }

    #[tokio::test]
    async fn response_header_bytes_are_bounded() {
        let (base, server) = raw_server(
            vec![(
                Duration::ZERO,
                response("X-Large: 1234567890\r\nContent-Length: 0\r\n", b""),
            )],
            1,
        )
        .await;
        let temp = tempfile::tempdir().unwrap();
        let release = test_release(&temp);
        let mut limits = limits();
        limits.max_header_bytes = 8;
        let message = error(test_download(&base, &release, &limits, 1024).await);
        assert!(message.contains("response headers exceed"), "{message}");
        server.abort();
    }

    #[tokio::test]
    async fn terminal_response_header_count_is_bounded() {
        let (base, server) = raw_server(
            vec![(
                Duration::ZERO,
                response("X-One: 1\r\nContent-Length: 0\r\n", b""),
            )],
            1,
        )
        .await;
        let temp = tempfile::tempdir().unwrap();
        let release = test_release(&temp);
        let mut limits = limits();
        limits.max_headers = 1;
        let message = error(test_download(&base, &release, &limits, 1024).await);
        assert!(message.contains("too many headers"), "{message}");
        server.abort();
    }

    async fn release_server(files: HashMap<String, Vec<u8>>) -> (reqwest::Url, JoinHandle<()>) {
        async fn artifact(
            AxumState(files): AxumState<Arc<HashMap<String, Vec<u8>>>>,
            request: Request<Body>,
        ) -> Response<Body> {
            let name = request.uri().path().trim_start_matches('/');
            match files.get(name) {
                Some(bytes) => Response::builder()
                    .status(StatusCode::OK)
                    .header("content-length", bytes.len())
                    .body(Body::from(bytes.clone()))
                    .unwrap(),
                None => Response::builder()
                    .status(StatusCode::NOT_FOUND)
                    .body(Body::empty())
                    .unwrap(),
            }
        }

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let app = axum::Router::new()
            .fallback(get(artifact))
            .with_state(Arc::new(files));
        let task = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        (
            reqwest::Url::parse(&format!("http://{address}/")).unwrap(),
            task,
        )
    }

    fn signed_release(
        include_security: bool,
        tamper_manifest: bool,
        security_padding: usize,
    ) -> (HashMap<String, Vec<u8>>, String) {
        let version = "7";
        let uuid = "00000000-0000-0000-0000-000000000001";
        let uki = include_bytes!("../../../config/tests/signed-uki-x86_64-release-7.efi").to_vec();
        let uki_hash = data_encoding::HEXLOWER.encode(&Sha256::digest(&uki));
        let mut security = format!(
            r#"{{"format":3,"version":"{version}","secure_boot":true,"pcrs":[7,11],"epoch":1,"generation":2,"policy_refs":["anastro-epoch-1"],"uki":"anastro_{version}.efi","uki_sha256":"{uki_hash}","architecture":"x86_64","secure_boot_certificate_sha256":"0062eb4bce2d3b852916020d71087c22611b27394e60927ff5fbfaa9660ed482","pcr_public_key_sha256":"bf934d16de703a06e50a36850868c3d2e9f2940c2c6d15fe5924143ca1d6edf9"}}"#
        )
        .into_bytes();
        security.extend(std::iter::repeat_n(b' ', security_padding));
        let mut artifacts = vec![
            (format!("anastro_{version}.efi"), uki),
            (
                format!("anastro_{version}_{uuid}.store.raw"),
                b"store".to_vec(),
            ),
            (
                format!("anastro_{version}_{uuid}.verity.raw"),
                b"verity".to_vec(),
            ),
        ];
        if include_security {
            artifacts.push((RELEASE_SECURITY_FILE.into(), security));
        }
        let mut sums = String::new();
        let mut files = HashMap::new();
        for (name, bytes) in artifacts {
            let hash = data_encoding::HEXLOWER.encode(&Sha256::digest(&bytes));
            sums.push_str(&format!("{hash}  {name}\n"));
            files.insert(name, bytes);
        }
        let key = SecretKey::generate();
        let signature = ReleaseSignature {
            pq: None,
            signer: key.public().to_string(),
            signature: data_encoding::HEXLOWER
                .encode(&key.sign(&release_message(sums.as_bytes())).to_bytes()),
        };
        if tamper_manifest {
            sums.push_str("# changed after signing\n");
        }
        files.insert("SHA256SUMS".into(), sums.into_bytes());
        files.insert(
            "SHA256SUMS.sig".into(),
            serde_json::to_vec(&signature).unwrap(),
        );
        (files, signature.signer)
    }

    fn release_limits() -> DownloadLimits {
        DownloadLimits {
            // A real pinned systemd-stub UKI is larger than the retired
            // trivial EFI fixture. These are test-local ceilings; production
            // network limits and their hard bounds are unchanged.
            max_artifact_bytes: 256 << 10,
            max_release_bytes: 512 << 10,
            max_manifest_bytes: 4096,
            ..limits()
        }
    }

    async fn fetch_test_release(
        files: HashMap<String, Vec<u8>>,
        signer: String,
        limits: &DownloadLimits,
    ) -> (
        Result<VerifiedRelease, ApiError>,
        ReleaseDirectory,
        JoinHandle<()>,
        tempfile::TempDir,
    ) {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let (result, release, server) = fetch_test_release_in(&root, files, signer, limits).await;
        (result, release, server, temp)
    }

    async fn fetch_test_release_in(
        root: &Path,
        files: HashMap<String, Vec<u8>>,
        signer: String,
        limits: &DownloadLimits,
    ) -> (
        Result<VerifiedRelease, ApiError>,
        ReleaseDirectory,
        JoinHandle<()>,
    ) {
        fetch_test_release_at_floor(root, files, signer, limits, order(1, 1), None, None).await
    }

    async fn fetch_test_release_at_floor(
        root: &Path,
        files: HashMap<String, Vec<u8>>,
        signer: String,
        limits: &DownloadLimits,
        current: ReleaseOrder,
        blessed: Option<ReleaseOrder>,
        signature: Option<&ReleaseSignature>,
    ) -> (
        Result<VerifiedRelease, ApiError>,
        ReleaseDirectory,
        JoinHandle<()>,
    ) {
        let (base, server) = release_server(files).await;
        let release = ReleaseDirectory::create(
            &root.join("downloads"),
            &ReleaseVersion::parse("7").unwrap(),
        )
        .unwrap();
        let client = release_client(limits).unwrap();
        let context = DownloadContext::new(Arc::new(FixedFree(1 << 20)));
        let operator_keys = [signer];
        let trust = ReleaseTrust {
            operator_keys: &operator_keys,
            ml_dsa: Default::default(),
            secure_boot_certificate: include_bytes!("../../../../nix/dev/secureboot/public/db.crt"),
            pcr_public_key: include_bytes!(
                "../../../../nix/dev/secureboot/public/tpm2-pcr-public-key.pem"
            ),
            architecture: "x86_64",
        };
        let admission = AdmissionFloor::for_test(current, blessed);
        let checks = ReleaseChecks {
            trust: &trust,
            admission: &admission,
        };
        let source = ReleaseSource::Directory {
            base: base.clone(),
            signature,
        };
        let result = fetch_bounded(
            &client,
            &source,
            &ReleaseVersion::parse("7").unwrap(),
            &release,
            limits,
            context,
            &checks,
        )
        .await;
        (result, release, server)
    }

    #[test]
    fn secure_test_ancestor_passes_validation_and_world_writable_ancestor_is_rejected() {
        use rustix::fs::{AtFlags, Mode, OFlags};

        let secure = SecureTestDirectory::create().unwrap();
        open_secure_directory(secure.path()).expect("the secure fixture must pass validation");

        let writable_name = "world-writable";
        rustix::fs::mkdirat(&secure.directory, writable_name, Mode::from(0o700)).unwrap();
        let writable = rustix::fs::openat(
            &secure.directory,
            writable_name,
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .unwrap();
        rustix::fs::fchmod(&writable, Mode::from(0o777)).unwrap();

        let error = open_secure_directory(&secure.path().join(writable_name)).unwrap_err();
        assert!(
            error.to_string().contains("group- or world-writable"),
            "{error:#}"
        );

        rustix::fs::fchmod(&writable, Mode::from(0o700)).unwrap();
        rustix::fs::unlinkat(&secure.directory, writable_name, AtFlags::REMOVEDIR).unwrap();
        secure.cleanup().unwrap();
    }

    #[tokio::test]
    async fn bounded_download_preserves_m7_security_admission() {
        let (files, signer) = signed_release(true, false, 0);
        let (result, release, server, _temp) =
            fetch_test_release(files, signer, &release_limits()).await;
        result.unwrap();
        assert_eq!(
            std::fs::read(release.path().join("anastro_7.efi")).unwrap(),
            include_bytes!("../../../config/tests/signed-uki-x86_64-release-7.efi")
        );
        assert!(release.path().join(RELEASE_SECURITY_FILE).is_file());
        assert!(partials(&release).is_empty());
        server.abort();
    }

    async fn fetch_with_inline_signature(
        files: HashMap<String, Vec<u8>>,
        signer: String,
        signature: &ReleaseSignature,
    ) -> (
        Result<VerifiedRelease, ApiError>,
        ReleaseDirectory,
        JoinHandle<()>,
        tempfile::TempDir,
    ) {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let (result, release, server) = fetch_test_release_at_floor(
            &root,
            files,
            signer,
            &release_limits(),
            order(1, 1),
            None,
            Some(signature),
        )
        .await;
        (result, release, server, temp)
    }

    #[tokio::test]
    async fn inline_signature_is_accepted_without_a_signature_file() {
        let (mut files, signer) = signed_release(true, false, 0);
        let signature: ReleaseSignature =
            serde_json::from_slice(&files.remove("SHA256SUMS.sig").unwrap()).unwrap();
        let (result, release, server, _temp) =
            fetch_with_inline_signature(files, signer, &signature).await;
        result.unwrap();
        assert!(release.path().join("SHA256SUMS").is_file());
        assert!(release.path().join("anastro_7.efi").is_file());
        assert!(!release.path().join("SHA256SUMS.sig").exists());
        assert!(partials(&release).is_empty());
        server.abort();
    }

    #[tokio::test]
    async fn bad_inline_signature_is_refused_even_with_a_good_signature_file() {
        let (files, signer) = signed_release(true, false, 0);
        let mut signature: ReleaseSignature =
            serde_json::from_slice(&files["SHA256SUMS.sig"]).unwrap();
        let key = SecretKey::generate();
        signature.signature = data_encoding::HEXLOWER
            .encode(&key.sign(&release_message(b"something else")).to_bytes());
        let (result, release, server, _temp) =
            fetch_with_inline_signature(files, signer, &signature).await;
        let error = result.unwrap_err();
        assert_eq!(error.status, StatusCode::FORBIDDEN);
        assert!(
            error
                .detail
                .as_deref()
                .unwrap()
                .contains("signature doesn't match"),
            "{:?}",
            error.detail
        );
        assert_eq!(std::fs::read_dir(release.path()).unwrap().count(), 0);
        server.abort();
    }

    #[tokio::test]
    async fn inline_signature_by_a_non_operator_key_is_refused() {
        let (mut files, signer) = signed_release(true, false, 0);
        files.remove("SHA256SUMS.sig");
        let stranger = SecretKey::generate();
        let signature = ReleaseSignature {
            pq: None,
            signer: stranger.public().to_string(),
            signature: data_encoding::HEXLOWER.encode(
                &stranger
                    .sign(&release_message(&files["SHA256SUMS"]))
                    .to_bytes(),
            ),
        };
        let (result, release, server, _temp) =
            fetch_with_inline_signature(files, signer, &signature).await;
        let error = result.unwrap_err();
        assert_eq!(error.status, StatusCode::FORBIDDEN);
        assert!(
            error
                .detail
                .as_deref()
                .unwrap()
                .contains("isn't one of this node's operator keys"),
            "{:?}",
            error.detail
        );
        assert_eq!(std::fs::read_dir(release.path()).unwrap().count(), 0);
        server.abort();
    }

    enum Served {
        File(Vec<u8>),
        Redirect(String),
    }

    /// An https server with a fresh self-signed certificate, answering each
    /// request target in `routes`; its origin.
    async fn https_server(routes: HashMap<String, Served>) -> (String, JoinHandle<()>) {
        let certified = rcgen::generate_simple_self_signed(vec!["127.0.0.1".to_owned()]).unwrap();
        let key =
            rustls::pki_types::PrivateKeyDer::Pkcs8(certified.signing_key.serialize_der().into());
        let config = rustls::ServerConfig::builder_with_provider(Arc::new(
            rustls::crypto::aws_lc_rs::default_provider(),
        ))
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(vec![certified.cert.der().clone()], key)
        .unwrap();
        let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(config));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let routes = Arc::new(routes);
        let task = tokio::spawn(async move {
            loop {
                let Ok((socket, _)) = listener.accept().await else {
                    return;
                };
                let acceptor = acceptor.clone();
                let routes = Arc::clone(&routes);
                tokio::spawn(async move {
                    let Ok(mut tls) = acceptor.accept(socket).await else {
                        return;
                    };
                    let mut request = Vec::new();
                    let mut buffer = [0_u8; 1024];
                    while !request.windows(4).any(|w| w == b"\r\n\r\n") {
                        match tls.read(&mut buffer).await {
                            Ok(0) | Err(_) => return,
                            Ok(n) => request.extend_from_slice(&buffer[..n]),
                        }
                    }
                    let request = String::from_utf8_lossy(&request);
                    let target = request.split_whitespace().nth(1).unwrap_or("/");
                    let reply = match routes.get(target) {
                        Some(Served::File(bytes)) => response(
                            &format!("Content-Length: {}\r\nConnection: close\r\n", bytes.len()),
                            bytes,
                        ),
                        Some(Served::Redirect(to)) => response_with_status(
                            "302 Found",
                            &format!(
                                "Location: {to}\r\nContent-Length: 0\r\nConnection: close\r\n"
                            ),
                            b"",
                        ),
                        None => response_with_status(
                            "404 Not Found",
                            "Content-Length: 0\r\nConnection: close\r\n",
                            b"",
                        ),
                    };
                    let _ = tls.write_all(&reply).await;
                    let _ = tls.shutdown().await;
                });
            }
        });
        (format!("https://{address}"), task)
    }

    fn operator_signature(key: &SecretKey, message: &[u8]) -> ReleaseSignature {
        ReleaseSignature {
            pq: None,
            signer: key.public().to_string(),
            signature: data_encoding::HEXLOWER.encode(&key.sign(message).to_bytes()),
        }
    }

    /// A project release as published: its files on an asset host, and on a
    /// download host that redirects to it, as GitHub's release downloads do,
    /// but for SHA256SUMS, which the download host serves itself.
    struct ProjectRelease {
        files: HashMap<String, Vec<u8>>,
        downloads: String,
        assets: String,
        servers: Vec<JoinHandle<()>>,
    }

    impl ProjectRelease {
        async fn serve(files: HashMap<String, Vec<u8>>) -> Self {
            Self::serve_with(files, HashMap::new()).await
        }

        /// With `assets` served on the asset host instead of `files`.
        async fn serve_with(
            files: HashMap<String, Vec<u8>>,
            assets: HashMap<String, Vec<u8>>,
        ) -> Self {
            let (asset_origin, asset_server) = https_server(
                files
                    .iter()
                    .map(|(name, bytes)| {
                        let bytes = assets.get(name).unwrap_or(bytes).clone();
                        (format!("/assets/{name}?sig=x"), Served::File(bytes))
                    })
                    .collect(),
            )
            .await;
            let (download_origin, download_server) = https_server(
                files
                    .iter()
                    .map(|(name, bytes)| {
                        let served = if name == "SHA256SUMS" {
                            Served::File(bytes.clone())
                        } else {
                            Served::Redirect(format!("{asset_origin}/assets/{name}?sig=x"))
                        };
                        (format!("/download/v7/{name}"), served)
                    })
                    .collect(),
            )
            .await;
            Self {
                files,
                downloads: download_origin,
                assets: asset_origin,
                servers: vec![asset_server, download_server],
            }
        }

        fn manifest(&self) -> serde_json::Value {
            let mut names: Vec<_> = self.files.keys().collect();
            names.sort();
            let files: Vec<_> = names
                .into_iter()
                .map(|name| {
                    serde_json::json!({
                        "name": name,
                        "url": format!("{}/download/v7/{name}", self.downloads),
                        "sha256": data_encoding::HEXLOWER.encode(&Sha256::digest(&self.files[name])),
                        "size": self.files[name].len(),
                    })
                })
                .collect();
            serde_json::json!({
                "format": 1,
                "tag": "v7",
                "version": "7",
                "arch": "x86_64",
                "files": files,
            })
        }
    }

    impl Drop for ProjectRelease {
        fn drop(&mut self) {
            for server in &self.servers {
                server.abort();
            }
        }
    }

    fn project_files() -> HashMap<String, Vec<u8>> {
        let (mut files, _) = signed_release(true, false, 0);
        files.remove("SHA256SUMS.sig");
        files
    }

    fn manifest_trust(operator_keys: &[String]) -> ReleaseTrust<'_> {
        ReleaseTrust {
            operator_keys,
            ml_dsa: Default::default(),
            secure_boot_certificate: include_bytes!("../../../../nix/dev/secureboot/public/db.crt"),
            pcr_public_key: include_bytes!(
                "../../../../nix/dev/secureboot/public/tpm2-pcr-public-key.pem"
            ),
            architecture: "x86_64",
        }
    }

    /// Admit `manifest` as signed by `signature` for an operator `key`, then
    /// fetch the release it names.
    async fn fetch_manifest_release(
        manifest: &serde_json::Value,
        key: &SecretKey,
        signature: &ReleaseSignature,
    ) -> (
        Result<VerifiedRelease, ApiError>,
        ReleaseDirectory,
        tempfile::TempDir,
    ) {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let release = ReleaseDirectory::create(
            &root.join("downloads"),
            &ReleaseVersion::parse("7").unwrap(),
        )
        .unwrap();
        let limits = release_limits();
        let operator_keys = [key.public().to_string()];
        let trust = manifest_trust(&operator_keys);
        let version = ReleaseVersion::parse("7").unwrap();
        let text = serde_json::to_string_pretty(manifest).unwrap();
        let result = match admit_manifest(&trust, &text, Some(signature), &version) {
            Err(error) => Err(error),
            Ok(admitted) => {
                let client = release_client_builder(&limits)
                    .tls_danger_accept_invalid_certs(true)
                    .build()
                    .unwrap();
                let admission = AdmissionFloor::for_test(order(1, 1), None);
                let checks = ReleaseChecks {
                    trust: &trust,
                    admission: &admission,
                };
                fetch_bounded(
                    &client,
                    &ReleaseSource::Manifest(admitted),
                    &version,
                    &release,
                    &limits,
                    DownloadContext::new(Arc::new(FixedFree(1 << 20))),
                    &checks,
                )
                .await
            }
        };
        (result, release, temp)
    }

    /// Sign `manifest` as an operator would, and fetch it.
    async fn fetch_signed_manifest(
        manifest: &serde_json::Value,
    ) -> (
        Result<VerifiedRelease, ApiError>,
        ReleaseDirectory,
        tempfile::TempDir,
    ) {
        let key = SecretKey::generate();
        let text = serde_json::to_string_pretty(manifest).unwrap();
        let signature = operator_signature(&key, &manifest_message(text.as_bytes()));
        fetch_manifest_release(manifest, &key, &signature).await
    }

    #[tokio::test]
    async fn a_manifest_release_comes_from_wherever_it_lists() {
        let project = ProjectRelease::serve(project_files()).await;
        assert_ne!(project.downloads, project.assets);
        let (result, release, _temp) = fetch_signed_manifest(&project.manifest()).await;
        result.unwrap();
        assert_eq!(
            std::fs::read(release.path().join("anastro_7.efi")).unwrap(),
            include_bytes!("../../../config/tests/signed-uki-x86_64-release-7.efi")
        );
        assert!(release.path().join("SHA256SUMS").is_file());
        assert!(release.path().join(RELEASE_SECURITY_FILE).is_file());
        assert!(!release.path().join("SHA256SUMS.sig").exists());
        assert!(partials(&release).is_empty());
    }

    #[tokio::test]
    async fn a_manifest_needs_an_operator_signature_over_it() {
        let files = project_files();
        let project = ProjectRelease::serve(files.clone()).await;
        let manifest = project.manifest();
        let text = serde_json::to_string_pretty(&manifest).unwrap();
        let key = SecretKey::generate();
        let stranger = SecretKey::generate();
        let operator_keys = [key.public().to_string()];
        let trust = manifest_trust(&operator_keys);
        let version = ReleaseVersion::parse("7").unwrap();
        let refused = |signature: Option<&ReleaseSignature>| {
            admit_manifest(&trust, &text, signature, &version).unwrap_err()
        };

        assert_eq!(refused(None).status, StatusCode::FORBIDDEN);
        for (signature, expected) in [
            (
                operator_signature(&key, &manifest_message(b"another manifest")),
                "doesn't match",
            ),
            (
                operator_signature(&key, &release_message(&files["SHA256SUMS"])),
                "doesn't match",
            ),
            (
                operator_signature(&key, &release_message(text.as_bytes())),
                "doesn't match",
            ),
            (
                operator_signature(&stranger, &manifest_message(text.as_bytes())),
                "isn't one of this node's operator keys",
            ),
        ] {
            let error = refused(Some(&signature));
            assert_eq!(error.status, StatusCode::FORBIDDEN);
            let detail = error.detail.unwrap();
            assert!(detail.contains(expected), "{detail}");
        }
        admit_manifest(
            &trust,
            &text,
            Some(&operator_signature(
                &key,
                &manifest_message(text.as_bytes()),
            )),
            &version,
        )
        .unwrap();
    }

    #[tokio::test]
    async fn a_manifest_must_be_for_this_version_and_architecture() {
        let project = ProjectRelease::serve(project_files()).await;
        type Edit = fn(&mut serde_json::Value);
        let edits: [(&str, Edit); 4] = [
            ("for version 8, not 7", |m| {
                m["tag"] = "v8".into();
                m["version"] = "8".into();
            }),
            ("for aarch64, not this node's x86_64", |m| {
                m["arch"] = "aarch64".into();
            }),
            ("must use https", |m| {
                let url = m["files"][0]["url"]
                    .as_str()
                    .unwrap()
                    .replace("https:", "http:");
                m["files"][0]["url"] = url.into();
            }),
            ("format 2", |m| m["format"] = 2.into()),
        ];
        for (expected, edit) in edits {
            let mut manifest = project.manifest();
            edit(&mut manifest);
            let (result, release, _temp) = fetch_signed_manifest(&manifest).await;
            let error = result.unwrap_err();
            assert_eq!(error.status, StatusCode::UNPROCESSABLE_ENTITY);
            let detail = error.detail.unwrap();
            assert!(detail.contains(expected), "{expected}: {detail}");
            assert_eq!(std::fs::read_dir(release.path()).unwrap().count(), 0);
        }
    }

    #[tokio::test]
    async fn a_manifest_must_agree_with_sha256sums_and_the_files() {
        let files = project_files();
        let store = "anastro_7_00000000-0000-0000-0000-000000000001.store.raw";
        let verity = "anastro_7_00000000-0000-0000-0000-000000000001.verity.raw";
        let index = |manifest: &serde_json::Value, name: &str| {
            manifest["files"]
                .as_array()
                .unwrap()
                .iter()
                .position(|file| file["name"] == name)
                .unwrap()
        };

        // The manifest's hash for a file SHA256SUMS lists differs from
        // SHA256SUMS's, though the file matches the manifest.
        let mut changed = files.clone();
        changed.insert(store.into(), b"other store".to_vec());
        let project = ProjectRelease::serve(changed.clone()).await;
        let mut manifest = project.manifest();
        let sums = files["SHA256SUMS"].clone();
        let at = index(&manifest, "SHA256SUMS");
        manifest["files"][at]["sha256"] = data_encoding::HEXLOWER
            .encode(&Sha256::digest(&sums))
            .into();
        manifest["files"][at]["size"] = sums.len().into();
        let (result, release, _temp) = fetch_signed_manifest(&manifest).await;
        let detail = result.unwrap_err().detail.unwrap();
        assert!(
            detail.contains(&format!("disagree about {store}")),
            "{detail}"
        );
        assert_eq!(std::fs::read_dir(release.path()).unwrap().count(), 0);
        drop(project);

        // A file whose bytes don't match the manifest.
        let project = ProjectRelease::serve_with(
            files.clone(),
            HashMap::from([(verity.to_owned(), b"VERITY".to_vec())]),
        )
        .await;
        let (result, release, _temp) = fetch_signed_manifest(&project.manifest()).await;
        let detail = result.unwrap_err().detail.unwrap();
        assert!(
            detail.contains(&format!("{verity} doesn't match the release manifest")),
            "{detail}"
        );
        assert!(partials(&release).is_empty());
        assert_eq!(std::fs::read_dir(release.path()).unwrap().count(), 0);

        // A file the node needs that the manifest doesn't list.
        let mut manifest = project.manifest();
        let at = index(&manifest, verity);
        manifest["files"].as_array_mut().unwrap().remove(at);
        let (result, release, _temp) = fetch_signed_manifest(&manifest).await;
        let detail = result.unwrap_err().detail.unwrap();
        assert!(
            detail.contains(&format!("{verity} isn't in the release manifest")),
            "{detail}"
        );
        assert_eq!(std::fs::read_dir(release.path()).unwrap().count(), 0);
    }

    #[tokio::test]
    async fn a_manifest_release_never_redirects_to_http() {
        let files = project_files();
        let (plain, plain_server) = release_server(files.clone()).await;
        let verity = "anastro_7_00000000-0000-0000-0000-000000000001.verity.raw";
        let (download_origin, download_server) = https_server(
            files
                .iter()
                .map(|(name, bytes)| {
                    let served = if name == verity {
                        Served::Redirect(format!("{plain}{name}"))
                    } else {
                        Served::File(bytes.clone())
                    };
                    (format!("/download/v7/{name}"), served)
                })
                .collect(),
        )
        .await;
        let project = ProjectRelease {
            files,
            downloads: download_origin,
            assets: String::new(),
            servers: vec![download_server, plain_server],
        };
        let (result, release, _temp) = fetch_signed_manifest(&project.manifest()).await;
        let detail = result.unwrap_err().detail.unwrap();
        assert!(detail.contains("release redirect leaves https"), "{detail}");
        assert!(partials(&release).is_empty());
        assert_eq!(std::fs::read_dir(release.path()).unwrap().count(), 0);
    }

    #[test]
    fn manifest_downloads_follow_redirects_only_to_https() {
        let base = reqwest::Url::parse("https://releases.example/v7/").unwrap();
        let url = |raw: &str| reqwest::Url::parse(raw).unwrap();
        let other = url("https://objects.githubusercontent.example/x?sig=1");
        check_redirect(Redirects::AnyHttps, &other, "f").unwrap();
        assert!(check_redirect(Redirects::SameOrigin(&base), &other, "f").is_err());
        check_redirect(
            Redirects::SameOrigin(&base),
            &url("https://releases.example/y"),
            "f",
        )
        .unwrap();
        for (next, expected) in [
            ("http://objects.githubusercontent.example/x", "leaves https"),
            (
                "https://u:p@objects.githubusercontent.example/x",
                "credentials",
            ),
            ("https://objects.githubusercontent.example/x#y", "fragment"),
        ] {
            let detail = check_redirect(Redirects::AnyHttps, &url(next), "f")
                .unwrap_err()
                .detail
                .unwrap();
            assert!(detail.contains(expected), "{next}: {detail}");
        }
    }

    #[tokio::test]
    async fn freshness_rejection_precedes_release_publication() {
        for (floor, expected) in [(order(1, 3), "is older than"), (order(1, 2), "replay")] {
            let (files, signer) = signed_release(true, false, 0);
            let temp = tempfile::tempdir().unwrap();
            let root = temp.path().canonicalize().unwrap();
            let (result, release, server) = fetch_test_release_at_floor(
                &root,
                files,
                signer,
                &release_limits(),
                floor,
                None,
                None,
            )
            .await;
            let error = result.unwrap_err();
            assert_eq!(error.status, StatusCode::CONFLICT);
            assert!(
                error.detail.unwrap().contains(expected),
                "expected {expected} freshness failure"
            );
            assert_eq!(std::fs::read_dir(release.path()).unwrap().count(), 0);
            server.abort();
        }
    }

    #[test]
    fn verified_uki_sysupdate_child() {
        let Some(definitions) = std::env::var_os("ANASTRO_VERIFIED_UKI_SYSUPDATE_DEFINITIONS")
        else {
            return;
        };
        let definitions = PathBuf::from(definitions);
        let mut source = None;
        for transfer in ["10-uki.transfer", "15-verity.transfer", "20-store.transfer"] {
            let text = std::fs::read_to_string(definitions.join(transfer)).unwrap();
            let path = text
                .lines()
                .find_map(|line| line.strip_prefix("Path="))
                .unwrap();
            assert_eq!(source.get_or_insert_with(|| path.to_owned()), path);
        }

        let source = PathBuf::from(source.unwrap());
        assert!(
            source
                .parent()
                .is_some_and(|parent| parent.ends_with(SYSUPDATE_STAGING_ROOT)),
            "sysupdate source escaped the private stage: {}",
            source.display()
        );
        assert!(
            source
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with(SYSUPDATE_STAGING_PREFIX)),
            "sysupdate source is not a published stage: {}",
            source.display()
        );
        assert_eq!(
            std::fs::read(source.join("anastro_7.efi")).unwrap(),
            include_bytes!("../../../config/tests/signed-uki-x86_64-release-7.efi")
        );
        assert_eq!(
            std::fs::read(source.join("anastro_7_00000000-0000-0000-0000-000000000001.store.raw"))
                .unwrap(),
            b"store"
        );
        assert_eq!(
            std::fs::read(source.join("anastro_7_00000000-0000-0000-0000-000000000001.verity.raw"))
                .unwrap(),
            b"verity"
        );
        std::fs::write(
            definitions.join("observed-verified-uki"),
            source.to_string_lossy().as_bytes(),
        )
        .unwrap();
    }

    #[tokio::test]
    async fn verified_uki_bytes_are_pinned_before_sysupdate_reopens_paths() {
        let (files, signer) = signed_release(true, false, 0);
        let limits = release_limits();
        let temp = SecureTestDirectory::create().unwrap();
        let (result, release, server) =
            fetch_test_release_in(temp.path(), files, signer, &limits).await;
        let verified = result.expect("the real signed UKI must pass M7 admission");
        let root = temp.path().to_owned();
        let downloads = root.join("downloads");
        let moved = root.join("verified-downloads");
        let control = StagingControl {
            deadline: UpgradeDeadline::after(Duration::from_secs(30)),
            cancelled: Arc::new(AtomicBool::new(false)),
            hook: None,
        };
        let staged = StagedRelease::create(&downloads, &release, &verified, &limits, &control)
            .expect("M8 must stage the admitted descriptors and hashes");

        std::fs::rename(&downloads, &moved).unwrap();
        let attacker_release = downloads.join("7");
        std::fs::create_dir_all(&attacker_release).unwrap();
        for name in [
            "anastro_7.efi",
            "anastro_7_00000000-0000-0000-0000-000000000001.store.raw",
            "anastro_7_00000000-0000-0000-0000-000000000001.verity.raw",
        ] {
            std::fs::write(attacker_release.join(name), b"attacker replacement").unwrap();
        }

        let helper = root.join("verified-uki-test-helper");
        symlink(std::env::current_exe().unwrap(), &helper).unwrap();
        let sysupdate = root.join("fake-verified-uki-sysupdate");
        std::fs::write(
            &sysupdate,
            "#!/bin/sh\n\
             set -eu\n\
             test \"$2\" = update\n\
             export ANASTRO_VERIFIED_UKI_SYSUPDATE_DEFINITIONS=\"${1#--definitions=}\"\n\
             exec \"$(dirname \"$0\")/verified-uki-test-helper\" --exact \
             node::upgrade::download_tests::verified_uki_sysupdate_child --nocapture\n",
        )
        .unwrap();
        std::fs::set_permissions(&sysupdate, std::fs::Permissions::from_mode(0o700)).unwrap();
        let definitions = root.join("run/verified-uki-sysupdate.d");
        let (mut completion, receiver) = tokio::sync::oneshot::channel();

        run_sysupdate(
            &sysupdate,
            &definitions,
            &staged,
            Path::new("/dev/fake-disk"),
            "7",
            &mut completion,
            UpgradeDeadline::after(Duration::from_secs(30)),
        )
        .await
        .unwrap();
        drop(receiver);

        let observed = std::fs::read_to_string(definitions.join("observed-verified-uki")).unwrap();
        assert_eq!(Path::new(&observed), staged.path);
        assert!(!observed.starts_with(downloads.to_str().unwrap()));
        staged.cleanup().unwrap();
        release.cleanup().unwrap();
        server.abort();
        temp.cleanup().unwrap();
    }

    #[tokio::test]
    async fn duplicate_manifest_names_are_rejected_consistently() {
        let (mut files, _) = signed_release(true, false, 0);
        let mut sums = String::from_utf8(files.remove("SHA256SUMS").unwrap()).unwrap();
        sums.push_str(&format!("{}  anastro_7.efi\n", "0".repeat(64)));
        let key = SecretKey::generate();
        let signature = ReleaseSignature {
            pq: None,
            signer: key.public().to_string(),
            signature: data_encoding::HEXLOWER
                .encode(&key.sign(&release_message(sums.as_bytes())).to_bytes()),
        };
        files.insert("SHA256SUMS".into(), sums.into_bytes());
        files.insert(
            "SHA256SUMS.sig".into(),
            serde_json::to_vec(&signature).unwrap(),
        );
        let (result, release, server, _temp) =
            fetch_test_release(files, signature.signer, &release_limits()).await;
        let message = result.unwrap_err().detail.unwrap();
        assert!(message.contains("duplicate artifact"), "{message}");
        assert!(partials(&release).is_empty());
        server.abort();
    }

    #[tokio::test]
    async fn operator_signature_cannot_authorize_arbitrary_uki_bytes() {
        let (mut files, _) = signed_release(true, false, 0);
        let uki = b"uki".to_vec();
        let uki_hash = data_encoding::HEXLOWER.encode(&Sha256::digest(&uki));
        files.insert("anastro_7.efi".into(), uki);
        let mut security: serde_json::Value =
            serde_json::from_slice(&files[RELEASE_SECURITY_FILE]).unwrap();
        security["uki_sha256"] = serde_json::Value::String(uki_hash);
        files.insert(
            RELEASE_SECURITY_FILE.into(),
            serde_json::to_vec(&security).unwrap(),
        );
        let mut sums = String::new();
        for name in [
            "anastro_7.efi",
            "anastro_7_00000000-0000-0000-0000-000000000001.store.raw",
            "anastro_7_00000000-0000-0000-0000-000000000001.verity.raw",
            RELEASE_SECURITY_FILE,
        ] {
            sums.push_str(&format!(
                "{}  {name}\n",
                data_encoding::HEXLOWER.encode(&Sha256::digest(&files[name]))
            ));
        }
        let key = SecretKey::generate();
        let signature = ReleaseSignature {
            pq: None,
            signer: key.public().to_string(),
            signature: data_encoding::HEXLOWER
                .encode(&key.sign(&release_message(sums.as_bytes())).to_bytes()),
        };
        files.insert("SHA256SUMS".into(), sums.into_bytes());
        files.insert(
            "SHA256SUMS.sig".into(),
            serde_json::to_vec(&signature).unwrap(),
        );

        let (result, release, server, _temp) =
            fetch_test_release(files, signature.signer, &release_limits()).await;
        let message = result.unwrap_err().detail.unwrap();
        assert!(message.contains("PE/COFF"), "{message}");
        assert!(partials(&release).is_empty());
        server.abort();
    }

    #[tokio::test]
    async fn node_rejects_signed_uki_relabelled_as_a_higher_generation() {
        let (mut files, _) = signed_release(true, false, 0);
        let mut security: serde_json::Value =
            serde_json::from_slice(&files[RELEASE_SECURITY_FILE]).unwrap();
        assert_eq!(security["epoch"], 1);
        assert_eq!(security["generation"], 2);
        security["generation"] = 3.into();
        files.insert(
            RELEASE_SECURITY_FILE.into(),
            serde_json::to_vec(&security).unwrap(),
        );

        let mut sums = String::new();
        for name in [
            "anastro_7.efi",
            "anastro_7_00000000-0000-0000-0000-000000000001.store.raw",
            "anastro_7_00000000-0000-0000-0000-000000000001.verity.raw",
            RELEASE_SECURITY_FILE,
        ] {
            sums.push_str(&format!(
                "{}  {name}\n",
                data_encoding::HEXLOWER.encode(&Sha256::digest(&files[name]))
            ));
        }
        let key = SecretKey::generate();
        let signature = ReleaseSignature {
            pq: None,
            signer: key.public().to_string(),
            signature: data_encoding::HEXLOWER
                .encode(&key.sign(&release_message(sums.as_bytes())).to_bytes()),
        };
        files.insert("SHA256SUMS".into(), sums.into_bytes());
        files.insert(
            "SHA256SUMS.sig".into(),
            serde_json::to_vec(&signature).unwrap(),
        );

        let (result, release, server, _temp) =
            fetch_test_release(files, signature.signer, &release_limits()).await;
        let message = result.unwrap_err().detail.unwrap();
        assert!(
            message.contains(".osrel identity does not match"),
            "{message}"
        );
        assert!(partials(&release).is_empty());
        server.abort();
    }

    #[tokio::test]
    async fn tampered_manifest_still_fails_signature_verification() {
        let (files, signer) = signed_release(true, true, 0);
        let (result, release, server, _temp) =
            fetch_test_release(files, signer, &release_limits()).await;
        let error = result.unwrap_err();
        assert_eq!(error.status, StatusCode::FORBIDDEN);
        assert!(error.detail.unwrap().contains("signature doesn't match"));
        assert!(partials(&release).is_empty());
        server.abort();
    }

    #[tokio::test]
    async fn hash_failure_does_not_publish_any_release_file() {
        let (mut files, signer) = signed_release(true, false, 0);
        files.insert("anastro_7.efi".into(), b"tampered".to_vec());
        let (result, release, server, _temp) =
            fetch_test_release(files, signer, &release_limits()).await;
        let message = result.unwrap_err().detail.unwrap();
        assert!(message.contains("doesn't match the release's SHA256SUMS"));
        assert_eq!(std::fs::read_dir(release.path()).unwrap().count(), 0);
        server.abort();
    }

    #[tokio::test]
    async fn m7_security_metadata_is_required() {
        let (files, signer) = signed_release(false, false, 0);
        let (result, release, server, _temp) =
            fetch_test_release(files, signer, &release_limits()).await;
        let message = result.unwrap_err().detail.unwrap();
        assert!(message.contains("ANASTRO-SECURITY.json isn't in"));
        assert!(partials(&release).is_empty());
        server.abort();
    }

    #[tokio::test]
    async fn m7_security_metadata_is_bounded() {
        let (files, signer) = signed_release(true, false, 2048);
        let mut limits = release_limits();
        limits.max_manifest_bytes = 1024;
        let (result, release, server, _temp) = fetch_test_release(files, signer, &limits).await;
        let message = result.unwrap_err().detail.unwrap();
        assert!(
            message.contains("ANASTRO-SECURITY.json")
                && message.contains("Content-Length")
                && message.contains("1024-byte limit"),
            "{message}"
        );
        assert!(partials(&release).is_empty());
        server.abort();
    }
}
