//! The guest agent: one [`GuestRequest`] per connection from the host agent
//! (§14). Commands run as `bash -lc` in the workspace, each in a process group
//! of its own, so a signal reaches everything it started: a steer's
//! `interrupt` is SIGINT to the group, then SIGKILL after `steer_grace`
//! (§14.6), both sent by the host. The environment a process gets is a fixed
//! base plus what the request carries: secrets reach the guest per process
//! this way, never in a file (§19.6).
//!
//! Commands and terminals are [`session`]s: kept by ID apart from the
//! connection that started them, so they run on across a live move, when
//! every connection resets, and the host agent on the new host attaches
//! again (§9.6).

use std::collections::BTreeMap;
use std::io;
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use agent_proto::guest::{GuestEvent, GuestRequest, WORKSPACE_READ_MAX, read_frame, write_frame};
use agent_proto::{ExecEvent, ExecRequest};
use anastro_agent_proto as agent_proto;
use rustix::process::{Pid, Signal, kill_process_group};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::time::{Instant, sleep_until};

use crate::browser::Browser;
use crate::session::{self, BoxFuture, Control, End, Kind, STDERR, STDOUT, Session, Sessions};
use crate::text::Utf8Stream;

/// Where the host's `virtiofsd` share with the tag `workspace` is mounted.
#[cfg(target_os = "linux")]
pub const WORKSPACE: &str = "/workspace";
#[cfg(target_os = "macos")]
pub const WORKSPACE: &str = "/Users/anastro/workspace";

/// How long output is still read after a command exits, for what it wrote
/// last. A background job holding the pipes open past it loses the rest.
const DRAIN: Duration = Duration::from_millis(500);

/// How often sessions without a host are looked at.
const SWEEP: Duration = Duration::from_secs(5);

/// How often a terminal's foreground process is looked at.
const FOREGROUND_POLL: Duration = Duration::from_millis(500);

/// At most this many workspace filesystem operations may occupy Tokio
/// blocking threads. Acquiring a slot never waits, so a stuck filesystem
/// cannot grow an unbounded queue of more work behind it.
const WORKSPACE_FILESYSTEM_LIMIT: usize = 4;

#[derive(Clone)]
struct WorkspaceFilesystem {
    slots: Arc<tokio::sync::Semaphore>,
}

impl WorkspaceFilesystem {
    fn new(limit: usize) -> Self {
        assert!(limit > 0);
        Self {
            slots: Arc::new(tokio::sync::Semaphore::new(limit)),
        }
    }

    fn try_acquire(&self) -> Result<WorkspaceFilesystemPermit, WorkspaceFilesystemError> {
        self.slots
            .clone()
            .try_acquire_owned()
            .map(|permit| WorkspaceFilesystemPermit { permit })
            .map_err(|_| WorkspaceFilesystemError::Busy)
    }
}

struct WorkspaceFilesystemPermit {
    permit: tokio::sync::OwnedSemaphorePermit,
}

impl WorkspaceFilesystemPermit {
    async fn run<T: Send + 'static>(
        self,
        operation: impl FnOnce() -> anyhow::Result<T> + Send + 'static,
    ) -> Result<T, WorkspaceFilesystemError> {
        match tokio::task::spawn_blocking(move || {
            // A cancelled, timed-out, or disconnected request drops its
            // JoinHandle, not the blocking syscall. Keep the slot until the
            // syscall itself returns.
            let _permit = self.permit;
            operation()
        })
        .await
        {
            Ok(result) => result.map_err(WorkspaceFilesystemError::Operation),
            Err(error) => Err(WorkspaceFilesystemError::Join(error)),
        }
    }
}

impl Default for WorkspaceFilesystem {
    fn default() -> Self {
        Self::new(WORKSPACE_FILESYSTEM_LIMIT)
    }
}

#[derive(Debug)]
enum WorkspaceFilesystemError {
    Busy,
    Operation(anyhow::Error),
    Join(tokio::task::JoinError),
}

impl std::fmt::Display for WorkspaceFilesystemError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Busy => f.write_str("workspace filesystem is busy; retry later"),
            Self::Operation(error) => error.fmt(f),
            Self::Join(error) => write!(f, "workspace filesystem task failed: {error}"),
        }
    }
}

pub enum Listen {
    #[cfg(target_os = "linux")]
    Vsock(u32),
    /// For tests outside a VM.
    Unix(PathBuf),
}

/// The browser's profile, on the machine's disk.
#[cfg(target_os = "linux")]
const BROWSER_PROFILE: &str = "/root/.cache/anastro/browser";
#[cfg(target_os = "macos")]
const BROWSER_PROFILE: &str = "/Users/anastro/Library/Caches/anastro/browser";

pub async fn serve(listen: Listen) -> anyhow::Result<()> {
    let sessions = Sessions::default();
    let browser = Arc::new(Browser::new(BROWSER_PROFILE, browser_env()));
    let workspace_filesystem = WorkspaceFilesystem::default();
    #[cfg(target_os = "macos")]
    tokio::spawn(crate::gateway::run());
    tokio::spawn({
        let sessions = sessions.clone();
        async move {
            loop {
                tokio::time::sleep(SWEEP).await;
                sessions.sweep(std::time::Instant::now());
            }
        }
    });
    #[cfg(target_os = "linux")]
    let in_vm = matches!(listen, Listen::Vsock(_));
    #[cfg(not(target_os = "linux"))]
    let in_vm = false;
    match listen {
        #[cfg(target_os = "linux")]
        Listen::Vsock(port) => {
            use tokio_vsock::{VMADDR_CID_ANY, VMADDR_CID_HOST, VsockAddr, VsockListener};
            tokio::spawn(crate::gateway::run());
            let listener = VsockListener::bind(VsockAddr::new(VMADDR_CID_ANY, port))?;
            log(format!("listening on vsock port {port}"));
            loop {
                let (stream, peer) = listener.accept().await?;
                // Only the host agent: not a process in the guest.
                if peer.cid() != VMADDR_CID_HOST {
                    continue;
                }
                tokio::spawn(handle(
                    stream,
                    sessions.clone(),
                    browser.clone(),
                    workspace_filesystem.clone(),
                    in_vm,
                ));
            }
        }
        Listen::Unix(path) => {
            let _ = std::fs::remove_file(&path);
            let listener = tokio::net::UnixListener::bind(&path)?;
            loop {
                let (stream, _) = listener.accept().await?;
                tokio::spawn(handle(
                    stream,
                    sessions.clone(),
                    browser.clone(),
                    workspace_filesystem.clone(),
                    in_vm,
                ));
            }
        }
    }
}

pub fn log(msg: impl std::fmt::Display) {
    eprintln!("anastro-guest: {msg}");
}

async fn handle<S: AsyncRead + AsyncWrite + Send + 'static>(
    stream: S,
    sessions: Sessions,
    browser: Arc<Browser>,
    workspace_filesystem: WorkspaceFilesystem,
    in_vm: bool,
) {
    let (mut r, mut w) = tokio::io::split(stream);
    let req = match read_frame::<GuestRequest>(&mut r).await {
        Ok(Some(req)) => req,
        Ok(None) => return,
        Err(e) => {
            let _ = reply_error(&mut w, format!("bad request: {e}")).await;
            return;
        }
    };
    let result: io::Result<()> = async move {
        match req {
            GuestRequest::Ping => {
                write_frame(
                    &mut w,
                    &GuestEvent::Ready {
                        version: env!("CARGO_PKG_VERSION").into(),
                        sessions: true,
                    },
                )
                .await
            }
            GuestRequest::Exec(req) => exec(req, r, w, &sessions).await,
            GuestRequest::AttachExec {
                session,
                stdout,
                stderr,
            } => match sessions.get(&session).filter(|s| s.kind == Kind::Exec) {
                Some(s) => session::serve_exec(s.attach([stdout, stderr]), r, w, false).await,
                None => reply_error(&mut w, format!("no command with session {session}")).await,
            },
            GuestRequest::Signal { signal } => match sessions.signal_execs(signal) {
                Ok(()) => write_frame(&mut w, &GuestEvent::Done).await,
                Err(e) => reply_error(&mut w, e).await,
            },
            GuestRequest::Terminal {
                rows,
                cols,
                env,
                session,
            } => terminal(rows, cols, &env, session, r, w, &sessions).await,
            GuestRequest::AttachTerminal { session, offset } => {
                match sessions.get(&session).filter(|s| s.kind == Kind::Terminal) {
                    Some(s) => session::serve_terminal(s.attach([offset, 0]), r, w, false).await,
                    None => {
                        reply_error(&mut w, format!("no terminal with session {session}")).await
                    }
                }
            }
            GuestRequest::Close { session } => {
                if sessions.close(&session) {
                    write_frame(&mut w, &GuestEvent::Done).await
                } else {
                    reply_error(&mut w, format!("no session {session}")).await
                }
            }
            GuestRequest::Sync => {
                let permit = match workspace_filesystem.try_acquire() {
                    Ok(permit) => permit,
                    Err(error) => return reply_error(&mut w, error).await,
                };
                sync_workspace(&mut w, permit, sync_all).await
            }
            GuestRequest::WriteFile(req) => {
                let permit = match workspace_filesystem.try_acquire() {
                    Ok(permit) => permit,
                    Err(error) => return reply_error(&mut w, error).await,
                };
                let path = req.path.clone();
                match permit
                    .run(move || {
                        crate::files::write(Path::new(WORKSPACE), &req).map_err(anyhow::Error::from)
                    })
                    .await
                {
                    Ok(crate::files::Outcome::Written(done)) => {
                        write_frame(&mut w, &GuestEvent::Written(done)).await
                    }
                    Ok(crate::files::Outcome::Conflict(sha256)) => {
                        write_frame(&mut w, &GuestEvent::Conflict { sha256 }).await
                    }
                    Err(WorkspaceFilesystemError::Operation(error)) => {
                        reply_error(&mut w, format!("writing {path}: {error}")).await
                    }
                    Err(error) => reply_error(&mut w, error).await,
                }
            }
            GuestRequest::Browser => match browser.connect().await {
                Ok((mut devtools, path)) => {
                    write_frame(&mut w, &GuestEvent::Browser { path }).await?;
                    // Until either side hangs up; a reset is how they do.
                    let _ =
                        tokio::io::copy_bidirectional(&mut tokio::io::join(r, w), &mut devtools)
                            .await;
                    Ok(())
                }
                Err(e) => reply_error(&mut w, e).await,
            },
            GuestRequest::WorkspaceRead { .. } => {
                reply_error(
                    &mut w,
                    "unbounded workspace reads are unsupported; restart the host agent",
                )
                .await
            }
            GuestRequest::WorkspaceReadBounded { path, max } => {
                let max = match usize::try_from(max) {
                    Ok(max) if max <= WORKSPACE_READ_MAX => max,
                    Ok(_) | Err(_) => {
                        return reply_error(&mut w, "workspace read limit is too large").await;
                    }
                };
                let permit = match workspace_filesystem.try_acquire() {
                    Ok(permit) => permit,
                    Err(error) => return reply_error(&mut w, error).await,
                };
                read_workspace_bounded(&mut w, permit, move || {
                    // Keep parent traversal, descriptor pinning, open, and
                    // read in one admitted operation.
                    crate::workspace_io::read_file(Path::new(WORKSPACE), &path, max)
                })
                .await
            }
            GuestRequest::WorkspaceWrite {
                path,
                mode,
                content,
            } => {
                let permit = match workspace_filesystem.try_acquire() {
                    Ok(permit) => permit,
                    Err(error) => return reply_error(&mut w, error).await,
                };
                match permit
                    .run(move || {
                        crate::workspace_io::write_file(Path::new(WORKSPACE), &path, mode, &content)
                    })
                    .await
                {
                    Ok(()) => write_frame(&mut w, &GuestEvent::Done).await,
                    Err(e) => reply_error(&mut w, e).await,
                }
            }
            GuestRequest::WorkspaceRemove { path } => {
                let permit = match workspace_filesystem.try_acquire() {
                    Ok(permit) => permit,
                    Err(error) => return reply_error(&mut w, error).await,
                };
                match permit
                    .run(move || crate::workspace_io::remove_file(Path::new(WORKSPACE), &path))
                    .await
                {
                    Ok(()) => write_frame(&mut w, &GuestEvent::Done).await,
                    Err(e) => reply_error(&mut w, e).await,
                }
            }
            GuestRequest::Shutdown => {
                let _ = write_frame(&mut w, &GuestEvent::Done).await;
                let _ = w.shutdown().await;
                if !in_vm {
                    std::process::exit(0);
                }
                tokio::task::spawn_blocking(power_off).await?;
                Ok(())
            }
        }
    }
    .await;
    if let Err(e) = result
        && e.kind() != io::ErrorKind::BrokenPipe
    {
        log(format!("connection: {e}"));
    }
}

async fn reply_error(w: &mut (impl AsyncWrite + Unpin), message: impl ToString) -> io::Result<()> {
    write_frame(
        w,
        &GuestEvent::Error {
            message: message.to_string(),
        },
    )
    .await
}

async fn sync_workspace(
    w: &mut (impl AsyncWrite + Unpin),
    permit: WorkspaceFilesystemPermit,
    operation: impl FnOnce() -> io::Result<()> + Send + 'static,
) -> io::Result<()> {
    match permit
        .run(move || operation().map_err(anyhow::Error::from))
        .await
    {
        Ok(()) => write_frame(w, &GuestEvent::Done).await,
        Err(WorkspaceFilesystemError::Operation(error)) => {
            reply_error(w, format!("syncfs: {error}")).await
        }
        Err(error) => reply_error(w, error).await,
    }
}

async fn read_workspace_bounded(
    w: &mut (impl AsyncWrite + Unpin),
    permit: WorkspaceFilesystemPermit,
    operation: impl FnOnce() -> anyhow::Result<Vec<u8>> + Send + 'static,
) -> io::Result<()> {
    match permit.run(operation).await {
        // The blocking operation has returned and released its slot. Network
        // backpressure must not consume workspace filesystem capacity.
        Ok(data) => write_workspace_data(w, &data).await,
        Err(error) => reply_error(w, error).await,
    }
}

async fn write_workspace_data(w: &mut (impl AsyncWrite + Unpin), data: &[u8]) -> io::Result<()> {
    // Base64 keeps binary compact in JSON. Keep each frame well below the
    // protocol's 16 MiB ceiling.
    for data in data.chunks(anastro_agent_proto::guest::WORKSPACE_READ_CHUNK) {
        write_frame(
            w,
            &GuestEvent::WorkspaceDataChunk {
                data: data_encoding::BASE64.encode(data),
            },
        )
        .await?;
    }
    write_frame(w, &GuestEvent::WorkspaceDataEnd).await
}

fn parse_signal(signal: i32) -> Result<Signal, String> {
    Signal::from_named_raw(signal).ok_or_else(|| format!("unknown signal {signal}"))
}

/// A command's process group.
struct Group(Pid);

impl Control for Group {
    fn signal(&self, signal: i32) -> Result<(), String> {
        let sig = parse_signal(signal)?;
        kill_process_group(self.0, sig).map_err(|e| e.to_string())
    }

    fn close(&self) {
        let _ = kill_process_group(self.0, Signal::KILL);
    }
}

/// What every process the agent starts gets, under the request's own.
#[cfg(target_os = "linux")]
fn base_env() -> BTreeMap<&'static str, &'static str> {
    BTreeMap::from([
        (
            "PATH",
            "/root/.nix-profile/bin:/nix/var/nix/profiles/default/bin:/usr/local/bin:/usr/bin:/bin",
        ),
        ("HOME", "/root"),
        ("USER", "root"),
        ("LOGNAME", "root"),
        ("SHELL", "/bin/bash"),
        ("LANG", "C.UTF-8"),
        ("SSL_CERT_FILE", "/etc/ssl/certs/ca-certificates.crt"),
        ("NIX_SSL_CERT_FILE", "/etc/ssl/certs/ca-certificates.crt"),
    ])
}

#[cfg(target_os = "macos")]
fn base_env() -> BTreeMap<&'static str, &'static str> {
    BTreeMap::from([
        (
            "PATH",
            "/var/lib/anastro-guest/bin:/Users/anastro/.nix-profile/bin:/nix/var/nix/profiles/default/bin:/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin",
        ),
        ("HOME", "/Users/anastro"),
        ("USER", "anastro"),
        ("LOGNAME", "anastro"),
        ("SHELL", "/bin/bash"),
        ("LANG", "en_US.UTF-8"),
        ("ANASTRO_HOST_SOCKET", "/var/lib/anastro-guest/host.sock"),
        ("GIT_CONFIG_SYSTEM", "/var/lib/anastro-guest/gitconfig"),
    ])
}

/// The browser's: fontconfig's file is in the image's `/etc` (rootfs.nix).
fn browser_env() -> Vec<(String, String)> {
    base_env()
        .into_iter()
        .chain([("FONTCONFIG_FILE", "/etc/fonts/fonts.conf")])
        .map(|(k, v)| (k.to_owned(), v.to_owned()))
        .collect()
}

/// A command's directory: relative to the workspace, which is the default.
fn resolve_cwd(cwd: Option<&str>) -> PathBuf {
    let ws = Path::new(WORKSPACE);
    match cwd {
        Some(c) => ws.join(c),
        None if ws.is_dir() => ws.into(),
        None => "/".into(),
    }
}

async fn exec(
    req: ExecRequest,
    r: impl AsyncRead + Unpin + Send + 'static,
    mut w: impl AsyncWrite + Unpin,
    sessions: &Sessions,
) -> io::Result<()> {
    let legacy = req.session.is_none();
    let id = req.session.clone().unwrap_or_else(|| sessions.new_id());
    if sessions.get(&id).is_some() {
        return reply_error(
            &mut w,
            format!("session {id} exists: a command is never run twice"),
        )
        .await;
    }
    let started = sessions.start(&id, Kind::Exec, || {
        let mut child = tokio::process::Command::new("bash")
            .arg("-lc")
            .arg(&req.command)
            .env_clear()
            .envs(base_env())
            .envs(&req.env)
            .current_dir(resolve_cwd(req.cwd.as_deref()))
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .process_group(0)
            .spawn()
            .map_err(|e| format!("starting bash: {e}"))?;
        let pgid = child
            .id()
            .and_then(|id| Pid::from_raw(id as i32))
            .expect("a running child has a pid");
        let out = (
            child.stdout.take().expect("piped"),
            child.stderr.take().expect("piped"),
        );
        Ok((
            Arc::new(Group(pgid)) as Arc<dyn Control>,
            (child, pgid, out),
        ))
    });
    let (session, (child, pgid, (stdout, stderr))) = match started {
        Ok(started) => started,
        Err(message) => {
            return write_frame(&mut w, &GuestEvent::Exec(ExecEvent::Error { message })).await;
        }
    };
    let att = session.attach([0, 0]);
    tokio::spawn(run_exec(
        session,
        child,
        pgid,
        stdout,
        stderr,
        req.timeout_secs,
    ));
    session::serve_exec(att, r, w, legacy).await
}

/// A command from its start to its end, whoever is attached.
async fn run_exec(
    session: Arc<Session>,
    mut child: tokio::process::Child,
    pgid: Pid,
    stdout: impl AsyncRead + Unpin + Send + 'static,
    stderr: impl AsyncRead + Unpin + Send + 'static,
    timeout_secs: Option<u64>,
) {
    let mut pumps = [
        tokio::spawn(pump(stdout, STDOUT, session.clone())),
        tokio::spawn(pump(stderr, STDERR, session.clone())),
    ];
    let deadline = timeout_secs.map(|s| Instant::now() + Duration::from_secs(s));
    let mut timed_out = false;
    let status = loop {
        tokio::select! {
            status = child.wait() => break status,
            _ = sleep_until(deadline.unwrap_or_else(Instant::now)), if deadline.is_some() && !timed_out => {
                timed_out = true;
                let _ = kill_process_group(pgid, Signal::KILL);
            }
        }
    };
    let _ = tokio::time::timeout(DRAIN, async {
        for p in &mut pumps {
            let _ = p.await;
        }
    })
    .await;
    for p in pumps {
        p.abort();
    }
    let mut events = Vec::new();
    if timed_out {
        let message = format!("timed out after {}s", timeout_secs.expect("had a deadline"));
        events.push(ExecEvent::Error { message });
    }
    match status {
        Ok(status) => events.push(ExecEvent::Exit {
            code: status.code(),
            signal: status.signal(),
        }),
        Err(e) => events.push(ExecEvent::Error {
            message: format!("waiting for the command: {e}"),
        }),
    }
    session.end(End::Exec(events));
}

async fn pump(mut out: impl AsyncRead + Unpin, stream: usize, session: Arc<Session>) {
    let mut text = Utf8Stream::default();
    let mut buf = vec![0; 64 << 10];
    loop {
        let (data, eof) = match out.read(&mut buf).await {
            Ok(0) | Err(_) => (text.finish(), true),
            Ok(n) => (text.push(&buf[..n]), false),
        };
        session.push(stream, data.into_bytes()).await;
        if eof {
            return;
        }
    }
}

/// A terminal's PTY and shell. Closing it drops the PTY, which hangs up the
/// shell's session.
struct Pty {
    leader: Pid,
    writer: Arc<tokio::sync::Mutex<Option<pty_process::OwnedWritePty>>>,
    output: Mutex<Option<tokio::task::AbortHandle>>,
}

impl Control for Pty {
    fn signal(&self, signal: i32) -> Result<(), String> {
        let sig = parse_signal(signal)?;
        kill_process_group(self.leader, sig).map_err(|e| e.to_string())
    }

    fn close(&self) {
        if let Some(output) = self.output.lock().expect("output").take() {
            output.abort();
        }
        let writer = self.writer.clone();
        tokio::spawn(async move { writer.lock().await.take() });
    }

    fn write<'a>(&'a self, bytes: &'a [u8]) -> BoxFuture<'a, io::Result<()>> {
        Box::pin(async move {
            match self.writer.lock().await.as_mut() {
                Some(w) => w.write_all(bytes).await,
                None => Err(io::ErrorKind::BrokenPipe.into()),
            }
        })
    }

    fn resize(&self, rows: u16, cols: u16) {
        if let Ok(w) = self.writer.try_lock()
            && let Some(w) = w.as_ref()
        {
            let _ = w.resize(pty_process::Size::new(rows, cols));
        }
    }
}

/// A login shell on a PTY, its own session. It ends when the shell exits,
/// when it's closed, or (without a session) when the host hangs up; closing
/// the PTY then hangs up the shell's jobs.
async fn terminal(
    rows: u16,
    cols: u16,
    env: &BTreeMap<String, String>,
    session: Option<String>,
    r: impl AsyncRead + Unpin,
    mut w: impl AsyncWrite + Unpin,
    sessions: &Sessions,
) -> io::Result<()> {
    let legacy = session.is_none();
    let id = session.unwrap_or_else(|| sessions.new_id());
    let started = sessions.start(&id, Kind::Terminal, || {
        let spawned = (|| {
            let (pty, pts) = pty_process::open()?;
            pty.resize(pty_process::Size::new(rows, cols))?;
            let child = pty_process::Command::new("bash")
                .arg("-l")
                .env_clear()
                .envs(base_env())
                .env("TERM", "xterm-256color")
                .envs(env)
                .current_dir(resolve_cwd(None))
                .spawn(pts)?;
            Ok::<_, pty_process::Error>((pty, child))
        })();
        let (pty, child) = spawned.map_err(|e| format!("starting a terminal: {e}"))?;
        let leader = child
            .id()
            .and_then(|id| Pid::from_raw(id as i32))
            .expect("a running child has a pid");
        let (pr, pw) = pty.into_split();
        let pty = Arc::new(Pty {
            leader,
            writer: Arc::new(tokio::sync::Mutex::new(Some(pw))),
            output: Mutex::new(None),
        });
        Ok((pty.clone() as Arc<dyn Control>, (pty, pr, child)))
    });
    let (session, (pty, pr, child)) = match started {
        Ok(started) => started,
        Err(e) if legacy => {
            let msg = format!("anastro-guest: {e}\r\n");
            return w.write_all(msg.as_bytes()).await;
        }
        Err(e) => return reply_error(&mut w, e).await,
    };
    let att = session.attach([0, 0]);
    tokio::spawn(run_terminal(session, pty, pr, child));
    session::serve_terminal(att, r, w, legacy).await
}

/// A terminal from its start to its end, whoever is attached.
async fn run_terminal(
    session: Arc<Session>,
    pty: Arc<Pty>,
    mut pr: pty_process::OwnedReadPty,
    mut child: tokio::process::Child,
) {
    let mut output = tokio::spawn({
        let session = session.clone();
        async move {
            let mut buf = vec![0; 64 << 10];
            loop {
                match pr.read(&mut buf).await {
                    // EIO once no process has the terminal open.
                    Ok(0) | Err(_) => return,
                    Ok(n) => session.push(STDOUT, buf[..n].to_vec()).await,
                }
            }
        }
    });
    *pty.output.lock().expect("output") = Some(output.abort_handle());
    let foreground = tokio::spawn(watch_foreground(session.clone(), pty.leader));
    tokio::select! {
        _ = &mut output => {}
        _ = child.wait() => {
            let _ = tokio::time::timeout(DRAIN, &mut output).await;
        }
    }
    foreground.abort();
    output.abort();
    pty.writer.lock().await.take();
    if tokio::time::timeout(Duration::from_secs(2), child.wait())
        .await
        .is_err()
    {
        let _ = kill_process_group(pty.leader, Signal::KILL);
        let _ = child.wait().await;
    }
    session.end(End::Terminal);
}

/// Says in a terminal's output when what runs in its foreground changes: a
/// program other than its shell, or the shell again (`term::process_sequence`).
async fn watch_foreground(session: Arc<Session>, leader: Pid) {
    let mut shown = None;
    let mut tick = tokio::time::interval(FOREGROUND_POLL);
    loop {
        tick.tick().await;
        let now = foreground(leader).await;
        if now != shown {
            let seq = crate::term::process_sequence(now.as_deref());
            session.push(STDOUT, seq.into_bytes()).await;
            shown = now;
        }
    }
}

/// The name of the foreground process group's leader on the shell's
/// terminal, unless that's the shell.
#[cfg(target_os = "linux")]
async fn foreground(leader: Pid) -> Option<String> {
    let shell = leader.as_raw_nonzero().get();
    let stat = std::fs::read_to_string(format!("/proc/{shell}/stat")).ok()?;
    let group = crate::term::foreground_group(&stat).filter(|&g| g != shell)?;
    let comm = std::fs::read_to_string(format!("/proc/{group}/comm")).ok()?;
    Some(comm.trim_end().to_owned())
}

#[cfg(target_os = "macos")]
async fn foreground(leader: Pid) -> Option<String> {
    let shell = leader.as_raw_nonzero().get();
    // macOS has no /proc. Ask ps for the shell's terminal foreground group,
    // then its leader's executable. Both calls stay off the async worker.
    let out = tokio::process::Command::new("/bin/ps")
        .args(["-p", &shell.to_string(), "-o", "tpgid="])
        .output()
        .await
        .ok()?;
    let group: i32 = String::from_utf8_lossy(&out.stdout).trim().parse().ok()?;
    if !out.status.success() || group <= 0 || group == shell {
        return None;
    }
    let out = tokio::process::Command::new("/bin/ps")
        .args(["-p", &group.to_string(), "-o", "comm="])
        .output()
        .await
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let comm = String::from_utf8_lossy(&out.stdout);
    Path::new(comm.trim())
        .file_name()?
        .to_str()
        .map(str::to_owned)
}

/// The checkpoint barrier's guest half (§13.7, §13.15): dirty pages in the
/// guest reach the host's FUSE mount only through `syncfs()` on virtiofs.
#[cfg(target_os = "linux")]
fn sync_all() -> io::Result<()> {
    for dir in [WORKSPACE, "/"] {
        match std::fs::File::open(dir) {
            Ok(f) => rustix::fs::syncfs(&f)?,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

/// The Mac checkpoint barrier flushes the whole dedicated Tart VM (§13.15).
#[cfg(target_os = "macos")]
fn sync_all() -> io::Result<()> {
    let status = std::process::Command::new("/bin/sync").status()?;
    if status.success() {
        Ok(())
    } else {
        Err(io::Error::other("sync failed"))
    }
}

#[cfg(target_os = "linux")]
fn power_off() {
    log("powering off");
    // kill(-1): every process but init and this one.
    let _ = kill_process_group(Pid::INIT, Signal::TERM);
    std::thread::sleep(Duration::from_millis(500));
    let _ = kill_process_group(Pid::INIT, Signal::KILL);
    rustix::fs::sync();
    let _ = rustix::mount::unmount(WORKSPACE, rustix::mount::UnmountFlags::DETACH);
    if let Err(e) = rustix::system::reboot(rustix::system::RebootCommand::PowerOff) {
        log(format!("power off: {e}"));
    }
}

#[cfg(target_os = "macos")]
fn power_off() { /* Tart owns the VM's power state. */
}

#[cfg(test)]
mod tests {
    use std::io;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::{Arc, Condvar, Mutex};
    use std::time::Duration;

    use anastro_agent_proto::WriteFile;
    use anastro_agent_proto::guest::{
        GuestEvent, GuestRequest, WORKSPACE_READ_CHUNK, read_frame, write_frame,
    };
    use tokio::time::timeout;

    use super::{
        WORKSPACE_FILESYSTEM_LIMIT, WorkspaceFilesystem, WorkspaceFilesystemError, handle,
        read_workspace_bounded, sync_workspace, write_workspace_data,
    };
    use crate::browser::Browser;
    use crate::session::Sessions;

    #[derive(Clone)]
    struct BlockingGate(Arc<(Mutex<bool>, Condvar)>);

    impl BlockingGate {
        fn new() -> Self {
            Self(Arc::new((Mutex::new(false), Condvar::new())))
        }

        fn wait(&self) {
            let (open, changed) = &*self.0;
            drop(
                changed
                    .wait_while(open.lock().expect("gate"), |open| !*open)
                    .expect("gate"),
            );
        }

        fn open(&self) {
            let (open, changed) = &*self.0;
            *open.lock().expect("gate") = true;
            changed.notify_all();
        }
    }

    impl Drop for BlockingGate {
        fn drop(&mut self) {
            self.open();
        }
    }

    struct RetainedPayload {
        bytes: Vec<u8>,
        retained: Arc<AtomicUsize>,
    }

    impl RetainedPayload {
        fn new(bytes: Vec<u8>, retained: Arc<AtomicUsize>, maximum: Arc<AtomicUsize>) -> Self {
            let now = retained.fetch_add(1, Ordering::SeqCst) + 1;
            maximum.fetch_max(now, Ordering::SeqCst);
            Self { bytes, retained }
        }
    }

    impl Drop for RetainedPayload {
        fn drop(&mut self) {
            self.retained.fetch_sub(1, Ordering::SeqCst);
        }
    }

    async fn logical_write(
        filesystem: &WorkspaceFilesystem,
        payload: RetainedPayload,
        ran: Arc<AtomicBool>,
    ) -> Result<(), WorkspaceFilesystemError> {
        // This mirrors the request handlers: admission happens before the
        // payload is captured by a closure that can enter Tokio's blocking
        // pool. A rejected request drops its payload on return.
        let permit = filesystem.try_acquire()?;
        permit
            .run(move || {
                std::hint::black_box(payload.bytes.len());
                ran.store(true, Ordering::SeqCst);
                Ok(())
            })
            .await
    }

    #[tokio::test(flavor = "current_thread")]
    async fn blocked_write_does_not_block_runtime_and_keeps_its_slot_when_cancelled() {
        let filesystem = WorkspaceFilesystem::new(1);
        let gate = BlockingGate::new();
        let worker_gate = gate.clone();
        let (started_tx, started_rx) = tokio::sync::oneshot::channel();
        let permit = filesystem.try_acquire().expect("write is admitted");
        let task = tokio::spawn({
            async move {
                permit
                    .run(move || {
                        started_tx.send(()).expect("test is listening");
                        worker_gate.wait();
                        Ok(())
                    })
                    .await
            }
        });
        started_rx.await.expect("blocking operation started");

        timeout(
            Duration::from_millis(250),
            tokio::time::sleep(Duration::from_millis(10)),
        )
        .await
        .expect("the async runtime remains responsive");

        task.abort();
        assert!(task.await.unwrap_err().is_cancelled());
        assert!(matches!(
            filesystem.try_acquire(),
            Err(WorkspaceFilesystemError::Busy)
        ));

        gate.open();
        timeout(Duration::from_secs(1), async {
            loop {
                match filesystem.try_acquire() {
                    Ok(permit) => {
                        permit
                            .run(|| Ok(()))
                            .await
                            .expect("released slot accepts a write");
                        break;
                    }
                    Err(WorkspaceFilesystemError::Busy) => tokio::task::yield_now().await,
                    Err(error) => panic!("unexpected workspace filesystem error: {error}"),
                }
            }
        })
        .await
        .expect("the slot is released when the blocking operation returns");
    }

    #[tokio::test(flavor = "current_thread")]
    async fn disconnected_request_keeps_its_slot_until_the_blocking_operation_returns() {
        let filesystem = WorkspaceFilesystem::new(1);
        let gate = BlockingGate::new();
        let worker_gate = gate.clone();
        let (started_tx, started_rx) = tokio::sync::oneshot::channel();
        let (client, mut server) = tokio::io::duplex(64);
        let permit = filesystem.try_acquire().expect("request is admitted");
        let task = tokio::spawn(async move {
            permit
                .run(move || {
                    started_tx.send(()).expect("test is listening");
                    worker_gate.wait();
                    Ok(())
                })
                .await
                .expect("blocking operation succeeds");
            write_frame(&mut server, &GuestEvent::Done).await
        });
        started_rx.await.expect("blocking operation started");

        drop(client);
        assert!(matches!(
            filesystem.try_acquire(),
            Err(WorkspaceFilesystemError::Busy)
        ));

        gate.open();
        task.await
            .expect("request task")
            .expect_err("the disconnected transport rejects the response");
        filesystem
            .try_acquire()
            .expect("the syscall return releases the slot")
            .run(|| Ok(()))
            .await
            .expect("the recovered slot accepts another operation");
    }

    #[tokio::test(flavor = "current_thread")]
    async fn cancelled_sync_keeps_its_slot_until_sync_returns() {
        let filesystem = WorkspaceFilesystem::new(1);
        let gate = BlockingGate::new();
        let worker_gate = gate.clone();
        let (started_tx, started_rx) = tokio::sync::oneshot::channel();
        let (_reader, mut writer) = tokio::io::duplex(4096);
        let permit = filesystem.try_acquire().expect("sync is admitted");
        let task = tokio::spawn(async move {
            sync_workspace(&mut writer, permit, move || {
                started_tx.send(()).expect("test is listening");
                worker_gate.wait();
                Ok(())
            })
            .await
        });
        started_rx.await.expect("blocking sync started");

        timeout(
            Duration::from_millis(250),
            tokio::time::sleep(Duration::from_millis(10)),
        )
        .await
        .expect("the async runtime remains responsive");
        task.abort();
        assert!(task.await.unwrap_err().is_cancelled());
        assert!(matches!(
            filesystem.try_acquire(),
            Err(WorkspaceFilesystemError::Busy)
        ));

        gate.open();
        timeout(Duration::from_secs(1), async {
            loop {
                match filesystem.try_acquire() {
                    Ok(permit) => {
                        permit
                            .run(|| Ok(()))
                            .await
                            .expect("released slot accepts another operation");
                        break;
                    }
                    Err(WorkspaceFilesystemError::Busy) => tokio::task::yield_now().await,
                    Err(error) => panic!("unexpected workspace filesystem error: {error}"),
                }
            }
        })
        .await
        .expect("the slot is released when sync returns");
    }

    #[tokio::test]
    async fn stalled_reads_reject_overload_without_entering_the_blocking_pool() {
        const OVERLOAD: usize = 32;

        let filesystem = WorkspaceFilesystem::default();
        let gate = BlockingGate::new();
        let active = Arc::new(AtomicUsize::new(0));
        let maximum = Arc::new(AtomicUsize::new(0));
        let (started_tx, mut started_rx) = tokio::sync::mpsc::unbounded_channel();
        let mut admitted = Vec::new();
        for _ in 0..WORKSPACE_FILESYSTEM_LIMIT {
            let permit = filesystem.try_acquire().expect("read is admitted");
            let gate = gate.clone();
            let active = active.clone();
            let maximum = maximum.clone();
            let started_tx = started_tx.clone();
            admitted.push(tokio::spawn(async move {
                permit
                    .run(move || {
                        let now = active.fetch_add(1, Ordering::SeqCst) + 1;
                        maximum.fetch_max(now, Ordering::SeqCst);
                        started_tx.send(()).expect("test is listening");
                        // Stand in for read(2) stalled on a hostile filesystem.
                        gate.wait();
                        active.fetch_sub(1, Ordering::SeqCst);
                        Ok(())
                    })
                    .await
            }));
        }
        for _ in 0..WORKSPACE_FILESYSTEM_LIMIT {
            started_rx.recv().await.expect("admitted read started");
        }

        timeout(Duration::from_secs(1), async {
            for _ in 0..OVERLOAD {
                assert!(matches!(
                    filesystem.try_acquire(),
                    Err(WorkspaceFilesystemError::Busy)
                ));
            }
        })
        .await
        .expect("overload is rejected promptly");
        assert_eq!(active.load(Ordering::SeqCst), WORKSPACE_FILESYSTEM_LIMIT);
        assert_eq!(maximum.load(Ordering::SeqCst), WORKSPACE_FILESYSTEM_LIMIT);

        gate.open();
        for task in admitted {
            task.await
                .expect("admitted request task")
                .expect("admitted read succeeds");
        }
        assert_eq!(active.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn write_overload_above_tokios_pool_limit_is_bounded_without_retaining_payloads() {
        const LOGICAL_REQUESTS: usize = 1024;
        const PAYLOAD_BYTES: usize = 64 << 10;

        let filesystem = WorkspaceFilesystem::default();
        let gate = BlockingGate::new();
        let active = Arc::new(AtomicUsize::new(0));
        let maximum_active = Arc::new(AtomicUsize::new(0));
        let retained = Arc::new(AtomicUsize::new(0));
        let maximum_retained = Arc::new(AtomicUsize::new(0));
        let (started_tx, mut started_rx) = tokio::sync::mpsc::unbounded_channel();
        let mut admitted = Vec::new();
        for _ in 0..WORKSPACE_FILESYSTEM_LIMIT {
            let permit = filesystem.try_acquire().expect("write is admitted");
            let gate = gate.clone();
            let active = active.clone();
            let maximum_active = maximum_active.clone();
            let started_tx = started_tx.clone();
            let payload = RetainedPayload::new(
                vec![0xa5; PAYLOAD_BYTES],
                retained.clone(),
                maximum_retained.clone(),
            );
            admitted.push(tokio::spawn(async move {
                permit
                    .run(move || {
                        std::hint::black_box(payload.bytes.len());
                        let now = active.fetch_add(1, Ordering::SeqCst) + 1;
                        maximum_active.fetch_max(now, Ordering::SeqCst);
                        started_tx.send(()).expect("test is listening");
                        gate.wait();
                        active.fetch_sub(1, Ordering::SeqCst);
                        Ok(())
                    })
                    .await
            }));
        }
        for _ in 0..WORKSPACE_FILESYSTEM_LIMIT {
            started_rx.recv().await.expect("admitted operation started");
        }

        let overload_ran = Arc::new(AtomicBool::new(false));
        timeout(Duration::from_secs(1), async {
            for _ in 0..LOGICAL_REQUESTS {
                let payload = RetainedPayload::new(
                    vec![0x5a; PAYLOAD_BYTES],
                    retained.clone(),
                    maximum_retained.clone(),
                );
                assert!(matches!(
                    logical_write(&filesystem, payload, overload_ran.clone()).await,
                    Err(WorkspaceFilesystemError::Busy)
                ));
            }
        })
        .await
        .expect("overload is rejected promptly");
        assert!(!overload_ran.load(Ordering::SeqCst));
        assert_eq!(active.load(Ordering::SeqCst), WORKSPACE_FILESYSTEM_LIMIT);
        assert_eq!(
            maximum_active.load(Ordering::SeqCst),
            WORKSPACE_FILESYSTEM_LIMIT
        );
        assert_eq!(retained.load(Ordering::SeqCst), WORKSPACE_FILESYSTEM_LIMIT);
        assert_eq!(
            maximum_retained.load(Ordering::SeqCst),
            WORKSPACE_FILESYSTEM_LIMIT + 1,
            "only the four admitted payloads and the current rejected request coexist"
        );

        gate.open();
        for task in admitted {
            task.await
                .expect("admitted request task")
                .expect("admitted write succeeds");
        }
        assert_eq!(active.load(Ordering::SeqCst), 0);
        assert_eq!(retained.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn workspace_read_frames_progress_in_order_and_end_once() {
        let data = (0..WORKSPACE_READ_CHUNK * 2 + 17)
            .map(|index| (index % 251) as u8)
            .collect::<Vec<_>>();
        let expected = data.clone();
        let (mut reader, mut writer) = tokio::io::duplex(4096);
        let sender = tokio::spawn(async move { write_workspace_data(&mut writer, &data).await });

        let mut received = Vec::new();
        let mut chunks = 0;
        loop {
            let event = read_frame::<GuestEvent>(&mut reader)
                .await
                .expect("valid frame")
                .expect("frame before stream end");
            match event {
                GuestEvent::WorkspaceDataChunk { data } => {
                    chunks += 1;
                    received.extend(
                        data_encoding::BASE64
                            .decode(data.as_bytes())
                            .expect("valid base64 chunk"),
                    );
                }
                GuestEvent::WorkspaceDataEnd => break,
                other => panic!("unexpected workspace read event: {other:?}"),
            }
        }

        sender
            .await
            .expect("sender task")
            .expect("workspace response written");
        assert_eq!(chunks, 3);
        assert_eq!(received, expected);
    }

    #[tokio::test]
    async fn read_slot_is_released_before_backpressured_response_and_abort() {
        let filesystem = WorkspaceFilesystem::new(1);
        let permit = filesystem.try_acquire().expect("read is admitted");
        let data = vec![b'x'; WORKSPACE_READ_CHUNK];
        let (reader, mut writer) = tokio::io::duplex(1);
        let response = tokio::spawn(async move {
            read_workspace_bounded(&mut writer, permit, move || Ok(data)).await
        });

        timeout(Duration::from_secs(1), async {
            loop {
                match filesystem.try_acquire() {
                    Ok(permit) => {
                        permit
                            .run(|| Ok(()))
                            .await
                            .expect("another operation uses the released slot");
                        break;
                    }
                    Err(WorkspaceFilesystemError::Busy) => tokio::task::yield_now().await,
                    Err(error) => panic!("unexpected workspace filesystem error: {error}"),
                }
            }
        })
        .await
        .expect("response backpressure does not retain the filesystem slot");
        assert!(
            !response.is_finished(),
            "one-byte transport is backpressured"
        );

        response.abort();
        assert!(response.await.unwrap_err().is_cancelled());
        drop(reader);
        filesystem
            .try_acquire()
            .expect("response abort did not consume filesystem capacity")
            .run(|| Ok(()))
            .await
            .expect("the slot remains usable");
    }

    #[tokio::test]
    async fn sync_operation_errors_keep_the_syncfs_frame_prefix() {
        let filesystem = WorkspaceFilesystem::new(1);
        let permit = filesystem.try_acquire().expect("sync is admitted");
        let (mut reader, mut writer) = tokio::io::duplex(4096);
        sync_workspace(&mut writer, permit, || {
            Err(io::Error::new(io::ErrorKind::PermissionDenied, "denied"))
        })
        .await
        .expect("error frame is written");

        assert!(matches!(
            read_frame::<GuestEvent>(&mut reader)
                .await
                .expect("valid frame")
                .expect("response frame"),
            GuestEvent::Error { message } if message == "syncfs: denied"
        ));
    }

    #[tokio::test]
    async fn blocking_worker_panic_is_reported_and_releases_its_slot() {
        let filesystem = WorkspaceFilesystem::new(1);
        let error = filesystem
            .try_acquire()
            .expect("write is admitted")
            .run(|| -> anyhow::Result<()> { panic!("simulated filesystem worker panic") })
            .await
            .unwrap_err();
        assert!(matches!(
            error,
            WorkspaceFilesystemError::Join(ref error) if error.is_panic()
        ));
        filesystem
            .try_acquire()
            .expect("panic released the filesystem slot")
            .run(|| Ok(()))
            .await
            .expect("the next write succeeds");
    }

    async fn request(filesystem: WorkspaceFilesystem, request: GuestRequest) -> GuestEvent {
        let (mut client, server) = tokio::io::duplex(4096);
        let server = tokio::spawn(handle(
            server,
            Sessions::default(),
            Arc::new(Browser::new("/unused", Vec::new())),
            filesystem,
            false,
        ));
        write_frame(&mut client, &request)
            .await
            .expect("write request");
        let event = timeout(
            Duration::from_secs(1),
            read_frame::<GuestEvent>(&mut client),
        )
        .await
        .expect("request is rejected promptly")
        .expect("read response")
        .expect("response frame");
        drop(client);
        server.await.expect("request handler");
        event
    }

    fn assert_busy(event: GuestEvent) {
        assert!(matches!(
            event,
            GuestEvent::Error { message }
                if message == "workspace filesystem is busy; retry later"
        ));
    }

    #[tokio::test]
    async fn all_five_operations_share_one_four_slot_fail_fast_budget() {
        let filesystem = WorkspaceFilesystem::default();
        let held = (0..WORKSPACE_FILESYSTEM_LIMIT)
            .map(|_| filesystem.try_acquire().expect("slot is available"))
            .collect::<Vec<_>>();

        let read = request(
            filesystem.clone(),
            GuestRequest::WorkspaceReadBounded {
                path: "never-read".into(),
                max: 1,
            },
        );
        let sync = request(filesystem.clone(), GuestRequest::Sync);
        let write_file = request(
            filesystem.clone(),
            GuestRequest::WriteFile(WriteFile {
                path: "never-written".into(),
                content: "eA==".into(),
                expected_sha256: None,
            }),
        );
        let workspace_write = request(
            filesystem.clone(),
            GuestRequest::WorkspaceWrite {
                path: "never-written".into(),
                mode: 0o600,
                content: "unused".into(),
            },
        );
        let workspace_remove = request(
            filesystem.clone(),
            GuestRequest::WorkspaceRemove {
                path: "never-removed".into(),
            },
        );
        let (read, sync, write_file, workspace_write, workspace_remove) =
            tokio::join!(read, sync, write_file, workspace_write, workspace_remove);
        for event in [read, sync, write_file, workspace_write, workspace_remove] {
            assert_busy(event);
        }

        drop(held);
        filesystem
            .try_acquire()
            .expect("shared capacity returns after permit release")
            .run(|| Ok(()))
            .await
            .expect("filesystem operation succeeds");
    }
}
