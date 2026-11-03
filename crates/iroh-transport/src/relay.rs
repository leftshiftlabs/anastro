//! `anastrod relay` (§11.3): an iroh relay for enrolled endpoints only.
//!
//! Plain HTTP on the private network; Cloudflare Tunnel terminates TLS and routes
//! this node's relay hostname here. The relay holds no keys and sees only
//! QUIC-encrypted datagrams between endpoints that both proved their keys to it.

use std::net::SocketAddr;
use std::sync::Arc;

use iroh_relay::server::{Access, AccessControl, ClientRequest, RelayConfig, Server, ServerConfig};

use crate::Enrolled;

pub struct Relay {
    server: Server,
}

impl Relay {
    pub async fn spawn(listen: SocketAddr, enrolled: Enrolled) -> anyhow::Result<Self> {
        let mut relay = RelayConfig::new(listen);
        relay.access = Arc::new(EnrolledOnly(enrolled.clone()));
        let mut config = ServerConfig::default();
        config.relay = Some(relay);
        let server = Server::spawn(config).await?;

        // Revocation applies to live connections, not just new ones.
        if let Some(service) = server.relay_service() {
            let clients = service.clients().clone();
            let mut changes = enrolled.subscribe();
            let mut current = changes.borrow_and_update().clone();
            tokio::spawn(async move {
                while changes.changed().await.is_ok() {
                    let next = changes.borrow_and_update().clone();
                    for id in current.difference(&next) {
                        if clients.disconnect(*id, None) {
                            tracing::info!(endpoint = %id.fmt_short(), "disconnected revoked endpoint");
                        }
                    }
                    current = next;
                }
            });
        }
        Ok(Self { server })
    }

    pub fn http_addr(&self) -> Option<SocketAddr> {
        self.server.http_addr()
    }

    pub async fn shutdown(self) -> anyhow::Result<()> {
        self.server.shutdown().await?;
        Ok(())
    }
}

#[derive(Debug)]
struct EnrolledOnly(Enrolled);

impl AccessControl for EnrolledOnly {
    async fn on_connect(&self, request: &ClientRequest) -> Access {
        // The relay handshake has already proven possession of this key.
        let id = request.endpoint_id();
        if self.0.contains(&id) {
            Access::Allow
        } else {
            tracing::info!(endpoint = %id.fmt_short(), "relay: denied unenrolled endpoint");
            Access::Deny {
                reason: Some("not enrolled".into()),
            }
        }
    }
}
