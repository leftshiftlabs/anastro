//! A/B upgrades (§9.3): machined downloads a release that one of the
//! cluster's operator keys signed (`SHA256SUMS.sig` over `SHA256SUMS`) and
//! checks every file against the sums; systemd-sysupdate then writes the
//! checked copy's store and hash partitions into the inactive slot and its
//! UKI onto the ESP with three boot tries, and the node reboots into it. The new version is kept once
//! it's healthy (the image's `anastro-healthy` unit); otherwise systemd-boot
//! falls back on its own.

use std::io;
use std::os::fd::OwnedFd;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anastro_api_types::{Problem, ReleaseSignature, UpgradeRequest, UpgradeResult};
use anastro_config::ReleaseDownload;
use anastro_config::apply::{RELEASE_SECURITY_FILE, release_message, validate_release_security};
use anyhow::Context as _;
use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use futures::{StreamExt as _, stream};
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

    let disk = boot_disk().map_err(|e| {
        ApiError::new(
            StatusCode::CONFLICT,
            format!("finding the boot disk: {e:#}"),
        )
    })?;
    let config = state.config.config().unwrap_or_default();
    let trusted = config.cluster.operator_keys;
    let limits = DownloadLimits::from(&config.upgrade.download);
    let release = ReleaseDirectory::create(&layout.downloads, &version).map_err(internal)?;
    tracing::info!(from = ?from, to = req.version, url = req.url, "upgrading");
    let written = async {
        fetch(&req.url, &version, &release, &trusted, &limits).await?;
        write(layout, &release, &disk, version.as_str()).await
    }
    .await;
    let cleaned = release.cleanup();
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
        .chunks_exact(2)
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

fn parse_persisted_release_version(raw: &str) -> anyhow::Result<ReleaseVersion> {
    ReleaseVersion::parse(raw)
        .map_err(|error| anyhow::anyhow!("persisted release version {raw:?}: {error}"))
}

const PARTIAL_PREFIX: &str = ".anastro-download-";
const PARTIAL_SUFFIX: &str = ".partial";
const SYSUPDATE_RELEASE_SOURCE: &str = "/proc/self/fd/0";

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
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |current| {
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
async fn fetch(
    url: &str,
    version: &ReleaseVersion,
    release: &ReleaseDirectory,
    trusted: &[String],
    limits: &DownloadLimits,
) -> Result<(), ApiError> {
    remove_stale_partials(&release.directory).map_err(internal)?;
    let base = release_url(url)?;
    let http = release_client(&base, limits)?;
    let context = DownloadContext::new(Arc::new(FilesystemFreeSpace));
    let operation = fetch_bounded(&http, &base, version, release, trusted, limits, context);
    tokio::time::timeout(limits.total_timeout, operation)
        .await
        .map_err(|_| bad_gateway("release download exceeded its total time limit"))?
}

async fn fetch_bounded(
    http: &reqwest::Client,
    base: &reqwest::Url,
    version: &ReleaseVersion,
    release: &ReleaseDirectory,
    trusted: &[String],
    limits: &DownloadLimits,
    context: Arc<DownloadContext>,
) -> Result<(), ApiError> {
    let sums_file = download(
        http,
        base,
        "SHA256SUMS",
        release,
        limits.max_manifest_bytes,
        limits,
        Arc::clone(&context),
    )
    .await?;
    let sums = sums_file.read().map_err(internal)?;
    let sig_file = download(
        http,
        base,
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
    let sig: ReleaseSignature = serde_json::from_slice(&sig_file.read().map_err(internal)?)
        .map_err(|error| {
            ApiError::new(StatusCode::FORBIDDEN, format!("SHA256SUMS.sig: {error}"))
        })?;
    verify_signature(
        trusted,
        &sig.signer,
        &sig.signature,
        &release_message(&sums),
        "release's SHA256SUMS",
    )?;

    let sums_text = String::from_utf8_lossy(&sums);
    let entries: Vec<(String, &str)> = sums_text
        .lines()
        .filter_map(|line| {
            let (hash, file) = line.split_once(char::is_whitespace)?;
            (hash.len() == 64 && hash.bytes().all(|byte| byte.is_ascii_hexdigit())).then(|| {
                (
                    hash.to_ascii_lowercase(),
                    file.trim_start().trim_start_matches('*'),
                )
            })
        })
        .collect();
    let prefix = format!("anastro_{}_", version.as_str());
    let image = |kind: &str| {
        let suffix = format!(".{kind}.raw");
        entries
            .iter()
            .find(|(_, file)| {
                file.strip_prefix(&prefix)
                    .and_then(|rest| rest.strip_suffix(&suffix))
                    .is_some_and(|uuid| uuid::Uuid::parse_str(uuid).is_ok())
            })
            .map(|(_, file)| file.to_string())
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
                .iter()
                .find_map(|(hash, file)| (*file == name).then(|| hash.clone()))
                .ok_or_else(|| bad_gateway(format!("{name} isn't in the release's SHA256SUMS")))?;
            let max_bytes = if name == RELEASE_SECURITY_FILE {
                limits.max_manifest_bytes
            } else {
                limits.max_artifact_bytes
            };
            Ok((name, hash, max_bytes))
        })
        .collect::<Result<Vec<_>, ApiError>>()?;

    let downloads = stream::iter(wanted.into_iter().map(|(name, wanted_hash, max_bytes)| {
        let context = Arc::clone(&context);
        async move {
            let staged = download(http, base, &name, release, max_bytes, limits, context).await?;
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
    validate_release_security(&sums, &security, Some(version.as_str()))
        .map_err(|error| bad_gateway(format!("release image security: {error}")))?;

    sums_file.publish(release, "SHA256SUMS")?;
    sig_file.publish(release, "SHA256SUMS.sig")?;
    for (name, staged) in artifacts {
        staged.publish(release, &name)?;
    }
    Ok(())
}

async fn download(
    http: &reqwest::Client,
    base: &reqwest::Url,
    name: &str,
    release: &ReleaseDirectory,
    max_bytes: u64,
    limits: &DownloadLimits,
    context: Arc<DownloadContext>,
) -> Result<StagedDownload, ApiError> {
    let artifact_url = base
        .join(name)
        .map_err(|error| bad_gateway(format!("fetching {name}: {error}")))?;
    let response = tokio::time::timeout(limits.first_byte_timeout, http.get(artifact_url).send())
        .await
        .map_err(|_| bad_gateway(format!("fetching {name}: first-byte timeout")))?
        .and_then(reqwest::Response::error_for_status)
        .map_err(|error| bad_gateway(format!("fetching {name}: {error}")))?;
    check_headers(&response, limits, name)?;
    if let Some(length) = response.content_length()
        && length > max_bytes
    {
        return Err(bad_gateway(format!(
            "fetching {name}: Content-Length {length} exceeds the {max_bytes}-byte limit"
        )));
    }
    if let Some(length) = response.content_length() {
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

    let reservation = response.content_length().unwrap_or(max_bytes);
    let _reservation =
        context.reserve(&release.directory, reservation, limits.min_free_bytes, name)?;
    let (partial, file) = release.create_partial_file().map_err(internal)?;
    let mut writer = tokio::fs::File::from_std(file);
    let declared = response.content_length();
    let mut response = response;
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
    url.set_query(None);
    url.set_fragment(None);
    if !url.path().ends_with('/') {
        let path = format!("{}/", url.path());
        url.set_path(&path);
    }
    Ok(url)
}

fn release_client(
    base: &reqwest::Url,
    limits: &DownloadLimits,
) -> Result<reqwest::Client, ApiError> {
    let scheme = base.scheme().to_owned();
    let host = base.host_str().unwrap_or_default().to_owned();
    let port = base.port_or_known_default();
    let max_redirects = limits.max_redirects;
    let redirect = reqwest::redirect::Policy::custom(move |attempt| {
        let same_origin = attempt.url().scheme() == scheme
            && attempt.url().host_str() == Some(host.as_str())
            && attempt.url().port_or_known_default() == port;
        if !same_origin {
            attempt.error("release redirect leaves its origin")
        } else if attempt.previous().len() > max_redirects {
            attempt.error("too many release redirects")
        } else {
            attempt.follow()
        }
    });
    reqwest::Client::builder()
        .no_proxy()
        .no_gzip()
        .no_brotli()
        .no_deflate()
        .no_zstd()
        .retry(reqwest::retry::never())
        .redirect(redirect)
        .referer(false)
        .connect_timeout(limits.connect_timeout)
        .http1_max_headers(limits.max_headers)
        .http2_max_header_list_size(limits.max_header_bytes as u32)
        .pool_max_idle_per_host(limits.max_concurrent)
        .build()
        .map_err(|error| internal(format!("release HTTP client: {error}")))
}

fn check_headers(
    response: &reqwest::Response,
    limits: &DownloadLimits,
    name: &str,
) -> Result<(), ApiError> {
    if response.headers().len() > limits.max_headers {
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
    Ok(())
}

#[cfg(test)]
mod release_security_tests {
    use super::*;

    #[test]
    fn release_admission_rejects_unsigned_or_incomplete_images() {
        let hash = "a".repeat(64);
        let sums = format!(
            "{hash}  anastro_4.efi\n{}  {RELEASE_SECURITY_FILE}\n",
            "b".repeat(64)
        );
        let valid = format!(
            r#"{{"format":1,"version":"4","secure_boot":true,"pcrs":[7,11],"epoch":2,"policy_refs":["anastro-epoch-1","anastro-epoch-2"],"uki":"anastro_4.efi","uki_sha256":"{hash}"}}"#
        );
        assert!(validate_release_security(sums.as_bytes(), valid.as_bytes(), Some("4")).is_ok());
        assert!(
            validate_release_security(
                format!("{sums}{}  UNSIGNED-SIGNING-INPUT\n", "c".repeat(64)).as_bytes(),
                valid.as_bytes(),
                Some("4")
            )
            .is_err()
        );
        assert!(
            validate_release_security(
                sums.as_bytes(),
                valid.replace("[7,11]", "[7]").as_bytes(),
                Some("4")
            )
            .is_err()
        );
    }
}

/// Write the checked release with systemd-sysupdate.
async fn write(
    layout: &Layout,
    release: &ReleaseDirectory,
    disk: &Path,
    version: &str,
) -> Result<(), ApiError> {
    let dir = layout.run_dir.join("sysupdate.d");
    run_sysupdate(&layout.sysupdate, &dir, release, disk, version).await
}

async fn run_sysupdate(
    sysupdate: &Path,
    definitions: &Path,
    release: &ReleaseDirectory,
    disk: &Path,
    version: &str,
) -> Result<(), ApiError> {
    // Keep the checked directory behind fd 0 in sysupdate. `Stdio` performs
    // the child-only remapping across exec, while both the original and this
    // duplicate remain close-on-exec in this multithreaded parent.
    let inherited = rustix::io::fcntl_dupfd_cloexec(&release.directory, 0).map_err(internal)?;
    write_transfers(definitions, Path::new(SYSUPDATE_RELEASE_SOURCE), disk).map_err(internal)?;
    let out = Command::new(sysupdate)
        .arg(format!("--definitions={}", definitions.display()))
        .args(["update", version])
        .stdin(std::process::Stdio::from(inherited))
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
mod tests {
    use std::io::{Read as _, Write as _};
    use std::os::fd::AsFd as _;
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
        for transfer in ["10-uki.transfer", "15-verity.transfer", "20-store.transfer"] {
            let text = std::fs::read_to_string(definitions.join(transfer)).unwrap();
            assert!(text.contains(&format!(
                "[Source]\nType=regular-file\nPath={SYSUPDATE_RELEASE_SOURCE}\n"
            )));
        }

        let stdin = std::io::stdin();
        let flags = rustix::io::fcntl_getfd(&stdin).unwrap();
        assert!(!flags.contains(rustix::io::FdFlags::CLOEXEC));
        for name in [
            format!("anastro_{}.efi", version().as_str()),
            artifact(&version(), "store"),
            artifact(&version(), "verity"),
        ] {
            let fd = rustix::fs::openat(
                stdin.as_fd(),
                name,
                rustix::fs::OFlags::RDONLY
                    | rustix::fs::OFlags::NOFOLLOW
                    | rustix::fs::OFlags::CLOEXEC,
                rustix::fs::Mode::empty(),
            )
            .unwrap();
            let mut bytes = Vec::new();
            std::fs::File::from(fd).read_to_end(&mut bytes).unwrap();
            assert_eq!(bytes, b"release");
        }
        std::fs::write(definitions.join("observed"), b"verified release").unwrap();
    }

    #[tokio::test]
    async fn sysupdate_reads_the_pinned_directory_after_a_path_swap() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp_root(&temp);
        let downloads = root.join("downloads");
        let moved = root.join("moved-downloads");
        let release = ReleaseDirectory::create(&downloads, &version()).unwrap();
        write_artifacts(&release);
        assert!(
            rustix::io::fcntl_getfd(&release.directory)
                .unwrap()
                .contains(rustix::io::FdFlags::CLOEXEC)
        );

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

        let helper = root.join("test-helper");
        symlink(std::env::current_exe().unwrap(), &helper).unwrap();
        let sysupdate = root.join("fake-sysupdate");
        std::fs::write(
            &sysupdate,
            "#!/bin/sh\n\
             set -eu\n\
             test \"$2\" = update\n\
             export ANASTRO_FAKE_SYSUPDATE_DEFINITIONS=\"${1#--definitions=}\"\n\
             exec \"$(dirname \"$0\")/test-helper\" --exact \
             node::upgrade::tests::fake_sysupdate_child --nocapture\n",
        )
        .unwrap();
        std::fs::set_permissions(&sysupdate, std::fs::Permissions::from_mode(0o700)).unwrap();
        let definitions = root.join("run/sysupdate.d");

        run_sysupdate(
            &sysupdate,
            &definitions,
            &release,
            Path::new("/dev/fake-disk"),
            version().as_str(),
        )
        .await
        .unwrap();

        assert_eq!(
            std::fs::read_to_string(definitions.join("observed")).unwrap(),
            "verified release"
        );
        assert!(
            rustix::io::fcntl_getfd(&release.directory)
                .unwrap()
                .contains(rustix::io::FdFlags::CLOEXEC)
        );
    }
}

#[cfg(test)]
mod download_tests {
    use std::collections::HashMap;
    use std::os::unix::fs::symlink;

    use anastro_iroh_transport::SecretKey;
    use axum::body::Body;
    use axum::extract::State as AxumState;
    use axum::http::{Request, Response};
    use axum::routing::get;
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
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
        let _ = rustls::crypto::ring::default_provider().install_default();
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

    fn response(headers: &str, body: &[u8]) -> Vec<u8> {
        let mut response = format!("HTTP/1.1 200 OK\r\n{headers}\r\n").into_bytes();
        response.extend_from_slice(body);
        response
    }

    async fn test_download(
        base: &reqwest::Url,
        release: &ReleaseDirectory,
        limits: &DownloadLimits,
        free: u64,
    ) -> Result<StagedDownload, ApiError> {
        let client = release_client(base, limits).unwrap();
        let context = DownloadContext::new(Arc::new(FixedFree(free)));
        download(
            &client,
            base,
            "artifact",
            release,
            limits.max_artifact_bytes,
            limits,
            context,
        )
        .await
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
    async fn accepts_an_artifact_at_the_exact_boundary() {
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
        assert!(message.contains("error following redirect"), "{message}");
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
        assert!(message.contains("error following redirect"), "{message}");
        server.abort();
        other_server.abort();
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

        let error = fetch(
            base.as_str(),
            &ReleaseVersion::parse("7").unwrap(),
            &release,
            &[],
            &limits,
        )
        .await
        .unwrap_err();

        assert!(
            error
                .detail
                .unwrap()
                .contains("release download exceeded its total time limit")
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
    async fn content_encoding_is_never_decompressed() {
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
        let staged = test_download(&base, &release, &limits(), 1024)
            .await
            .unwrap();
        assert_eq!(staged.read().unwrap(), body);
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
        let uki = b"uki".to_vec();
        let uki_hash = data_encoding::HEXLOWER.encode(&Sha256::digest(&uki));
        let mut security = format!(
            r#"{{"format":1,"version":"{version}","secure_boot":true,"pcrs":[7,11],"epoch":2,"policy_refs":["anastro-epoch-1","anastro-epoch-2"],"uki":"anastro_{version}.efi","uki_sha256":"{uki_hash}"}}"#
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
            max_artifact_bytes: 4096,
            max_release_bytes: 16384,
            max_manifest_bytes: 4096,
            ..limits()
        }
    }

    async fn fetch_test_release(
        files: HashMap<String, Vec<u8>>,
        signer: String,
        limits: &DownloadLimits,
    ) -> (
        Result<(), ApiError>,
        ReleaseDirectory,
        JoinHandle<()>,
        tempfile::TempDir,
    ) {
        let (base, server) = release_server(files).await;
        let temp = tempfile::tempdir().unwrap();
        let release = test_release(&temp);
        let client = release_client(&base, limits).unwrap();
        let context = DownloadContext::new(Arc::new(FixedFree(1 << 20)));
        let result = fetch_bounded(
            &client,
            &base,
            &ReleaseVersion::parse("7").unwrap(),
            &release,
            &[signer],
            limits,
            context,
        )
        .await;
        (result, release, server, temp)
    }

    #[tokio::test]
    async fn bounded_download_preserves_m7_security_admission() {
        let (files, signer) = signed_release(true, false, 0);
        let (result, release, server, _temp) =
            fetch_test_release(files, signer, &release_limits()).await;
        result.unwrap();
        assert_eq!(
            std::fs::read(release.path().join("anastro_7.efi")).unwrap(),
            b"uki"
        );
        assert!(release.path().join(RELEASE_SECURITY_FILE).is_file());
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
