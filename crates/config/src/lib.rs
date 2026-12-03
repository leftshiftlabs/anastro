//! `anastro.toml` / `nodes/<name>.toml` types, merging and validation (§4).

pub mod apply;
pub mod published;
pub mod release;
mod schedule;
mod secrets;
mod types;
mod validate;

use std::path::{Path, PathBuf};

use serde::Deserialize;

pub use schedule::Schedule;
pub use secrets::{
    DWFS_LEASE_SIGNING_KEY, DWFS_PREVIOUS_ROOT_KEY, DWFS_ROOT_KEY, GARAGE_CREDENTIAL_GENERATION,
    GARAGE_GATEWAY_KEY, GARAGE_KEY_OVERLAP_SECS, GARAGE_PREVIOUS_GATEWAY_KEY,
    GARAGE_PREVIOUS_GATEWAY_UNTIL, GARAGE_STORAGE_ONLY, INFERENCE, INFERENCE_KEK,
    INFERENCE_PREVIOUS_KEK, INTEGRATIONS_KEK, INTEGRATIONS_PREVIOUS_KEK, ONEPASSWORD_KEK,
    ONEPASSWORD_PREVIOUS_KEK, POSTGRES_HA, RECOVERY_KEY, RECOVERY_ML_DSA_KEY, RECOVERY_PUBLIC_KEY,
    SECRETS_KEK, SECRETS_PREVIOUS_KEK, garage_store, optional_secrets, postgres_ha,
    required_secrets, valid_secret_path, wanted_secrets,
};

/// Where `local` stores (§12.1) live: a directory the image lets Postgres write.
pub const LOCAL_STORE_ROOT: &str = "/var/lib/anastro-objects/";
/// Placeholder used by copyable config examples. It is deliberately not a key.
pub const OPERATOR_KEY_SENTINEL: &str = "GENERATE_WITH_ANASTROCTL_CLUSTER_KEY_OPERATOR";
/// Public operator keys whose private halves have been published with the source tree.
/// They must never grant access to a node.
pub const INSECURE_OPERATOR_KEYS: &[&str] = &[
    // Ed25519 public key derived from an all-zero 32-byte seed.
    "3b6a27bcceb6a42d62a3a8d02a6f0d73653215771de243a63ac048a18b59da29",
    // The former deterministic VM/development operator key.
    "f99e63e0e652e379aa0a3f117db9bf052340efaa532e9a93ff3046f75b23aa77",
];

/// Whether `key` is a published, test-only operator key.
pub fn insecure_operator_key(key: &str) -> bool {
    INSECURE_OPERATOR_KEYS
        .iter()
        .any(|known| known.eq_ignore_ascii_case(key))
}

pub use types::*;

/// Checks the ML-DSA-65 half of an operator or deploy key's hybrid signature
/// (§4.4), as the cluster's `ml_dsa_keys` and `signatures` say.
#[derive(Debug, Clone, Copy, Default)]
pub struct MlDsaPolicy<'a> {
    pub keys: Option<&'a std::collections::BTreeMap<String, String>>,
    /// Every signer must have an ML-DSA key.
    pub required: bool,
}

impl MlDsaPolicy<'_> {
    /// `signer`'s pinned ML-DSA key, if it has one.
    pub fn pin(&self, signer: &str) -> Option<&str> {
        self.keys?
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(signer))
            .map(|(_, v)| v.as_str())
    }

    /// That `pq` (the ML-DSA public key and signature, base64url) is
    /// `signer`'s valid ML-DSA half over `message`, when `signer` has a pinned
    /// key; without one, that the cluster doesn't require it.
    pub fn check(
        &self,
        signer: &str,
        pq: Option<(&str, &str)>,
        message: &[u8],
    ) -> Result<(), String> {
        let Some(pin) = self.pin(signer) else {
            return if self.required {
                Err(format!(
                    "{signer} has no ML-DSA key in cluster.ml_dsa_keys, and the cluster requires one (cluster.signatures is hybrid)"
                ))
            } else {
                Ok(())
            };
        };
        let pin: anastro_pqsig::Fingerprint = pin
            .parse()
            .map_err(|_| format!("cluster.ml_dsa_keys: {signer}'s fingerprint is malformed"))?;
        let (key, sig) = pq.ok_or_else(|| {
            format!(
                "{signer} signs with ML-DSA too (cluster.ml_dsa_keys), and this has only its Ed25519 signature; sign it with a newer anastroctl"
            )
        })?;
        let key = anastro_pqsig::PqPublic::from_base64(key).map_err(|e| e.to_string())?;
        let sig = anastro_pqsig::decode_signature(sig).map_err(|e| e.to_string())?;
        key.verify_pinned(&pin, message, &sig)
            .map_err(|_| "the ML-DSA signature doesn't match, or isn't by the pinned key".into())
    }
}

/// An owned [`MlDsaPolicy`]: what a node follows of its running config.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MlDsaPins {
    pub keys: std::collections::BTreeMap<String, String>,
    pub required: bool,
}

impl MlDsaPins {
    pub fn policy(&self) -> MlDsaPolicy<'_> {
        MlDsaPolicy {
            keys: Some(&self.keys),
            required: self.required,
        }
    }
}
pub use validate::{Issue, validate, validate_nodes};

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("reading {path}: {source}")]
    Io {
        path: PathBuf,
        source: std::io::Error,
    },
    #[error("parsing {path}: {source}")]
    Parse {
        path: PathBuf,
        source: Box<toml::de::Error>,
    },
    #[error("node file {0} not found")]
    NodeNotFound(PathBuf),
    #[error("{path}: {key} was removed: {why}; delete it")]
    Removed {
        path: PathBuf,
        key: &'static str,
        why: &'static str,
    },
}

/// Settings that no longer exist, and why, so an old repo's error says what
/// to do instead of only "unknown field".
const REMOVED: &[(&str, &str)] = &[
    ("auth.passkeys", BROWSER_SIGN_IN),
    ("auth.session_idle", BROWSER_SIGN_IN),
    ("auth.session_max", BROWSER_SIGN_IN),
    ("auth.step_up", BROWSER_SIGN_IN),
    ("auth.oidc", BROWSER_SIGN_IN),
    ("auth.cloudflare_access", BROWSER_SIGN_IN),
    ("auth.trusted_proxies", BROWSER_SIGN_IN),
    ("api.ui_hostname", BROWSER_SIGN_IN),
    (
        "auth.api_token_max_ttl",
        "API tokens became API keys (§18.4); set auth.api_key_max_ttl",
    ),
    ("api.public_hostname", HOOKS),
    ("cloudflare.tunnel_token", LOCAL_TUNNEL),
    ("cloudflare.routes", LOCAL_TUNNEL),
];

const HOOKS: &str = "the tunnel serves webhooks and redirects on `cloudflare.hooks_hostname`, and \
     never the API (§11.5)";
const LOCAL_TUNNEL: &str = "the tunnel is locally managed: give `cloudflare.tunnel_id` and its \
     `credentials`, and `machined` renders the ingress (§11.5)";

const BROWSER_SIGN_IN: &str = "browsers reach Anastro only through `anastroctl ui` or the apps, \
     signed in as the device (§18.2)";

/// A config repo: `anastro.toml` plus `nodes/*.toml`.
#[derive(Debug, Clone)]
pub struct Repo {
    pub root: PathBuf,
    pub cluster: toml::Table,
}

impl Repo {
    pub fn load(root: impl AsRef<Path>) -> Result<Self, Error> {
        let root = root.as_ref().to_path_buf();
        let cluster = read_table(&root.join("anastro.toml"))?;
        Ok(Self { root, cluster })
    }

    pub fn cluster_config(&self) -> Result<Config, Error> {
        parse(&self.root.join("anastro.toml"), self.cluster.clone())
    }

    pub fn node_names(&self) -> Result<Vec<String>, Error> {
        let dir = self.root.join("nodes");
        let entries = match std::fs::read_dir(&dir) {
            Ok(e) => e,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(source) => return Err(Error::Io { path: dir, source }),
        };
        let mut names: Vec<String> = entries
            .filter_map(Result::ok)
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|ext| ext == "toml"))
            .filter_map(|p| p.file_stem().map(|s| s.to_string_lossy().into_owned()))
            .collect();
        names.sort();
        Ok(names)
    }

    /// Effective node config: `anastro.toml` ⊕ `nodes/<name>.toml`, node file wins.
    pub fn node_config(&self, name: &str) -> Result<Config, Error> {
        let path = self.root.join("nodes").join(format!("{name}.toml"));
        if !path.exists() {
            return Err(Error::NodeNotFound(path));
        }
        let mut merged = self.cluster.clone();
        merge(&mut merged, read_table(&path)?);
        let members = self.members()?;
        if let Some(toml::Value::Table(private)) = merged
            .get_mut("network")
            .and_then(|n| n.as_table_mut())
            .and_then(|n| n.get_mut("private"))
            && !members.is_empty()
        {
            private.insert("members".into(), toml::Value::Table(members));
        }
        let storage = self.storage_nodes()?;
        if !storage.is_empty() {
            merged.insert("storage_nodes".into(), toml::Value::Table(storage));
        }
        let relays = self.control_plane_relays()?;
        if !relays.is_empty() {
            let iroh = merged
                .entry("iroh")
                .or_insert_with(|| toml::Value::Table(toml::Table::new()));
            if let Some(iroh) = iroh.as_table_mut() {
                iroh.insert("control_plane_relays".into(), toml::Value::Table(relays));
            }
        }
        parse(&path, merged)
    }

    /// Every node with the `storage` role, with its address, relay and zone.
    fn storage_nodes(&self) -> Result<toml::Table, Error> {
        let mut nodes = toml::Table::new();
        for name in self.node_names()? {
            let path = self.root.join("nodes").join(format!("{name}.toml"));
            let table = read_table(&path)?;
            let node = table.get("node");
            let storage = node
                .and_then(|n| n.get("roles"))
                .and_then(|r| r.as_array())
                .is_some_and(|r| r.iter().any(|r| r.as_str() == Some("storage")));
            if !storage {
                continue;
            }
            let mut entry = toml::Table::new();
            if let Some(addr) = first_address(&table) {
                entry.insert("address".into(), toml::Value::String(addr));
            }
            if let Some(url) = node
                .and_then(|n| n.get("iroh"))
                .and_then(|i| i.get("relay_url"))
                .and_then(|u| u.as_str())
            {
                entry.insert("relay_url".into(), toml::Value::String(url.into()));
            }
            let zone = node
                .and_then(|n| n.get("storage"))
                .and_then(|s| s.get("zone"))
                .and_then(|z| z.as_str())
                .unwrap_or(&name);
            entry.insert("zone".into(), toml::Value::String(zone.into()));
            nodes.insert(name, toml::Value::Table(entry));
        }
        Ok(nodes)
    }

    /// Control-plane nodes' `node.iroh.relay_url`s.
    fn control_plane_relays(&self) -> Result<toml::Table, Error> {
        let mut relays = toml::Table::new();
        for name in self.control_plane() {
            let path = self.root.join("nodes").join(format!("{name}.toml"));
            if !path.exists() {
                continue;
            }
            let url = read_table(&path)?
                .get("node")
                .and_then(|n| n.get("iroh"))
                .and_then(|i| i.get("relay_url"))
                .and_then(|u| u.as_str())
                .map(str::to_owned);
            if let Some(url) = url {
                relays.insert(name, toml::Value::String(url));
            }
        }
        Ok(relays)
    }

    fn control_plane(&self) -> Vec<String> {
        self.cluster
            .get("cluster")
            .and_then(|c| c.get("control_plane"))
            .and_then(|c| c.as_array())
            .into_iter()
            .flatten()
            .filter_map(|n| n.as_str().map(str::to_owned))
            .collect()
    }

    /// Control-plane nodes' private addresses: the first address of each one's
    /// first interface, without the prefix length.
    fn members(&self) -> Result<toml::Table, Error> {
        let cp = self
            .cluster
            .get("cluster")
            .and_then(|c| c.get("control_plane"))
            .and_then(|c| c.as_array())
            .cloned()
            .unwrap_or_default();
        let mut members = toml::Table::new();
        for name in cp.iter().filter_map(|n| n.as_str()) {
            let path = self.root.join("nodes").join(format!("{name}.toml"));
            if !path.exists() {
                continue;
            }
            if let Some(ip) = first_address(&read_table(&path)?) {
                members.insert(name.to_owned(), toml::Value::String(ip));
            }
        }
        Ok(members)
    }
}

/// A node file's first address of its first interface, without the prefix
/// length.
fn first_address(node_file: &toml::Table) -> Option<String> {
    let addr = node_file
        .get("node")?
        .get("network")?
        .get("interfaces")?
        .as_array()?
        .first()?
        .get("addresses")?
        .as_array()?
        .first()?
        .as_str()?;
    Some(addr.split('/').next().unwrap_or(addr).to_owned())
}

fn read_table(path: &Path) -> Result<toml::Table, Error> {
    let text = std::fs::read_to_string(path).map_err(|source| Error::Io {
        path: path.to_path_buf(),
        source,
    })?;
    text.parse().map_err(|e| Error::Parse {
        path: path.to_path_buf(),
        source: Box::new(e),
    })
}

fn parse(path: &Path, table: toml::Table) -> Result<Config, Error> {
    for (key, why) in REMOVED {
        let (section, field) = key.split_once('.').expect("section.field");
        if table
            .get(section)
            .and_then(toml::Value::as_table)
            .is_some_and(|t| t.contains_key(field))
        {
            return Err(Error::Removed {
                path: path.to_path_buf(),
                key,
                why,
            });
        }
    }
    Config::deserialize(table).map_err(|e| Error::Parse {
        path: path.to_path_buf(),
        source: Box::new(e),
    })
}

/// A config a node stored, or runs, signed by an earlier release: the
/// settings since removed (`REMOVED`, and the `[api]` table they emptied)
/// are dropped instead of refused, since the node, not the operator, wrote
/// them. Its signature is over the text, so checking it is unaffected. The
/// repo's own files still go through the strict `parse`.
pub fn from_stored(text: &str) -> Result<Config, toml::de::Error> {
    let mut table: toml::Table = toml::from_str(text)?;
    for (key, _) in REMOVED {
        let (section, field) = key.split_once('.').expect("section.field");
        if let Some(toml::Value::Table(t)) = table.get_mut(section) {
            t.remove(field);
        }
    }
    if table
        .get("api")
        .and_then(toml::Value::as_table)
        .is_some_and(toml::Table::is_empty)
    {
        table.remove("api");
    }
    Config::deserialize(table)
}

/// Deep-merge `over` into `base`; tables merge recursively, everything else replaces.
pub fn merge(base: &mut toml::Table, over: toml::Table) {
    for (k, v) in over {
        match (base.get_mut(&k), v) {
            (Some(toml::Value::Table(b)), toml::Value::Table(o)) => merge(b, o),
            (_, v) => {
                base.insert(k, v);
            }
        }
    }
}

/// JSON Schema for `anastro.toml`, for editor tooling.
pub fn json_schema() -> serde_json::Value {
    let mut schema =
        serde_json::to_value(schemars::schema_for!(Config)).expect("schema serializes");
    schema["title"] = "anastro.toml".into();
    schema
}

/// JSON Schema for `nodes/<name>.toml`. A node file is deep-merged onto
/// `anastro.toml` ([`merge`]), so it takes the same keys but needs none.
pub fn node_json_schema() -> serde_json::Value {
    fn unrequire(v: &mut serde_json::Value) {
        match v {
            serde_json::Value::Object(o) => {
                if o.get("required").is_some_and(|r| r.is_array()) {
                    o.remove("required");
                }
                o.values_mut().for_each(unrequire);
            }
            serde_json::Value::Array(a) => a.iter_mut().for_each(unrequire),
            _ => {}
        }
    }
    let mut schema = json_schema();
    unrequire(&mut schema);
    schema["title"] = "nodes/<name>.toml".into();
    schema
}
