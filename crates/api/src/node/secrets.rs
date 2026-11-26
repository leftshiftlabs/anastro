//! Secrets on a node (§8). The operator sends a node the secrets its config
//! needs (`anastroctl cluster unseal`); unless `[secrets] unseal` leaves out
//! `tpm2`, the node keeps each one sealed with `systemd-creds` (to the TPM
//! when there is one) and unseals them itself on every boot. Until it has all
//! of them it is sealed: nothing that needs one starts.

use std::collections::BTreeMap;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;

use anastro_api_types::{Problem, SecretValues, SecretsStatus};
use anastro_config::{Config, Role, UnsealMethod, required_secrets, valid_secret_path};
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

const GARAGE_ROTATION_PENDING: &str = ".garage-rotation-pending";
const GARAGE_RETIREMENT_APPROVED: &str = ".garage-retirement-approved";
const GARAGE_CREDENTIAL_MEMBERS: [&str; 8] = [
    "gateway_key",
    "gateway_key_previous",
    "gateway_key_previous_until",
    "garage_access_key_id",
    "garage_secret_access_key",
    "garage_rpc_secret",
    "garage_admin_token",
    "garage_credential_generation",
];

fn garage_credential(path: &str) -> bool {
    GARAGE_CREDENTIAL_MEMBERS
        .iter()
        .any(|name| path.ends_with(&format!("/{name}")))
}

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
    /// Not kept at rest (`at_rest` false), they're dropped instead.
    pub async fn restore(&self, at_rest: bool) -> anyhow::Result<usize> {
        if !at_rest {
            let dropped = self.drop_sealed()?;
            if dropped > 0 {
                tracing::warn!(
                    count = dropped,
                    "dropped the sealed secrets: `[secrets] unseal` leaves out tpm2"
                );
            }
            return Ok(0);
        }
        let entries = match std::fs::read_dir(&self.sealed) {
            Ok(e) => e,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(0),
            Err(e) => return Err(e).context(format!("reading {}", self.sealed.display())),
        };
        let rotation_pending = self.sealed.join(GARAGE_ROTATION_PENDING).exists();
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
            let path = name.replace('.', "/");
            if rotation_pending && garage_credential(&path) {
                // A process or machine died between durable replacements. Do
                // not restore a mixed Garage authority set: remain sealed
                // until the complete generation is sent again.
                match std::fs::remove_file(self.dir.join(&path)) {
                    Ok(()) => {}
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                    Err(e) => return Err(e).context(format!("removing stale {path}")),
                }
                continue;
            }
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
            self.write_plain(&path, &out.stdout)?;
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
        store_all(self, values, at_rest(cfg)).await?;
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

    async fn store(&self, path: &str, value: &str, at_rest: bool) -> anyhow::Result<()> {
        if at_rest {
            self.seal(path, value.as_bytes()).await?;
        } else {
            self.forget_sealed(path)?;
        }
        self.write_plain(path, value.as_bytes())
    }

    /// Keep what the node holds at rest, or not, as `at_rest` says: seal what
    /// has no sealed copy, or drop every sealed copy.
    pub async fn settle(&self, at_rest: bool) -> anyhow::Result<()> {
        let _storing = self.storing.lock().await;
        if !at_rest {
            let dropped = self.drop_sealed()?;
            if dropped > 0 {
                tracing::info!(
                    count = dropped,
                    "dropped the sealed secrets: `[secrets] unseal` leaves out tpm2"
                );
            }
            return Ok(());
        }
        let mut sealed = 0;
        for path in self.held()? {
            if self.sealed.join(cred(&path)).exists() {
                continue;
            }
            let value = std::fs::read(self.dir.join(&path))?;
            self.seal(&path, &value).await?;
            sealed += 1;
        }
        if sealed > 0 {
            tracing::info!(count = sealed, "sealed the secrets this node holds");
        }
        Ok(())
    }

    /// Every path held in plaintext.
    fn held(&self) -> anyhow::Result<Vec<String>> {
        let mut paths = Vec::new();
        let mut dirs = vec![self.dir.clone()];
        while let Some(dir) = dirs.pop() {
            let entries = match std::fs::read_dir(&dir) {
                Ok(e) => e,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                Err(e) => return Err(e).context(format!("reading {}", dir.display())),
            };
            for entry in entries {
                let entry = entry?;
                let file = entry.path();
                if entry.file_type()?.is_dir() {
                    dirs.push(file);
                    continue;
                }
                // A write's temporary file has a `.`, which no path has.
                if let Some(path) = file
                    .strip_prefix(&self.dir)
                    .ok()
                    .and_then(|p| p.to_str())
                    .filter(|p| valid_secret_path(p))
                {
                    paths.push(path.to_owned());
                }
            }
        }
        Ok(paths)
    }

    /// Remove every sealed copy, keeping the markers beside them.
    fn drop_sealed(&self) -> anyhow::Result<usize> {
        let entries = match std::fs::read_dir(&self.sealed) {
            Ok(e) => e,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(0),
            Err(e) => return Err(e).context(format!("reading {}", self.sealed.display())),
        };
        let mut n = 0;
        for entry in entries {
            let file = entry?.path();
            if file.extension().is_some_and(|e| e == "cred") {
                std::fs::remove_file(&file)
                    .with_context(|| format!("removing {}", file.display()))?;
                n += 1;
            }
        }
        if n > 0 {
            std::fs::File::open(&self.sealed)?.sync_all()?;
        }
        Ok(n)
    }

    fn forget_sealed(&self, path: &str) -> anyhow::Result<()> {
        let file = self.sealed.join(cred(path));
        match std::fs::remove_file(&file) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e).context(format!("removing {}", file.display())),
        }
    }

    async fn seal(&self, path: &str, value: &[u8]) -> anyhow::Result<()> {
        let name = path.replace('/', ".");
        std::fs::create_dir_all(&self.sealed)?;
        std::fs::set_permissions(&self.sealed, std::fs::Permissions::from_mode(0o700))?;
        let file = self.sealed.join(cred(path));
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
        stdin.write_all(value).await?;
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
        Ok(())
    }

    /// Forget `path`: its sealed copy and its plaintext.
    pub(super) fn forget(&self, path: &str) -> anyhow::Result<bool> {
        let mut gone = false;
        for file in [self.sealed.join(cred(path)), self.dir.join(path)] {
            match std::fs::remove_file(&file) {
                Ok(()) => gone = true,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(e).context(format!("removing {}", file.display())),
            }
        }
        Ok(gone)
    }

    /// Forget a related set atomically with respect to unseal/rotation writes.
    pub(super) async fn forget_all(&self, paths: &[String]) -> anyhow::Result<Vec<String>> {
        let _storing = self.storing.lock().await;
        let mut forgotten = Vec::new();
        for path in paths {
            if self.forget(path)? {
                forgotten.push(path.clone());
            }
        }
        Ok(forgotten)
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

    fn begin_garage_rotation(&self) -> anyhow::Result<()> {
        std::fs::create_dir_all(&self.sealed)?;
        std::fs::set_permissions(&self.sealed, std::fs::Permissions::from_mode(0o700))?;
        let marker = self.sealed.join(GARAGE_ROTATION_PENDING);
        let tmp = marker.with_extension("tmp");
        std::fs::write(&tmp, b"pending\n")?;
        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600))?;
        std::fs::File::open(&tmp)?.sync_all()?;
        std::fs::rename(&tmp, &marker)?;
        std::fs::File::open(&self.sealed)?.sync_all()?;
        Ok(())
    }

    fn finish_garage_rotation(&self) -> anyhow::Result<()> {
        let marker = self.sealed.join(GARAGE_ROTATION_PENDING);
        match std::fs::remove_file(&marker) {
            Ok(()) => std::fs::File::open(&self.sealed)?.sync_all()?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e).context(format!("removing {}", marker.display())),
        }
        self.finish_storage_retirement()
    }

    pub(super) fn storage_retirement_approved(&self) -> bool {
        let marker = self.sealed.join(GARAGE_RETIREMENT_APPROVED);
        let Ok(approved) = std::fs::read_to_string(marker) else {
            return false;
        };
        let current = std::fs::read_dir(self.dir.join("storage"))
            .ok()
            .into_iter()
            .flatten()
            .filter_map(Result::ok)
            .find_map(|store| {
                std::fs::read_to_string(store.path().join("garage_access_key_id")).ok()
            });
        current.is_none_or(|current| current.trim() == approved.trim())
    }

    pub(super) fn approve_storage_retirement(&self) -> anyhow::Result<()> {
        let key_id = std::fs::read_dir(self.dir.join("storage"))?
            .filter_map(Result::ok)
            .find_map(|store| {
                std::fs::read_to_string(store.path().join("garage_access_key_id")).ok()
            })
            .context("reading the current Garage access key ID")?;
        std::fs::create_dir_all(&self.sealed)?;
        let marker = self.sealed.join(GARAGE_RETIREMENT_APPROVED);
        let tmp = marker.with_extension("tmp");
        std::fs::write(&tmp, key_id.trim().as_bytes())?;
        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600))?;
        std::fs::File::open(&tmp)?.sync_all()?;
        std::fs::rename(&tmp, &marker)?;
        std::fs::File::open(&self.sealed)?.sync_all()?;
        Ok(())
    }

    pub(super) fn finish_storage_retirement(&self) -> anyhow::Result<()> {
        let marker = self.sealed.join(GARAGE_RETIREMENT_APPROVED);
        match std::fs::remove_file(&marker) {
            Ok(()) => std::fs::File::open(&self.sealed)?.sync_all()?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e).context(format!("removing {}", marker.display())),
        }
        Ok(())
    }
}

fn cred(path: &str) -> String {
    format!("{}.cred", path.replace('/', "."))
}

/// Whether `cfg` keeps the node's secrets at rest (§8.4).
pub fn at_rest(cfg: &Config) -> bool {
    cfg.secrets.unseals(UnsealMethod::Tpm2)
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
    validate_garage_rotation(
        secrets,
        &body.values,
        cfg.node
            .as_ref()
            .is_none_or(|node| node.roles.contains(&Role::Storage)),
    )?;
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
    store_all(secrets, &body.values, at_rest(&cfg))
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

async fn store_all(
    secrets: &Secrets,
    values: &BTreeMap<String, String>,
    at_rest: bool,
) -> anyhow::Result<()> {
    let garage_rotation = values
        .keys()
        .any(|path| path.ends_with("/garage_credential_generation"));
    if garage_rotation {
        secrets.begin_garage_rotation()?;
    }
    // The generation commits a Garage rotation. Store it last, so a failed
    // request never advertises a generation whose credential files were not
    // all durably replaced.
    for (path, value) in values
        .iter()
        .filter(|(path, _)| !path.ends_with("/garage_credential_generation"))
        .chain(
            values
                .iter()
                .filter(|(path, _)| path.ends_with("/garage_credential_generation")),
        )
    {
        secrets.store(path, value, at_rest).await?;
    }
    if garage_rotation {
        secrets.finish_garage_rotation()?;
    }
    Ok(())
}

fn validate_garage_rotation(
    secrets: &Secrets,
    values: &BTreeMap<String, String>,
    storage: bool,
) -> Result<(), ApiError> {
    let Some((generation_path, generation_value)) = values
        .iter()
        .find(|(path, _)| path.ends_with("/garage_credential_generation"))
    else {
        // Compatibility for the first unseal after upgrading. Once a node has
        // a generation, individual Garage values can no longer be replayed.
        if let Some(path) = values.keys().find(|path| {
            GARAGE_CREDENTIAL_MEMBERS[..7]
                .iter()
                .any(|name| path.ends_with(&format!("/{name}")))
                && secrets
                    .read(&format!(
                        "{}/garage_credential_generation",
                        path.rsplit_once('/').map_or("", |(parent, _)| parent)
                    ))
                    .is_some()
        }) {
            return Err(ApiError::new(
                StatusCode::CONFLICT,
                format!(
                    "{path}: a Garage rotation must include its generation and all credentials"
                ),
            ));
        }
        return Ok(());
    };
    let parent = generation_path.rsplit_once('/').map_or("", |(p, _)| p);
    let generation = generation_value.parse::<u64>().map_err(|_| {
        ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            format!("{generation_path}: expected an unsigned integer"),
        )
    })?;
    let accepted = secrets
        .read(generation_path)
        .map(|value| value.trim().parse::<u64>())
        .transpose()
        .map_err(|_| {
            ApiError::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("stored {generation_path} is not an unsigned integer"),
            )
        })?
        .unwrap_or(0);
    if generation < accepted {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            format!("Garage credential generation {generation} is older than accepted {accepted}"),
        ));
    }
    let members: Vec<&str> = if storage {
        GARAGE_CREDENTIAL_MEMBERS.to_vec()
    } else {
        vec![
            "gateway_key",
            "gateway_key_previous",
            "gateway_key_previous_until",
            "garage_credential_generation",
        ]
    };
    let paths: Vec<String> = members
        .into_iter()
        .map(|name| format!("{parent}/{name}"))
        .collect();
    if generation > accepted {
        if let Some(missing) = paths.iter().find(|path| !values.contains_key(*path)) {
            return Err(ApiError::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                format!("Garage credential rotation is incomplete: missing {missing}"),
            ));
        }
    } else if let Some(changed) = paths.iter().find(|path| {
        values
            .get(*path)
            .zip(secrets.read(path))
            .is_some_and(|(new, old)| *new != old)
    }) {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            format!("{changed}: generation {generation} is already committed with another value"),
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn garage_values(generation: u64, suffix: &str) -> BTreeMap<String, String> {
        [
            "gateway_key",
            "gateway_key_previous",
            "gateway_key_previous_until",
            "garage_access_key_id",
            "garage_secret_access_key",
            "garage_rpc_secret",
            "garage_admin_token",
        ]
        .into_iter()
        .map(|name| (format!("storage/w/{name}"), format!("{name}-{suffix}")))
        .chain([(
            "storage/w/garage_credential_generation".into(),
            generation.to_string(),
        )])
        .collect()
    }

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

    #[tokio::test]
    async fn keeps_nothing_at_rest_without_tpm2() {
        let root = std::env::temp_dir().join(format!("anastro-secrets-{}", uuid::Uuid::now_v7()));
        let secrets = Secrets::new(root.join("plain"), root.join("sealed"));
        std::fs::create_dir_all(root.join("sealed")).unwrap();
        std::fs::write(root.join("sealed/secrets.kek.cred"), "old").unwrap();
        std::fs::write(root.join("sealed/.garage-rotation-pending"), "pending\n").unwrap();
        secrets.store("secrets/kek", "k", false).await.unwrap();
        assert_eq!(secrets.read("secrets/kek").as_deref(), Some("k"));
        assert!(
            !root.join("sealed/secrets.kek.cred").exists(),
            "an older sealed copy would come back at the next boot"
        );

        std::fs::write(root.join("sealed/postgres.anastro.cred"), "c").unwrap();
        secrets.settle(false).await.unwrap();
        assert!(!root.join("sealed/postgres.anastro.cred").exists());
        assert!(root.join("sealed/.garage-rotation-pending").exists());

        std::fs::write(root.join("sealed/postgres.anastro.cred"), "c").unwrap();
        assert_eq!(secrets.restore(false).await.unwrap(), 0);
        assert!(!root.join("sealed/postgres.anastro.cred").exists());
        assert_eq!(
            secrets.read("secrets/kek").as_deref(),
            Some("k"),
            "kept in memory"
        );
        std::fs::remove_dir_all(root).ok();
    }

    #[test]
    fn holds_only_secret_paths() {
        let root = std::env::temp_dir().join(format!("anastro-secrets-{}", uuid::Uuid::now_v7()));
        let secrets = Secrets::new(root.join("plain"), root.join("sealed"));
        secrets.write_plain("secrets/kek", b"k").unwrap();
        secrets
            .write_plain("storage/w/garage_rpc_secret", b"r")
            .unwrap();
        std::fs::write(root.join("plain/secrets/kek_previous.tmp"), "t").unwrap();
        let mut held = secrets.held().unwrap();
        held.sort();
        assert_eq!(held, ["secrets/kek", "storage/w/garage_rpc_secret"]);
        std::fs::remove_dir_all(root).ok();
    }

    #[test]
    fn retirement_approval_survives_cleanup_but_not_a_new_identity() {
        let root = std::env::temp_dir().join(format!("anastro-secrets-{}", uuid::Uuid::now_v7()));
        let secrets = Secrets::new(root.join("plain"), root.join("sealed"));
        let path = "storage/w/garage_access_key_id";
        secrets.write_plain(path, b"old-id").unwrap();
        secrets.approve_storage_retirement().unwrap();
        assert!(secrets.storage_retirement_approved());
        secrets.forget(path).unwrap();
        assert!(secrets.storage_retirement_approved(), "retry after cleanup");
        secrets.write_plain(path, b"new-id").unwrap();
        assert!(!secrets.storage_retirement_approved());
        secrets.finish_storage_retirement().unwrap();
        std::fs::remove_dir_all(root).ok();
    }

    #[test]
    fn garage_rotation_is_complete_monotonic_and_replay_safe() {
        let root = std::env::temp_dir().join(format!("anastro-secrets-{}", uuid::Uuid::now_v7()));
        let secrets = Secrets::new(root.join("plain"), root.join("sealed"));
        let first = garage_values(7, "old");
        for (path, value) in &first {
            secrets.write_plain(path, value.as_bytes()).unwrap();
        }

        assert!(
            validate_garage_rotation(&secrets, &first, true).is_ok(),
            "idempotent retry"
        );
        let mut replay = garage_values(7, "replayed");
        assert!(validate_garage_rotation(&secrets, &replay, true).is_err());
        replay.insert("storage/w/garage_credential_generation".into(), "6".into());
        assert!(validate_garage_rotation(&secrets, &replay, true).is_err());
        let next = garage_values(8, "new");
        assert!(validate_garage_rotation(&secrets, &next, true).is_ok());
        let mut partial = next;
        partial.remove("storage/w/garage_admin_token");
        assert!(validate_garage_rotation(&secrets, &partial, true).is_err());
        let mut unversioned = BTreeMap::new();
        unversioned.insert("storage/w/garage_rpc_secret".into(), "old".into());
        assert!(validate_garage_rotation(&secrets, &unversioned, true).is_err());
        std::fs::remove_dir_all(root).ok();
    }

    #[tokio::test]
    async fn interrupted_rotation_restores_no_mixed_garage_authority() {
        let root = std::env::temp_dir().join(format!("anastro-secrets-{}", uuid::Uuid::now_v7()));
        let secrets = Secrets::new(root.join("plain"), root.join("sealed"));
        secrets
            .write_plain("storage/w/garage_admin_token", b"partly-new")
            .unwrap();
        std::fs::create_dir_all(root.join("sealed")).unwrap();
        std::fs::write(
            root.join("sealed/storage.w.garage_admin_token.cred"),
            "partial sealed value is deliberately not decrypted",
        )
        .unwrap();
        std::fs::write(root.join("sealed/.garage-rotation-pending"), "pending\n").unwrap();

        assert_eq!(secrets.restore(true).await.unwrap(), 0);
        assert!(secrets.read("storage/w/garage_admin_token").is_none());
        assert!(root.join("sealed/.garage-rotation-pending").exists());
        std::fs::remove_dir_all(root).ok();
    }
}
