//! Signed config delivery over the node API (§4.4, §4.5).

use std::collections::BTreeMap;
use std::path::Path;

#[cfg(any(target_os = "linux", target_os = "macos"))]
use std::path::PathBuf;

use anastro_api_types::machines::Host;
use anastro_api_types::{
    ActiveConfig, ChangeMode, ConfigApplied, ConfigChange, ConfigPlan, MaintenanceApplied,
    MaintenanceInfo, NodeHealth, NodeVersion, PostgresMode, PostgresStatus, ReleaseSignature,
    SignedConfig, UpgradeRequest, UpgradeResult,
};
use anastro_config::Repo;
use anastro_config::apply::{
    RELEASE_SECURITY_FILE, ReleaseSecurity, release_message, signed_message,
    validate_release_security,
};
use anastro_config::published::{
    MANIFEST_FILE, MANIFEST_SIGNATURE_FILE, MAX_MANIFEST_BYTES, MAX_MANIFEST_SIGNATURE_BYTES,
    ProjectKey, PublishedRelease, manifest_message, parse_published_release, tag_version,
};
use anastro_config::release::{MAX_UKI_BYTES, ReleaseManifest, parse_release_manifest};
use anastro_iroh_transport::{Method, NODE_ALPN, SecretKey, parse_ticket};
use anyhow::{Context as _, bail};

use crate::drain;
use crate::remote::{NodeRef, Session, problem};

/// The operator key. Unlike the device key it isn't created on use: a new key
/// isn't in anyone's `cluster.operator_keys`.
pub fn operator_key(path: &Path) -> anyhow::Result<SecretKey> {
    let key = anastro_iroh_transport::load_key(path)?;
    safe_operator_key(path, key)
}

/// Load or create an operator key, refusing keys published as test fixtures.
pub fn load_or_create_operator_key(path: &Path) -> anyhow::Result<SecretKey> {
    let key = anastro_iroh_transport::load_or_create_key(path)?;
    safe_operator_key(path, key)
}

/// A deploy or plan key for CI (§4.4): from `file` when given, else from the
/// `env` variable, whose value is the key's 32 bytes in hex (what
/// `cluster key deploy --secret` prints, for a CI secret store).
pub fn ci_key(file: Option<&Path>, env: &str) -> anyhow::Result<Option<SecretKey>> {
    ci_key_from(file, std::env::var(env).ok(), env)
}

/// `ci_key` with the variable's value given.
fn ci_key_from(
    file: Option<&Path>,
    value: Option<String>,
    env: &str,
) -> anyhow::Result<Option<SecretKey>> {
    let key = match (file, value.filter(|v| !v.trim().is_empty())) {
        (Some(path), _) => anastro_iroh_transport::load_key(path)?,
        (None, Some(hex)) => {
            let bytes = data_encoding::HEXLOWER_PERMISSIVE
                .decode(hex.trim().as_bytes())
                .ok()
                .and_then(|b| <[u8; 32]>::try_from(b).ok())
                .with_context(|| format!("{env}: expected a key as 64 hex characters"))?;
            SecretKey::from_bytes(&bytes)
        }
        (None, None) => return Ok(None),
    };
    if anastro_config::insecure_operator_key(&key.public().to_string()) {
        bail!("refusing a publicly known test key");
    }
    Ok(Some(key))
}

/// Make a deploy or plan key at `path` if there isn't one, and print its
/// public half for `cluster.<field>`, or with `secret` the key itself as hex
/// (`ANASTRO_DEPLOY_KEY`, `ANASTRO_PLAN_KEY`).
pub fn ci_key_command(path: &Path, secret: bool, ml_dsa: bool) -> anyhow::Result<()> {
    let key = anastro_iroh_transport::load_or_create_key(path)?;
    if secret {
        println!("{}", data_encoding::HEXLOWER.encode(&key.to_bytes()));
    } else if ml_dsa {
        println!("{}", ml_dsa_entry(&key));
    } else {
        println!("{}", key.public());
    }
    Ok(())
}

/// Whether a deploy key could sign these changes (§4.4), for `--dry-run`.
fn deploy_verdict(changes: &[ConfigChange]) {
    if changes.is_empty() {
        return;
    }
    let refused: Vec<&str> = changes
        .iter()
        .map(|c| c.path.as_str())
        .filter(|p| !anastro_config::apply::deploy_may_change(p))
        .collect();
    if refused.is_empty() {
        println!("  a deploy key can apply this");
    } else {
        println!("  needs an operator key: {}", refused.join(", "));
    }
}

/// A plan with a plan key (§4.4): each node's running config against the
/// repo's, diffed here, since a plan key signs nothing. The node's own checks
/// (signature, secrets, hardware) run when the config is applied.
pub async fn plan(session: &Session, repo: &Repo, names: &[String]) -> anyhow::Result<bool> {
    let mut ok = true;
    for node in leader_last(session, session.nodes(names)?).await {
        let running: ActiveConfig = session
            .call_node(Some(&node.name), Method::GET, "/v1/config", None)
            .await?;
        let running: anastro_config::Config = anastro_config::from_stored(&running.config)
            .with_context(|| format!("{}'s running config", node.name))?;
        let cfg = repo.node_config(&node.name)?;
        let issues = anastro_config::validate(&cfg);
        if !issues.is_empty() {
            for issue in issues {
                eprintln!("error nodes/{}.toml: {issue}", node.name);
            }
            bail!("the config repo isn't valid");
        }
        let changes: Vec<ConfigChange> = anastro_config::apply::diff(&running, &cfg)
            .iter()
            .map(|c| ConfigChange {
                path: c.path.clone(),
                mode: match c.mode {
                    anastro_config::apply::Mode::Live => ChangeMode::Live,
                    anastro_config::apply::Mode::Restart => ChangeMode::Restart,
                    anastro_config::apply::Mode::Reboot => ChangeMode::Reboot,
                    anastro_config::apply::Mode::Immutable => ChangeMode::Immutable,
                },
                old: c.old.clone(),
                new: c.new.clone(),
            })
            .collect();
        print_changes(&node.name, &changes);
        let immutable: Vec<&str> = changes
            .iter()
            .filter(|c| c.mode == ChangeMode::Immutable)
            .map(|c| c.path.as_str())
            .collect();
        if !immutable.is_empty() {
            ok = false;
            println!(
                "  refused: can't change on a running cluster: {}",
                immutable.join(", ")
            );
        }
        deploy_verdict(&changes);
    }
    Ok(ok)
}

fn safe_operator_key(path: &Path, key: SecretKey) -> anyhow::Result<SecretKey> {
    if anastro_config::insecure_operator_key(&key.public().to_string()) {
        bail!(
            "refusing the publicly known test operator key at {}; remove it and run `anastroctl cluster key operator` to generate a unique key",
            path.display()
        );
    }
    Ok(key)
}

/// A node's config from the repo, validated and signed: what `ANASTROCFG`
/// disks carry and `apply` sends. With `endpoints` (the control-plane nodes'
/// endpoint IDs), it's pinned to the node's, and the node may ask the others
/// for its secrets while it's sealed (§8.4).
pub fn sign_node(
    repo: &Repo,
    key: &SecretKey,
    node: &str,
    issued_at: i64,
    endpoints: &BTreeMap<String, String>,
) -> anyhow::Result<SignedConfig> {
    let cfg = repo.node_config(node)?;
    let issues = anastro_config::validate(&cfg);
    if !issues.is_empty() {
        for issue in issues {
            eprintln!("error nodes/{node}.toml: {issue}");
        }
        bail!("the config repo isn't valid");
    }
    // The control plane: peers that hold the cluster's secrets, and where a
    // worker's host agent registers. The node itself, which pins the config
    // to it. And on control-plane nodes the workers too: `apid` checks a
    // host agent's proof against its node's endpoint here (§2.3). Storage
    // nodes, whose gateways every node may use, and on them every node,
    // which the gateway admits (§12.5).
    let cp = |n: &str| cfg.cluster.control_plane.iter().any(|c| c == n);
    let storage = |n: &str| cfg.storage_nodes.contains_key(n);
    let endpoints = endpoints
        .iter()
        .filter(|(n, _)| cp(node) || storage(node) || cp(n) || storage(n) || *n == node)
        .map(|(n, id)| (n.clone(), id.clone()))
        .collect();
    Ok(sign(key, toml::to_string(&cfg)?, issued_at, endpoints))
}

/// Sign `dir/SHA256SUMS` into `dir/SHA256SUMS.sig` (§9.3).
const MAX_RELEASE_MANIFEST_BYTES: usize = 1 << 20;
const MAX_RELEASE_SECURITY_BYTES: usize = 1 << 20;
const MAX_RELEASE_STORE_BYTES: u64 = 64 << 30;
const MAX_RELEASE_VERITY_BYTES: u64 = 64 << 20;
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
const RELEASE_SIGNING_UNSUPPORTED: &str =
    "secure release signature publication is supported only on Linux and macOS";

#[cfg(test)]
pub fn sign_release(
    key: &SecretKey,
    dir: &Path,
    secure_boot_certificate: &Path,
    pcr_public_key: &Path,
) -> anyhow::Result<()> {
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        sign_release_with(key, dir, secure_boot_certificate, pcr_public_key, |_, _| {
            Ok(())
        })
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        let _ = (key, dir, secure_boot_certificate, pcr_public_key);
        bail!(RELEASE_SIGNING_UNSUPPORTED)
    }
}

/// Load the operator key only after the release publication lock is held, then
/// sign `dir/SHA256SUMS` into `dir/SHA256SUMS.sig` (§9.3).
pub fn sign_release_from_operator_key(
    operator_key_path: &Path,
    dir: &Path,
    secure_boot_certificate: &Path,
    pcr_public_key: &Path,
) -> anyhow::Result<()> {
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        let _ = (
            operator_key_path,
            dir,
            secure_boot_certificate,
            pcr_public_key,
        );
        bail!(RELEASE_SIGNING_UNSUPPORTED)
    }
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        let mut now = std::time::Instant::now;
        let mut wait = |duration| {
            std::thread::sleep(duration);
            Ok(())
        };
        sign_release_from_operator_key_unix_with(
            operator_key_path,
            dir,
            secure_boot_certificate,
            pcr_public_key,
            RELEASE_PUBLICATION_LOCK_TIMEOUT,
            &mut now,
            &mut wait,
        )
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[derive(Clone, Copy)]
enum ReleaseSignPoint {
    DirectoryOpened,
    BeforeInputOpen,
    BeforeSigning,
    BeforePublication,
}

#[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
fn sign_release_with<F>(
    key: &SecretKey,
    dir: &Path,
    secure_boot_certificate: &Path,
    pcr_public_key: &Path,
    mut checkpoint: F,
) -> anyhow::Result<()>
where
    F: FnMut(ReleaseSignPoint, &str) -> anyhow::Result<()>,
{
    sign_release_unix(
        key,
        dir,
        secure_boot_certificate,
        pcr_public_key,
        &mut checkpoint,
    )
}

#[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
fn sign_release_unix<F>(
    key: &SecretKey,
    dir: &Path,
    secure_boot_certificate: &Path,
    pcr_public_key: &Path,
    checkpoint: &mut F,
) -> anyhow::Result<()>
where
    F: FnMut(ReleaseSignPoint, &str) -> anyhow::Result<()>,
{
    let mut release_dir = ReleaseDirectory::open(dir)?;
    let _publication_lock = release_dir.lock_publication()?;
    release_dir.refresh_after_lock()?;
    sign_release_locked(
        key,
        dir,
        secure_boot_certificate,
        pcr_public_key,
        checkpoint,
        &mut release_dir,
    )
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn sign_release_from_operator_key_unix_with<N, W>(
    operator_key_path: &Path,
    dir: &Path,
    secure_boot_certificate: &Path,
    pcr_public_key: &Path,
    lock_timeout: std::time::Duration,
    now: &mut N,
    wait: &mut W,
) -> anyhow::Result<()>
where
    N: FnMut() -> std::time::Instant,
    W: FnMut(std::time::Duration) -> anyhow::Result<()>,
{
    let mut release_dir = ReleaseDirectory::open(dir)?;
    let _publication_lock = release_dir.lock_publication_with(lock_timeout, now, wait)?;
    release_dir.refresh_after_lock()?;

    // SecretKey zeroizes on drop. Keep it inside the locked scope and destroy
    // it before releasing the publication lock.
    let key = operator_key(operator_key_path)?;
    let result = sign_release_locked(
        &key,
        dir,
        secure_boot_certificate,
        pcr_public_key,
        &mut |_, _| Ok(()),
        &mut release_dir,
    );
    drop(key);
    result
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn sign_release_locked<F>(
    key: &SecretKey,
    dir: &Path,
    secure_boot_certificate: &Path,
    pcr_public_key: &Path,
    checkpoint: &mut F,
    release_dir: &mut ReleaseDirectory,
) -> anyhow::Result<()>
where
    F: FnMut(ReleaseSignPoint, &str) -> anyhow::Result<()>,
{
    checkpoint(ReleaseSignPoint::DirectoryOpened, "")?;

    let sums_path = dir.join("SHA256SUMS");
    checkpoint(ReleaseSignPoint::BeforeInputOpen, "SHA256SUMS")?;
    let mut sums_input = release_dir.open_input("SHA256SUMS")?;
    let sums = sums_input.read_bounded(MAX_RELEASE_MANIFEST_BYTES)?;

    let security_path = dir.join(RELEASE_SECURITY_FILE);
    checkpoint(ReleaseSignPoint::BeforeInputOpen, RELEASE_SECURITY_FILE)?;
    let mut security_input = Some(release_dir.open_input(RELEASE_SECURITY_FILE)?);
    let security = security_input
        .as_mut()
        .expect("security input was just opened")
        .read_bounded(MAX_RELEASE_SECURITY_BYTES)
        .with_context(|| {
            format!(
                "reading {}; run the external Secure Boot signer before the operator release signer",
                security_path.display()
            )
        })?;
    let manifest = parse_release_manifest(&sums).map_err(anyhow::Error::msg)?;
    let release_artifacts = release_artifacts(&manifest)?;
    let uki_name = release_artifacts
        .iter()
        .find(|artifact| artifact.kind == ReleaseArtifactKind::Uki)
        .expect("validated release has one UKI")
        .name;
    let mut artifacts = BTreeMap::new();
    for artifact in release_artifacts {
        let name = artifact.name;
        let wanted = manifest
            .get(name)
            .expect("validated release artifact came from the manifest");
        let mut input = if name == RELEASE_SECURITY_FILE {
            security_input
                .take()
                .expect("security metadata appears once in the parsed manifest")
        } else {
            checkpoint(ReleaseSignPoint::BeforeInputOpen, name)?;
            release_dir.open_input(name)?
        };
        let actual = input.sha256(artifact.max_bytes)?;
        if actual != wanted {
            bail!("release artifact {name} does not match SHA256SUMS");
        }
        artifacts.insert(name.to_owned(), input);
    }

    let uki = artifacts
        .get_mut(uki_name)
        .expect("UKI came from the parsed manifest")
        .read_bounded(MAX_UKI_BYTES)?;
    let mut secure_boot_certificate = PathInput::open(secure_boot_certificate)?;
    let secure_boot_certificate_bytes = secure_boot_certificate.read_bounded(1 << 20)?;
    let mut pcr_public_key = PathInput::open(pcr_public_key)?;
    let pcr_public_key_bytes = pcr_public_key.read_bounded(1 << 20)?;
    validate_release_security(
        &sums,
        &security,
        &uki,
        &secure_boot_certificate_bytes,
        &pcr_public_key_bytes,
        None,
        None,
    )
    .map_err(anyhow::Error::msg)?;

    checkpoint(ReleaseSignPoint::BeforeSigning, "")?;
    release_dir.ensure_snapshot_current(&sums_input, artifacts.values())?;
    secure_boot_certificate.ensure_current()?;
    pcr_public_key.ensure_current()?;

    let message = release_message(&sums);
    let sig = ReleaseSignature {
        signer: key.public().to_string(),
        signature: data_encoding::HEXLOWER.encode(&key.sign(&message).to_bytes()),
        pq: Some(pq_sign(key, &message)),
    };
    let out = dir.join("SHA256SUMS.sig");
    release_dir.ensure_snapshot_current(&sums_input, artifacts.values())?;
    release_dir
        .install_signature_while_locked(&serde_json::to_vec_pretty(&sig)?, || {
            checkpoint(ReleaseSignPoint::BeforePublication, "")?;
            release_dir.ensure_inputs_current(&sums_input, artifacts.values())?;
            secure_boot_certificate.ensure_current()?;
            pcr_public_key.ensure_current()
        })
        .with_context(|| format!("writing {}", out.display()))?;
    println!("signed {} with {}", sums_path.display(), sig.signer);
    Ok(())
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum ReleaseArtifactKind {
    Uki,
    Store,
    Verity,
    Security,
}

#[derive(Clone, Copy)]
struct ReleaseArtifact<'a> {
    kind: ReleaseArtifactKind,
    name: &'a str,
    max_bytes: u64,
}

fn release_artifacts(manifest: &ReleaseManifest) -> anyhow::Result<[ReleaseArtifact<'_>; 4]> {
    let ukis: Vec<_> = manifest
        .entries()
        .filter_map(|(name, _)| release_uki_version(name).map(|version| (name, version)))
        .collect();
    let [(uki_name, version)] = ukis.as_slice() else {
        bail!("SHA256SUMS must contain exactly one canonical release UKI");
    };

    let mut store_name = None;
    let mut verity_name = None;
    let mut security_name = None;
    for (name, _) in manifest.entries() {
        if name == *uki_name {
            continue;
        }
        let kind = if release_partition_name(name, version, "store") {
            &mut store_name
        } else if release_partition_name(name, version, "verity") {
            &mut verity_name
        } else if name == RELEASE_SECURITY_FILE {
            &mut security_name
        } else {
            bail!("SHA256SUMS contains unexpected release artifact {name:?}");
        };
        if kind.replace(name).is_some() {
            bail!("SHA256SUMS contains more than one release artifact of the same kind");
        }
    }

    let store_name = store_name.context("SHA256SUMS is missing the release store image")?;
    let verity_name = verity_name.context("SHA256SUMS is missing the release verity image")?;
    let security_name = security_name.context("SHA256SUMS is missing ANASTRO-SECURITY.json")?;
    Ok([
        ReleaseArtifact {
            kind: ReleaseArtifactKind::Uki,
            name: uki_name,
            max_bytes: MAX_UKI_BYTES as u64,
        },
        ReleaseArtifact {
            kind: ReleaseArtifactKind::Store,
            name: store_name,
            max_bytes: MAX_RELEASE_STORE_BYTES,
        },
        ReleaseArtifact {
            kind: ReleaseArtifactKind::Verity,
            name: verity_name,
            max_bytes: MAX_RELEASE_VERITY_BYTES,
        },
        ReleaseArtifact {
            kind: ReleaseArtifactKind::Security,
            name: security_name,
            max_bytes: MAX_RELEASE_SECURITY_BYTES as u64,
        },
    ])
}

fn release_uki_version(name: &str) -> Option<&str> {
    let version = name.strip_prefix("anastro_")?.strip_suffix(".efi")?;
    let mut bytes = version.bytes();
    let first = bytes.next()?;
    (version.len() <= 128
        && first.is_ascii_alphanumeric()
        && bytes.all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'+' | b'-')))
    .then_some(version)
}

fn release_partition_name(name: &str, version: &str, kind: &str) -> bool {
    let Some(rest) = name.strip_prefix(&format!("anastro_{version}_")) else {
        return false;
    };
    let Some(uuid) = rest.strip_suffix(&format!(".{kind}.raw")) else {
        return false;
    };
    uuid::Uuid::parse_str(uuid).is_ok_and(|parsed| parsed.hyphenated().to_string().as_str() == uuid)
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
const RELEASE_SIGNATURE_FILE: &str = "SHA256SUMS.sig";
#[cfg(any(target_os = "linux", target_os = "macos"))]
const RELEASE_SIGNATURE_TEMP_PREFIX: &str = ".SHA256SUMS.sig.";
#[cfg(any(target_os = "linux", target_os = "macos"))]
const RELEASE_SIGNATURE_STAGED_FILE: &str = "signature";
#[cfg(any(target_os = "linux", target_os = "macos"))]
const RELEASE_PUBLICATION_LOCK_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(2);
#[cfg(any(target_os = "linux", target_os = "macos"))]
const RELEASE_PUBLICATION_LOCK_INITIAL_RETRY: std::time::Duration =
    std::time::Duration::from_millis(10);
#[cfg(any(target_os = "linux", target_os = "macos"))]
const RELEASE_PUBLICATION_LOCK_MAX_RETRY: std::time::Duration =
    std::time::Duration::from_millis(100);

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ReleasePublicationPoint {
    TemporaryCreated,
    FileSynced,
    IdentityChecked,
    DestinationChecked,
    Published,
    PublishedIdentityChecked,
    BeforeDirectorySync,
    DirectorySynced,
}

/// A release directory held open across validation and signature publication.
/// All output mutations are relative to this descriptor, so replacing `path`
/// cannot redirect the write through a symlink or into another directory.
#[cfg(any(target_os = "linux", target_os = "macos"))]
struct ReleaseDirectory {
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    path: PathBuf,
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    directory: std::os::fd::OwnedFd,
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    opened: rustix::fs::Stat,
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
impl ReleaseDirectory {
    fn open(path: &Path) -> anyhow::Result<Self> {
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        {
            use rustix::fs::{Mode, OFlags};

            let directory = rustix::fs::open(
                path,
                OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                Mode::empty(),
            )
            .with_context(|| format!("opening release directory {}", path.display()))?;
            let opened = rustix::fs::fstat(&directory)
                .with_context(|| format!("checking release directory {}", path.display()))?;
            Ok(Self {
                path: path.to_owned(),
                directory,
                opened,
            })
        }
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn open_input(&self, name: &str) -> anyhow::Result<ReleaseInput> {
        use rustix::fs::{AtFlags, FileType, Mode, OFlags};

        let path = self.path.join(name);
        let file = rustix::fs::openat(
            &self.directory,
            name,
            OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .with_context(|| format!("opening release input {}", path.display()))?;
        let opened = rustix::fs::fstat(&file)
            .with_context(|| format!("checking release input {}", path.display()))?;
        anyhow::ensure!(
            FileType::from_raw_mode(opened.st_mode) == FileType::RegularFile,
            "release input {} is not a regular file",
            path.display()
        );
        anyhow::ensure!(
            opened.st_nlink == 1,
            "release input {} has hard links",
            path.display()
        );
        let entry = rustix::fs::statat(&self.directory, name, AtFlags::SYMLINK_NOFOLLOW)
            .with_context(|| format!("checking release input path {}", path.display()))?;
        ensure_same_file_state(
            &opened,
            &entry,
            &format!("release input {}", path.display()),
        )?;
        Ok(ReleaseInput {
            name: name.to_owned(),
            path,
            file: std::fs::File::from(file),
            opened,
        })
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn ensure_snapshot_current<'a>(
        &self,
        sums: &ReleaseInput,
        artifacts: impl Iterator<Item = &'a ReleaseInput>,
    ) -> anyhow::Result<()> {
        let current = rustix::fs::fstat(&self.directory)?;
        ensure_same_directory_state(&self.opened, &current, &self.path)?;
        self.ensure_inputs_current(sums, artifacts)
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn ensure_inputs_current<'a>(
        &self,
        sums: &ReleaseInput,
        artifacts: impl Iterator<Item = &'a ReleaseInput>,
    ) -> anyhow::Result<()> {
        self.ensure_current()?;
        sums.ensure_current(&self.directory)?;
        for artifact in artifacts {
            artifact.ensure_current(&self.directory)?;
        }
        Ok(())
    }

    #[cfg(test)]
    fn install_signature(&self, contents: &[u8]) -> anyhow::Result<()> {
        self.install_signature_with(contents, || Ok(()))
    }

    #[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
    fn install_signature_with<F>(&self, contents: &[u8], before_commit: F) -> anyhow::Result<()>
    where
        F: FnOnce() -> anyhow::Result<()>,
    {
        self.install_signature_checkpointed(contents, before_commit, |_, _| Ok(()))
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn install_signature_while_locked<F>(
        &self,
        contents: &[u8],
        before_commit: F,
    ) -> anyhow::Result<()>
    where
        F: FnOnce() -> anyhow::Result<()>,
    {
        self.install_signature_checkpointed_while_locked(contents, before_commit, |_, _| Ok(()))
    }

    #[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
    fn install_signature_checkpointed<F, C>(
        &self,
        contents: &[u8],
        before_commit: F,
        checkpoint: C,
    ) -> anyhow::Result<()>
    where
        F: FnOnce() -> anyhow::Result<()>,
        C: FnMut(ReleasePublicationPoint, &Path) -> anyhow::Result<()>,
    {
        let _lock = self.lock_publication()?;
        self.install_signature_checkpointed_while_locked(contents, before_commit, checkpoint)
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn install_signature_checkpointed_while_locked<F, C>(
        &self,
        contents: &[u8],
        before_commit: F,
        mut checkpoint: C,
    ) -> anyhow::Result<()>
    where
        F: FnOnce() -> anyhow::Result<()>,
        C: FnMut(ReleasePublicationPoint, &Path) -> anyhow::Result<()>,
    {
        use std::io::Write as _;

        use rustix::fs::{AtFlags, FileType, Mode};

        // The caller holds the pinned directory inode lock through staging,
        // publication, verification, cleanup, and the final fsync.
        let mut staging = self.create_staging()?;
        let temporary_path = self
            .path
            .join(&staging.name)
            .join(RELEASE_SIGNATURE_STAGED_FILE);
        let file = rustix::fs::openat(
            &staging.directory,
            RELEASE_SIGNATURE_STAGED_FILE,
            rustix::fs::OFlags::RDWR
                | rustix::fs::OFlags::CREATE
                | rustix::fs::OFlags::EXCL
                | rustix::fs::OFlags::NOFOLLOW
                | rustix::fs::OFlags::CLOEXEC,
            Mode::RUSR | Mode::WUSR,
        )
        .context("creating staged release signature")?;
        let created =
            rustix::fs::fstat(&file).context("checking newly staged release signature")?;
        staging.expect_entry(&created);
        checkpoint(ReleasePublicationPoint::TemporaryCreated, &temporary_path)?;

        (|| {
            rustix::fs::fchmod(&file, Mode::RUSR | Mode::WUSR)
                .context("setting release signature temporary file permissions")?;
            let mut file = std::fs::File::from(file);
            file.write_all(contents)
                .context("writing release signature temporary file")?;
            file.sync_all()
                .context("syncing release signature temporary file")?;

            let opened =
                rustix::fs::fstat(&file).context("checking release signature temporary file")?;
            anyhow::ensure!(
                FileType::from_raw_mode(opened.st_mode) == FileType::RegularFile,
                "release signature temporary file is not a regular file"
            );
            anyhow::ensure!(
                opened.st_mode & 0o7777 == 0o600,
                "release signature temporary file mode is not 0600"
            );
            anyhow::ensure!(
                opened.st_nlink == 1,
                "release signature temporary file has hard links"
            );
            checkpoint(ReleasePublicationPoint::FileSynced, &temporary_path)?;

            before_commit()?;
            self.ensure_current()?;

            let entry = rustix::fs::statat(
                &staging.directory,
                RELEASE_SIGNATURE_STAGED_FILE,
                AtFlags::SYMLINK_NOFOLLOW,
            )
            .context("checking release signature temporary path")?;
            ensure_same_file_state(&opened, &entry, "release signature temporary path")?;
            anyhow::ensure!(
                entry.st_nlink == 1,
                "release signature temporary file has hard links"
            );
            checkpoint(ReleasePublicationPoint::IdentityChecked, &temporary_path)?;
            let entry = rustix::fs::statat(
                &staging.directory,
                RELEASE_SIGNATURE_STAGED_FILE,
                AtFlags::SYMLINK_NOFOLLOW,
            )
            .context("rechecking release signature temporary path before publication")?;
            ensure_same_file_state(
                &opened,
                &entry,
                "release signature temporary path before publication",
            )?;
            Self::ensure_written_signature(&file, &opened, contents)?;
            self.ensure_current()?;

            let prior = match rustix::fs::statat(
                &self.directory,
                RELEASE_SIGNATURE_FILE,
                AtFlags::SYMLINK_NOFOLLOW,
            ) {
                Ok(existing) => {
                    anyhow::ensure!(
                        FileType::from_raw_mode(existing.st_mode).is_file()
                            || FileType::from_raw_mode(existing.st_mode).is_symlink(),
                        "existing release signature path is neither a regular file nor a symlink"
                    );
                    Some(existing)
                }
                Err(error) if error == rustix::io::Errno::NOENT => None,
                Err(error) => {
                    return Err(error).context("checking existing release signature path");
                }
            };
            let signature_path = self.path.join(RELEASE_SIGNATURE_FILE);
            checkpoint(ReleasePublicationPoint::DestinationChecked, &signature_path)?;

            let exchanged = self.publish_staged_signature(&staging, prior.is_some())?;
            if exchanged {
                let displaced = rustix::fs::statat(
                    &staging.directory,
                    RELEASE_SIGNATURE_STAGED_FILE,
                    AtFlags::SYMLINK_NOFOLLOW,
                )
                .context("checking displaced release signature")?;
                if let Err(error) = ensure_same_entry_identity(
                    prior.as_ref().expect("exchange requires a destination"),
                    &displaced,
                    "displaced release signature",
                ) {
                    // A non-cooperating writer replaced the destination after
                    // our check. The exchange moved its entry into protected
                    // staging. We do not own that inode, so leave the staging
                    // directory intact rather than deleting or exchanging it.
                    staging.cleanup_on_drop = false;
                    return Err(error);
                }
                staging.expect_entry(&displaced);
                staging.cleanup_on_drop = false;
            } else {
                staging.expect_no_entry();
                staging.cleanup_on_drop = false;
            }
            let publication = (|| {
                checkpoint(ReleasePublicationPoint::Published, &signature_path)?;
                self.ensure_published_signature(&file, &opened, contents)?;
                checkpoint(
                    ReleasePublicationPoint::PublishedIdentityChecked,
                    &signature_path,
                )?;
                checkpoint(
                    ReleasePublicationPoint::BeforeDirectorySync,
                    &signature_path,
                )?;
                self.sync().context("syncing release directory")?;
                checkpoint(ReleasePublicationPoint::DirectorySynced, &signature_path)?;
                self.ensure_published_signature(&file, &opened, contents)
            })();
            if let Err(error) = publication {
                // Publication is atomic, but no portable operation can undo it
                // only if the destination is still our exact inode. Preserve
                // whatever is currently published and report the failure.
                staging.cleanup_on_drop = true;
                staging.cleanup()?;
                self.sync()
                    .context("syncing release directory after failed publication cleanup")?;
                return Err(error);
            }
            staging.cleanup_on_drop = true;
            staging.cleanup()?;
            self.sync()
                .context("syncing release directory after temporary cleanup")?;
            Ok(())
        })()
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn create_staging(&self) -> anyhow::Result<ReleaseSignatureStaging<'_>> {
        use rustix::fs::{AtFlags, FileType, Mode, OFlags};

        for _ in 0..32 {
            let name = format!(
                "{RELEASE_SIGNATURE_TEMP_PREFIX}{}.tmp",
                uuid::Uuid::now_v7().simple()
            );
            match rustix::fs::mkdirat(
                &self.directory,
                name.as_str(),
                Mode::RUSR | Mode::WUSR | Mode::XUSR,
            ) {
                Ok(()) => {}
                Err(error) if error == rustix::io::Errno::EXIST => continue,
                Err(error) => {
                    return Err(error).context("creating release signature staging directory");
                }
            }
            let directory = rustix::fs::openat(
                &self.directory,
                name.as_str(),
                OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                Mode::empty(),
            )
            .context("opening release signature staging directory")?;
            let opened = rustix::fs::fstat(&directory)
                .context("checking release signature staging directory")?;
            let entry =
                rustix::fs::statat(&self.directory, name.as_str(), AtFlags::SYMLINK_NOFOLLOW)
                    .context("checking release signature staging path")?;
            anyhow::ensure!(
                FileType::from_raw_mode(opened.st_mode) == FileType::Directory
                    && opened.st_dev == entry.st_dev
                    && opened.st_ino == entry.st_ino
                    && opened.st_uid == rustix::process::geteuid().as_raw()
                    && opened.st_mode & 0o7777 == 0o700,
                "release signature staging directory was replaced or is unsafe"
            );
            // Publication uses this descriptor, not the visible staging path.
            // A writer in the release directory can rename the staging entry,
            // but cannot redirect operations inside this mode-0700 directory.
            return Ok(ReleaseSignatureStaging {
                release: self,
                name,
                directory,
                opened,
                expected_entry: None,
                cleanup_on_drop: true,
            });
        }
        bail!("could not create a unique release signature staging directory")
    }

    #[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
    fn lock_publication(&self) -> anyhow::Result<ReleasePublicationLock> {
        let mut now = std::time::Instant::now;
        let mut wait = |duration| {
            std::thread::sleep(duration);
            Ok(())
        };
        self.lock_publication_with(RELEASE_PUBLICATION_LOCK_TIMEOUT, &mut now, &mut wait)
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn lock_publication_with<N, W>(
        &self,
        timeout: std::time::Duration,
        now: &mut N,
        wait: &mut W,
    ) -> anyhow::Result<ReleasePublicationLock>
    where
        N: FnMut() -> std::time::Instant,
        W: FnMut(std::time::Duration) -> anyhow::Result<()>,
    {
        use rustix::fs::{FlockOperation, Mode, OFlags};

        let directory = rustix::fs::openat(
            &self.directory,
            ".",
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .context("opening pinned release directory for publication lock")?;
        let locked =
            rustix::fs::fstat(&directory).context("checking release publication lock identity")?;
        ensure_same_directory_identity(&self.opened, &locked, "release publication lock")?;
        self.ensure_current()?;

        let started = now();
        let deadline = started
            .checked_add(timeout)
            .context("release signature publication lock timeout overflow")?;
        let mut retry = RELEASE_PUBLICATION_LOCK_INITIAL_RETRY;
        let mut first_attempt = true;
        loop {
            let current = now();
            if !first_attempt && current >= deadline {
                bail!("release is already being signed");
            }
            first_attempt = false;

            let locked = rustix::fs::fstat(&directory)
                .context("rechecking release publication lock identity while waiting")?;
            ensure_same_directory_identity(&self.opened, &locked, "release publication lock")?;
            self.ensure_current()?;
            match rustix::fs::flock(&directory, FlockOperation::NonBlockingLockExclusive) {
                Ok(()) => break,
                Err(error) if error == rustix::io::Errno::WOULDBLOCK => {
                    let current = now();
                    if current >= deadline {
                        bail!("release is already being signed");
                    }
                    let remaining = deadline.duration_since(current);
                    wait(retry.min(remaining))
                        .context("waiting for release signature publication lock")?;
                    retry = retry
                        .saturating_mul(2)
                        .min(RELEASE_PUBLICATION_LOCK_MAX_RETRY);
                }
                Err(error) => {
                    return Err(error).context("locking release signature publication");
                }
            }
        }
        let locked = rustix::fs::fstat(&directory)
            .context("rechecking release publication lock identity")?;
        ensure_same_directory_identity(&self.opened, &locked, "release publication lock")?;
        self.ensure_current()?;
        Ok(ReleasePublicationLock { directory })
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn refresh_after_lock(&mut self) -> anyhow::Result<()> {
        self.ensure_current()?;
        self.opened = rustix::fs::fstat(&self.directory)
            .context("refreshing locked release directory identity")?;
        Ok(())
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn publish_staged_signature(
        &self,
        staging: &ReleaseSignatureStaging<'_>,
        destination_exists: bool,
    ) -> anyhow::Result<bool> {
        if destination_exists {
            // Keep the displaced entry in protected staging so its identity
            // can be verified and cleanup can remain ownership-checked.
            rustix::fs::renameat_with(
                &staging.directory,
                RELEASE_SIGNATURE_STAGED_FILE,
                &self.directory,
                RELEASE_SIGNATURE_FILE,
                rustix::fs::RenameFlags::EXCHANGE,
            )
            .context("publishing release signature by exchange")?;
            return Ok(true);
        }

        rustix::fs::renameat_with(
            &staging.directory,
            RELEASE_SIGNATURE_STAGED_FILE,
            &self.directory,
            RELEASE_SIGNATURE_FILE,
            rustix::fs::RenameFlags::NOREPLACE,
        )
        .context("publishing release signature without replacement")?;
        Ok(false)
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn ensure_written_signature(
        file: &std::fs::File,
        opened: &rustix::fs::Stat,
        contents: &[u8],
    ) -> anyhow::Result<()> {
        use std::io::{Read as _, Seek as _};

        let descriptor = rustix::fs::fstat(file)?;
        ensure_same_written_file(opened, &descriptor, "release signature descriptor")?;
        anyhow::ensure!(descriptor.st_nlink == 1, "release signature has hard links");
        let mut reader = file
            .try_clone()
            .context("duplicating release signature descriptor")?;
        reader.rewind().context("seeking release signature")?;
        let limit = u64::try_from(contents.len())?
            .checked_add(1)
            .context("release signature size overflow")?;
        let mut actual = Vec::with_capacity(contents.len());
        reader
            .take(limit)
            .read_to_end(&mut actual)
            .context("reading release signature")?;
        anyhow::ensure!(
            actual == contents,
            "release signature bytes changed during release signing"
        );
        let descriptor = rustix::fs::fstat(file)?;
        ensure_same_written_file(opened, &descriptor, "release signature descriptor")?;
        anyhow::ensure!(descriptor.st_nlink == 1, "release signature has hard links");
        Ok(())
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn ensure_published_signature(
        &self,
        file: &std::fs::File,
        opened: &rustix::fs::Stat,
        contents: &[u8],
    ) -> anyhow::Result<()> {
        use rustix::fs::AtFlags;

        Self::ensure_written_signature(file, opened, contents)?;
        let published = rustix::fs::statat(
            &self.directory,
            RELEASE_SIGNATURE_FILE,
            AtFlags::SYMLINK_NOFOLLOW,
        )
        .context("checking published release signature")?;
        ensure_same_written_file(opened, &published, "published release signature")?;
        anyhow::ensure!(
            published.st_nlink == 1,
            "published release signature has hard links"
        );
        self.ensure_current()
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn ensure_current(&self) -> anyhow::Result<()> {
        use rustix::fs::{Mode, OFlags};

        let current = rustix::fs::open(
            &self.path,
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .with_context(|| {
            format!(
                "release directory path {} was replaced or became unsafe",
                self.path.display()
            )
        })?;
        let opened = rustix::fs::fstat(&self.directory)?;
        let current = rustix::fs::fstat(&current)?;
        anyhow::ensure!(
            opened.st_dev == current.st_dev && opened.st_ino == current.st_ino,
            "release directory path {} was replaced",
            self.path.display()
        );
        Ok(())
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn sync(&self) -> std::io::Result<()> {
        let duplicate = rustix::io::fcntl_dupfd_cloexec(&self.directory, 0)?;
        std::fs::File::from(duplicate).sync_all()
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[derive(Debug)]
struct ReleasePublicationLock {
    directory: std::os::fd::OwnedFd,
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
impl Drop for ReleasePublicationLock {
    fn drop(&mut self) {
        let _ = rustix::fs::flock(&self.directory, rustix::fs::FlockOperation::Unlock);
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
struct ReleaseSignatureStaging<'a> {
    release: &'a ReleaseDirectory,
    name: String,
    directory: std::os::fd::OwnedFd,
    opened: rustix::fs::Stat,
    expected_entry: Option<rustix::fs::Stat>,
    cleanup_on_drop: bool,
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
impl ReleaseSignatureStaging<'_> {
    fn expect_entry(&mut self, entry: &rustix::fs::Stat) {
        self.expected_entry = Some(*entry);
    }

    fn expect_no_entry(&mut self) {
        self.expected_entry = None;
    }

    fn remove_expected_file(&mut self) -> anyhow::Result<()> {
        let Some(expected) = self.expected_entry.as_ref() else {
            return Ok(());
        };
        let entry = match rustix::fs::statat(
            &self.directory,
            RELEASE_SIGNATURE_STAGED_FILE,
            rustix::fs::AtFlags::SYMLINK_NOFOLLOW,
        ) {
            Ok(entry) => entry,
            Err(error) if error == rustix::io::Errno::NOENT => {
                self.expect_no_entry();
                return Ok(());
            }
            Err(error) => {
                return Err(error).context("checking staged release signature during cleanup");
            }
        };
        anyhow::ensure!(
            entry.st_dev == expected.st_dev && entry.st_ino == expected.st_ino,
            "staged release signature changed before cleanup"
        );
        rustix::fs::unlinkat(
            &self.directory,
            RELEASE_SIGNATURE_STAGED_FILE,
            rustix::fs::AtFlags::empty(),
        )
        .context("removing staged release signature")?;
        self.expect_no_entry();
        Ok(())
    }

    fn remove_directory(&self) -> anyhow::Result<()> {
        let entry = rustix::fs::statat(
            &self.release.directory,
            self.name.as_str(),
            rustix::fs::AtFlags::SYMLINK_NOFOLLOW,
        );
        match entry {
            Ok(entry)
                if rustix::fs::FileType::from_raw_mode(entry.st_mode)
                    == rustix::fs::FileType::Directory
                    && entry.st_dev == self.opened.st_dev
                    && entry.st_ino == self.opened.st_ino =>
            {
                rustix::fs::unlinkat(
                    &self.release.directory,
                    self.name.as_str(),
                    rustix::fs::AtFlags::REMOVEDIR,
                )
                .context("removing release signature staging directory")?;
                Ok(())
            }
            Ok(_) => bail!("release signature staging directory changed before cleanup"),
            Err(error) if error == rustix::io::Errno::NOENT => Ok(()),
            Err(error) => {
                Err(error).context("checking release signature staging directory during cleanup")
            }
        }
    }

    fn cleanup(&mut self) -> anyhow::Result<()> {
        self.remove_expected_file()?;
        self.remove_directory()
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
impl Drop for ReleaseSignatureStaging<'_> {
    fn drop(&mut self) {
        if self.cleanup_on_drop {
            let _ = self.remove_expected_file();
            let _ = self.remove_directory();
        }
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
struct ReleaseInput {
    name: String,
    path: PathBuf,
    file: std::fs::File,
    opened: rustix::fs::Stat,
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
impl ReleaseInput {
    fn read_bounded(&mut self, max: usize) -> anyhow::Result<Vec<u8>> {
        read_bounded_file(&mut self.file, &self.opened, &self.path, max)
    }

    fn sha256(&mut self, max: u64) -> anyhow::Result<String> {
        use std::io::Seek as _;

        self.file
            .rewind()
            .with_context(|| format!("seeking {}", self.path.display()))?;
        let before = rustix::fs::fstat(&self.file)?;
        ensure_same_file_state(
            &self.opened,
            &before,
            &format!("release input {}", self.path.display()),
        )?;
        let expected = u64::try_from(before.st_size)
            .with_context(|| format!("{} has a negative size", self.path.display()))?;
        anyhow::ensure!(
            expected <= max,
            "{} exceeds its {max}-byte limit",
            self.path.display()
        );
        let (actual, total) = sha256_bounded_reader(&mut self.file, max)
            .with_context(|| format!("hashing {}", self.path.display()))?;
        anyhow::ensure!(
            total == expected,
            "release input {} changed size while it was hashed",
            self.path.display()
        );
        let after = rustix::fs::fstat(&self.file)?;
        ensure_same_file_state(
            &before,
            &after,
            &format!("release input {}", self.path.display()),
        )?;
        Ok(actual)
    }

    fn ensure_current(&self, directory: &std::os::fd::OwnedFd) -> anyhow::Result<()> {
        use rustix::fs::AtFlags;

        let descriptor = rustix::fs::fstat(&self.file)?;
        ensure_same_file_state(
            &self.opened,
            &descriptor,
            &format!("release input {}", self.path.display()),
        )?;
        let entry = rustix::fs::statat(directory, self.name.as_str(), AtFlags::SYMLINK_NOFOLLOW)
            .with_context(|| format!("rechecking release input path {}", self.path.display()))?;
        ensure_same_file_state(
            &self.opened,
            &entry,
            &format!("release input path {}", self.path.display()),
        )
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
struct PathInput {
    path: PathBuf,
    file: std::fs::File,
    opened: rustix::fs::Stat,
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
impl PathInput {
    fn open(path: &Path) -> anyhow::Result<Self> {
        use rustix::fs::{FileType, Mode, OFlags};

        let file = rustix::fs::open(
            path,
            OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .with_context(|| format!("opening {}", path.display()))?;
        let opened =
            rustix::fs::fstat(&file).with_context(|| format!("checking {}", path.display()))?;
        anyhow::ensure!(
            FileType::from_raw_mode(opened.st_mode) == FileType::RegularFile,
            "{} is not a regular file",
            path.display()
        );
        let input = Self {
            path: path.to_owned(),
            file: std::fs::File::from(file),
            opened,
        };
        input.ensure_current()?;
        Ok(input)
    }

    fn read_bounded(&mut self, max: usize) -> anyhow::Result<Vec<u8>> {
        read_bounded_file(&mut self.file, &self.opened, &self.path, max)
    }

    fn ensure_current(&self) -> anyhow::Result<()> {
        use rustix::fs::{Mode, OFlags};

        let descriptor = rustix::fs::fstat(&self.file)?;
        ensure_same_file_state(&self.opened, &descriptor, &self.path.display().to_string())?;
        let current = rustix::fs::open(
            &self.path,
            OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .with_context(|| format!("reopening {}", self.path.display()))?;
        let current = rustix::fs::fstat(&current)?;
        ensure_same_file_state(&self.opened, &current, &self.path.display().to_string())
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn read_bounded_file(
    file: &mut std::fs::File,
    opened: &rustix::fs::Stat,
    path: &Path,
    max: usize,
) -> anyhow::Result<Vec<u8>> {
    use std::io::{Read as _, Seek as _};

    let size = usize::try_from(opened.st_size)
        .with_context(|| format!("{} has an invalid size", path.display()))?;
    anyhow::ensure!(
        size <= max,
        "{} exceeds its {max}-byte limit",
        path.display()
    );
    file.rewind()
        .with_context(|| format!("seeking {}", path.display()))?;
    let limit = u64::try_from(max)?
        .checked_add(1)
        .context("bounded read limit overflow")?;
    let mut bytes = Vec::with_capacity(size);
    file.take(limit)
        .read_to_end(&mut bytes)
        .with_context(|| format!("reading {}", path.display()))?;
    anyhow::ensure!(
        bytes.len() <= max,
        "{} exceeds its {max}-byte limit",
        path.display()
    );
    anyhow::ensure!(
        bytes.len() == size,
        "{} changed size while it was read",
        path.display()
    );
    let after = rustix::fs::fstat(file)?;
    ensure_same_file_state(opened, &after, &path.display().to_string())?;
    Ok(bytes)
}

fn sha256_bounded_reader(reader: impl std::io::Read, max: u64) -> anyhow::Result<(String, u64)> {
    use std::io::Read as _;

    use sha2::{Digest as _, Sha256};

    let limit = max.checked_add(1).context("bounded hash limit overflow")?;
    let mut reader = reader.take(limit);
    let mut digest = Sha256::new();
    let mut total = 0_u64;
    let mut buffer = [0_u8; 64 << 10];
    loop {
        let read = reader.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        total = total
            .checked_add(u64::try_from(read)?)
            .context("release artifact size overflow")?;
        if total > max {
            bail!("release artifact exceeds its {max}-byte limit");
        }
        digest.update(&buffer[..read]);
    }
    Ok((data_encoding::HEXLOWER.encode(&digest.finalize()), total))
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn ensure_same_file_state(
    expected: &rustix::fs::Stat,
    actual: &rustix::fs::Stat,
    what: &str,
) -> anyhow::Result<()> {
    use rustix::fs::FileType;

    anyhow::ensure!(
        FileType::from_raw_mode(actual.st_mode) == FileType::RegularFile
            && actual.st_dev == expected.st_dev
            && actual.st_ino == expected.st_ino
            && actual.st_mode == expected.st_mode
            && actual.st_nlink == expected.st_nlink
            && actual.st_size == expected.st_size
            && actual.st_mtime == expected.st_mtime
            && actual.st_mtime_nsec == expected.st_mtime_nsec
            && actual.st_ctime == expected.st_ctime
            && actual.st_ctime_nsec == expected.st_ctime_nsec,
        "{what} changed during release signing"
    );
    Ok(())
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn ensure_same_entry_identity(
    expected: &rustix::fs::Stat,
    actual: &rustix::fs::Stat,
    what: &str,
) -> anyhow::Result<()> {
    anyhow::ensure!(
        actual.st_dev == expected.st_dev
            && actual.st_ino == expected.st_ino
            && actual.st_mode == expected.st_mode
            && actual.st_nlink == expected.st_nlink,
        "{what} changed during release signing"
    );
    Ok(())
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn ensure_same_directory_identity(
    expected: &rustix::fs::Stat,
    actual: &rustix::fs::Stat,
    what: &str,
) -> anyhow::Result<()> {
    anyhow::ensure!(
        rustix::fs::FileType::from_raw_mode(actual.st_mode) == rustix::fs::FileType::Directory
            && actual.st_dev == expected.st_dev
            && actual.st_ino == expected.st_ino,
        "{what} changed during release signing"
    );
    Ok(())
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn ensure_same_written_file(
    expected: &rustix::fs::Stat,
    actual: &rustix::fs::Stat,
    what: &str,
) -> anyhow::Result<()> {
    use rustix::fs::FileType;

    anyhow::ensure!(
        FileType::from_raw_mode(actual.st_mode) == FileType::RegularFile
            && actual.st_dev == expected.st_dev
            && actual.st_ino == expected.st_ino
            && actual.st_mode == expected.st_mode
            && actual.st_size == expected.st_size
            && actual.st_mtime == expected.st_mtime
            && actual.st_mtime_nsec == expected.st_mtime_nsec,
        "{what} changed during release signing"
    );
    Ok(())
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn ensure_same_directory_state(
    expected: &rustix::fs::Stat,
    actual: &rustix::fs::Stat,
    path: &Path,
) -> anyhow::Result<()> {
    use rustix::fs::FileType;

    anyhow::ensure!(
        FileType::from_raw_mode(actual.st_mode) == FileType::Directory
            && actual.st_dev == expected.st_dev
            && actual.st_ino == expected.st_ino
            && actual.st_mode == expected.st_mode
            && actual.st_nlink == expected.st_nlink
            && actual.st_mtime == expected.st_mtime
            && actual.st_mtime_nsec == expected.st_mtime_nsec
            && actual.st_ctime == expected.st_ctime
            && actual.st_ctime_nsec == expected.st_ctime_nsec,
        "release directory {} changed during release signing",
        path.display()
    );
    Ok(())
}

/// With the tunnel on, the cluster's `/.well-known/anastro` (§11.5): its
/// control-plane nodes as the client file knows them, their relays, the hooks
/// hostname and the operator keys, signed with the config.
pub fn wellknown(
    repo: &Repo,
    key: &SecretKey,
    issued_at: i64,
    endpoints: &BTreeMap<String, String>,
) -> anyhow::Result<Option<anastro_api_types::SignedWellKnown>> {
    let cluster = repo.cluster_config()?;
    // Only an operator key vouches for the cluster: with a deploy key, nodes
    // keep the document they have.
    let operator = cluster
        .cluster
        .operator_keys
        .iter()
        .any(|k| k.eq_ignore_ascii_case(&key.public().to_string()));
    if !cluster.cloudflare.enabled || !operator {
        return Ok(None);
    }
    let mut nodes = Vec::new();
    for name in &cluster.cluster.control_plane {
        let Some(endpoint_id) = endpoints.get(name) else {
            bail!(
                "the client file's context has no {name}, so the well-known document can't name it"
            );
        };
        let relay_url = repo.node_config(name)?.node.and_then(|n| n.iroh.relay_url);
        nodes.push(anastro_api_types::WellKnownNode {
            name: name.clone(),
            endpoint_id: endpoint_id.clone(),
            relay_url,
        });
    }
    let doc = anastro_api_types::WellKnown {
        cluster_id: cluster.cluster.id.clone(),
        cluster_name: cluster.cluster.name.clone(),
        nodes,
        hooks_hostname: cluster.cloudflare.hooks_hostname.clone(),
        operator_keys: cluster.cluster.operator_keys.clone(),
        ml_dsa_keys: cluster
            .cluster
            .ml_dsa_keys
            .iter()
            .filter(|(k, _)| {
                cluster
                    .cluster
                    .operator_keys
                    .iter()
                    .any(|o| o.eq_ignore_ascii_case(k))
            })
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect(),
        issued_at,
    };
    Ok(Some(sign_wellknown(key, &doc)?))
}

pub fn sign_wellknown(
    key: &SecretKey,
    doc: &anastro_api_types::WellKnown,
) -> anyhow::Result<anastro_api_types::SignedWellKnown> {
    let document = serde_json::to_string(doc)?;
    let message = anastro_config::apply::wellknown_message(doc.issued_at, &document);
    Ok(anastro_api_types::SignedWellKnown {
        issued_at: doc.issued_at,
        signer: key.public().to_string(),
        signature: data_encoding::HEXLOWER.encode(&key.sign(&message).to_bytes()),
        pq: Some(pq_sign(key, &message)),
        document,
    })
}

/// The ML-DSA-65 half of `key`'s hybrid signature over `message` (§4.4),
/// with the ML-DSA key derived from `key`'s seed.
pub fn pq_sign(key: &SecretKey, message: &[u8]) -> anastro_api_types::PqSignature {
    let pq = anastro_pqsig::PqKey::from_ed25519_seed(&key.to_bytes());
    anastro_api_types::PqSignature {
        key: pq.public().to_base64(),
        signature: anastro_pqsig::encode_signature(&pq.sign(message)),
    }
}

/// `key`'s line in `[cluster.ml_dsa_keys]`.
pub fn ml_dsa_entry(key: &SecretKey) -> String {
    format!("\"{}\" = \"{}\"", key.public(), ml_dsa_fingerprint(key))
}

/// `key`'s ML-DSA-65 fingerprint, for `cluster.ml_dsa_keys`.
pub fn ml_dsa_fingerprint(key: &SecretKey) -> String {
    anastro_pqsig::PqKey::from_ed25519_seed(&key.to_bytes())
        .public()
        .fingerprint()
        .to_string()
}

fn sign(
    key: &SecretKey,
    config: String,
    issued_at: i64,
    endpoints: BTreeMap<String, String>,
) -> SignedConfig {
    let message = signed_message(issued_at, &endpoints, &config);
    SignedConfig {
        config,
        issued_at,
        signer: key.public().to_string(),
        signature: data_encoding::HEXLOWER.encode(&key.sign(&message).to_bytes()),
        pq: Some(pq_sign(key, &message)),
        endpoints,
        wellknown: None,
    }
}

pub async fn get(session: &Session, node: &str) -> anyhow::Result<()> {
    let a: ActiveConfig = session
        .call_node(Some(node), Method::GET, "/v1/config", None)
        .await?;
    match (a.issued_at, a.signer) {
        (Some(at), Some(signer)) => eprintln!("# {node}: issued at {at}, signed by {signer}"),
        _ => eprintln!("# {node}: the config its image was built with"),
    }
    print!("{}", a.config);
    Ok(())
}

/// Sign each node's config from the repo, check it against every node, then
/// apply it one node at a time, the Postgres leader last (§4.5). Nothing is
/// applied unless every node accepts its config; the rollout stops at the first
/// node that fails. With `reboot`, nodes take changes that need a reboot by
/// rebooting, and the rollout waits for each to come back before the next.
pub async fn apply(
    session: &Session,
    repo: &Repo,
    key: &SecretKey,
    names: &[String],
    dry_run: bool,
    reboot: bool,
    allow_stop: bool,
) -> anyhow::Result<bool> {
    let query = if reboot { "?reboot=true" } else { "" };
    let nodes = leader_last(session, session.nodes(names)?).await;
    let issued_at = time::OffsetDateTime::now_utc().unix_timestamp();
    let endpoints: BTreeMap<String, String> = session
        .nodes(&[])?
        .into_iter()
        .map(|n| (n.name, n.node_id.to_string()))
        .collect();
    let wellknown = wellknown(repo, key, issued_at, &endpoints)?;
    let signed = nodes
        .iter()
        .map(|node| {
            let mut s = sign_node(repo, key, &node.name, issued_at, &endpoints)?;
            if repo
                .node_config(&node.name)?
                .node
                .as_ref()
                .is_some_and(|n| n.roles.contains(&anastro_config::Role::Controlplane))
            {
                s.wellknown = wellknown.clone();
            }
            Ok(s)
        })
        .collect::<anyhow::Result<Vec<_>>>()?;

    let mut ok = true;
    let mut plans = Vec::new();
    for (node, s) in nodes.iter().zip(&signed) {
        let plan: ConfigPlan = session
            .call_node(
                Some(&node.name),
                Method::POST,
                &format!("/v1/config/diff{query}"),
                Some(&serde_json::to_value(s)?),
            )
            .await?;
        print_changes(&node.name, &plan.changes);
        if let Some(why) = &plan.refused {
            ok = false;
            println!("  refused: {why}");
        }
        if dry_run {
            deploy_verdict(&plan.changes);
        }
        plans.push(plan);
    }
    if dry_run || !ok {
        return Ok(ok);
    }

    let mut rollout = drain::Rollout::new(session, allow_stop);
    for (i, ((node, s), plan)) in nodes.iter().zip(&signed).zip(&plans).enumerate() {
        let not_applied = || {
            let rest: Vec<&str> = nodes[i + 1..].iter().map(|n| n.name.as_str()).collect();
            if rest.is_empty() {
                format!("applying to {}", node.name)
            } else {
                format!(
                    "applying to {}; not applied to {}",
                    node.name,
                    rest.join(", ")
                )
            }
        };
        let request = async || {
            let boot = if reboot {
                session
                    .call_node::<NodeVersion>(Some(&node.name), Method::GET, "/v1/version", None)
                    .await?
                    .boot_id
            } else {
                None
            };
            let applied: ConfigApplied = session
                .call_node(
                    Some(&node.name),
                    Method::PUT,
                    &format!("/v1/config{query}"),
                    Some(&serde_json::to_value(s)?),
                )
                .await?;
            if !applied.changes.is_empty() {
                println!("{}: applied", applied.node);
                for action in &applied.actions {
                    println!("  {action}");
                }
            }
            let rebooting = applied.rebooting;
            Ok((boot, rebooting))
        };
        let back = async |boot: &Option<String>| {
            wait_back(session, node, boot.as_deref()).await?;
            println!("  back up");
            Ok(())
        };
        let reboots = reboot && plan.changes.iter().any(|c| c.mode == ChangeMode::Reboot);
        if reboots {
            // Drained first, and uncordoned once it's back (§9.6).
            let settings = drain::Settings::of_node(session, &node.name)
                .await
                .with_context(not_applied)?;
            rollout
                .reboot(session, &node.name, &settings, request, back)
                .await
                .with_context(not_applied)?;
        } else {
            let (boot, rebooting) = request().await.with_context(not_applied)?;
            if rebooting {
                back(&boot).await?;
            }
        }
    }
    rollout.finish(session).await?;
    Ok(true)
}

/// Where the project publishes its releases: under it, `<tag>/<arch>/` holds
/// a build's `manifest.json` and the project's `manifest.json.sig` (§9.3).
pub const RELEASES_URL: &str = "https://releases.anastro.dev";

/// The project's Secure Boot db certificate, whose key signs the manifests of
/// its releases.
const PROJECT_RELEASE_CERTIFICATE: &[u8] =
    include_bytes!("../../../nix/release/secureboot-public/db.crt");

/// Where `cluster upgrade` takes a release from.
pub enum UpgradeSource {
    /// A release directory with its `SHA256SUMS.sig`.
    Url(String),
    /// A published project release: each node fetches the files its
    /// architecture's manifest under `releases_url` lists, once `key` signs
    /// that manifest here.
    Release {
        tag: String,
        releases_url: String,
        key: Box<SecretKey>,
    },
}

/// The version a project release tag names: `v0.2.0` is `0.2.0`.
pub fn release_tag_version(tag: &str) -> anyhow::Result<&str> {
    tag_version(tag)
        .with_context(|| format!("{tag:?} isn't a release tag: vMAJOR.MINOR.PATCH, e.g. v0.0.1"))
}

/// The directory of `tag`'s build for `arch` under `releases_url`.
pub fn published_release_url(releases_url: &str, tag: &str, arch: &str) -> String {
    format!("{}/{tag}/{arch}/", releases_url.trim_end_matches('/'))
}

fn release_http() -> anyhow::Result<reqwest::Client> {
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
    Ok(reqwest::Client::builder()
        .connect_timeout(std::time::Duration::from_secs(30))
        .timeout(std::time::Duration::from_secs(120))
        .build()?)
}

async fn fetch_small(http: &reqwest::Client, url: &str, max: usize) -> anyhow::Result<Vec<u8>> {
    let mut response = http
        .get(url)
        .send()
        .await
        .with_context(|| format!("fetching {url}"))?;
    if !response.status().is_success() {
        bail!("{url}: {}", response.status());
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .with_context(|| format!("fetching {url}"))?
    {
        bytes.extend_from_slice(&chunk);
        if bytes.len() > max {
            bail!("{url} is over {max} bytes");
        }
    }
    Ok(bytes)
}

/// The upgrade request for `tag`'s build for `arch`: its manifest, once the
/// project's signature over it checks out and it's for that tag, version and
/// architecture, signed with `key`. Each node then fetches the files it
/// lists, and checks them against the keys its own image trusts.
async fn published_release_request(
    http: &reqwest::Client,
    project: &ProjectKey,
    releases_url: &str,
    tag: &str,
    arch: &str,
    key: &SecretKey,
) -> anyhow::Result<UpgradeRequest> {
    let version = release_tag_version(tag)?;
    let url = format!(
        "{}{MANIFEST_FILE}",
        published_release_url(releases_url, tag, arch)
    );
    let manifest = fetch_small(http, &url, MAX_MANIFEST_BYTES).await?;
    let signature_url = format!(
        "{}{MANIFEST_SIGNATURE_FILE}",
        published_release_url(releases_url, tag, arch)
    );
    let signature = fetch_small(http, &signature_url, MAX_MANIFEST_SIGNATURE_BYTES).await?;
    project
        .verify(&manifest, &signature)
        .map_err(anyhow::Error::msg)
        .with_context(|| url.clone())?;
    let release = parse_published_release(&manifest)
        .map_err(anyhow::Error::msg)
        .with_context(|| url.clone())?;
    if (
        release.tag.as_str(),
        release.version.as_str(),
        release.arch.as_str(),
    ) != (tag, version, arch)
    {
        bail!(
            "{url} is for {} ({}) on {}, not {tag} ({version}) on {arch}",
            release.tag,
            release.version,
            release.arch
        );
    }
    let text = String::from_utf8(manifest).with_context(|| format!("{url} isn't UTF-8"))?;
    let signature = manifest_signature(key, text.as_bytes());
    Ok(UpgradeRequest {
        url,
        version: version.into(),
        signature: Some(signature),
        manifest: Some(text),
    })
}

const MAX_PUBLISHED_SECURITY_BYTES: usize = 64 << 10;

/// A published release's `ANASTRO-SECURITY.json`, as the checked manifest of
/// `request` lists it: which keys the release is signed with.
async fn published_release_security(
    http: &reqwest::Client,
    request: &UpgradeRequest,
) -> anyhow::Result<ReleaseSecurity> {
    let manifest = request.manifest.as_deref().unwrap_or_default();
    let release = parse_published_release(manifest.as_bytes()).map_err(anyhow::Error::msg)?;
    let file = release
        .file(RELEASE_SECURITY_FILE)
        .with_context(|| format!("the manifest lists no {RELEASE_SECURITY_FILE}"))?;
    let bytes = fetch_small(http, &file.url, MAX_PUBLISHED_SECURITY_BYTES).await?;
    listed_security(&release, &bytes)
}

/// `bytes`, the release's `ANASTRO-SECURITY.json`, if they're what its
/// manifest lists.
fn listed_security(release: &PublishedRelease, bytes: &[u8]) -> anyhow::Result<ReleaseSecurity> {
    let file = release
        .file(RELEASE_SECURITY_FILE)
        .with_context(|| format!("the manifest lists no {RELEASE_SECURITY_FILE}"))?;
    let (sha256, _) = sha256_bounded_reader(bytes, MAX_PUBLISHED_SECURITY_BYTES as u64)?;
    if sha256 != file.sha256 {
        bail!("{} doesn't match the manifest", file.url);
    }
    serde_json::from_slice(bytes).with_context(|| file.url.clone())
}

/// Refuse a release no newer than one a node runs or has run: nodes never go
/// back to an earlier release, and refuse the same one again as a replay.
fn newer_than_floor(
    node: &str,
    running: &NodeVersion,
    tag: &str,
    security: &ReleaseSecurity,
) -> anyhow::Result<()> {
    let Some(floor) = &running.release_floor else {
        return Ok(());
    };
    let has = if running.image_version.as_deref() == Some(floor.version.as_str()) {
        "runs"
    } else {
        "has already run"
    };
    let release = (security.epoch, security.generation);
    let floor_order = (floor.epoch, floor.generation);
    if release < floor_order {
        bail!(
            "{node} {has} {}, and {tag} is older: nodes never go back to an earlier release",
            tag_for(&floor.version)
        );
    }
    if release == floor_order {
        bail!(
            "{node} {has} {}, the same release as {tag} (generation {}): a node takes only a newer one",
            tag_for(&floor.version),
            floor.generation
        );
    }
    Ok(())
}

/// A published release's tag, from its version.
fn tag_for(version: &str) -> String {
    format!("v{version}")
}

/// Refuse a published release a node won't take because its image trusts
/// other keys: it was installed with its own, not from the project's ISO.
fn takes_release(
    node: &str,
    running: &NodeVersion,
    tag: &str,
    security: &ReleaseSecurity,
) -> anyhow::Result<()> {
    let keys = [
        (
            "Secure Boot certificate",
            &running.secure_boot_certificate_sha256,
            &security.secure_boot_certificate_sha256,
        ),
        (
            "PCR public key",
            &running.pcr_public_key_sha256,
            &security.pcr_public_key_sha256,
        ),
    ];
    for (what, trusted, signed) in keys {
        if trusted.as_ref().is_some_and(|trusted| trusted != signed) {
            bail!(
                "{node} trusts a different {what} than {tag} is signed with: it was installed with \
                 its own Secure Boot keys, so it takes only releases signed with them (upgrade it \
                 with --url and --version). Published releases need nodes installed from the \
                 project's ISO"
            );
        }
    }
    Ok(())
}

/// An operator key's signature over a project release's manifest.
fn manifest_signature(key: &SecretKey, manifest: &[u8]) -> ReleaseSignature {
    let message = manifest_message(manifest);
    ReleaseSignature {
        signer: key.public().to_string(),
        signature: data_encoding::HEXLOWER.encode(&key.sign(&message).to_bytes()),
        pq: Some(pq_sign(key, &message)),
    }
}

/// A node's architecture: what it reports, else its host's inventory.
async fn node_arch(session: &Session, node: &str, running: &NodeVersion) -> anyhow::Result<String> {
    let arch = match &running.arch {
        Some(arch) => arch.clone(),
        None => session
            .call::<Host>(None, Method::GET, &format!("/v1/hosts/{node}"), None)
            .await
            .ok()
            .and_then(|host| host.inventory)
            .map(|inventory| inventory.arch)
            .with_context(|| {
                format!(
                    "{node} runs a release from before nodes reported their architecture, and \
                     before published releases, so it was built with its own Secure Boot keys: \
                     upgrade it with --url and --version to a release signed with them"
                )
            })?,
    };
    match arch.as_str() {
        "x86_64" | "aarch64" => Ok(arch),
        _ => bail!("{node}: there are no releases for its architecture, {arch}"),
    }
}

/// Each node's upgrade request, but for nodes already on `version`. A
/// published release's manifest is fetched, checked and signed once per
/// architecture, before any node is touched.
async fn upgrade_requests(
    session: &Session,
    nodes: &[NodeRef],
    source: &UpgradeSource,
    version: &str,
) -> anyhow::Result<BTreeMap<String, serde_json::Value>> {
    let mut bodies = BTreeMap::new();
    match source {
        UpgradeSource::Url(url) => {
            let body = serde_json::to_value(UpgradeRequest {
                url: url.clone(),
                version: version.into(),
                signature: None,
                manifest: None,
            })?;
            for node in nodes {
                bodies.insert(node.name.clone(), body.clone());
            }
        }
        UpgradeSource::Release {
            tag,
            releases_url,
            key,
        } => {
            let project = ProjectKey::from_certificate(PROJECT_RELEASE_CERTIFICATE)
                .map_err(anyhow::Error::msg)?;
            let http = release_http()?;
            let mut by_arch = BTreeMap::new();
            for node in nodes {
                let running = session
                    .call_node::<NodeVersion>(Some(&node.name), Method::GET, "/v1/version", None)
                    .await?;
                if running.image_version.as_deref() == Some(version) {
                    continue;
                }
                let arch = node_arch(session, &node.name, &running).await?;
                if !by_arch.contains_key(&arch) {
                    let request =
                        published_release_request(&http, &project, releases_url, tag, &arch, key)
                            .await?;
                    let security = published_release_security(&http, &request)
                        .await
                        .with_context(|| request.url.clone())?;
                    println!(
                        "{tag} for {arch}: signed {} with {}",
                        request.url,
                        key.public()
                    );
                    by_arch.insert(arch.clone(), (serde_json::to_value(request)?, security));
                }
                let (body, security) = &by_arch[&arch];
                takes_release(&node.name, &running, tag, security)?;
                newer_than_floor(&node.name, &running, tag, security)?;
                bodies.insert(node.name.clone(), body.clone());
            }
        }
    }
    Ok(bodies)
}

/// Upgrade each node to `version` from `source`, one at a time, the Postgres
/// leader last; each is drained first (§9.6) and must come back healthy on
/// the new version before the next.
pub async fn upgrade(
    session: &Session,
    names: &[String],
    source: &UpgradeSource,
    version: &str,
    allow_stop: bool,
) -> anyhow::Result<()> {
    let nodes = leader_last(session, session.nodes(names)?).await;
    let bodies = upgrade_requests(session, &nodes, source, version).await?;
    let mut rollout = drain::Rollout::new(session, allow_stop);
    for node in &nodes {
        let name = Some(node.name.as_str());
        let running = session
            .call_node::<NodeVersion>(name, Method::GET, "/v1/version", None)
            .await?;
        if running.image_version.as_deref() == Some(version) {
            println!("{}: already runs version {version}", node.name);
            continue;
        }
        let body = bodies.get(&node.name).with_context(|| {
            format!(
                "{}: it left version {version} after the upgrade began; run it again",
                node.name
            )
        })?;
        let boot = running.boot_id;
        let settings = drain::Settings::of_node(session, &node.name).await?;
        let request = async || {
            let result: UpgradeResult = session
                .call_node(name, Method::POST, "/v1/upgrade", Some(body))
                .await?;
            println!(
                "{}: {} -> {}",
                node.name,
                result.from.as_deref().unwrap_or("?"),
                result.to
            );
            for action in &result.actions {
                println!("  {action}");
            }
            let rebooting = result.rebooting;
            Ok((rebooting, rebooting))
        };
        let back = async |_: &bool| wait_back(session, node, boot.as_deref()).await;
        let rebooted = rollout
            .reboot(session, &node.name, &settings, request, back)
            .await?;
        if !rebooted {
            continue;
        }
        let now = session
            .call_node::<NodeVersion>(name, Method::GET, "/v1/version", None)
            .await?
            .image_version;
        if now.as_deref() != Some(version) {
            bail!(
                "{}: rolled back to version {} (the new one didn't get healthy); stopping",
                node.name,
                now.as_deref().unwrap_or("?")
            );
        }
        println!("  back up on version {version}");
    }
    rollout.finish(session).await
}

/// Wait for a rebooting node to come back: a new boot that's blessed (so a
/// new version was kept or rolled back for good, §9.3), every service up, and
/// in HA mode its Postgres running again in the cluster.
async fn wait_back(session: &Session, node: &NodeRef, boot: Option<&str>) -> anyhow::Result<()> {
    let name = Some(node.name.as_str());
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(900);
    let mut step = "reboot";
    while std::time::Instant::now() < deadline {
        tokio::time::sleep(std::time::Duration::from_secs(3)).await;
        let ready = match step {
            "reboot" => session
                .call_node::<NodeVersion>(name, Method::GET, "/v1/version", None)
                .await
                .is_ok_and(|v| v.boot_id.as_deref() != boot && kept(&v)),
            "services" => session
                .call_node::<NodeHealth>(name, Method::GET, "/v1/health", None)
                .await
                .is_ok(),
            _ => session
                .call_node::<PostgresStatus>(name, Method::GET, "/v1/postgres", None)
                .await
                .is_ok_and(|s| {
                    s.mode != PostgresMode::Ha
                        || s.members.iter().any(|m| {
                            m.name == node.name
                                && matches!(m.state.as_str(), "running" | "streaming")
                        })
                }),
        };
        if ready {
            step = match step {
                "reboot" => "services",
                "services" => "postgres",
                _ => return Ok(()),
            };
        }
    }
    bail!(
        "{}: didn't come back from its reboot (waiting for {step})",
        node.name
    )
}

/// Whether a boot is past falling back on its own. A release from before
/// `boot_blessed` (one rolled back to) says only that it completed.
fn kept(v: &NodeVersion) -> bool {
    v.boot_blessed.unwrap_or(v.boot_complete)
}

/// In HA mode, the leader goes last, so a restart-mode change restarts every
/// replica before the leader hands off (§4.5).
async fn leader_last(session: &Session, mut nodes: Vec<NodeRef>) -> Vec<NodeRef> {
    if let Ok(status) = session
        .call_node::<PostgresStatus>(None, Method::GET, "/v1/postgres", None)
        .await
        && status.mode == PostgresMode::Ha
        && let Some(leader) = status.members.iter().find(|m| m.role == "leader")
    {
        nodes.sort_by_key(|n| n.name == leader.name);
    }
    nodes
}

fn print_changes(node: &str, changes: &[ConfigChange]) {
    if changes.is_empty() {
        println!("{node}: no changes");
        return;
    }
    println!("{node}:");
    let width = changes.iter().map(|c| c.path.len()).max().unwrap_or(0);
    for c in changes {
        let mode = serde_json::to_value(c.mode).ok();
        println!(
            "  {:<width$}  {:<9}  {} -> {}",
            c.path,
            mode.as_ref().and_then(|m| m.as_str()).unwrap_or("?"),
            c.old.as_deref().unwrap_or("(unset)"),
            c.new.as_deref().unwrap_or("(unset)"),
        );
    }
}

/// A node in maintenance mode, by the ticket it prints (§3.4).
fn by_ticket(name: &str, ticket: &str) -> anyhow::Result<NodeRef> {
    let addr = parse_ticket(ticket)?;
    Ok(NodeRef {
        name: name.into(),
        node_id: addr.id,
        relay: None,
        addrs: addr.ip_addrs().copied().collect(),
    })
}

/// What a node in maintenance mode reports: enough to write its node file.
pub async fn maintenance_info(key: SecretKey, ticket: &str) -> anyhow::Result<()> {
    let session = Session::detached(key).await?;
    let node = by_ticket("node", ticket)?;
    let result = async {
        let resp = session
            .client(&node, NODE_ALPN)
            .await?
            .get("/v1/maintenance")
            .await?;
        if !resp.status().is_success() {
            bail!("{}", problem(resp.status().as_u16(), resp.body()));
        }
        Ok(serde_json::from_slice::<MaintenanceInfo>(resp.body())?)
    }
    .await;
    session.close().await;
    let info = result?;
    println!("endpoint  {}", info.endpoint_id);
    println!(
        "version   {}{}",
        info.version,
        info.git_sha.map(|s| format!(" ({s})")).unwrap_or_default()
    );
    println!("hostname  {}", info.hostname);
    println!(
        "memory    {:.1} GiB",
        info.memory_bytes as f64 / f64::from(1u32 << 30)
    );
    println!(
        "kvm       {}",
        if info.kvm {
            "yes"
        } else {
            "no: it can't take the worker role"
        }
    );
    if info.installer {
        println!("installer: a config installs it to its node.install_disk");
    }
    println!("disks:");
    for d in &info.disks {
        println!(
            "  {:<8} {:>9}  {}  {}",
            d.name,
            format!("{:.1} GiB", d.size as f64 / f64::from(1u32 << 30)),
            d.model.as_deref().unwrap_or("-"),
            d.serial.as_deref().unwrap_or("-")
        );
        for id in &d.by_id {
            println!("           {id}");
        }
    }
    println!("interfaces:");
    for i in &info.interfaces {
        println!(
            "  {:<8} {:<17}  {}",
            i.name,
            i.mac.as_deref().unwrap_or("-"),
            i.addresses.join(" ")
        );
    }
    Ok(())
}

/// Give a node in maintenance mode its first config: it must list the key
/// that signs it (§4.4).
pub async fn apply_maintenance(
    repo: &Repo,
    key: SecretKey,
    name: &str,
    ticket: &str,
    mut endpoints: BTreeMap<String, String>,
) -> anyhow::Result<()> {
    let node = by_ticket(name, ticket)?;
    let issued_at = time::OffsetDateTime::now_utc().unix_timestamp();
    // The ticket's endpoint, whatever the client file says: new hardware.
    endpoints.insert(name.to_owned(), node.node_id.to_string());
    let signed = sign_node(repo, &key, name, issued_at, &endpoints)?;
    let relay = repo.node_config(name)?.node.and_then(|n| n.iroh.relay_url);
    let session = Session::detached(key).await?;
    let result = async {
        let resp = session
            .client(&node, NODE_ALPN)
            .await?
            .request(
                Method::POST,
                "/v1/maintenance/config",
                Some(serde_json::to_vec(&signed)?),
            )
            .await?;
        if !resp.status().is_success() {
            bail!("{name}: {}", problem(resp.status().as_u16(), resp.body()));
        }
        Ok(serde_json::from_slice::<MaintenanceApplied>(resp.body())?)
    }
    .await;
    session.close().await;
    let applied = result?;
    let addrs: Vec<String> = node.addrs.iter().map(|a| format!("\"{a}\"")).collect();
    match &applied.installed_to {
        Some(disk) => {
            println!("{name}: adopted its config; installed to {disk}, rebooting into it")
        }
        None => println!("{name}: adopted its config; starting its services"),
    }
    println!("its entry for your client file (§5.5):");
    println!(
        "  {{ name = \"{name}\", node_id = \"{}\"{}, addrs = [{}] }}",
        node.node_id,
        relay
            .map(|r| format!(", relay = \"{r}\""))
            .unwrap_or_default(),
        addrs.join(", ")
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_upgrade_waits_for_the_blessing_not_boot_complete() {
        let v = |complete, blessed| NodeVersion {
            node: "cp1".into(),
            version: "0.1".into(),
            git_sha: None,
            boot_id: Some("b".into()),
            image_version: Some("2".into()),
            boot_complete: complete,
            boot_blessed: blessed,
            arch: None,
            secure_boot_certificate_sha256: None,
            pcr_public_key_sha256: None,
            release_floor: None,
        };
        assert!(!kept(&v(true, Some(false))));
        assert!(kept(&v(true, Some(true))));
        // A release from before the field, rolled back to.
        assert!(kept(&v(true, None)));
        assert!(!kept(&v(false, None)));
    }

    #[test]
    fn ci_keys_come_from_a_file_or_64_hex_characters() {
        let env = "ANASTRO_DEPLOY_KEY";
        assert!(ci_key_from(None, None, env).unwrap().is_none());
        assert!(ci_key_from(None, Some("  ".into()), env).unwrap().is_none());

        let key = SecretKey::generate();
        let hex = data_encoding::HEXLOWER.encode(&key.to_bytes());
        let given = format!("  {}\n", hex.to_uppercase());
        assert_eq!(
            ci_key_from(None, Some(given), env)
                .unwrap()
                .unwrap()
                .public(),
            key.public()
        );
        for bad in ["abcd".to_owned(), "zz".to_owned(), format!("{hex}00")] {
            let err = ci_key_from(None, Some(bad.clone()), env).unwrap_err();
            assert!(err.to_string().contains(env), "{bad}: {err}");
        }

        let dir = tempfile::tempdir().unwrap();
        // The key loader refuses symlinked components, like macOS's /var.
        let file = dir.path().canonicalize().unwrap().join("deploy.key");
        let from_file = anastro_iroh_transport::load_or_create_key(&file).unwrap();
        // A file wins over the variable.
        assert_eq!(
            ci_key_from(Some(&file), Some(hex), env)
                .unwrap()
                .unwrap()
                .public(),
            from_file.public()
        );
    }

    fn test_manifest(names: &[&str]) -> ReleaseManifest {
        let hash = "0".repeat(64);
        let sums = names
            .iter()
            .map(|name| format!("{hash}  {name}\n"))
            .collect::<String>();
        parse_release_manifest(sums.as_bytes()).unwrap()
    }

    fn valid_release_names() -> [&'static str; 4] {
        [
            "anastro_1.efi",
            "anastro_1_00000000-0000-0000-0000-000000000001.store.raw",
            "anastro_1_00000000-0000-0000-0000-000000000002.verity.raw",
            RELEASE_SECURITY_FILE,
        ]
    }

    fn write_test_release(dir: &Path, uki: &[u8]) {
        use sha2::{Digest as _, Sha256};

        let uki_hash = data_encoding::HEXLOWER.encode(&Sha256::digest(uki));
        let security = format!(
            r#"{{"format":3,"version":"1","secure_boot":true,"pcrs":[7,11],"epoch":1,"generation":1,"policy_refs":["anastro-epoch-1"],"uki":"anastro_1.efi","uki_sha256":"{uki_hash}","architecture":"x86_64","secure_boot_certificate_sha256":"0062eb4bce2d3b852916020d71087c22611b27394e60927ff5fbfaa9660ed482","pcr_public_key_sha256":"bf934d16de703a06e50a36850868c3d2e9f2940c2c6d15fe5924143ca1d6edf9"}}"#
        );
        let files: [(&str, &[u8]); 4] = [
            ("anastro_1.efi", uki),
            (
                "anastro_1_00000000-0000-0000-0000-000000000001.store.raw",
                b"store",
            ),
            (
                "anastro_1_00000000-0000-0000-0000-000000000001.verity.raw",
                b"verity",
            ),
            (RELEASE_SECURITY_FILE, security.as_bytes()),
        ];
        for (name, bytes) in files {
            std::fs::write(dir.join(name), bytes).unwrap();
        }
        rewrite_test_manifest(dir);
    }

    fn rewrite_test_manifest(dir: &Path) {
        use sha2::{Digest as _, Sha256};

        let names = [
            "anastro_1.efi",
            "anastro_1_00000000-0000-0000-0000-000000000001.store.raw",
            "anastro_1_00000000-0000-0000-0000-000000000001.verity.raw",
            RELEASE_SECURITY_FILE,
        ];
        let sums = names
            .into_iter()
            .map(|name| {
                let bytes = std::fs::read(dir.join(name)).unwrap();
                format!(
                    "{}  {name}\n",
                    data_encoding::HEXLOWER.encode(&Sha256::digest(bytes))
                )
            })
            .collect::<String>();
        std::fs::write(dir.join("SHA256SUMS"), sums).unwrap();
    }

    #[test]
    fn release_manifest_requires_the_exact_canonical_artifact_set() {
        let names = valid_release_names();
        let manifest = test_manifest(&names);
        let artifacts = release_artifacts(&manifest).unwrap();
        assert_eq!(artifacts.len(), 4);

        for invalid in [
            vec![names[0], names[1], names[2]],
            vec![names[0], names[1], names[2], names[3], "release-notes.txt"],
            vec![
                names[0],
                names[1],
                "anastro_1_10000000-0000-0000-0000-000000000001.store.raw",
                names[2],
                names[3],
            ],
            vec![names[0], names[1], names[2], "ANASTRO-SECURITY.JSON"],
            vec![names[0], names[1], names[2], "ANASTRO-SECURİTY.json"],
            vec![
                names[0],
                "anastro_2_00000000-0000-0000-0000-000000000001.store.raw",
                names[2],
                names[3],
            ],
        ] {
            assert!(release_artifacts(&test_manifest(&invalid)).is_err());
        }

        let hash = "0".repeat(64);
        let duplicate = format!("{hash}  {}\n{hash}  {}\n", names[0], names[0]);
        assert!(parse_release_manifest(duplicate.as_bytes()).is_err());
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn release_artifact_hash_limits_reject_sparse_files_without_reading_them() {
        let directory = tempfile::tempdir().unwrap();
        let release = ReleaseDirectory::open(directory.path()).unwrap();
        for (name, max) in [
            ("oversized-uki", MAX_UKI_BYTES as u64),
            ("oversized-store", MAX_RELEASE_STORE_BYTES),
            ("oversized-verity", MAX_RELEASE_VERITY_BYTES),
            ("oversized-security", MAX_RELEASE_SECURITY_BYTES as u64),
        ] {
            let path = directory.path().join(name);
            let file = std::fs::File::create(&path).unwrap();
            file.set_len(max.checked_add(1).unwrap()).unwrap();
            drop(file);

            let error = release.open_input(name).unwrap().sha256(max).unwrap_err();
            assert!(error.to_string().contains("byte limit"), "{error:#}");
        }
    }

    #[test]
    fn bounded_hash_accepts_the_exact_limit_and_reads_at_most_limit_plus_one() {
        use std::cell::Cell;
        use std::io::Read;
        use std::rc::Rc;

        use sha2::Digest as _;

        let exact = vec![0x5a; 4096];
        let (digest, bytes) =
            sha256_bounded_reader(std::io::Cursor::new(&exact), exact.len() as u64).unwrap();
        assert_eq!(bytes, exact.len() as u64);
        assert_eq!(
            digest,
            data_encoding::HEXLOWER.encode(&sha2::Sha256::digest(&exact))
        );

        struct CountingReader(Rc<Cell<u64>>);
        impl Read for CountingReader {
            fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
                self.0.set(self.0.get() + buffer.len() as u64);
                buffer.fill(0);
                Ok(buffer.len())
            }
        }

        let read = Rc::new(Cell::new(0));
        let max = 17;
        assert!(sha256_bounded_reader(CountingReader(Rc::clone(&read)), max).is_err());
        assert_eq!(read.get(), max + 1);
        assert!(sha256_bounded_reader(std::io::empty(), u64::MAX).is_err());
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn signature_temporaries(dir: &Path) -> Vec<std::ffi::OsString> {
        std::fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .filter(|name| {
                name.to_string_lossy()
                    .starts_with(RELEASE_SIGNATURE_TEMP_PREFIX)
            })
            .collect()
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn assert_no_signature_temporaries(dir: &Path) {
        let names = signature_temporaries(dir);
        assert!(
            names.is_empty(),
            "temporary signature files remain: {names:?}"
        );
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn hold_release_publication_lock(path: &Path) -> ReleasePublicationLock {
        use rustix::fs::{FlockOperation, Mode, OFlags};

        let directory = rustix::fs::open(
            path,
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .unwrap();
        rustix::fs::flock(&directory, FlockOperation::NonBlockingLockExclusive).unwrap();
        ReleasePublicationLock { directory }
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn release_signature_lock_times_out_at_the_deadline_before_loading_the_key() {
        use std::cell::{Cell, RefCell};
        use std::rc::Rc;
        use std::time::{Duration, Instant};

        let release = tempfile::tempdir().unwrap();
        let holder = Rc::new(RefCell::new(Some(hold_release_publication_lock(
            release.path(),
        ))));
        let started = Instant::now();
        let elapsed = Rc::new(Cell::new(Duration::ZERO));
        let waits = Rc::new(RefCell::new(Vec::new()));
        let mut now = {
            let elapsed = Rc::clone(&elapsed);
            move || started + elapsed.get()
        };
        let mut wait = {
            let elapsed = Rc::clone(&elapsed);
            let holder = Rc::clone(&holder);
            let waits = Rc::clone(&waits);
            move |duration| {
                waits.borrow_mut().push(duration);
                elapsed.set(elapsed.get() + duration);
                if elapsed.get() == Duration::from_millis(25) {
                    drop(holder.borrow_mut().take());
                }
                Ok(())
            }
        };

        let missing_key = release.path().join("missing-operator.key");
        let error = sign_release_from_operator_key_unix_with(
            &missing_key,
            release.path(),
            Path::new("unused-certificate"),
            Path::new("unused-pcr-key"),
            Duration::from_millis(25),
            &mut now,
            &mut wait,
        )
        .unwrap_err();

        assert_eq!(error.to_string(), "release is already being signed");
        assert_eq!(elapsed.get(), Duration::from_millis(25));
        assert_eq!(
            waits.borrow().as_slice(),
            [Duration::from_millis(10), Duration::from_millis(15)]
        );
        assert!(
            !missing_key.exists(),
            "lock contention must not load or create the operator key"
        );
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn release_signature_lock_acquires_when_holder_releases_before_deadline() {
        use std::cell::Cell;
        use std::rc::Rc;
        use std::time::{Duration, Instant};

        let release = tempfile::tempdir().unwrap();
        let directory = ReleaseDirectory::open(release.path()).unwrap();
        let mut holder = Some(hold_release_publication_lock(release.path()));
        let started = Instant::now();
        let elapsed = Rc::new(Cell::new(Duration::ZERO));
        let mut now = {
            let elapsed = Rc::clone(&elapsed);
            move || started + elapsed.get()
        };
        let mut wait = |duration| {
            elapsed.set(elapsed.get() + duration);
            drop(holder.take());
            Ok(())
        };

        let lock = directory
            .lock_publication_with(Duration::from_millis(25), &mut now, &mut wait)
            .unwrap();
        assert_eq!(elapsed.get(), Duration::from_millis(10));
        drop(lock);
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn release_signature_lock_wait_can_be_cancelled() {
        use std::time::{Duration, Instant};

        let release = tempfile::tempdir().unwrap();
        let directory = ReleaseDirectory::open(release.path()).unwrap();
        let holder = hold_release_publication_lock(release.path());
        let mut now = Instant::now;
        let mut wait = |_| bail!("test cancellation");

        let error = directory
            .lock_publication_with(Duration::from_secs(1), &mut now, &mut wait)
            .unwrap_err();
        assert!(error.to_string().contains("waiting for release signature"));
        assert!(format!("{error:#}").contains("test cancellation"));

        drop(holder);
        directory.lock_publication().unwrap();
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn release_signature_lock_rejects_directory_replacement_while_waiting() {
        use std::time::{Duration, Instant};

        let root = tempfile::tempdir().unwrap();
        let release = root.path().join("release");
        let displaced = root.path().join("displaced");
        std::fs::create_dir(&release).unwrap();
        let directory = ReleaseDirectory::open(&release).unwrap();
        let _holder = hold_release_publication_lock(&release);
        let mut now = Instant::now;
        let mut replaced = false;
        let mut wait = |_| {
            assert!(!replaced);
            std::fs::rename(&release, &displaced)?;
            std::fs::create_dir(&release)?;
            replaced = true;
            Ok(())
        };

        let error = directory
            .lock_publication_with(Duration::from_secs(1), &mut now, &mut wait)
            .unwrap_err();
        assert!(
            error.to_string().contains("release directory path")
                && error.to_string().contains("was replaced"),
            "{error:#}"
        );
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn wait_for_test_path(path: &Path) {
        for _ in 0..2_000 {
            if path.exists() {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        panic!("timed out waiting for {}", path.display());
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn release_signature_subprocess() {
        let Some(release) = std::env::var_os("ANASTRO_TEST_SIGN_RELEASE_DIR") else {
            return;
        };
        let action = std::env::var("ANASTRO_TEST_SIGN_ACTION").unwrap();
        let release = PathBuf::from(release);
        let marker = |name: &str| release.join(name);
        let directory = ReleaseDirectory::open(&release).unwrap();

        match action.as_str() {
            "fail-after-publish" => {
                let error = directory
                    .install_signature_checkpointed(
                        b"first publisher",
                        || Ok(()),
                        |point, _| {
                            if point == ReleasePublicationPoint::Published {
                                std::fs::write(marker("first-published"), [])?;
                                wait_for_test_path(&marker("allow-first-failure"));
                                bail!("expected first publisher failure");
                            }
                            Ok(())
                        },
                    )
                    .unwrap_err();
                assert!(
                    error
                        .to_string()
                        .contains("expected first publisher failure"),
                    "{error:#}"
                );
            }
            "publish-second" => {
                std::fs::write(marker("second-attempting"), []).unwrap();
                directory.install_signature(b"second publisher").unwrap();
                std::fs::write(marker("second-published"), []).unwrap();
            }
            "die-while-locked" => {
                directory
                    .install_signature_checkpointed(
                        b"abandoned publisher",
                        || Ok(()),
                        |point, _| {
                            if point == ReleasePublicationPoint::TemporaryCreated {
                                std::fs::write(marker("death-lock-held"), [])?;
                                loop {
                                    std::thread::sleep(std::time::Duration::from_secs(1));
                                }
                            }
                            Ok(())
                        },
                    )
                    .unwrap();
                panic!("death helper unexpectedly completed");
            }
            "die-after-publish" => {
                directory
                    .install_signature_checkpointed(
                        b"publisher killed after publication",
                        || Ok(()),
                        |point, _| {
                            if point == ReleasePublicationPoint::Published {
                                std::fs::write(marker("death-after-publish"), [])?;
                                loop {
                                    std::thread::sleep(std::time::Duration::from_secs(1));
                                }
                            }
                            Ok(())
                        },
                    )
                    .unwrap();
                panic!("post-publication death helper unexpectedly completed");
            }
            other => panic!("unknown release signature subprocess action {other}"),
        }
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn release_signature_child(release: &Path, action: &str) -> std::process::Child {
        std::process::Command::new(std::env::current_exe().unwrap())
            .arg("release_signature_subprocess")
            .arg("--nocapture")
            .env("ANASTRO_TEST_SIGN_RELEASE_DIR", release)
            .env("ANASTRO_TEST_SIGN_ACTION", action)
            .spawn()
            .unwrap()
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn release_signature_publishers_are_serialized_across_processes() {
        const OLD: &[u8] = b"previous signature";

        for had_previous_signature in [false, true] {
            let release = tempfile::tempdir().unwrap();
            let signature = release.path().join(RELEASE_SIGNATURE_FILE);
            if had_previous_signature {
                std::fs::write(&signature, OLD).unwrap();
            }

            let mut first = release_signature_child(release.path(), "fail-after-publish");
            wait_for_test_path(&release.path().join("first-published"));
            let mut second = release_signature_child(release.path(), "publish-second");
            wait_for_test_path(&release.path().join("second-attempting"));
            std::thread::sleep(std::time::Duration::from_millis(100));
            assert!(
                !release.path().join("second-published").exists(),
                "second publisher bypassed the first publisher's directory lock"
            );

            std::fs::write(release.path().join("allow-first-failure"), []).unwrap();
            assert!(first.wait().unwrap().success());
            assert!(second.wait().unwrap().success());
            assert_eq!(std::fs::read(&signature).unwrap(), b"second publisher");
            assert_no_signature_temporaries(release.path());
        }
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn release_signature_lock_dies_with_process_and_retry_ignores_stale_stage() {
        let release = tempfile::tempdir().unwrap();
        let signature = release.path().join(RELEASE_SIGNATURE_FILE);
        let mut child = release_signature_child(release.path(), "die-while-locked");
        wait_for_test_path(&release.path().join("death-lock-held"));

        child.kill().unwrap();
        let _ = child.wait().unwrap();

        ReleaseDirectory::open(release.path())
            .unwrap()
            .install_signature(b"retry publisher")
            .unwrap();
        assert_eq!(std::fs::read(signature).unwrap(), b"retry publisher");
        let stale_stages = std::fs::read_dir(release.path())
            .unwrap()
            .filter_map(Result::ok)
            .filter(|entry| {
                entry
                    .file_name()
                    .to_string_lossy()
                    .starts_with(RELEASE_SIGNATURE_TEMP_PREFIX)
            })
            .count();
        assert_eq!(
            stale_stages, 1,
            "retry touched another process's stale stage"
        );
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn release_signature_process_death_after_publication_preserves_output_and_retries() {
        const OLD: &[u8] = b"previous signature";
        const PUBLISHED: &[u8] = b"publisher killed after publication";
        const RETRY: &[u8] = b"retry publisher";

        for had_previous_signature in [false, true] {
            let release = tempfile::tempdir().unwrap();
            let signature = release.path().join(RELEASE_SIGNATURE_FILE);
            if had_previous_signature {
                std::fs::write(&signature, OLD).unwrap();
            }
            let mut child = release_signature_child(release.path(), "die-after-publish");
            wait_for_test_path(&release.path().join("death-after-publish"));
            assert_eq!(std::fs::read(&signature).unwrap(), PUBLISHED);

            child.kill().unwrap();
            let _ = child.wait().unwrap();

            assert_eq!(std::fs::read(&signature).unwrap(), PUBLISHED);
            assert_eq!(
                signature_temporaries(release.path()).len(),
                1,
                "process death should leave only its protected staging directory"
            );

            ReleaseDirectory::open(release.path())
                .unwrap()
                .install_signature(RETRY)
                .unwrap();
            assert_eq!(std::fs::read(&signature).unwrap(), RETRY);
            assert_eq!(
                signature_temporaries(release.path()).len(),
                1,
                "retry touched the dead publisher's stale stage"
            );
        }
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[derive(Clone, Copy, Debug)]
    enum PublicationAttack {
        Swap,
        Unlink,
        Symlink,
        HardLink,
        Replace,
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn attack_publication_entry(
        attack: PublicationAttack,
        path: &Path,
        root: &Path,
    ) -> anyhow::Result<()> {
        use std::os::unix::fs::symlink;

        let displaced = root.join("displaced");
        let malicious = root.join("malicious");
        std::fs::write(&malicious, b"attacker bytes")?;
        match attack {
            PublicationAttack::Swap => {
                std::fs::rename(path, &displaced)?;
                std::fs::rename(&malicious, path)?;
            }
            PublicationAttack::Unlink => std::fs::remove_file(path)?,
            PublicationAttack::Symlink => {
                std::fs::remove_file(path)?;
                symlink(&malicious, path)?;
            }
            PublicationAttack::HardLink => {
                std::fs::hard_link(path, &displaced)?;
                std::fs::write(&displaced, b"attacker bytes")?;
            }
            PublicationAttack::Replace => std::fs::rename(&malicious, path)?,
        }
        Ok(())
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn release_signature_publication_rejects_entry_attacks_at_every_boundary() {
        const SIGNED: &[u8] = b"exact signed bytes";
        const OLD: &[u8] = b"previous signature";

        for had_previous_signature in [false, true] {
            for point in [
                ReleasePublicationPoint::TemporaryCreated,
                ReleasePublicationPoint::FileSynced,
                ReleasePublicationPoint::IdentityChecked,
                ReleasePublicationPoint::Published,
                ReleasePublicationPoint::PublishedIdentityChecked,
                ReleasePublicationPoint::BeforeDirectorySync,
                ReleasePublicationPoint::DirectorySynced,
            ] {
                for attack in [
                    PublicationAttack::Swap,
                    PublicationAttack::Unlink,
                    PublicationAttack::Symlink,
                    PublicationAttack::HardLink,
                    PublicationAttack::Replace,
                ] {
                    let root = tempfile::tempdir().unwrap();
                    let release = root.path().join("release");
                    std::fs::create_dir(&release).unwrap();
                    let signature = release.join(RELEASE_SIGNATURE_FILE);
                    if had_previous_signature {
                        std::fs::write(&signature, OLD).unwrap();
                    }
                    let directory = ReleaseDirectory::open(&release).unwrap();
                    let mut attacked = false;

                    let result = directory.install_signature_checkpointed(
                        SIGNED,
                        || Ok(()),
                        |seen, path| {
                            if seen == point {
                                attack_publication_entry(attack, path, root.path())?;
                                attacked = true;
                            }
                            Ok(())
                        },
                    );

                    assert!(attacked, "checkpoint {point:?} was not reached");
                    assert!(
                        result.is_err(),
                        "{attack:?} at {point:?} unexpectedly succeeded"
                    );
                    let after_publication = matches!(
                        point,
                        ReleasePublicationPoint::Published
                            | ReleasePublicationPoint::PublishedIdentityChecked
                            | ReleasePublicationPoint::BeforeDirectorySync
                            | ReleasePublicationPoint::DirectorySynced
                    );
                    let missing_destination =
                        after_publication && matches!(attack, PublicationAttack::Unlink);
                    if after_publication && !missing_destination {
                        assert_eq!(
                            std::fs::read(&signature).unwrap(),
                            b"attacker bytes",
                            "{attack:?} at {point:?} was changed after publication"
                        );
                    } else if missing_destination {
                        assert!(
                            !signature.exists(),
                            "{attack:?} at {point:?} recreated a removed destination entry"
                        );
                    } else if had_previous_signature {
                        assert_eq!(
                            std::fs::read(&signature).unwrap(),
                            OLD,
                            "{attack:?} at {point:?} did not preserve the prior signature"
                        );
                    } else {
                        assert!(
                            !signature.exists(),
                            "{attack:?} at {point:?} left a published entry"
                        );
                    }
                    let foreign_staging_entry = matches!(
                        (point, attack),
                        (
                            ReleasePublicationPoint::TemporaryCreated
                                | ReleasePublicationPoint::FileSynced
                                | ReleasePublicationPoint::IdentityChecked,
                            PublicationAttack::Swap
                                | PublicationAttack::Symlink
                                | PublicationAttack::Replace
                        )
                    );
                    if foreign_staging_entry {
                        assert_eq!(signature_temporaries(&release).len(), 1);
                    } else {
                        assert_no_signature_temporaries(&release);
                    }

                    directory.install_signature(SIGNED).unwrap();
                    assert_eq!(std::fs::read(&signature).unwrap(), SIGNED);
                    if foreign_staging_entry {
                        assert_eq!(signature_temporaries(&release).len(), 1);
                    } else {
                        assert_no_signature_temporaries(&release);
                    }
                }
            }
        }
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn release_signature_failure_boundaries_preserve_the_current_output_and_retry() {
        const SIGNED: &[u8] = b"exact signed bytes";
        const OLD: &[u8] = b"previous signature";

        for had_previous_signature in [false, true] {
            for point in [
                ReleasePublicationPoint::TemporaryCreated,
                ReleasePublicationPoint::FileSynced,
                ReleasePublicationPoint::IdentityChecked,
                ReleasePublicationPoint::DestinationChecked,
                ReleasePublicationPoint::Published,
                ReleasePublicationPoint::PublishedIdentityChecked,
                ReleasePublicationPoint::BeforeDirectorySync,
                ReleasePublicationPoint::DirectorySynced,
            ] {
                let release = tempfile::tempdir().unwrap();
                let signature = release.path().join(RELEASE_SIGNATURE_FILE);
                if had_previous_signature {
                    std::fs::write(&signature, OLD).unwrap();
                }
                let directory = ReleaseDirectory::open(release.path()).unwrap();
                let mut interrupted = false;

                let error = directory
                    .install_signature_checkpointed(
                        SIGNED,
                        || Ok(()),
                        |seen, _| {
                            if seen == point {
                                interrupted = true;
                                bail!("simulated publication interruption");
                            }
                            Ok(())
                        },
                    )
                    .unwrap_err();

                assert!(interrupted, "checkpoint {point:?} was not reached");
                assert!(
                    error
                        .to_string()
                        .contains("simulated publication interruption"),
                    "{error:#}"
                );
                let after_publication = matches!(
                    point,
                    ReleasePublicationPoint::Published
                        | ReleasePublicationPoint::PublishedIdentityChecked
                        | ReleasePublicationPoint::BeforeDirectorySync
                        | ReleasePublicationPoint::DirectorySynced
                );
                if after_publication {
                    assert_eq!(std::fs::read(&signature).unwrap(), SIGNED);
                } else if had_previous_signature {
                    assert_eq!(std::fs::read(&signature).unwrap(), OLD);
                } else {
                    assert!(!signature.exists());
                }
                assert_no_signature_temporaries(release.path());

                directory.install_signature(SIGNED).unwrap();
                assert_eq!(std::fs::read(&signature).unwrap(), SIGNED);
                assert_no_signature_temporaries(release.path());
            }
        }
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn release_signature_post_publication_failure_never_replaces_a_later_writer() {
        const SIGNED: &[u8] = b"failed publisher";
        const OLD: &[u8] = b"previous signature";
        const WINNER: &[u8] = b"later valid signature";

        for had_previous_signature in [false, true] {
            for failure_at in [
                ReleasePublicationPoint::PublishedIdentityChecked,
                ReleasePublicationPoint::DirectorySynced,
            ] {
                let release = tempfile::tempdir().unwrap();
                let signature = release.path().join(RELEASE_SIGNATURE_FILE);
                if had_previous_signature {
                    std::fs::write(&signature, OLD).unwrap();
                }
                let directory = ReleaseDirectory::open(release.path()).unwrap();
                let mut failed_publication = false;
                let mut installed_winner = false;

                let error = directory
                    .install_signature_checkpointed(
                        SIGNED,
                        || Ok(()),
                        |seen, path| {
                            if seen == failure_at {
                                let winner = release.path().join("later-winner");
                                std::fs::write(&winner, WINNER)?;
                                std::fs::rename(winner, path)?;
                                installed_winner = true;
                                failed_publication = true;
                                bail!("injected post-publication failure");
                            }
                            Ok(())
                        },
                    )
                    .unwrap_err();

                assert!(failed_publication);
                assert!(installed_winner);
                assert!(
                    error
                        .to_string()
                        .contains("injected post-publication failure"),
                    "{error:#}"
                );
                assert_eq!(std::fs::read(&signature).unwrap(), WINNER);
                assert_no_signature_temporaries(release.path());
            }
        }
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn release_signature_directory_sync_failure_preserves_published_output() {
        const SIGNED: &[u8] = b"published signature";
        const OLD: &[u8] = b"previous signature";

        for had_previous_signature in [false, true] {
            let release = tempfile::tempdir().unwrap();
            let signature = release.path().join(RELEASE_SIGNATURE_FILE);
            if had_previous_signature {
                std::fs::write(&signature, OLD).unwrap();
            }
            let directory = ReleaseDirectory::open(release.path()).unwrap();
            let mut failed_sync = false;

            let error = directory
                .install_signature_checkpointed(
                    SIGNED,
                    || Ok(()),
                    |point, _| {
                        if point == ReleasePublicationPoint::BeforeDirectorySync {
                            failed_sync = true;
                            bail!("simulated release directory fsync failure");
                        }
                        Ok(())
                    },
                )
                .unwrap_err();

            assert!(failed_sync);
            assert!(
                error
                    .to_string()
                    .contains("simulated release directory fsync failure"),
                "{error:#}"
            );
            assert_eq!(std::fs::read(&signature).unwrap(), SIGNED);
            assert_no_signature_temporaries(release.path());
        }
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn release_signature_cleanup_failure_keeps_verified_output_and_retry_works() {
        const SIGNED: &[u8] = b"verified signature";
        const RETRY: &[u8] = b"retry signature";

        let release = tempfile::tempdir().unwrap();
        let signature = release.path().join(RELEASE_SIGNATURE_FILE);
        let foreign = release.path().join("foreign-staging-entry");
        let mut staging = None;
        let directory = ReleaseDirectory::open(release.path()).unwrap();

        let error = directory
            .install_signature_checkpointed(
                SIGNED,
                || Ok(()),
                |point, path| {
                    if point == ReleasePublicationPoint::TemporaryCreated {
                        staging = path.parent().map(Path::to_owned);
                    }
                    if point == ReleasePublicationPoint::DirectorySynced {
                        let staging = staging.as_ref().expect("temporary was created");
                        std::fs::rename(staging, &foreign)?;
                        std::fs::create_dir(staging)?;
                    }
                    Ok(())
                },
            )
            .unwrap_err();

        assert!(
            error
                .to_string()
                .contains("staging directory changed before cleanup"),
            "{error:#}"
        );
        assert_eq!(std::fs::read(&signature).unwrap(), SIGNED);
        directory.install_signature(RETRY).unwrap();
        assert_eq!(std::fs::read(&signature).unwrap(), RETRY);
        assert!(foreign.is_dir());
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn release_signature_no_clobber_race_preserves_winner_and_retries() {
        const SIGNED: &[u8] = b"exact signed bytes";
        const RACING: &[u8] = b"concurrent valid signature";

        let release = tempfile::tempdir().unwrap();
        let signature = release.path().join(RELEASE_SIGNATURE_FILE);
        let directory = ReleaseDirectory::open(release.path()).unwrap();
        let mut raced = false;

        let error = directory
            .install_signature_checkpointed(
                SIGNED,
                || Ok(()),
                |seen, path| {
                    if seen == ReleasePublicationPoint::DestinationChecked {
                        std::fs::write(path, RACING)?;
                        raced = true;
                    }
                    Ok(())
                },
            )
            .unwrap_err();

        assert!(raced);
        assert!(
            error.to_string().contains("without replacement"),
            "{error:#}"
        );
        assert_eq!(std::fs::read(&signature).unwrap(), RACING);
        assert_no_signature_temporaries(release.path());

        directory.install_signature(SIGNED).unwrap();
        assert_eq!(std::fs::read(&signature).unwrap(), SIGNED);
        assert_no_signature_temporaries(release.path());
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn release_signature_publication_race_preserves_a_noncooperating_writer() {
        const SIGNED: &[u8] = b"exact signed bytes";
        const OLD: &[u8] = b"previous signature";
        const WINNER: &[u8] = b"non-cooperating writer";

        for had_previous_signature in [false, true] {
            let release = tempfile::tempdir().unwrap();
            let signature = release.path().join(RELEASE_SIGNATURE_FILE);
            if had_previous_signature {
                std::fs::write(&signature, OLD).unwrap();
            }
            let directory = ReleaseDirectory::open(release.path()).unwrap();
            let mut raced = false;

            let error = directory
                .install_signature_checkpointed(
                    SIGNED,
                    || Ok(()),
                    |point, path| {
                        if point == ReleasePublicationPoint::DestinationChecked {
                            let winner = release.path().join("non-cooperating-writer");
                            std::fs::write(&winner, WINNER)?;
                            std::fs::rename(winner, path)?;
                            raced = true;
                        }
                        Ok(())
                    },
                )
                .unwrap_err();

            assert!(raced);
            if had_previous_signature {
                assert!(
                    error
                        .to_string()
                        .contains("displaced release signature changed"),
                    "{error:#}"
                );
                assert_eq!(std::fs::read(&signature).unwrap(), SIGNED);
                let stages = signature_temporaries(release.path());
                assert_eq!(stages.len(), 1);
                assert_eq!(
                    std::fs::read(
                        release
                            .path()
                            .join(&stages[0])
                            .join(RELEASE_SIGNATURE_STAGED_FILE),
                    )
                    .unwrap(),
                    WINNER
                );
            } else {
                assert!(
                    error.to_string().contains("without replacement"),
                    "{error:#}"
                );
                assert_eq!(std::fs::read(&signature).unwrap(), WINNER);
                assert_no_signature_temporaries(release.path());
            }
        }
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn assert_restored_release_input_swap_is_rejected(name: &str) {
        let root = tempfile::tempdir().unwrap();
        let release = root.path().join("release");
        std::fs::create_dir(&release).unwrap();
        write_test_release(
            &release,
            include_bytes!("../../config/tests/signed-uki-x86_64.efi"),
        );
        let original = release.join(name);
        let saved = root.path().join("saved-input");
        let replacement = root.path().join("replacement-input");
        let expected = std::fs::read(&original).unwrap();
        std::fs::write(&replacement, &expected).unwrap();
        let project = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let mut swapped = false;

        let error = sign_release_with(
            &SecretKey::generate(),
            &release,
            &project.join("nix/dev/secureboot/public/db.crt"),
            &project.join("nix/dev/secureboot/public/tpm2-pcr-public-key.pem"),
            |point, opened| {
                match point {
                    ReleaseSignPoint::BeforeInputOpen if opened == name => {
                        std::fs::rename(&original, &saved)?;
                        std::fs::rename(&replacement, &original)?;
                        swapped = true;
                    }
                    ReleaseSignPoint::BeforeSigning if swapped => {
                        std::fs::rename(&original, &replacement)?;
                        std::fs::rename(&saved, &original)?;
                    }
                    _ => {}
                }
                Ok(())
            },
        )
        .unwrap_err();

        assert!(swapped);
        assert!(
            error.to_string().contains("changed during release signing"),
            "{error:#}"
        );
        assert_eq!(std::fs::read(&original).unwrap(), expected);
        assert!(!release.join(RELEASE_SIGNATURE_FILE).exists());
        assert_no_signature_temporaries(&release);
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn release_signer_verifies_real_uki_before_operator_signature() {
        let release = tempfile::tempdir().unwrap();
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let certificate = root.join("nix/dev/secureboot/public/db.crt");
        let pcr_key = root.join("nix/dev/secureboot/public/tpm2-pcr-public-key.pem");
        write_test_release(
            release.path(),
            include_bytes!("../../config/tests/signed-uki-x86_64.efi"),
        );

        sign_release(
            &SecretKey::generate(),
            release.path(),
            &certificate,
            &pcr_key,
        )
        .unwrap();
        assert!(release.path().join("SHA256SUMS.sig").is_file());
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn release_signer_rejects_restored_directory_snapshot_swap() {
        let root = tempfile::tempdir().unwrap();
        let release = root.path().join("release");
        let alternate = root.path().join("alternate");
        let pinned = root.path().join("pinned");
        std::fs::create_dir(&release).unwrap();
        std::fs::create_dir(&alternate).unwrap();
        let uki = include_bytes!("../../config/tests/signed-uki-x86_64.efi");
        write_test_release(&release, uki);
        write_test_release(&alternate, uki);
        std::fs::write(
            alternate.join("anastro_1_00000000-0000-0000-0000-000000000001.store.raw"),
            b"alternate store",
        )
        .unwrap();
        rewrite_test_manifest(&alternate);
        let original_sums = std::fs::read(release.join("SHA256SUMS")).unwrap();
        let alternate_sums = std::fs::read(alternate.join("SHA256SUMS")).unwrap();
        assert_ne!(original_sums, alternate_sums);
        let project = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let mut swapped = false;

        let error = sign_release_with(
            &SecretKey::generate(),
            &release,
            &project.join("nix/dev/secureboot/public/db.crt"),
            &project.join("nix/dev/secureboot/public/tpm2-pcr-public-key.pem"),
            |point, _| {
                match point {
                    ReleaseSignPoint::DirectoryOpened => {
                        std::fs::rename(&release, &pinned)?;
                        std::fs::rename(&alternate, &release)?;
                        swapped = true;
                    }
                    ReleaseSignPoint::BeforeSigning if swapped => {
                        std::fs::rename(&release, &alternate)?;
                        std::fs::rename(&pinned, &release)?;
                    }
                    _ => {}
                }
                Ok(())
            },
        )
        .unwrap_err();

        assert!(swapped);
        assert!(
            error.to_string().contains("changed during release signing"),
            "{error:#}"
        );
        assert_eq!(
            std::fs::read(release.join("SHA256SUMS")).unwrap(),
            original_sums
        );
        assert_eq!(
            std::fs::read(alternate.join("SHA256SUMS")).unwrap(),
            alternate_sums
        );
        assert!(!release.join(RELEASE_SIGNATURE_FILE).exists());
        assert!(!alternate.join(RELEASE_SIGNATURE_FILE).exists());
        assert_no_signature_temporaries(&release);
        assert_no_signature_temporaries(&alternate);
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn release_signer_rejects_directory_swap_to_oversized_artifact_and_retries() {
        const OLD: &[u8] = b"previous signature";

        let root = tempfile::tempdir().unwrap();
        let release = root.path().join("release");
        let replacement = root.path().join("replacement");
        let pinned = root.path().join("pinned");
        std::fs::create_dir(&release).unwrap();
        std::fs::create_dir(&replacement).unwrap();
        let uki = include_bytes!("../../config/tests/signed-uki-x86_64.efi");
        write_test_release(&release, uki);
        write_test_release(&replacement, uki);
        std::fs::write(release.join(RELEASE_SIGNATURE_FILE), OLD).unwrap();
        let oversized =
            replacement.join("anastro_1_00000000-0000-0000-0000-000000000001.store.raw");
        std::fs::OpenOptions::new()
            .write(true)
            .open(&oversized)
            .unwrap()
            .set_len(MAX_RELEASE_STORE_BYTES + 1)
            .unwrap();
        let project = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let mut swapped = false;

        let error = sign_release_with(
            &SecretKey::generate(),
            &release,
            &project.join("nix/dev/secureboot/public/db.crt"),
            &project.join("nix/dev/secureboot/public/tpm2-pcr-public-key.pem"),
            |point, _| {
                if matches!(point, ReleaseSignPoint::DirectoryOpened) {
                    std::fs::rename(&release, &pinned)?;
                    std::fs::rename(&replacement, &release)?;
                    swapped = true;
                }
                Ok(())
            },
        )
        .unwrap_err();

        assert!(swapped);
        assert!(
            error.to_string().contains("release directory")
                && error.to_string().contains("changed during release signing")
                && !error.to_string().contains("byte limit"),
            "{error:#}"
        );
        assert_eq!(
            std::fs::read(pinned.join(RELEASE_SIGNATURE_FILE)).unwrap(),
            OLD
        );
        assert!(!release.join(RELEASE_SIGNATURE_FILE).exists());
        assert_no_signature_temporaries(&pinned);
        assert_no_signature_temporaries(&release);

        std::fs::rename(&release, &replacement).unwrap();
        std::fs::rename(&pinned, &release).unwrap();
        sign_release(
            &SecretKey::generate(),
            &release,
            &project.join("nix/dev/secureboot/public/db.crt"),
            &project.join("nix/dev/secureboot/public/tpm2-pcr-public-key.pem"),
        )
        .unwrap();
        assert_ne!(
            std::fs::read(release.join(RELEASE_SIGNATURE_FILE)).unwrap(),
            OLD
        );
        assert_eq!(
            std::fs::metadata(oversized).unwrap().len(),
            MAX_RELEASE_STORE_BYTES + 1
        );
        assert_no_signature_temporaries(&release);
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn release_signer_rejects_symlink_hardlink_and_duplicate_artifacts_then_retries() {
        use std::os::unix::fs::symlink;

        #[derive(Clone, Copy, Debug)]
        enum ArtifactAttack {
            Symlink,
            HardLink,
            Duplicate,
        }

        const OLD: &[u8] = b"previous signature";
        let project = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        for attack in [
            ArtifactAttack::Symlink,
            ArtifactAttack::HardLink,
            ArtifactAttack::Duplicate,
        ] {
            let root = tempfile::tempdir().unwrap();
            let release = root.path().join("release");
            std::fs::create_dir(&release).unwrap();
            write_test_release(
                &release,
                include_bytes!("../../config/tests/signed-uki-x86_64.efi"),
            );
            let signature = release.join(RELEASE_SIGNATURE_FILE);
            std::fs::write(&signature, OLD).unwrap();
            let artifact = release.join("anastro_1_00000000-0000-0000-0000-000000000001.store.raw");
            let saved_artifact = root.path().join("saved-artifact");
            let sums = release.join("SHA256SUMS");
            let saved_sums = std::fs::read(&sums).unwrap();

            match attack {
                ArtifactAttack::Symlink => {
                    std::fs::rename(&artifact, &saved_artifact).unwrap();
                    symlink(&saved_artifact, &artifact).unwrap();
                }
                ArtifactAttack::HardLink => {
                    std::fs::hard_link(&artifact, &saved_artifact).unwrap();
                }
                ArtifactAttack::Duplicate => {
                    let first = saved_sums
                        .split_inclusive(|byte| *byte == b'\n')
                        .next()
                        .unwrap();
                    let mut duplicate = saved_sums.clone();
                    duplicate.extend_from_slice(first);
                    std::fs::write(&sums, duplicate).unwrap();
                }
            }

            let error = sign_release(
                &SecretKey::generate(),
                &release,
                &project.join("nix/dev/secureboot/public/db.crt"),
                &project.join("nix/dev/secureboot/public/tpm2-pcr-public-key.pem"),
            )
            .unwrap_err();
            assert_eq!(
                std::fs::read(&signature).unwrap(),
                OLD,
                "{attack:?} changed the prior signature after {error:#}"
            );
            assert_no_signature_temporaries(&release);

            match attack {
                ArtifactAttack::Symlink => {
                    std::fs::remove_file(&artifact).unwrap();
                    std::fs::rename(&saved_artifact, &artifact).unwrap();
                }
                ArtifactAttack::HardLink => std::fs::remove_file(&saved_artifact).unwrap(),
                ArtifactAttack::Duplicate => std::fs::write(&sums, &saved_sums).unwrap(),
            }
            sign_release(
                &SecretKey::generate(),
                &release,
                &project.join("nix/dev/secureboot/public/db.crt"),
                &project.join("nix/dev/secureboot/public/tpm2-pcr-public-key.pem"),
            )
            .unwrap();
            assert_ne!(std::fs::read(&signature).unwrap(), OLD);
            assert_no_signature_temporaries(&release);
        }
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn release_signer_rejects_restored_manifest_swap() {
        assert_restored_release_input_swap_is_rejected("SHA256SUMS");
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn release_signer_rejects_restored_security_metadata_swap() {
        assert_restored_release_input_swap_is_rejected(RELEASE_SECURITY_FILE);
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn release_signer_rejects_restored_uki_swap() {
        assert_restored_release_input_swap_is_rejected("anastro_1.efi");
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn release_signer_rejects_restored_manifest_artifact_swap() {
        assert_restored_release_input_swap_is_rejected(
            "anastro_1_00000000-0000-0000-0000-000000000001.store.raw",
        );
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn release_signature_replaces_symlink_without_touching_external_file() {
        use std::os::unix::fs::symlink;

        let root = tempfile::tempdir().unwrap();
        let release = root.path().join("release");
        std::fs::create_dir(&release).unwrap();
        let sentinel = root.path().join("sentinel");
        std::fs::write(&sentinel, b"do not change").unwrap();
        symlink(&sentinel, release.join(RELEASE_SIGNATURE_FILE)).unwrap();

        ReleaseDirectory::open(&release)
            .unwrap()
            .install_signature(b"new signature")
            .unwrap();

        assert_eq!(std::fs::read(&sentinel).unwrap(), b"do not change");
        assert_eq!(
            std::fs::read(release.join(RELEASE_SIGNATURE_FILE)).unwrap(),
            b"new signature"
        );
        assert!(
            std::fs::symlink_metadata(release.join(RELEASE_SIGNATURE_FILE))
                .unwrap()
                .file_type()
                .is_file()
        );
        assert_no_signature_temporaries(&release);
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn release_signature_replaces_hard_link_without_touching_external_file() {
        let root = tempfile::tempdir().unwrap();
        let release = root.path().join("release");
        std::fs::create_dir(&release).unwrap();
        let sentinel = root.path().join("sentinel");
        std::fs::write(&sentinel, b"do not change").unwrap();
        std::fs::hard_link(&sentinel, release.join(RELEASE_SIGNATURE_FILE)).unwrap();

        ReleaseDirectory::open(&release)
            .unwrap()
            .install_signature(b"new signature")
            .unwrap();

        assert_eq!(std::fs::read(&sentinel).unwrap(), b"do not change");
        assert_eq!(
            std::fs::read(release.join(RELEASE_SIGNATURE_FILE)).unwrap(),
            b"new signature"
        );
        assert_no_signature_temporaries(&release);
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn release_signature_atomically_replaces_regular_file_with_restrictive_mode() {
        use std::os::unix::fs::MetadataExt as _;

        let release = tempfile::tempdir().unwrap();
        let signature = release.path().join(RELEASE_SIGNATURE_FILE);
        std::fs::write(&signature, b"old signature").unwrap();

        ReleaseDirectory::open(release.path())
            .unwrap()
            .install_signature(b"new signature")
            .unwrap();

        assert_eq!(std::fs::read(&signature).unwrap(), b"new signature");
        assert_eq!(
            std::fs::metadata(&signature).unwrap().mode() & 0o7777,
            0o600
        );
        assert_no_signature_temporaries(release.path());
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn release_signature_refuses_directory_output_and_cleans_temporary() {
        let release = tempfile::tempdir().unwrap();
        let signature = release.path().join(RELEASE_SIGNATURE_FILE);
        std::fs::create_dir(&signature).unwrap();
        let sentinel = signature.join("sentinel");
        std::fs::write(&sentinel, b"do not change").unwrap();

        let error = ReleaseDirectory::open(release.path())
            .unwrap()
            .install_signature(b"new signature")
            .unwrap_err();

        assert!(
            error
                .to_string()
                .contains("neither a regular file nor a symlink"),
            "{error:#}"
        );
        assert_eq!(std::fs::read(&sentinel).unwrap(), b"do not change");
        assert_no_signature_temporaries(release.path());
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn release_signature_rejects_replaced_directory_path() {
        let root = tempfile::tempdir().unwrap();
        let release = root.path().join("release");
        let moved = root.path().join("release-moved");
        std::fs::create_dir(&release).unwrap();
        let directory = ReleaseDirectory::open(&release).unwrap();

        let error = directory
            .install_signature_with(b"new signature", || {
                std::fs::rename(&release, &moved)?;
                std::fs::create_dir(&release)?;
                Ok(())
            })
            .unwrap_err();

        assert!(error.to_string().contains("was replaced"), "{error:#}");
        assert!(!release.join(RELEASE_SIGNATURE_FILE).exists());
        assert!(!moved.join(RELEASE_SIGNATURE_FILE).exists());
        assert_no_signature_temporaries(&release);
        assert_no_signature_temporaries(&moved);
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn release_signature_cleans_temporary_after_injected_failure() {
        let release = tempfile::tempdir().unwrap();
        let signature = release.path().join(RELEASE_SIGNATURE_FILE);
        std::fs::write(&signature, b"old signature").unwrap();

        let error = ReleaseDirectory::open(release.path())
            .unwrap()
            .install_signature_with(b"new signature", || bail!("injected failure"))
            .unwrap_err();

        assert!(error.to_string().contains("injected failure"), "{error:#}");
        assert_eq!(std::fs::read(&signature).unwrap(), b"old signature");
        assert_no_signature_temporaries(release.path());
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn release_signer_refuses_operator_signed_arbitrary_bytes() {
        let release = tempfile::tempdir().unwrap();
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        write_test_release(release.path(), b"uki");

        let error = sign_release(
            &SecretKey::generate(),
            release.path(),
            &root.join("nix/dev/secureboot/public/db.crt"),
            &root.join("nix/dev/secureboot/public/tpm2-pcr-public-key.pem"),
        )
        .unwrap_err();
        assert!(error.to_string().contains("PE/COFF"), "{error:#}");
        assert!(!release.path().join("SHA256SUMS.sig").exists());
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn release_signer_requires_a_generation() {
        use sha2::{Digest as _, Sha256};

        let release = tempfile::tempdir().unwrap();
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        write_test_release(
            release.path(),
            include_bytes!("../../config/tests/signed-uki-x86_64.efi"),
        );
        let security_path = release.path().join(RELEASE_SECURITY_FILE);
        let security = std::fs::read_to_string(&security_path)
            .unwrap()
            .replace("\"generation\":1,", "");
        std::fs::write(&security_path, &security).unwrap();
        let mut sums = std::fs::read_to_string(release.path().join("SHA256SUMS")).unwrap();
        let line = sums
            .lines()
            .find(|line| line.ends_with(RELEASE_SECURITY_FILE))
            .unwrap()
            .to_owned();
        let replacement = format!(
            "{}  {RELEASE_SECURITY_FILE}",
            data_encoding::HEXLOWER.encode(&Sha256::digest(security.as_bytes()))
        );
        sums = sums.replace(&line, &replacement);
        std::fs::write(release.path().join("SHA256SUMS"), sums).unwrap();

        let error = sign_release(
            &SecretKey::generate(),
            release.path(),
            &root.join("nix/dev/secureboot/public/db.crt"),
            &root.join("nix/dev/secureboot/public/tpm2-pcr-public-key.pem"),
        )
        .unwrap_err();
        assert!(error.to_string().contains("generation"), "{error:#}");
        assert!(!release.path().join("SHA256SUMS.sig").exists());
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn release_signer_rejects_signed_uki_relabelled_as_a_higher_generation() {
        use sha2::{Digest as _, Sha256};

        let release = tempfile::tempdir().unwrap();
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        write_test_release(
            release.path(),
            include_bytes!("../../config/tests/signed-uki-x86_64.efi"),
        );

        let security_path = release.path().join(RELEASE_SECURITY_FILE);
        let relabelled = std::fs::read_to_string(&security_path)
            .unwrap()
            .replace("\"generation\":1", "\"generation\":2");
        std::fs::write(&security_path, relabelled).unwrap();
        let names = [
            "anastro_1.efi",
            "anastro_1_00000000-0000-0000-0000-000000000001.store.raw",
            "anastro_1_00000000-0000-0000-0000-000000000001.verity.raw",
            RELEASE_SECURITY_FILE,
        ];
        let sums = names
            .into_iter()
            .map(|name| {
                let bytes = std::fs::read(release.path().join(name)).unwrap();
                format!(
                    "{}  {name}\n",
                    data_encoding::HEXLOWER.encode(&Sha256::digest(bytes))
                )
            })
            .collect::<String>();
        std::fs::write(release.path().join("SHA256SUMS"), sums).unwrap();

        let error = sign_release(
            &SecretKey::generate(),
            release.path(),
            &root.join("nix/dev/secureboot/public/db.crt"),
            &root.join("nix/dev/secureboot/public/tpm2-pcr-public-key.pem"),
        )
        .unwrap_err();
        assert!(
            error.to_string().contains(".osrel identity does not match"),
            "{error:#}"
        );
        assert!(!release.path().join("SHA256SUMS.sig").exists());
    }

    #[test]
    fn published_private_operator_key_is_refused() {
        let path = std::fs::canonicalize(std::env::temp_dir())
            .unwrap()
            .join(format!(
                "anastro-published-operator-{}",
                uuid::Uuid::now_v7()
            ));
        std::fs::write(&path, [0; 32]).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        }
        let err = operator_key(&path).unwrap_err();
        assert!(err.to_string().contains("publicly known test operator key"));
        std::fs::remove_file(path).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn operator_signing_entrypoint_rejects_unsafe_key_storage() {
        use std::os::unix::fs::PermissionsExt as _;

        let directory = tempfile::tempdir().unwrap();
        let directory = directory.path().canonicalize().unwrap();
        let path = directory.join("operator.key");
        std::fs::write(&path, SecretKey::generate().to_bytes()).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        let error = operator_key(&path).unwrap_err().to_string();
        assert!(error.contains("permissions must be no broader"), "{error}");

        std::fs::remove_file(&path).unwrap();
        let error = operator_key(&path).unwrap_err().to_string();
        assert!(error.contains("private key"), "{error}");
        assert!(error.contains("is missing"), "{error}");
        assert!(
            !path.exists(),
            "loading an operator key must not create one"
        );
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn release_signing_missing_operator_key_does_not_create_parent_directories() {
        let root = tempfile::tempdir().unwrap();
        let root_path = root.path().canonicalize().unwrap();
        let release = root_path.join("release");
        std::fs::create_dir(&release).unwrap();
        let operator_key = root_path.join("keys/nested/operator.key");

        let error = sign_release_from_operator_key(
            &operator_key,
            &release,
            Path::new("unused-certificate"),
            Path::new("unused-pcr-key"),
        )
        .unwrap_err()
        .to_string();

        assert!(error.contains("private key"), "{error}");
        assert!(error.contains("is missing"), "{error}");
        assert!(!root_path.join("keys").exists());
        assert!(std::fs::read_dir(&release).unwrap().next().is_none());
    }

    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    #[test]
    fn release_signing_fails_closed_before_filesystem_access() {
        let root = tempfile::tempdir().unwrap();
        let error = sign_release_from_operator_key(
            &root.path().join("missing/operator.key"),
            &root.path().join("missing/release"),
            &root.path().join("missing/db.crt"),
            &root.path().join("missing/pcr.pem"),
        )
        .unwrap_err();

        assert_eq!(error.to_string(), RELEASE_SIGNING_UNSUPPORTED);
        assert!(std::fs::read_dir(root.path()).unwrap().next().is_none());
    }

    /// A worker's config is pinned to it and names the control plane; a
    /// control-plane node's names the workers too (§2.3).
    #[test]
    fn signed_endpoints() {
        let key = SecretKey::generate();
        let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/prod");
        let root = std::env::temp_dir().join(format!("anastro-example-{}", uuid::Uuid::now_v7()));
        std::fs::create_dir_all(root.join("nodes")).unwrap();
        let replace = |path: &Path| {
            std::fs::read_to_string(path).unwrap().replace(
                anastro_config::OPERATOR_KEY_SENTINEL,
                &key.public().to_string(),
            )
        };
        std::fs::write(
            root.join("anastro.toml"),
            replace(&source.join("anastro.toml")),
        )
        .unwrap();
        for entry in std::fs::read_dir(source.join("nodes")).unwrap() {
            let path = entry.unwrap().path();
            if path.extension().is_some_and(|ext| ext == "toml") {
                std::fs::write(
                    root.join("nodes").join(path.file_name().unwrap()),
                    replace(&path),
                )
                .unwrap();
            }
        }
        let repo = Repo::load(&root).unwrap();
        let endpoints: BTreeMap<String, String> = ["cp1", "cp2", "cp3", "w1", "w2"]
            .iter()
            .map(|n| (n.to_string(), format!("id-{n}")))
            .collect();
        let names = |node: &str| -> Vec<String> {
            sign_node(&repo, &key, node, 0, &endpoints)
                .unwrap()
                .endpoints
                .into_keys()
                .collect()
        };
        assert_eq!(names("w1"), ["cp1", "cp2", "cp3", "w1"]);
        assert_eq!(names("cp2"), ["cp1", "cp2", "cp3", "w1", "w2"]);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn release_tags_name_their_version() {
        assert_eq!(release_tag_version("v0.2.0").unwrap(), "0.2.0");
        for bad in ["0.2.0", "v0.2", "v0.2.0-rc1", "v0.2.0/../x"] {
            assert!(release_tag_version(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn published_releases_are_per_architecture() {
        assert_eq!(
            published_release_url(RELEASES_URL, "v0.2.0", "x86_64"),
            "https://releases.anastro.dev/v0.2.0/x86_64/"
        );
        assert_eq!(
            published_release_url("http://mirror.test/anastro/", "v0.2.0", "aarch64"),
            "http://mirror.test/anastro/v0.2.0/aarch64/"
        );
    }

    const DEV_RELEASE_CERTIFICATE: &[u8] =
        include_bytes!("../../../nix/dev/secureboot/public/db.crt");
    /// Signed with the dev db key, as CI signs with the project's:
    /// `openssl dgst -sha256 -sign db.key` over `anastro-release-manifest/1\n`
    /// and the manifest, in base64.
    const MANIFEST: &[u8] = include_bytes!("../tests/release-manifest/manifest.json");
    const MANIFEST_SIGNATURE: &[u8] = include_bytes!("../tests/release-manifest/manifest.json.sig");

    #[test]
    fn the_project_release_certificate_is_built_in() {
        let project = ProjectKey::from_certificate(PROJECT_RELEASE_CERTIFICATE).unwrap();
        let error = project.verify(MANIFEST, MANIFEST_SIGNATURE).unwrap_err();
        assert!(error.contains("project's signature"), "{error}");
        ProjectKey::from_certificate(DEV_RELEASE_CERTIFICATE)
            .unwrap()
            .verify(MANIFEST, MANIFEST_SIGNATURE)
            .unwrap();
    }

    async fn releases_server(
        files: BTreeMap<String, Vec<u8>>,
    ) -> (String, tokio::task::JoinHandle<()>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let files = std::sync::Arc::new(files);
        let app = axum::Router::new().fallback(move |uri: axum::http::Uri| {
            let files = std::sync::Arc::clone(&files);
            async move {
                match files.get(uri.path()) {
                    Some(bytes) => (axum::http::StatusCode::OK, bytes.clone()),
                    None => (axum::http::StatusCode::NOT_FOUND, Vec::new()),
                }
            }
        });
        let task = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        (format!("http://{address}/"), task)
    }

    /// v0.0.1's `x86_64-ANASTRO-SECURITY.json`, and its manifest's listing.
    const V0_0_1_SECURITY: &str = r#"{"format":3,"version":"0.0.1","secure_boot":true,"pcrs":[7,11],"epoch":1,"generation":1,"policy_refs":["anastro-epoch-1"],"uki":"anastro_0.0.1.efi","uki_sha256":"e63045343a3de422f06f21d9602d62701230ce3eb0807d5261aade383380fc43","architecture":"x86_64","secure_boot_certificate_sha256":"15c992ab24224b47009cade4cb08341febb664aa19e9f95937238ed97d647fee","pcr_public_key_sha256":"2ce55c5460d02e2d6ca085eaaf31cd8e9ce727dca7d7618044e425c8fc88b360"}"#;

    fn v0_0_1_release() -> PublishedRelease {
        let file = |name: &str, sha256: &str| {
            format!(
                r#"{{"name": "{name}", "url": "https://github.com/leftshiftlabs/anastro/releases/download/v0.0.1/x86_64-{name}", "sha256": "{sha256}", "size": 443}}"#
            )
        };
        let manifest = format!(
            r#"{{"format": 1, "tag": "v0.0.1", "version": "0.0.1", "arch": "x86_64", "files": [{}, {}]}}"#,
            file(
                "ANASTRO-SECURITY.json",
                "e64943d2722d678bd11b75e71be1412b19a97841bc5c0bf4dc3dcad613eb5822"
            ),
            file("SHA256SUMS", &"1".repeat(64)),
        );
        parse_published_release(manifest.as_bytes()).unwrap()
    }

    #[test]
    fn a_release_s_keys_come_from_the_security_file_its_manifest_lists() {
        let release = v0_0_1_release();
        let security = listed_security(&release, V0_0_1_SECURITY.as_bytes()).unwrap();
        assert_eq!(
            security.secure_boot_certificate_sha256,
            "15c992ab24224b47009cade4cb08341febb664aa19e9f95937238ed97d647fee"
        );
        let tampered = V0_0_1_SECURITY.replace("15c992ab", "0d4612d4");
        let error = listed_security(&release, tampered.as_bytes()).unwrap_err();
        assert!(
            error.to_string().contains("doesn't match the manifest"),
            "{error}"
        );
    }

    #[test]
    fn a_release_no_newer_than_a_node_s_is_refused_by_name() {
        let release = |generation| {
            let mut security: ReleaseSecurity = serde_json::from_str(V0_0_1_SECURITY).unwrap();
            security.generation = generation;
            security
        };
        let node = |image: &str, floor: Option<(&str, u64)>| NodeVersion {
            node: "cp2".into(),
            version: "0.0.2".into(),
            git_sha: None,
            boot_id: None,
            image_version: Some(image.into()),
            boot_complete: true,
            boot_blessed: Some(true),
            arch: Some("x86_64".into()),
            secure_boot_certificate_sha256: None,
            pcr_public_key_sha256: None,
            release_floor: floor.map(|(version, generation)| anastro_api_types::ReleaseFloor {
                version: version.into(),
                epoch: 1,
                generation,
            }),
        };
        let error = |node: &NodeVersion, tag: &str, generation| {
            newer_than_floor("cp2", node, tag, &release(generation))
                .unwrap_err()
                .to_string()
        };
        let on_2 = node("0.0.2", Some(("0.0.2", 2)));
        assert_eq!(
            error(&on_2, "v0.0.1", 1),
            "cp2 runs v0.0.2, and v0.0.1 is older: nodes never go back to an earlier release"
        );
        assert!(error(&on_2, "v0.0.2", 2).contains("the same release as v0.0.2"));
        // Rolled back to 0.0.1 after blessing 0.0.2.
        let rolled_back = node("0.0.1", Some(("0.0.2", 2)));
        assert_eq!(
            error(&rolled_back, "v0.0.1", 1),
            "cp2 has already run v0.0.2, and v0.0.1 is older: nodes never go back to an earlier release"
        );
        newer_than_floor("cp2", &on_2, "v0.0.3", &release(3)).unwrap();
        // A node from before it reported its floor is left to refuse on its own.
        newer_than_floor("cp2", &node("0.0.2", None), "v0.0.1", &release(1)).unwrap();
    }

    #[test]
    fn a_node_with_its_own_keys_is_refused_a_published_release() {
        let security: ReleaseSecurity = serde_json::from_str(V0_0_1_SECURITY).unwrap();
        let node = |certificate: Option<&str>, pcr: Option<&str>| NodeVersion {
            node: "cp1".into(),
            version: "0.0.1".into(),
            git_sha: None,
            boot_id: None,
            image_version: Some("0.0.1".into()),
            boot_complete: true,
            boot_blessed: Some(true),
            arch: Some("x86_64".into()),
            secure_boot_certificate_sha256: certificate.map(Into::into),
            pcr_public_key_sha256: pcr.map(Into::into),
            release_floor: None,
        };
        let project_certificate =
            "15c992ab24224b47009cade4cb08341febb664aa19e9f95937238ed97d647fee";
        let project_pcr = "2ce55c5460d02e2d6ca085eaaf31cd8e9ce727dca7d7618044e425c8fc88b360";
        let own = "0d4612d47a3dbda480ae2e15574c948002ea99f87e52ed4527b192cd54a8953e";
        takes_release(
            "cp1",
            &node(Some(project_certificate), Some(project_pcr)),
            "v0.0.2",
            &security,
        )
        .unwrap();
        // A node from before it reported its keys is left to refuse on its own.
        takes_release("cp1", &node(None, None), "v0.0.2", &security).unwrap();
        for (certificate, pcr, what) in [
            (own, project_pcr, "Secure Boot certificate"),
            (project_certificate, own, "PCR public key"),
        ] {
            let error = takes_release(
                "cp1",
                &node(Some(certificate), Some(pcr)),
                "v0.0.2",
                &security,
            )
            .unwrap_err()
            .to_string();
            assert!(
                error.contains(&format!("cp1 trusts a different {what} than v0.0.2")),
                "{error}"
            );
            assert!(error.contains("project's ISO"), "{error}");
        }
    }

    #[tokio::test]
    async fn a_published_manifest_is_checked_then_signed_for_the_cluster() {
        let mut tampered = MANIFEST.to_vec();
        tampered.extend_from_slice(b" ");
        let mut files = BTreeMap::new();
        for (dir, manifest, signature) in [
            ("v0.2.0/x86_64", MANIFEST.to_vec(), Some(MANIFEST_SIGNATURE)),
            (
                "v0.2.0/aarch64",
                MANIFEST.to_vec(),
                Some(MANIFEST_SIGNATURE),
            ),
            ("v0.3.0/x86_64", MANIFEST.to_vec(), Some(MANIFEST_SIGNATURE)),
            ("v0.4.0/x86_64", tampered, Some(MANIFEST_SIGNATURE)),
            ("v0.5.0/x86_64", MANIFEST.to_vec(), None),
            (
                "v0.6.0/x86_64",
                vec![b' '; MAX_MANIFEST_BYTES + 1],
                Some(MANIFEST_SIGNATURE),
            ),
        ] {
            files.insert(format!("/{dir}/manifest.json"), manifest);
            if let Some(signature) = signature {
                files.insert(format!("/{dir}/manifest.json.sig"), signature.to_vec());
            }
        }
        let (base, server) = releases_server(files).await;
        let http = release_http().unwrap();
        let dev = ProjectKey::from_certificate(DEV_RELEASE_CERTIFICATE).unwrap();
        let key = SecretKey::generate();

        let request = published_release_request(&http, &dev, &base, "v0.2.0", "x86_64", &key)
            .await
            .unwrap();
        assert_eq!(request.url, format!("{base}v0.2.0/x86_64/manifest.json"));
        assert_eq!(request.version, "0.2.0");
        assert_eq!(
            request.manifest.as_deref().map(str::as_bytes),
            Some(MANIFEST)
        );
        let signature = request.signature.unwrap();
        assert_eq!(signature.signer, key.public().to_string());
        let bytes: [u8; 64] = data_encoding::HEXLOWER
            .decode(signature.signature.as_bytes())
            .unwrap()
            .try_into()
            .unwrap();
        let signature = anastro_iroh_transport::Signature::from_bytes(&bytes);
        key.public()
            .verify(&manifest_message(MANIFEST), &signature)
            .unwrap();
        assert!(
            key.public()
                .verify(&release_message(MANIFEST), &signature)
                .is_err()
        );

        let project = ProjectKey::from_certificate(PROJECT_RELEASE_CERTIFICATE).unwrap();
        for (project, tag, arch, expected) in [
            (&project, "v0.2.0", "x86_64", "project's signature"),
            (
                &dev,
                "v0.2.0",
                "aarch64",
                "on x86_64, not v0.2.0 (0.2.0) on aarch64",
            ),
            (&dev, "v0.3.0", "x86_64", "is for v0.2.0 (0.2.0)"),
            (&dev, "v0.4.0", "x86_64", "project's signature"),
            (&dev, "v0.5.0", "x86_64", "404"),
            (&dev, "v0.6.0", "x86_64", "bytes"),
            (&dev, "v0.7", "x86_64", "isn't a release tag"),
        ] {
            let error = published_release_request(&http, project, &base, tag, arch, &key)
                .await
                .unwrap_err();
            assert!(format!("{error:#}").contains(expected), "{tag}: {error:#}");
        }
        server.abort();
    }
}
