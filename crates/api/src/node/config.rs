//! Signed config (§4.4, §4.5): the node keeps the last config it applied, and
//! accepts a new one only when an operator key it already trusts signed it.

use std::path::PathBuf;
use std::str::FromStr;
use std::sync::Arc;
use std::time::Duration;

use anastro_api_types::{
    ActiveConfig, ChangeMode, ConfigApplied, ConfigChange, ConfigPlan, Problem, SignedConfig,
};
use anastro_config::apply::{Change, Mode, diff, signed_message};
use anastro_config::{Config, SyncMode, optional_secrets, required_secrets};
use anastro_iroh_transport::{EndpointId, EndpointSet, Signature, write_atomic};
use axum::Json;
use axum::extract::{Query, State};
use axum::http::StatusCode;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::process::Command;
use tokio::sync::{Mutex, watch};
use utoipa::IntoParams;
use utoipa_axum::{router::OpenApiRouter, routes};

use super::postgres::{self, Postgres};
use super::{NodeState, etcd, services};
use crate::ApiError;

/// The config a node runs.
pub struct ConfigStore {
    path: PathBuf,
    active: std::sync::Mutex<Option<Active>>,
    /// One apply at a time, from check to store.
    pub(super) applying: Mutex<()>,
    /// The running config's `cluster.operator_keys`: admitted to the node API
    /// as admins, whether or not the cluster's database is up.
    operators: watch::Sender<EndpointSet>,
    /// Its `cluster.deploy_keys` and `cluster.plan_keys` (§4.4), admitted
    /// for applying within the deploy allowlist, and for reading.
    deployers: watch::Sender<EndpointSet>,
    planners: watch::Sender<EndpointSet>,
    /// Its `cluster.ml_dsa_keys` and `cluster.signatures`: what operator and
    /// deploy keys' sessions must prove (§4.4).
    ml_dsa: watch::Sender<Arc<anastro_config::MlDsaPins>>,
    /// This node's endpoint ID: a config pinned to another is refused.
    endpoint: std::sync::OnceLock<String>,
}

#[derive(Clone)]
struct Active {
    signed: SignedConfig,
    config: Config,
    /// When a deploy key signed `signed`: the last config an operator key
    /// signed, which deploy changes went on top of. Peers trust only
    /// operator keys, so it's what a sealed node shows them (§8.4).
    anchor: Option<SignedConfig>,
}

/// Where the anchor of the config at `path` is kept.
fn anchor_path(path: &std::path::Path) -> PathBuf {
    path.with_extension("operator.json")
}

fn key_set(keys: &[String]) -> EndpointSet {
    std::sync::Arc::new(
        keys.iter()
            .filter(|k| !anastro_config::insecure_operator_key(k))
            .filter_map(|k| k.parse().ok())
            .collect(),
    )
}

impl ConfigStore {
    /// The last config applied to this node, kept at `path`.
    pub fn open(path: PathBuf) -> anyhow::Result<Self> {
        let active = match std::fs::read_to_string(&path) {
            Ok(text) => Some(
                serde_json::from_str::<SignedConfig>(&text)
                    .map_err(anyhow::Error::from)
                    .and_then(|signed| {
                        let config: Config = anastro_config::from_stored(&signed.config)?;
                        let issues = anastro_config::validate(&config);
                        if !issues.is_empty() {
                            anyhow::bail!(
                                "invalid stored config: {}",
                                issues
                                    .iter()
                                    .map(ToString::to_string)
                                    .collect::<Vec<_>>()
                                    .join("; ")
                            );
                        }
                        Ok(Active {
                            config,
                            signed,
                            anchor: None,
                        })
                    })
                    .map_err(|e| e.context(format!("reading {}", path.display())))?,
            ),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => {
                return Err(anyhow::Error::from(e).context(format!("reading {}", path.display())));
            }
        };
        let active = match active {
            Some(mut a) if by_deploy_key(&a.config, &a.signed.signer) => {
                let anchor = anchor_path(&path);
                let text = std::fs::read_to_string(&anchor).map_err(|e| {
                    anyhow::Error::from(e).context(format!("reading {}", anchor.display()))
                })?;
                a.anchor = Some(serde_json::from_str(&text).map_err(|e| {
                    anyhow::Error::from(e).context(format!("reading {}", anchor.display()))
                })?);
                Some(a)
            }
            other => other,
        };
        let sets = |f: fn(&Config) -> &[String]| {
            watch::channel(key_set(active.as_ref().map_or(&[][..], |a| f(&a.config)))).0
        };
        Ok(Self {
            operators: sets(|c| &c.cluster.operator_keys),
            deployers: sets(|c| &c.cluster.deploy_keys),
            planners: sets(|c| &c.cluster.plan_keys),
            ml_dsa: watch::channel(Arc::new(
                active
                    .as_ref()
                    .map(|a| a.config.cluster.ml_dsa_pins())
                    .unwrap_or_default(),
            ))
            .0,
            path,
            active: std::sync::Mutex::new(active),
            applying: Mutex::new(()),
            endpoint: std::sync::OnceLock::new(),
        })
    }

    /// Follow the running config's keys.
    fn publish(&self, active: Option<&Active>) {
        let cfg = active.map(|a| &a.config);
        let keys = |f: fn(&Config) -> &Vec<String>| key_set(cfg.map_or(&[][..], |c| &f(c)[..]));
        self.operators
            .send_replace(keys(|c| &c.cluster.operator_keys));
        self.deployers
            .send_replace(keys(|c| &c.cluster.deploy_keys));
        self.planners.send_replace(keys(|c| &c.cluster.plan_keys));
        self.ml_dsa.send_replace(Arc::new(
            cfg.map(|c| c.cluster.ml_dsa_pins()).unwrap_or_default(),
        ));
    }

    /// The running config's ML-DSA pins, following every apply (§4.4).
    pub fn ml_dsa(&self) -> watch::Receiver<Arc<anastro_config::MlDsaPins>> {
        self.ml_dsa.subscribe()
    }

    /// The running config's deploy keys, following every apply (§4.4).
    pub fn deployers(&self) -> watch::Receiver<EndpointSet> {
        self.deployers.subscribe()
    }

    /// The running config's plan keys, following every apply (§4.4).
    pub fn planners(&self) -> watch::Receiver<EndpointSet> {
        self.planners.subscribe()
    }

    /// The running config as an operator key signed it: the config itself,
    /// or, when a deploy key signed that, the operator-signed config it was
    /// built on. Changes a deploy key may make don't touch who the node is,
    /// its peers or its secrets, so it's what peers check (§8.4).
    pub fn operator_signed(&self) -> Option<SignedConfig> {
        self.current().map(|a| a.anchor.unwrap_or(a.signed))
    }

    /// Refuse configs pinned to any endpoint but `id`, this node's.
    pub fn pin(&self, id: String) {
        self.endpoint.set(id).ok();
    }

    /// The config the node runs, as signed: what a sealed node shows its
    /// peers (§8.4).
    pub fn signed(&self) -> Option<SignedConfig> {
        self.current().map(|a| a.signed)
    }

    /// One consistent snapshot of the signed and parsed running config.
    pub fn signed_config(&self) -> Option<(SignedConfig, Config)> {
        self.current().map(|a| (a.signed, a.config))
    }

    /// Take a first config, when the node has none (§4.4). Nothing vouches for
    /// it yet, so it has to vouch for itself: signed by one of the operator keys
    /// it lists. Later configs need a key from the config the node runs.
    pub fn adopt(&self, signed: SignedConfig) -> Result<Config, ApiError> {
        let mut active = self.active.lock().expect("config lock");
        if active.is_some() {
            return Err(ApiError::new(
                StatusCode::CONFLICT,
                "this node already has a config; apply changes instead",
            ));
        }
        let config = parse(&signed, None)?;
        verify(&config.cluster, &signed)?;
        let name = config
            .node
            .as_ref()
            .map(|n| n.name.as_str())
            .unwrap_or_default();
        pinned(&signed, name, self.endpoint.get().map(String::as_str))?;
        write_atomic(
            &self.path,
            &serde_json::to_vec_pretty(&signed).expect("config serializes"),
            0o644,
        )
        .map_err(|e| {
            ApiError::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("storing config: {e}"),
            )
        })?;
        *active = Some(Active {
            signed,
            config: config.clone(),
            anchor: None,
        });
        self.publish(active.as_ref());
        Ok(config)
    }

    /// The running config's operator keys, following every apply.
    pub fn operators(&self) -> watch::Receiver<EndpointSet> {
        self.operators.subscribe()
    }

    fn current(&self) -> Option<Active> {
        self.active.lock().expect("config lock").clone()
    }

    /// The config the node runs.
    pub fn config(&self) -> Option<Config> {
        self.current().map(|a| a.config)
    }

    /// Drop the config: back to none, as on an installer whose install failed.
    pub fn forget(&self) -> std::io::Result<()> {
        let mut active = self.active.lock().expect("config lock");
        match std::fs::remove_file(&self.path) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e),
            _ => {}
        }
        match std::fs::remove_file(anchor_path(&self.path)) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e),
            _ => {}
        }
        *active = None;
        self.publish(None);
        Ok(())
    }
}

/// Whether `signer` signs for `cfg` as one of its deploy keys, not as an
/// operator key.
fn by_deploy_key(cfg: &Config, signer: &str) -> bool {
    let has = |keys: &[String]| keys.iter().any(|k| k.eq_ignore_ascii_case(signer));
    !has(&cfg.cluster.operator_keys) && has(&cfg.cluster.deploy_keys)
}

pub fn router() -> OpenApiRouter<NodeState> {
    OpenApiRouter::new()
        .routes(routes!(get_config, apply_config))
        .routes(routes!(config_diff))
}

/// The config this node runs.
#[utoipa::path(
    get,
    path = "/v1/config",
    tag = "config",
    operation_id = "get_config",
    extensions(("x-roles" = json!(["cluster:viewer"]))),
    responses(
        (status = 200, body = ActiveConfig),
        (status = 404, description = "The node has no config", body = Problem),
    )
)]
async fn get_config(State(state): State<NodeState>) -> Result<Json<ActiveConfig>, ApiError> {
    let a = state.config.current().ok_or_else(no_config)?;
    Ok(Json(ActiveConfig {
        config: a.signed.config,
        issued_at: Some(a.signed.issued_at),
        signer: Some(a.signed.signer),
    }))
}

#[derive(Debug, Default, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
struct ApplyQuery {
    /// Take changes that need a reboot: store the config, hand off the Postgres
    /// primary if this node holds it, and reboot into the config.
    #[serde(default)]
    reboot: bool,
}

/// What applying a config would change, and how each change takes effect. Runs
/// every check `apply_config` does, signature included.
#[utoipa::path(
    post,
    path = "/v1/config/diff",
    tag = "config",
    operation_id = "config_diff",
    extensions(("x-roles" = json!(["cluster:operator"]))),
    params(ApplyQuery),
    request_body = SignedConfig,
    responses(
        (status = 200, body = ConfigPlan),
        (status = 403, description = "Not signed by a trusted operator key", body = Problem),
        (status = 409, description = "Older than the node's config", body = Problem),
        (status = 422, description = "Not a valid config for this node", body = Problem),
    )
)]
async fn config_diff(
    State(state): State<NodeState>,
    Query(q): Query<ApplyQuery>,
    Json(signed): Json<SignedConfig>,
) -> Result<Json<ConfigPlan>, ApiError> {
    let checked = check(&state.config, &state.node, &signed)?;
    Ok(Json(ConfigPlan {
        node: state.node.clone(),
        refused: refusal(&state, &checked.changes, q.reboot)
            .or_else(|| lacking(&state, &checked.config))
            .or_else(|| hardware(&state, &checked.config)),
        changes: checked.changes.iter().map(change).collect(),
    }))
}

/// Apply a signed config: take each change into effect, then keep the config.
/// Changes that can't change at all refuse the whole config, and so do changes
/// that need a reboot, unless `reboot` is set: then the node keeps the config
/// and reboots into it, handing off the Postgres primary first.
#[utoipa::path(
    put,
    path = "/v1/config",
    tag = "config",
    operation_id = "apply_config",
    extensions(("x-roles" = json!(["cluster:admin"]))),
    params(ApplyQuery),
    request_body = SignedConfig,
    responses(
        (status = 200, body = ConfigApplied),
        (status = 403, description = "Not signed by a trusted operator key", body = Problem),
        (status = 409, description = "Older than the node's config, a change it can't apply, or a reboot that would cost etcd its quorum", body = Problem),
        (status = 422, description = "Not a valid config for this node", body = Problem),
    )
)]
async fn apply_config(
    State(state): State<NodeState>,
    Query(q): Query<ApplyQuery>,
    Json(mut signed): Json<SignedConfig>,
) -> Result<Json<ConfigApplied>, ApiError> {
    let _applying = state.config.applying.lock().await;
    let checked = check(&state.config, &state.node, &signed)?;
    signed.wellknown = checked.wellknown.clone();
    if let Some(why) = refusal(&state, &checked.changes, q.reboot)
        .or_else(|| lacking(&state, &checked.config))
        .or_else(|| hardware(&state, &checked.config))
    {
        return Err(ApiError::new(StatusCode::CONFLICT, why));
    }
    let old = state.config.config().ok_or_else(no_config)?;
    let demoting_storage = storage_demotion(&old, &checked.config);
    if demoting_storage {
        let layout = state.layout.as_ref().ok_or_else(|| {
            ApiError::new(
                StatusCode::CONFLICT,
                "machined cannot remove this node's Garage runtime authority",
            )
        })?;
        let approved = state
            .secrets
            .as_ref()
            .is_some_and(|secrets| secrets.storage_retirement_approved());
        if !approved {
            services::storage_retirement_ready(&old, layout)
                .await
                .map_err(|e| {
                    ApiError::new(
                        StatusCode::CONFLICT,
                        format!("storage role retirement is not ready: {e:#}"),
                    )
                })?;
            state
                .secrets
                .as_ref()
                .ok_or_else(|| {
                    ApiError::new(
                        StatusCode::CONFLICT,
                        "this node cannot retire stored secrets",
                    )
                })?
                .approve_storage_retirement()
                .map_err(|e| {
                    ApiError::new(
                        StatusCode::INTERNAL_SERVER_ERROR,
                        format!("recording Garage retirement approval: {e:#}"),
                    )
                })?;
        }
    }
    tracing::info!(
        signer = signed.signer,
        issued_at = signed.issued_at,
        changes = checked.changes.len(),
        "applying config"
    );
    let rebooting = checked.changes.iter().any(|c| c.mode == Mode::Reboot);
    let actions = if sealed(&state) && !demoting_storage {
        // Nothing runs to take it into effect: the node starts with it once
        // it's unsealed.
        vec!["stored: the node is sealed, and starts with this config once unsealed".into()]
    } else if rebooting {
        let mut actions = hand_off(&state).await?;
        actions.push("rebooting into the new config".into());
        actions
    } else {
        take_effect(&state, &checked.changes, &checked.config).await?
    };
    let storing = |e: std::io::Error| {
        ApiError::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("storing config: {e}"),
        )
    };
    // A deploy-signed config keeps the operator-signed one it builds on; an
    // operator-signed one is its own.
    let anchor = checked.anchor;
    let anchor_file = anchor_path(&state.config.path);
    if let Some(anchor) = &anchor {
        let json = serde_json::to_vec_pretty(anchor).expect("config serializes");
        write_atomic(&anchor_file, &json, 0o644).map_err(storing)?;
    }
    let json = serde_json::to_vec_pretty(&signed).expect("config serializes");
    write_atomic(&state.config.path, &json, 0o644).map_err(storing)?;
    if anchor.is_none() {
        match std::fs::remove_file(&anchor_file) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(storing(e)),
            _ => {}
        }
    }
    let mut active = state.config.active.lock().expect("config lock");
    *active = Some(Active {
        config: checked.config,
        signed,
        anchor,
    });
    state.config.publish(active.as_ref());
    drop(active);
    if demoting_storage
        && let Some(secrets) = &state.secrets
        && let Err(error) = secrets.finish_storage_retirement()
    {
        // The config and cleanup are committed. A leftover marker contains
        // only the retired key ID and cannot restore authority.
        tracing::warn!(
            error = format!("{error:#}"),
            "clearing Garage retirement approval"
        );
    }
    if rebooting {
        tracing::warn!("rebooting into the new config");
        reboot_soon();
    }
    Ok(Json(ConfigApplied {
        node: state.node.clone(),
        changes: checked.changes.iter().map(change).collect(),
        actions,
        rebooting,
    }))
}

/// Before rebooting: refuse if etcd would lose quorum while this node is
/// down; if this node's Postgres is the primary, switch over so the cluster
/// doesn't wait out a failover. Everything else takes the new config as the
/// node boots.
pub(super) async fn hand_off(state: &NodeState) -> Result<Vec<String>, ApiError> {
    if let Some(cfg) = state
        .config
        .config()
        .filter(|c| services::ha(c) && services::controlplane(c))
    {
        etcd::quorum_without(&cfg, &state.node, "rebooting")
            .await
            .map_err(|why| ApiError::new(StatusCode::CONFLICT, why))?;
    }
    let mut actions = Vec::new();
    if let Postgres::Patroni { url, http } = &state.postgres {
        let me = member(url, http).await?;
        let name = me["patroni"]["name"]
            .as_str()
            .unwrap_or_default()
            .to_owned();
        if matches!(me["role"].as_str(), Some("primary" | "master")) {
            let to = postgres::switchover(url, http, &name, None).await?;
            actions.push(format!(
                "switched over from {name} to {}",
                to.as_deref().unwrap_or("a standby")
            ));
        }
    }
    Ok(actions)
}

/// Reboot a moment after the reply has gone out.
pub(super) fn reboot_soon() {
    tokio::spawn(async {
        tokio::time::sleep(Duration::from_secs(1)).await;
        if let Err(e) = run(Command::new("systemctl").arg("reboot")).await {
            tracing::error!(error = ?e.detail, "rebooting");
        }
    });
}

struct Checked {
    config: Config,
    changes: Vec<Change>,
    /// When a deploy key signed it: the operator-signed config it builds on.
    anchor: Option<SignedConfig>,
    /// The well-known document to keep with it (§11.5): an operator-signed
    /// config's own, or, under a deploy key, the one the node already has.
    wellknown: Option<anastro_api_types::SignedWellKnown>,
}

fn check(store: &ConfigStore, node: &str, signed: &SignedConfig) -> Result<Checked, ApiError> {
    let active = store.current().ok_or_else(no_config)?;
    let deploy = by_deploy_key(&active.config, &signed.signer);
    if deploy {
        verify_signature(
            &active.config.cluster.deploy_keys,
            active.config.cluster.ml_dsa(),
            &signed.signer,
            &signed.signature,
            signed.pq.as_ref(),
            &signed_message(signed.issued_at, &signed.endpoints, &signed.config),
            "config",
        )?;
    } else {
        verify(&active.config.cluster, signed)?;
    }
    pinned(signed, node, store.endpoint.get().map(String::as_str))?;
    if signed.issued_at < active.signed.issued_at {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            format!(
                "this config was issued at {}, before the one this node runs ({})",
                signed.issued_at, active.signed.issued_at
            ),
        ));
    }
    let config = parse(signed, Some(node))?;
    let changes = diff(&active.config, &config);
    let anchor = if deploy {
        // Within the deploy allowlist, and for the same nodes (§4.4).
        if signed.endpoints != active.signed.endpoints {
            return Err(ApiError::new(
                StatusCode::FORBIDDEN,
                "a deploy key can't change which nodes the config names; sign it with an operator key",
            ));
        }
        let refused = anastro_config::apply::deploy_refuses(&changes);
        if !refused.is_empty() {
            return Err(ApiError::new(
                StatusCode::FORBIDDEN,
                format!(
                    "a deploy key can't change {}; sign it with an operator key",
                    refused.join(", ")
                ),
            ));
        }
        Some(active.anchor.clone().unwrap_or(active.signed.clone()))
    } else {
        None
    };
    let wellknown = if deploy {
        active.signed.wellknown.clone()
    } else {
        if let (Some(new), Some(old)) = (&signed.wellknown, &active.signed.wellknown)
            && new.issued_at < old.issued_at
        {
            return Err(ApiError::new(
                StatusCode::CONFLICT,
                "this config's well-known document is older than the one this node serves",
            ));
        }
        signed.wellknown.clone()
    };
    Ok(Checked {
        changes,
        config,
        anchor,
        wellknown,
    })
}

/// `signed` carries a valid signature by one of `cluster`'s operator keys.
fn verify(cluster: &anastro_config::Cluster, signed: &SignedConfig) -> Result<(), ApiError> {
    verify_signature(
        &cluster.operator_keys,
        cluster.ml_dsa(),
        &signed.signer,
        &signed.signature,
        signed.pq.as_ref(),
        &signed_message(signed.issued_at, &signed.endpoints, &signed.config),
        "config",
    )
}

/// `signature` (Ed25519, hex) over `message`, the signed `what`, by
/// `signer`, one of `trusted`; and `pq`, its ML-DSA half, as `ml_dsa` says
/// (§4.4).
pub(super) fn verify_signature(
    trusted: &[String],
    ml_dsa: anastro_config::MlDsaPolicy<'_>,
    signer: &str,
    signature: &str,
    pq: Option<&anastro_api_types::PqSignature>,
    message: &[u8],
    what: &str,
) -> Result<(), ApiError> {
    if anastro_config::insecure_operator_key(signer) {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "a publicly known test key cannot sign configs or releases",
        ));
    }
    if trusted.is_empty() {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "no operator keys are trusted; list yours in cluster.operator_keys",
        ));
    }
    if !trusted.iter().any(|k| k.eq_ignore_ascii_case(signer)) {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            format!("{signer} isn't one of this node's operator keys (cluster.operator_keys)"),
        ));
    }
    let key = EndpointId::from_str(signer)
        .map_err(|e| ApiError::new(StatusCode::UNPROCESSABLE_ENTITY, format!("signer: {e}")))?;
    let signature = data_encoding::HEXLOWER_PERMISSIVE
        .decode(signature.as_bytes())
        .ok()
        .and_then(|b| <[u8; Signature::LENGTH]>::try_from(b).ok())
        .map(|b| Signature::from_bytes(&b))
        .ok_or_else(|| {
            ApiError::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                "signature: expected 64 bytes, hex",
            )
        })?;
    key.verify(message, &signature).map_err(|_| {
        ApiError::new(
            StatusCode::FORBIDDEN,
            format!("the signature doesn't match the {what}"),
        )
    })?;
    ml_dsa
        .check(signer, pq.map(|p| p.parts()), message)
        .map_err(|e| ApiError::new(StatusCode::FORBIDDEN, format!("the {what}: {e}")))
}

/// A valid config for `node` (any node when `None`).
fn parse(signed: &SignedConfig, node: Option<&str>) -> Result<Config, ApiError> {
    let config: Config = anastro_config::from_stored(&signed.config)
        .map_err(|e| ApiError::new(StatusCode::UNPROCESSABLE_ENTITY, e.to_string()))?;
    let name = config.node.as_ref().map(|n| n.name.as_str());
    if name.is_none() || node.is_some_and(|n| Some(n) != name) {
        return Err(ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            format!(
                "this config is for {}, not {}",
                name.unwrap_or("no node"),
                node.unwrap_or("a node")
            ),
        ));
    }
    let issues = anastro_config::validate(&config);
    if !issues.is_empty() {
        let issues: Vec<String> = issues.iter().map(ToString::to_string).collect();
        return Err(ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            issues.join("; "),
        ));
    }
    if let Some(wk) = &signed.wellknown {
        wellknown(&config, wk)?;
    }
    Ok(config)
}

/// The `/.well-known/anastro` a config carries (§11.5): signed by one of
/// the operator keys the config itself lists, for this cluster.
fn wellknown(config: &Config, wk: &anastro_api_types::SignedWellKnown) -> Result<(), ApiError> {
    verify_signature(
        &config.cluster.operator_keys,
        config.cluster.ml_dsa(),
        &wk.signer,
        &wk.signature,
        wk.pq.as_ref(),
        &anastro_config::apply::wellknown_message(wk.issued_at, &wk.document),
        "well-known document",
    )?;
    let doc: anastro_api_types::WellKnown = serde_json::from_str(&wk.document).map_err(|e| {
        ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            format!("the well-known document: {e}"),
        )
    })?;
    if doc.cluster_id != config.cluster.id || doc.issued_at != wk.issued_at {
        return Err(ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "the well-known document is for another cluster or another time",
        ));
    }
    Ok(())
}

/// Secrets `cfg` needs that the node doesn't have (§8).
/// A config pinned to an endpoint (§8.4) is for that endpoint only.
fn pinned(signed: &SignedConfig, node: &str, own: Option<&str>) -> Result<(), ApiError> {
    if signed.endpoints.is_empty() {
        return Ok(());
    }
    match signed.endpoints.get(node) {
        Some(id) if own.is_none_or(|own| own == id) => Ok(()),
        Some(id) => Err(ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            format!(
                "this config is for {node} at endpoint {id}; this node is {}",
                own.unwrap_or_default()
            ),
        )),
        None => Err(ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            format!("this config's endpoints name no {node}"),
        )),
    }
}

/// Verify a config another node shows (§8.4): signed by one of this node's
/// operator keys, for a node of this cluster. Returns it parsed.
pub(super) fn peer_config(own: &Config, signed: &SignedConfig) -> Result<Config, ApiError> {
    verify(&own.cluster, signed)?;
    let cfg = parse(signed, None)?;
    if cfg.cluster.id != own.cluster.id {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            format!(
                "that config is for cluster {}, not {}",
                cfg.cluster.id, own.cluster.id
            ),
        ));
    }
    Ok(cfg)
}

/// Sealed: the config the node runs needs secrets it doesn't have, so
/// nothing that needs one runs (§8.4).
fn sealed(state: &NodeState) -> bool {
    match (&state.secrets, state.config.config()) {
        (Some(secrets), Some(cfg)) => !secrets.missing(&cfg).is_empty(),
        _ => false,
    }
}

/// On a node `machined` runs, the worker role needs the hardware for it, as
/// in maintenance mode (§2.3).
fn hardware(state: &NodeState, cfg: &Config) -> Option<String> {
    state.layout.as_ref()?;
    super::maintenance::preflight(cfg).err()
}

fn lacking(state: &NodeState, cfg: &Config) -> Option<String> {
    if sealed(state) {
        // It stays sealed until it has them, whatever its config.
        return None;
    }
    let missing = state.secrets.as_ref()?.missing(cfg);
    (!missing.is_empty()).then(|| {
        format!(
            "needs secrets this node doesn't have: {}; send them with `anastroctl cluster unseal`",
            missing.join(", ")
        )
    })
}

fn refusal(state: &NodeState, changes: &[Change], reboot: bool) -> Option<String> {
    let paths = |mode| {
        changes
            .iter()
            .filter(|c| c.mode == mode)
            .map(|c| c.path.as_str())
            .collect::<Vec<_>>()
            .join(", ")
    };
    let (immutable, reboot_paths) = (paths(Mode::Immutable), paths(Mode::Reboot));
    if !immutable.is_empty() {
        Some(format!("can't change on a running cluster: {immutable}"))
    } else if reboot_paths.is_empty() {
        None
    } else if !reboot {
        Some(format!(
            "takes effect only after a reboot: {reboot_paths}; apply with --reboot"
        ))
    } else if state.layout.is_none() {
        Some("machined doesn't manage this node, so it can't reboot it".into())
    } else {
        None
    }
}

/// Put each change into effect. Fields no service on this node reads yet are
/// only stored.
async fn take_effect(
    state: &NodeState,
    changes: &[Change],
    new: &Config,
) -> Result<Vec<String>, ApiError> {
    let mut actions = Vec::new();
    let old = state.config.config();
    let demoting_storage = old.as_ref().is_some_and(|old| storage_demotion(old, new));
    // Keep what the node renders in step, so a reboot runs this config.
    if let Some(layout) = &state.layout {
        // No old success may survive a role, credential, or store transition.
        std::fs::remove_file(layout.run_dir.join("readiness.json")).ok();
        let plan = super::services::plan(new, layout)
            .map_err(|e| ApiError::new(StatusCode::UNPROCESSABLE_ENTITY, format!("{e:#}")))?;
        let written = super::services::write(&plan.files).map_err(|e| {
            ApiError::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("rendering: {e:#}"),
            )
        })?;
        // The slices' caps and reservations take at a reload; the host agent
        // reads its settings at start, and its machines outlive a restart
        // (§2.3).
        if written.iter().any(|f| f.path.starts_with(&layout.unit_dir)) {
            run(Command::new("systemctl").arg("daemon-reload")).await?;
            actions.push("systemd: reloaded the slices' settings".into());
        }
        let hostagent = super::services::HOSTAGENT;
        if written.iter().any(|f| f.unit == Some(hostagent)) && active(hostagent).await {
            run(Command::new("systemctl").args(["restart", hostagent])).await?;
            actions.push(format!("restarted {hostagent}; its machines keep running"));
        }
        let before = state.services.iter().map(|(_, u)| u.as_str());
        let before: Vec<&str> = before.collect();
        let after: Vec<&str> = plan.services.iter().map(|(_, u)| u.as_str()).collect();
        for &unit in &after {
            if services::held(unit, layout) {
                continue;
            }
            if !before.contains(&unit) {
                services::reset_start_limit(unit).await;
                run(Command::new("systemctl").args(["start", "--no-block", unit])).await?;
                actions.push(format!("started {unit}"));
            } else if RESTARTED.contains(&unit)
                && written.iter().any(|f| f.unit == Some(unit))
                && active(unit).await
            {
                services::reset_start_limit(unit).await;
                run(Command::new("systemctl").args(["restart", "--no-block", unit])).await?;
                actions.push(format!("restarted {unit} with its new settings"));
            }
        }
        // Reverse start order. The gateway stops before Garage, so no request
        // can retain its copied systemd credentials while Garage is retired.
        for unit in dropped_services(&before, &after) {
            run(Command::new("systemctl").args(["stop", unit])).await?;
            actions.push(format!("stopped {unit}"));
        }
        if demoting_storage {
            let removed = services::remove_storage_runtime(layout).map_err(|e| {
                ApiError::new(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    format!("removing Garage runtime authority: {e:#}"),
                )
            })?;
            if removed.iter().any(|p| p.starts_with(&layout.unit_dir)) {
                run(Command::new("systemctl").arg("daemon-reload")).await?;
            }
            if let (Some(secrets), Some(old)) = (&state.secrets, state.config.config()) {
                let old = required_secrets(&old)
                    .into_iter()
                    .chain(optional_secrets(&old));
                let keep: std::collections::BTreeSet<_> = required_secrets(new)
                    .into_iter()
                    .chain(optional_secrets(new))
                    .collect();
                let obsolete: Vec<_> = old.filter(|path| !keep.contains(path)).collect();
                let forgotten = secrets.forget_all(&obsolete).await.map_err(|e| {
                    ApiError::new(
                        StatusCode::INTERNAL_SERVER_ERROR,
                        format!("forgetting obsolete Garage secrets: {e:#}"),
                    )
                })?;
                if !forgotten.is_empty() {
                    actions.push(format!(
                        "forgot obsolete Garage secrets: {}",
                        forgotten.join(", ")
                    ));
                }
            }
        }
        if before != after {
            // For the services it runs now (`anastroctl node services`).
            super::pg_upgrade::restart_machined();
        }
    }
    let units_changed = actions.iter().any(|a| {
        a.starts_with("started ") || a.starts_with("restarted ") || a.starts_with("stopped ")
    });
    let backups = |p: &str| {
        (p.starts_with("backup.") && !p.starts_with("backup.verify.")) || p.starts_with("storage.")
    };
    if changes.iter().any(|c| backups(&c.path))
        && let Some(b) = &state.backups
    {
        b.render(new).map_err(|e| {
            ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, format!("WAL-G: {e:#}"))
        })?;
        actions.push(match &new.backup.store {
            Some(store) if new.backup.enabled => format!(
                "WAL-G: backups on, to store {store}, base backups {} UTC",
                new.backup.policy.base_backup
            ),
            _ => "WAL-G: backups off".into(),
        });
    }
    if changes.iter().any(|c| c.path.starts_with("observability.")) {
        actions.push(match &new.observability.otlp_endpoint {
            Some(endpoint) => format!(
                "OTLP: metrics to {}/v1/metrics every 30 s",
                endpoint.trim_end_matches('/')
            ),
            None => "OTLP: export off".into(),
        });
    }
    for c in changes {
        match c.path.as_str() {
            p if backups(p) && state.backups.is_some() => {}
            p if p.starts_with("observability.") => {}
            p if p.starts_with("node.worker") && state.layout.is_some() => {}
            "cluster.operator_keys" => actions.push(
                "operator keys: the next config must be signed by one of the new ones".into(),
            ),
            p if p.starts_with("postgres.") && !super::services::controlplane(new) => {
                actions.push(format!("{p}: stored; a worker node runs no Postgres"))
            }
            "secrets.unseal" => actions.push(
                if super::secrets::at_rest(new) {
                    "secrets: kept sealed on the node, from the next convergence pass"
                } else {
                    "secrets: none kept at rest, from the next convergence pass; a reboot leaves the node sealed until a peer or the operator unseals it"
                }
                .into(),
            ),
            "postgres.synchronous" => actions.push(synchronous(&state.postgres, new).await?),
            "postgres.max_connections" => {
                max_connections(state, new.postgres.max_connections, &mut actions).await?
            }
            // A restarted service took it into effect, as said above.
            _ if units_changed => {}
            path => actions.push(format!("{path}: stored; nothing on this node uses it yet")),
        }
    }
    Ok(actions)
}

fn storage_demotion(old: &Config, new: &Config) -> bool {
    let storage = |cfg: &Config| {
        cfg.node
            .as_ref()
            .is_some_and(|node| node.roles.contains(&anastro_config::Role::Storage))
    };
    storage(old) && !storage(new)
}

/// Services an apply restarts when their rendered settings change, and stops
/// when the config drops them. Not Postgres, etcd or `dwfsd`, whose restarts
/// would cost the cluster its database or the machines their workspaces
/// (their changes take effect their own ways, or at a reboot), nor the relay,
/// which the reply may go out through. Garage and its gateway are included:
/// their credential files must not outlive a rotation or storage demotion.
const RESTARTED: [&str; 8] = [
    services::APID,
    services::SCHEDD,
    services::AGENTS,
    services::KEYD,
    services::SECRETD,
    services::OPD,
    services::GARAGE,
    services::OBJECTS,
];

fn dropped_services<'a>(before: &[&'a str], after: &[&str]) -> Vec<&'a str> {
    before
        .iter()
        .rev()
        .copied()
        .filter(|unit| !after.contains(unit) && RESTARTED.contains(unit))
        .collect()
}

async fn active(unit: &str) -> bool {
    Command::new("systemctl")
        .args(["is-active", "--quiet", unit])
        .status()
        .await
        .is_ok_and(|s| s.success())
}

async fn synchronous(pg: &Postgres, new: &Config) -> Result<String, ApiError> {
    let Postgres::Patroni { url, http } = pg else {
        return Ok("postgres.synchronous: a single Postgres has no replicas".into());
    };
    let replicas = new.cluster.control_plane.len().saturating_sub(1);
    patch_dcs(
        url,
        http,
        json!({
            "synchronous_mode": new.postgres.synchronous != SyncMode::Off,
            "synchronous_node_count": if new.postgres.synchronous == SyncMode::All { replicas } else { 1 },
        }),
    )
    .await?;
    Ok(format!(
        "Patroni: synchronous replication {}",
        match new.postgres.synchronous {
            SyncMode::Off => "off",
            SyncMode::Quorum => "on, one standby",
            SyncMode::All => "on, every standby",
        }
    ))
}

/// A restart-mode setting: replicas restart in place; the leader hands off
/// first, so the cluster keeps a primary throughout (§4.5). Across nodes,
/// `anastroctl cluster apply` goes one node at a time, leader last.
async fn max_connections(
    state: &NodeState,
    value: u32,
    actions: &mut Vec<String>,
) -> Result<(), ApiError> {
    match &state.postgres {
        Postgres::Single { unit } => {
            if state.layout.is_none() {
                return Err(ApiError::new(
                    StatusCode::CONFLICT,
                    "machined doesn't manage this node's services",
                ));
            }
            actions.push(format!("Postgres: max_connections = {value}"));
            run(Command::new("systemctl").args(["restart", unit])).await?;
            actions.push(format!("restarted {unit}"));
        }
        Postgres::Patroni { url, http } => {
            patch_dcs(
                url,
                http,
                json!({ "postgresql": { "parameters": { "max_connections": value } } }),
            )
            .await?;
            actions.push(format!("Patroni: max_connections = {value}"));
            restart_member(url, http, actions).await?;
        }
    }
    Ok(())
}

/// Restart this node's member if Patroni says a setting is waiting for it.
async fn restart_member(
    url: &str,
    http: &reqwest::Client,
    actions: &mut Vec<String>,
) -> Result<(), ApiError> {
    // Each member picks up new cluster settings on its next HA loop.
    let mut me = member(url, http).await?;
    for _ in 0..30 {
        if pending(&me) {
            break;
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
        me = member(url, http).await?;
    }
    let name = me["patroni"]["name"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    if !pending(&me) {
        actions.push(format!("Postgres on {name} already runs with it"));
        return Ok(());
    }
    if matches!(me["role"].as_str(), Some("primary" | "master")) {
        let to = postgres::switchover(url, http, &name, None).await?;
        actions.push(format!(
            "switched over from {name} to {}",
            to.as_deref().unwrap_or("a standby")
        ));
        // Demoting restarts Postgres, which usually takes the setting with it.
        wait_replicating(url, http, &name).await?;
        me = member(url, http).await?;
    }
    if pending(&me) {
        let resp = http
            .post(format!("{url}/restart"))
            .json(&json!({}))
            .send()
            .await
            .map_err(postgres::unavailable)?;
        if !resp.status().is_success() {
            let text = resp.text().await.unwrap_or_default();
            return Err(ApiError::new(
                StatusCode::CONFLICT,
                format!("Patroni: {}", text.trim()),
            ));
        }
        wait_replicating(url, http, &name).await?;
    }
    actions.push(format!("restarted Postgres on {name}"));
    Ok(())
}

fn pending(member: &Value) -> bool {
    member["pending_restart"].as_bool() == Some(true)
}

pub(super) async fn member(url: &str, http: &reqwest::Client) -> Result<Value, ApiError> {
    // `/patroni` answers 200 on every member, whatever its role.
    http.get(format!("{url}/patroni"))
        .send()
        .await
        .map_err(postgres::unavailable)?
        .json()
        .await
        .map_err(postgres::unavailable)
}

async fn wait_replicating(url: &str, http: &reqwest::Client, name: &str) -> Result<(), ApiError> {
    for _ in 0..120 {
        if let Ok(c) = postgres::cluster(url, http).await
            && postgres::members(&c).iter().any(|m| {
                m.name == name
                    && (m.state == "streaming" || (m.role == "leader" && m.state == "running"))
            })
        {
            return Ok(());
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    Err(ApiError::new(
        StatusCode::GATEWAY_TIMEOUT,
        format!("{name} isn't replicating 2 minutes after its restart"),
    ))
}

async fn patch_dcs(url: &str, http: &reqwest::Client, body: Value) -> Result<(), ApiError> {
    let resp = http
        .patch(format!("{url}/config"))
        .json(&body)
        .send()
        .await
        .map_err(postgres::unavailable)?;
    if resp.status().is_success() {
        return Ok(());
    }
    let text = resp.text().await.unwrap_or_default();
    Err(ApiError::new(
        StatusCode::CONFLICT,
        format!("Patroni: {}", text.trim()),
    ))
}

async fn run(cmd: &mut Command) -> Result<(), ApiError> {
    let name = cmd.as_std().get_program().to_string_lossy().into_owned();
    let out = cmd
        .output()
        .await
        .map_err(|e| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, format!("{name}: {e}")))?;
    if out.status.success() {
        return Ok(());
    }
    Err(ApiError::new(
        StatusCode::INTERNAL_SERVER_ERROR,
        format!("{name}: {}", String::from_utf8_lossy(&out.stderr).trim()),
    ))
}

fn change(c: &Change) -> ConfigChange {
    ConfigChange {
        path: c.path.clone(),
        mode: match c.mode {
            Mode::Live => ChangeMode::Live,
            Mode::Restart => ChangeMode::Restart,
            Mode::Reboot => ChangeMode::Reboot,
            Mode::Immutable => ChangeMode::Immutable,
        },
        old: c.old.clone(),
        new: c.new.clone(),
    }
}

pub(super) fn no_config() -> ApiError {
    ApiError::new(
        StatusCode::NOT_FOUND,
        "this node has no config: it was started without one",
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_configs_well_known_document_is_signed_by_its_own_operator_keys() {
        use anastro_iroh_transport::SecretKey;
        let (key, other) = (SecretKey::generate(), SecretKey::generate());
        let config: Config = toml::from_str(&format!(
            "[cluster]\nname = \"prod\"\nid = \"c_1\"\ncontrol_plane = [\"cp1\"]\noperator_keys = [\"{}\"]\n",
            key.public()
        ))
        .unwrap();
        let signed = |by: &SecretKey, cluster: &str, at: i64| {
            let document = serde_json::to_string(&anastro_api_types::WellKnown {
                ml_dsa_keys: Default::default(),
                cluster_id: cluster.into(),
                cluster_name: "prod".into(),
                nodes: Vec::new(),
                hooks_hostname: Some("hooks.example.com".into()),
                operator_keys: vec![by.public().to_string()],
                issued_at: 7,
            })
            .unwrap();
            let signature = by.sign(&anastro_config::apply::wellknown_message(at, &document));
            anastro_api_types::SignedWellKnown {
                pq: None,
                document,
                issued_at: at,
                signer: by.public().to_string(),
                signature: data_encoding::HEXLOWER.encode(&signature.to_bytes()),
            }
        };
        assert!(wellknown(&config, &signed(&key, "c_1", 7)).is_ok());
        assert!(wellknown(&config, &signed(&other, "c_1", 7)).is_err());
        assert!(wellknown(&config, &signed(&key, "c_2", 7)).is_err());
        assert!(wellknown(&config, &signed(&key, "c_1", 8)).is_err());
    }

    #[test]
    fn a_pinned_config_is_for_its_endpoint_only() {
        let mut signed = SignedConfig {
            pq: None,
            config: String::new(),
            issued_at: 0,
            signer: String::new(),
            signature: String::new(),
            endpoints: Default::default(),
            wellknown: None,
        };
        assert!(pinned(&signed, "cp1", Some("aa")).is_ok());
        signed.endpoints.insert("cp1".into(), "aa".into());
        assert!(pinned(&signed, "cp1", Some("aa")).is_ok());
        assert!(pinned(&signed, "cp1", None).is_ok());
        let e = pinned(&signed, "cp1", Some("bb")).unwrap_err();
        assert_eq!(
            e.detail.as_deref(),
            Some("this config is for cp1 at endpoint aa; this node is bb")
        );
        assert!(pinned(&signed, "cp2", Some("aa")).is_err());
    }

    #[test]
    fn storage_demotion_stops_gateway_before_garage() {
        let before = [services::HOSTAGENT, services::GARAGE, services::OBJECTS];
        let after = [services::HOSTAGENT];
        assert_eq!(
            dropped_services(&before, &after),
            [services::OBJECTS, services::GARAGE]
        );
    }
}
