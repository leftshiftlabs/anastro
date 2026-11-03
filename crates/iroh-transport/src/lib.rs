//! HTTP over iroh (§5.3): each QUIC bidirectional stream carries one HTTP/1.1
//! connection, served by the same axum router as HTTPS. The ALPN selects the
//! router, and the peer's endpoint ID is injected into every request as [`Peer`].

mod enrolled;
mod relay;

use std::net::SocketAddr;
use std::path::Path;

use anyhow::Context;
use bytes::Bytes;
use http_body_util::{BodyExt, Full};
use hyper::body::Incoming;
use hyper_util::rt::TokioIo;
use iroh::RelayMap;
use iroh::endpoint::{
    AfterHandshakeOutcome, Builder, Connection, EndpointHooks, RelayMode, VarInt, presets,
};
use iroh::protocol::{AcceptError, ProtocolHandler, Router};
use tower::ServiceExt;

pub use enrolled::{EndpointSet, Enrolled, render as render_enrolled};
pub use hyper::{Method, StatusCode};
pub use iroh::{Endpoint, EndpointAddr, EndpointId, RelayUrl, SecretKey, TransportAddr};
pub use relay::Relay;

/// QUIC close code for peers that aren't (or are no longer) enrolled.
const NOT_ENROLLED: VarInt = VarInt::from_u32(403);

/// Cluster API (§5.2).
pub const API_ALPN: &[u8] = b"anastro/api/1";

/// The authenticated iroh peer of a request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Peer(pub EndpointId);

/// Read a 32-byte secret key, creating it (mode 0600) if missing. The key is the
/// node's identity, so a damaged file is an error rather than silently replaced.
pub fn load_or_create_key(path: &Path) -> anyhow::Result<SecretKey> {
    match std::fs::read(path) {
        Ok(bytes) => {
            let len = bytes.len();
            let bytes: [u8; 32] = bytes.try_into().map_err(|_| {
                anyhow::anyhow!(
                    "{}: expected 32 bytes, found {len}; delete it to generate a new identity",
                    path.display()
                )
            })?;
            Ok(SecretKey::from_bytes(&bytes))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            let key = SecretKey::generate();
            write_atomic(path, &key.to_bytes(), 0o600)
                .with_context(|| format!("writing {}", path.display()))?;
            Ok(key)
        }
        Err(e) => Err(e).with_context(|| format!("reading {}", path.display())),
    }
}

/// Write a file with `mode` so that a crash leaves either the old or the whole new one.
pub fn write_atomic(path: &Path, bytes: &[u8], mode: u32) -> std::io::Result<()> {
    use std::io::Write;
    let dir = match path.parent() {
        Some(d) if !d.as_os_str().is_empty() => d,
        _ => Path::new("."),
    };
    std::fs::create_dir_all(dir)?;
    let tmp = path.with_extension("tmp");
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut opts, mode);
    let mut file = opts.open(&tmp)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    std::fs::rename(&tmp, path)?;
    #[cfg(unix)]
    std::fs::File::open(dir)?.sync_all()?;
    Ok(())
}

#[derive(Debug, Clone, Default)]
pub struct Options {
    /// UDP address to bind (default: any port).
    pub listen: Option<SocketAddr>,
    /// Home relays. A control-plane node passes exactly one, its own
    /// (`node.iroh.relay_url`), so its address is static (§11.3). Clients pass
    /// none: they reach a node through the relay named in its address, and the
    /// node replies over the same relay.
    pub relays: Vec<RelayUrl>,
    /// Only these peers may connect, checked right after the TLS handshake
    /// (before any application data) and again whenever the set changes.
    pub enrolled: Option<Enrolled>,
}

/// Bind an endpoint. There is no address lookup and no default relay: peers are
/// dialed by pinned endpoint ID plus the relay URL and address hints we hold for
/// them. Public n0 infrastructure is never used (§11.3).
pub async fn bind(key: SecretKey, opts: &Options) -> anyhow::Result<Endpoint> {
    let mut builder = Builder::new(presets::Minimal).secret_key(key);
    if let Some(addr) = opts.listen {
        builder = builder.clear_ip_transports().bind_addr(addr)?;
    }
    // Always keep the relay transport: an empty map means "no home relay", but
    // the endpoint can still send through the relay named in a peer's address.
    builder = builder.relay_mode(RelayMode::Custom(RelayMap::from_iter(
        opts.relays.iter().cloned(),
    )));
    if let Some(enrolled) = &opts.enrolled {
        builder = builder.hooks(RequireEnrolled(enrolled.clone()));
    }
    Ok(builder.bind().await?)
}

#[derive(Debug)]
struct RequireEnrolled(Enrolled);

impl EndpointHooks for RequireEnrolled {
    async fn after_handshake(&self, conn: &Connection) -> AfterHandshakeOutcome {
        let id = conn.remote_id();
        if self.0.contains(&id) {
            AfterHandshakeOutcome::accept()
        } else {
            tracing::info!(peer = %id.fmt_short(), "rejected unenrolled iroh peer");
            AfterHandshakeOutcome::Reject {
                error_code: NOT_ENROLLED,
                reason: b"not enrolled".to_vec(),
            }
        }
    }
}

/// Serve `router` on `endpoint` for `alpn` until the returned router is shut
/// down. With `enrolled`, a connection is closed as soon as its peer is revoked.
pub fn serve(
    endpoint: Endpoint,
    alpn: &'static [u8],
    router: axum::Router,
    enrolled: Option<Enrolled>,
) -> Router {
    Router::builder(endpoint)
        .accept(alpn, Http { router, enrolled })
        .spawn()
}

#[derive(Debug, Clone)]
struct Http {
    router: axum::Router,
    enrolled: Option<Enrolled>,
}

impl ProtocolHandler for Http {
    async fn accept(&self, conn: Connection) -> Result<(), AcceptError> {
        let peer = Peer(conn.remote_id());
        tracing::debug!(peer = %peer.0.fmt_short(), "iroh connection");
        let revoked = revoked(self.enrolled.clone(), peer.0);
        tokio::pin!(revoked);
        loop {
            let (send, recv) = tokio::select! {
                _ = &mut revoked => {
                    tracing::info!(peer = %peer.0.fmt_short(), "closing connection of revoked peer");
                    conn.close(NOT_ENROLLED, b"not enrolled");
                    break;
                }
                stream = conn.accept_bi() => match stream {
                    Ok(s) => s,
                    Err(_) => break,
                },
            };
            let router = self.router.clone();
            tokio::spawn(async move {
                let service =
                    hyper::service::service_fn(move |mut req: hyper::Request<Incoming>| {
                        req.extensions_mut().insert(peer);
                        router.clone().oneshot(req)
                    });
                let io = TokioIo::new(tokio::io::join(recv, send));
                if let Err(e) = hyper::server::conn::http1::Builder::new()
                    .serve_connection(io, service)
                    .await
                {
                    tracing::debug!(error = %e, "iroh http connection");
                }
            });
        }
        Ok(())
    }
}

/// Resolves once `id` is no longer enrolled; never without an enrollment list.
async fn revoked(enrolled: Option<Enrolled>, id: EndpointId) {
    let Some(enrolled) = enrolled else {
        return std::future::pending().await;
    };
    let mut changes = enrolled.subscribe();
    loop {
        if !changes.borrow_and_update().contains(&id) {
            return;
        }
        if changes.changed().await.is_err() {
            return std::future::pending().await;
        }
    }
}

/// A connection to one node's HTTP-over-iroh API.
#[derive(Debug, Clone)]
pub struct Client {
    conn: Connection,
}

impl Client {
    pub async fn connect(
        endpoint: &Endpoint,
        addr: EndpointAddr,
        alpn: &[u8],
    ) -> anyhow::Result<Self> {
        let id = addr.id;
        let conn = endpoint
            .connect(addr, alpn)
            .await
            .with_context(|| format!("connecting to {}", id.fmt_short()))?;
        Ok(Self { conn })
    }

    /// Send a request on a fresh stream and collect the response body.
    pub async fn send(
        &self,
        req: hyper::Request<Full<Bytes>>,
    ) -> anyhow::Result<hyper::Response<Bytes>> {
        let (send, recv) = self.conn.open_bi().await?;
        let io = TokioIo::new(tokio::io::join(recv, send));
        let (mut sender, conn) = hyper::client::conn::http1::handshake(io).await?;
        tokio::spawn(async move {
            if let Err(e) = conn.await {
                tracing::debug!(error = %e, "iroh http client connection");
            }
        });
        let resp = sender.send_request(req).await?;
        let (parts, body) = resp.into_parts();
        Ok(hyper::Response::from_parts(
            parts,
            body.collect().await?.to_bytes(),
        ))
    }

    pub async fn get(&self, path: &str) -> anyhow::Result<hyper::Response<Bytes>> {
        self.request(Method::GET, path, None).await
    }

    /// A request with an optional JSON body.
    pub async fn request(
        &self,
        method: Method,
        path: &str,
        json: Option<Vec<u8>>,
    ) -> anyhow::Result<hyper::Response<Bytes>> {
        let mut req = hyper::Request::builder()
            .method(method)
            .uri(path)
            .header(hyper::header::HOST, "anastro");
        if json.is_some() {
            req = req.header(hyper::header::CONTENT_TYPE, "application/json");
        }
        self.send(req.body(Full::new(json.map(Bytes::from).unwrap_or_default()))?)
            .await
    }
}
