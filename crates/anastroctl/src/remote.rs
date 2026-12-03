//! Reaching nodes over iroh, using the client file (`anastroconfig`, §5.5).

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anastro_iroh_transport::{
    API_ALPN, Client, Endpoint, EndpointAddr, EndpointId, Incoming, Method, NODE_ALPN, Options,
    RelayUrl, SecretKey, TransportAddr, bind, load_or_create_key,
};
use anyhow::{Context as _, bail};
use serde::Deserialize;
use serde::de::DeserializeOwned;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug, Deserialize)]
struct ClientFile {
    current: Option<String>,
    #[serde(default)]
    contexts: BTreeMap<String, Context>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct Context {
    /// What the client file calls it.
    #[serde(skip)]
    pub name: String,
    #[serde(default)]
    pub nodes: Vec<NodeRef>,
    /// The org commands act in when `--org` doesn't say (§18.8); without
    /// either, your personal org.
    pub org: Option<String>,
    /// Default project for scoped CLI commands, by name or ID.
    pub project: Option<String>,
    /// The cluster's operator keys: the only signers of its well-known
    /// document this client takes (§11.5).
    #[serde(default)]
    pub operator_keys: Vec<String>,
    /// Their ML-DSA key fingerprints, from the last well-known document: a
    /// key listed here must sign the next one with ML-DSA too.
    #[serde(default)]
    pub ml_dsa_keys: std::collections::BTreeMap<String, String>,
    /// The cluster's ID, once a well-known document named it.
    pub cluster_id: Option<String>,
    /// The tunnel's hooks hostname, where the well-known document is.
    pub hooks: Option<String>,
    /// The last well-known document's time: an older one is refused.
    pub wellknown_issued_at: Option<i64>,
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

pub fn load_context(path: &Path, context: Option<&str>) -> anyhow::Result<Context> {
    let text =
        std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
    let mut file: ClientFile =
        toml::from_str(&text).with_context(|| format!("parsing {}", path.display()))?;
    let name = context
        .map(str::to_owned)
        .or(file.current.clone())
        .with_context(|| format!("{}: no `current` context; pass --context", path.display()))?;
    let mut context = file
        .contexts
        .remove(&name)
        .with_context(|| format!("{}: no context {name:?}", path.display()))?;
    context.name = name;
    Ok(context)
}

/// The client file's contexts by name, and its `current` one.
pub fn contexts(path: &Path) -> anyhow::Result<(Vec<String>, Option<String>)> {
    let text =
        std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
    let file: ClientFile =
        toml::from_str(&text).with_context(|| format!("parsing {}", path.display()))?;
    Ok((file.contexts.into_keys().collect(), file.current))
}

/// Nodes close connections from keys they don't know with "not enrolled" (§11.4).
fn enrollment_hint(e: anyhow::Error, node: &str, as_operator: bool) -> anyhow::Error {
    if !format!("{e:#}").contains("not enrolled") {
        e
    } else if as_operator {
        anyhow::anyhow!("{node} doesn't trust this operator key (cluster.operator_keys)")
    } else {
        anyhow::anyhow!(
            "{node} doesn't know this device; run `anastroctl login`, or pass --as-operator"
        )
    }
}

/// "403 Forbidden: not allowed", from an RFC 9457 problem body when there is one.
pub fn problem(status: u16, body: &[u8]) -> String {
    let detail = serde_json::from_slice::<serde_json::Value>(body)
        .ok()
        .and_then(|v| v["detail"].as_str().map(str::to_owned))
        .unwrap_or_else(|| String::from_utf8_lossy(body).trim().to_owned());
    format!("{status}: {detail}")
}

/// This device's iroh key, kept next to the client file. TODO: OS keychain (§5.1).
pub fn device_key(client_file: &Path) -> anyhow::Result<SecretKey> {
    load_or_create_key(&client_file.with_file_name("device.key"))
}

/// API keys' secrets start with this, so secret scanners can spot a leaked one.
pub const API_KEY_PREFIX: &str = "anastro_sk_";

/// An API key's secret as it's shown and stored: the prefix, then its
/// Ed25519 seed in lowercase base32.
pub fn format_api_key(key: &SecretKey) -> String {
    format!(
        "{API_KEY_PREFIX}{}",
        data_encoding::BASE32_NOPAD
            .encode(&key.to_bytes())
            .to_ascii_lowercase()
    )
}

/// The key an `anastro_sk_…` secret holds.
pub fn parse_api_key(secret: &str) -> anyhow::Result<SecretKey> {
    let Some(rest) = secret.trim().strip_prefix(API_KEY_PREFIX) else {
        bail!("an API key starts with {API_KEY_PREFIX}");
    };
    let seed = data_encoding::BASE32_NOPAD
        .decode(rest.to_ascii_uppercase().as_bytes())
        .ok()
        .and_then(|b| <[u8; 32]>::try_from(b).ok())
        .context("that API key is malformed")?;
    Ok(SecretKey::from_bytes(&seed))
}

/// The API key to act as, if one is given: `ANASTRO_KEY` (the secret), or
/// `key_file` (a file holding it). None: this device.
pub fn api_key(key_file: Option<&Path>) -> anyhow::Result<Option<SecretKey>> {
    api_key_from(key_file, std::env::var("ANASTRO_KEY").ok())
}

fn api_key_from(key_file: Option<&Path>, env: Option<String>) -> anyhow::Result<Option<SecretKey>> {
    if let Some(path) = key_file {
        let text = std::fs::read_to_string(path)
            .with_context(|| format!("reading the API key in {}", path.display()))?;
        return parse_api_key(&text)
            .with_context(|| format!("{}", path.display()))
            .map(Some);
    }
    match env {
        Some(secret) if !secret.trim().is_empty() => {
            parse_api_key(&secret).context("ANASTRO_KEY").map(Some)
        }
        _ => Ok(None),
    }
}

pub fn default_path() -> PathBuf {
    std::env::home_dir()
        .unwrap_or_default()
        .join(".config/anastro/config.toml")
}

#[derive(Clone)]
pub struct Session {
    endpoint: Endpoint,
    context: Context,
    as_operator: bool,
    /// Where `context` came from, for a refresh (empty for detached sessions).
    client_file: PathBuf,
}

/// Who a session connects as.
pub enum As {
    /// This device's key: what the cluster knows it by once it's logged in.
    Device,
    /// A device key held somewhere else than beside the client file: the
    /// iOS app's, in the Keychain, or the pairing key its QR code carried.
    Key(Box<SecretKey>),
    /// An operator key, which nodes admit as an admin from their config alone
    /// (§4.4): before anyone has logged in, or with the cluster's database down.
    Operator(Box<SecretKey>),
}

impl Session {
    /// Load `context` (or the file's `current`) and bind a client endpoint.
    /// Clients need no home relay or listener: they reach a node through its
    /// relay and the node answers over the same path.
    pub async fn open(path: &Path, context: Option<&str>, who: As) -> anyhow::Result<Self> {
        let context = load_context(path, context)?;
        Self::with_context(context, path, who).await
    }

    /// A session with no client file, for nodes reached by ticket.
    pub async fn detached(key: SecretKey) -> anyhow::Result<Self> {
        Self::with_context(
            Context {
                name: String::new(),
                nodes: Vec::new(),
                org: None,
                project: None,
                ..Default::default()
            },
            Path::new(""),
            As::Operator(Box::new(key)),
        )
        .await
    }

    /// A session to `nodes`, as a key the client file doesn't hold: an
    /// enrollment or pairing link's (§18.3), before the client file names
    /// the cluster.
    pub async fn reach(nodes: Vec<NodeRef>, key: SecretKey) -> anyhow::Result<Self> {
        Self::with_context(
            Context {
                name: String::new(),
                nodes,
                org: None,
                project: None,
                ..Default::default()
            },
            Path::new(""),
            As::Key(Box::new(key)),
        )
        .await
    }

    async fn with_context(context: Context, path: &Path, who: As) -> anyhow::Result<Self> {
        let (key, as_operator) = match who {
            As::Device => (device_key(path)?, false),
            As::Key(key) => (*key, false),
            As::Operator(key) => (*key, true),
        };
        let endpoint = bind(key, &Options::default()).await?;
        Ok(Self {
            endpoint,
            context,
            as_operator,
            client_file: path.to_path_buf(),
        })
    }

    /// No node answered: if the cluster publishes a well-known document, bring
    /// the client file up to date from it (§11.5) and say so.
    async fn unreachable(&self, e: anyhow::Error) -> anyhow::Error {
        if self.client_file.as_os_str().is_empty() || self.context.hooks.is_none() {
            return e;
        }
        match crate::wellknown::refresh(&self.client_file, &self.context).await {
            Ok(true) => e.context(format!(
                "no node answered, and the cluster's well-known document had new addresses for {}: updated {}; run that again",
                self.context.name,
                self.client_file.display()
            )),
            Ok(false) => e,
            Err(w) => e.context(format!("and the cluster's well-known document: {w:#}")),
        }
    }

    /// Call the cluster API on `node` (default: the first node that answers)
    /// and decode the JSON response. Non-2xx responses become errors carrying
    /// the problem detail.
    pub async fn call<T: DeserializeOwned>(
        &self,
        node: Option<&str>,
        method: Method,
        path: &str,
        body: Option<&serde_json::Value>,
    ) -> anyhow::Result<T> {
        self.call_on(API_ALPN, node, method, path, body).await
    }

    /// Call the node API (§5.4) on `node`, or the first node that answers.
    pub async fn call_node<T: DeserializeOwned>(
        &self,
        node: Option<&str>,
        method: Method,
        path: &str,
        body: Option<&serde_json::Value>,
    ) -> anyhow::Result<T> {
        self.call_on(NODE_ALPN, node, method, path, body).await
    }

    /// GET a node API response, keeping non-2xx bodies such as degraded health.
    pub async fn get_node(
        &self,
        node: &NodeRef,
        path: &str,
    ) -> anyhow::Result<hyper::Response<hyper::body::Bytes>> {
        let client = self
            .client(node, NODE_ALPN)
            .await
            .map_err(|e| enrollment_hint(e, &node.name, self.as_operator))?;
        client
            .get(path)
            .await
            .map_err(|e| enrollment_hint(e, &node.name, self.as_operator))
    }

    pub async fn call_on<T: DeserializeOwned>(
        &self,
        alpn: &[u8],
        node: Option<&str>,
        method: Method,
        path: &str,
        body: Option<&serde_json::Value>,
    ) -> anyhow::Result<T> {
        let names: Vec<String> = node.into_iter().map(str::to_owned).collect();
        let mut last = None;
        for node in self.nodes(&names)? {
            match self.client(&node, alpn).await {
                Ok(client) => {
                    let body = body.map(serde_json::to_vec).transpose()?;
                    let resp = client
                        .request(method.clone(), path, body)
                        .await
                        .map_err(|e| enrollment_hint(e, &node.name, self.as_operator))?;
                    if !resp.status().is_success() {
                        return Err(anyhow::Error::new(anastro_dwfsd::control::Status {
                            code: resp.status(),
                            detail: problem(resp.status().as_u16(), resp.body()),
                        })
                        .context(node.name));
                    }
                    let bytes: &[u8] = if resp.body().is_empty() {
                        b"null"
                    } else {
                        resp.body()
                    };
                    return serde_json::from_slice(bytes)
                        .with_context(|| format!("decoding the response to {path}"));
                }
                Err(e) => last = Some(enrollment_hint(e, &node.name, self.as_operator)),
            }
        }
        match last {
            Some(e) => Err(self.unreachable(e).await),
            None => Err(anyhow::anyhow!("context has no nodes")),
        }
    }

    /// GET a node API path whose body is a stream (Server-Sent Events).
    pub async fn stream_node(&self, node: &str, path: &str) -> anyhow::Result<Incoming> {
        let node = self.nodes(&[node.to_owned()])?.pop().expect("one node");
        let client = self
            .client(&node, NODE_ALPN)
            .await
            .map_err(|e| enrollment_hint(e, &node.name, self.as_operator))?;
        let resp = client
            .request_streaming(Method::GET, path, None)
            .await
            .map_err(|e| enrollment_hint(e, &node.name, self.as_operator))?;
        if !resp.status().is_success() {
            let status = resp.status().as_u16();
            let body = http_body_util::BodyExt::collect(resp.into_body())
                .await?
                .to_bytes();
            bail!("{}: {}", node.name, problem(status, &body));
        }
        Ok(resp.into_body())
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

    pub async fn client(&self, node: &NodeRef, alpn: &[u8]) -> anyhow::Result<Client> {
        let mut addr = EndpointAddr::new(node.node_id)
            .with_addrs(node.addrs.iter().copied().map(TransportAddr::Ip));
        if let Some(relay) = &node.relay {
            addr = addr.with_relay_url(relay.clone());
        }
        let client =
            tokio::time::timeout(CONNECT_TIMEOUT, Client::connect(&self.endpoint, addr, alpn))
                .await
                .with_context(|| format!("{}: timed out connecting", node.name))??;
        // An operator or deploy key proves the session with ML-DSA too (§4.4).
        if self.as_operator {
            return client.proving(self.endpoint.secret_key());
        }
        Ok(client)
    }

    pub fn context(&self) -> &Context {
        &self.context
    }

    pub async fn close(self) {
        self.endpoint.close().await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn api_keys_round_trip_and_select_the_identity() {
        let key = SecretKey::generate();
        let secret = format_api_key(&key);
        assert!(secret.starts_with(API_KEY_PREFIX));
        assert_eq!(
            parse_api_key(&format!(" {secret}\n")).unwrap().public(),
            key.public()
        );
        assert!(parse_api_key(&secret.replace(API_KEY_PREFIX, "anastro_at_")).is_err());
        assert!(parse_api_key(&secret[..secret.len() - 2]).is_err());

        // A key file wins over ANASTRO_KEY; neither means this device.
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("ci.key");
        let other = SecretKey::generate();
        std::fs::write(&file, format!("{}\n", format_api_key(&other))).unwrap();
        let picked = |f: Option<&Path>, env: Option<&str>| {
            api_key_from(f, env.map(str::to_owned)).map(|k| k.map(|k| k.public()))
        };
        assert_eq!(
            picked(Some(&file), Some(&secret)).unwrap(),
            Some(other.public())
        );
        assert_eq!(picked(None, Some(&secret)).unwrap(), Some(key.public()));
        assert_eq!(picked(None, Some("  ")).unwrap(), None);
        assert_eq!(picked(None, None).unwrap(), None);
        assert!(picked(None, Some("nonsense")).is_err());
    }
}
