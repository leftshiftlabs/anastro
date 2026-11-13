//! The inference and Git gateway inside a machine (§17.4, §19.2): the guest agent listens
//! on the guest's loopback ([`GATEWAY_LISTEN`](anastro_agent_proto::secrets::GATEWAY_LISTEN), where `OPENAI_BASE_URL` and
//! `ANTHROPIC_BASE_URL` point) and relays each connection, byte for byte, to
//! the host's vsock port [`GATEWAY_PORT`]. The host agent there speaks HTTP
//! and decides what passes; this end only carries it, as machines can't
//! reach the control plane over IP (§2.3).

use std::future::Future;
use std::io;
use std::time::Duration;

use anastro_agent_proto::secrets::GATEWAY_PORT;
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpListener;

/// Listen on the guest's loopback, trying again while something else holds
/// it, and relay to the host's [`GATEWAY_PORT`].
#[cfg(target_os = "linux")]
pub async fn run() {
    use anastro_agent_proto::secrets::GATEWAY_LISTEN;
    use tokio_vsock::{VMADDR_CID_HOST, VsockAddr, VsockStream};
    let mut said = false;
    let listener = loop {
        match TcpListener::bind(GATEWAY_LISTEN).await {
            Ok(l) => break l,
            Err(e) => {
                if !said {
                    crate::agent::log(format!("listening on {GATEWAY_LISTEN}: {e}; trying again"));
                    said = true;
                }
                tokio::time::sleep(Duration::from_secs(5)).await;
            }
        }
    };
    crate::agent::log(format!(
        "relaying {GATEWAY_LISTEN} to the host's vsock port {GATEWAY_PORT}"
    ));
    relay(listener, || {
        VsockStream::connect(VsockAddr::new(VMADDR_CID_HOST, GATEWAY_PORT))
    })
    .await
}

/// Each connection to `listener`, to a stream `connect` opens.
pub async fn relay<C, F, S>(listener: TcpListener, connect: C)
where
    C: Fn() -> F + Clone + Send + 'static,
    F: Future<Output = io::Result<S>> + Send,
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    loop {
        let mut local = match listener.accept().await {
            Ok((s, _)) => s,
            Err(_) => {
                tokio::time::sleep(Duration::from_millis(100)).await;
                continue;
            }
        };
        let connect = connect.clone();
        tokio::spawn(async move {
            match connect().await {
                Ok(mut host) => {
                    let _ = tokio::io::copy_bidirectional(&mut local, &mut host).await;
                }
                Err(e) => {
                    let detail = format!(
                        "the host agent isn't reachable on vsock port {GATEWAY_PORT}: {e}\n"
                    );
                    let reply = format!(
                        "HTTP/1.1 502 Bad Gateway\r\ncontent-type: text/plain\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{detail}",
                        detail.len()
                    );
                    let _ = local.write_all(reply.as_bytes()).await;
                    // Closing with the request unread would reset the
                    // connection before the caller reads the reply.
                    let _ = local.shutdown().await;
                    let mut sink = tokio::io::sink();
                    let _ = tokio::time::timeout(
                        Duration::from_secs(1),
                        tokio::io::copy(&mut local, &mut sink),
                    )
                    .await;
                }
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::AsyncReadExt;

    async fn get(addr: std::net::SocketAddr) -> String {
        let mut s = tokio::net::TcpStream::connect(addr).await.unwrap();
        s.write_all(b"GET /v1/inference/models HTTP/1.1\r\nhost: x\r\nconnection: close\r\n\r\n")
            .await
            .unwrap();
        let mut out = String::new();
        s.read_to_string(&mut out).await.unwrap();
        out
    }

    #[tokio::test]
    async fn relays_connections_to_the_host() {
        let dir = std::env::temp_dir().join(format!("anastro-gw-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("gateway.sock");
        let _ = std::fs::remove_file(&path);
        let host = tokio::net::UnixListener::bind(&path).unwrap();
        tokio::spawn(async move {
            loop {
                let (mut s, _) = host.accept().await.unwrap();
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 1024];
                    let n = s.read(&mut buf).await.unwrap();
                    let first = String::from_utf8_lossy(&buf[..n])
                        .lines()
                        .next()
                        .unwrap()
                        .to_owned();
                    let body = format!("host saw {first}");
                    let reply = format!(
                        "HTTP/1.1 200 OK\r\ncontent-length: {}\r\n\r\n{body}",
                        body.len()
                    );
                    s.write_all(reply.as_bytes()).await.unwrap();
                });
            }
        });
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let p = path.clone();
        tokio::spawn(relay(listener, move || {
            let p = p.clone();
            async move { tokio::net::UnixStream::connect(p).await }
        }));
        for _ in 0..2 {
            let out = get(addr).await;
            assert!(
                out.ends_with("host saw GET /v1/inference/models HTTP/1.1"),
                "{out}"
            );
        }

        // No host agent: a 502 the caller can read, not a hang.
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let gone = dir.join("nothing.sock");
        tokio::spawn(relay(listener, move || {
            let gone = gone.clone();
            async move { tokio::net::UnixStream::connect(gone).await }
        }));
        let out = get(addr).await;
        assert!(out.starts_with("HTTP/1.1 502 Bad Gateway"), "{out}");
        std::fs::remove_dir_all(dir).ok();
    }
}

/// SSH reverse forwarding supplies this socket inside a dedicated Tart VM.
#[cfg(target_os = "macos")]
pub async fn run() {
    loop {
        match TcpListener::bind(anastro_agent_proto::secrets::GATEWAY_LISTEN).await {
            Ok(listener) => {
                relay(listener, || {
                    tokio::net::UnixStream::connect("/Users/anastro/.anastro/gateway.sock")
                })
                .await;
                return;
            }
            Err(_) => tokio::time::sleep(Duration::from_secs(5)).await,
        }
    }
}
