//! `machined`'s part in a worker node's host agent (§2.3, §5.1): the host
//! agent has a key of its own, and `machined` vouches for it with the node's,
//! naming the control plane to register with. It writes the proof once the
//! host agent has written its endpoint ID, and again whenever the config
//! changes what it says.

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use anastro_api::node::ConfigStore;
use anastro_api_types::SignedConfig;
use anastro_config::{Config, Role};
use anastro_hostagent::{ControlPlaneNode, NodeProof};
use anastro_iroh_transport::{self as iroh, EndpointId, SecretKey};
use anyhow::Context;

pub struct Proof {
    pub key: SecretKey,
    pub store: Arc<ConfigStore>,
    /// Where `machined` listens; the host agent reaches it on loopback.
    pub listen: SocketAddr,
    /// The host agent's `iroh.id`.
    pub id_file: PathBuf,
    pub proof_file: PathBuf,
}

impl Proof {
    pub fn spawn(self) {
        tokio::spawn(async move {
            let mut said = None;
            loop {
                if let Err(e) = self.write() {
                    let e = format!("{e:#}");
                    if said.as_ref() != Some(&e) {
                        tracing::error!(error = e, "writing the host agent's node proof");
                        said = Some(e);
                    }
                }
                tokio::time::sleep(Duration::from_secs(2)).await;
            }
        });
    }

    fn write(&self) -> anyhow::Result<()> {
        let Some(cfg) = self.store.config() else {
            return Ok(());
        };
        let Some(node) = cfg
            .node
            .as_ref()
            .filter(|n| n.roles.contains(&Role::Worker))
        else {
            return Ok(());
        };
        let id: EndpointId = match std::fs::read_to_string(&self.id_file) {
            Ok(s) => s.trim().parse().context("the host agent's endpoint ID")?,
            // Not started yet.
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(e).context(format!("reading {}", self.id_file.display())),
        };
        let proof = NodeProof::sign(
            &self.key,
            &node.name,
            id,
            control_plane(
                &cfg,
                self.store.signed().as_ref(),
                self.key.public(),
                self.listen,
            ),
            node.iroh.relay_url.clone(),
        );
        let bytes = serde_json::to_vec_pretty(&proof)?;
        if std::fs::read(&self.proof_file).ok().as_deref() != Some(bytes.as_slice()) {
            iroh::write_atomic(&self.proof_file, &bytes, 0o644)
                .with_context(|| format!("writing {}", self.proof_file.display()))?;
            tracing::info!(host_endpoint = %id, "vouched for the host agent");
        }
        Ok(())
    }
}

/// Where `apid` serves `anastro/agent/1`: this node first, on loopback, if
/// it's a control-plane node; then the others the signed config names, at
/// their private addresses and through their relays (§11.4).
fn control_plane(
    cfg: &Config,
    signed: Option<&SignedConfig>,
    me: EndpointId,
    listen: SocketAddr,
) -> Vec<ControlPlaneNode> {
    let Some(node) = &cfg.node else {
        return Vec::new();
    };
    let relay = |name: &str| cfg.iroh.control_plane_relays.get(name).cloned();
    let mut out = Vec::new();
    if node.roles.contains(&Role::Controlplane) {
        let ip = match listen.ip() {
            ip if ip.is_unspecified() => IpAddr::V4(Ipv4Addr::LOCALHOST),
            ip => ip,
        };
        out.push(ControlPlaneNode {
            name: node.name.clone(),
            endpoint_id: me.to_string(),
            addrs: vec![SocketAddr::new(ip, listen.port())],
            relay_url: None,
        });
    }
    let members = cfg.network.private.as_ref().map(|p| &p.members);
    for (name, id) in signed.iter().flat_map(|s| &s.endpoints) {
        if *name == node.name || !cfg.cluster.control_plane.contains(name) {
            continue;
        }
        let addrs = members
            .and_then(|m| m.get(name)?.parse::<IpAddr>().ok())
            .map(|ip| SocketAddr::new(ip, listen.port()))
            .into_iter()
            .collect();
        out.push(ControlPlaneNode {
            name: name.clone(),
            endpoint_id: id.clone(),
            addrs,
            relay_url: relay(name),
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn signed(endpoints: &[(&str, &str)]) -> SignedConfig {
        SignedConfig {
            pq: None,
            config: String::new(),
            issued_at: 0,
            signer: String::new(),
            signature: String::new(),
            endpoints: endpoints
                .iter()
                .map(|(n, id)| (n.to_string(), id.to_string()))
                .collect(),
            wellknown: None,
        }
    }

    #[test]
    fn local_node_first_then_peers() {
        let cfg: Config = toml::from_str(
            r#"
            [cluster]
            name = "prod"
            id = "c_1"
            control_plane = ["cp1", "cp2"]
            [network.private]
            cidr = "10.0.0.0/24"
            members = { cp1 = "10.0.0.1", cp2 = "10.0.0.2" }
            [node]
            name = "cp1"
            roles = ["controlplane", "worker"]
            install_disk = "/dev/vda"
            "#,
        )
        .unwrap();
        let me = SecretKey::generate().public();
        let cp2 = SecretKey::generate().public().to_string();
        let signed = signed(&[("cp1", &me.to_string()), ("cp2", &cp2)]);
        let cps = control_plane(&cfg, Some(&signed), me, "0.0.0.0:7444".parse().unwrap());
        assert_eq!(
            cps,
            [
                ControlPlaneNode {
                    name: "cp1".into(),
                    endpoint_id: me.to_string(),
                    addrs: vec!["127.0.0.1:7444".parse().unwrap()],
                    relay_url: None,
                },
                ControlPlaneNode {
                    name: "cp2".into(),
                    endpoint_id: cp2,
                    addrs: vec!["10.0.0.2:7444".parse().unwrap()],
                    relay_url: None,
                },
            ]
        );
    }

    /// A worker elsewhere has no private address for the control plane: it
    /// reaches each node through its relay.
    #[test]
    fn a_remote_worker_goes_through_the_relays() {
        let cfg: Config = toml::from_str(
            r#"
            [cluster]
            name = "prod"
            id = "c_1"
            control_plane = ["cp1"]
            [iroh]
            run_relay = true
            control_plane_relays = { cp1 = "https://relay-1.example.com" }
            [node]
            name = "w1"
            roles = ["worker"]
            install_disk = "/dev/vda"
            "#,
        )
        .unwrap();
        let me = SecretKey::generate().public();
        let cp1 = SecretKey::generate().public().to_string();
        let signed = signed(&[("cp1", &cp1), ("w1", &me.to_string())]);
        let cps = control_plane(&cfg, Some(&signed), me, "0.0.0.0:7444".parse().unwrap());
        assert_eq!(
            cps,
            [ControlPlaneNode {
                name: "cp1".into(),
                endpoint_id: cp1,
                addrs: vec![],
                relay_url: Some("https://relay-1.example.com".into()),
            }]
        );
    }
}
