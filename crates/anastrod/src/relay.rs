use std::collections::BTreeSet;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use anastro_api::node::ConfigStore;
use anastro_iroh_transport::{EndpointId, Enrolled, Relay, Vouch, write_atomic};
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

    /// The config's operator keys, as machined renders them: allowed too.
    #[arg(long, env = "ANASTRO_RELAY_OPERATORS")]
    operators: Option<PathBuf>,

    /// The cluster's nodes' endpoints, as machined renders them from its
    /// signed config: a host agent one of them vouches for is let in before
    /// it has registered (§11.4).
    #[arg(long, env = "ANASTRO_RELAY_NODES")]
    nodes: Option<PathBuf>,
}

pub async fn run(args: Args) -> anyhow::Result<()> {
    let mut allowed = Enrolled::watch_file(args.enrolled);
    if let Some(operators) = args.operators {
        allowed = allowed.union(Enrolled::watch_file(operators));
    }
    let vouch = args
        .nodes
        .map(|path| vouched_by(Enrolled::watch_file(path)));
    let relay = Relay::spawn_vouched(args.listen, allowed, vouch)
        .await
        .with_context(|| format!("starting relay on {}", args.listen))?;
    tracing::info!(addr = ?relay.http_addr(), "relay listening");
    crate::shutdown_signal().await;
    relay.shutdown().await
}

/// Lets in a host agent whose token is one of `nodes`' proofs for it.
fn vouched_by(nodes: Enrolled) -> Vouch {
    Arc::new(move |host: &EndpointId, token: &str| {
        let Some((node, proof)) = anastro_agent_proto::parse_relay_token(token) else {
            return false;
        };
        node.parse::<EndpointId>()
            .is_ok_and(|id| nodes.contains(&id))
            && anastro_api::agent::proof_holds(node, host, proof)
    })
}

/// Keep `path` listing the endpoints of the nodes the running config names,
/// for the relay (§11.4). A control-plane node's config names every node.
pub fn spawn_nodes_file(store: Arc<ConfigStore>, path: PathBuf) {
    tokio::spawn(async move {
        let mut last = None;
        loop {
            let ids: BTreeSet<String> = store
                .signed()
                .map(|s| s.endpoints.into_values().collect())
                .unwrap_or_default();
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
        let vouch = vouched_by(Enrolled::fixed([node.public()]));
        assert!(vouch(&host, &token));
        assert!(
            !vouch(&SecretKey::generate().public(), &token),
            "another host"
        );
        assert!(!vouch(&host, "garbage"));
        let stranger = vouched_by(Enrolled::fixed([SecretKey::generate().public()]));
        assert!(!stranger(&host, &token), "a node the config doesn't name");
    }
}
