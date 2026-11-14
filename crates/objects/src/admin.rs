//! Each storage node keeps its own part of Garage in step (§12.5), through
//! Garage's admin API: connected to the other storage nodes, its role in the
//! layout (its zone, and its capacity on the objects disk), and, once the
//! layout has nodes enough, the store's bucket and the key the gateway signs
//! with, allowed on it. Every node does all of it, so no one node has to be
//! up for another to join; what's already so is left alone.

use std::path::PathBuf;
use std::time::Duration;

use anyhow::{Context, bail};
use serde_json::{Value, json};

use crate::{Args, Upstream};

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
    /// The other storage nodes' private addresses, comma-separated.
    #[arg(long, env = "ANASTRO_OBJECTS_PEERS", value_delimiter = ',')]
    pub peers: Vec<String>,
    /// Garage's RPC and admin ports, on every storage node.
    #[arg(long, env = "ANASTRO_OBJECTS_RPC_PORT", default_value_t = 3901)]
    pub rpc_port: u16,
    #[arg(long, env = "ANASTRO_OBJECTS_ADMIN_PORT", default_value_t = 3903)]
    pub admin_port: u16,
}

pub struct Admin {
    args: LayoutArgs,
    token: String,
    bucket: String,
    key: Upstream,
    http: reqwest::Client,
}

impl Admin {
    pub fn new(args: &Args, key: &Upstream) -> anyhow::Result<Self> {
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

    pub async fn run(self) {
        let mut done = false;
        loop {
            match self.pass().await {
                Ok(d) => {
                    if d && !done {
                        tracing::info!(bucket = %self.bucket, "garage is ready");
                    }
                    done = d;
                }
                Err(e) => {
                    done = false;
                    tracing::warn!(error = format!("{e:#}"), "keeping garage in step");
                }
            }
            let wait = if done { 30 } else { 5 };
            tokio::time::sleep(Duration::from_secs(wait)).await;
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

    /// The Garage node ID the admin API at `base` answers for.
    async fn node_id(&self, base: &str) -> anyhow::Result<String> {
        let (status, v) = self
            .call(
                base,
                reqwest::Method::GET,
                "/v2/GetNodeInfo?node=self",
                None,
            )
            .await?;
        if !status.is_success() {
            bail!("GetNodeInfo: {status}: {v}");
        }
        v["success"]
            .as_object()
            .and_then(|m| m.values().next())
            .and_then(|n| n["nodeId"].as_str())
            .map(str::to_owned)
            .context("GetNodeInfo answered without a node")
    }

    /// One pass; whether everything is in place.
    async fn pass(&self) -> anyhow::Result<bool> {
        let id = self.node_id(&self.args.garage_admin).await?;
        self.connect().await;
        let layout_ready = self.layout(&id).await?;
        if !layout_ready {
            return Ok(false);
        }
        self.bucket().await?;
        Ok(true)
    }

    /// Connect to the other storage nodes' Garage, as far as they answer.
    async fn connect(&self) {
        let mut peers = Vec::new();
        for addr in &self.args.peers {
            let admin = format!("http://{}", join(addr, self.args.admin_port));
            match self.node_id(&admin).await {
                Ok(id) => peers.push(format!("{id}@{}", join(addr, self.args.rpc_port))),
                Err(e) => {
                    tracing::debug!(peer = %addr, error = format!("{e:#}"), "storage peer not answering")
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

    /// The store's bucket, and Garage's key the gateway signs with, allowed
    /// on it.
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
        let (status, _) = self
            .call(
                &self.args.garage_admin,
                reqwest::Method::GET,
                &format!("/v2/GetKeyInfo?id={key_id}"),
                None,
            )
            .await?;
        if !status.is_success() {
            tracing::info!(key = %key_id, "importing the gateway's garage key");
            self.ok(
                reqwest::Method::POST,
                "/v2/ImportKey",
                Some(json!({
                    "accessKeyId": key_id,
                    "secretAccessKey": self.key.secret_access_key,
                    "name": "anastro-gateway",
                })),
            )
            .await?;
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
    #[test]
    fn capacities() {
        assert_eq!(super::share(1000, "90%").unwrap(), 900);
        assert_eq!(super::share(0, "2G").unwrap(), 2 << 30);
        assert!(super::share(0, "lots").is_err());
        assert!(super::close(1000, 1009));
        assert!(!super::close(1000, 1100));
        assert_eq!(super::join("10.0.0.1", 3901), "10.0.0.1:3901");
        assert_eq!(super::join("fd00::1", 3901), "[fd00::1]:3901");
    }
}
