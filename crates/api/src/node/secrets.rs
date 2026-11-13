//! Secrets on a node (§8). The operator sends a node the secrets its config
//! needs (`anastroctl cluster unseal`); the node keeps each one sealed with
//! `systemd-creds` (to the TPM when there is one) and unseals them itself on
//! every boot. Until it has all of them it is sealed: nothing that needs one
//! starts.

use std::collections::BTreeMap;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;

use anastro_api_types::{Problem, SecretValues, SecretsStatus};
use anastro_config::{Config, required_secrets, valid_secret_path};
use anyhow::{Context, bail};
use axum::Json;
use axum::extract::{Query, State};
use axum::http::StatusCode;
use tokio::io::AsyncWriteExt;
use tokio::process::Command;
use tokio::sync::{Mutex, Notify};
use utoipa_axum::{router::OpenApiRouter, routes};

use super::NodeState;
use crate::ApiError;

pub struct Secrets {
    /// Plaintext, one file per path, for `machined` to render from (tmpfs).
    dir: PathBuf,
    /// Each secret sealed with `systemd-creds`, on `STATE`.
    sealed: PathBuf,
    /// Woken when the node has every secret its config needs.
    pub unsealed: Notify,
    storing: Mutex<()>,
}

impl Secrets {
    pub fn new(dir: PathBuf, sealed: PathBuf) -> Arc<Self> {
        Arc::new(Self {
            dir,
            sealed,
            unsealed: Notify::new(),
            storing: Mutex::new(()),
        })
    }

    /// Unseal what the node already holds into `dir`. Returns how many.
    pub async fn restore(&self) -> anyhow::Result<usize> {
        let entries = match std::fs::read_dir(&self.sealed) {
            Ok(e) => e,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(0),
            Err(e) => return Err(e).context(format!("reading {}", self.sealed.display())),
        };
        let mut n = 0;
        for entry in entries {
            let file = entry?.path();
            let Some(name) = file
                .file_name()
                .and_then(|n| n.to_str())
                .and_then(|n| n.strip_suffix(".cred"))
            else {
                continue;
            };
            let out = Command::new("systemd-creds")
                .args(["decrypt", &format!("--name={name}")])
                .arg(&file)
                .arg("-")
                .output()
                .await?;
            if !out.status.success() {
                // Treated as missing: the node stays sealed until it's sent again.
                tracing::error!(
                    file = %file.display(),
                    error = %String::from_utf8_lossy(&out.stderr).trim(),
                    "can't unseal a secret; send it again with `anastroctl cluster unseal`"
                );
                continue;
            }
            self.write_plain(&name.replace('.', "/"), &out.stdout)?;
            n += 1;
        }
        Ok(n)
    }

    /// A secret the node holds, in plaintext.
    pub fn read(&self, path: &str) -> Option<String> {
        valid_secret_path(path)
            .then(|| std::fs::read_to_string(self.dir.join(path)).ok())
            .flatten()
    }

    /// Store `values` sent by a peer (§8.4), and wake the node if that's all
    /// `cfg` needs.
    pub async fn put(
        &self,
        values: &BTreeMap<String, String>,
        cfg: &Config,
    ) -> anyhow::Result<bool> {
        if let Some(bad) = values.keys().find(|p| !valid_secret_path(p)) {
            bail!("invalid secret path {bad:?}");
        }
        let _storing = self.storing.lock().await;
        store_all(self, values).await?;
        let unsealed = self.missing(cfg).is_empty();
        if unsealed {
            self.unsealed.notify_one();
        }
        Ok(unsealed)
    }

    /// What `cfg` needs that the node doesn't have.
    pub fn missing(&self, cfg: &Config) -> Vec<String> {
        required_secrets(cfg)
            .into_iter()
            .filter(|p| !self.dir.join(p).exists())
            .collect()
    }

    async fn store(&self, path: &str, value: &str) -> anyhow::Result<()> {
        let name = path.replace('/', ".");
        std::fs::create_dir_all(&self.sealed)?;
        std::fs::set_permissions(&self.sealed, std::fs::Permissions::from_mode(0o700))?;
        let file = self.sealed.join(format!("{name}.cred"));
        let tmp = file.with_extension("tmp");
        // Bound to the TPM too when there is one; never left to systemd-creds'
        // own guess about whether /var/lib/systemd is persistent.
        let key = if Path::new("/sys/class/tpm/tpm0").exists() {
            "--with-key=host+tpm2"
        } else {
            "--with-key=host"
        };
        let mut child = Command::new("systemd-creds")
            .args(["encrypt", key, &format!("--name={name}"), "-"])
            .arg(&tmp)
            .stdin(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .context("running systemd-creds")?;
        let mut stdin = child.stdin.take().expect("piped");
        stdin.write_all(value.as_bytes()).await?;
        drop(stdin);
        let out = child.wait_with_output().await?;
        if !out.status.success() {
            bail!(
                "sealing {path}: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            );
        }
        // Durable before it replaces the old one: a crash must not leave an
        // empty credential behind.
        std::fs::File::open(&tmp)?.sync_all()?;
        std::fs::rename(&tmp, &file)?;
        std::fs::File::open(&self.sealed)?.sync_all()?;
        self.write_plain(path, value.as_bytes())
    }

    /// Forget `path`: its sealed copy and its plaintext.
    fn forget(&self, path: &str) -> anyhow::Result<bool> {
        let mut gone = false;
        for file in [
            self.sealed.join(format!("{}.cred", path.replace('/', "."))),
            self.dir.join(path),
        ] {
            match std::fs::remove_file(&file) {
                Ok(()) => gone = true,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(e).context(format!("removing {}", file.display())),
            }
        }
        Ok(gone)
    }

    fn write_plain(&self, path: &str, value: &[u8]) -> anyhow::Result<()> {
        let file = self.dir.join(path);
        let parent = file.parent().unwrap_or(&self.dir);
        std::fs::create_dir_all(parent)?;
        let mut dir = parent;
        while dir.starts_with(&self.dir) {
            std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
            match dir.parent() {
                Some(p) => dir = p,
                None => break,
            }
        }
        let tmp = file.with_extension("tmp");
        std::fs::write(&tmp, value)?;
        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o400))?;
        std::fs::rename(&tmp, &file)?;
        Ok(())
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }
}

pub fn router() -> OpenApiRouter<NodeState> {
    OpenApiRouter::new().routes(routes!(secrets_status, put_secrets))
}

fn status(secrets: &Secrets, cfg: &Config) -> SecretsStatus {
    let missing = secrets.missing(cfg);
    SecretsStatus {
        sealed: !missing.is_empty(),
        required: required_secrets(cfg).into_iter().collect(),
        missing,
    }
}

fn parts(state: &NodeState) -> Result<(&Arc<Secrets>, Config), ApiError> {
    let secrets = state.secrets.as_ref().ok_or_else(|| {
        ApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "this node doesn't manage secrets",
        )
    })?;
    let cfg = state.config.config().ok_or_else(super::config::no_config)?;
    Ok((secrets, cfg))
}

/// Which secrets the node's config needs, and which it lacks. Never values.
#[utoipa::path(
    get,
    path = "/v1/secrets",
    tag = "secrets",
    operation_id = "secrets_status",
    extensions(("x-roles" = json!(["cluster:viewer"]))),
    responses(
        (status = 200, body = SecretsStatus),
        (status = 503, description = "This node doesn't manage secrets", body = Problem),
    )
)]
async fn secrets_status(State(state): State<NodeState>) -> Result<Json<SecretsStatus>, ApiError> {
    let (secrets, cfg) = parts(&state)?;
    Ok(Json(status(secrets, &cfg)))
}

/// Give the node secrets: kept sealed on the node and unsealed on every boot.
/// A sealed node starts its services once it has every one its config needs.
#[derive(Default, serde::Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
struct PutSecretsOptions {
    /// Explicit recovery after peer certificates expire and quorum is lost:
    /// restart etcd with the supplied identities without quorum/lease checks.
    /// Member data and membership are preserved. Renew and send every peer.
    #[serde(default)]
    recover_etcd: bool,
}

/// `remove` names secrets it should forget, none of which its config needs.
#[utoipa::path(
    put,
    path = "/v1/secrets",
    tag = "secrets",
    operation_id = "put_secrets",
    extensions(("x-roles" = json!(["cluster:admin"]))),
    params(PutSecretsOptions),
    request_body = SecretValues,
    responses(
        (status = 200, body = SecretsStatus),
        (status = 422, description = "An invalid secret path, or removing one the config needs", body = Problem),
        (status = 503, description = "This node doesn't manage secrets", body = Problem),
    )
)]
async fn put_secrets(
    State(state): State<NodeState>,
    Query(options): Query<PutSecretsOptions>,
    Json(body): Json<SecretValues>,
) -> Result<Json<SecretsStatus>, ApiError> {
    let (secrets, cfg) = parts(&state)?;
    if let Some(bad) = body
        .values
        .keys()
        .chain(&body.remove)
        .find(|p| !valid_secret_path(p))
    {
        return Err(ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            format!("invalid secret path {bad:?}"),
        ));
    }
    let required = required_secrets(&cfg);
    if let Some(needed) = body.remove.iter().find(|p| required.contains(*p)) {
        return Err(ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            format!("the node's config needs {needed}"),
        ));
    }
    // Keep convergence from rendering a new certificate with the previous key.
    let _applying = state.config.applying.lock().await;
    let rotating_etcd = anastro_config::postgres_ha(&cfg)
        && body.values.iter().any(|(p, v)| {
            ["etcd/trusted_ca", "etcd/peer_certificate", "etcd/peer_key"].contains(&p.as_str())
                && secrets.read(p).is_some_and(|old| old != *v)
        });
    if options.recover_etcd
        && (!anastro_config::postgres_ha(&cfg)
            || !["etcd/trusted_ca", "etcd/peer_certificate", "etcd/peer_key"]
                .iter()
                .all(|p| body.values.contains_key(*p)))
    {
        return Err(ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "etcd recovery requires an HA node and all three peer TLS credentials",
        ));
    }
    if options.recover_etcd {
        tracing::warn!(
            node = state.node,
            "explicit peer TLS recovery: restarting etcd without quorum checks; preserving member data and membership"
        );
    }
    if rotating_etcd && !options.recover_etcd && state.layout.is_some() {
        super::etcd::quorum_without(&cfg, &state.node, "rotating certificates on")
            .await
            .map_err(|why| ApiError::new(StatusCode::CONFLICT, why))?;
    }
    let _storing = secrets.storing.lock().await;
    store_all(secrets, &body.values)
        .await
        .map_err(|e| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}")))?;
    if !body.values.is_empty() {
        tracing::info!(paths = ?body.values.keys().collect::<Vec<_>>(), "stored secrets");
    }
    for path in &body.remove {
        let gone = secrets
            .forget(path)
            .map_err(|e| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}")))?;
        if gone {
            tracing::info!(path, "forgot a secret");
        }
    }
    if (rotating_etcd || options.recover_etcd)
        && let Some(layout) = state.layout.as_ref()
    {
        let plan = super::services::plan(&cfg, layout)
            .map_err(|e| ApiError::new(StatusCode::CONFLICT, format!("etcd rotation: {e:#}")))?;
        super::services::reconcile_peer_tls(&plan, layout, options.recover_etcd)
            .await
            .map_err(|e| {
                ApiError::new(
                    StatusCode::SERVICE_UNAVAILABLE,
                    format!("etcd rotation: {e:#}"),
                )
            })?;
    }
    let status = status(secrets, &cfg);
    if !status.sealed {
        secrets.unsealed.notify_one();
    }
    Ok(Json(status))
}

async fn store_all(secrets: &Secrets, values: &BTreeMap<String, String>) -> anyhow::Result<()> {
    for (path, value) in values {
        secrets.store(path, value).await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn forgets_a_secret_sealed_and_plain() {
        let root = std::env::temp_dir().join(format!("anastro-secrets-{}", uuid::Uuid::now_v7()));
        let secrets = Secrets::new(root.join("plain"), root.join("sealed"));
        secrets.write_plain("secrets/kek_previous", b"k").unwrap();
        std::fs::create_dir_all(root.join("sealed")).unwrap();
        std::fs::write(root.join("sealed/secrets.kek_previous.cred"), "c").unwrap();
        assert_eq!(secrets.read("secrets/kek_previous").as_deref(), Some("k"));
        assert!(secrets.forget("secrets/kek_previous").unwrap());
        assert!(secrets.read("secrets/kek_previous").is_none());
        assert!(!root.join("sealed/secrets.kek_previous.cred").exists());
        assert!(
            !secrets.forget("secrets/kek_previous").unwrap(),
            "already gone"
        );
        std::fs::remove_dir_all(root).ok();
    }
}
