//! `anastrod relay` (§11.3): an iroh relay for enrolled endpoints only.
//!
//! Plain HTTP on the private network; Cloudflare Tunnel terminates TLS and routes
//! this node's relay hostname here. The relay holds no keys and sees only
//! QUIC-encrypted datagrams between endpoints that both proved their keys to it.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use iroh::EndpointId;
use iroh_relay::server::{
    Access, AccessControl, ClientRequest, ConnectionId, RelayConfig, Server, ServerConfig,
};

use crate::{Denied, Enrolled};

/// Admits an endpoint that isn't enrolled by the token it presents
/// ([`crate::bind_vouched`]): whether `token` vouches for `endpoint`. A host
/// agent that hasn't registered yet comes in this way, with its node's
/// proof (§11.4).
pub type Vouch = Arc<dyn Fn(&EndpointId, &str) -> bool + Send + Sync>;

pub struct Relay {
    server: Server,
    revalidate: Option<tokio::task::JoinHandle<()>>,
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
        Self::spawn_guarded(listen, enrolled, vouch, None).await
    }

    /// Also enforce a fresh denial snapshot before either enrollment or proof.
    pub async fn spawn_guarded(
        listen: SocketAddr,
        enrolled: Enrolled,
        vouch: Option<Vouch>,
        denied: Option<Denied>,
    ) -> anyhow::Result<Self> {
        Self::spawn_guarded_with_recovery(listen, enrolled, vouch, denied, Enrolled::fixed([]))
            .await
    }

    /// Keep signed-config operator/node keys reachable before the database is
    /// unsealed. This exception never admits a host agent by its node's proof.
    pub async fn spawn_guarded_with_recovery(
        listen: SocketAddr,
        enrolled: Enrolled,
        vouch: Option<Vouch>,
        denied: Option<Denied>,
        recovery: Enrolled,
    ) -> anyhow::Result<Self> {
        let access = Arc::new(EnrolledOnly {
            enrolled,
            recovery,
            vouch,
            denied,
            connections: Mutex::new(HashMap::new()),
        });
        let mut relay = RelayConfig::new(listen);
        relay.access = access.clone();
        let mut config = ServerConfig::default();
        config.relay = Some(relay);
        let server = Server::spawn(config).await?;

        // Revocation applies to live connections, not just new ones.
        let mut revalidate = None;
        if let Some(service) = server.relay_service() {
            let clients = service.clients().clone();
            revalidate = Some(tokio::spawn(async move {
                loop {
                    tokio::time::sleep(Duration::from_secs(1)).await;
                    // Revalidate proof-only connections too, and retry until
                    // on_disconnect removes them. Admission precedes client
                    // registration, so a one-shot disconnect can race it.
                    for (connection, (id, token)) in access.connections.lock().unwrap().iter() {
                        if !access.allows(id, token.as_deref()) {
                            clients.disconnect(*id, Some(*connection));
                        }
                    }
                }
            }));
        }
        Ok(Self { server, revalidate })
    }

    pub fn http_addr(&self) -> Option<SocketAddr> {
        self.server.http_addr()
    }

    pub async fn shutdown(mut self) -> anyhow::Result<()> {
        if let Some(task) = self.revalidate.take() {
            task.abort();
        }
        self.server.shutdown().await?;
        Ok(())
    }
}

struct EnrolledOnly {
    enrolled: Enrolled,
    recovery: Enrolled,
    vouch: Option<Vouch>,
    denied: Option<Denied>,
    connections: Mutex<HashMap<ConnectionId, (EndpointId, Option<String>)>>,
}

impl std::fmt::Debug for EnrolledOnly {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EnrolledOnly")
            .field("vouch", &self.vouch.is_some())
            .finish_non_exhaustive()
    }
}

impl EnrolledOnly {
    fn allows(&self, id: &EndpointId, token: Option<&str>) -> bool {
        let recovery = self.recovery.contains(id);
        self.denied
            .as_ref()
            .is_none_or(|d| d.allows_with_recovery(id, recovery))
            && (recovery
                || self.enrolled.contains(id)
                || matches!((&self.vouch, token), (Some(vouch), Some(token)) if vouch(id, token)))
    }
}

impl AccessControl for EnrolledOnly {
    async fn on_connect(&self, request: &ClientRequest) -> Access {
        // The handshake has proven key possession; revocation takes precedence
        // over enrollment and over a still-valid bootstrap proof.
        let id = request.endpoint_id();
        let token = request.auth_token().map(|t| t.to_string());
        if self.allows(&id, token.as_deref()) {
            self.connections
                .lock()
                .unwrap()
                .insert(request.connection_id(), (id, token));
            Access::Allow
        } else {
            Access::Deny {
                reason: Some("not enrolled or revoked".into()),
            }
        }
    }

    fn on_disconnect(&self, _endpoint: EndpointId, connection: ConnectionId) {
        self.connections.lock().unwrap().remove(&connection);
    }
}
