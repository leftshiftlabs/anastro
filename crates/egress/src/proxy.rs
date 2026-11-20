//! The listener the host agent's rules redirect machines' connections to.

use std::collections::HashMap;
use std::convert::Infallible;
use std::io;
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4};
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::{Arc, Mutex, RwLock};
use std::task::{Context, Poll};
use std::time::{Duration, Instant, SystemTime};

use anyhow::Context as _;
use rcgen::KeyPair;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadBuf};
use tokio::net::{TcpListener, TcpStream};
use uuid::Uuid;

use crate::ca::Ca;
use crate::firewall::Firewall;
use crate::sniff::{self, Sniffed};

/// How long a connection has to say where it's going before it's passed on
/// as it is.
const SNIFF: Duration = Duration::from_secs(5);
const CONNECT: Duration = Duration::from_secs(10);
/// Connections a machine may have open through the proxy at once.
const PER_MACHINE: usize = 4096;
/// A leaf certificate is made again after this (it's good for a week).
const LEAF: Duration = Duration::from_secs(24 * 3600);

struct Known {
    id: Uuid,
    pem: Option<String>,
    ca: Option<Ca>,
    /// The names its CA may vouch for: one made before a registry was added
    /// can't for that one, which passes unchecked until the machine boots
    /// with a new CA.
    names: Vec<String>,
    configs: Mutex<HashMap<&'static str, (Instant, Arc<rustls::ServerConfig>)>>,
}

impl Known {
    fn config(
        &self,
        host: &'static str,
        key: &KeyPair,
    ) -> anyhow::Result<Option<Arc<rustls::ServerConfig>>> {
        let Some(ca) = &self.ca else {
            return Ok(None);
        };
        let mut configs = self.configs.lock().expect("configs");
        if let Some((at, c)) = configs.get(host)
            && at.elapsed() < LEAF
        {
            return Ok(Some(c.clone()));
        }
        let c = ca.server_config(host, key)?;
        configs.insert(host, (Instant::now(), c.clone()));
        Ok(Some(c))
    }
}

struct Registry {
    path: PathBuf,
    seen: Mutex<Option<(SystemTime, u64)>>,
    map: RwLock<HashMap<Ipv4Addr, Arc<Known>>>,
}

impl Registry {
    /// The host agent's file again, if it changed.
    fn reload(&self) {
        let Ok(meta) = std::fs::metadata(&self.path) else {
            return;
        };
        let stamp = (
            meta.modified().unwrap_or(SystemTime::UNIX_EPOCH),
            meta.len(),
        );
        if *self.seen.lock().expect("seen") == Some(stamp) {
            return;
        }
        let parsed = std::fs::read(&self.path)
            .map_err(anyhow::Error::from)
            .and_then(|b| Ok(serde_json::from_slice::<crate::Machines>(&b)?));
        let file = match parsed {
            Ok(f) => f,
            Err(e) => {
                tracing::warn!(path = %self.path.display(), error = format!("{e:#}"), "reading the machines");
                return;
            }
        };
        let old = self.map.read().expect("map").clone();
        let mut map = HashMap::new();
        for m in file.machines {
            let kept = old
                .get(&m.ip)
                .filter(|k| k.id == m.id && k.pem == m.ca)
                .cloned();
            let known = kept.unwrap_or_else(|| {
                let ca = m.ca.as_deref().and_then(|pem| match Ca::from_pem(pem) {
                    Ok(ca) => Some(ca),
                    Err(e) => {
                        tracing::error!(machine = %m.id, error = format!("{e:#}"), "its CA: its registry connections pass unchecked");
                        None
                    }
                });
                let names = m
                    .ca
                    .as_deref()
                    .and_then(|pem| crate::ca::names(pem).ok())
                    .unwrap_or_default();
                Arc::new(Known {
                    id: m.id,
                    pem: m.ca.clone(),
                    ca,
                    names,
                    configs: Mutex::default(),
                })
            });
            map.insert(m.ip, known);
        }
        *self.map.write().expect("map") = map;
        *self.seen.lock().expect("seen") = Some(stamp);
    }

    fn get(&self, ip: Ipv4Addr) -> Option<Arc<Known>> {
        if let Some(k) = self.map.read().expect("map").get(&ip) {
            return Some(k.clone());
        }
        // A machine that just started may be newer than the last look.
        self.reload();
        self.map.read().expect("map").get(&ip).cloned()
    }
}

struct State {
    fw: Firewall,
    machines: Registry,
    key: KeyPair,
    host: Ipv4Addr,
    open: Mutex<HashMap<Ipv4Addr, usize>>,
}

struct Admitted<'a> {
    st: &'a State,
    ip: Ipv4Addr,
}

impl Drop for Admitted<'_> {
    fn drop(&mut self) {
        let mut open = self.st.open.lock().expect("open");
        if let Some(n) = open.get_mut(&self.ip) {
            *n -= 1;
            if *n == 0 {
                open.remove(&self.ip);
            }
        }
    }
}

impl State {
    fn admit(&self, ip: Ipv4Addr) -> Option<Admitted<'_>> {
        let mut open = self.open.lock().expect("open");
        let n = open.entry(ip).or_default();
        if *n >= PER_MACHINE {
            return None;
        }
        *n += 1;
        Some(Admitted { st: self, ip })
    }
}

fn host_address(network: &str) -> anyhow::Result<Ipv4Addr> {
    let (addr, prefix) = network
        .split_once('/')
        .context("--machine-network: <address>/<prefix>")?;
    let addr: Ipv4Addr = addr.parse()?;
    let prefix: u32 = prefix.parse()?;
    anyhow::ensure!(prefix <= 30, "--machine-network: prefix too long");
    let mask = u32::MAX << (32 - prefix);
    Ok(Ipv4Addr::from((u32::from(addr) & mask) + 1))
}

pub async fn run(args: crate::Args) -> anyhow::Result<()> {
    let host = host_address(&args.machine_network)?;
    let st = Arc::new(State {
        fw: Firewall::new(&args.firewall)?,
        machines: Registry {
            path: args.machines.clone(),
            seen: Mutex::default(),
            map: RwLock::default(),
        },
        key: KeyPair::generate()?,
        host,
        open: Mutex::default(),
    });
    st.machines.reload();
    crate::report::start(args.report.clone());
    {
        let st = st.clone();
        std::thread::Builder::new()
            .name("quic".into())
            .spawn(move || quic(&st))?;
    }
    {
        let st = st.clone();
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_secs(1)).await;
                st.machines.reload();
            }
        });
    }
    // The bridge's address is the host agent's to add.
    let mut said = false;
    let listener = loop {
        match TcpListener::bind((host, args.port)).await {
            Ok(l) => break l,
            Err(e) => {
                if !said {
                    tracing::info!(address = %host, port = args.port, error = %e, "waiting for the machines' bridge");
                    said = true;
                }
                tokio::time::sleep(Duration::from_secs(2)).await;
            }
        }
    };
    tracing::info!(address = %host, port = args.port, "egress proxy listening");
    loop {
        let (stream, peer) = match listener.accept().await {
            Ok(a) => a,
            Err(e) => {
                tracing::warn!(error = %e, "accepting");
                tokio::time::sleep(Duration::from_millis(100)).await;
                continue;
            }
        };
        let st = st.clone();
        tokio::spawn(async move {
            if let Err(e) = conn(&st, stream, peer).await {
                tracing::debug!(%peer, error = format!("{e:#}"), "connection");
            }
        });
    }
}

/// The machines' QUIC handshakes, from the host agent's queue. Until it's
/// bound, the kernel drops them, and clients fall back to TCP.
fn quic(st: &State) {
    loop {
        if let Err(e) = quic_queue(st) {
            tracing::error!(
                queue = crate::QUIC_QUEUE,
                error = format!("{e:#}"),
                "the QUIC queue: machines' QUIC is dropped until it's back"
            );
        }
        std::thread::sleep(Duration::from_secs(5));
    }
}

fn quic_queue(st: &State) -> anyhow::Result<()> {
    use std::os::fd::AsFd;

    use nfq::Verdict;
    use nix::poll::{PollFd, PollFlags, PollTimeout};

    let n = crate::QUIC_QUEUE;
    let mut q = nfq::Queue::open().context("opening a netfilter queue socket")?;
    q.bind(n).context("binding it")?;
    q.set_queue_max_len(n, 4096)?;
    q.set_nonblocking(true);
    tracing::info!(queue = n, "reading machines' QUIC handshakes");
    let mut inspector = crate::quic::Inspector::default();
    loop {
        {
            let mut fds = [PollFd::new(q.as_fd(), PollFlags::POLLIN)];
            nix::poll::poll(&mut fds, PollTimeout::from(250u16))?;
        }
        loop {
            let mut msg = match q.recv() {
                Ok(m) => m,
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                Err(e) => return Err(e.into()),
            };
            let Some((src, dst, d)) = udp(msg.get_payload()) else {
                msg.set_verdict(Verdict::Drop);
                q.verdict(msg)?;
                continue;
            };
            let d = d.to_vec();
            let decision = inspector.datagram(Instant::now(), src, dst, &d, msg);
            if let Some(h) = decision.hello {
                let ip = *src.ip();
                let id = st.machines.get(ip).map(|m| m.id);
                let host = h.host.as_deref().unwrap_or("");
                if h.allowed {
                    tracing::info!(machine = ?id, %ip, host, %dst, "quic");
                } else {
                    tracing::info!(machine = ?id, %ip, host, %dst, "refused: QUIC to a registry or hidden, so it falls back to TCP");
                }
            }
            for (mut m, pass) in decision.verdicts {
                m.set_verdict(if pass { Verdict::Accept } else { Verdict::Drop });
                q.verdict(m)?;
            }
        }
        for mut m in inspector.expire(Instant::now()) {
            m.set_verdict(Verdict::Drop);
            q.verdict(m)?;
        }
    }
}

/// An IPv4 UDP packet's addresses and payload.
fn udp(p: &[u8]) -> Option<(SocketAddrV4, SocketAddrV4, &[u8])> {
    if p.first()? >> 4 != 4 || *p.get(9)? != 17 {
        return None;
    }
    let ihl = usize::from(p[0] & 0x0f) * 4;
    let total = usize::from(u16::from_be_bytes([*p.get(2)?, *p.get(3)?]));
    let ip = |at: usize| Some(Ipv4Addr::new(*p.get(at)?, p[at + 1], p[at + 2], p[at + 3]));
    let port = |at: usize| Some(u16::from_be_bytes([*p.get(at)?, *p.get(at + 1)?]));
    let src = SocketAddrV4::new(ip(12)?, port(ihl)?);
    let dst = SocketAddrV4::new(ip(16)?, port(ihl + 2)?);
    let body = p.get(ihl + 8..total.min(p.len()))?;
    Some((src, dst, body))
}

fn original_dst(s: &TcpStream) -> io::Result<SocketAddrV4> {
    let a = nix::sys::socket::getsockopt(s, nix::sys::socket::sockopt::OriginalDst)
        .map_err(io::Error::from)?;
    Ok(SocketAddrV4::new(
        Ipv4Addr::from(u32::from_be(a.sin_addr.s_addr)),
        u16::from_be(a.sin_port),
    ))
}

/// Never dialed for a machine, whatever got past the rules: the host and
/// what isn't the internet.
fn forbidden(ip: Ipv4Addr, host: Ipv4Addr) -> bool {
    let o = ip.octets();
    ip == host
        || ip.is_loopback()
        || ip.is_private()
        || ip.is_link_local()
        || ip.is_unspecified()
        || ip.is_broadcast()
        || ip.is_multicast()
        || o[0] == 0
        || o[0] >= 240
        || (o[0] == 100 && (o[1] & 0xc0) == 64)
        || (o[0] == 192 && o[1] == 0 && o[2] == 0)
        || (o[0] == 198 && (o[1] & 0xfe) == 18)
}

/// The connection's first bytes, and the hostname they name.
async fn sniff(stream: &mut TcpStream, port: u16) -> (Vec<u8>, Option<String>) {
    let mut buf = Vec::with_capacity(2048);
    let deadline = tokio::time::Instant::now() + SNIFF;
    loop {
        let sniffed = match port {
            443 => sniff::client_hello(&buf),
            80 => sniff::http_host(&buf),
            _ => Sniffed::Other,
        };
        match sniffed {
            Sniffed::Host(h) => return (buf, h),
            Sniffed::Other => return (buf, None),
            Sniffed::More => {}
        }
        let mut chunk = [0u8; 4096];
        match tokio::time::timeout_at(deadline, stream.read(&mut chunk)).await {
            Ok(Ok(n)) if n > 0 => buf.extend_from_slice(&chunk[..n]),
            _ => return (buf, None),
        }
    }
}

async fn conn(st: &State, mut stream: TcpStream, peer: SocketAddr) -> anyhow::Result<()> {
    let dst = original_dst(&stream).context("its original destination")?;
    let SocketAddr::V4(peer) = peer else {
        return Ok(());
    };
    let ip = *peer.ip();
    if forbidden(*dst.ip(), st.host) {
        tracing::warn!(%ip, %dst, "refused: not the internet");
        return Ok(());
    }
    let Some(_admitted) = st.admit(ip) else {
        tracing::warn!(%ip, "refused: too many connections");
        return Ok(());
    };
    let machine = st.machines.get(ip);
    let id = machine.as_ref().map(|m| m.id);
    let (buf, host) = sniff(&mut stream, dst.port()).await;
    if let Some(h) = host.as_deref()
        && crate::ECH_PUBLIC_NAMES.contains(&h)
    {
        tracing::info!(machine = ?id, %ip, host = h, %dst, "refused: encrypted client hello");
        return Ok(());
    }
    if let Some(registry) = host.as_deref().and_then(crate::registry) {
        match &machine {
            None => {
                tracing::warn!(%ip, host = registry, %dst, "refused: a registry connection from no known machine");
                return Ok(());
            }
            Some(m) if m.ca.is_some() && m.names.iter().any(|n| n == registry) => {
                let tls = dst.port() == 443;
                tracing::info!(machine = %m.id, host = registry, %dst, "checked");
                return serve(
                    st,
                    m,
                    registry,
                    Prefixed {
                        head: buf,
                        at: 0,
                        inner: stream,
                    },
                    tls,
                )
                .await;
            }
            Some(m) if m.ca.is_some() => {
                tracing::info!(machine = %m.id, host = registry, %dst, "unchecked: the machine's CA predates this registry; it's checked once the machine restarts");
            }
            Some(_) => {}
        }
    }
    splice(stream, buf, dst, id, ip, host).await
}

async fn serve(
    st: &State,
    m: &Arc<Known>,
    registry: &'static str,
    io: Prefixed,
    tls: bool,
) -> anyhow::Result<()> {
    let id = m.id;
    let fw = &st.fw;
    let svc = hyper::service::service_fn(move |req| async move {
        Ok::<_, Infallible>(fw.handle(id, registry, req).await)
    });
    let http = hyper::server::conn::http1::Builder::new();
    if tls {
        let cfg = m.config(registry, &st.key)?.context("no CA")?;
        let stream = match tokio_rustls::TlsAcceptor::from(cfg).accept(io).await {
            Ok(s) => s,
            Err(e) => {
                // Most often a client with a CA bundle of its own (a container
                // in the machine, Nix's fetchers).
                tracing::info!(machine = %id, host = registry, error = %e, "TLS with the machine failed: does the client trust the machine's CA?");
                return Ok(());
            }
        };
        http.serve_connection(hyper_util::rt::TokioIo::new(stream), svc)
            .await?;
    } else {
        http.serve_connection(hyper_util::rt::TokioIo::new(io), svc)
            .await?;
    }
    Ok(())
}

async fn splice(
    mut stream: TcpStream,
    head: Vec<u8>,
    dst: SocketAddrV4,
    id: Option<Uuid>,
    ip: Ipv4Addr,
    host: Option<String>,
) -> anyhow::Result<()> {
    let start = Instant::now();
    let mut up = tokio::time::timeout(CONNECT, TcpStream::connect(dst))
        .await
        .context("connecting")??;
    up.write_all(&head).await?;
    let r = tokio::io::copy_bidirectional(&mut stream, &mut up).await;
    let (sent, received) = r.as_ref().map_or((0, 0), |&(a, b)| (a, b));
    tracing::info!(
        machine = ?id,
        %ip,
        host = host.as_deref().unwrap_or(""),
        %dst,
        sent = sent + head.len() as u64,
        received,
        secs = start.elapsed().as_secs(),
        "connection"
    );
    r?;
    Ok(())
}

/// What was read to sniff, then the rest of the stream.
struct Prefixed {
    head: Vec<u8>,
    at: usize,
    inner: TcpStream,
}

impl AsyncRead for Prefixed {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        if self.at < self.head.len() {
            let n = buf.remaining().min(self.head.len() - self.at);
            let at = self.at;
            buf.put_slice(&self.head[at..at + n]);
            self.at += n;
            return Poll::Ready(Ok(()));
        }
        Pin::new(&mut self.inner).poll_read(cx, buf)
    }
}

impl AsyncWrite for Prefixed {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.inner).poll_write(cx, buf)
    }
    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_flush(cx)
    }
    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_is_never_dialed() {
        let host = Ipv4Addr::new(10, 213, 0, 1);
        for ip in [
            "10.213.0.1",
            "127.0.0.1",
            "192.168.1.1",
            "100.64.0.1",
            "169.254.169.254",
            "0.0.0.0",
            "255.255.255.255",
            "224.0.0.1",
            "198.18.0.1",
        ] {
            assert!(forbidden(ip.parse().unwrap(), host), "{ip}");
        }
        assert!(!forbidden(Ipv4Addr::new(104, 16, 0, 1), host));
        assert_eq!(host_address("10.213.0.0/16").unwrap(), host);
    }
}
