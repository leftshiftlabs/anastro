//! The forwarder to a `garage` store's gateways (§12.5): every node that uses
//! the store reaches it at `127.0.0.1:7448`, and `machined` carries each
//! connection as it is to a storage node's gateway over `anastro/objects/1`,
//! or, on a storage node, to its own. The bytes pass unchanged, so the
//! gateway checks the signature its client made for this address. It reads
//! the running config for each connection, so a store or a storage role
//! applied later needs no restart.

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use anastro_api::node::ConfigStore;
use anastro_iroh_transport::{EndpointAddr, EndpointId, RelayUrl, Streams, TransportAddr};
use tokio::io::AsyncWriteExt;
use tokio::net::{TcpListener, TcpStream, UnixStream};
use tokio::sync::Semaphore;

/// Where clients reach the store, from `GARAGE_FORWARD_URL`.
fn listen() -> SocketAddr {
    anastro_config::GARAGE_FORWARD_URL
        .trim_start_matches("http://")
        .parse()
        .expect("a socket address")
}

pub struct Forwarder {
    pub streams: Streams,
    pub store: Arc<ConfigStore>,
    /// The iroh port every node listens on, for direct addresses.
    pub iroh_port: u16,
    /// A storage node's own gateway's socket.
    pub local: PathBuf,
}

impl Forwarder {
    pub fn spawn(self) {
        let this = Arc::new(self);
        tokio::spawn(async move {
            let listener = loop {
                match TcpListener::bind(listen()).await {
                    Ok(l) => break l,
                    Err(e) => {
                        tracing::warn!(addr = %listen(), error = %e, "binding the objects forwarder");
                        tokio::time::sleep(Duration::from_secs(5)).await;
                    }
                }
            };
            tracing::info!(addr = %listen(), "forwarding to the garage store's gateways");
            let connections = Arc::new(Semaphore::new(anastro_objects::DEFAULT_CONNECTIONS));
            loop {
                let Ok((tcp, _)) = listener.accept().await else {
                    continue;
                };
                let Ok(connection) = connections.clone().try_acquire_owned() else {
                    tracing::debug!("objects loopback connection budget exhausted");
                    continue;
                };
                let this = this.clone();
                tokio::spawn(async move {
                    let _connection = connection;
                    if let Err(e) = this.carry(tcp).await {
                        tracing::warn!(error = format!("{e:#}"), "forwarding to a gateway");
                    }
                });
            }
        });
    }

    async fn carry(&self, mut tcp: TcpStream) -> anyhow::Result<()> {
        let cfg = self.store.config();
        anyhow::ensure!(
            cfg.as_ref()
                .and_then(anastro_config::garage_store)
                .is_some(),
            "the config has no garage store"
        );
        let storage = cfg
            .as_ref()
            .and_then(|c| c.node.as_ref())
            .is_some_and(|n| n.roles.contains(&anastro_config::Role::Storage));
        if storage {
            let socket = &self.local;
            // As `Handler::Forward` hands the gateway a stream: a line with its
            // peer, here this node.
            let mut local = UnixStream::connect(socket).await?;
            local
                .write_all(format!("{}\n", self.streams.id()).as_bytes())
                .await?;
            tokio::io::copy_bidirectional(&mut tcp, &mut local).await?;
            return Ok(());
        }
        let mut last = None;
        for addr in self.gateways() {
            match self.streams.open(addr).await {
                Ok(mut remote) => {
                    tokio::io::copy_bidirectional(&mut tcp, &mut remote)
                        .await
                        .ok();
                    return Ok(());
                }
                Err(e) => last = Some(e),
            }
        }
        Err(last.unwrap_or_else(|| anyhow::anyhow!("no storage node's endpoint is known")))
    }

    /// The storage nodes' endpoints the signed config names, with their
    /// addresses and relays.
    fn gateways(&self) -> Vec<EndpointAddr> {
        let (Some(signed), Some(cfg)) = (self.store.signed(), self.store.config()) else {
            return Vec::new();
        };
        cfg.storage_nodes
            .iter()
            .filter_map(|(name, node)| {
                let id: EndpointId = signed.endpoints.get(name)?.parse().ok()?;
                let mut addrs = Vec::new();
                if let Some(ip) = node.address.as_deref().and_then(|a| a.parse().ok()) {
                    addrs.push(TransportAddr::Ip(SocketAddr::new(ip, self.iroh_port)));
                }
                if let Some(url) = node
                    .relay_url
                    .as_deref()
                    .and_then(|u| u.parse::<RelayUrl>().ok())
                {
                    addrs.push(TransportAddr::Relay(url));
                }
                Some(EndpointAddr::new(id).with_addrs(addrs))
            })
            .collect()
    }
}
