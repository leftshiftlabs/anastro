//! Request and response types shared by the server and generated clients.

pub mod assistant;
pub mod boards;
pub mod credentials;
pub mod dwfs;
pub mod hardware;
pub mod inference;
pub mod integrations;
pub mod linear;
pub mod machines;
pub mod mcp;
pub mod orgs;
pub mod pull_requests;
pub mod redirect;
pub mod secrets;
pub mod storage;
pub mod threads;
pub mod triggers;

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use time::OffsetDateTime;
use utoipa::ToSchema;
use uuid::Uuid;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum HealthStatus {
    Ok,
    Degraded,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ComponentStatus {
    Ok,
    Down,
    Disabled,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct Health {
    pub status: HealthStatus,
    pub database: ComponentStatus,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct VersionInfo {
    pub version: String,
    pub git_sha: Option<String>,
    /// The OS release of the node that answered, if it runs an image.
    #[serde(default)]
    pub image_version: Option<String>,
    /// What the cluster's API offers its own clients (`anastroctl ui`, the
    /// apps): raised when they come to need something an older cluster
    /// lacks, so one can say so rather than fail later. A cluster that
    /// doesn't report it is older than the first ([`CLIENT_PROTOCOL`] 1).
    #[serde(default)]
    pub client_protocol: u32,
}

/// The client protocol this build's API serves, and its clients need.
/// 1: browser sessions bound to the local UI proxy's randomized origin.
pub const CLIENT_PROTOCOL: u32 = 1;

/// RFC 9457 problem details.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct Problem {
    #[serde(rename = "type", default = "about_blank")]
    pub type_: String,
    pub title: String,
    pub status: u16,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub instance: Option<String>,
}

fn about_blank() -> String {
    "about:blank".into()
}

/// The caller as the API sees it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum WhoAmI {
    Anonymous,
    User {
        /// The immutable ID from `[cluster]`, used to separate browser state
        /// belonging to different clusters.
        #[serde(skip_serializing_if = "Option::is_none")]
        cluster_id: Option<String>,
        id: Uuid,
        name: String,
        cluster_role: Option<String>,
        /// Endpoint ID of the device key this request came from, or
        /// `key:<endpoint ID>` for an API key (§18.4).
        device: String,
        /// Whether 1Password is on in this cluster (`[integrations.onepassword]`,
        /// §19.4); off, clients hide secrets.
        #[serde(default)]
        onepassword: bool,
    },
    /// A service account, by one of its tokens (§18.4).
    ServiceAccount {
        id: Uuid,
        name: String,
        org: Uuid,
        /// Set when it belongs to a project rather than the whole org.
        project: Option<Uuid>,
        /// Its org role, or its project role when it belongs to a project.
        role: String,
    },
    Node {
        name: String,
    },
    /// A thread's token (§18.6): the sidecar, acting for the thread's user.
    Thread {
        id: Uuid,
        project: Uuid,
        acting_as: Uuid,
    },
    /// An invite's or recovery link's key (§18.3): it only says what it's for
    /// and redeems itself, enrolling the caller's own device key.
    Enrollment {
        /// `invite` or `recovery`.
        purpose: String,
        /// The user it makes (an invite reserves the ID) or recovers.
        user: Uuid,
        /// A recovery link's user's name.
        user_name: Option<String>,
        /// An invite's email.
        email: Option<String>,
        org: Option<String>,
        role: Option<String>,
        project: Option<String>,
        project_role: Option<String>,
        #[serde(with = "time::serde::rfc3339")]
        expires_at: OffsetDateTime,
    },
}

/// What a device says about itself, to tell a phone from a laptop in the
/// device list. Unchecked: only as true as the device that sent it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(default)]
pub struct DeviceInfo {
    pub kind: Option<DeviceKind>,
    pub hostname: Option<String>,
    /// `macos`, `ios`, `linux`, `windows`, …
    pub os: Option<String>,
    /// e.g. `26.1`.
    pub os_version: Option<String>,
    /// The hardware model, e.g. `Mac16,8` or `iPhone17,1`.
    pub model: Option<String>,
    /// e.g. `aarch64`.
    pub arch: Option<String>,
    /// What runs on it with the key, e.g. `anastroctl 0.4.0` or `Anastro app 0.4.0`.
    pub client: Option<String>,
}

/// A phone's APNs device token, for its notifications (§15.7).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct PushToken {
    /// The token, hex, as the app was given it.
    pub token: String,
    /// APNs's sandbox issued it: a development-signed app.
    #[serde(default)]
    pub sandbox: bool,
}

/// What a test notification did on one of your phones.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct PushTestResult {
    pub endpoint_id: String,
    pub name: String,
    pub delivered: bool,
    /// Why APNs refused it, with its status: `BadDeviceToken (400)`.
    pub error: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum DeviceKind {
    Computer,
    Phone,
    Tablet,
}

/// A key enrolled outright as one of your devices: the phone a signed-in
/// browser shows a QR code to, with the key the browser made for it.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct EnrollDevice {
    pub endpoint_id: String,
    pub name: String,
    /// The device stops working after this many days. Default: never.
    pub expires_in_days: Option<u16>,
    /// A pairing key, for a phone's QR code: it works for ten minutes, and
    /// only to replace itself with the phone's own key (§15.7).
    #[serde(default)]
    pub pairing: bool,
    #[serde(default)]
    pub info: DeviceInfo,
}

/// The key to put in place of the one calling, by the same name: a phone's
/// own key for its pairing key, or a rotated one.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct ReplaceDevice {
    pub endpoint_id: String,
    /// What the new key's device says about itself. Default: the old key's.
    #[serde(default)]
    pub info: Option<DeviceInfo>,
}

/// Redeem the invite or recovery link calling: enroll `endpoint_id`, the
/// new device's own key, as its user's device. The link's key is spent.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct RedeemEnrollment {
    pub endpoint_id: String,
    /// How the device appears in the device list.
    pub name: String,
    #[serde(default)]
    pub info: DeviceInfo,
    /// An invite's new user's name. Default: the email.
    pub user_name: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct EnrolledDevice {
    pub device: Device,
    /// The control-plane nodes the device reaches over iroh, for its client
    /// file (§5.5).
    pub nodes: Vec<ClientNode>,
}

/// A node as a client file names it (§5.5).
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct ClientNode {
    pub name: String,
    pub node_id: String,
    /// Its `node.iroh.relay_url`, when this node's config knows it.
    pub relay: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct Device {
    pub endpoint_id: String,
    pub name: String,
    #[serde(with = "time::serde::rfc3339")]
    pub approved_at: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339::option")]
    pub expires_at: Option<OffsetDateTime>,
    #[serde(with = "time::serde::rfc3339::option")]
    pub revoked_at: Option<OffsetDateTime>,
    /// The device making this request.
    pub current: bool,
    #[serde(default)]
    pub info: DeviceInfo,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct NodeInfo {
    pub name: String,
    pub endpoint_id: String,
    #[serde(with = "time::serde::rfc3339")]
    pub registered_at: OffsetDateTime,
    /// The OS release it runs, from its last hardware report.
    #[serde(default)]
    pub image_version: Option<String>,
    /// The Anastro commit it runs, from its last hardware report.
    #[serde(default)]
    pub git_sha: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct NodeVersion {
    pub node: String,
    pub version: String,
    pub git_sha: Option<String>,
    /// Changes on every boot.
    pub boot_id: Option<String>,
    /// The OS image version this boot runs (`IMAGE_VERSION`).
    pub image_version: Option<String>,
    /// The boot reached `boot-complete.target`: a new version's boot is
    /// blessed only after it (§9.3).
    #[serde(default)]
    pub boot_complete: bool,
    /// The boot can no longer fall back to the previous slot on its own:
    /// `systemd-bless-boot` blessed it and, on a production image, the
    /// release floor records it (§9.3). Absent from releases before it.
    #[serde(default)]
    pub boot_blessed: Option<bool>,
    /// The node's CPU architecture, `x86_64` or `aarch64`: which build of a
    /// release it runs. Absent from releases before it.
    #[serde(default)]
    pub arch: Option<String>,
    /// The SHA-256 of the Secure Boot certificate the node's image trusts
    /// releases to be signed with, as a release's `ANASTRO-SECURITY.json`
    /// names it. Absent from releases before it and images without one.
    #[serde(default)]
    pub secure_boot_certificate_sha256: Option<String>,
    /// The SHA-256 of the PCR public key the node's image trusts releases'
    /// PCR policies to be signed with, as a release's `ANASTRO-SECURITY.json`
    /// names it. Absent from releases before it and images without one.
    #[serde(default)]
    pub pcr_public_key_sha256: Option<String>,
    /// The newest release the node runs or has blessed: it takes only newer
    /// ones. Absent from releases before it and images without one.
    #[serde(default)]
    pub release_floor: Option<ReleaseFloor>,
}

/// A release's place in the order nodes take releases in (§9.3).
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct ReleaseFloor {
    pub version: String,
    pub epoch: u64,
    pub generation: u64,
}

/// Move a node to another OS image version (§9.3).
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct UpgradeRequest {
    /// Where the release is: a directory holding `anastro_<version>.efi`,
    /// `anastro_<version>.store.raw`, `SHA256SUMS` and, unless `signature`
    /// is given, `SHA256SUMS.sig` (`anastroctl cluster release sign`). With
    /// `manifest`, only where the manifest came from.
    pub url: String,
    pub version: String,
    /// An operator key's signature: over the release's `SHA256SUMS`, sent
    /// instead of `SHA256SUMS.sig`, or with `manifest`, over the manifest.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signature: Option<ReleaseSignature>,
    /// A project release's `manifest.json`, exactly as published: where each
    /// file of the release is, with its SHA-256 and size. `signature` must
    /// sign it (`anastro-release-manifest/1\n<manifest>`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub manifest: Option<String>,
}

/// `SHA256SUMS.sig`: an operator key's signature over a release's
/// `SHA256SUMS` (§9.3). Nodes take releases signed by one of their
/// `cluster.operator_keys`.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct ReleaseSignature {
    /// The operator key's public half, hex.
    pub signer: String,
    /// Ed25519 over `anastro-release/1\n<SHA256SUMS>`, hex.
    pub signature: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pq: Option<PqSignature>,
}

/// The ML-DSA-65 half of a hybrid signature (§4.4), over the same message as
/// the Ed25519 signature beside it. Required from a key in
/// `cluster.ml_dsa_keys`; nodes from before it ignore it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct PqSignature {
    /// The signer's ML-DSA-65 public key, base64url; `cluster.ml_dsa_keys`
    /// pins its fingerprint.
    pub key: String,
    /// Base64url.
    pub signature: String,
}

impl PqSignature {
    pub fn parts(&self) -> (&str, &str) {
        (&self.key, &self.signature)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct UpgradeResult {
    pub node: String,
    pub from: Option<String>,
    pub to: String,
    pub actions: Vec<String>,
    /// The node is rebooting into the new version.
    pub rebooting: bool,
}

/// Make a node forget its cluster and reboot into maintenance mode (§9.4).
#[derive(Debug, Clone, Default, Serialize, Deserialize, ToSchema)]
pub struct ResetRequest {
    /// Also forget the node's key, so it comes back as a new endpoint, and
    /// make `/var` again on the next boot, with a new key sealed to the TPM:
    /// the node is as new.
    #[serde(default)]
    pub full: bool,
    /// Reset it even if the other etcd members wouldn't keep quorum without
    /// it, or its Postgres primary can't be handed off.
    #[serde(default)]
    pub force: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct ResetResult {
    pub node: String,
    /// The endpoint it comes back as, in maintenance mode; `None` after a full
    /// reset, which makes a new one (its ticket is on its console).
    pub endpoint_id: Option<String>,
    /// What the node did, in order.
    pub actions: Vec<String>,
    pub rebooting: bool,
}

/// The device that becomes the cluster's first admin (§18.3).
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct BootstrapAdmin {
    /// Its endpoint ID (`anastroctl account device id`).
    pub endpoint_id: String,
}

/// Which secrets a node's config needs (§8), and which it lacks.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct SecretsStatus {
    /// Missing some: nothing that needs one runs.
    pub sealed: bool,
    pub required: Vec<String>,
    pub missing: Vec<String>,
}

/// Secret values by path, e.g. `storage/backups/access_key_id`.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct SecretValues {
    pub values: BTreeMap<String, String>,
    /// Secrets the node should forget: none its config needs. After a KEK
    /// rekey, `secrets/kek_previous` (§8.3).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub remove: Vec<String>,
}

/// A node with no config yet (§3.4): enough to write its node file.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct MaintenanceInfo {
    pub endpoint_id: String,
    pub version: String,
    pub git_sha: Option<String>,
    pub hostname: String,
    pub disks: Vec<DiskInfo>,
    pub interfaces: Vec<InterfaceInfo>,
    /// Booted from the installer: a config is installed to its
    /// `node.install_disk`, which the node then boots from.
    pub installer: bool,
    /// `/dev/kvm` opens: the node can take the worker role (§2.3).
    #[serde(default)]
    pub kvm: bool,
    /// The node's memory, which a worker's `max_memory` is checked against.
    #[serde(default)]
    pub memory_bytes: u64,
}

/// What a node did with its first config.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct MaintenanceApplied {
    pub node: String,
    /// The disk the node installed itself to, from the installer.
    pub installed_to: Option<String>,
    pub rebooting: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct DiskInfo {
    /// `/dev/<name>`.
    pub name: String,
    /// Bytes.
    pub size: u64,
    pub model: Option<String>,
    pub serial: Option<String>,
    /// Stable names under `/dev/disk/by-id`, for `node.install_disk`.
    pub by_id: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct InterfaceInfo {
    pub name: String,
    pub mac: Option<String>,
    /// CIDR.
    pub addresses: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct NodeHealth {
    pub node: String,
    pub status: HealthStatus,
    /// Stable service or dependency reason codes that currently block readiness.
    pub failing: Vec<String>,
    /// What needs an operator, though the node is healthy (§10). Alerts about
    /// the whole cluster come from the Postgres primary.
    #[serde(default)]
    pub alerts: Vec<Alert>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct Alert {
    /// `BackupsDisabled`, `BaseBackupMissed`, `WalArchiveStalled`,
    /// `BackupVerifyFailed`, `PostgresNoPrimary`, `ReplicationLagHigh`,
    /// `EtcdQuorumAtRisk`, `KeyProviderUnavailable`,
    /// `SecretStoreUnavailable`, `TunnelDown`, `TunnelStopped`,
    /// `CertExpiringSoon`, `StoreUnreachable` or `GcStalled`.
    pub name: String,
    pub detail: String,
}

/// A systemd unit `machined` manages.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct ServiceInfo {
    /// What the node API calls it: `apid`, `postgres`, `etcd`, …
    pub name: String,
    pub unit: String,
    /// systemd's `ActiveState`: `active`, `inactive`, `failed`, `activating`, …
    pub active_state: String,
    pub sub_state: String,
    /// When it last entered `active`.
    #[serde(with = "time::serde::rfc3339::option")]
    pub since: Option<OffsetDateTime>,
    pub main_pid: Option<u32>,
}

/// One journal entry, sent as a `log` Server-Sent Event.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct LogEntry {
    #[serde(with = "time::serde::rfc3339")]
    pub time: OffsetDateTime,
    /// syslog priority: 0 (emergency) to 7 (debug).
    pub priority: Option<u8>,
    pub message: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum PostgresMode {
    /// One node, plain Postgres.
    Single,
    /// Patroni across the control plane (§6.1).
    Ha,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct PostgresMember {
    pub name: String,
    /// `leader`, `sync_standby` or `replica` (`primary` in single mode).
    pub role: String,
    /// `running`, `streaming`, `stopped`, …
    pub state: String,
    pub timeline: Option<u64>,
    /// Replication lag in bytes, for replicas.
    pub lag_bytes: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct PostgresStatus {
    pub mode: PostgresMode,
    pub members: Vec<PostgresMember>,
}

impl PostgresStatus {
    /// The member that verifies backups (§7.3): the first running replica by
    /// name, so the primary isn't loaded, else the primary.
    pub fn verifier(&self) -> Option<&str> {
        let mut replicas: Vec<_> = self
            .members
            .iter()
            .filter(|m| m.role != "leader" && m.role != "primary")
            .filter(|m| m.state == "streaming" || m.state == "running")
            .map(|m| m.name.as_str())
            .collect();
        replicas.sort();
        replicas.first().copied().or_else(|| {
            self.members
                .iter()
                .find(|m| m.role == "leader" || m.role == "primary")
                .map(|m| m.name.as_str())
        })
    }
}

/// A member of the control plane's etcd cluster (§2.1).
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct EtcdMember {
    /// The node's name; for a member that never started, the config's name
    /// for its address.
    pub name: String,
    /// etcd's member ID, in hex.
    pub id: String,
    pub peer_urls: Vec<String>,
    pub client_urls: Vec<String>,
    /// It has run, at least once: it published its client URLs.
    pub started: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct Switchover {
    /// The member to promote. Default: Patroni picks a healthy sync standby.
    pub target: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct SwitchoverResult {
    pub from: String,
    /// The new leader, once Patroni reports one.
    pub to: Option<String>,
}

/// A node's effective config (`anastro.toml` ⊕ `nodes/<name>.toml`), signed by an
/// operator key (§4.4).
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct SignedConfig {
    /// TOML.
    pub config: String,
    /// When it was signed, in seconds since the epoch. A node refuses configs
    /// issued before the one it runs.
    pub issued_at: i64,
    /// The operator key's public half, hex (one of `cluster.operator_keys`).
    pub signer: String,
    /// Ed25519 over `anastro-config/1\n<issued_at>\n<config>`, hex; with
    /// `endpoints`, over `anastro-config/2\n<issued_at>\n<name>=<id>\n…\n\n<config>`.
    pub signature: String,
    /// Nodes' endpoint IDs, as the operator's client knows them, signed with
    /// the config: this node's, which pins the config to its key, and the
    /// control-plane nodes', the peers it may ask for its secrets while it's
    /// sealed (§8.4). A control-plane node's names the worker nodes too,
    /// whose host agents it checks the proofs of (§2.3).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub endpoints: BTreeMap<String, String>,
    /// The cluster's public description, signed by an operator key, which a
    /// control-plane node serves at `/.well-known/anastro` on the tunnel's
    /// hooks hostname (§11.5).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wellknown: Option<SignedWellKnown>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pq: Option<PqSignature>,
}

/// What clients may learn about a cluster without being enrolled (§11.5):
/// how to reach its control plane, and which keys vouch for it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct WellKnown {
    pub cluster_id: String,
    pub cluster_name: String,
    pub nodes: Vec<WellKnownNode>,
    /// The tunnel's hooks hostname, where this document is served.
    pub hooks_hostname: Option<String>,
    /// `cluster.operator_keys`: a client following a key rotation trusts
    /// the next document signed by any of them.
    pub operator_keys: Vec<String>,
    /// `cluster.ml_dsa_keys` for the operator keys: a client requires the
    /// ML-DSA half from a key listed here.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub ml_dsa_keys: BTreeMap<String, String>,
    /// Seconds since the epoch. Clients refuse a document older than the
    /// last one they took.
    pub issued_at: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct WellKnownNode {
    pub name: String,
    pub endpoint_id: String,
    pub relay_url: Option<String>,
}

/// A [`WellKnown`] as JSON, and an operator key's Ed25519 signature over
/// `anastro-wellknown/1\n<issued_at>\n<document>`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct SignedWellKnown {
    pub document: String,
    pub issued_at: i64,
    /// The operator key's public half, hex.
    pub signer: String,
    /// Hex.
    pub signature: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pq: Option<PqSignature>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct ActiveConfig {
    /// TOML.
    pub config: String,
    /// When it was signed; absent for the config the node's image was built with.
    pub issued_at: Option<i64>,
    pub signer: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ChangeMode {
    /// Applied in place, no disruption.
    Live,
    /// Restarts a service; across nodes, one at a time.
    Restart,
    /// Takes effect only after a reboot.
    Reboot,
    /// Can't change on a running cluster.
    Immutable,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct ConfigChange {
    /// Dotted path, e.g. `postgres.max_connections`.
    pub path: String,
    pub mode: ChangeMode,
    /// TOML values; absent when unset.
    pub old: Option<String>,
    pub new: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct ConfigPlan {
    pub node: String,
    pub changes: Vec<ConfigChange>,
    /// Why applying it would be refused, if it would.
    pub refused: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct ConfigApplied {
    pub node: String,
    pub changes: Vec<ConfigChange>,
    /// What the node did, in order.
    pub actions: Vec<String>,
    /// The node is rebooting into the config (`reboot`).
    #[serde(default)]
    pub rebooting: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct BackupStatus {
    pub node: String,
    /// `backup.enabled` in the node's config.
    pub enabled: bool,
    /// `backup.store`.
    pub store: Option<String>,
    /// Whether this node runs the Postgres primary, the only one that archives
    /// and takes base backups.
    pub primary: bool,
    /// Oldest first.
    pub backups: Vec<BaseBackup>,
    /// This node's WAL archiving, from `pg_stat_archiver`.
    pub archiver: Option<WalArchiver>,
    /// Whether the store holds base backups of another database than this
    /// node's (a new cluster's, before it restores), which takes none (§7.2).
    /// Unknown when Postgres doesn't answer.
    #[serde(default)]
    pub other_database: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct BaseBackup {
    pub name: String,
    #[serde(with = "time::serde::rfc3339::option")]
    pub finished: Option<OffsetDateTime>,
    /// Bytes stored, after compression and encryption.
    pub compressed_size: Option<u64>,
    pub uncompressed_size: Option<u64>,
}

/// The newest base backup, restored with the WAL archived after it into a
/// scratch instance, and checked against the live database (§7.3).
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct BackupVerification {
    pub node: String,
    /// The base backup restored, once the store lists one.
    pub backup: Option<String>,
    /// Every check passed.
    pub ok: bool,
    /// The last transaction the restore replayed.
    #[serde(with = "time::serde::rfc3339::option")]
    pub restored_to: Option<OffsetDateTime>,
    pub checks: Vec<VerifyCheck>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct VerifyCheck {
    /// `restore`, `amcheck`, `rows` or `events`.
    pub name: String,
    pub ok: bool,
    pub detail: String,
}

/// Where a Postgres major upgrade is (§6.5).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum PgUpgradePhase {
    /// Green follows blue; writes go to blue.
    Replicating,
    /// Writes go to green; blue follows it, for a rollback.
    CutOver,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct PgUpgradeRequest {
    /// The major to upgrade to.
    pub to: u32,
    /// In a Patroni cluster, the attempt the other nodes join, as the first
    /// node's `start` returned it. Without it, this node starts one: green's
    /// leader.
    #[serde(default)]
    pub attempt: Option<String>,
}

/// What would stop a major upgrade.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct PgUpgradePlan {
    pub from: u32,
    pub to: u32,
    /// Every check passed.
    pub ok: bool,
    pub checks: Vec<VerifyCheck>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct PgUpgradeStatus {
    /// The major writes go to.
    pub active: u32,
    pub from: Option<u32>,
    pub to: Option<u32>,
    pub phase: Option<PgUpgradePhase>,
    #[serde(with = "time::serde::rfc3339::option")]
    pub started_at: Option<OffsetDateTime>,
    #[serde(with = "time::serde::rfc3339::option")]
    pub cut_over_at: Option<OffsetDateTime>,
    /// Tables the following instance subscribes to, and those it has copied.
    pub tables: u64,
    pub tables_ready: u64,
    /// How far the following instance is behind, in WAL bytes.
    pub lag_bytes: Option<i64>,
    /// Tables whose row counts differ between the two.
    pub differing: Vec<String>,
    /// The upgrade under way (`pg<major>-<started>`): green's WAL-G prefix,
    /// and in a Patroni cluster its scope and data directory.
    #[serde(default)]
    pub attempt: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct PgUpgradeCutover {
    pub from: u32,
    pub to: u32,
    /// The last LSN written before the switch.
    pub lsn: String,
    /// How long writes paused.
    pub pause_ms: u64,
}

/// One node's part of a Patroni cluster's cutover or rollback (§6.5), in the
/// order `anastroctl` runs them: `pause` on every node, the cutover itself on
/// one, `move` on every node, `open` on one, `resume` on every node, then
/// (after a cutover) `follow` on one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum PgUpgradeStep {
    /// Pause `apid`'s writes and hold its reads, until `resume` (or a minute).
    Pause,
    /// Restart both Patroni instances swapped: the major writes go to on
    /// 5432, the other on 5433.
    Move,
    /// The major writes go to takes them, once it leads again; after a
    /// cutover, from a slot that keeps them for the old major.
    Open,
    /// Repoint `apid` at the cluster and resume its writes.
    Resume,
    /// After a cutover: the old major follows the new one, for a rollback.
    Follow,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct PgUpgradeStepRequest {
    pub step: PgUpgradeStep,
    /// The major writes go to once the cutover or rollback is done.
    pub to: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct PgUpgradeStepResult {
    pub node: String,
    /// What the node did, in order.
    pub actions: Vec<String>,
}

/// Replace this node's database with one restored from the backups store (§7.4).
#[derive(Debug, Clone, Default, Serialize, Deserialize, ToSchema)]
pub struct RestoreRequest {
    /// Recover to this moment; without it, to the end of the archived WAL.
    #[serde(default, with = "time::serde::rfc3339::option")]
    pub target_time: Option<OffsetDateTime>,
}

/// A step of restoring a Patroni cluster, on one node.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct RestoreStep {
    pub node: String,
    /// The cluster runs Patroni: every node is held while one restores.
    pub ha: bool,
    /// What the node did, in order.
    pub actions: Vec<String>,
}

/// Let a held node run Patroni again.
#[derive(Debug, Clone, Default, Serialize, Deserialize, ToSchema)]
pub struct RestoreRelease {
    /// The restore failed: put the node's previous database back, rather
    /// than copying the restored one from the new leader.
    #[serde(default)]
    pub abort: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct RestoreResult {
    pub node: String,
    /// The base backup it started from.
    pub backup: String,
    #[serde(with = "time::serde::rfc3339::option")]
    pub target_time: Option<OffsetDateTime>,
    /// The timeline the restored database writes on: the archive's next.
    pub timeline: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct WalArchiver {
    pub last_archived_wal: Option<String>,
    #[serde(with = "time::serde::rfc3339::option")]
    pub last_archived_time: Option<OffsetDateTime>,
    pub failed_count: i64,
    pub last_failed_wal: Option<String>,
    #[serde(with = "time::serde::rfc3339::option")]
    pub last_failed_time: Option<OffsetDateTime>,
}
