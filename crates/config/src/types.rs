use std::collections::BTreeMap;
use std::fmt;

use schemars::JsonSchema;
use serde::{Deserialize, Deserializer, Serialize};

/// A reference to a value in the cluster secret store: `"secret:<path>"`.
/// Literal values are rejected at parse time.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(into = "String")]
pub struct SecretRef(String);

impl JsonSchema for SecretRef {
    fn schema_name() -> std::borrow::Cow<'static, str> {
        "SecretRef".into()
    }

    fn json_schema(_: &mut schemars::SchemaGenerator) -> schemars::Schema {
        schemars::json_schema!({
            "type": "string",
            "pattern": "^secret:[a-z0-9_-]+(/[a-z0-9_-]+)*$",
            "description": "Reference to a cluster secret, e.g. \"secret:storage/backups/access_key_id\""
        })
    }
}

impl SecretRef {
    pub fn path(&self) -> &str {
        &self.0
    }
}

impl From<SecretRef> for String {
    fn from(s: SecretRef) -> String {
        format!("secret:{}", s.0)
    }
}

impl fmt::Display for SecretRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "secret:{}", self.0)
    }
}

impl std::str::FromStr for SecretRef {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let path = s.strip_prefix("secret:").ok_or_else(|| {
            "secret fields take a reference like \"secret:<path>\", not a literal value".to_string()
        })?;
        let valid = !path.is_empty()
            && path.split('/').all(|seg| {
                !seg.is_empty()
                    && seg.chars().all(|c| {
                        c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-'
                    })
            });
        if !valid {
            return Err(format!("invalid secret path {path:?}"));
        }
        Ok(SecretRef(path.to_string()))
    }
}

impl<'de> Deserialize<'de> for SecretRef {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        String::deserialize(d)?
            .parse()
            .map_err(serde::de::Error::custom)
    }
}

/// Effective configuration: `anastro.toml` merged with `nodes/<name>.toml`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub cluster: Cluster,
    #[serde(default)]
    pub cloudflare: Cloudflare,
    #[serde(default)]
    pub iroh: Iroh,
    #[serde(default)]
    pub network: Network,
    #[serde(default)]
    pub postgres: Postgres,
    #[serde(default)]
    pub storage: BTreeMap<String, Store>,
    /// Every node with the `storage` role. Filled in from the node files when
    /// rendering a node's config, like `network.private.members`: Garage's
    /// nodes find each other, and every node that uses a `garage` store finds
    /// its gateways, through them (§12.5).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub storage_nodes: BTreeMap<String, StorageNode>,
    #[serde(default)]
    pub backup: Backup,
    #[serde(default)]
    pub filesystem: Filesystem,
    #[serde(default)]
    pub pidurable: PiDurable,
    #[serde(default)]
    pub threads: Threads,
    #[serde(default)]
    pub machines: Machines,
    #[serde(default)]
    pub inference: Inference,
    #[serde(default)]
    pub ui: Ui,
    #[serde(default)]
    pub auth: Auth,
    #[serde(default)]
    pub integrations: Integrations,
    #[serde(default)]
    pub push: Push,
    #[serde(default)]
    pub git: Git,
    #[serde(default)]
    pub secrets: Secrets,
    #[serde(default)]
    pub observability: Observability,
    #[serde(default)]
    pub upgrade: Upgrade,
    /// Present only in node files / effective node config.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub node: Option<Node>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Cluster {
    pub name: String,
    pub id: String,
    pub control_plane: Vec<String>,
    /// Public keys (hex, as `anastroctl cluster key operator` prints them) whose
    /// signatures nodes accept on new configs (§4.4). Checked against the config a
    /// node runs, so a config can rotate them.
    #[serde(default)]
    pub operator_keys: Vec<String>,
    /// Public keys CI applies configs with (§4.4): nodes accept a config one
    /// signs only if it changes nothing outside the built-in deploy
    /// allowlist (`apply::deploy_may_change`). They can't change these lists.
    #[serde(default)]
    pub deploy_keys: Vec<String>,
    /// Public keys that may read nodes' running configs and status, for
    /// plans on pull requests (§4.4). They can't sign anything.
    #[serde(default)]
    pub plan_keys: Vec<String>,
    /// The ML-DSA-65 key of each operator and deploy key that has one, by its
    /// fingerprint (`anastroctl cluster key operator --ml-dsa`), keyed by the
    /// Ed25519 key it goes with. A key listed here signs hybrid (§4.4): nodes
    /// take its configs and releases only with both signatures.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub ml_dsa_keys: BTreeMap<String, String>,
    /// `hybrid` (the default): once `ml_dsa_keys` pins any key, every
    /// operator and deploy key must be pinned there, and their signatures and
    /// sessions need the ML-DSA-65 half as well as the Ed25519 one (§4.4). A
    /// cluster with no pins yet stays Ed25519 until a config adds them.
    /// `ed25519` lets some keys go unpinned.
    #[serde(default, skip_serializing_if = "Signatures::is_hybrid")]
    pub signatures: Signatures,
}

/// [`Cluster::signatures`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Signatures {
    /// Ed25519; ML-DSA too for keys in `ml_dsa_keys`.
    Ed25519,
    /// Ed25519 and ML-DSA-65, both required of every operator and deploy
    /// key once any is pinned.
    #[default]
    Hybrid,
}

impl Signatures {
    pub fn is_hybrid(&self) -> bool {
        *self == Signatures::Hybrid
    }
}

impl Cluster {
    /// How signatures by this cluster's operator and deploy keys are checked.
    pub fn ml_dsa(&self) -> crate::MlDsaPolicy<'_> {
        crate::MlDsaPolicy {
            keys: Some(&self.ml_dsa_keys),
            required: self.hybrid(),
        }
    }

    /// Whether every operator and deploy key must sign with ML-DSA too:
    /// `signatures = "hybrid"` and at least one key pinned. Without a pin, a
    /// cluster from before `ml_dsa_keys` could never apply the config that
    /// adds them.
    pub fn hybrid(&self) -> bool {
        self.signatures == Signatures::Hybrid && !self.ml_dsa_keys.is_empty()
    }

    /// [`Cluster::ml_dsa`], owned.
    pub fn ml_dsa_pins(&self) -> crate::MlDsaPins {
        crate::MlDsaPins {
            keys: self.ml_dsa_keys.clone(),
            required: self.hybrid(),
        }
    }
}

/// Cloudflare Tunnel (§11.5): a locally managed tunnel whose ingress
/// `machined` renders, so it carries only the hooks hostname and each
/// control-plane node's relay hostname, never the API or the UI.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Cloudflare {
    #[serde(default)]
    pub enabled: bool,
    /// The tunnel's UUID, as `cloudflared tunnel create` prints it.
    pub tunnel_id: Option<String>,
    /// The tunnel's credentials JSON (`~/.cloudflared/<tunnel_id>.json`).
    pub credentials: Option<SecretRef>,
    /// Where GitHub's webhooks, redirects and `/.well-known/anastro` are
    /// served, e.g. `hooks.example.com`.
    pub hooks_hostname: Option<String>,
    /// Stop `cloudflared` on a node whose hooks listener fails `/healthz`.
    #[serde(default = "yes")]
    pub healthz_watchdog: bool,
}

impl Default for Cloudflare {
    fn default() -> Self {
        Self {
            enabled: false,
            tunnel_id: None,
            credentials: None,
            hooks_hostname: None,
            healthz_watchdog: true,
        }
    }
}

impl Cloudflare {
    /// `https://<hooks_hostname>`, when the tunnel is on.
    pub fn public_url(&self) -> Option<String> {
        self.hooks_hostname
            .as_deref()
            .filter(|_| self.enabled)
            .map(|h| format!("https://{h}"))
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Iroh {
    /// Extra relays not run by control-plane nodes, e.g. fallback hosts with
    /// `roles = ["relay"]` (§11.3).
    #[serde(default)]
    pub relays: Vec<String>,
    /// Every control-plane node runs `anastrod relay`, reachable at its
    /// `node.iroh.relay_url` (§11.3).
    #[serde(default)]
    pub run_relay: bool,
    /// Each control-plane node's `node.iroh.relay_url`. Filled in from the
    /// node files when rendering a node's config, like
    /// `network.private.members`: a worker's host agent reaches the control
    /// plane through them (§11.4).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub control_plane_relays: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Network {
    pub private: Option<PrivateNetwork>,
    #[serde(default)]
    pub wireguard: Wireguard,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PrivateNetwork {
    pub cidr: String,
    /// Each control-plane node's private address. Filled in from the node files
    /// when rendering a node's config: a node receives only its own config, but
    /// etcd, Patroni and `apid` need to reach every member.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub members: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Wireguard {
    #[serde(default)]
    pub enabled: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Postgres {
    #[serde(default)]
    pub mode: PostgresMode,
    #[serde(default)]
    pub synchronous: SyncMode,
    #[serde(default = "default_max_connections")]
    pub max_connections: u32,
    #[serde(default = "auto")]
    pub memory: String,
    #[serde(default)]
    pub extensions: Vec<String>,
    #[serde(default)]
    pub upgrade: PostgresUpgrade,
    #[serde(default)]
    #[schemars(with = "BTreeMap<String, serde_json::Value>")]
    pub settings: BTreeMap<String, toml::Value>,
}

impl Default for Postgres {
    fn default() -> Self {
        Self {
            mode: PostgresMode::default(),
            synchronous: SyncMode::default(),
            max_connections: default_max_connections(),
            memory: auto(),
            extensions: Vec::new(),
            upgrade: PostgresUpgrade::default(),
            settings: BTreeMap::new(),
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum PostgresMode {
    Single,
    Ha,
    #[default]
    Auto,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum SyncMode {
    Off,
    #[default]
    Quorum,
    All,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PostgresUpgrade {
    pub max_write_pause: String,
    pub rollback_window: String,
    pub auto_cutover: bool,
}

impl PostgresUpgrade {
    /// How long a rollback stays possible after a cutover; then the upgrade
    /// finishes on its own (§6.5).
    pub fn rollback_window(&self) -> Option<std::time::Duration> {
        humantime::parse_duration(&self.rollback_window).ok()
    }
}

impl Default for PostgresUpgrade {
    fn default() -> Self {
        Self {
            max_write_pause: "5s".into(),
            rollback_window: "24h".into(),
            auto_cutover: false,
        }
    }
}

/// A node with the `storage` role, as other nodes see it (§12.5).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct StorageNode {
    /// Its private address, the first of its first interface's.
    pub address: Option<String>,
    /// Its `node.iroh.relay_url`.
    pub relay_url: Option<String>,
    /// Its `node.storage.zone`, default its name.
    pub zone: String,
}

/// A named object store (§12.1), referenced by `backup.store`,
/// `filesystem.store` and `pidurable.payload_store`.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Store {
    pub provider: StoreProvider,
    /// `r2`: the Cloudflare account the bucket is in.
    pub account_id: Option<String>,
    /// `r2`, `s3`.
    pub bucket: Option<String>,
    /// `r2`, `s3`: every object goes under it, e.g. `pg/`. Ends with `/`.
    pub prefix: Option<String>,
    /// `s3`: the service endpoint, e.g. `https://s3.us-east-1.amazonaws.com`
    /// (default: AWS's for `region`).
    pub endpoint: Option<String>,
    /// `s3`: the bucket's region (default `us-east-1`).
    pub region: Option<String>,
    /// `s3`: address the bucket in the path (`<endpoint>/<bucket>/…`) rather
    /// than the host name. Default true, which Garage, SeaweedFS and MinIO
    /// need; AWS takes either.
    pub path_style: Option<bool>,
    /// `s3`: the role runners' read-only credentials are minted from, with
    /// STS `AssumeRole` and a session policy (§12.3). Required for the
    /// workspaces store.
    pub sts_role_arn: Option<String>,
    /// Directory for `provider = "local"`.
    pub path: Option<String>,
    pub access_key_id: Option<SecretRef>,
    pub secret_access_key: Option<SecretRef>,
    /// How runners' read-only credentials are minted (§12.3).
    pub temp_credentials: Option<TempCredentials>,
    /// `garage`: copies of every object, each in another storage node's zone
    /// (§12.5). Default 3.
    pub replication: Option<u8>,
    /// `garage`: stored bytes each organization may own. Default 100 GiB.
    pub org_quota_bytes: Option<u64>,
    /// Nothing writes to it: what `anastroctl cluster storage migrate` leaves of the
    /// store it copied from. No feature may use it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub read_only: bool,
}

impl Store {
    /// Address buckets in the path: always for R2, by default for S3.
    pub fn path_style(&self) -> bool {
        self.provider == StoreProvider::R2 || self.path_style.unwrap_or(true)
    }

    /// The S3 API endpoint, without a trailing `/`.
    pub fn s3_endpoint(&self) -> Option<String> {
        match self.provider {
            StoreProvider::R2 => Some(format!(
                "https://{}.r2.cloudflarestorage.com",
                self.account_id.as_deref()?
            )),
            StoreProvider::S3 => Some(match &self.endpoint {
                Some(e) => e.trim_end_matches('/').to_owned(),
                None => format!("https://s3.{}.amazonaws.com", self.region()),
            }),
            StoreProvider::Garage => Some(GARAGE_FORWARD_URL.into()),
            StoreProvider::Local => None,
        }
    }

    /// The SigV4 region: `auto` for R2.
    pub fn region(&self) -> &str {
        match self.provider {
            StoreProvider::R2 => "auto",
            StoreProvider::Garage => GARAGE_REGION,
            _ => self.region.as_deref().unwrap_or("us-east-1"),
        }
    }

    pub fn prefix(&self) -> &str {
        self.prefix.as_deref().unwrap_or("")
    }

    /// `garage`: how many copies Garage keeps.
    pub fn replication(&self) -> u8 {
        self.replication.unwrap_or(3)
    }

    /// `garage`: durable stored-byte limit for each organization.
    pub fn org_quota_bytes(&self) -> u64 {
        self.org_quota_bytes
            .unwrap_or(DEFAULT_GARAGE_ORG_QUOTA_BYTES)
    }

    /// `temp_credentials.max_ttl`, default one hour.
    pub fn max_temp_ttl(&self) -> std::time::Duration {
        self.temp_credentials
            .as_ref()
            .and_then(|t| humantime::parse_duration(&t.max_ttl).ok())
            .unwrap_or(std::time::Duration::from_secs(3600))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum StoreProvider {
    R2,
    S3,
    Local,
    /// Garage on the cluster's `storage` nodes, behind Anastro's gateway
    /// (§12.5).
    Garage,
}

/// Where every node that uses a `garage` store reaches it: the local
/// forwarder to the storage nodes' gateways (§12.5).
pub const GARAGE_FORWARD_URL: &str = "http://127.0.0.1:7448";

/// The SigV4 region of a `garage` store, at the gateway and at Garage.
pub const GARAGE_REGION: &str = "garage";

/// Default per-organization stored-byte limit for Garage-backed workspaces.
pub const DEFAULT_GARAGE_ORG_QUOTA_BYTES: u64 = 100 << 30;

/// A `garage` store's one bucket.
pub fn garage_bucket(store: &str) -> String {
    format!("anastro-{store}")
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TempCredentials {
    /// `r2`: a Cloudflare API token that may create R2 temporary access
    /// credentials for the bucket.
    pub api_token: Option<SecretRef>,
    /// The longest a runner's credentials last, however long its lease.
    #[serde(default = "default_max_ttl")]
    pub max_ttl: String,
}

fn default_max_ttl() -> String {
    "1h".into()
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Backup {
    #[serde(default)]
    pub enabled: bool,
    pub store: Option<String>,
    #[serde(default)]
    pub policy: BackupPolicy,
    #[serde(default)]
    pub verify: BackupVerify,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct BackupPolicy {
    pub base_backup: String,
    pub retain_full: u32,
    pub pitr_window: String,
    pub encryption_key: Option<SecretRef>,
}

impl Default for BackupPolicy {
    fn default() -> Self {
        Self {
            base_backup: "daily 03:15".into(),
            retain_full: 7,
            pitr_window: "7d".into(),
            encryption_key: None,
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct BackupVerify {
    #[serde(default)]
    pub enabled: bool,
    pub schedule: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Filesystem {
    #[serde(default)]
    pub enabled: bool,
    pub store: Option<String>,
    pub pack_size: Option<PackSize>,
    #[serde(default)]
    pub keys: FilesystemKeys,
    #[serde(default)]
    pub leases: Leases,
    #[serde(default)]
    pub gc: Gc,
    #[serde(default)]
    pub repack: Repack,
    #[serde(default)]
    pub peers: Peers,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PackSize {
    pub target: String,
    pub max: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct FilesystemKeys {
    #[serde(default)]
    pub provider: KeyProvider,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum KeyProvider {
    #[default]
    Builtin,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Leases {
    pub ttl: String,
    pub renew_every: String,
    pub pause_after: String,
}

impl Default for Leases {
    fn default() -> Self {
        Self {
            ttl: "60s".into(),
            renew_every: "15s".into(),
            pause_after: "30s".into(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Gc {
    pub schedule: String,
    pub grace: String,
    pub delete_after: String,
    pub orphan_retention: String,
}

impl Default for Gc {
    fn default() -> Self {
        Self {
            schedule: "daily 04:30".into(),
            grace: "24h".into(),
            delete_after: "7d".into(),
            orphan_retention: "30d".into(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Repack {
    pub min_live_ratio: f64,
    pub small_pack: Option<SmallPack>,
}

impl Default for Repack {
    fn default() -> Self {
        Self {
            min_live_ratio: 0.5,
            small_pack: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SmallPack {
    pub below: String,
    pub older_than: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Peers {
    pub enabled: bool,
    pub hedge_after: String,
}

impl Default for Peers {
    fn default() -> Self {
        Self {
            enabled: true,
            hedge_after: "50ms".into(),
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PiDurable {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub database: PiDatabase,
    pub dsn: Option<SecretRef>,
    pub inline_payload_max: Option<String>,
    pub payload_store: Option<String>,
    pub compacted_event_retention: Option<String>,
    pub rolled_back_retention: Option<String>,
    pub steer_grace: Option<String>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum PiDatabase {
    #[default]
    Builtin,
    External,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Threads {
    #[serde(default)]
    pub default_access: AccessMode,
    /// Archive a thread once everyone with it in their sidebar has had it
    /// settled this long (§14.13), which spins its machines down; `"off"`
    /// never does.
    #[serde(default = "archive_after_settled")]
    pub archive_after_settled: String,
}

fn archive_after_settled() -> String {
    "14d".into()
}

impl Default for Threads {
    fn default() -> Self {
        Self {
            default_access: AccessMode::default(),
            archive_after_settled: archive_after_settled(),
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum AccessMode {
    #[default]
    Supervised,
    Full,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Machines {
    /// Stop a running machine with no command, terminal or service activity
    /// for this long (§14.2). `schedd` reads it.
    pub idle_spin_down: String,
    pub destroy_after_archive: String,
    #[serde(default)]
    pub history: MachineHistory,
    #[serde(default)]
    pub drain: MachineDrain,
    #[serde(default)]
    pub nix: MachineNix,
    #[serde(default)]
    pub package_firewall: PackageFirewall,
}

impl Default for Machines {
    fn default() -> Self {
        Self {
            idle_spin_down: "15m".into(),
            destroy_after_archive: "7d".into(),
            history: MachineHistory::default(),
            drain: MachineDrain::default(),
            nix: MachineNix::default(),
            package_firewall: PackageFirewall::default(),
        }
    }
}

/// The package firewall (`docs/package-firewall.md`): on Linux workers,
/// machines' web connections go through each host's egress proxy, which
/// decrypts and checks those to the public npm, PyPI, crates.io, Go, RubyGems
/// and Maven Central registries. Versions
/// OSV reports as malware are left out of metadata and refused as downloads,
/// and versions newer than `cooldown` are left out of metadata. `enabled` is
/// the only way to turn it off: machines can't opt out.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct PackageFirewall {
    pub enabled: bool,
    /// Versions published less than this long ago are left out of
    /// metadata, so installs pick the release before. `0s`: no cooldown.
    pub cooldown: String,
    /// Package names the cooldown doesn't hold back. A trailing `*` matches
    /// any rest: `@myorg/*`.
    pub cooldown_exempt: Vec<String>,
    /// When OSV can't be reached: allow what can't be checked, and log it,
    /// rather than refuse it (`503`).
    pub fail_open: bool,
    pub upstream: PackageUpstreams,
}

impl Default for PackageFirewall {
    fn default() -> Self {
        Self {
            enabled: true,
            cooldown: "1d".into(),
            cooldown_exempt: Vec::new(),
            fail_open: false,
            upstream: PackageUpstreams::default(),
        }
    }
}

/// Where the firewall fetches from: the public registries, or a commercial
/// or self-hosted firewall in front of them (Socket, Endor, JFrog, Nexus,
/// ...). Each is an http(s) URL ending in `/`. The firewall's own checks
/// still run in front of it.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct PackageUpstreams {
    pub npm: String,
    /// The simple index (PEP 503).
    pub pypi: String,
    /// Where the index's files are.
    pub pypi_files: String,
    /// crates.io's sparse index.
    pub crates_index: String,
    /// Where crates.io's downloads are.
    pub crates: String,
    /// A Go module proxy.
    pub go: String,
    /// RubyGems' compact index and gems.
    pub rubygems: String,
    /// A Maven repository's root.
    pub maven: String,
}

impl Default for PackageUpstreams {
    fn default() -> Self {
        Self {
            npm: "https://registry.npmjs.org/".into(),
            pypi: "https://pypi.org/simple/".into(),
            pypi_files: "https://files.pythonhosted.org/".into(),
            crates_index: "https://index.crates.io/".into(),
            crates: "https://static.crates.io/".into(),
            go: "https://proxy.golang.org/".into(),
            rubygems: "https://rubygems.org/".into(),
            maven: "https://repo.maven.apache.org/maven2/".into(),
        }
    }
}

/// Where host agents fetch machines' Nix environments from (§14.2). Hosts
/// build nothing: an environment must be in one of these caches, signed by
/// one of these keys.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MachineNix {
    pub substituters: Vec<String>,
    pub trusted_public_keys: Vec<String>,
}

impl Default for MachineNix {
    fn default() -> Self {
        Self {
            substituters: vec!["https://cache.nixos.org".into()],
            trusted_public_keys: vec![
                "cache.nixos.org-1:6NCHdD59X431o0gWypbMrAURkbJ16ZPMQFGspcDShjY=".into(),
            ],
        }
    }
}

/// How a node that reboots is drained of its machines (§9.6).
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MachineDrain {
    /// Live moves at a time per draining host.
    pub parallel: u32,
    /// Longest a machine may be paused in a live move.
    pub max_pause: String,
    /// For the whole drain; the rollout halts after it.
    pub timeout: String,
    pub on_no_capacity: OnNoCapacity,
    /// After a rollout, even out hosts with live moves.
    pub rebalance: bool,
}

impl Default for MachineDrain {
    fn default() -> Self {
        Self {
            parallel: 2,
            max_pause: "1s".into(),
            timeout: "30m".into(),
            on_no_capacity: OnNoCapacity::Wait,
            rebalance: true,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum OnNoCapacity {
    /// Hold the drain until the machines fit elsewhere, up to `timeout`.
    #[default]
    Wait,
    /// Checkpoint and stop what doesn't fit.
    Stop,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MachineHistory {
    pub keep_last: u32,
    pub keep_age: String,
}

impl Default for MachineHistory {
    fn default() -> Self {
        Self {
            keep_last: 50,
            keep_age: "30d".into(),
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Inference {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub account_kinds: Vec<String>,
    #[serde(default)]
    pub token_ttl: BTreeMap<String, String>,
    #[serde(default)]
    pub policy: InferencePolicy,
}

/// The account kinds the gateway serves (§17.1).
pub const INFERENCE_KINDS: [&str; 5] = [
    "codex-oauth",
    "openai-api-key",
    "anthropic-api-key",
    "claude-code",
    "antigravity",
];

impl Inference {
    /// The longest personal gateway token (`token_ttl.personal_max`, 24 h).
    pub fn personal_max(&self) -> std::time::Duration {
        self.token_ttl
            .get("personal_max")
            .and_then(|v| humantime::parse_duration(v).ok())
            .unwrap_or(std::time::Duration::from_secs(24 * 3600))
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct InferencePolicy {
    #[serde(default)]
    pub on_limit: OnLimit,
    #[serde(default)]
    pub allow_machine_tokens: bool,
    #[serde(default)]
    pub default_daily_budget: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum OnLimit {
    #[default]
    Pause,
    Fallback,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Ui {
    pub enabled: bool,
}

impl Default for Ui {
    fn default() -> Self {
        Self { enabled: true }
    }
}

/// Credentials (§18.2, §18.9).
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Auth {
    /// The longest an API key may last (§18.4).
    #[serde(default = "default_api_key_max_ttl")]
    pub api_key_max_ttl: String,
}

fn default_api_key_max_ttl() -> String {
    "90d".into()
}

impl Default for Auth {
    fn default() -> Self {
        Self {
            api_key_max_ttl: default_api_key_max_ttl(),
        }
    }
}

impl Auth {
    pub fn api_key_max_ttl(&self) -> std::time::Duration {
        humantime::parse_duration(&self.api_key_max_ttl)
            .unwrap_or(std::time::Duration::from_secs(90 * 86400))
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Integrations {
    #[serde(default)]
    pub github: GithubIntegration,
    #[serde(default)]
    pub onepassword: OnePasswordIntegration,
    #[serde(default)]
    pub mcp: McpIntegration,
}

/// `[integrations.mcp]` (§19.9).
#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct McpIntegration {
    /// Let MCP servers, and the authorization servers they name, be at
    /// loopback, link-local, private and CGNAT addresses and the cluster's
    /// own networks, which `apid` otherwise refuses. For dev clusters.
    #[serde(default)]
    pub allow_private: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GithubIntegration {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub require_user_access: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct OnePasswordIntegration {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub connect_url: String,
    /// How long resolved values live: `machine`, for the machine's current
    /// start only (§19.8), the only choice.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache: Option<String>,
}

/// `[push]` (§15.7): notifications on people's phones.
#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Push {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub apns: Option<Apns>,
}

/// `[push.apns]`: the operator's own APNs key, for the iOS app signed with
/// their team and bundle ID. Without it phones get no notifications.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Apns {
    /// The Apple Developer team that signs the app (ten characters).
    pub team_id: String,
    /// The key's ID, as Certificates, Identifiers & Profiles → Keys shows it.
    pub key_id: String,
    /// The app's bundle ID, which pushes are addressed to.
    pub bundle_id: String,
    /// The key itself, the `.p8` file's contents.
    pub key: SecretRef,
}

/// `[git]` (§19.8).
#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Git {
    /// A git proxy on each host rejects pushes outside the branch prefix.
    #[serde(default)]
    pub enforce_branch_prefix: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Secrets {
    /// How a node gets its secrets back after a reboot (§8.4); none named
    /// means all of them.
    #[serde(default)]
    pub unseal: Vec<UnsealMethod>,
    #[serde(default)]
    pub recipients: Vec<String>,
    /// The cluster secret store (§8.2): each control-plane node with the KEK
    /// (`secrets/kek`) runs `secretd`, and `anastroctl cluster secret` reaches it.
    #[serde(default = "yes")]
    pub store: bool,
}

impl Secrets {
    pub fn unseals(&self, method: UnsealMethod) -> bool {
        self.unseal.is_empty() || self.unseal.contains(&method)
    }
}

impl Default for Secrets {
    fn default() -> Self {
        Self {
            unseal: Vec::new(),
            recipients: Vec::new(),
            store: true,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum UnsealMethod {
    /// The node keeps its secrets on `/var`, sealed to its TPM.
    Tpm2,
    /// The node asks its control-plane peers for them.
    Quorum,
    /// The operator sends them (`anastroctl cluster unseal`), which always works.
    Manual,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Observability {
    pub otlp_endpoint: Option<String>,
    #[serde(default)]
    pub otlp_headers: BTreeMap<String, SecretRef>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Upgrade {
    pub image: Option<String>,
    pub channel: Option<String>,
    #[serde(default)]
    pub auto: bool,
    pub window: Option<String>,
    #[serde(default)]
    pub download: ReleaseDownload,
}

/// Resource limits for downloading and staging an OS release.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct ReleaseDownload {
    /// Maximum bytes in one UKI or raw partition image.
    pub max_artifact_bytes: u64,
    /// Maximum bytes read across the manifest, signature, and all artifacts.
    pub max_release_bytes: u64,
    /// Maximum bytes in `SHA256SUMS`, its signature, or signed-image metadata.
    pub max_manifest_bytes: u64,
    /// Free space kept on the staging filesystem while downloading.
    pub min_free_bytes: u64,
    /// Maximum time to establish a connection.
    pub connect_timeout: String,
    /// Maximum time from a request until its response headers arrive.
    pub first_byte_timeout: String,
    /// Maximum time between reads from a response body.
    pub idle_timeout: String,
    /// Maximum time for the complete release download and verification.
    pub total_timeout: String,
    /// Maximum same-origin redirects per artifact.
    pub max_redirects: usize,
    /// Maximum artifact downloads in flight at once.
    pub max_concurrent: usize,
    /// Maximum response header count.
    pub max_headers: usize,
    /// Maximum combined response header bytes.
    pub max_header_bytes: usize,
}

impl Default for ReleaseDownload {
    fn default() -> Self {
        Self {
            max_artifact_bytes: 16 << 30,
            max_release_bytes: 32 << 30,
            max_manifest_bytes: 1 << 20,
            min_free_bytes: 1 << 30,
            connect_timeout: "10s".into(),
            first_byte_timeout: "30s".into(),
            idle_timeout: "30s".into(),
            total_timeout: "1h".into(),
            max_redirects: 3,
            max_concurrent: 2,
            max_headers: 64,
            max_header_bytes: 32 << 10,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Node {
    pub name: String,
    pub roles: Vec<Role>,
    pub install_disk: String,
    #[serde(default)]
    pub storage: NodeStorage,
    #[serde(default)]
    pub network: NodeNetwork,
    #[serde(default)]
    pub boot: NodeBoot,
    #[serde(default)]
    pub iroh: NodeIroh,
    pub worker: Option<NodeWorker>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct NodeIroh {
    /// This node's home relay: the only relay its endpoint registers with, so its
    /// address is static (node ID + this URL) and needs no discovery (§11.3).
    /// With `iroh.run_relay` it is this node's own relay; otherwise one of `iroh.relays`.
    pub relay_url: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    Controlplane,
    Worker,
    /// Runs Garage and the gateway for a `garage` workspaces store (§12.5).
    Storage,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct NodeStorage {
    pub postgres_disk: Option<String>,
    /// `storage` role: the disk Garage keeps its data and metadata on.
    /// Unset, a directory on `EPHEMERAL` (single-node clusters only).
    pub objects_disk: Option<String>,
    /// `storage` role: this node's failure domain; Garage keeps each copy of
    /// an object in a different zone. Default the node's name.
    pub zone: Option<String>,
    /// `storage` role: how much of `objects_disk` Garage may use, a share
    /// (`80%`) or an amount (`2TB`). Default 90%.
    pub capacity: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct NodeNetwork {
    #[serde(default)]
    pub interfaces: Vec<Interface>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Interface {
    #[serde(rename = "match")]
    pub match_: BTreeMap<String, String>,
    #[serde(default = "yes")]
    pub dhcp: bool,
    #[serde(default)]
    pub addresses: Vec<String>,
    pub gateway: Option<String>,
    #[serde(default)]
    pub dns: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct NodeBoot {
    #[serde(default = "yes")]
    pub secure_boot: bool,
}

impl Default for NodeBoot {
    fn default() -> Self {
        Self { secure_boot: true }
    }
}

#[cfg(test)]
mod node_boot_tests {
    use super::NodeBoot;

    #[test]
    fn secure_boot_is_required_by_default() {
        let boot: NodeBoot = toml::from_str("").unwrap();
        assert!(boot.secure_boot);
        let boot: NodeBoot = toml::from_str("secure_boot = false").unwrap();
        assert!(!boot.secure_boot);
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct NodeWorker {
    /// Worker capabilities, e.g. nested-virt or big-disk.
    #[serde(default)]
    pub capabilities: Vec<String>,
    /// Exclusive VFIO devices: gpu:<name> or usb:<name> to a PCI sysfs path.
    /// USB assigns an entire controller, never a host USB device node.
    #[serde(default)]
    pub devices: std::collections::BTreeMap<String, String>,
    pub max_cpu: Option<String>,
    pub max_memory: Option<String>,
    pub vm_disk: Option<String>,
    #[serde(default)]
    pub taints: Vec<String>,
    #[serde(default)]
    pub warm_pools: Vec<WarmPool>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WarmPool {
    pub env: String,
    pub count: u32,
}

fn yes() -> bool {
    true
}

fn auto() -> String {
    "auto".into()
}

fn default_max_connections() -> u32 {
    200
}
