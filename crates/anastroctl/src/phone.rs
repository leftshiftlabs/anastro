//! The code that connects a phone (§15.7): `anastro://enroll#<payload>`, the
//! payload base64url JSON of everything the app needs to reach the cluster
//! and sign in. That's a pairing key, good for ten minutes and only to swap
//! in the phone's own, the name of the cluster, and its nodes, each by its
//! key, its relay and the addresses it may answer on directly. The web UI
//! (`web/src/lib/phone-link.ts`) and `anastroctl account device connect-phone` make
//! it; the app reads it.

use anastro_iroh_transport::SecretKey;
use anyhow::{Context as _, bail};
use serde::{Deserialize, Serialize};

use crate::remote::NodeRef;

pub const SCHEME: &str = "anastro";
const VERSION: u32 = 1;

#[derive(Debug, Serialize, Deserialize)]
pub struct Payload {
    pub v: u32,
    /// The pairing key's Ed25519 seed, 32 bytes, base64url.
    pub key: String,
    /// What the phone's client file calls the cluster.
    pub context: String,
    pub nodes: Vec<Node>,
    /// The cluster's operator keys and the tunnel's hooks hostname, which the
    /// client pins to trust the cluster's well-known document later (§11.5).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub operator_keys: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hooks: Option<String>,
}

/// A node as a client file names it (§5.5).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Node {
    pub name: String,
    pub node_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relay: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub addrs: Vec<String>,
}

impl From<&NodeRef> for Node {
    fn from(n: &NodeRef) -> Self {
        Self {
            name: n.name.clone(),
            node_id: n.node_id.to_string(),
            relay: n.relay.as_ref().map(ToString::to_string),
            addrs: n.addrs.iter().map(ToString::to_string).collect(),
        }
    }
}

impl Payload {
    pub fn new(key: &SecretKey, context: &str, nodes: Vec<Node>) -> Self {
        Self {
            v: VERSION,
            key: data_encoding::BASE64URL_NOPAD.encode(&key.to_bytes()),
            context: context.to_owned(),
            nodes,
            operator_keys: Vec::new(),
            hooks: None,
        }
    }

    /// Carry what the issuing client pins for the cluster (§11.5).
    pub fn pinning(mut self, context: &crate::remote::Context) -> Self {
        self.operator_keys = context.operator_keys.clone();
        self.hooks = context.hooks.clone();
        self
    }

    /// The link the QR code carries. Everything is in the fragment, which a
    /// link handler never sends anywhere.
    pub fn link(&self) -> String {
        let json = serde_json::to_vec(self).expect("serializable");
        format!(
            "{SCHEME}://enroll#{}",
            data_encoding::BASE64URL_NOPAD.encode(&json)
        )
    }

    /// Read a link's fragment.
    pub fn parse(fragment: &str) -> anyhow::Result<Self> {
        let json = data_encoding::BASE64URL_NOPAD
            .decode(fragment.as_bytes())
            .context("the code isn't base64url")?;
        let payload: Self = serde_json::from_slice(&json).context("reading the code")?;
        if payload.v != VERSION {
            bail!(
                "this code is from a newer Anastro (v{}); update the app",
                payload.v
            );
        }
        if payload.nodes.is_empty() {
            bail!("the code names no nodes");
        }
        if payload.context.is_empty() || payload.context.contains(['"', '\n']) {
            bail!("the code's cluster name isn't usable");
        }
        Ok(payload)
    }

    pub fn key(&self) -> anyhow::Result<SecretKey> {
        let seed: [u8; 32] = data_encoding::BASE64URL_NOPAD
            .decode(self.key.as_bytes())
            .ok()
            .and_then(|k| k.try_into().ok())
            .context("the code's key isn't 32 bytes")?;
        Ok(SecretKey::from_bytes(&seed))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn encode(json: serde_json::Value) -> String {
        data_encoding::BASE64URL_NOPAD.encode(json.to_string().as_bytes())
    }

    #[test]
    fn round_trips() {
        let key = SecretKey::generate();
        let nodes = vec![Node {
            name: "cp1".into(),
            node_id: "ab".into(),
            relay: Some("http://10.0.0.1:3340/".into()),
            addrs: vec!["10.0.0.1:7444".into()],
        }];
        let link = Payload::new(&key, "home", nodes).link();
        let p = Payload::parse(link.strip_prefix("anastro://enroll#").unwrap()).unwrap();
        assert_eq!((p.context.as_str(), p.nodes[0].addrs.len()), ("home", 1));
        assert_eq!(p.key().unwrap().public(), key.public());
    }

    #[test]
    fn reads_a_code_without_addresses() {
        let p = Payload::parse(&encode(serde_json::json!({
            "v": 1,
            "key": "a",
            "context": "home",
            "nodes": [{ "name": "cp1", "node_id": "ab", "relay": "https://r.example.com" }],
        })))
        .unwrap();
        assert!(p.nodes[0].addrs.is_empty());
        assert!(p.key().is_err());
    }

    #[test]
    fn refuses_what_it_cant_use() {
        let code = |v: serde_json::Value| {
            Payload::parse(&encode(v))
                .map(|_| ())
                .unwrap_err()
                .to_string()
        };
        assert!(
            code(serde_json::json!({ "v": 2, "key": "", "context": "x", "nodes": [] }))
                .contains("newer")
        );
        assert!(
            code(serde_json::json!({ "v": 1, "key": "", "context": "x", "nodes": [] }))
                .contains("no nodes")
        );
        assert!(Payload::parse("not base64!").is_err());
    }
}
