//! Talking to the guest agent (§14), over Cloud Hypervisor's hybrid vsock: the
//! VM's vsock device is a Unix socket on the host. A connection to it says
//! `CONNECT <port>\n`, Cloud Hypervisor answers `OK <host port>\n` once the
//! guest has accepted, and the stream is then the guest connection. Frames are
//! as [`anastro_agent_proto::guest`] defines them.

use std::path::Path;
use std::time::Duration;

use anastro_agent_proto::guest::{GuestEvent, GuestRequest, VSOCK_PORT};
use anyhow::{Context, bail};
use serde::Serialize;
use serde::de::DeserializeOwned;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::UnixStream;

/// Larger frames are refused rather than buffered.
const MAX_FRAME: u32 = 16 << 20;

/// A connection to the guest agent.
pub async fn connect(socket: &Path) -> anyhow::Result<UnixStream> {
    let mut stream = UnixStream::connect(socket)
        .await
        .with_context(|| format!("connecting to {}", socket.display()))?;
    stream
        .write_all(format!("CONNECT {VSOCK_PORT}\n").as_bytes())
        .await?;
    // A byte at a time: what follows the line is the guest's.
    let mut line = Vec::new();
    loop {
        let byte = stream
            .read_u8()
            .await
            .context("the guest agent isn't listening")?;
        if byte == b'\n' {
            break;
        }
        line.push(byte);
        if line.len() > 64 {
            bail!("hybrid vsock: answer too long");
        }
    }
    if !line.starts_with(b"OK ") {
        bail!("hybrid vsock: {}", String::from_utf8_lossy(&line));
    }
    Ok(stream)
}

pub async fn send<W: AsyncWrite + Unpin, T: Serialize>(w: &mut W, frame: &T) -> anyhow::Result<()> {
    let json = serde_json::to_vec(frame)?;
    w.write_all(&u32::try_from(json.len())?.to_be_bytes())
        .await?;
    w.write_all(&json).await?;
    w.flush().await?;
    Ok(())
}

/// The next frame; `None` once the other side has closed the connection.
pub async fn recv<R: AsyncRead + Unpin, T: DeserializeOwned>(
    r: &mut R,
) -> anyhow::Result<Option<T>> {
    let mut len = [0u8; 4];
    match r.read_exact(&mut len).await {
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(e) => return Err(e.into()),
    }
    let len = u32::from_be_bytes(len);
    if len > MAX_FRAME {
        bail!("guest frame of {len} bytes");
    }
    let mut buf = vec![0u8; len as usize];
    r.read_exact(&mut buf).await?;
    Ok(Some(serde_json::from_slice(&buf).context("guest frame")?))
}

/// The guest agent's version, once it answers.
pub async fn ping(socket: &Path) -> anyhow::Result<String> {
    let mut stream = tokio::time::timeout(Duration::from_secs(5), connect(socket)).await??;
    send(&mut stream, &GuestRequest::Ping).await?;
    match tokio::time::timeout(Duration::from_secs(5), recv(&mut stream)).await?? {
        Some(GuestEvent::Ready { version }) => Ok(version),
        other => bail!("the guest agent answered a ping with {other:?}"),
    }
}

/// Flush the guest's filesystems (`syncfs()` on the workspace and the root),
/// the first step of a checkpoint's barrier (§13.7). A guest that doesn't
/// answer in time fails the checkpoint rather than leaving it inconsistent.
pub async fn sync(socket: &Path, timeout: Duration) -> anyhow::Result<()> {
    tokio::time::timeout(timeout, async {
        let mut stream = connect(socket).await?;
        send(&mut stream, &GuestRequest::Sync).await?;
        match recv(&mut stream).await? {
            Some(GuestEvent::Done) => Ok(()),
            Some(GuestEvent::Error { message }) => bail!("the guest couldn't flush: {message}"),
            other => bail!("the guest agent answered a sync with {other:?}"),
        }
    })
    .await
    .with_context(|| format!("the guest didn't flush within {timeout:?}"))?
}

/// Ask the guest to power off; returns once it has taken the request.
pub async fn shutdown(socket: &Path) -> anyhow::Result<()> {
    let mut stream = tokio::time::timeout(Duration::from_secs(5), connect(socket)).await??;
    send(&mut stream, &GuestRequest::Shutdown).await?;
    // It may power off before it answers.
    let _ = tokio::time::timeout(Duration::from_secs(5), recv::<_, GuestEvent>(&mut stream)).await;
    Ok(())
}

/// A stand-in guest agent behind a hybrid vsock socket, for tests.
#[cfg(test)]
pub mod fake {
    use std::path::Path;

    use anastro_agent_proto::ExecEvent;
    use anastro_agent_proto::guest::{GuestEvent, GuestRequest};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::UnixListener;

    use super::{recv, send};

    /// Requests it answers:
    /// - `Exec` of `echo <words>`: `<words>\n` on stdout, exit 0; of `env`:
    ///   the request's environment, `K=V` lines; of `sleep`: waits for a
    ///   signal and exits with it; anything else: exit 127.
    /// - `Terminal`: its environment as `K=V` lines, then echoes bytes back,
    ///   upper-cased.
    /// - `Sync`, `Signal`: done.
    pub fn serve(
        socket: &Path,
        on_shutdown: impl Fn() + Send + Sync + 'static,
    ) -> tokio::task::JoinHandle<()> {
        let _ = std::fs::remove_file(socket);
        let listener = UnixListener::bind(socket).expect("bind fake vsock");
        let on_shutdown = std::sync::Arc::new(on_shutdown);
        tokio::spawn(async move {
            loop {
                let Ok((mut s, _)) = listener.accept().await else {
                    return;
                };
                let on_shutdown = on_shutdown.clone();
                tokio::spawn(async move {
                    let mut line = Vec::new();
                    loop {
                        let b = s.read_u8().await.unwrap();
                        if b == b'\n' {
                            break;
                        }
                        line.push(b);
                    }
                    assert_eq!(line, b"CONNECT 1024");
                    s.write_all(b"OK 1073741824\n").await.unwrap();
                    let event = |e| GuestEvent::Exec(e);
                    match recv(&mut s).await.unwrap().unwrap_or(GuestRequest::Ping) {
                        GuestRequest::Ping => {
                            send(
                                &mut s,
                                &GuestEvent::Ready {
                                    version: "fake".into(),
                                },
                            )
                            .await
                            .ok();
                        }
                        GuestRequest::Exec(req) => {
                            let words = req.command.split_whitespace().collect::<Vec<_>>();
                            match words.first().copied() {
                                Some("echo") => {
                                    let data = format!("{}\n", words[1..].join(" "));
                                    send(&mut s, &event(ExecEvent::Stdout { data })).await.ok();
                                    send(
                                        &mut s,
                                        &event(ExecEvent::Exit {
                                            code: Some(0),
                                            signal: None,
                                        }),
                                    )
                                    .await
                                    .ok();
                                }
                                Some("env") => {
                                    let data: String =
                                        req.env.iter().map(|(k, v)| format!("{k}={v}\n")).collect();
                                    send(&mut s, &event(ExecEvent::Stdout { data })).await.ok();
                                    send(
                                        &mut s,
                                        &event(ExecEvent::Exit {
                                            code: Some(0),
                                            signal: None,
                                        }),
                                    )
                                    .await
                                    .ok();
                                }
                                Some("sleep") => {
                                    let signal = match recv(&mut s).await {
                                        Ok(Some(GuestRequest::Signal { signal })) => signal,
                                        _ => return,
                                    };
                                    send(
                                        &mut s,
                                        &event(ExecEvent::Exit {
                                            code: None,
                                            signal: Some(signal),
                                        }),
                                    )
                                    .await
                                    .ok();
                                }
                                _ => {
                                    send(
                                        &mut s,
                                        &event(ExecEvent::Exit {
                                            code: Some(127),
                                            signal: None,
                                        }),
                                    )
                                    .await
                                    .ok();
                                }
                            }
                            send(&mut s, &GuestEvent::Done).await.ok();
                        }
                        GuestRequest::Terminal { env, .. } => {
                            let vars: String =
                                env.iter().map(|(k, v)| format!("{k}={v}\n")).collect();
                            if s.write_all(vars.as_bytes()).await.is_err() {
                                return;
                            }
                            let mut buf = [0u8; 1024];
                            loop {
                                let n = match s.read(&mut buf).await {
                                    Ok(0) | Err(_) => return,
                                    Ok(n) => n,
                                };
                                if s.write_all(&buf[..n].to_ascii_uppercase()).await.is_err() {
                                    return;
                                }
                            }
                        }
                        GuestRequest::Shutdown => {
                            on_shutdown();
                            send(&mut s, &GuestEvent::Done).await.ok();
                        }
                        GuestRequest::Sync | GuestRequest::Signal { .. } => {
                            send(&mut s, &GuestEvent::Done).await.ok();
                        }
                    }
                });
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn pings_through_hybrid_vsock() {
        let dir = tempfile::tempdir_in("/tmp").unwrap();
        let socket = dir.path().join("vsock.sock");
        let task = fake::serve(&socket, || {});
        assert_eq!(ping(&socket).await.unwrap(), "fake");
        task.abort();
    }

    #[tokio::test]
    async fn refuses_without_a_listener() {
        let dir = tempfile::tempdir_in("/tmp").unwrap();
        let socket = dir.path().join("vsock.sock");
        let listener = tokio::net::UnixListener::bind(&socket).unwrap();
        // Cloud Hypervisor closes the connection when nothing listens on the port.
        tokio::spawn(async move {
            let (s, _) = listener.accept().await.unwrap();
            drop(s);
        });
        assert!(connect(&socket).await.is_err());
    }
}
