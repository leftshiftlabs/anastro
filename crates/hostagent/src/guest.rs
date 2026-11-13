//! Talking to the guest agent (§14), over Cloud Hypervisor's hybrid vsock: the
//! VM's vsock device is a Unix socket on the host. A connection to it says
//! `CONNECT <port>\n`, Cloud Hypervisor answers `OK <host port>\n` once the
//! guest has accepted, and the stream is then the guest connection. Frames are
//! as [`anastro_agent_proto::guest`] defines them.

use std::path::Path;
use std::time::Duration;

use anastro_agent_proto::guest::{GuestEvent, GuestRequest, VSOCK_PORT, WORKSPACE_READ_MAX};
use anastro_agent_proto::{FileWritten, WriteFile};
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
    if socket.file_name().is_some_and(|n| n == "guest.sock") {
        return Ok(stream);
    }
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
    Ok(ready(socket).await?.0)
}

/// Its version, and whether it keeps sessions (§9.6).
async fn ready(socket: &Path) -> anyhow::Result<(String, bool)> {
    let mut stream = tokio::time::timeout(Duration::from_secs(5), connect(socket)).await??;
    send(&mut stream, &GuestRequest::Ping).await?;
    match tokio::time::timeout(Duration::from_secs(5), recv(&mut stream)).await?? {
        Some(GuestEvent::Ready { version, sessions }) => Ok((version, sessions)),
        other => bail!("the guest agent answered a ping with {other:?}"),
    }
}

/// Whether the guest agent keeps commands and terminals across connections:
/// one booted before it did doesn't.
pub async fn sessions(socket: &Path) -> bool {
    ready(socket).await.is_ok_and(|(_, s)| s)
}

/// One request answered by `Done`.
async fn done(socket: &Path, req: &GuestRequest) -> anyhow::Result<()> {
    let mut stream = tokio::time::timeout(Duration::from_secs(5), connect(socket)).await??;
    send(&mut stream, req).await?;
    match tokio::time::timeout(Duration::from_secs(5), recv(&mut stream)).await?? {
        Some(GuestEvent::Done) => Ok(()),
        Some(GuestEvent::Error { message }) => bail!("{message}"),
        other => bail!("the guest agent answered {other:?}"),
    }
}

/// End a session: a terminal is hung up, a command killed.
pub async fn close(socket: &Path, session: &str) -> anyhow::Result<()> {
    done(
        socket,
        &GuestRequest::Close {
            session: session.to_owned(),
        },
    )
    .await
}

/// Signal every command the guest runs.
pub async fn signal(socket: &Path, signal: i32) -> anyhow::Result<()> {
    done(socket, &GuestRequest::Signal { signal }).await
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

/// How the guest answered a write.
#[derive(Debug)]
pub enum Written {
    Done(FileWritten),
    /// The file doesn't hold what `expected_sha256` says: the SHA-256 of what
    /// it holds, `None` if it's gone.
    Conflict(Option<String>),
    /// A bad path, a directory, a link out of the workspace.
    Refused(String),
}

/// Replace a file in the guest's workspace (§13.11).
pub async fn write_file(
    socket: &Path,
    req: &WriteFile,
    timeout: Duration,
) -> anyhow::Result<Written> {
    tokio::time::timeout(timeout, async {
        let mut stream = connect(socket).await?;
        send(&mut stream, &GuestRequest::WriteFile(req.clone())).await?;
        match recv(&mut stream).await? {
            Some(GuestEvent::Written(w)) => Ok(Written::Done(w)),
            Some(GuestEvent::Conflict { sha256 }) => Ok(Written::Conflict(sha256)),
            Some(GuestEvent::Error { message }) if message.starts_with("bad request") => {
                bail!("the guest agent is too old to write files: restart the machine")
            }
            Some(GuestEvent::Error { message }) => Ok(Written::Refused(message)),
            other => bail!("the guest agent answered a write with {other:?}"),
        }
    })
    .await
    .with_context(|| format!("the guest didn't write within {timeout:?}"))?
}

/// Ask the guest to power off; returns once it has taken the request.
pub async fn shutdown(socket: &Path) -> anyhow::Result<()> {
    let mut stream = tokio::time::timeout(Duration::from_secs(5), connect(socket)).await??;
    send(&mut stream, &GuestRequest::Shutdown).await?;
    // It may power off before it answers.
    let _ = tokio::time::timeout(Duration::from_secs(5), recv::<_, GuestEvent>(&mut stream)).await;
    Ok(())
}

/// A stand-in guest agent behind a hybrid vsock socket, for tests, keeping
/// sessions as the real one does ([`anastro_guest::session`]).
#[cfg(test)]
pub mod fake {
    use std::collections::HashMap;
    use std::path::Path;
    use std::sync::{Arc, LazyLock, Mutex};
    use std::time::Duration;

    use anastro_agent_proto::guest::{GuestEvent, GuestRequest};
    use anastro_agent_proto::{ExecEvent, ExecRequest};
    use anastro_guest::session::{self, BoxFuture, Control, End, Kind, STDOUT, Session, Sessions};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::{UnixListener, UnixStream};
    use tokio::sync::mpsc;

    use super::{recv, send};

    /// Each machine's sessions, by the directory its socket is in (the
    /// machine's ID): the guest's memory, which a live move carries to the
    /// target host's socket.
    static GUESTS: LazyLock<Mutex<HashMap<String, Sessions>>> = LazyLock::new(Default::default);
    static WORKSPACE_READS: LazyLock<Mutex<Vec<(std::path::PathBuf, String, u64)>>> =
        LazyLock::new(Default::default);

    fn sessions(socket: &Path) -> Sessions {
        let key = socket
            .parent()
            .and_then(|p| p.file_name())
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        GUESTS.lock().unwrap().entry(key).or_default().clone()
    }

    /// A stand-in process: where its signals and keystrokes go.
    struct Proc {
        signals: mpsc::UnboundedSender<i32>,
        keys: Option<mpsc::UnboundedSender<Vec<u8>>>,
    }

    impl Control for Proc {
        fn signal(&self, signal: i32) -> Result<(), String> {
            let _ = self.signals.send(signal);
            Ok(())
        }

        fn close(&self) {
            let _ = self.signals.send(9);
        }

        fn write<'a>(&'a self, bytes: &'a [u8]) -> BoxFuture<'a, std::io::Result<()>> {
            if let Some(k) = &self.keys {
                let _ = k.send(bytes.to_vec());
            }
            Box::pin(async { Ok(()) })
        }
    }

    /// Requests it answers:
    /// - `Exec` of `echo <words>`: `<words>\n` on stdout, exit 0; of `env`:
    ///   the request's environment, `K=V` lines; of `sleep`: waits for a
    ///   signal and exits with it; of `count <n> <ms>`: `1\n` to `<n>\n`,
    ///   one every `<ms>`, exit 0; anything else: exit 127.
    /// - `Terminal`: its environment as `K=V` lines, then echoes bytes back,
    ///   upper-cased.
    /// - Attaching, `Close`, `Sync`, `Signal`: as the real one.
    /// - `WriteFile`: as the real one, in [`workspace`].
    ///
    /// The task's connections go with it, as a VM's do when it stops.
    pub fn serve(
        socket: &Path,
        on_shutdown: impl Fn() + Send + Sync + 'static,
    ) -> tokio::task::JoinHandle<()> {
        let _ = std::fs::remove_file(socket);
        let listener = UnixListener::bind(socket).expect("bind fake vsock");
        let on_shutdown: Arc<dyn Fn() + Send + Sync> = Arc::new(on_shutdown);
        let sessions = sessions(socket);
        let workspace = workspace(socket);
        let direct = socket.file_name().is_some_and(|n| n == "guest.sock");
        tokio::spawn(async move {
            let mut conns = tokio::task::JoinSet::new();
            loop {
                let Ok((s, _)) = listener.accept().await else {
                    return;
                };
                while conns.try_join_next().is_some() {}
                conns.spawn(handle(
                    s,
                    sessions.clone(),
                    workspace.clone(),
                    on_shutdown.clone(),
                    direct,
                ));
            }
        })
    }

    pub fn serve_direct(
        socket: &Path,
        on_shutdown: impl Fn() + Send + Sync + 'static,
    ) -> tokio::task::JoinHandle<()> {
        serve(socket, on_shutdown)
    }

    /// Where the stand-in keeps its `/workspace`: beside its socket.
    pub fn workspace(socket: &Path) -> std::path::PathBuf {
        socket.with_file_name("fake-workspace")
    }

    /// Remove and return the bounded workspace reads sent to this fake.
    pub fn workspace_reads(socket: &Path) -> Vec<(String, u64)> {
        let workspace = workspace(socket);
        let mut reads = WORKSPACE_READS.lock().unwrap();
        let mut found = Vec::new();
        reads.retain(|(seen, path, max)| {
            if *seen == workspace {
                found.push((path.clone(), *max));
                false
            } else {
                true
            }
        });
        found
    }

    fn fake_workspace_read(workspace: &Path, path: &str, max: usize) -> anyhow::Result<Vec<u8>> {
        use std::io::Read;
        use std::path::Component;

        anyhow::ensure!(
            Path::new(path)
                .components()
                .all(|component| matches!(component, Component::Normal(_))),
            "path escapes workspace"
        );
        let path = workspace.join(path);
        let metadata = std::fs::symlink_metadata(&path)?;
        anyhow::ensure!(metadata.is_file(), "workspace input isn't a regular file");
        anyhow::ensure!(metadata.len() <= max as u64, "workspace input is too large");
        let mut data = Vec::with_capacity(metadata.len() as usize);
        std::fs::File::open(path)?
            .take(max as u64 + 1)
            .read_to_end(&mut data)?;
        anyhow::ensure!(data.len() <= max, "workspace input grew too large");
        Ok(data)
    }

    async fn handle(
        mut s: UnixStream,
        sessions: Sessions,
        workspace: std::path::PathBuf,
        on_shutdown: Arc<dyn Fn() + Send + Sync>,
        direct: bool,
    ) {
        let mut line = Vec::new();
        if !direct {
            loop {
                let Ok(b) = s.read_u8().await else { return };
                if b == b'\n' {
                    break;
                }
                line.push(b);
            }
            assert_eq!(line, b"CONNECT 1024");
        }
        if !direct && s.write_all(b"OK 1073741824\n").await.is_err() {
            return;
        }
        let req = recv(&mut s)
            .await
            .ok()
            .flatten()
            .unwrap_or(GuestRequest::Ping);
        let (r, mut w) = s.into_split();
        let error = |message: String| GuestEvent::Error { message };
        match req {
            GuestRequest::Ping => {
                let ready = GuestEvent::Ready {
                    version: "fake".into(),
                    sessions: true,
                };
                send(&mut w, &ready).await.ok();
            }
            GuestRequest::Exec(req) => {
                let legacy = req.session.is_none();
                let id = req.session.clone().unwrap_or_else(|| sessions.new_id());
                let (tx, rx) = mpsc::unbounded_channel();
                let proc = Arc::new(Proc {
                    signals: tx,
                    keys: None,
                });
                match sessions.start(&id, Kind::Exec, || Ok((proc as Arc<dyn Control>, ()))) {
                    Ok((session, ())) => {
                        let att = session.attach([0, 0]);
                        tokio::spawn(run(session, req, rx));
                        session::serve_exec(att, r, w, legacy).await.ok();
                    }
                    Err(message) => {
                        send(&mut w, &error(message)).await.ok();
                    }
                }
            }
            GuestRequest::AttachExec {
                session,
                stdout,
                stderr,
            } => match sessions.get(&session) {
                Some(s) => {
                    session::serve_exec(s.attach([stdout, stderr]), r, w, false)
                        .await
                        .ok();
                }
                None => {
                    send(&mut w, &error(format!("no session {session}")))
                        .await
                        .ok();
                }
            },
            GuestRequest::Terminal { env, session, .. } => {
                let legacy = session.is_none();
                let id = session.unwrap_or_else(|| sessions.new_id());
                let (tx, mut signals) = mpsc::unbounded_channel();
                let (ktx, mut keys) = mpsc::unbounded_channel::<Vec<u8>>();
                let proc = Arc::new(Proc {
                    signals: tx,
                    keys: Some(ktx),
                });
                let Ok((session, ())) =
                    sessions.start(&id, Kind::Terminal, || Ok((proc as Arc<dyn Control>, ())))
                else {
                    send(&mut w, &error(format!("session {id} exists")))
                        .await
                        .ok();
                    return;
                };
                let att = session.attach([0, 0]);
                tokio::spawn({
                    let session = session.clone();
                    async move {
                        let vars: String = env.iter().map(|(k, v)| format!("{k}={v}\n")).collect();
                        session.push(STDOUT, vars.into_bytes()).await;
                        loop {
                            tokio::select! {
                                Some(k) = keys.recv() => session.push(STDOUT, k.to_ascii_uppercase()).await,
                                _ = signals.recv() => break,
                            }
                        }
                        session.end(End::Terminal);
                    }
                });
                session::serve_terminal(att, r, w, legacy).await.ok();
            }
            GuestRequest::AttachTerminal { session, offset } => match sessions.get(&session) {
                Some(s) => {
                    session::serve_terminal(s.attach([offset, 0]), r, w, false)
                        .await
                        .ok();
                }
                None => {
                    send(&mut w, &error(format!("no session {session}")))
                        .await
                        .ok();
                }
            },
            GuestRequest::Close { session } => {
                let answer = if sessions.close(&session) {
                    GuestEvent::Done
                } else {
                    error(format!("no session {session}"))
                };
                send(&mut w, &answer).await.ok();
            }
            GuestRequest::Signal { signal } => {
                let _ = sessions.signal_execs(signal);
                send(&mut w, &GuestEvent::Done).await.ok();
            }
            GuestRequest::Shutdown => {
                on_shutdown();
                send(&mut w, &GuestEvent::Done).await.ok();
            }
            GuestRequest::Sync => {
                send(&mut w, &GuestEvent::Done).await.ok();
            }
            // A DevTools port that answers in capitals.
            GuestRequest::Browser => {
                let path = "/devtools/browser/fake".to_owned();
                if send(&mut w, &GuestEvent::Browser { path }).await.is_err() {
                    return;
                }
                let mut buf = [0u8; 1024];
                let mut r = r;
                while let Ok(n @ 1..) = r.read(&mut buf).await {
                    if w.write_all(&buf[..n].to_ascii_uppercase()).await.is_err() {
                        return;
                    }
                }
            }
            GuestRequest::WorkspaceRead { .. } => {
                send(
                    &mut w,
                    &error("unbounded workspace reads are unsupported".into()),
                )
                .await
                .ok();
            }
            GuestRequest::WorkspaceReadBounded { path, max } => {
                WORKSPACE_READS
                    .lock()
                    .unwrap()
                    .push((workspace.clone(), path.clone(), max));
                let answer = usize::try_from(max)
                    .map_err(anyhow::Error::from)
                    .and_then(|max| {
                        anyhow::ensure!(
                            max <= anastro_agent_proto::guest::WORKSPACE_READ_MAX,
                            "workspace read limit is too large"
                        );
                        fake_workspace_read(&workspace, &path, max)
                    });
                match answer {
                    Ok(data) => {
                        for data in data.chunks(256 << 10) {
                            if send(
                                &mut w,
                                &GuestEvent::WorkspaceDataChunk {
                                    data: data_encoding::BASE64.encode(data),
                                },
                            )
                            .await
                            .is_err()
                            {
                                return;
                            }
                        }
                        send(&mut w, &GuestEvent::WorkspaceDataEnd).await.ok();
                    }
                    Err(e) => {
                        send(&mut w, &error(e.to_string())).await.ok();
                    }
                }
            }
            GuestRequest::WorkspaceWrite {
                path,
                mode,
                content,
            } => {
                let answer = match anastro_guest::workspace_io::write_file(
                    &workspace, &path, mode, &content,
                ) {
                    Ok(()) => GuestEvent::Done,
                    Err(e) => error(e.to_string()),
                };
                send(&mut w, &answer).await.ok();
            }
            GuestRequest::WorkspaceRemove { path } => {
                let answer = match anastro_guest::workspace_io::remove_file(&workspace, &path) {
                    Ok(()) => GuestEvent::Done,
                    Err(e) => error(e.to_string()),
                };
                send(&mut w, &answer).await.ok();
            }
            GuestRequest::WriteFile(req) => {
                let _ = std::fs::create_dir_all(&workspace);
                let answer = match anastro_guest::files::write(&workspace, &req) {
                    Ok(anastro_guest::files::Outcome::Written(done)) => GuestEvent::Written(done),
                    Ok(anastro_guest::files::Outcome::Conflict(sha256)) => {
                        GuestEvent::Conflict { sha256 }
                    }
                    Err(e) => error(format!("writing {}: {e}", req.path)),
                };
                send(&mut w, &answer).await.ok();
            }
        }
    }

    async fn run(
        session: Arc<Session>,
        req: ExecRequest,
        mut signals: mpsc::UnboundedReceiver<i32>,
    ) {
        let words = req.command.split_whitespace().collect::<Vec<_>>();
        let exit = |code: Option<i32>, signal: Option<i32>| {
            End::Exec(vec![ExecEvent::Exit { code, signal }])
        };
        let end = match words.first().copied() {
            Some("echo") => {
                let data = format!("{}\n", words[1..].join(" "));
                session.push(STDOUT, data.into_bytes()).await;
                exit(Some(0), None)
            }
            Some("env") => {
                let data: String = req.env.iter().map(|(k, v)| format!("{k}={v}\n")).collect();
                session.push(STDOUT, data.into_bytes()).await;
                exit(Some(0), None)
            }
            Some("sleep") => match signals.recv().await {
                Some(signal) => exit(None, Some(signal)),
                None => return,
            },
            Some("count") => {
                let n: u32 = words[1].parse().expect("count <n> <ms>");
                let every = Duration::from_millis(words[2].parse().expect("count <n> <ms>"));
                for i in 1..=n {
                    tokio::select! {
                        () = tokio::time::sleep(every) => {}
                        Some(signal) = signals.recv() => {
                            session.end(exit(None, Some(signal)));
                            return;
                        }
                    }
                    session.push(STDOUT, format!("{i}\n").into_bytes()).await;
                }
                exit(Some(0), None)
            }
            _ => exit(Some(127), None),
        };
        session.end(end);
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

    #[tokio::test]
    async fn bounded_workspace_reads_stream_and_legacy_reads_fail_closed() {
        let dir = tempfile::tempdir_in("/tmp").unwrap();
        let socket = dir.path().join("guest.sock");
        let task = fake::serve_direct(&socket, || {});
        let workspace = fake::workspace(&socket);
        std::fs::create_dir_all(&workspace).unwrap();
        let contents = vec![0xa5; (1 << 20) + 1];
        std::fs::write(workspace.join("input"), &contents).unwrap();

        assert_eq!(
            workspace_read(&socket, "input", contents.len())
                .await
                .unwrap(),
            contents
        );
        assert!(
            workspace_read(&socket, "input", contents.len() - 1)
                .await
                .is_err()
        );

        let mut stream = connect(&socket).await.unwrap();
        send(
            &mut stream,
            &GuestRequest::WorkspaceRead {
                path: "input".into(),
            },
        )
        .await
        .unwrap();
        assert!(matches!(
            recv(&mut stream).await.unwrap(),
            Some(GuestEvent::Error { message }) if message.contains("unbounded")
        ));
        task.abort();
    }
}

pub async fn workspace_read(socket: &Path, path: &str, max: usize) -> anyhow::Result<Vec<u8>> {
    anyhow::ensure!(
        max <= WORKSPACE_READ_MAX,
        "workspace read limit exceeds protocol maximum"
    );
    let mut stream = connect(socket).await?;
    send(
        &mut stream,
        &GuestRequest::WorkspaceReadBounded {
            path: path.into(),
            max: max as u64,
        },
    )
    .await?;
    tokio::time::timeout(Duration::from_secs(60), async {
        let mut data = Vec::new();
        loop {
            match recv(&mut stream).await? {
                Some(GuestEvent::WorkspaceDataChunk { data: chunk }) => {
                    let chunk = data_encoding::BASE64
                        .decode(chunk.as_bytes())
                        .context("guest workspace data isn't base64")?;
                    anyhow::ensure!(
                        data.len().saturating_add(chunk.len()) <= max,
                        "guest sent workspace data beyond the requested limit"
                    );
                    data.extend_from_slice(&chunk);
                }
                Some(GuestEvent::WorkspaceDataEnd) => return Ok(data),
                Some(GuestEvent::Error { message }) => bail!("workspace read: {message}"),
                other => bail!("workspace read: {other:?}"),
            }
        }
    })
    .await
    .context("workspace read timed out")?
}
pub async fn workspace_write(
    socket: &Path,
    path: &str,
    mode: u32,
    content: &str,
) -> anyhow::Result<()> {
    done(
        socket,
        &GuestRequest::WorkspaceWrite {
            path: path.into(),
            mode,
            content: content.into(),
        },
    )
    .await
}
pub async fn workspace_remove(socket: &Path, path: &str) -> anyhow::Result<()> {
    done(socket, &GuestRequest::WorkspaceRemove { path: path.into() }).await
}
