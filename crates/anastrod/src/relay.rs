use std::collections::{BTreeSet, HashSet};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use anastro_api::node::ConfigStore;
use anastro_iroh_transport::{Denied, EndpointId, Enrolled, Relay, SecretKey, Vouch, write_atomic};
use anyhow::Context;

#[derive(clap::Args)]
pub struct Args {
    /// Plain-HTTP listen address on the private network. cloudflared terminates
    /// TLS for this node's relay hostname and forwards here.
    #[arg(long, env = "ANASTRO_RELAY_LISTEN", default_value = "127.0.0.1:3340")]
    listen: SocketAddr,

    /// Endpoints allowed to use the relay (same file as apid's `--iroh-enrolled`).
    #[arg(long, env = "ANASTRO_IROH_ENROLLED")]
    enrolled: PathBuf,

    /// Fresh removed-host denial snapshot written by apid. Missing or stale
    /// state denies host-agent relay traffic until the primary can refresh it.
    #[arg(long, env = "ANASTRO_RELAY_DENIED")]
    denied: PathBuf,

    /// The config's operator keys, as machined renders them: allowed too.
    #[arg(long, env = "ANASTRO_RELAY_OPERATORS")]
    operators: Option<PathBuf>,

    /// The cluster's nodes' endpoints, as machined renders them from its
    /// signed config: a host agent one of them vouches for is let in before
    /// it has registered (§11.4).
    #[arg(long, env = "ANASTRO_RELAY_NODES")]
    nodes: Option<PathBuf>,

    /// The operator bundle's recovery key, as machined renders it: allowed
    /// too, for `anastroctl cluster recover` (§18.3).
    #[arg(long, env = "ANASTRO_RELAY_RECOVERY")]
    recovery: Option<PathBuf>,
}

pub async fn run(args: Args) -> anyhow::Result<()> {
    let allowed = Enrolled::watch_file(args.enrolled);
    let allowed = match args.recovery {
        Some(path) => allowed.union(Enrolled::watch_file(path)),
        None => allowed,
    };
    let operators = args
        .operators
        .map(Enrolled::watch_file)
        .unwrap_or_else(|| Enrolled::fixed([]));
    let nodes = args
        .nodes
        .map(Enrolled::watch_file)
        .unwrap_or_else(|| Enrolled::fixed([]));
    let recovery = operators.union(nodes.clone());
    let denied = Denied::watch_file(args.denied);
    let vouch = Some(vouched_by(nodes, Some(denied.clone())));
    let relay =
        Relay::spawn_guarded_with_recovery(args.listen, allowed, vouch, Some(denied), recovery)
            .await
            .with_context(|| format!("starting relay on {}", args.listen))?;
    tracing::info!(addr = ?relay.http_addr(), "relay listening");
    crate::shutdown_signal().await;
    relay.shutdown().await
}

/// Lets in a host agent whose token is one of `nodes`' proofs for it.
fn vouched_by(nodes: Enrolled, denied: Option<Denied>) -> Vouch {
    Arc::new(move |host: &EndpointId, token: &str| {
        let Some((node, proof)) = anastro_agent_proto::parse_relay_token(token) else {
            return false;
        };
        node.parse::<EndpointId>().is_ok_and(|id| {
            nodes.contains(&id) && denied.as_ref().is_none_or(|d| d.allows_proof_by(&id))
        }) && anastro_api::agent::proof_holds(node, host, proof)
    })
}

/// Keep `path` listing the endpoints of the nodes the running config names,
/// for the relay (§11.4). A control-plane node's config names every node.
pub fn spawn_nodes_file(store: Arc<ConfigStore>, path: PathBuf) {
    spawn_nodes_file_inner(store, path, None);
}

/// Keep the objects gateway's allowlist. Its local forwarder is admitted even
/// before the signed config pins endpoints. Derive that exception from the
/// node's private identity rather than accepting a caller-supplied string.
pub fn spawn_objects_nodes_file(store: Arc<ConfigStore>, path: PathBuf, key: &SecretKey) {
    spawn_nodes_file_inner(store, path, Some(key.public()));
}

fn nodes(
    signed: Option<&anastro_api_types::SignedConfig>,
    this: Option<EndpointId>,
) -> BTreeSet<String> {
    let mut ids: BTreeSet<String> = signed
        .into_iter()
        .flat_map(|signed| signed.endpoints.values().cloned())
        .collect();
    ids.extend(this.map(|id| id.to_string()));
    ids
}

/// The nodes the signed config names, following every apply: a storage
/// node's gateway admits them (§12.5), though only nodes that run `apid`
/// enroll themselves.
pub fn config_nodes(store: Arc<ConfigStore>) -> Enrolled {
    let ids = |store: &ConfigStore| -> HashSet<EndpointId> {
        nodes(store.signed().as_ref(), None)
            .iter()
            .filter_map(|id| id.parse().ok())
            .collect()
    };
    let (tx, rx) = tokio::sync::watch::channel(Arc::new(ids(&store)));
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_secs(2)).await;
            if tx.is_closed() {
                return;
            }
            let now = ids(&store);
            if **tx.borrow() != now {
                tx.send_replace(Arc::new(now));
            }
        }
    });
    Enrolled::from_receiver(rx)
}

fn spawn_nodes_file_inner(store: Arc<ConfigStore>, path: PathBuf, this: Option<EndpointId>) {
    tokio::spawn(async move {
        let mut last = None;
        loop {
            let signed = store.signed();
            let ids = nodes(signed.as_ref(), this);
            if last.as_ref() != Some(&ids) {
                let text = format!(
                    "# The nodes the signed config names, rendered by machined (§11.4)\n{}",
                    ids.iter().map(|id| format!("{id}\n")).collect::<String>()
                );
                match write_atomic(&path, text.as_bytes(), 0o644) {
                    Ok(()) => last = Some(ids),
                    Err(e) => {
                        tracing::error!(path = %path.display(), error = %e, "writing the relay's nodes")
                    }
                }
            }
            tokio::time::sleep(Duration::from_secs(2)).await;
        }
    });
}

/// Keep `path` listing only storage node identities, with their names and
/// Garage RPC addresses. `anastro-objects` uses the first field as its live
/// role allowlist and the full line to dial peers through `machined`.
pub fn spawn_storage_nodes_file(store: Arc<ConfigStore>, path: PathBuf, iroh_port: u16) {
    tokio::spawn(async move {
        let mut last = None;
        loop {
            let nodes = storage_nodes(&store, iroh_port);
            if last.as_ref() != Some(&nodes) {
                let text = format!(
                    "# Signed storage node identities, rendered by machined (§12.5)\n{}",
                    nodes
                        .iter()
                        .map(|(id, name, address)| format!("{id} {name} {address}\n"))
                        .collect::<String>()
                );
                match write_atomic(&path, text.as_bytes(), 0o644) {
                    Ok(()) => last = Some(nodes),
                    Err(e) => {
                        tracing::error!(path = %path.display(), error = %e, "writing storage nodes")
                    }
                }
            }
            tokio::time::sleep(Duration::from_secs(2)).await;
        }
    });
}

fn storage_nodes(store: &ConfigStore, iroh_port: u16) -> BTreeSet<(String, String, String)> {
    let Some((signed, cfg)) = store.signed_config() else {
        return BTreeSet::new();
    };
    storage_nodes_from(&signed, &cfg, iroh_port)
}

fn storage_nodes_from(
    signed: &anastro_api_types::SignedConfig,
    cfg: &anastro_config::Config,
    iroh_port: u16,
) -> BTreeSet<(String, String, String)> {
    cfg.storage_nodes
        .iter()
        .filter_map(|(name, node)| {
            Some((
                signed.endpoints.get(name)?.clone(),
                name.clone(),
                SocketAddr::new(node.address.as_deref()?.parse().ok()?, iroh_port).to_string(),
            ))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use anastro_iroh_transport::SecretKey;

    #[test]
    fn nodes_vouch_for_their_host_agents() {
        let node = SecretKey::generate();
        let host = SecretKey::generate().public();
        let sig = node.sign(&anastro_agent_proto::node_proof_message(&host.to_string()));
        let token = anastro_agent_proto::relay_token(
            &node.public().to_string(),
            &data_encoding::HEXLOWER.encode(&sig.to_bytes()),
        );
        let vouch = vouched_by(Enrolled::fixed([node.public()]), None);
        assert!(vouch(&host, &token));
        assert!(
            !vouch(&SecretKey::generate().public(), &token),
            "another host"
        );
        assert!(!vouch(&host, "garbage"));
        let stranger = vouched_by(Enrolled::fixed([SecretKey::generate().public()]), None);
        assert!(!stranger(&host, &token), "a node the config doesn't name");
    }

    #[test]
    fn objects_allowlist_adds_only_the_key_derived_local_identity() {
        let local = SecretKey::generate();
        let outsider = SecretKey::generate().public();
        let unpinned = anastro_api_types::SignedConfig {
            pq: None,
            config: String::new(),
            issued_at: 1,
            signer: String::new(),
            signature: String::new(),
            endpoints: Default::default(),
            wellknown: None,
        };

        let relay = nodes(Some(&unpinned), None);
        assert!(
            relay.is_empty(),
            "the general relay keeps signed-config admission"
        );

        let objects = nodes(Some(&unpinned), Some(local.public()));
        assert_eq!(objects, BTreeSet::from([local.public().to_string()]));
        assert!(!objects.contains(&outsider.to_string()));
    }

    #[test]
    fn storage_nodes_include_only_current_storage_identities() {
        let old = SecretKey::generate().public().to_string();
        let rotated = SecretKey::generate().public().to_string();
        let non_storage = SecretKey::generate().public().to_string();
        let mut cfg = anastro_config::Config::default();
        cfg.storage_nodes.insert(
            "s1".into(),
            anastro_config::StorageNode {
                address: Some("10.0.0.8".into()),
                relay_url: None,
                zone: "z1".into(),
            },
        );
        let mut signed = anastro_api_types::SignedConfig {
            pq: None,
            config: String::new(),
            issued_at: 1,
            signer: String::new(),
            signature: String::new(),
            endpoints: [("s1".into(), old.clone()), ("cp1".into(), non_storage)]
                .into_iter()
                .collect(),
            wellknown: None,
        };
        assert_eq!(
            super::storage_nodes_from(&signed, &cfg, 7444),
            [(old.clone(), "s1".into(), "10.0.0.8:7444".into())]
                .into_iter()
                .collect()
        );
        signed.endpoints.insert("s1".into(), rotated.clone());
        let after = super::storage_nodes_from(&signed, &cfg, 7444);
        assert!(after.iter().all(|(id, _, _)| id != &old));
        assert!(after.iter().any(|(id, _, _)| id == &rotated));
    }
    #[tokio::test]
    async fn removing_a_worker_revokes_its_proofs_without_revoking_the_node_identity() {
        use anastro_iroh_transport::render_denied;
        use std::collections::HashSet;
        let node = SecretKey::generate();
        let host = SecretKey::generate().public();
        let sig = node.sign(&anastro_agent_proto::node_proof_message(&host.to_string()));
        let token = anastro_agent_proto::relay_token(
            &node.public().to_string(),
            &data_encoding::HEXLOWER.encode(&sig.to_bytes()),
        );
        let path = std::env::temp_dir().join(format!("anastro-proof-denials-{host}"));
        write_atomic(
            &path,
            render_denied(&HashSet::new(), &HashSet::from([node.public()])).as_bytes(),
            0o644,
        )
        .unwrap();
        let denied = Denied::watch_file(path.clone());
        let vouch = vouched_by(Enrolled::fixed([node.public()]), Some(denied.clone()));
        assert!(
            denied.allows(&node.public()),
            "control-plane membership is independent of host-agent removal"
        );
        assert!(
            !vouch(&host, &token),
            "even an unlisted host endpoint cannot reuse the removed worker's proof"
        );
        write_atomic(
            &path,
            render_denied(&HashSet::new(), &HashSet::new()).as_bytes(),
            0o644,
        )
        .unwrap();
        tokio::time::sleep(Duration::from_millis(1150)).await;
        assert!(
            vouch(&host, &token),
            "explicit admission restores valid bootstrap proofs"
        );
        std::fs::remove_file(path).unwrap();
    }
}
