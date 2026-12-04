//! HTTP over iroh (§5.3): each QUIC bidirectional stream carries one HTTP/1.1
//! connection, served by the same axum router as HTTPS. The ALPN selects the
//! router, and the peer's endpoint ID is injected into every request as [`Peer`].
//!
//! A node has one iroh identity and one endpoint, owned by `machined`. It serves
//! `anastro/node/1` itself and hands each `anastro/api/1` (and `dwfs/1`) stream to
//! `apid` over a Unix socket, prefixed with the peer's endpoint ID
//! ([`Handler::Forward`]).

mod denied;
#[cfg(unix)]
mod dial;
mod enrolled;
#[cfg(any(target_os = "linux", target_os = "macos"))]
mod key_file;
mod relay;
mod session;

use std::future::Future;
use std::net::SocketAddr;
use std::path::Path;
#[cfg(unix)]
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context as TaskContext, Poll};
use std::time::Duration;

use anyhow::Context;
use http_body_util::BodyExt;
use hyper_util::rt::{TokioIo, TokioTimer};
use iroh::RelayMap;
use iroh::endpoint::{
    AfterHandshakeOutcome, Builder, Connection, EndpointHooks, RelayMode, Side, VarInt, presets,
};
use iroh::protocol::{AcceptError, ProtocolHandler, Router};
#[cfg(unix)]
use tokio::io::{AsyncReadExt, AsyncWriteExt};
#[cfg(unix)]
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tokio::time::Sleep;
use tower::ServiceExt;

pub use bytes::Bytes;
pub use denied::{Denied, render_denied};
#[cfg(unix)]
pub use dial::{Allowed, Streams, dial, dial_addr, serve_dial};
pub use enrolled::{EndpointSet, Enrolled, render as render_enrolled};
pub use http_body_util::Full;
pub use hyper::body::Incoming;
pub use hyper::{Method, StatusCode, header};
pub use iroh::protocol::Router as ProtocolRouter;
pub use iroh::{Endpoint, EndpointAddr, EndpointId, RelayUrl, SecretKey, Signature, TransportAddr};
pub use relay::{Relay, Vouch};
pub use session::{Binding, PROOF_HEADER, proof_parts, prove};

/// QUIC close code for peers that aren't (or are no longer) enrolled.
const NOT_ENROLLED: VarInt = VarInt::from_u32(403);

/// QUIC close code for peers that didn't negotiate hybrid key exchange.
const HYBRID_KEX_REQUIRED: VarInt = VarInt::from_u32(426);

/// Cluster API (§5.2).
pub const API_ALPN: &[u8] = b"anastro/api/1";
/// Node API (§5.4).
pub const NODE_ALPN: &[u8] = b"anastro/node/1";
/// DWFS control API for runners (§13.10), served by `apid`.
pub const PEER_ALPN: &[u8] = b"dwfs-peer/1";
pub const DWFS_ALPN: &[u8] = b"dwfs/1";
/// Quorum unseal (§8.4): a sealed control-plane node asks a peer for its
/// secrets. Open to endpoints that aren't enrolled, since a replaced node's
/// new key isn't yet: the one request it serves proves who may ask with an
/// operator-signed config pinned to the caller's key.
pub const UNSEAL_ALPN: &[u8] = b"anastro/unseal/1";
/// Host agents (`anastro-agent-proto`, §5.2). Open to endpoints that aren't
/// enrolled, since registering is what enrolls a host agent; `apid` serves
/// them nothing else until then.
pub const AGENT_ALPN: &[u8] = b"anastro/agent/1";
/// Served by host agents; `apid` dials it through `machined` ([`serve_dial`]).
pub const HOST_ALPN: &[u8] = b"anastro/host/1";
/// Between host agents, for live moves (§9.6). Open: the target admits only
/// the source its move names.
pub const MIGRATE_ALPN: &[u8] = b"anastro/migrate/1";

/// A `garage` store's gateway on a storage node (§12.5): S3 over HTTP/1.1.
/// Only enrolled peers and the signed config's nodes ([`Options::objects`])
/// may reach it. Public presigned callers use a node's
/// loopback forwarder, never this ALPN directly.
pub const OBJECTS_ALPN: &[u8] = b"anastro/objects/1";
/// A storage node asks another storage node for its local Garage node ID.
/// The target uses its loopback-only Garage admin API; no Garage credential
/// is carried on this protocol.
pub const GARAGE_ADMIN_ALPN: &[u8] = b"anastro/garage-admin/1";

/// ALPNs unenrolled peers may reach: each checks its callers itself.
fn open_alpn(alpn: &[u8]) -> bool {
    alpn == PEER_ALPN || alpn == UNSEAL_ALPN || alpn == AGENT_ALPN || alpn == MIGRATE_ALPN
}

/// The authenticated iroh peer of a request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Peer(pub EndpointId);

/// Admission and pre-request timeouts for an HTTP listener.
#[derive(Clone)]
pub struct HttpAdmission {
    connections: Arc<Semaphore>,
    header_timeout: Duration,
    write_timeout: Duration,
    admit_peer: Arc<dyn Fn(Peer) -> bool + Send + Sync>,
}

impl HttpAdmission {
    pub fn new(
        connections: Arc<Semaphore>,
        header_timeout: Duration,
        write_timeout: Duration,
        admit_peer: impl Fn(Peer) -> bool + Send + Sync + 'static,
    ) -> Self {
        Self {
            connections,
            header_timeout,
            write_timeout,
            admit_peer: Arc::new(admit_peer),
        }
    }

    fn permit(&self) -> Option<OwnedSemaphorePermit> {
        self.connections.clone().try_acquire_owned().ok()
    }
}

/// How to reach a node that has no config yet (§3.4): its endpoint ID and the
/// addresses it listens on, as `<endpoint id>@<addr>,<addr>`.
pub fn ticket(addr: &EndpointAddr) -> String {
    let addrs: Vec<String> = addr.ip_addrs().map(ToString::to_string).collect();
    format!("{}@{}", addr.id, addrs.join(","))
}

pub fn parse_ticket(ticket: &str) -> anyhow::Result<EndpointAddr> {
    let (id, addrs) = ticket
        .trim()
        .split_once('@')
        .context("a ticket is <endpoint id>@<addr>[,<addr>...]")?;
    let id: EndpointId = id.parse().context("ticket: endpoint ID")?;
    let addrs = addrs
        .split(',')
        .map(|a| {
            a.parse::<SocketAddr>()
                .with_context(|| format!("ticket: address {a:?}"))
        })
        .collect::<anyhow::Result<Vec<_>>>()?;
    Ok(EndpointAddr::new(id).with_addrs(addrs.into_iter().map(TransportAddr::Ip)))
}

/// Read a 32-byte secret key, creating it (mode 0600) if missing. The key is the
/// node's identity, so a damaged file is an error rather than silently replaced.
pub fn load_or_create_key(path: &Path) -> anyhow::Result<SecretKey> {
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    return key_file::load_or_create(path);
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        let _ = path;
        anyhow::bail!("secure private-key storage is supported only on Linux and macOS")
    }
}

/// Read an existing 32-byte secret key without creating one.
pub fn load_key(path: &Path) -> anyhow::Result<SecretKey> {
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    return key_file::load(path);
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        let _ = path;
        anyhow::bail!("secure private-key storage is supported only on Linux and macOS")
    }
}

/// Write a file with `mode` so that a crash leaves either the old or the whole new one.
pub fn write_atomic(path: &Path, bytes: &[u8], _mode: u32) -> std::io::Result<()> {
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
    std::os::unix::fs::OpenOptionsExt::mode(&mut opts, _mode);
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
    /// Admitted on [`OBJECTS_ALPN`] besides `enrolled`: the nodes the signed
    /// config names. Workers reach storage nodes' gateways, but only nodes
    /// that run `apid` enroll themselves.
    pub objects: Option<Enrolled>,
}

/// Bind an endpoint. There is no address lookup and no default relay: peers are
/// dialed by pinned endpoint ID plus the relay URL and address hints we hold for
/// them. Public n0 infrastructure is never used (§11.3).
pub async fn bind(key: SecretKey, opts: &Options) -> anyhow::Result<Endpoint> {
    bind_inner(key, opts, None).await
}

/// [`bind`], presenting `token` to each of `opts.relays`: for a relay that
/// admits this endpoint by a voucher rather than enrollment ([`Vouch`]). A
/// relay reached only through a peer's address gets no token, so list every
/// relay the endpoint needs.
pub async fn bind_vouched(
    key: SecretKey,
    opts: &Options,
    token: String,
) -> anyhow::Result<Endpoint> {
    bind_inner(key, opts, Some(token)).await
}

/// AWS-LC offers X25519MLKEM768 first, unlike the Minimal preset's ring
/// provider. Iroh also uses this provider for HTTPS to relays, so keep its
/// fallback groups there and enforce hybrid key exchange on the end-to-end
/// QUIC connection with [`RequireHybridKex`] instead.
pub fn tls_provider() -> Arc<rustls::crypto::CryptoProvider> {
    Arc::new(rustls::crypto::aws_lc_rs::default_provider())
}

async fn bind_inner(
    key: SecretKey,
    opts: &Options,
    token: Option<String>,
) -> anyhow::Result<Endpoint> {
    let mut builder = Builder::new(presets::Minimal)
        .crypto_provider(tls_provider())
        .hooks(RequireHybridKex)
        .secret_key(key);
    if let Some(addr) = opts.listen {
        builder = builder.clear_ip_transports().bind_addr(addr)?;
    }
    // Always keep the relay transport: an empty map means "no home relay", but
    // the endpoint can still send through the relay named in a peer's address.
    let mut relays = RelayMap::from_iter(opts.relays.iter().cloned());
    if let Some(token) = token {
        relays = relays.with_auth_token(token);
    }
    builder = builder.relay_mode(RelayMode::Custom(relays));
    if let Some(enrolled) = &opts.enrolled {
        builder = builder.hooks(RequireEnrolled {
            enrolled: enrolled.clone(),
            objects: opts.objects.clone(),
        });
    }
    Ok(builder.bind().await?)
}

#[derive(Debug)]
struct RequireHybridKex;

impl EndpointHooks for RequireHybridKex {
    // Runs for both dialed and accepted peers, before handing the connection
    // to Anastro protocols, even on ALPNs open to unenrolled peers. Do not
    // expose 0-RTT or 0.5-RTT streams to Anastro code before this hook runs.
    async fn after_handshake(&self, conn: &Connection) -> AfterHandshakeOutcome {
        let group = conn
            .handshake_data()
            .and_then(|data| data.downcast::<noq::crypto::rustls::HandshakeData>().ok())
            .and_then(|data| data.negotiated_key_exchange_group);
        if group == Some(rustls::NamedGroup::X25519MLKEM768) {
            AfterHandshakeOutcome::accept()
        } else {
            tracing::debug!(
                ?group,
                "rejected iroh connection without hybrid key exchange"
            );
            AfterHandshakeOutcome::Reject {
                error_code: HYBRID_KEX_REQUIRED,
                reason: b"X25519MLKEM768 required".to_vec(),
            }
        }
    }
}

#[derive(Debug)]
struct RequireEnrolled {
    enrolled: Enrolled,
    objects: Option<Enrolled>,
}

impl EndpointHooks for RequireEnrolled {
    async fn after_handshake(&self, conn: &Connection) -> AfterHandshakeOutcome {
        let id = conn.remote_id();
        // A connection this node dialed reaches the peer it chose; the peer
        // checks enrollment on its own side. Workers enroll nobody but the
        // operators, yet dial storage nodes' gateways.
        let object_node =
            conn.alpn() == OBJECTS_ALPN && self.objects.as_ref().is_some_and(|o| o.contains(&id));
        if conn.side() == Side::Client
            || self.enrolled.contains(&id)
            || object_node
            || open_alpn(conn.alpn())
        {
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

/// What serves an ALPN.
#[derive(Clone)]
pub enum Handler {
    /// An axum router in this process.
    Router(axum::Router),
    /// [`Handler::Router`] for an ALPN open to any endpoint: each stream needs
    /// a connection permit and gets bounded header and write waits.
    Admitted(axum::Router, HttpAdmission),
    /// Another local process, through [`serve_forwarded`] on this Unix socket.
    #[cfg(unix)]
    Forward(PathBuf),
    /// Forward only while the authenticated peer passes a live role check.
    #[cfg(unix)]
    ForwardAllowed(PathBuf, Allowed),
}

impl std::fmt::Debug for Handler {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Router(_) => f.write_str("Router"),
            Self::Admitted(..) => f.write_str("Admitted"),
            #[cfg(unix)]
            Self::Forward(path) => f.debug_tuple("Forward").field(path).finish(),
            #[cfg(unix)]
            Self::ForwardAllowed(path, _) => f.debug_tuple("ForwardAllowed").field(path).finish(),
        }
    }
}

/// Serve each ALPN on `endpoint` until the returned router is shut down. With
/// `enrolled`, a connection is closed as soon as its peer is revoked.
pub fn serve(
    endpoint: Endpoint,
    handlers: Vec<(&'static [u8], Handler)>,
    enrolled: Option<Enrolled>,
) -> Router {
    serve_with_objects(endpoint, handlers, enrolled, None)
}

/// [`serve`], keeping [`OBJECTS_ALPN`] connections from `objects` too, as
/// [`Options::objects`] admits them.
pub fn serve_with_objects(
    endpoint: Endpoint,
    handlers: Vec<(&'static [u8], Handler)>,
    enrolled: Option<Enrolled>,
    objects: Option<Enrolled>,
) -> Router {
    let mut builder = Router::builder(endpoint);
    for (alpn, handler) in handlers {
        let enrolled = match (enrolled.clone(), &objects) {
            (Some(e), Some(o)) if alpn == OBJECTS_ALPN => Some(e.union(o.clone())),
            (e, _) => e,
        };
        builder = builder.accept(
            alpn,
            Http {
                handler,
                enrolled: enrolled.filter(|_| !open_alpn(alpn)),
            },
        );
    }
    builder.spawn()
}

#[derive(Debug, Clone)]
struct Http {
    handler: Handler,
    enrolled: Option<Enrolled>,
}

impl ProtocolHandler for Http {
    async fn accept(&self, conn: Connection) -> Result<(), AcceptError> {
        let peer = Peer(conn.remote_id());
        let binding = Binding::of(&conn);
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
            let stream = tokio::io::join(recv, send);
            match &self.handler {
                Handler::Router(router) => {
                    tokio::spawn(serve_http_inner(
                        stream,
                        Some(peer),
                        binding,
                        router.clone(),
                        None,
                        None,
                    ));
                }
                Handler::Admitted(router, admission) => {
                    let Some(permit) = admission.permit() else {
                        tracing::debug!(peer = %peer.0.fmt_short(), "connection budget exhausted");
                        continue;
                    };
                    if !(admission.admit_peer)(peer) {
                        continue;
                    }
                    let (router, admission) = (router.clone(), admission.clone());
                    tokio::spawn(async move {
                        serve_http_inner(
                            stream,
                            Some(peer),
                            binding,
                            router,
                            Some(&admission),
                            Some(permit),
                        )
                        .await;
                    });
                }
                #[cfg(unix)]
                Handler::Forward(socket) => {
                    let socket = socket.clone();
                    tokio::spawn(async move {
                        if let Err(e) = forward(stream, peer, binding, &socket).await {
                            tracing::warn!(socket = %socket.display(), error = %e, "forwarding iroh stream");
                        }
                    });
                }
                #[cfg(unix)]
                Handler::ForwardAllowed(socket, allowed) => {
                    if !allowed(&peer.0) {
                        tracing::info!(peer = %peer.0.fmt_short(), "iroh peer lacks the required role");
                        drop(stream);
                        continue;
                    }
                    let socket = socket.clone();
                    tokio::spawn(async move {
                        if let Err(e) = forward(stream, peer, binding, &socket).await {
                            tracing::warn!(socket = %socket.display(), error = %e, "forwarding iroh stream");
                        }
                    });
                }
            }
        }
        Ok(())
    }
}

/// Serve one HTTP/1.1 connection on `io` as `peer`: what each iroh stream
/// carries. Upgrades (terminals) are allowed.
pub async fn serve_http<S>(io: S, peer: Peer, router: axum::Router)
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
{
    serve_http_inner(io, Some(peer), None, router, None, None).await;
}

async fn serve_http_inner<S>(
    io: S,
    peer: Option<Peer>,
    binding: Option<Binding>,
    router: axum::Router,
    admission: Option<&HttpAdmission>,
    connection: Option<OwnedSemaphorePermit>,
) where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
{
    let service = hyper::service::service_fn(move |mut req: hyper::Request<Incoming>| {
        if let Some(peer) = peer {
            req.extensions_mut().insert(peer);
        }
        if let Some(binding) = binding {
            req.extensions_mut().insert(binding);
        }
        router.clone().oneshot(req)
    });
    let _connection = connection;
    let mut builder = hyper::server::conn::http1::Builder::new();
    if let Some(admission) = admission {
        builder
            .timer(TokioTimer::new())
            .header_read_timeout(admission.header_timeout);
    }
    let io = TimeoutWrite::new(io, admission.map(|a| a.write_timeout));
    // Upgrades: terminals take over their stream (`anastro/host/1`).
    if let Err(e) = builder
        .serve_connection(TokioIo::new(io), service)
        .with_upgrades()
        .await
    {
        tracing::debug!(error = %e, "http connection");
    }
}

#[cfg(unix)]
async fn forward<S>(
    mut stream: S,
    peer: Peer,
    binding: Option<Binding>,
    socket: &Path,
) -> std::io::Result<()>
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    let mut local = UnixStream::connect(socket).await?;
    let line = match binding {
        Some(b) => format!("{} {}\n", peer.0, b.to_hex()),
        None => format!("{}\n", peer.0),
    };
    local.write_all(line.as_bytes()).await?;
    tokio::io::copy_bidirectional(&mut stream, &mut local).await?;
    Ok(())
}

/// Serve `router` to the streams [`Handler::Forward`] hands over on `listener`.
/// Whoever can connect to the socket can claim any peer, so it must be reachable
/// only by `machined`: keep it in a directory nobody else can enter.
#[cfg(unix)]
pub async fn serve_forwarded(listener: UnixListener, router: axum::Router) {
    loop {
        let mut stream = match listener.accept().await {
            Ok((s, _)) => s,
            Err(e) => {
                tracing::warn!(error = %e, "accepting forwarded stream");
                continue;
            }
        };
        let router = router.clone();
        tokio::spawn(async move {
            match read_peer(&mut stream).await {
                Ok((peer, binding)) => {
                    serve_http_inner(stream, Some(peer), binding, router, None, None).await
                }
                Err(e) => tracing::warn!(error = %e, "forwarded stream without a peer"),
            }
        });
    }
}

/// [`serve_forwarded`] with a connection budget, bounded header and write
/// waits, and peer admission before Hyper sees a byte of HTTP.
#[cfg(unix)]
pub async fn serve_forwarded_admitted(
    listener: UnixListener,
    router: axum::Router,
    admission: HttpAdmission,
) {
    loop {
        let mut stream = match listener.accept().await {
            Ok((s, _)) => s,
            Err(e) => {
                tracing::warn!(error = %e, "accepting forwarded stream");
                continue;
            }
        };
        let Some(connection) = admission.permit() else {
            tracing::debug!("objects connection budget exhausted");
            continue;
        };
        let router = router.clone();
        let admission = admission.clone();
        tokio::spawn(async move {
            let (peer, binding) = match tokio::time::timeout(
                admission.header_timeout,
                read_peer(&mut stream),
            )
            .await
            {
                Ok(Ok(peer)) => peer,
                Ok(Err(e)) => {
                    tracing::warn!(error = %e, "forwarded stream without a peer");
                    return;
                }
                Err(_) => {
                    tracing::warn!("timed out reading forwarded stream peer");
                    return;
                }
            };
            if !(admission.admit_peer)(peer) {
                tracing::info!(peer = %peer.0.fmt_short(), "rejected objects peer before HTTP");
                return;
            }
            serve_http_inner(
                stream,
                Some(peer),
                binding,
                router,
                Some(&admission),
                Some(connection),
            )
            .await;
        });
    }
}

/// Serve anonymous TCP clients with the same pre-Hyper connection and timing
/// bounds. This is intended for explicit public or test listeners.
pub async fn serve_tcp_admitted(
    listener: tokio::net::TcpListener,
    router: axum::Router,
    admission: HttpAdmission,
) {
    loop {
        let stream = match listener.accept().await {
            Ok((stream, _)) => stream,
            Err(e) => {
                tracing::warn!(error = %e, "accepting HTTP stream");
                continue;
            }
        };
        let Some(connection) = admission.permit() else {
            tracing::debug!("HTTP connection budget exhausted");
            continue;
        };
        let router = router.clone();
        let admission = admission.clone();
        tokio::spawn(async move {
            serve_http_inner(
                stream,
                None,
                None,
                router,
                Some(&admission),
                Some(connection),
            )
            .await;
        });
    }
}

struct TimeoutWrite<S> {
    inner: S,
    timeout: Option<Duration>,
    sleep: Option<Pin<Box<Sleep>>>,
}

impl<S> TimeoutWrite<S> {
    fn new(inner: S, timeout: Option<Duration>) -> Self {
        Self {
            inner,
            timeout,
            sleep: None,
        }
    }

    fn poll_write_op<T>(
        self: Pin<&mut Self>,
        cx: &mut TaskContext<'_>,
        op: impl FnOnce(Pin<&mut S>, &mut TaskContext<'_>) -> Poll<std::io::Result<T>>,
    ) -> Poll<std::io::Result<T>>
    where
        S: Unpin,
    {
        let this = self.get_mut();
        match op(Pin::new(&mut this.inner), cx) {
            Poll::Ready(result) => {
                this.sleep = None;
                Poll::Ready(result)
            }
            Poll::Pending => {
                if this.sleep.is_none()
                    && let Some(timeout) = this.timeout
                {
                    this.sleep = Some(Box::pin(tokio::time::sleep(timeout)));
                }
                if this
                    .sleep
                    .as_mut()
                    .is_some_and(|sleep| sleep.as_mut().poll(cx).is_ready())
                {
                    Poll::Ready(Err(std::io::Error::new(
                        std::io::ErrorKind::TimedOut,
                        "downstream write timed out",
                    )))
                } else {
                    Poll::Pending
                }
            }
        }
    }
}

impl<S: tokio::io::AsyncRead + Unpin> tokio::io::AsyncRead for TimeoutWrite<S> {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut TaskContext<'_>,
        buf: &mut tokio::io::ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.get_mut().inner).poll_read(cx, buf)
    }
}

impl<S: tokio::io::AsyncWrite + Unpin> tokio::io::AsyncWrite for TimeoutWrite<S> {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut TaskContext<'_>,
        buf: &[u8],
    ) -> Poll<Result<usize, std::io::Error>> {
        self.poll_write_op(cx, |inner, cx| inner.poll_write(cx, buf))
    }

    fn poll_flush(
        self: Pin<&mut Self>,
        cx: &mut TaskContext<'_>,
    ) -> Poll<Result<(), std::io::Error>> {
        self.poll_write_op(cx, |inner, cx| inner.poll_flush(cx))
    }

    fn poll_shutdown(
        self: Pin<&mut Self>,
        cx: &mut TaskContext<'_>,
    ) -> Poll<Result<(), std::io::Error>> {
        self.poll_write_op(cx, |inner, cx| inner.poll_shutdown(cx))
    }
}

/// [`serve_forwarded`] for a protocol that must inspect the original HTTP/1.1
/// head before Hyper parses it. Each accepted connection serves one request,
/// so every request passes `check` and no pipelined request can bypass it.
#[cfg(unix)]
pub async fn serve_forwarded_checked<F>(listener: UnixListener, router: axum::Router, check: F)
where
    F: Fn(&[u8]) -> bool + Clone + Send + Sync + 'static,
{
    loop {
        let mut stream = match listener.accept().await {
            Ok((s, _)) => s,
            Err(e) => {
                tracing::warn!(error = %e, "accepting forwarded stream");
                continue;
            }
        };
        let router = router.clone();
        let check = check.clone();
        tokio::spawn(async move {
            let result = async {
                let (peer, binding) = read_peer(&mut stream).await?;
                let head = read_http_head(&mut stream).await?;
                if !check(&head) {
                    stream
                        .write_all(
                            b"HTTP/1.1 400 Bad Request\r\nConnection: close\r\nContent-Length: 0\r\n\r\n",
                        )
                        .await?;
                    return Ok::<_, anyhow::Error>(());
                }
                let io = PrefixedIo {
                    prefix: std::io::Cursor::new(head),
                    io: stream,
                };
                serve_http_once(io, peer, binding, router).await;
                Ok(())
            }
            .await;
            if let Err(e) = result {
                tracing::warn!(error = %e, "checked forwarded HTTP stream");
            }
        });
    }
}

/// [`serve_forwarded_checked`] with connection, peer, header, and write
/// admission applied before Hyper parses a request.
#[cfg(unix)]
pub async fn serve_forwarded_admitted_checked<F>(
    listener: UnixListener,
    router: axum::Router,
    admission: HttpAdmission,
    check: F,
) where
    F: Fn(&[u8]) -> bool + Clone + Send + Sync + 'static,
{
    loop {
        let mut stream = match listener.accept().await {
            Ok((stream, _)) => stream,
            Err(error) => {
                tracing::warn!(%error, "accepting forwarded stream");
                continue;
            }
        };
        let Some(connection) = admission.permit() else {
            tracing::debug!("objects connection budget exhausted");
            continue;
        };
        let router = router.clone();
        let admission = admission.clone();
        let check = check.clone();
        tokio::spawn(async move {
            let result = tokio::time::timeout(admission.header_timeout, async {
                let (peer, binding) = read_peer(&mut stream).await?;
                anyhow::ensure!((admission.admit_peer)(peer), "objects peer is not admitted");
                let head = read_http_head(&mut stream).await?;
                if !check(&head) {
                    stream
                        .write_all(
                            b"HTTP/1.1 400 Bad Request\r\nConnection: close\r\nContent-Length: 0\r\n\r\n",
                        )
                        .await?;
                    return Ok::<_, anyhow::Error>(());
                }
                let io = PrefixedIo {
                    prefix: std::io::Cursor::new(head),
                    io: stream,
                };
                serve_http_once_admitted(io, peer, binding, router, &admission, connection)
                    .await;
                Ok(())
            })
            .await;
            match result {
                Ok(Ok(())) => {}
                Ok(Err(error)) => tracing::warn!(%error, "checked forwarded HTTP stream"),
                Err(_) => tracing::warn!("timed out reading checked forwarded HTTP stream"),
            }
        });
    }
}

#[cfg(unix)]
struct PrefixedIo<S> {
    prefix: std::io::Cursor<Vec<u8>>,
    io: S,
}

#[cfg(unix)]
impl<S: tokio::io::AsyncRead + Unpin> tokio::io::AsyncRead for PrefixedIo<S> {
    fn poll_read(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &mut tokio::io::ReadBuf<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        let before = buf.filled().len();
        match std::pin::Pin::new(&mut self.prefix).poll_read(cx, buf) {
            std::task::Poll::Ready(Ok(())) if buf.filled().len() == before => {
                std::pin::Pin::new(&mut self.io).poll_read(cx, buf)
            }
            result => result,
        }
    }
}

#[cfg(unix)]
impl<S: tokio::io::AsyncWrite + Unpin> tokio::io::AsyncWrite for PrefixedIo<S> {
    fn poll_write(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &[u8],
    ) -> std::task::Poll<std::io::Result<usize>> {
        std::pin::Pin::new(&mut self.io).poll_write(cx, buf)
    }

    fn poll_flush(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::pin::Pin::new(&mut self.io).poll_flush(cx)
    }

    fn poll_shutdown(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::pin::Pin::new(&mut self.io).poll_shutdown(cx)
    }
}

#[cfg(unix)]
async fn read_http_head(stream: &mut UnixStream) -> anyhow::Result<Vec<u8>> {
    const MAX_HEAD: usize = 64 << 10;
    let mut head = Vec::new();
    while !head.ends_with(b"\r\n\r\n") {
        anyhow::ensure!(head.len() < MAX_HEAD, "HTTP head exceeds 64 KiB");
        head.push(stream.read_u8().await?);
    }
    Ok(head)
}

#[cfg(unix)]
async fn serve_http_once<S>(io: S, peer: Peer, binding: Option<Binding>, router: axum::Router)
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
{
    let service = hyper::service::service_fn(move |mut req: hyper::Request<Incoming>| {
        req.extensions_mut().insert(peer);
        if let Some(binding) = binding {
            req.extensions_mut().insert(binding);
        }
        router.clone().oneshot(req)
    });
    if let Err(e) = hyper::server::conn::http1::Builder::new()
        .keep_alive(false)
        .serve_connection(TokioIo::new(io), service)
        .await
    {
        tracing::debug!(error = %e, "checked HTTP connection");
    }
}

#[cfg(unix)]
async fn serve_http_once_admitted<S>(
    io: S,
    peer: Peer,
    binding: Option<Binding>,
    router: axum::Router,
    admission: &HttpAdmission,
    connection: OwnedSemaphorePermit,
) where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
{
    let service = hyper::service::service_fn(move |mut req: hyper::Request<Incoming>| {
        req.extensions_mut().insert(peer);
        if let Some(binding) = binding {
            req.extensions_mut().insert(binding);
        }
        router.clone().oneshot(req)
    });
    let _connection = connection;
    let io = TimeoutWrite::new(io, Some(admission.write_timeout));
    if let Err(error) = hyper::server::conn::http1::Builder::new()
        .keep_alive(false)
        .serve_connection(TokioIo::new(io), service)
        .await
    {
        tracing::debug!(%error, "checked admitted HTTP connection");
    }
}

/// The `<endpoint id>[ <binding>]\n` line in front of a forwarded stream.
/// Read a byte at a time so nothing after it is consumed.
#[cfg(unix)]
async fn read_peer(stream: &mut UnixStream) -> anyhow::Result<(Peer, Option<Binding>)> {
    let mut line = Vec::with_capacity(160);
    loop {
        let byte = stream.read_u8().await?;
        if byte == b'\n' {
            break;
        }
        line.push(byte);
        anyhow::ensure!(line.len() <= 192, "peer line too long");
    }
    let line = std::str::from_utf8(&line)?;
    let (id, binding) = match line.split_once(' ') {
        Some((id, b)) => (
            id,
            Some(Binding::from_hex(b).context("the forwarded binding")?),
        ),
        None => (line, None),
    };
    Ok((Peer(id.parse()?), binding))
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
    /// Sent with every request: see [`Client::proving`].
    proof: Option<hyper::header::HeaderValue>,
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
        Ok(Self { conn, proof: None })
    }

    /// Prove the session with `key`'s ML-DSA-65 half on every request: what a
    /// cluster that pins `key`'s ML-DSA key requires of operator and deploy
    /// keys (§4.4). `key` must be the endpoint's own.
    pub fn proving(mut self, key: &SecretKey) -> anyhow::Result<Self> {
        let binding = Binding::of(&self.conn).context("exporting the session's keying material")?;
        self.proof = Some(prove(key, &binding).parse()?);
        Ok(self)
    }

    /// Send a request on a fresh stream and collect the response body.
    pub async fn send(
        &self,
        req: hyper::Request<Full<Bytes>>,
    ) -> anyhow::Result<hyper::Response<Bytes>> {
        let resp = self.send_streaming(req).await?;
        let (parts, body) = resp.into_parts();
        Ok(hyper::Response::from_parts(
            parts,
            body.collect().await?.to_bytes(),
        ))
    }

    /// Send a request on a fresh stream; the body arrives as it is written
    /// (Server-Sent Events). A `101` response can be taken over with
    /// `hyper::upgrade::on`.
    pub async fn send_streaming(
        &self,
        mut req: hyper::Request<Full<Bytes>>,
    ) -> anyhow::Result<hyper::Response<Incoming>> {
        if let Some(proof) = &self.proof {
            req.headers_mut().insert(PROOF_HEADER, proof.clone());
        }
        let (send, recv) = self.conn.open_bi().await?;
        send_over(tokio::io::join(recv, send), req).await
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
        self.send(build(method, path, json)?).await
    }

    /// A request whose response body is read as it arrives.
    pub async fn request_streaming(
        &self,
        method: Method,
        path: &str,
        json: Option<Vec<u8>>,
    ) -> anyhow::Result<hyper::Response<Incoming>> {
        self.send_streaming(build(method, path, json)?).await
    }
}

/// Send one request on its own connection over `io` (an iroh stream, or one
/// [`dial`] opened). The response body arrives as it is written.
pub async fn send_over<S>(
    io: S,
    req: hyper::Request<Full<Bytes>>,
) -> anyhow::Result<hyper::Response<Incoming>>
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
{
    let (mut sender, conn) = hyper::client::conn::http1::handshake(TokioIo::new(io)).await?;
    tokio::spawn(async move {
        if let Err(e) = conn.with_upgrades().await {
            tracing::debug!(error = %e, "http client connection");
        }
    });
    Ok(sender.send_request(req).await?)
}

/// The connection a 101 response handed over, as a byte stream (terminals).
pub type Upgraded = TokioIo<hyper::upgrade::Upgraded>;

pub async fn upgraded(resp: hyper::Response<Incoming>) -> anyhow::Result<Upgraded> {
    anyhow::ensure!(
        resp.status() == StatusCode::SWITCHING_PROTOCOLS,
        "expected 101 Switching Protocols, got {}",
        resp.status()
    );
    Ok(TokioIo::new(hyper::upgrade::on(resp).await?))
}

#[cfg(test)]
mod admission_tests {
    use super::*;
    use axum::routing::get;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    fn admission(
        connections: usize,
        timeout: Duration,
        admit: impl Fn(Peer) -> bool + Send + Sync + 'static,
    ) -> HttpAdmission {
        HttpAdmission::new(
            Arc::new(Semaphore::new(connections)),
            timeout,
            timeout,
            admit,
        )
    }

    #[tokio::test]
    async fn slow_headers_time_out_repeatedly() {
        for _ in 0..10 {
            let (mut client, server) = tokio::io::duplex(128);
            let admission = admission(1, Duration::from_millis(20), |_| true);
            let permit = admission.permit().unwrap();
            let task = tokio::spawn(async move {
                serve_http_inner(
                    server,
                    None,
                    None,
                    axum::Router::new().route("/", get(|| async { "ok" })),
                    Some(&admission),
                    Some(permit),
                )
                .await;
            });
            client
                .write_all(b"GET / HTTP/1.1\r\nHost: test\r\n")
                .await
                .unwrap();
            tokio::time::timeout(Duration::from_millis(200), task)
                .await
                .expect("header timeout")
                .unwrap();
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn unknown_peer_is_rejected_before_http_repeatedly() {
        for _ in 0..10 {
            let dir = tempfile::tempdir().unwrap();
            let socket = dir.path().join("forwarded.sock");
            let listener = UnixListener::bind(&socket).unwrap();
            let calls = Arc::new(AtomicUsize::new(0));
            let seen = calls.clone();
            let app = axum::Router::new().fallback(move || {
                let seen = seen.clone();
                async move {
                    seen.fetch_add(1, Ordering::SeqCst);
                    "unexpected"
                }
            });
            let server = tokio::spawn(serve_forwarded_admitted(
                listener,
                app,
                admission(1, Duration::from_millis(100), |_| false),
            ));
            let mut client = UnixStream::connect(&socket).await.unwrap();
            let peer = SecretKey::generate().public();
            client
                .write_all(format!("{peer}\n").as_bytes())
                .await
                .unwrap();
            let mut byte = [0];
            let read = tokio::time::timeout(Duration::from_millis(200), client.read(&mut byte))
                .await
                .expect("peer rejection")
                .unwrap();
            assert_eq!(read, 0);
            assert_eq!(calls.load(Ordering::SeqCst), 0);
            server.abort();
        }
    }

    #[tokio::test]
    async fn connection_budget_rejects_the_next_stream_repeatedly() {
        for _ in 0..10 {
            let admission = admission(2, Duration::from_secs(1), |_| true);
            let first = admission.permit().unwrap();
            let second = admission.permit().unwrap();
            assert!(admission.permit().is_none());
            drop(first);
            assert!(admission.permit().is_some());
            drop(second);
        }
    }

    #[tokio::test]
    async fn stalled_downstream_write_times_out_repeatedly() {
        for _ in 0..10 {
            let (client, server) = tokio::io::duplex(64);
            let admission = admission(1, Duration::from_millis(20), |_| true);
            let permit = admission.permit().unwrap();
            let body = vec![b'x'; 1 << 20];
            let app = axum::Router::new().route(
                "/",
                get(move || {
                    let body = body.clone();
                    async move { body }
                }),
            );
            let task = tokio::spawn(async move {
                serve_http_inner(server, None, None, app, Some(&admission), Some(permit)).await;
            });
            let mut client = client;
            client
                .write_all(b"GET / HTTP/1.1\r\nHost: test\r\n\r\n")
                .await
                .unwrap();
            tokio::time::timeout(Duration::from_millis(300), task)
                .await
                .expect("write timeout")
                .unwrap();
        }
    }
}

/// A request with an optional JSON body, for [`send_over`].
pub fn build(
    method: Method,
    path: &str,
    json: Option<Vec<u8>>,
) -> anyhow::Result<hyper::Request<Full<Bytes>>> {
    let mut req = hyper::Request::builder()
        .method(method)
        .uri(path)
        .header(hyper::header::HOST, "anastro");
    if json.is_some() {
        req = req.header(hyper::header::CONTENT_TYPE, "application/json");
    }
    Ok(req.body(Full::new(json.map(Bytes::from).unwrap_or_default()))?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    #[test]
    fn private_key_storage_fails_closed_before_filesystem_access() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("missing/private.key");

        let create_error = load_or_create_key(&path).unwrap_err().to_string();
        let load_error = load_key(&path).unwrap_err().to_string();
        assert_eq!(
            create_error,
            "secure private-key storage is supported only on Linux and macOS"
        );
        assert_eq!(load_error, create_error);
        assert!(std::fs::read_dir(root.path()).unwrap().next().is_none());
    }

    #[test]
    fn tickets_round_trip() {
        let id = SecretKey::generate().public();
        let addr = EndpointAddr::new(id).with_addrs([
            TransportAddr::Ip("192.168.1.5:7444".parse().unwrap()),
            TransportAddr::Ip("[2001:db8::5]:7444".parse().unwrap()),
        ]);
        let t = ticket(&addr);
        assert_eq!(t, format!("{id}@192.168.1.5:7444,[2001:db8::5]:7444"));
        assert_eq!(parse_ticket(&t).unwrap(), addr);
        assert!(parse_ticket(&id.to_string()).is_err());
    }
}
