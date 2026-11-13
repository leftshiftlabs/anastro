//! Nix environments (`Environment::Nix`, §14.2): a flake output that is a
//! guest image like the base one (`kernel`, `rootfs.img`, `cmdline`; the
//! flake's `lib.guestEnvironment` makes one). The node image has no Nix
//! daemon and builds nothing: the host agent runs `nix build` against a store
//! of its own on `vm_disk` (`<vm_dir>/nix`, a chroot store) with local builds
//! off, so the environment comes from the substituters `[machines.nix]`
//! names, already built by CI. Each flake reference keeps a GC root in
//! `<vm_dir>/envs`; one resolved within the last hour is booted as it is, an
//! older one is resolved again (a branch moves), and the cached one is used if
//! that fails.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::{ExitStatus, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use anyhow::{Context, bail};
use sha2::{Digest, Sha256};
use tokio::io::AsyncReadExt;
#[cfg(all(not(test), target_os = "linux"))]
use tokio::io::AsyncWriteExt;
use tokio::process::Command;
use url::{Host, Url};

use crate::vm::GuestImage;

/// How long a resolved flake reference is booted without asking again.
const FRESH: Duration = Duration::from_secs(3600);
/// How long evaluating and fetching an environment may take.
const FETCH: Duration = Duration::from_secs(30 * 60);
/// The evaluator's transient unit gets a little longer than Nix. Normally
/// the host-agent timeout is the one that reports the failure.
const UNIT_RUNTIME: Duration = Duration::from_secs(FETCH.as_secs() + 15);
#[cfg(any(target_os = "linux", test))]
const EVALUATOR_USER: &str = "anastro-nix-eval";
const MAX_ERROR_OUTPUT: usize = 64 * 1024;

/// Destinations that a flake evaluator must never reach. systemd implements
/// these as cgroup socket filters, so they also cover redirects, answers that
/// change between DNS lookups, and fetchers spawned by Nix.
#[cfg(any(target_os = "linux", test))]
const DENIED_NETWORKS: &[&str] = &[
    "0.0.0.0/8",
    "10.0.0.0/8",
    "100.64.0.0/10",
    "127.0.0.0/8",
    "169.254.0.0/16",
    "172.16.0.0/12",
    "192.0.0.0/24",
    "192.0.2.0/24",
    "192.168.0.0/16",
    "198.18.0.0/15",
    "198.51.100.0/24",
    "203.0.113.0/24",
    "224.0.0.0/4",
    "240.0.0.0/4",
    "::/128",
    "::1/128",
    "::ffff:0:0/96",
    "64:ff9b::/96",
    "64:ff9b:1::/48",
    "100::/64",
    "2001:db8::/32",
    "fc00::/7",
    "fe80::/10",
    "ff00::/8",
];

#[derive(Debug)]
struct Output {
    status: ExitStatus,
    stderr: Vec<u8>,
}

#[derive(Debug)]
pub struct NixEnvs {
    /// The `nix` binary.
    pub nix: PathBuf,
    /// `<vm_dir>`: the store is `nix/` in it, the GC roots `envs/`.
    pub dir: PathBuf,
    pub substituters: Vec<String>,
    pub trusted_public_keys: Vec<String>,
    /// One fetch per flake reference at a time.
    locks: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
}

impl NixEnvs {
    pub fn new(
        nix: PathBuf,
        dir: PathBuf,
        substituters: Vec<String>,
        trusted_public_keys: Vec<String>,
    ) -> Self {
        Self {
            nix,
            dir,
            substituters,
            trusted_public_keys,
            locks: Mutex::default(),
        }
    }

    fn root(&self) -> PathBuf {
        self.dir.join("nix")
    }

    fn link(&self, flake: &str) -> PathBuf {
        let digest = Sha256::digest(flake.as_bytes());
        self.dir
            .join("envs")
            .join(data_encoding::HEXLOWER.encode(&digest[..12]))
    }

    /// The flake references this host has fetched: it boots them without
    /// fetching (`Inventory.environments`).
    pub fn cached(&self) -> Vec<String> {
        let Ok(entries) = std::fs::read_dir(self.dir.join("envs")) else {
            return Vec::new();
        };
        entries
            .flatten()
            .filter(|e| e.path().extension().is_some_and(|x| x == "ref"))
            .filter_map(|e| std::fs::read_to_string(e.path()).ok())
            .map(|s| s.trim().to_owned())
            .filter(|flake| validate_flake(flake).is_ok())
            .collect()
    }

    /// The guest image `flake` names, fetched if this host hasn't lately.
    pub async fn image(&self, flake: &str) -> anyhow::Result<GuestImage> {
        validate_flake(flake)?;
        let lock = self
            .locks
            .lock()
            .expect("locks")
            .entry(flake.to_owned())
            .or_default()
            .clone();
        let _one = lock.lock().await;
        let link = self.link(flake);
        let age = std::fs::metadata(link.with_extension("ref"))
            .and_then(|m| m.modified())
            .ok()
            .filter(|_| std::fs::symlink_metadata(&link).is_ok())
            .and_then(|t| SystemTime::now().duration_since(t).ok());
        if age.is_none_or(|a| a > FRESH) {
            match self.fetch(flake, &link).await {
                Ok(()) => {}
                Err(e) if age.is_some() => tracing::warn!(
                    flake,
                    error = format!("{e:#}"),
                    "fetching the environment again; booting the one fetched before"
                ),
                Err(e) => return Err(e),
            }
        }
        let dir = rooted(&self.root(), link)?;
        if !dir.join("kernel").exists() && std::fs::symlink_metadata(dir.join("kernel")).is_err() {
            bail!(
                "environment {flake} isn't a guest image (it has no kernel): it's an ordinary package. \
                 Leave the environment unset (every machine has Nix) and install it inside with \
                 `nix profile install {flake}`, or build a guest image with anastro.lib.guestEnvironment"
            );
        }
        GuestImage::load_rooted(&dir, Some(&self.root()))
            .with_context(|| format!("environment {flake}"))
    }

    async fn fetch(&self, flake: &str, link: &Path) -> anyhow::Result<()> {
        if self.substituters.is_empty() {
            bail!("no substituters to fetch it from ([machines.nix] substituters)");
        }
        for substituter in &self.substituters {
            validate_public_url(substituter, "Nix substituter")?;
        }
        let envs = self.dir.join("envs");
        std::fs::create_dir_all(&envs)?;
        std::fs::create_dir_all(self.root())?;
        let home = envs.join("home");
        std::fs::create_dir_all(&home)?;
        tracing::info!(flake, "fetching a Nix environment");

        #[cfg(all(not(test), target_os = "linux"))]
        self.verify_network_filter(&envs, &home).await?;

        #[cfg(test)]
        let mut cmd = Command::new(&self.nix);
        #[cfg(not(test))]
        let cmd = self.sandboxed_command(self.nix_args(flake, link), &envs, &home, UNIT_RUNTIME)?;
        #[cfg(test)]
        {
            cmd.args(self.nix_args(flake, link));
            clean_environment(&mut cmd, &home, &envs);
        }
        let out = run_bounded(cmd, FETCH)
            .await
            .with_context(|| format!("nix build {flake}"))?;
        if !out.status.success() {
            let stderr = String::from_utf8_lossy(&out.stderr);
            let tail: Vec<&str> = stderr.lines().rev().take(8).collect();
            let tail: Vec<&str> = tail.into_iter().rev().collect();
            bail!("nix build {flake}: {}", tail.join("\n").trim());
        }
        std::fs::write(link.with_extension("ref"), flake)?;
        tracing::info!(flake, "fetched a Nix environment");
        Ok(())
    }

    fn nix_args(&self, flake: &str, link: &Path) -> Vec<String> {
        vec![
            "build".into(),
            "--store".into(),
            self.root().to_string_lossy().into_owned(),
            // Its GC root; replaced only once the new one is there.
            "--out-link".into(),
            link.to_string_lossy().into_owned(),
            "--extra-experimental-features".into(),
            "nix-command flakes".into(),
            // Nothing is built here: environments come built (§14.2).
            "--option".into(),
            "max-jobs".into(),
            "0".into(),
            "--option".into(),
            "substituters".into(),
            self.substituters.join(" "),
            "--option".into(),
            "trusted-public-keys".into(),
            self.trusted_public_keys.join(" "),
            "--option".into(),
            "build-users-group".into(),
            String::new(),
            "--option".into(),
            "accept-flake-config".into(),
            "false".into(),
            "--option".into(),
            "restrict-eval".into(),
            "true".into(),
            "--option".into(),
            "allow-import-from-derivation".into(),
            "false".into(),
            "--option".into(),
            "allowed-uris".into(),
            "https:// git+https: github: gitlab: sourcehut:".into(),
            "--option".into(),
            "builders".into(),
            String::new(),
            "--option".into(),
            "flake-registry".into(),
            String::new(),
            "--option".into(),
            "netrc-file".into(),
            "/dev/null".into(),
            "--option".into(),
            "connect-timeout".into(),
            "15".into(),
            "--option".into(),
            "stalled-download-timeout".into(),
            "30".into(),
            "--option".into(),
            "download-attempts".into(),
            "2".into(),
            "--no-write-lock-file".into(),
            "--no-update-lock-file".into(),
            "--".into(),
            flake.into(),
        ]
    }

    #[cfg(not(test))]
    fn sandboxed_command(
        &self,
        args: Vec<String>,
        envs: &Path,
        home: &Path,
        runtime: Duration,
    ) -> anyhow::Result<Command> {
        #[cfg(not(target_os = "linux"))]
        {
            let _ = (args, envs, home, runtime);
            bail!("Nix flake evaluation requires Linux systemd isolation");
        }

        #[cfg(target_os = "linux")]
        {
            let nix = self
                .nix
                .canonicalize()
                .with_context(|| format!("resolving Nix executable {}", self.nix.display()))?;
            if !nix.starts_with("/nix/store/") {
                bail!(
                    "Nix executable {} is outside /nix/store; refusing unsandboxed evaluation",
                    nix.display()
                );
            }
            let root = self.dir.join("nix-eval-root");
            std::fs::create_dir_all(&root)
                .with_context(|| format!("creating evaluator root {}", root.display()))?;
            let resolver = self.dir.join("nix-eval-resolv.conf");
            std::fs::write(
                &resolver,
                "nameserver 1.1.1.1\nnameserver 8.8.8.8\noptions attempts:2 timeout:2\n",
            )?;
            let config = self.dir.join("nix-eval-config");
            std::fs::create_dir_all(&config)?;
            std::fs::write(config.join("nix.conf"), b"")?;

            let unit = format!("anastro-nix-eval-{}", uuid::Uuid::new_v4().simple());
            let mut cmd = Command::new(crate::executable("systemd-run")?);
            cmd.arg(format!("--unit={unit}")).args([
                "--wait",
                "--pipe",
                "--collect",
                "--quiet",
                "--service-type=exec",
            ]);
            for property in sandbox_properties(runtime) {
                cmd.arg(format!("--property={property}"));
            }
            cmd.arg(format!("--property=RootDirectory={}", root.display()))
                .arg("--property=BindReadOnlyPaths=/nix/store")
                // libc and Nix need to resolve the already-selected service
                // UID. These files contain account names, not credentials.
                .arg("--property=BindReadOnlyPaths=/etc/passwd")
                .arg("--property=BindReadOnlyPaths=/etc/group")
                .arg(format!(
                    "--property=BindReadOnlyPaths={}:/etc/resolv.conf",
                    resolver.display()
                ))
                .arg(format!(
                    "--property=BindReadOnlyPaths={0}:{0}",
                    config.display()
                ))
                .arg(format!(
                    "--property=BindPaths={0}:{0}:idmap",
                    self.root().display()
                ))
                .arg(format!(
                    "--property=BindPaths={0}:{0}:idmap",
                    envs.display()
                ));
            if let Some(certs) = std::env::var_os("NIX_SSL_CERT_FILE") {
                let certs = PathBuf::from(certs);
                if !certs.is_absolute() {
                    bail!("NIX_SSL_CERT_FILE must be an absolute path");
                }
                cmd.arg(format!(
                    "--property=BindReadOnlyPaths={0}:{0}",
                    certs.display()
                ));
            }
            cmd.arg("--").arg(&nix).args(args);
            clean_environment(&mut cmd, home, &config);
            Ok(cmd)
        }
    }

    /// systemd documents that cgroup IP filters become no-ops on kernels or
    /// container managers without cgroup-BPF. Prove that this host enforces
    /// them before giving an untrusted evaluator public network access.
    #[cfg(all(not(test), target_os = "linux"))]
    async fn verify_network_filter(&self, envs: &Path, home: &Path) -> anyhow::Result<()> {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .context("binding Nix isolation probe")?;
        let address = listener.local_addr()?;
        let nonce = uuid::Uuid::new_v4();
        let url = format!("http://{address}/{nonce}");
        let args = vec![
            "store".into(),
            "prefetch-file".into(),
            "--store".into(),
            self.root().to_string_lossy().into_owned(),
            "--option".into(),
            "flake-registry".into(),
            String::new(),
            "--".into(),
            url,
        ];
        let command = self.sandboxed_command(args, envs, home, Duration::from_secs(5))?;
        let (reached, mut reached_rx) = tokio::sync::oneshot::channel();
        let server = tokio::spawn(async move {
            let Ok(Ok((mut stream, _))) =
                tokio::time::timeout(Duration::from_secs(5), listener.accept()).await
            else {
                return;
            };
            let _ = reached.send(());
            let _ = stream
                .write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\nConnection: close\r\n\r\nprobe",
                )
                .await;
        });
        let output = run_bounded(command, Duration::from_secs(5)).await;
        let reached_loopback = reached_rx.try_recv().is_ok();
        server.abort();
        if reached_loopback {
            bail!("Nix evaluator network isolation is unavailable: loopback request escaped");
        }
        let output = output.context("running Nix isolation probe")?;
        if output.status.success() {
            bail!("Nix evaluator network isolation probe unexpectedly succeeded");
        }
        Ok(())
    }
}

#[cfg(any(target_os = "linux", test))]
fn clean_environment(cmd: &mut Command, home: &Path, config: &Path) {
    cmd.env_clear()
        .env("HOME", home)
        .env("XDG_CACHE_HOME", home.join("cache"))
        .env("XDG_CONFIG_HOME", home.join("config"))
        .env("NIX_CONF_DIR", config)
        .env("USER", EVALUATOR_USER)
        .env("LOGNAME", EVALUATOR_USER)
        .kill_on_drop(true);
    #[cfg(test)]
    cmd.env("PATH", std::env::var_os("PATH").unwrap_or_default());
    #[cfg(not(test))]
    cmd.env("PATH", "/nix/store/empty");
    if let Some(certs) = std::env::var_os("NIX_SSL_CERT_FILE") {
        cmd.env("NIX_SSL_CERT_FILE", certs);
    }
}

#[cfg(any(target_os = "linux", test))]
fn sandbox_properties(runtime: Duration) -> Vec<String> {
    let mut properties = vec![
        format!("User={EVALUATOR_USER}"),
        format!("Group={EVALUATOR_USER}"),
        "NoNewPrivileges=yes".into(),
        "CapabilityBoundingSet=".into(),
        "AmbientCapabilities=".into(),
        "PrivateDevices=yes".into(),
        "PrivateIPC=yes".into(),
        "PrivateTmp=yes".into(),
        "ProtectClock=yes".into(),
        "ProtectControlGroups=yes".into(),
        "ProtectHome=yes".into(),
        "ProtectHostname=yes".into(),
        "ProtectKernelLogs=yes".into(),
        "ProtectKernelModules=yes".into(),
        "ProtectKernelTunables=yes".into(),
        "ProtectProc=invisible".into(),
        "ProtectSystem=strict".into(),
        "RestrictAddressFamilies=AF_INET AF_INET6".into(),
        "RestrictNamespaces=yes".into(),
        "RestrictRealtime=yes".into(),
        "RestrictSUIDSGID=yes".into(),
        "LockPersonality=yes".into(),
        "MemoryDenyWriteExecute=yes".into(),
        "RemoveIPC=yes".into(),
        "MountAPIVFS=yes".into(),
        "UMask=0077".into(),
        "KillMode=mixed".into(),
        "OOMPolicy=kill".into(),
        "MemoryMax=1G".into(),
        "MemorySwapMax=0".into(),
        "CPUQuota=100%".into(),
        "TasksMax=128".into(),
        "LimitNPROC=128".into(),
        "LimitNOFILE=256".into(),
        "LimitFSIZE=8G".into(),
        format!("RuntimeMaxSec={}", runtime.as_secs()),
        "TimeoutStopSec=10".into(),
        "TemporaryFileSystem=/tmp:rw,nosuid,nodev,noexec,size=64M".into(),
    ];
    properties.extend(
        DENIED_NETWORKS
            .iter()
            .map(|network| format!("IPAddressDeny={network}")),
    );
    properties
}

fn validate_flake(flake: &str) -> anyhow::Result<()> {
    if flake.is_empty() || flake.trim() != flake {
        bail!("Nix flake reference must be non-empty and have no surrounding whitespace");
    }
    if flake.starts_with('-') || flake.bytes().any(|b| b.is_ascii_control() || b == b' ') {
        bail!("unsupported Nix flake reference {flake:?}");
    }
    let (source, attribute) = flake.split_once('#').unwrap_or((flake, ""));
    if flake.matches('#').count() > 1 {
        bail!("Nix flake reference has more than one fragment");
    }
    if !attribute.is_empty()
        && !attribute
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b'+'))
    {
        bail!("Nix flake output attribute contains unsupported characters");
    }
    let base = source.split('?').next().unwrap_or_default();
    for scheme in ["github:", "gitlab:", "sourcehut:"] {
        if let Some(path) = base.strip_prefix(scheme) {
            let parts: Vec<&str> = path.split('/').collect();
            if !(2..=3).contains(&parts.len()) || parts.iter().any(|part| !safe_ref_part(part)) {
                bail!("invalid {scheme} Nix flake reference");
            }
            return Ok(());
        }
    }
    validate_public_url(source, "Nix flake reference")
}

fn safe_ref_part(part: &str) -> bool {
    !part.is_empty()
        && part != "."
        && part != ".."
        && part
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
}

fn validate_public_url(value: &str, what: &str) -> anyhow::Result<()> {
    let url = Url::parse(value).with_context(|| format!("{what} is not a valid URL"))?;
    if !matches!(url.scheme(), "https" | "git+https") {
        bail!("{what} must use HTTPS");
    }
    if !url.username().is_empty() || url.password().is_some() {
        bail!("{what} must not contain credentials");
    }
    if url.port().is_some_and(|port| port != 443) {
        bail!("{what} must use the default HTTPS port");
    }
    let Host::Domain(host) = url.host().context("URL has no host")? else {
        bail!("{what} must use a DNS hostname, not an IP address");
    };
    let host = host.to_ascii_lowercase();
    if !host.contains('.')
        || [
            "localhost",
            "local",
            "internal",
            "home",
            "lan",
            "onion",
            "invalid",
        ]
        .iter()
        .any(|suffix| host == *suffix || host.ends_with(&format!(".{suffix}")))
    {
        bail!("{what} host {host:?} is not a public DNS name");
    }
    Ok(())
}

async fn run_bounded(mut cmd: Command, timeout: Duration) -> anyhow::Result<Output> {
    cmd.stdout(Stdio::null()).stderr(Stdio::piped());
    let mut child = cmd.spawn().context("starting isolated Nix evaluator")?;
    let mut stderr = child.stderr.take().context("capturing evaluator errors")?;
    let errors = tokio::spawn(async move {
        let mut tail = Vec::new();
        let mut chunk = [0_u8; 8192];
        loop {
            let read = stderr.read(&mut chunk).await?;
            if read == 0 {
                break;
            }
            tail.extend_from_slice(&chunk[..read]);
            if tail.len() > MAX_ERROR_OUTPUT {
                tail.drain(..tail.len() - MAX_ERROR_OUTPUT);
            }
        }
        std::io::Result::Ok(tail)
    });
    let status = match tokio::time::timeout(timeout, child.wait()).await {
        Ok(status) => status?,
        Err(_) => {
            child
                .start_kill()
                .context("stopping timed-out Nix evaluator")?;
            let _ = child.wait().await;
            bail!("timed out after {timeout:?}");
        }
    };
    let stderr = errors.await.context("joining evaluator error reader")??;
    Ok(Output { status, stderr })
}

/// `path`, following symlinks to absolute paths under `root`: a chroot
/// store's paths are `/nix/store/...` as seen from inside it.
pub fn rooted(root: &Path, mut path: PathBuf) -> anyhow::Result<PathBuf> {
    for _ in 0..40 {
        match std::fs::read_link(&path) {
            Ok(target) => {
                path = match target.strip_prefix("/") {
                    Ok(rel) => root.join(rel),
                    Err(_) => path.parent().unwrap_or(Path::new("/")).join(target),
                }
            }
            // Not a symlink, or not there (which the caller sees).
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::InvalidInput | std::io::ErrorKind::NotFound
                ) =>
            {
                return Ok(path);
            }
            Err(e) => return Err(e).with_context(|| format!("{}", path.display())),
        }
    }
    bail!("{}: too many symlinks", path.display())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A stand-in `nix`: "builds" by linking `--out-link` to an image in its
    /// store, as `/nix/store/...` from inside, and counts its runs.
    pub(crate) fn fake_nix(dir: &Path, fail: bool) -> PathBuf {
        let script = dir.join("nix");
        let body = if fail {
            "echo 'error: cannot substitute: no cache has it' >&2; exit 1".to_owned()
        } else {
            r#"
store=""; link=""
while [ $# -gt 0 ]; do
  case "$1" in
    --store) store="$2"; shift ;;
    --out-link) link="$2"; shift ;;
  esac
  shift
done
img=$store/nix/store/abc-env
mkdir -p $store/nix/store/def-kernel $img
echo kernel > $store/nix/store/def-kernel/Image
echo rootfs > $store/nix/store/abc-rootfs.img
ln -sf /nix/store/def-kernel/Image $img/kernel
ln -sf /nix/store/abc-rootfs.img $img/rootfs.img
printf 'root=/dev/vda ro init=/usr/bin/anastro-guest' > $img/cmdline
ln -sfn /nix/store/abc-env "$link"
echo run >> "$(dirname "$0")/runs"
"#
            .to_owned()
        };
        std::fs::write(&script, format!("#!/bin/sh\n{body}\n")).unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        script
    }

    fn tempdir() -> PathBuf {
        let dir = std::env::temp_dir().join(format!("anastro-envs-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[tokio::test]
    async fn fetches_once_and_boots_from_its_store() {
        let dir = tempdir();
        let envs = NixEnvs::new(
            fake_nix(&dir, false),
            dir.join("vms"),
            vec!["https://cache.example.com".into()],
            vec!["cache.example.com-1:AAAA".into()],
        );
        let image = envs.image("github:you/envs#python").await.unwrap();
        let root = dir.join("vms/nix");
        assert_eq!(image.kernel, root.join("nix/store/def-kernel/Image"));
        assert_eq!(image.rootfs, root.join("nix/store/abc-rootfs.img"));
        assert_eq!(
            image.cmdline,
            "root=/dev/vda ro init=/usr/bin/anastro-guest"
        );
        envs.image("github:you/envs#python").await.unwrap();
        let runs = std::fs::read_to_string(dir.join("runs")).unwrap();
        assert_eq!(runs.lines().count(), 1, "fetched once while fresh");
        assert_eq!(envs.cached(), ["github:you/envs#python"]);
        std::fs::remove_dir_all(dir).ok();
    }

    #[tokio::test]
    async fn a_package_is_not_an_image() {
        let dir = tempdir();
        let script = dir.join("nix");
        std::fs::write(
            &script,
            r#"#!/bin/sh
store=""; link=""
while [ $# -gt 0 ]; do
  case "$1" in
    --store) store="$2"; shift ;;
    --out-link) link="$2"; shift ;;
  esac
  shift
done
mkdir -p $store/nix/store/xyz-bash/bin
ln -sfn /nix/store/xyz-bash "$link"
"#,
        )
        .unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        let envs = NixEnvs::new(
            script,
            dir.join("vms"),
            vec!["https://cache.example.com".into()],
            vec![],
        );
        let e = format!(
            "{:#}",
            envs.image("github:you/packages#bash").await.unwrap_err()
        );
        assert!(e.contains("isn't a guest image"), "{e}");
        assert!(
            e.contains("nix profile install github:you/packages#bash"),
            "{e}"
        );
        std::fs::remove_dir_all(dir).ok();
    }

    #[tokio::test]
    async fn failures_say_why() {
        let dir = tempdir();
        let envs = NixEnvs::new(
            fake_nix(&dir, true),
            dir.join("vms"),
            vec!["https://cache.example.com".into()],
            vec![],
        );
        let e = format!(
            "{:#}",
            envs.image("github:you/envs#gone").await.unwrap_err()
        );
        assert!(e.contains("cannot substitute"), "{e}");
        let none = NixEnvs::new(fake_nix(&dir, false), dir.join("vms"), vec![], vec![]);
        let e = format!("{:#}", none.image("github:you/envs#x").await.unwrap_err());
        assert!(e.contains("substituters"), "{e}");
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn accepts_documented_and_pinned_public_flakes() {
        for flake in [
            "github:you/envs#python",
            "github:you/envs/0123456789abcdef0123456789abcdef01234567#python",
            "gitlab:team/envs/v1.2.3#packages.x86_64-linux.python",
            "https://releases.example.com/envs.tar.gz?narHash=sha256-AAAA#python",
            "git+https://git.example.com/team/envs?rev=0123456789abcdef#python",
        ] {
            validate_flake(flake).unwrap_or_else(|e| panic!("{flake}: {e:#}"));
        }
    }

    #[test]
    fn rejects_unsafe_flake_reference_forms_and_hosts() {
        for flake in [
            "--option",
            " nixpkgs#hello",
            "path:/etc#secret",
            "file:///etc/passwd#x",
            "http://example.com/env.tar.gz#x",
            "https://127.0.0.1/env.tar.gz#x",
            "https://[::1]/env.tar.gz#x",
            "https://169.254.169.254/latest/meta-data#x",
            "https://metadata.internal/latest#x",
            "https://example.com:8443/env.tar.gz#x",
            "https://user:password@example.com/env.tar.gz#x",
            "github:owner#x",
            "github:../repo#x",
            "github:owner/repo#x/../../y",
        ] {
            assert!(validate_flake(flake).is_err(), "accepted {flake:?}");
        }
    }

    #[test]
    fn sandbox_filters_private_destinations_after_dns_and_redirects() {
        let properties = sandbox_properties(UNIT_RUNTIME);
        for network in [
            "127.0.0.0/8",
            "10.0.0.0/8",
            "169.254.0.0/16",
            "192.168.0.0/16",
            "::1/128",
            "fc00::/7",
            "fe80::/10",
        ] {
            assert!(
                properties.contains(&format!("IPAddressDeny={network}")),
                "missing {network}"
            );
        }
        assert!(properties.contains(&"RestrictAddressFamilies=AF_INET AF_INET6".into()));
    }

    #[test]
    fn sandbox_caps_memory_cpu_processes_files_and_elapsed_time() {
        let properties = sandbox_properties(UNIT_RUNTIME);
        for expected in [
            "MemoryMax=1G",
            "MemorySwapMax=0",
            "CPUQuota=100%",
            "TasksMax=128",
            "LimitNPROC=128",
            "LimitFSIZE=8G",
            "RestrictNamespaces=yes",
        ] {
            assert!(properties.contains(&expected.into()), "missing {expected}");
        }
        assert!(properties.iter().any(|p| p.starts_with("RuntimeMaxSec=")));
    }

    #[test]
    fn nix_uses_restricted_evaluation_and_no_builders() {
        let envs = NixEnvs::new(
            PathBuf::from("/nix/store/example/bin/nix"),
            PathBuf::from("/var/lib/anastro-vms"),
            vec!["https://cache.example.com".into()],
            vec!["cache.example.com-1:AAAA".into()],
        );
        let args = envs.nix_args(
            "github:you/envs#python",
            Path::new("/var/lib/anastro-vms/envs/python"),
        );
        let joined = args.join("\0");
        for setting in [
            "restrict-eval\0true",
            "allow-import-from-derivation\0false",
            "max-jobs\x000",
            "builders\0\0",
            "accept-flake-config\0false",
            "flake-registry\0\0",
            "netrc-file\0/dev/null",
        ] {
            assert!(joined.contains(setting), "missing {setting:?}");
        }
        assert!(joined.contains("allowed-uris\0https:// git+https: github: gitlab: sourcehut:"));
        assert_eq!(&args[args.len() - 2..], ["--", "github:you/envs#python"]);
    }

    #[test]
    fn evaluator_has_no_ambient_proxy_or_nix_configuration() {
        let mut command = Command::new("true");
        clean_environment(&mut command, Path::new("/home"), Path::new("/config"));
        let environment: HashMap<_, _> = command
            .as_std()
            .get_envs()
            .map(|(key, value)| (key.to_owned(), value.map(ToOwned::to_owned)))
            .collect();
        for proxy in [
            "http_proxy",
            "https_proxy",
            "HTTP_PROXY",
            "HTTPS_PROXY",
            "ALL_PROXY",
        ] {
            assert!(!environment.contains_key(std::ffi::OsStr::new(proxy)));
        }
        assert_eq!(
            environment.get(std::ffi::OsStr::new("NIX_CONF_DIR")),
            Some(&Some(std::ffi::OsString::from("/config")))
        );
    }

    #[tokio::test]
    async fn command_output_and_elapsed_time_are_bounded() {
        let mut noisy = Command::new("/bin/sh");
        noisy.args(["-c", "yes error | head -c 131072 >&2; exit 1"]);
        let output = run_bounded(noisy, Duration::from_secs(2)).await.unwrap();
        assert!(!output.status.success());
        assert_eq!(output.stderr.len(), MAX_ERROR_OUTPUT);

        let mut slow = Command::new("/bin/sh");
        slow.args(["-c", "exec sleep 2"]);
        let error = run_bounded(slow, Duration::from_millis(20))
            .await
            .unwrap_err();
        assert!(error.to_string().contains("timed out"), "{error:#}");
    }
}
