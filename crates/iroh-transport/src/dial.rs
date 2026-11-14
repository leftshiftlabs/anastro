//! Dialing out with the node's identity for a local process (§5.2). `apid`
//! has no iroh endpoint of its own: to reach a host agent's `anastro/host/1`
//! it asks `machined` over a Unix socket, with a line naming the peer and its
//! address hints (`<endpoint id>[ <addr>,<addr>…]`). `machined` answers `ok`
//! and the socket then carries a fresh bidirectional stream to the peer, or
//! answers `error: <why>` and closes it.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::Context as _;
use iroh::endpoint::{Connection, RecvStream, SendStream};
use iroh::{Endpoint, EndpointAddr, EndpointId, RelayUrl, TransportAddr};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{UnixListener, UnixStream};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// Who may be dialed: `machined` passes the enrolled host agents.
pub type Allowed = Arc<dyn Fn(&EndpointId) -> bool + Send + Sync>;

/// Dial `alpn` on the peers callers on `listener` name, if `allowed`. One
/// connection per peer, reused across streams. Whoever can connect to the
/// socket speaks to those peers as this node: keep it to `apid`'s group.
pub async fn serve_dial(
    listener: UnixListener,
    endpoint: Endpoint,
    alpn: &'static [u8],
    allowed: Allowed,
) {
    let conns: Arc<Mutex<HashMap<EndpointId, Connection>>> = Arc::default();
    loop {
        let mut local = match listener.accept().await {
            Ok((s, _)) => s,
            Err(e) => {
                tracing::warn!(error = %e, "accepting a dial request");
                tokio::time::sleep(Duration::from_millis(100)).await;
                continue;
            }
        };
        let (endpoint, conns, allowed) = (endpoint.clone(), conns.clone(), allowed.clone());
        tokio::spawn(async move {
            let stream = async {
                let addr = parse_request(&read_line(&mut local).await?)?;
                anyhow::ensure!(
                    allowed(&addr.id),
                    "{} may not be dialed",
                    addr.id.fmt_short()
                );
                open(&endpoint, &conns, addr, alpn).await
            };
            match stream.await {
                Ok((send, recv)) => {
                    if local.write_all(b"ok\n").await.is_err() {
                        return;
                    }
                    let mut remote = tokio::io::join(recv, send);
                    if let Err(e) = tokio::io::copy_bidirectional(&mut local, &mut remote).await {
                        tracing::debug!(error = %e, "dialed stream");
                    }
                }
                Err(e) => {
                    tracing::info!(error = format!("{e:#}"), "dial request refused");
                    local
                        .write_all(format!("error: {e:#}\n").as_bytes())
                        .await
                        .ok();
                }
            }
        });
    }
}

/// Streams to peers on one ALPN, one connection per peer reused across
/// them.
#[derive(Clone)]
pub struct Streams {
    endpoint: Endpoint,
    alpn: &'static [u8],
    conns: Arc<Mutex<HashMap<EndpointId, Connection>>>,
}

impl Streams {
    pub fn new(endpoint: Endpoint, alpn: &'static [u8]) -> Self {
        Self {
            endpoint,
            alpn,
            conns: Arc::default(),
        }
    }

    pub fn id(&self) -> EndpointId {
        self.endpoint.id()
    }

    /// A fresh bidirectional stream to `addr`.
    pub async fn open(
        &self,
        addr: EndpointAddr,
    ) -> anyhow::Result<tokio::io::Join<RecvStream, SendStream>> {
        let (send, recv) = open(&self.endpoint, &self.conns, addr, self.alpn).await?;
        Ok(tokio::io::join(recv, send))
    }
}

async fn open(
    endpoint: &Endpoint,
    conns: &Mutex<HashMap<EndpointId, Connection>>,
    addr: EndpointAddr,
    alpn: &[u8],
) -> anyhow::Result<(SendStream, RecvStream)> {
    let id = addr.id;
    let cached = conns.lock().expect("dial cache").get(&id).cloned();
    if let Some(conn) = cached.filter(|c| c.close_reason().is_none())
        && let Ok(stream) = conn.open_bi().await
    {
        return Ok(stream);
    }
    let conn = tokio::time::timeout(CONNECT_TIMEOUT, endpoint.connect(addr, alpn))
        .await
        .with_context(|| format!("timed out connecting to {}", id.fmt_short()))?
        .with_context(|| format!("connecting to {}", id.fmt_short()))?;
    conns.lock().expect("dial cache").insert(id, conn.clone());
    Ok(conn.open_bi().await?)
}

fn parse_request(line: &str) -> anyhow::Result<EndpointAddr> {
    let mut parts = line.split_whitespace();
    let id: EndpointId = parts
        .next()
        .context("empty dial request")?
        .parse()
        .context("dial request: endpoint ID")?;
    let addrs = parts
        .next()
        .map(|a| {
            a.split(',')
                .filter(|a| !a.is_empty())
                .map(|a| {
                    if a.starts_with("http://") || a.starts_with("https://") {
                        a.parse::<RelayUrl>()
                            .map(TransportAddr::Relay)
                            .with_context(|| format!("relay {a:?}"))
                    } else {
                        a.parse::<SocketAddr>()
                            .map(TransportAddr::Ip)
                            .with_context(|| format!("address {a:?}"))
                    }
                })
                .collect::<anyhow::Result<Vec<_>>>()
        })
        .transpose()?
        .unwrap_or_default();
    Ok(EndpointAddr::new(id).with_addrs(addrs))
}

/// One line, a byte at a time so nothing after it is consumed.
async fn read_line(stream: &mut UnixStream) -> anyhow::Result<String> {
    let mut line = Vec::with_capacity(64);
    loop {
        let byte = stream.read_u8().await?;
        if byte == b'\n' {
            break;
        }
        line.push(byte);
        anyhow::ensure!(line.len() <= 4096, "line too long");
    }
    Ok(String::from_utf8(line)?)
}

/// Ask `machined` on `socket` for a stream to `id`, trying `addrs` as hints.
pub async fn dial(
    socket: &Path,
    id: EndpointId,
    addrs: &[SocketAddr],
) -> anyhow::Result<UnixStream> {
    dial_addr(
        socket,
        &EndpointAddr::new(id).with_addrs(addrs.iter().copied().map(TransportAddr::Ip)),
    )
    .await
}

/// [`dial`] with every hint `addr` has: direct addresses and relay URLs (a
/// host agent behind NAT is reached through its relay, §11.3).
pub async fn dial_addr(socket: &Path, addr: &EndpointAddr) -> anyhow::Result<UnixStream> {
    let mut stream = UnixStream::connect(socket)
        .await
        .with_context(|| format!("connecting to {}", socket.display()))?;
    let hints: Vec<String> = addr
        .addrs
        .iter()
        .filter_map(|a| match a {
            TransportAddr::Ip(ip) => Some(ip.to_string()),
            TransportAddr::Relay(url) => Some(url.to_string()),
            _ => None,
        })
        .collect();
    stream
        .write_all(format!("{} {}\n", addr.id, hints.join(",")).as_bytes())
        .await?;
    let answer = read_line(&mut stream).await?;
    match answer.strip_prefix("error: ") {
        None if answer == "ok" => Ok(stream),
        None => anyhow::bail!("unexpected answer from machined: {answer:?}"),
        Some(why) => anyhow::bail!("{why}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_requests() {
        let id = iroh::SecretKey::generate().public();
        let addr = parse_request(&format!("{id} 10.0.0.5:7444,[::1]:7445")).unwrap();
        assert_eq!(addr.id, id);
        assert_eq!(addr.ip_addrs().count(), 2);
        assert_eq!(
            parse_request(&format!("{id} ")).unwrap().ip_addrs().count(),
            0
        );
        let relayed =
            parse_request(&format!("{id} 10.0.0.5:7444,https://relay-1.example.com/")).unwrap();
        assert_eq!(relayed.ip_addrs().count(), 1);
        assert_eq!(
            relayed.relay_urls().next().unwrap().as_str(),
            "https://relay-1.example.com/"
        );
        assert!(parse_request("nope").is_err());
    }
}
