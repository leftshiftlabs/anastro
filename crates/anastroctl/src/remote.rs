//! Reaching nodes over iroh, using the client file (`anastroconfig`, §5.5).

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anastro_iroh_transport::{
    API_ALPN, Client, Endpoint, EndpointAddr, EndpointId, Options, RelayUrl, SecretKey,
    TransportAddr, bind, load_or_create_key,
};
use anyhow::{Context as _, bail};
use serde::Deserialize;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug, Deserialize)]
struct ClientFile {
    current: Option<String>,
    #[serde(default)]
    contexts: BTreeMap<String, Context>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Context {
    #[serde(default)]
    pub nodes: Vec<NodeRef>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct NodeRef {
    pub name: String,
    /// Pinned: iroh's handshake proves the node holds this key.
    pub node_id: EndpointId,
    /// The node's home relay (`node.iroh.relay_url`). Reaches it from anywhere.
    pub relay: Option<RelayUrl>,
    /// Direct address hints, tried alongside the relay (§5.5).
    #[serde(default)]
    pub addrs: Vec<SocketAddr>,
}

/// This device's iroh key, kept next to the client file. TODO: OS keychain (§5.1).
pub fn device_key(client_file: &Path) -> anyhow::Result<SecretKey> {
    load_or_create_key(&client_file.with_file_name("device.key"))
}

pub fn default_path() -> PathBuf {
    std::env::home_dir()
        .unwrap_or_default()
        .join(".config/anastro/config.toml")
}

pub struct Session {
    endpoint: Endpoint,
    context: Context,
}

impl Session {
    /// Load `context` (or the file's `current`) and bind a client endpoint with
    /// this device's key. Clients need no home relay or listener: they reach a
    /// node through its relay and the node answers over the same path.
    pub async fn open(path: &Path, context: Option<&str>) -> anyhow::Result<Self> {
        let text =
            std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
        let mut file: ClientFile =
            toml::from_str(&text).with_context(|| format!("parsing {}", path.display()))?;
        let name = context
            .map(str::to_owned)
            .or(file.current.clone())
            .with_context(|| format!("{}: no `current` context; pass --context", path.display()))?;
        let Some(context) = file.contexts.remove(&name) else {
            bail!("{}: no context {name:?}", path.display());
        };
        let endpoint = bind(device_key(path)?, &Options::default()).await?;
        Ok(Self { endpoint, context })
    }

    /// The named nodes, or every node when `names` is empty.
    pub fn nodes(&self, names: &[String]) -> anyhow::Result<Vec<NodeRef>> {
        if names.is_empty() {
            return Ok(self.context.nodes.clone());
        }
        names
            .iter()
            .map(|n| {
                self.context
                    .nodes
                    .iter()
                    .find(|node| &node.name == n)
                    .cloned()
                    .with_context(|| format!("no node {n:?} in this context"))
            })
            .collect()
    }

    pub async fn client(&self, node: &NodeRef) -> anyhow::Result<Client> {
        let mut addr = EndpointAddr::new(node.node_id)
            .with_addrs(node.addrs.iter().copied().map(TransportAddr::Ip));
        if let Some(relay) = &node.relay {
            addr = addr.with_relay_url(relay.clone());
        }
        tokio::time::timeout(
            CONNECT_TIMEOUT,
            Client::connect(&self.endpoint, addr, API_ALPN),
        )
        .await
        .with_context(|| format!("{}: timed out connecting", node.name))?
    }

    pub async fn close(self) {
        self.endpoint.close().await;
    }
}
