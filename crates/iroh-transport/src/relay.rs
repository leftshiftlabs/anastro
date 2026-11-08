//! `anastrod relay` (§11.3): an iroh relay for enrolled endpoints only.
//!
//! Plain HTTP on the private network; Cloudflare Tunnel terminates TLS and routes
//! this node's relay hostname here. The relay holds no keys and sees only
//! QUIC-encrypted datagrams between endpoints that both proved their keys to it.

use std::net::SocketAddr;
use std::sync::Arc;

use iroh::EndpointId;
use iroh_relay::server::{Access, AccessControl, ClientRequest, RelayConfig, Server, ServerConfig};

use crate::Enrolled;

/// Admits an endpoint that isn't enrolled by the token it presents
/// ([`crate::bind_vouched`]): whether `token` vouches for `endpoint`. A host
/// agent that hasn't registered yet comes in this way, with its node's
/// proof (§11.4).
pub type Vouch = Arc<dyn Fn(&EndpointId, &str) -> bool + Send + Sync>;

pub struct Relay {
    server: Server,
}

impl Relay {
    pub async fn spawn(listen: SocketAddr, enrolled: Enrolled) -> anyhow::Result<Self> {
        Self::spawn_vouched(listen, enrolled, None).await
    }

    /// [`Relay::spawn`], also admitting endpoints `vouch` lets in.
    pub async fn spawn_vouched(
        listen: SocketAddr,
        enrolled: Enrolled,
        vouch: Option<Vouch>,
    ) -> anyhow::Result<Self> {
        let mut relay = RelayConfig::new(listen);
        relay.access = Arc::new(EnrolledOnly {
            enrolled: enrolled.clone(),
            vouch,
        });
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

struct EnrolledOnly {
    enrolled: Enrolled,
    vouch: Option<Vouch>,
}

impl std::fmt::Debug for EnrolledOnly {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EnrolledOnly")
            .field("vouch", &self.vouch.is_some())
            .finish_non_exhaustive()
    }
}

impl AccessControl for EnrolledOnly {
    async fn on_connect(&self, request: &ClientRequest) -> Access {
        // The relay handshake has already proven possession of this key.
        let id = request.endpoint_id();
        if self.enrolled.contains(&id) {
            return Access::Allow;
        }
        if let (Some(vouch), Some(token)) = (&self.vouch, request.auth_token())
            && vouch(&id, &token)
        {
            tracing::info!(endpoint = %id.fmt_short(), "relay: admitted a vouched-for endpoint");
            return Access::Allow;
        }
        tracing::info!(endpoint = %id.fmt_short(), "relay: denied unenrolled endpoint");
        Access::Deny {
            reason: Some("not enrolled".into()),
        }
    }
}
