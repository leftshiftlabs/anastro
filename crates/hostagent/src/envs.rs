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
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use anyhow::{Context, bail};
use sha2::{Digest, Sha256};
use tokio::process::Command;

use crate::vm::GuestImage;

/// How long a resolved flake reference is booted without asking again.
const FRESH: Duration = Duration::from_secs(3600);
/// How long evaluating and fetching an environment may take.
const FETCH: Duration = Duration::from_secs(30 * 60);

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
            .collect()
    }

    /// The guest image `flake` names, fetched if this host hasn't lately.
    pub async fn image(&self, flake: &str) -> anyhow::Result<GuestImage> {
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
        let envs = self.dir.join("envs");
        std::fs::create_dir_all(&envs)?;
        let home = envs.join("home");
        std::fs::create_dir_all(&home)?;
        tracing::info!(flake, "fetching a Nix environment");
        let mut cmd = Command::new(&self.nix);
        cmd.arg("build")
            .arg(flake)
            .arg("--store")
            .arg(self.root())
            // Its GC root; replaced only once the new one is there.
            .arg("--out-link")
            .arg(link)
            .args(["--extra-experimental-features", "nix-command flakes"])
            // Nothing is built here: environments come built (§14.2).
            .args(["--option", "max-jobs", "0"])
            .args(["--option", "substituters", &self.substituters.join(" ")])
            .args([
                "--option",
                "trusted-public-keys",
                &self.trusted_public_keys.join(" "),
            ])
            .args(["--option", "build-users-group", ""])
            .args(["--option", "accept-flake-config", "false"])
            .env_clear()
            .env("HOME", &home)
            .env("XDG_CACHE_HOME", home.join("cache"))
            .env("NIX_CONF_DIR", &envs)
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .kill_on_drop(true);
        if let Some(certs) = std::env::var_os("NIX_SSL_CERT_FILE") {
            cmd.env("NIX_SSL_CERT_FILE", certs);
        }
        let out = tokio::time::timeout(FETCH, cmd.output())
            .await
            .with_context(|| format!("nix build {flake}: timed out after {FETCH:?}"))?
            .with_context(|| format!("running {}", self.nix.display()))?;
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
        let e = format!("{:#}", envs.image("nixpkgs#bash").await.unwrap_err());
        assert!(e.contains("isn't a guest image"), "{e}");
        assert!(e.contains("nix profile install nixpkgs#bash"), "{e}");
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
}
