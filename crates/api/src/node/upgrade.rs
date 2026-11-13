//! A/B upgrades (§9.3): machined downloads a release that one of the
//! cluster's operator keys signed (`SHA256SUMS.sig` over `SHA256SUMS`) and
//! checks every file against the sums; systemd-sysupdate then writes the
//! checked copy's store and hash partitions into the inactive slot and its
//! UKI onto the ESP with three boot tries, and the node reboots into it. The new version is kept once
//! it's healthy (the image's `anastro-healthy` unit); otherwise systemd-boot
//! falls back on its own.

use std::os::fd::OwnedFd;
use std::path::{Component, Path, PathBuf};

use anastro_api_types::{Problem, ReleaseSignature, UpgradeRequest, UpgradeResult};
use anastro_config::apply::{RELEASE_SECURITY_FILE, release_message, validate_release_security};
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
        (status = 409, description = "This node can't be upgraded, or etcd would lose quorum while it reboots", body = Problem),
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
    let trusted = state
        .config
        .config()
        .map(|c| c.cluster.operator_keys)
        .unwrap_or_default();
    let release = ReleaseDirectory::create(&layout.downloads, &version).map_err(internal)?;
    tracing::info!(from = ?from, to = req.version, url = req.url, "upgrading");
    let written = async {
        fetch(&req.url, &version, &release, &trusted).await?;
        write(layout, &release.path(), &disk, version.as_str()).await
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

/// An opened release directory and its opened downloads parent. All mutation
/// stays relative to these descriptors, even if their pathnames are replaced.
struct ReleaseDirectory {
    downloads: OwnedFd,
    directory: OwnedFd,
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

        Ok(Self {
            downloads,
            directory,
            downloads_path: downloads_path.to_owned(),
            version: version.clone(),
        })
    }

    fn path(&self) -> PathBuf {
        self.downloads_path.join(self.version.as_str())
    }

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

    fn read_file(&self, name: &str) -> anyhow::Result<Vec<u8>> {
        use std::io::Read as _;

        use rustix::fs::{Mode, OFlags};

        anyhow::ensure!(
            expected_release_file(&self.version, name).is_some(),
            "{name:?} isn't an expected release artifact"
        );
        let fd = rustix::fs::openat(
            &self.directory,
            name,
            OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .with_context(|| format!("opening release artifact {name}"))?;
        let mut file = std::fs::File::from(fd);
        let mut contents = Vec::new();
        file.read_to_end(&mut contents)
            .with_context(|| format!("reading release artifact {name}"))?;
        Ok(contents)
    }

    fn cleanup(self) -> anyhow::Result<()> {
        let version = parse_persisted_release_version(self.version.as_str())?;
        quarantine_and_remove(&self.downloads, &version, Some(&self.directory))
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
}

fn expected_release_file(version: &ReleaseVersion, name: &str) -> Option<ReleaseFile> {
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

    let mut seen = [false; 3];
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

/// Download the release into `dir` and check it: `SHA256SUMS` signed by one
/// of `trusted`, and the UKI and the store and hash partitions' images it
/// lists, by their sums.
async fn fetch(
    url: &str,
    version: &ReleaseVersion,
    dir: &ReleaseDirectory,
    trusted: &[String],
) -> Result<(), ApiError> {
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
            format!(
                "the release isn't signed ({e}); sign it with `anastroctl cluster release sign`"
            ),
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

    let entries: Vec<(String, &str)> = sums
        .lines()
        .filter_map(|l| {
            let (hash, file) = l.split_once(char::is_whitespace)?;
            Some((
                hash.to_ascii_lowercase(),
                file.trim_start().trim_start_matches('*'),
            ))
        })
        .collect();
    // The partition images' names carry their partitions' UUIDs:
    // anastro_<version>_<uuid>.{store,verity}.raw.
    let prefix = format!("anastro_{}_", version.as_str());
    let image = |kind: &str| {
        let suffix = format!(".{kind}.raw");
        entries
            .iter()
            .find(|(_, f)| {
                f.strip_prefix(&prefix)
                    .and_then(|r| r.strip_suffix(&suffix))
                    .is_some_and(|u| {
                        u.len() == 36 && u.chars().all(|c| c.is_ascii_hexdigit() || c == '-')
                    })
            })
            .map(|(_, f)| f.to_string())
            .unwrap_or_else(|| format!("{prefix}<uuid>{suffix}"))
    };
    for name in [
        format!("anastro_{}.efi", version.as_str()),
        image("store"),
        image("verity"),
        RELEASE_SECURITY_FILE.to_owned(),
    ] {
        let want = entries
            .iter()
            .find_map(|(hash, file)| (*file == name).then(|| hash.clone()))
            .ok_or_else(|| {
                ApiError::new(
                    StatusCode::BAD_GATEWAY,
                    format!("{name} isn't in the release's SHA256SUMS"),
                )
            })?;
        let mut resp = get(&name).await?;
        let mut file = tokio::fs::File::from_std(dir.create_file(&name).map_err(internal)?);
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
    let security = dir.read_file(RELEASE_SECURITY_FILE).map_err(internal)?;
    validate_release_security(sums.as_bytes(), &security, Some(version.as_str())).map_err(
        |error| {
            ApiError::new(
                StatusCode::BAD_GATEWAY,
                format!("release image security: {error}"),
            )
        },
    )?;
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
    use std::io::Write as _;
    use std::os::unix::fs::symlink;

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
}
