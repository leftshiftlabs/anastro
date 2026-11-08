//! What `machined` hands the host agent on a worker node (§2.3, §5.1). The
//! host agent has an iroh key of its own; the node vouches for it by signing
//! [`node_proof_message`] of its endpoint ID with the node's key, which `apid`
//! checks against the node's endpoint in the signed cluster config when the
//! host agent registers. `machined` also names the control-plane nodes to
//! register with, from the config it runs: the host agent reads no cluster
//! config of its own.

use std::net::SocketAddr;
use std::path::Path;

use anastro_agent_proto::node_proof_message;
use anastro_iroh_transport::{EndpointId, SecretKey, Signature};
use anyhow::Context;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NodeProof {
    /// The Anastro node the host agent runs on.
    pub node: String,
    /// The node's endpoint ID: the key that signed `node_proof`.
    pub node_endpoint: String,
    /// The host agent endpoint `node_proof` vouches for.
    pub host_endpoint: String,
    /// Ed25519 over [`node_proof_message`]`(host_endpoint)`, hex.
    pub node_proof: String,
    /// Where `anastro/agent/1` is served, this node first if it's one.
    pub control_plane: Vec<ControlPlaneNode>,
    /// The node's home relay (§11.3), which the host agent's endpoint uses too.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relay_url: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ControlPlaneNode {
    pub name: String,
    pub endpoint_id: String,
    /// Direct address hints.
    pub addrs: Vec<SocketAddr>,
    /// Its relay (`node.iroh.relay_url`), for a host that can't reach it
    /// directly (§11.4).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relay_url: Option<String>,
}

impl NodeProof {
    pub fn sign(
        node_key: &SecretKey,
        node: &str,
        host_endpoint: EndpointId,
        control_plane: Vec<ControlPlaneNode>,
        relay_url: Option<String>,
    ) -> Self {
        let host_endpoint = host_endpoint.to_string();
        let sig = node_key.sign(&node_proof_message(&host_endpoint));
        Self {
            node: node.to_owned(),
            node_endpoint: node_key.public().to_string(),
            node_proof: data_encoding::HEXLOWER.encode(&sig.to_bytes()),
            host_endpoint,
            control_plane,
            relay_url,
        }
    }

    /// The signature checks out for `host`, under the node's key.
    pub fn verify(&self, host: EndpointId) -> anyhow::Result<()> {
        anyhow::ensure!(
            self.host_endpoint == host.to_string(),
            "it vouches for {}, not this host agent ({host})",
            self.host_endpoint
        );
        let node: EndpointId = self.node_endpoint.parse().context("node_endpoint")?;
        let bytes = data_encoding::HEXLOWER
            .decode(self.node_proof.as_bytes())
            .context("node_proof: hex")?;
        let bytes: [u8; 64] = bytes
            .try_into()
            .map_err(|_| anyhow::anyhow!("node_proof: not 64 bytes"))?;
        node.verify(
            &node_proof_message(&self.host_endpoint),
            &Signature::from_bytes(&bytes),
        )
        .context("node_proof: bad signature")
    }

    pub fn read(path: &Path) -> anyhow::Result<Option<Self>> {
        match std::fs::read(path) {
            Ok(bytes) => Ok(Some(
                serde_json::from_slice(&bytes)
                    .with_context(|| format!("parsing {}", path.display()))?,
            )),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e).with_context(|| format!("reading {}", path.display())),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signs_and_verifies() {
        let node = SecretKey::generate();
        let host = SecretKey::generate().public();
        let proof = NodeProof::sign(&node, "cp1", host, Vec::new(), None);
        proof.verify(host).unwrap();
        assert!(proof.verify(SecretKey::generate().public()).is_err());
        let mut forged = proof.clone();
        forged.node_endpoint = SecretKey::generate().public().to_string();
        assert!(forged.verify(host).is_err());
        let text = serde_json::to_string(&proof).unwrap();
        assert_eq!(serde_json::from_str::<NodeProof>(&text).unwrap(), proof);
    }
}
