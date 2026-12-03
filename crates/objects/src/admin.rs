//! Each storage node keeps its own part of Garage in step (§12.5), through
//! Garage's admin API: connected to the other storage nodes, its role in the
//! layout (its zone, and its capacity on the objects disk), and, once the
//! layout has nodes enough, the store's bucket and the key the gateway signs
//! with, allowed on it. Every node does all of it, so no one node has to be
//! up for another to join; what's already so is left alone.

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, bail};
use axum::extract::{Request, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::any;
use http_body_util::BodyExt;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use anastro_iroh_transport::{EndpointAddr, EndpointId, Peer, TransportAddr};

use crate::{Args, Upstream};

const GATEWAY_KEY_PREFIX: &str = "anastro-gateway";
/// Enough time to restart the gateways on the other storage nodes. The old
/// identity is removed after this even when a rollout stops halfway.
const KEY_OVERLAP: Duration = Duration::from_secs(anastro_config::GARAGE_KEY_OVERLAP_SECS);

#[derive(Clone, Debug, PartialEq, Eq)]
struct ManagedKey {
    id: String,
    generation: u64,
    activated_at: i64,
}

fn managed_name(generation: u64, activated_at: i64) -> String {
    format!("{GATEWAY_KEY_PREFIX}:v1:{generation}:{activated_at}")
}

fn managed_key(value: &Value) -> Option<ManagedKey> {
    let id = value["id"]
        .as_str()
        .or_else(|| value["accessKeyId"].as_str())?
        .to_owned();
    let name = value["name"].as_str()?;
    if name == GATEWAY_KEY_PREFIX {
        return Some(ManagedKey {
            id,
            generation: 0,
            activated_at: 0,
        });
    }
    let [prefix, version, generation, activated_at] = name.split(':').collect::<Vec<_>>()[..]
    else {
        return None;
    };
    if prefix != GATEWAY_KEY_PREFIX || version != "v1" {
        return None;
    }
    Some(ManagedKey {
        id,
        generation: generation.parse().ok()?,
        activated_at: activated_at.parse().ok()?,
    })
}

#[derive(clap::Args, Debug, Clone)]
pub struct LayoutArgs {
    /// The local Garage's admin API.
    #[arg(
        long,
        env = "ANASTRO_OBJECTS_GARAGE_ADMIN",
        default_value = "http://127.0.0.1:3903"
    )]
    pub garage_admin: String,
    /// This node's zone in Garage's layout. Unset, the node's name.
    #[arg(long, env = "ANASTRO_OBJECTS_ZONE")]
    pub zone: Option<String>,
    /// The node's name, its zone by default and its tag in the layout.
    #[arg(long, env = "ANASTRO_OBJECTS_NODE", default_value = "storage")]
    pub node: String,
    /// What of the data directory's filesystem Garage may use: a share
    /// (`90%`) or an amount (`500G`).
    #[arg(long, env = "ANASTRO_OBJECTS_CAPACITY", default_value = "90%")]
    pub capacity: String,
    /// Garage's data directory, whose filesystem `capacity` is of.
    #[arg(
        long,
        env = "ANASTRO_OBJECTS_DATA",
        default_value = "/var/lib/anastro-garage"
    )]
    pub data_dir: PathBuf,
    /// Signed storage identities and their iroh addresses, rendered by machined.
    #[arg(
        long,
        env = "ANASTRO_OBJECTS_STORAGE_NODES",
        default_value = "/run/anastro/storage-nodes"
    )]
    pub storage_nodes: PathBuf,
    /// The socket on which machined forwards authenticated reconciliation calls.
    #[arg(
        long,
        env = "ANASTRO_OBJECTS_ADMIN_SOCKET",
        default_value = "/run/anastro-objects/admin.sock"
    )]
    pub admin_socket: PathBuf,
    /// The socket through which machined dials storage peers as this node.
    #[arg(
        long,
        env = "ANASTRO_OBJECTS_ADMIN_DIAL_SOCKET",
        default_value = "/run/anastro/garage-admin-dial.sock"
    )]
    pub admin_dial_socket: PathBuf,
    /// Storage node names the applied layout must contain.
    #[arg(long, env = "ANASTRO_OBJECTS_EXPECTED_NODES", value_delimiter = ',')]
    pub expected_nodes: Vec<String>,
    /// Atomic status read by machined's readiness gate.
    #[arg(
        long,
        env = "ANASTRO_OBJECTS_READINESS",
        default_value = "/run/anastro-objects/readiness.json"
    )]
    pub readiness: PathBuf,
    /// Garage's RPC port on every storage node.
    #[arg(long, env = "ANASTRO_OBJECTS_RPC_PORT", default_value_t = 3901)]
    pub rpc_port: u16,
}

#[derive(Clone)]
pub struct Admin {
    args: LayoutArgs,
    token: String,
    bucket: String,
    key: Upstream,
    http: reqwest::Client,
}

impl Admin {
    pub fn new(args: &Args, key: &Upstream) -> anyhow::Result<Self> {
        validate_loopback_admin(&args.layout.garage_admin)?;
        Ok(Self {
            args: args.layout.clone(),
            token: crate::secret(&args.secrets, &args.store, "garage_admin_token")?,
            bucket: anastro_config::garage_bucket(&args.store),
            key: key.clone(),
            http: reqwest::Client::builder()
                .timeout(Duration::from_secs(10))
                .build()?,
        })
    }

    pub async fn run(self: Arc<Self>) {
        let mut done = false;
        self.report(false, "garage-starting");
        loop {
            let result = tokio::time::timeout(Duration::from_secs(10), self.pass()).await;
            match result {
                Err(_) => {
                    done = false;
                    self.report(false, "garage-probe-timeout");
                    tracing::warn!("garage readiness probe timed out");
                }
                Ok(Err(e)) => {
                    done = false;
                    self.report(false, e.code);
                    tracing::warn!(
                        reason = e.code,
                        error = format!("{:#}", e.error),
                        "keeping garage in step"
                    );
                }
                Ok(Ok(())) => {
                    if !done {
                        tracing::info!(bucket = %self.bucket, "garage is ready");
                    }
                    done = true;
                    self.report(true, "ok");
                }
            }
            let wait = if done { 30 } else { 5 };
            tokio::time::sleep(Duration::from_secs(wait)).await;
        }
    }

    fn report(&self, ready: bool, reason: &'static str) {
        #[derive(Serialize)]
        struct Report<'a> {
            version: u8,
            ready: bool,
            reason: &'a str,
            checked_at: i64,
        }
        let report = Report {
            version: 1,
            ready,
            reason,
            checked_at: time::OffsetDateTime::now_utc().unix_timestamp(),
        };
        let Some(dir) = self.args.readiness.parent() else {
            return;
        };
        if std::fs::create_dir_all(dir).is_err() {
            return;
        }
        let tmp = self.args.readiness.with_extension("tmp");
        if serde_json::to_vec(&report)
            .ok()
            .and_then(|v| std::fs::write(&tmp, v).ok())
            .is_some()
        {
            let _ = std::fs::rename(tmp, &self.args.readiness);
        }
    }

    async fn call(
        &self,
        base: &str,
        method: reqwest::Method,
        path: &str,
        body: Option<Value>,
    ) -> anyhow::Result<(reqwest::StatusCode, Value)> {
        let mut req = self
            .http
            .request(method, format!("{}{path}", base.trim_end_matches('/')))
            .bearer_auth(&self.token);
        if let Some(body) = body {
            req = req.json(&body);
        }
        let resp = req.send().await.with_context(|| format!("{base}{path}"))?;
        let status = resp.status();
        let text = resp.text().await.unwrap_or_default();
        let value = serde_json::from_str(&text).unwrap_or(Value::String(text));
        Ok((status, value))
    }

    async fn ok(
        &self,
        method: reqwest::Method,
        path: &str,
        body: Option<Value>,
    ) -> anyhow::Result<Value> {
        let (status, value) = self
            .call(&self.args.garage_admin, method, path, body)
            .await?;
        if !status.is_success() {
            bail!("{path}: {status}: {value}");
        }
        Ok(value)
    }

    /// The local Garage node ID. The bearer goes only to the loopback API.
    async fn local_node_id(&self) -> anyhow::Result<String> {
        let (status, v) = self
            .call(
                &self.args.garage_admin,
                reqwest::Method::GET,
                "/v2/GetNodeInfo?node=self",
                None,
            )
            .await?;
        if !status.is_success() {
            bail!("GetNodeInfo: {status}: {v}");
        }
        let id = v["success"]
            .as_object()
            .and_then(|m| m.values().next())
            .and_then(|n| n["nodeId"].as_str())
            .map(str::to_owned)
            .context("GetNodeInfo answered without a node")?;
        anyhow::ensure!(
            valid_node_id(&id),
            "GetNodeInfo answered with an invalid node ID"
        );
        Ok(id)
    }

    /// One pass; whether everything is in place.
    async fn pass(&self) -> Result<(), ProbeFailure> {
        let id = self
            .local_node_id()
            .await
            .map_err(|e| ProbeFailure::new("garage-admin", e))?;
        self.connect().await;
        let layout_ready = self
            .layout(&id)
            .await
            .map_err(|e| ProbeFailure::new("garage-layout", e))?;
        if !layout_ready {
            return Err(ProbeFailure::new(
                "garage-layout",
                anyhow::anyhow!("layout is not applied"),
            ));
        }
        self.bucket()
            .await
            .map_err(|e| ProbeFailure::new("garage-bucket-key", e))?;
        self.cluster_ready()
            .await
            .map_err(|e| ProbeFailure::new("garage-peers", e))?;
        Ok(())
    }

    async fn cluster_ready(&self) -> anyhow::Result<()> {
        let layout = self
            .ok(reqwest::Method::GET, "/v2/GetClusterLayout", None)
            .await?;
        let health = self
            .ok(reqwest::Method::GET, "/v2/GetClusterHealth", None)
            .await?;
        validate_cluster(&self.args.expected_nodes, &layout, &health)
    }

    /// Connect to the other storage nodes' Garage, as far as they answer.
    async fn connect(&self) {
        let mut peers = Vec::new();
        let storage = match read_storage_nodes(&self.args.storage_nodes) {
            Ok(storage) => storage,
            Err(e) => {
                tracing::debug!(error = format!("{e:#}"), "reading storage peers");
                return;
            }
        };
        for peer in storage.into_iter().filter(|p| p.name != self.args.node) {
            match self.remote_node_id(&peer).await {
                Ok(id) => peers.push(format!(
                    "{id}@{}",
                    join(&peer.iroh.ip().to_string(), self.args.rpc_port)
                )),
                Err(e) => {
                    tracing::debug!(peer = %peer.name, error = format!("{e:#}"), "storage peer not answering")
                }
            }
        }
        if peers.is_empty() {
            return;
        }
        if let Err(e) = self
            .ok(
                reqwest::Method::POST,
                "/v2/ConnectClusterNodes",
                Some(json!(peers)),
            )
            .await
        {
            tracing::debug!(error = format!("{e:#}"), "connecting garage peers");
        }
    }

    /// Ask a storage peer for its Garage node ID over iroh. This request has
    /// no bearer or other Garage credential.
    async fn remote_node_id(&self, peer: &StorageNode) -> anyhow::Result<String> {
        let addr = EndpointAddr::new(peer.id).with_addrs([TransportAddr::Ip(peer.iroh)]);
        let stream = tokio::time::timeout(
            Duration::from_secs(10),
            anastro_iroh_transport::dial_addr(&self.args.admin_dial_socket, &addr),
        )
        .await
        .context("garage admin dial timed out")??;
        let request = anastro_iroh_transport::build(
            anastro_iroh_transport::Method::GET,
            "/v1/garage-node",
            None,
        )?;
        anyhow::ensure!(
            request.headers().get("authorization").is_none(),
            "refusing to send a credential on the peer reconciliation transport"
        );
        let response = tokio::time::timeout(
            Duration::from_secs(10),
            anastro_iroh_transport::send_over(stream, request),
        )
        .await
        .context("garage admin request timed out")??;
        anyhow::ensure!(
            response.status() == StatusCode::OK,
            "peer returned {}",
            response.status()
        );
        let content_length = validate_response_headers(response.headers())?;
        let mut body = response.into_body();
        let mut bytes = Vec::new();
        loop {
            let frame = tokio::time::timeout(Duration::from_secs(2), body.frame())
                .await
                .context("garage admin response body timed out")?;
            let Some(frame) = frame else {
                break;
            };
            let frame = frame.context("garage admin response body")?;
            if let Ok(data) = frame.into_data() {
                anyhow::ensure!(
                    bytes.len() + data.len() <= MAX_RESPONSE,
                    "garage admin response too large"
                );
                bytes.extend_from_slice(&data);
            }
        }
        if let Some(content_length) = content_length {
            anyhow::ensure!(
                content_length == bytes.len(),
                "garage admin response length mismatch"
            );
        }
        let answer: NodeAnswer = serde_json::from_slice(&bytes).context("garage admin response")?;
        anyhow::ensure!(valid_node_id(&answer.node_id), "invalid garage node ID");
        Ok(answer.node_id)
    }

    pub fn router(self: Arc<Self>, storage_nodes: PathBuf) -> axum::Router {
        axum::Router::new()
            .route("/v1/garage-node", any(remote_node))
            .with_state(AdminState {
                admin: self,
                storage_nodes,
            })
    }

    /// Stage this node's role if the layout doesn't have it, and apply
    /// what's staged. Whether the layout has been applied at all.
    async fn layout(&self, id: &str) -> anyhow::Result<bool> {
        let zone = self
            .args
            .zone
            .clone()
            .unwrap_or_else(|| self.args.node.clone());
        let capacity = self.capacity().await?;
        let layout = self
            .ok(reqwest::Method::GET, "/v2/GetClusterLayout", None)
            .await?;
        let mine = |roles: &Value| {
            roles
                .as_array()
                .into_iter()
                .flatten()
                .find(|r| r["id"] == id)
                .cloned()
        };
        let current = mine(&layout["roles"]);
        let staged = mine(&layout["stagedRoleChanges"]);
        let matches = |r: &Option<Value>| {
            r.as_ref().is_some_and(|r| {
                r["zone"] == zone.as_str()
                    && r["capacity"].as_u64().is_some_and(|c| close(c, capacity))
            })
        };
        if !matches(&current) && !matches(&staged) {
            tracing::info!(
                zone,
                capacity,
                "staging this node's role in garage's layout"
            );
            self.ok(
                reqwest::Method::POST,
                "/v2/UpdateClusterLayout",
                Some(json!({ "roles": [{
                    "id": id,
                    "zone": zone,
                    "capacity": capacity,
                    "tags": [self.args.node],
                }] })),
            )
            .await?;
        }
        let layout = self
            .ok(reqwest::Method::GET, "/v2/GetClusterLayout", None)
            .await?;
        let version = layout["version"].as_u64().unwrap_or(0);
        let pending = layout["stagedRoleChanges"]
            .as_array()
            .is_some_and(|c| !c.is_empty());
        if pending {
            match self
                .ok(
                    reqwest::Method::POST,
                    "/v2/ApplyClusterLayout",
                    Some(json!({ "version": version + 1 })),
                )
                .await
            {
                Ok(_) => {
                    tracing::info!(version = version + 1, "applied garage's layout");
                    return Ok(true);
                }
                // Too few nodes for the replication yet, or another node
                // applied first: the next pass sees.
                Err(e) => {
                    tracing::info!(error = format!("{e:#}"), "garage's layout not applied yet")
                }
            }
        }
        Ok(version > 0)
    }

    /// The store's bucket and the one current Garage key the gateway signs
    /// with. A rotation imports and grants the new key first. It retains the
    /// prior key for at most [`KEY_OVERLAP`], then deletes it at Garage. The
    /// generation lives in Garage, so an old node cannot import a deleted key
    /// after a restart or partial rollback.
    async fn bucket(&self) -> anyhow::Result<()> {
        let alias = &self.bucket;
        let (status, mut info) = self
            .call(
                &self.args.garage_admin,
                reqwest::Method::GET,
                &format!("/v2/GetBucketInfo?globalAlias={alias}"),
                None,
            )
            .await?;
        if status == reqwest::StatusCode::NOT_FOUND {
            tracing::info!(bucket = %alias, "creating the store's bucket");
            info = self
                .ok(
                    reqwest::Method::POST,
                    "/v2/CreateBucket",
                    Some(json!({ "globalAlias": alias })),
                )
                .await?;
        } else if !status.is_success() {
            bail!("GetBucketInfo: {status}: {info}");
        }
        let bucket_id = info["id"]
            .as_str()
            .context("a bucket has an id")?
            .to_owned();
        let key_id = &self.key.access_key_id;
        let listed = self.ok(reqwest::Method::GET, "/v2/ListKeys", None).await?;
        let mut managed: Vec<ManagedKey> = listed
            .as_array()
            .context("ListKeys answered without an array")?
            .iter()
            .filter_map(managed_key)
            .collect();
        let highest = managed.iter().map(|k| k.generation).max().unwrap_or(0);
        if self.key.generation < highest {
            self.retire_older(&managed).await?;
            bail!(
                "garage credential generation {} is older than Garage's {highest}; refusing stale local state",
                self.key.generation
            );
        }
        if managed
            .iter()
            .any(|k| k.generation == self.key.generation && k.id != *key_id)
        {
            bail!(
                "garage credential generation {} already belongs to another key",
                self.key.generation
            );
        }
        let now = time::OffsetDateTime::now_utc().unix_timestamp();
        if !managed.iter().any(|k| k.id == *key_id) {
            tracing::info!(key = %key_id, generation = self.key.generation, "importing the gateway's garage key");
            self.ok(
                reqwest::Method::POST,
                "/v2/ImportKey",
                Some(json!({
                    "accessKeyId": key_id,
                    "secretAccessKey": self.key.secret_access_key,
                    "name": managed_name(self.key.generation, now),
                })),
            )
            .await?;
            managed.push(ManagedKey {
                id: key_id.clone(),
                generation: self.key.generation,
                activated_at: now,
            });
        }
        let allowed = info["keys"].as_array().into_iter().flatten().any(|k| {
            k["accessKeyId"] == key_id.as_str()
                && ["read", "write", "owner"]
                    .iter()
                    .all(|p| k["permissions"][p] == true)
        });
        if !allowed {
            self.ok(
                reqwest::Method::POST,
                "/v2/AllowBucketKey",
                Some(json!({
                    "bucketId": bucket_id,
                    "accessKeyId": key_id,
                    "permissions": { "read": true, "write": true, "owner": true },
                })),
            )
            .await?;
        }
        self.retire_older(&managed).await?;
        Ok(())
    }

    async fn retire_older(&self, managed: &[ManagedKey]) -> anyhow::Result<()> {
        let Some(current) = managed.iter().max_by_key(|k| k.generation) else {
            return Ok(());
        };
        let now = time::OffsetDateTime::now_utc().unix_timestamp();
        let overlap = i64::try_from(KEY_OVERLAP.as_secs()).unwrap_or(i64::MAX);
        let deadline = current.activated_at.saturating_add(overlap);
        let expiration = time::OffsetDateTime::from_unix_timestamp(deadline)?
            .format(&time::format_description::well_known::Rfc3339)?;
        let previous_generation = managed
            .iter()
            .filter(|key| key.generation < current.generation)
            .map(|key| key.generation)
            .max();
        for old in managed.iter().filter(|k| k.generation < current.generation) {
            if Some(old.generation) == previous_generation {
                // Garage enforces this deadline even if every reconciler
                // stops after this request. Delete is cleanup, not the fence.
                self.ok(
                    reqwest::Method::POST,
                    &format!("/v2/UpdateKey?id={}", old.id),
                    Some(json!({ "expiration": expiration })),
                )
                .await?;
                if now < deadline {
                    continue;
                }
            }
            // A second rotation never extends an earlier generation's
            // authority: only the immediately superseded generation overlaps.
            tracing::info!(key = %old.id, generation = old.generation, "revoking the superseded garage key");
            let (status, value) = self
                .call(
                    &self.args.garage_admin,
                    reqwest::Method::POST,
                    &format!("/v2/DeleteKey?id={}", old.id),
                    None,
                )
                .await?;
            if !status.is_success() && status != reqwest::StatusCode::NOT_FOUND {
                bail!("DeleteKey: {status}: {value}");
            }
        }
        Ok(())
    }

    async fn capacity(&self) -> anyhow::Result<u64> {
        std::fs::create_dir_all(&self.args.data_dir).ok();
        let out = tokio::process::Command::new("df")
            .arg("-Pk")
            .arg(&self.args.data_dir)
            .output()
            .await
            .context("df")?;
        let total = String::from_utf8_lossy(&out.stdout)
            .lines()
            .nth(1)
            .and_then(|l| l.split_whitespace().nth(1)?.parse::<u64>().ok())
            .map(|kb| kb * 1024)
            .context("df: unexpected output")?;
        share(total, &self.args.capacity)
    }
}

fn validate_loopback_admin(base: &str) -> anyhow::Result<()> {
    let url: reqwest::Url = base.parse().context("Garage admin URL")?;
    anyhow::ensure!(
        url.scheme() == "http",
        "Garage admin URL must use HTTP on loopback"
    );
    anyhow::ensure!(
        matches!(url.host_str(), Some("127.0.0.1" | "::1" | "[::1]")),
        "Garage admin URL must use a numeric loopback address"
    );
    anyhow::ensure!(
        url.port_or_known_default() == Some(3903),
        "Garage admin URL must use port 3903"
    );
    anyhow::ensure!(
        url.username().is_empty()
            && url.password().is_none()
            && url.path() == "/"
            && url.query().is_none()
            && url.fragment().is_none(),
        "Garage admin URL must not contain credentials, a path, query or fragment"
    );
    Ok(())
}

const MAX_RESPONSE: usize = 4096;

fn valid_node_id(id: &str) -> bool {
    id.len() == 64 && id.bytes().all(|byte| byte.is_ascii_hexdigit())
}

#[derive(Clone)]
struct AdminState {
    admin: Arc<Admin>,
    storage_nodes: PathBuf,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct NodeAnswer {
    node_id: String,
}

#[derive(Debug)]
struct StorageNode {
    id: EndpointId,
    name: String,
    iroh: SocketAddr,
}

fn read_storage_nodes(path: &Path) -> anyhow::Result<Vec<StorageNode>> {
    let text =
        std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
    text.lines()
        .enumerate()
        .filter_map(|(line, text)| {
            let text = text.split('#').next().unwrap_or("").trim();
            (!text.is_empty()).then_some((line + 1, text))
        })
        .map(|(line, text)| {
            let mut fields = text.split_whitespace();
            let id = fields.next().context("missing endpoint ID")?;
            let name = fields.next().context("missing node name")?;
            let iroh = fields.next().context("missing iroh address")?;
            anyhow::ensure!(fields.next().is_none(), "too many fields");
            anyhow::ensure!(
                name.chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_'),
                "invalid node name"
            );
            Ok::<StorageNode, anyhow::Error>(StorageNode {
                id: id.parse().context("endpoint ID")?,
                name: name.to_owned(),
                iroh: iroh.parse().context("iroh address")?,
            })
            .with_context(|| format!("{}:{line}", path.display()))
        })
        .collect()
}

fn validate_response_headers(headers: &HeaderMap) -> anyhow::Result<Option<usize>> {
    anyhow::ensure!(headers.len() <= 2, "too many garage admin response headers");
    for name in headers.keys() {
        anyhow::ensure!(
            name == axum::http::header::CONTENT_TYPE || name == axum::http::header::CONTENT_LENGTH,
            "unexpected garage admin response header {name}"
        );
    }
    anyhow::ensure!(
        headers
            .get_all(axum::http::header::CONTENT_TYPE)
            .iter()
            .count()
            == 1
            && headers
                .get(axum::http::header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok())
                == Some("application/json"),
        "garage admin response is not JSON"
    );
    let lengths = headers
        .get_all(axum::http::header::CONTENT_LENGTH)
        .iter()
        .collect::<Vec<_>>();
    anyhow::ensure!(lengths.len() <= 1, "duplicate garage admin response length");
    let length = lengths
        .first()
        .map(|value| {
            value
                .to_str()
                .context("garage admin response length")?
                .parse::<usize>()
                .context("garage admin response length")
        })
        .transpose()?;
    anyhow::ensure!(
        length.is_none_or(|length| length <= MAX_RESPONSE),
        "garage admin response too large"
    );
    Ok(length)
}

async fn remote_node(State(state): State<AdminState>, req: Request) -> Response {
    let Some(peer) = req.extensions().get::<Peer>().copied() else {
        return StatusCode::FORBIDDEN.into_response();
    };
    if !read_storage_nodes(&state.storage_nodes)
        .is_ok_and(|nodes| nodes.iter().any(|node| node.id == peer.0))
    {
        return StatusCode::FORBIDDEN.into_response();
    }
    if req.method() != axum::http::Method::GET
        || req.uri().path() != "/v1/garage-node"
        || req.uri().query().is_some()
    {
        return StatusCode::METHOD_NOT_ALLOWED.into_response();
    }
    if req.headers().len() != 1
        || req
            .headers()
            .get(axum::http::header::HOST)
            .and_then(|v| v.to_str().ok())
            != Some("anastro")
    {
        return StatusCode::BAD_REQUEST.into_response();
    }
    let body = tokio::time::timeout(
        Duration::from_secs(2),
        axum::body::to_bytes(req.into_body(), 1),
    )
    .await;
    if !matches!(body, Ok(Ok(bytes)) if bytes.is_empty()) {
        return StatusCode::BAD_REQUEST.into_response();
    }
    match tokio::time::timeout(Duration::from_secs(10), state.admin.local_node_id()).await {
        Ok(Ok(node_id)) if valid_node_id(&node_id) => (
            [(axum::http::header::CONTENT_TYPE, "application/json")],
            serde_json::to_vec(&NodeAnswer { node_id }).expect("node answer serializes"),
        )
            .into_response(),
        Ok(Ok(_)) => StatusCode::BAD_GATEWAY.into_response(),
        Ok(Err(e)) => {
            tracing::warn!(error = format!("{e:#}"), "reading local garage node ID");
            StatusCode::BAD_GATEWAY.into_response()
        }
        Err(_) => StatusCode::GATEWAY_TIMEOUT.into_response(),
    }
}

fn validate_cluster(
    expected_nodes: &[String],
    layout: &Value,
    health: &Value,
) -> anyhow::Result<()> {
    anyhow::ensure!(
        layout["stagedRoleChanges"]
            .as_array()
            .is_some_and(Vec::is_empty),
        "layout has staged changes"
    );
    let roles = layout["roles"].as_array().context("layout has no roles")?;
    if !expected_nodes.is_empty() {
        anyhow::ensure!(
            roles.len() == expected_nodes.len(),
            "layout role count differs"
        );
        for node in expected_nodes {
            anyhow::ensure!(
                roles.iter().any(|r| r["tags"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .any(|t| t == node)),
                "layout is missing a configured node"
            );
        }
    }
    let status = health["status"]
        .as_str()
        .context("cluster health has no string status")?;
    let count = |name: &str| {
        health
            .get(name)
            .and_then(Value::as_u64)
            .with_context(|| format!("cluster health has no unsigned {name}"))
    };
    // Garage 2.1 renamed storageNodesOk to storageNodesUp. The node image
    // pins Garage 2.5, so an older response is not a compatible shape.
    let known = count("knownNodes")?;
    let connected = count("connectedNodes")?;
    let storage = count("storageNodes")?;
    let storage_up = count("storageNodesUp")?;
    let partitions = count("partitions")?;
    let partitions_quorum = count("partitionsQuorum")?;
    let partitions_all_ok = count("partitionsAllOk")?;

    anyhow::ensure!(status == "healthy", "cluster is not healthy");
    anyhow::ensure!(connected <= known, "connected node count is inconsistent");
    anyhow::ensure!(storage_up == storage, "a storage peer is unavailable");
    anyhow::ensure!(partitions > 0, "cluster reports no partitions");
    anyhow::ensure!(
        partitions_quorum == partitions,
        "a partition lacks write quorum"
    );
    anyhow::ensure!(
        partitions_all_ok == partitions,
        "a partition lacks all replicas"
    );
    if !expected_nodes.is_empty() {
        let expected = expected_nodes.len() as u64;
        anyhow::ensure!(storage == expected, "storage node count differs");
    }
    Ok(())
}

struct ProbeFailure {
    code: &'static str,
    error: anyhow::Error,
}

impl ProbeFailure {
    fn new(code: &'static str, error: anyhow::Error) -> Self {
        Self { code, error }
    }
}

fn join(addr: &str, port: u16) -> String {
    if addr.contains(':') && !addr.starts_with('[') {
        format!("[{addr}]:{port}")
    } else {
        format!("{addr}:{port}")
    }
}

/// Capacities within 1% are the same: the filesystem's size moves a little.
fn close(a: u64, b: u64) -> bool {
    a.abs_diff(b) <= a.max(b) / 100
}

/// `"90%"` of `total`, or an amount in binary units (`"500G"`).
fn share(total: u64, s: &str) -> anyhow::Result<u64> {
    let s = s.trim();
    if let Some(pct) = s.strip_suffix('%') {
        let pct: f64 = pct.trim().parse()?;
        anyhow::ensure!(pct > 0.0 && pct <= 100.0, "{s:?} is not a share");
        return Ok((total as f64 * pct / 100.0) as u64);
    }
    let digits = s.find(|c: char| !c.is_ascii_digit()).unwrap_or(s.len());
    let (n, unit) = s.split_at(digits);
    let n: u64 = n
        .parse()
        .with_context(|| format!("{s:?} is not an amount"))?;
    let shift = match unit.trim().trim_end_matches(['B', 'i']) {
        "" => 0,
        "K" | "k" => 10,
        "M" => 20,
        "G" => 30,
        "T" => 40,
        u => bail!("unknown unit {u:?}"),
    };
    n.checked_mul(1 << shift).context("too large")
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::sync::{Arc, Mutex};

    use anastro_iroh_transport::{Peer, SecretKey};
    use axum::body::Body;
    use axum::extract::State;
    use axum::http::{Method, Request, StatusCode};
    use axum::response::IntoResponse;
    use serde_json::json;
    use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};
    use tower::ServiceExt;

    use super::{Admin, LayoutArgs, StorageNode, managed_key, managed_name};
    use crate::Upstream;

    const GARAGE_ID: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

    fn admin(garage_admin: String, dial: std::path::PathBuf) -> Arc<Admin> {
        let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
        Arc::new(Admin {
            args: LayoutArgs {
                garage_admin,
                zone: Some("z1".into()),
                node: "storage-a".into(),
                capacity: "1G".into(),
                data_dir: std::env::temp_dir(),
                storage_nodes: std::env::temp_dir().join("unused-storage-nodes"),
                admin_socket: std::env::temp_dir().join("unused-admin.sock"),
                admin_dial_socket: dial,
                expected_nodes: Vec::new(),
                readiness: std::env::temp_dir().join("unused-readiness.json"),
                rpc_port: 3901,
            },
            token: "cluster-secret".into(),
            bucket: "bucket".into(),
            key: Upstream {
                endpoint: "http://127.0.0.1:3900".into(),
                access_key_id: "key".into(),
                secret_access_key: "secret".into(),
                generation: 0,
            },
            http: reqwest::Client::builder()
                .timeout(std::time::Duration::from_millis(100))
                .build()
                .unwrap(),
        })
    }

    async fn garage() -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            loop {
                let (mut stream, _) = listener.accept().await.unwrap();
                tokio::spawn(async move {
                    let request = read_headers(&mut stream).await;
                    assert!(request.starts_with("GET /v2/GetNodeInfo?node=self HTTP/1.1\r\n"));
                    assert!(
                        request
                            .to_ascii_lowercase()
                            .contains("authorization: bearer cluster-secret\r\n")
                    );
                    let body = format!(r#"{{"success":{{"node":{{"nodeId":"{GARAGE_ID}"}}}}}}"#);
                    stream
                        .write_all(
                            format!(
                                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\r\n{body}",
                                body.len()
                            )
                            .as_bytes(),
                        )
                        .await
                        .unwrap();
                });
            }
        });
        format!("http://{addr}")
    }

    async fn read_headers(stream: &mut (impl AsyncRead + Unpin)) -> String {
        let mut bytes = Vec::new();
        while !bytes.ends_with(b"\r\n\r\n") {
            bytes.push(stream.read_u8().await.unwrap());
            assert!(bytes.len() <= 8192);
        }
        String::from_utf8(bytes).unwrap()
    }

    fn request(
        method: Method,
        path: &str,
        peer: Option<anastro_iroh_transport::EndpointId>,
    ) -> Request<Body> {
        let mut request = Request::builder()
            .method(method)
            .uri(path)
            .header("host", "anastro")
            .body(Body::empty())
            .unwrap();
        if let Some(peer) = peer {
            request.extensions_mut().insert(Peer(peer));
        }
        request
    }

    #[test]
    fn capacities() {
        assert_eq!(super::share(1000, "90%").unwrap(), 900);
        assert_eq!(super::share(0, "2G").unwrap(), 2 << 30);
        assert!(super::share(0, "lots").is_err());
        assert!(super::close(1000, 1009));
        assert!(!super::close(1000, 1100));
        assert_eq!(super::join("10.0.0.1", 3901), "10.0.0.1:3901");
        assert_eq!(super::join("fd00::1", 3901), "[fd00::1]:3901");
        assert!(super::validate_loopback_admin("http://127.0.0.1:3903").is_ok());
        assert!(super::validate_loopback_admin("http://[::1]:3903").is_ok());
        assert!(super::validate_loopback_admin("http://10.0.0.2:3903").is_err());
        assert!(super::validate_loopback_admin("http://localhost:3903").is_err());
        assert!(super::validate_loopback_admin("https://127.0.0.1:3903").is_err());
        assert!(super::validate_loopback_admin("http://127.0.0.1:3904").is_err());
    }

    #[tokio::test]
    async fn only_current_storage_identities_reach_local_admin() {
        let old = SecretKey::generate().public();
        let rotated = SecretKey::generate().public();
        let stranger = SecretKey::generate().public();
        let dir = tempfile::tempdir().unwrap();
        let storage_nodes = dir.path().join("storage-nodes");
        std::fs::write(&storage_nodes, format!("{old} storage-a 127.0.0.1:7444\n")).unwrap();
        let router = admin(garage().await, "/unused".into()).router(storage_nodes.clone());

        let response = router
            .clone()
            .oneshot(request(Method::GET, "/v1/garage-node", Some(old)))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        for denied in [None, Some(stranger), Some(rotated)] {
            let response = router
                .clone()
                .oneshot(request(Method::GET, "/v1/garage-node", denied))
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::FORBIDDEN);
        }

        std::fs::write(
            &storage_nodes,
            format!("{rotated} storage-a 127.0.0.1:7444\n"),
        )
        .unwrap();
        let old_response = router
            .clone()
            .oneshot(request(Method::GET, "/v1/garage-node", Some(old)))
            .await
            .unwrap();
        assert_eq!(old_response.status(), StatusCode::FORBIDDEN);
        let rotated_response = router
            .oneshot(request(Method::GET, "/v1/garage-node", Some(rotated)))
            .await
            .unwrap();
        assert_eq!(rotated_response.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn reconciliation_endpoint_has_a_closed_request_shape() {
        let storage = SecretKey::generate().public();
        let dir = tempfile::tempdir().unwrap();
        let storage_nodes = dir.path().join("storage-nodes");
        std::fs::write(
            &storage_nodes,
            format!("{storage} storage-a 127.0.0.1:7444\n"),
        )
        .unwrap();
        let router = admin(garage().await, "/unused".into()).router(storage_nodes);

        let cases = [
            (
                Method::POST,
                "/v1/garage-node",
                StatusCode::METHOD_NOT_ALLOWED,
            ),
            (
                Method::GET,
                "/v1/garage-node?node=other",
                StatusCode::METHOD_NOT_ALLOWED,
            ),
            (Method::GET, "/v1/garage-node/extra", StatusCode::NOT_FOUND),
        ];
        for (method, path, want) in cases {
            let response = router
                .clone()
                .oneshot(request(method, path, Some(storage)))
                .await
                .unwrap();
            assert_eq!(response.status(), want, "{path}");
        }
        let mut extra = request(Method::GET, "/v1/garage-node", Some(storage));
        extra.headers_mut().insert("x-extra", "no".parse().unwrap());
        assert_eq!(
            router.clone().oneshot(extra).await.unwrap().status(),
            StatusCode::BAD_REQUEST
        );
        let mut body = request(Method::GET, "/v1/garage-node", Some(storage));
        *body.body_mut() = Body::from("x");
        assert_eq!(
            router.oneshot(body).await.unwrap().status(),
            StatusCode::BAD_REQUEST
        );
    }

    #[tokio::test]
    async fn peer_lookup_transport_carries_no_garage_credential() {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("dial.sock");
        let listener = tokio::net::UnixListener::bind(&socket).unwrap();
        let peer = SecretKey::generate().public();
        tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut line = Vec::new();
            loop {
                let byte = stream.read_u8().await.unwrap();
                if byte == b'\n' {
                    break;
                }
                line.push(byte);
            }
            assert!(
                String::from_utf8(line)
                    .unwrap()
                    .starts_with(&peer.to_string())
            );
            stream.write_all(b"ok\n").await.unwrap();
            let request = read_headers(&mut stream).await;
            assert!(request.starts_with("GET /v1/garage-node HTTP/1.1\r\n"));
            assert!(!request.to_ascii_lowercase().contains("authorization"));
            assert!(!request.contains("cluster-secret"));
            let body = format!(r#"{{"node_id":"{GARAGE_ID}"}}"#);
            stream
                .write_all(
                    format!(
                        "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\r\n{body}",
                        body.len()
                    )
                    .as_bytes(),
                )
                .await
                .unwrap();
        });
        let answer = admin("http://127.0.0.1:9".into(), socket)
            .remote_node_id(&StorageNode {
                id: peer,
                name: "storage-b".into(),
                iroh: "127.0.0.1:7444".parse().unwrap(),
            })
            .await
            .unwrap();
        assert_eq!(answer, GARAGE_ID);
    }

    #[tokio::test]
    async fn peer_lookup_rejects_oversized_responses() {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("dial.sock");
        let listener = tokio::net::UnixListener::bind(&socket).unwrap();
        let peer = SecretKey::generate().public();
        tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            loop {
                if stream.read_u8().await.unwrap() == b'\n' {
                    break;
                }
            }
            stream.write_all(b"ok\n").await.unwrap();
            read_headers(&mut stream).await;
            stream
                .write_all(
                    b"HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: 4097\r\n\r\n",
                )
                .await
                .unwrap();
        });
        let error = admin("http://127.0.0.1:9".into(), socket)
            .remote_node_id(&StorageNode {
                id: peer,
                name: "storage-b".into(),
                iroh: "127.0.0.1:7444".parse().unwrap(),
            })
            .await
            .unwrap_err();
        assert!(error.to_string().contains("too large"), "{error:#}");
    }

    #[tokio::test]
    async fn local_admin_timeout_fails_closed() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let (_stream, _) = listener.accept().await.unwrap();
            tokio::time::sleep(std::time::Duration::from_secs(1)).await;
        });
        let storage = SecretKey::generate().public();
        let dir = tempfile::tempdir().unwrap();
        let storage_nodes = dir.path().join("storage-nodes");
        std::fs::write(
            &storage_nodes,
            format!("{storage} storage-a 127.0.0.1:7444\n"),
        )
        .unwrap();
        let router = admin(format!("http://{addr}"), "/unused".into()).router(storage_nodes);
        let response = router
            .oneshot(request(Method::GET, "/v1/garage-node", Some(storage)))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::BAD_GATEWAY);
    }

    #[test]
    fn managed_key_names_are_strict_and_legacy_is_generation_zero() {
        assert_eq!(
            managed_key(&json!({"id": "old", "name": "anastro-gateway"}))
                .unwrap()
                .generation,
            0
        );
        let key = managed_key(&json!({
            "id": "new",
            "name": managed_name(42, 1234),
        }))
        .unwrap();
        assert_eq!(
            (key.id.as_str(), key.generation, key.activated_at),
            ("new", 42, 1234)
        );
        assert!(managed_key(&json!({"id": "x", "name": "someone-else"})).is_none());
        assert!(managed_key(&json!({"id": "x", "name": "anastro-gateway:v1:no:1"})).is_none());
    }

    #[derive(Clone)]
    struct Key {
        secret: String,
        name: String,
        allowed: bool,
        expiration: Option<String>,
    }

    #[derive(Default)]
    struct Garage {
        keys: BTreeMap<String, Key>,
        fail_allow_once: bool,
        imports: usize,
    }

    type GarageState = Arc<Mutex<Garage>>;

    async fn fake_garage(
        State(state): State<GarageState>,
        req: Request<Body>,
    ) -> axum::response::Response {
        let method = req.method().clone();
        let path = req.uri().path().to_owned();
        let query = req.uri().query().unwrap_or_default().to_owned();
        let id = query.strip_prefix("id=").unwrap_or_default();
        let body = axum::body::to_bytes(req.into_body(), usize::MAX)
            .await
            .unwrap();
        let mut state = state.lock().unwrap();
        match (method.as_str(), path.as_str()) {
            ("GET", "/v2/GetBucketInfo") => {
                let keys: Vec<_> = state
                    .keys
                    .iter()
                    .map(|(id, key)| {
                        json!({
                            "accessKeyId": id,
                            "permissions": {
                                "read": key.allowed,
                                "write": key.allowed,
                                "owner": key.allowed,
                            }
                        })
                    })
                    .collect();
                axum::Json(json!({"id": "bucket", "keys": keys})).into_response()
            }
            ("GET", "/v2/ListKeys") => {
                let keys: Vec<_> = state
                    .keys
                    .iter()
                    .map(|(id, key)| json!({"id": id, "name": key.name}))
                    .collect();
                axum::Json(json!(keys)).into_response()
            }
            ("POST", "/v2/ImportKey") => {
                let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
                let id = value["accessKeyId"].as_str().unwrap().to_owned();
                if state.keys.contains_key(&id) {
                    return StatusCode::CONFLICT.into_response();
                }
                state.imports += 1;
                state.keys.insert(
                    id,
                    Key {
                        secret: value["secretAccessKey"].as_str().unwrap().to_owned(),
                        name: value["name"].as_str().unwrap().to_owned(),
                        allowed: false,
                        expiration: None,
                    },
                );
                axum::Json(json!({})).into_response()
            }
            ("POST", "/v2/AllowBucketKey") => {
                if std::mem::take(&mut state.fail_allow_once) {
                    return StatusCode::SERVICE_UNAVAILABLE.into_response();
                }
                let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
                let id = value["accessKeyId"].as_str().unwrap();
                state.keys.get_mut(id).unwrap().allowed = true;
                axum::Json(json!({})).into_response()
            }
            ("POST", "/v2/UpdateKey") => {
                let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
                state.keys.get_mut(id).unwrap().expiration =
                    value["expiration"].as_str().map(str::to_owned);
                axum::Json(json!({})).into_response()
            }
            ("POST", "/v2/DeleteKey") => {
                if state.keys.remove(id).is_some() {
                    axum::Json(json!({})).into_response()
                } else {
                    StatusCode::NOT_FOUND.into_response()
                }
            }
            _ => StatusCode::NOT_FOUND.into_response(),
        }
    }

    async fn fake(state: GarageState) -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(
                listener,
                axum::Router::new().fallback(fake_garage).with_state(state),
            )
            .await
            .unwrap();
        });
        format!("http://{address}")
    }

    fn rotation_admin(base: String, id: &str, secret: &str, generation: u64) -> Admin {
        let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
        Admin {
            args: LayoutArgs {
                garage_admin: base,
                zone: None,
                node: "node".into(),
                capacity: "1G".into(),
                data_dir: std::env::temp_dir(),
                storage_nodes: std::env::temp_dir().join("unused-storage-nodes"),
                admin_socket: std::env::temp_dir().join("unused-admin.sock"),
                admin_dial_socket: std::env::temp_dir().join("unused-dial.sock"),
                expected_nodes: Vec::new(),
                readiness: std::env::temp_dir().join("unused-readiness.json"),
                rpc_port: 3901,
            },
            token: "not-logged".into(),
            bucket: "anastro-workspaces".into(),
            key: Upstream {
                endpoint: "http://127.0.0.1:3900".into(),
                access_key_id: id.into(),
                secret_access_key: secret.into(),
                generation,
            },
            http: reqwest::Client::new(),
        }
    }

    #[tokio::test]
    async fn rotation_recovers_from_each_admin_failure_and_stale_state_cannot_restore_old_key() {
        let state = Arc::new(Mutex::new(Garage::default()));
        state.lock().unwrap().keys.insert(
            "old".into(),
            Key {
                secret: "old-secret".into(),
                name: managed_name(1, 0),
                allowed: true,
                expiration: None,
            },
        );
        state.lock().unwrap().fail_allow_once = true;
        let base = fake(state.clone()).await;
        let new = rotation_admin(base.clone(), "new", "new-secret", 2);

        assert!(
            new.bucket().await.is_err(),
            "import committed before allow failed"
        );
        {
            let state = state.lock().unwrap();
            assert!(state.keys.contains_key("old") && state.keys.contains_key("new"));
            assert!(!state.keys["new"].allowed);
        }
        // Make the persisted activation old enough to expire the overlap,
        // exactly as a retry after a process or node restart observes it.
        state.lock().unwrap().keys.get_mut("new").unwrap().name = managed_name(2, 0);
        new.bucket().await.unwrap();
        {
            let state = state.lock().unwrap();
            assert!(
                !state.keys.contains_key("old"),
                "old credential still works at Garage"
            );
            assert!(state.keys["new"].allowed);
            assert_eq!(state.imports, 1, "retry imported the same identity twice");
        }

        let stale = rotation_admin(base, "old", "old-secret", 1);
        assert!(stale.bucket().await.is_err());
        let state = state.lock().unwrap();
        assert!(
            !state.keys.contains_key("old"),
            "stale local replay resurrected a revoked key"
        );
        assert_eq!(state.imports, 1);
    }

    #[tokio::test]
    async fn repeated_rotation_passes_converge_without_duplicate_identities() {
        let state = Arc::new(Mutex::new(Garage::default()));
        let base = fake(state.clone()).await;
        let desired = rotation_admin(base.clone(), "only", "secret", 7);
        let concurrent = rotation_admin(base, "only", "secret", 7);
        let (first, second) = tokio::join!(desired.bucket(), concurrent.bucket());
        assert!(first.is_ok() || second.is_ok());
        for _ in 0..20 {
            desired.bucket().await.unwrap();
        }
        let state = state.lock().unwrap();
        assert_eq!(state.imports, 1);
        assert_eq!(state.keys.len(), 1);
        assert!(state.keys["only"].allowed);
        assert_eq!(state.keys["only"].secret, "secret");
    }

    #[tokio::test]
    async fn old_identity_gets_a_garage_enforced_overlap_deadline() {
        let state = Arc::new(Mutex::new(Garage::default()));
        state.lock().unwrap().keys.insert(
            "ancient".into(),
            Key {
                secret: "ancient-secret".into(),
                name: managed_name(0, 0),
                allowed: true,
                expiration: None,
            },
        );
        state.lock().unwrap().keys.insert(
            "old".into(),
            Key {
                secret: "old-secret".into(),
                name: managed_name(1, time::OffsetDateTime::now_utc().unix_timestamp()),
                allowed: true,
                expiration: None,
            },
        );
        let base = fake(state.clone()).await;
        rotation_admin(base, "new", "new-secret", 2)
            .bucket()
            .await
            .unwrap();

        let expiration = state.lock().unwrap().keys["old"]
            .expiration
            .clone()
            .expect("old key has an expiration");
        let expiration = time::OffsetDateTime::parse(
            &expiration,
            &time::format_description::well_known::Rfc3339,
        )
        .unwrap();
        let remaining = expiration - time::OffsetDateTime::now_utc();
        assert!(remaining.is_positive());
        assert!(remaining <= time::Duration::seconds(301));
        assert!(
            !state.lock().unwrap().keys.contains_key("ancient"),
            "a repeated rotation must not extend an older overlap"
        );
    }

    fn cluster() -> (Vec<String>, serde_json::Value, serde_json::Value) {
        (
            vec!["s1".into(), "s2".into()],
            json!({
                "version": 2,
                "roles": [
                    {"id":"1", "tags":["s1"]},
                    {"id":"2", "tags":["s2"]}
                ],
                "stagedRoleChanges": []
            }),
            json!({
                "status":"healthy",
                "knownNodes":2,
                "connectedNodes":2,
                "storageNodes":2,
                "storageNodesUp":2,
                "partitions":256,
                "partitionsQuorum":256,
                "partitionsAllOk":256
            }),
        )
    }

    #[test]
    fn stale_layout_is_not_ready() {
        let (expected, mut layout, health) = cluster();
        layout["stagedRoleChanges"] = json!([{"id":"2", "remove":true}]);
        assert!(super::validate_cluster(&expected, &layout, &health).is_err());
    }

    #[test]
    fn network_partition_is_not_ready() {
        let (expected, layout, mut health) = cluster();
        health["status"] = json!("degraded");
        health["storageNodesUp"] = json!(1);
        assert!(super::validate_cluster(&expected, &layout, &health).is_err());
    }

    #[test]
    fn incomplete_or_legacy_health_is_not_ready() {
        let (expected, layout, health) = cluster();
        for missing in [
            "status",
            "knownNodes",
            "connectedNodes",
            "storageNodes",
            "storageNodesUp",
            "partitions",
            "partitionsQuorum",
            "partitionsAllOk",
        ] {
            let mut incomplete = health.clone();
            incomplete.as_object_mut().unwrap().remove(missing);
            assert!(
                super::validate_cluster(&expected, &layout, &incomplete).is_err(),
                "missing {missing}"
            );
        }

        let mut legacy = health;
        legacy["storageNodesOk"] = legacy["storageNodesUp"].take();
        assert!(super::validate_cluster(&expected, &layout, &legacy).is_err());
    }

    #[test]
    fn malformed_or_stale_health_is_not_ready() {
        let (expected, layout, health) = cluster();

        let mut malformed = health.clone();
        malformed["storageNodesUp"] = json!("2");
        assert!(super::validate_cluster(&expected, &layout, &malformed).is_err());

        let mut stale = health.clone();
        stale["storageNodes"] = json!(1);
        stale["storageNodesUp"] = json!(1);
        assert!(super::validate_cluster(&expected, &layout, &stale).is_err());

        let mut incomplete_partitions = health;
        incomplete_partitions["partitionsAllOk"] = json!(255);
        assert!(super::validate_cluster(&expected, &layout, &incomplete_partitions).is_err());
    }

    #[test]
    fn removed_storage_role_is_not_ready() {
        let (expected, mut layout, health) = cluster();
        layout["roles"][1]["tags"] = json!(["other"]);
        assert!(super::validate_cluster(&expected, &layout, &health).is_err());
    }
}
