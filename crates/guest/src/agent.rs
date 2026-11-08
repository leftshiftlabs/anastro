//! The guest agent: one [`GuestRequest`] per connection from the host agent
//! (§14). Commands run as `bash -lc` in the workspace, each in a process group
//! of its own, so a signal reaches everything it started: a steer's
//! `interrupt` is SIGINT to the group, then SIGKILL after `steer_grace`
//! (§14.6), both sent by the host. The environment a process gets is a fixed
//! base plus what the request carries: secrets reach the guest per process
//! this way, never in a file (§19.6).

use std::collections::{BTreeMap, HashSet};
use std::io;
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use agent_proto::guest::{GuestEvent, GuestRequest, read_frame, write_frame};
use agent_proto::{ExecEvent, ExecRequest};
use anastro_agent_proto as agent_proto;
use rustix::process::{Pid, Signal, kill_process_group};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::sync::mpsc;
use tokio::time::{Instant, sleep_until};

use crate::term::{Input, InputFilter};
use crate::text::Utf8Stream;

/// Where the host's `virtiofsd` share with the tag `workspace` is mounted.
pub const WORKSPACE: &str = "/workspace";

/// How long output is still read after a command exits, for what it wrote
/// last. A background job holding the pipes open past it loses the rest.
const DRAIN: Duration = Duration::from_millis(500);

pub enum Listen {
    Vsock(u32),
    /// For tests outside a VM.
    Unix(PathBuf),
}

pub async fn serve(listen: Listen) -> anyhow::Result<()> {
    let execs = Execs::default();
    let in_vm = matches!(listen, Listen::Vsock(_));
    match listen {
        Listen::Vsock(port) => {
            use tokio_vsock::{VMADDR_CID_ANY, VMADDR_CID_HOST, VsockAddr, VsockListener};
            let listener = VsockListener::bind(VsockAddr::new(VMADDR_CID_ANY, port))?;
            log(format!("listening on vsock port {port}"));
            loop {
                let (stream, peer) = listener.accept().await?;
                // Only the host agent: not a process in the guest.
                if peer.cid() != VMADDR_CID_HOST {
                    continue;
                }
                tokio::spawn(handle(stream, execs.clone(), in_vm));
            }
        }
        Listen::Unix(path) => {
            let _ = std::fs::remove_file(&path);
            let listener = tokio::net::UnixListener::bind(&path)?;
            loop {
                let (stream, _) = listener.accept().await?;
                tokio::spawn(handle(stream, execs.clone(), in_vm));
            }
        }
    }
}

pub fn log(msg: impl std::fmt::Display) {
    eprintln!("anastro-guest: {msg}");
}

async fn handle<S: AsyncRead + AsyncWrite + Send + 'static>(stream: S, execs: Execs, in_vm: bool) {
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
                    },
                )
                .await
            }
            GuestRequest::Exec(req) => exec(req, r, w, execs).await,
            GuestRequest::Signal { signal } => match execs.signal_all(signal) {
                Ok(()) => write_frame(&mut w, &GuestEvent::Done).await,
                Err(e) => reply_error(&mut w, e).await,
            },
            GuestRequest::Terminal { rows, cols, env } => terminal(rows, cols, &env, r, w).await,
            GuestRequest::Sync => match tokio::task::spawn_blocking(sync_all).await? {
                Ok(()) => write_frame(&mut w, &GuestEvent::Done).await,
                Err(e) => reply_error(&mut w, format!("syncfs: {e}")).await,
            },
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

/// The process groups of running commands, for [`GuestRequest::Signal`] on a
/// connection of its own.
#[derive(Clone, Default)]
struct Execs(Arc<Mutex<HashSet<i32>>>);

impl Execs {
    fn register(&self, pgid: Pid) -> ExecGuard {
        self.0.lock().unwrap().insert(pgid.as_raw_nonzero().get());
        ExecGuard(self.clone(), pgid)
    }

    fn signal_all(&self, signal: i32) -> Result<(), String> {
        let sig = parse_signal(signal)?;
        for &pgid in self.0.lock().unwrap().iter() {
            let _ = kill_process_group(Pid::from_raw(pgid).expect("nonzero"), sig);
        }
        Ok(())
    }
}

struct ExecGuard(Execs, Pid);

impl Drop for ExecGuard {
    fn drop(&mut self) {
        self.0
            .0
            .lock()
            .unwrap()
            .remove(&self.1.as_raw_nonzero().get());
    }
}

fn parse_signal(signal: i32) -> Result<Signal, String> {
    Signal::from_named_raw(signal).ok_or_else(|| format!("unknown signal {signal}"))
}

/// What every process the agent starts gets, under the request's own.
fn base_env() -> BTreeMap<&'static str, &'static str> {
    BTreeMap::from([
        ("PATH", "/usr/local/bin:/usr/bin:/bin"),
        ("HOME", "/root"),
        ("USER", "root"),
        ("LOGNAME", "root"),
        ("SHELL", "/bin/bash"),
        ("LANG", "C.UTF-8"),
        ("SSL_CERT_FILE", "/etc/ssl/certs/ca-certificates.crt"),
    ])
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
    mut r: impl AsyncRead + Unpin + Send + 'static,
    mut w: impl AsyncWrite + Unpin,
    execs: Execs,
) -> io::Result<()> {
    let spawned = tokio::process::Command::new("bash")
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
        .spawn();
    let mut child = match spawned {
        Ok(child) => child,
        Err(e) => {
            let message = format!("starting bash: {e}");
            return write_frame(&mut w, &GuestEvent::Exec(ExecEvent::Error { message })).await;
        }
    };
    let pgid = child
        .id()
        .and_then(|id| Pid::from_raw(id as i32))
        .expect("a running child has a pid");
    let _registered = execs.register(pgid);

    let (tx, mut events) = mpsc::channel(64);
    let pumps = [
        tokio::spawn(pump(child.stdout.take().expect("piped"), false, tx.clone())),
        tokio::spawn(pump(child.stderr.take().expect("piped"), true, tx)),
    ];

    // Frames from the host while it runs, read apart from the select below:
    // a frame read can't be cancelled halfway.
    let (ftx, mut frames) = mpsc::channel(8);
    let reader = tokio::spawn(async move {
        loop {
            let frame = read_frame::<GuestRequest>(&mut r).await;
            let end = !matches!(frame, Ok(Some(_)));
            if ftx.send(frame).await.is_err() || end {
                break;
            }
        }
    });

    let deadline = req
        .timeout_secs
        .map(|s| Instant::now() + Duration::from_secs(s));
    let mut timed_out = false;
    let mut host = true;
    let status = loop {
        tokio::select! {
            status = child.wait() => break status?,
            Some(ev) = events.recv() => {
                if host && write_frame(&mut w, &GuestEvent::Exec(ev)).await.is_err() {
                    host = false;
                    let _ = kill_process_group(pgid, Signal::KILL);
                }
            }
            Some(frame) = frames.recv(), if host => match frame {
                Ok(Some(GuestRequest::Signal { signal })) => {
                    let sent = parse_signal(signal)
                        .and_then(|s| kill_process_group(pgid, s).map_err(|e| e.to_string()));
                    if let Err(message) = sent {
                        let _ = write_frame(&mut w, &GuestEvent::Exec(ExecEvent::Error { message })).await;
                    }
                }
                Ok(Some(_)) => {}
                // Nobody is waiting for the result.
                Ok(None) | Err(_) => {
                    host = false;
                    let _ = kill_process_group(pgid, Signal::KILL);
                }
            },
            _ = sleep_until(deadline.unwrap_or_else(Instant::now)), if deadline.is_some() && !timed_out => {
                timed_out = true;
                let _ = kill_process_group(pgid, Signal::KILL);
            }
        }
    };
    reader.abort();

    let drained = Instant::now() + DRAIN;
    loop {
        tokio::select! {
            ev = events.recv() => match ev {
                Some(ev) if host => write_frame(&mut w, &GuestEvent::Exec(ev)).await?,
                Some(_) => {}
                None => break,
            },
            _ = sleep_until(drained) => break,
        }
    }
    for p in pumps {
        p.abort();
    }
    if !host {
        return Ok(());
    }
    if timed_out {
        let message = format!(
            "timed out after {}s",
            req.timeout_secs.expect("had a deadline")
        );
        write_frame(&mut w, &GuestEvent::Exec(ExecEvent::Error { message })).await?;
    }
    let exit = ExecEvent::Exit {
        code: status.code(),
        signal: status.signal(),
    };
    write_frame(&mut w, &GuestEvent::Exec(exit)).await
}

async fn pump(mut out: impl AsyncRead + Unpin, stderr: bool, tx: mpsc::Sender<ExecEvent>) {
    let mut text = Utf8Stream::default();
    let mut buf = vec![0; 64 << 10];
    loop {
        let (data, eof) = match out.read(&mut buf).await {
            Ok(0) | Err(_) => (text.finish(), true),
            Ok(n) => (text.push(&buf[..n]), false),
        };
        let ev = if stderr {
            ExecEvent::Stderr { data }
        } else {
            ExecEvent::Stdout { data }
        };
        let empty = matches!(&ev, ExecEvent::Stdout { data } | ExecEvent::Stderr { data } if data.is_empty());
        if (!empty && tx.send(ev).await.is_err()) || eof {
            return;
        }
    }
}

/// A login shell on a PTY, its own session. It ends when the shell exits or
/// the host hangs up; closing the PTY then hangs up the shell's jobs.
async fn terminal(
    rows: u16,
    cols: u16,
    env: &BTreeMap<String, String>,
    mut r: impl AsyncRead + Unpin,
    mut w: impl AsyncWrite + Unpin,
) -> io::Result<()> {
    let started = (|| {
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
    let (pty, mut child) = match started {
        Ok(started) => started,
        Err(e) => {
            let msg = format!("anastro-guest: starting a terminal: {e}\r\n");
            return w.write_all(msg.as_bytes()).await;
        }
    };
    let session = child
        .id()
        .and_then(|id| Pid::from_raw(id as i32))
        .expect("a running child has a pid");
    let (mut pr, mut pw) = pty.into_split();

    let mut input = Box::pin(async move {
        let mut filter = InputFilter::default();
        let mut buf = vec![0; 16 << 10];
        loop {
            let n = r.read(&mut buf).await?;
            if n == 0 {
                return io::Result::Ok(());
            }
            for item in filter.push(&buf[..n]) {
                match item {
                    Input::Bytes(b) => pw.write_all(&b).await?,
                    Input::Resize(s) => {
                        let _ = pw.resize(pty_process::Size::new(s.rows, s.cols));
                    }
                }
            }
        }
    });
    let mut output = Box::pin(async move {
        let mut buf = vec![0; 64 << 10];
        loop {
            match pr.read(&mut buf).await {
                // EIO once no process has the terminal open.
                Ok(0) | Err(_) => return io::Result::Ok(()),
                Ok(n) => {
                    w.write_all(&buf[..n]).await?;
                    w.flush().await?;
                }
            }
        }
    });
    tokio::select! {
        _ = &mut input => {}
        _ = &mut output => {}
        _ = child.wait() => {
            let _ = tokio::time::timeout(DRAIN, &mut output).await;
        }
    }
    drop(input);
    drop(output);
    if tokio::time::timeout(Duration::from_secs(2), child.wait())
        .await
        .is_err()
    {
        let _ = kill_process_group(session, Signal::KILL);
        let _ = child.wait().await;
    }
    Ok(())
}

/// The checkpoint barrier's guest half (§13.7, §13.15): dirty pages in the
/// guest reach the host's FUSE mount only through `syncfs()` on virtiofs.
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
