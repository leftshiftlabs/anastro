//! `anastro/host/1` (§5.2): what `apid` asks of a machine on this host. It
//! dials through `machined`'s endpoint, so only the endpoints the last
//! heartbeat named as trusted get this far (the endpoint refuses the rest
//! right after the handshake). Each request opens its own connection to the
//! guest agent.
//!
//! - `POST /v1/machines/{id}/exec`: an [`ExecRequest`]; the response streams
//!   newline-delimited [`ExecEvent`]s, ending with `exit` (or `error`, if the
//!   guest went away first). The machine's `MachineSpec.env`, then its git
//!   identity and env secrets (§19.6), are merged under the request's, and
//!   its output is scrubbed of its secrets' values. The command is a session
//!   in the guest (§9.6): if the machine live-moves off this host meanwhile,
//!   the stream ends with `moved` and the offsets sent so far.
//! - `POST /v1/machines/{id}/exec/{session}/attach`: an [`ExecAttach`]; that
//!   session's output from those offsets, then as for `exec` (`lost` first if
//!   some was dropped). 410 if the guest has no such session.
//! - `POST /v1/machines/{id}/signal`: a [`SignalRequest`] for every exec
//!   running in the machine; `204`. With none streaming through this host
//!   (one between hosts in a move), the guest signals every command it runs.
//! - `GET /v1/machines/{id}/terminal?rows=&cols=` with `Upgrade: <any>`:
//!   `101`, then the terminal's raw bytes both ways (window sizes in band,
//!   as [`anastro_agent_proto::guest::GuestRequest::Terminal`] says). With
//!   `&session=` it's a session the guest keeps, and its output comes in
//!   [`anastro_agent_proto::terminal`] frames, the last `moved` if the machine
//!   live-moved; `&offset=` too attaches to it again. `apid` hanging up ends
//!   the terminal.
//! - `GET /v1/machines/{id}/browser` with `Upgrade: <any>`: the machine's
//!   browser (§15.3), started if it isn't running: `101` with the DevTools
//!   WebSocket's path in [`anastro_agent_proto::DEVTOOLS_PATH`], then the raw
//!   bytes of its DevTools port both ways. 409 if the guest can't run one.
//! - `POST /v1/machines/{id}/checkpoint`: a [`CheckpointRequest`]; the
//!   guest flushes, then `dwfsd` seals and commits the workspace (§13.7),
//!   answering [`Checkpointed`]. 409 for a machine without a workspace or
//!   mount, or whose lease is fenced.
//! - `PUT /v1/machines/{id}/files`: a [`WriteFile`]; the guest agent
//!   replaces the file in `/workspace`, answering [`FileWritten`]. 412 if
//!   it doesn't hold what `expected_sha256` says, 400 if the guest refuses
//!   the path (a directory, a link out of the workspace). Nothing is
//!   checkpointed:
//!   `apid` asks for that next.
//! - `POST /v1/fs/diff` and `POST /v1/fs/read`: `Fs.Diff` and reads of a
//!   snapshot (§13.11), passed to `dwfsd` as they are
//!   ([`anastro_agent_proto::dwfsd::DiffRequest`], `ReadRequest`), with
//!   its answer or refusal.
//!
//! Errors are `application/problem+json`: 404 for a machine this host
//! doesn't have, 409 for one that isn't running, 502 when its guest agent
//! doesn't answer.

use std::convert::Infallible;
use std::sync::Arc;

use anastro_agent_proto::dwfsd::{CheckpointMount, DiffRequest, ReadRequest};
use anastro_agent_proto::guest::{GuestEvent, GuestRequest};
use anastro_agent_proto::{
    CheckpointRequest, Checkpointed, ExecAttach, ExecEvent, ExecRequest, FileWritten,
    ObservedState, SignalRequest, WriteFile, terminal as frames,
};
use axum::body::Body;
use axum::extract::DefaultBodyLimit;
use axum::extract::{Path, Query, Request, State};
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post, put};
use axum::{Json, Router};
use bytes::Bytes;
use hyper_util::rt::TokioIo;
use serde::Deserialize;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::sync::mpsc;
use uuid::Uuid;

use crate::vm::{Machine, Manager};
use crate::{guest, scrub};

pub fn router(manager: Arc<Manager>) -> Router {
    Router::new()
        .route("/v1/machines/{id}/exec", post(exec))
        .route("/v1/machines/{id}/exec/{session}/attach", post(attach))
        .route("/v1/machines/{id}/signal", post(signal))
        .route("/v1/machines/{id}/terminal", get(terminal))
        .route("/v1/machines/{id}/browser", get(browser))
        .route("/v1/machines/{id}/checkpoint", post(checkpoint))
        .route(
            "/v1/machines/{id}/files",
            put(write_file).layer(DefaultBodyLimit::max(anastro_agent_proto::guest::MAX_FRAME)),
        )
        .route("/v1/fs/diff", post(fs_diff))
        .route("/v1/fs/read", post(fs_read))
        .with_state(manager)
}

#[derive(Debug)]
pub struct Problem(StatusCode, String);

impl IntoResponse for Problem {
    fn into_response(self) -> Response {
        let body = serde_json::json!({
            "type": "about:blank",
            "title": self.0.canonical_reason().unwrap_or(""),
            "status": self.0.as_u16(),
            "detail": self.1,
        });
        (
            self.0,
            [(header::CONTENT_TYPE, "application/problem+json")],
            body.to_string(),
        )
            .into_response()
    }
}

fn machine(manager: &Manager, id: Uuid) -> Result<Arc<Machine>, Problem> {
    manager.get(id).ok_or_else(|| {
        Problem(
            StatusCode::NOT_FOUND,
            format!("no machine {id} on this host"),
        )
    })
}

fn running(manager: &Manager, id: Uuid) -> Result<Arc<Machine>, Problem> {
    let m = machine(manager, id)?;
    match m.state() {
        ObservedState::Running => Ok(m),
        other => Err(Problem(
            StatusCode::CONFLICT,
            format!("machine {id} is {other:?}, not running"),
        )),
    }
}

fn unreachable(e: anyhow::Error) -> Problem {
    Problem(StatusCode::BAD_GATEWAY, format!("guest agent: {e:#}"))
}

/// How long the guest agent has to answer an attach.
const ATTACH_WAIT: std::time::Duration = std::time::Duration::from_secs(10);

/// The machine's environment for a process in it (`MachineSpec.env`, then
/// its secrets), and the values to scrub from what it prints.
async fn environment(
    manager: &Manager,
    m: &Machine,
) -> (std::collections::BTreeMap<String, String>, scrub::Shared) {
    let mut env = m.env();
    let patterns = match manager.secrets() {
        Some(d) => {
            let s = d.session(m).await;
            env.extend(s.env);
            s.scrub
        }
        None => scrub::Shared::default(),
    };
    (env, patterns)
}

async fn exec(
    State(manager): State<Arc<Manager>>,
    Path(id): Path<Uuid>,
    Json(mut req): Json<ExecRequest>,
) -> Result<Response, Problem> {
    let m = running(&manager, id)?;
    // After its workspace's [[rebuild]] hooks (§13.5).
    drop(m.hooks.read().await);
    let (mut env, patterns) = environment(&manager, &m).await;
    env.append(&mut req.env);
    req.env = env;
    let session = req
        .session
        .get_or_insert_with(|| Uuid::new_v4().to_string())
        .clone();
    let stream = guest::connect(&m.vsock()).await.map_err(unreachable)?;
    let (rd, mut wr) = stream.into_split();
    guest::send_request(&mut wr, &GuestRequest::Exec(req))
        .await
        .map_err(unreachable)?;
    m.touch();
    tracing::debug!(machine = %id, session, "exec");
    Ok(stream_exec(m, rd, wr, patterns, None, Vec::new()))
}

/// An exec's session again, on the host it moved to (§9.6).
async fn attach(
    State(manager): State<Arc<Manager>>,
    Path((id, session)): Path<(Uuid, String)>,
    Json(from): Json<ExecAttach>,
) -> Result<Response, Problem> {
    let m = running(&manager, id)?;
    let (_, patterns) = environment(&manager, &m).await;
    let stream = guest::connect(&m.vsock()).await.map_err(unreachable)?;
    let (mut rd, mut wr) = stream.into_split();
    let req = GuestRequest::AttachExec {
        session: session.clone(),
        stdout: from.stdout,
        stderr: from.stderr,
    };
    guest::send_request(&mut wr, &req)
        .await
        .map_err(unreachable)?;
    let first = tokio::time::timeout(ATTACH_WAIT, guest::recv::<_, GuestEvent>(&mut rd))
        .await
        .map_err(|_| unreachable(anyhow::anyhow!("no answer to an attach")))?
        .map_err(unreachable)?;
    let start = match first {
        Some(GuestEvent::Attached { stdout, stderr, .. }) => ExecAttach { stdout, stderr },
        Some(GuestEvent::Error { message }) => {
            return Err(Problem(StatusCode::GONE, message));
        }
        other => {
            return Err(unreachable(anyhow::anyhow!(
                "the guest agent answered an attach with {other:?}"
            )));
        }
    };
    m.touch();
    let mut events = Vec::new();
    let lost = ExecEvent::Lost {
        stdout: start.stdout.saturating_sub(from.stdout),
        stderr: start.stderr.saturating_sub(from.stderr),
    };
    if lost
        != (ExecEvent::Lost {
            stdout: 0,
            stderr: 0,
        })
    {
        events.push(lost);
    }
    tracing::info!(machine = %id, session, stdout = start.stdout, stderr = start.stderr, "exec attached again");
    Ok(stream_exec(m, rd, wr, patterns, Some(start), events))
}

/// What the guest sends of an exec, as newline-delimited [`ExecEvent`]s.
/// `start`: an attachment's offsets; for a new exec, the guest's first frame
/// says (one that doesn't keeps no sessions, and isn't resumed).
fn stream_exec(
    m: Arc<Machine>,
    mut rd: tokio::net::unix::OwnedReadHalf,
    mut wr: tokio::net::unix::OwnedWriteHalf,
    patterns: scrub::Shared,
    start: Option<ExecAttach>,
    first: Vec<ExecEvent>,
) -> Response {
    let (mut stdout, mut stderr) = (
        scrub::Stream::new(patterns.clone()),
        scrub::Stream::new(patterns),
    );
    let (guard, mut signals) = m.exec_started();
    let (tx, rx) = mpsc::channel::<Bytes>(64);
    tokio::spawn(async move {
        let _guard = guard;
        let mut resumable = start.is_some();
        // Bytes of each stream the guest has sent.
        let mut got = start.map_or([0, 0], |s| [s.stdout, s.stderr]);
        // Whoever asked may go away; the command runs to its end regardless.
        let mut listening = send_lines(&tx, first).await;
        loop {
            let event = tokio::select! {
                Some(signal) = signals.recv() => {
                    if let Err(e) =
                        guest::send_request(&mut wr, &GuestRequest::Signal { signal }).await
                    {
                        tracing::warn!(machine = %m.id, error = format!("{e:#}"), "signalling an exec");
                    }
                    continue;
                }
                event = guest::recv::<_, GuestEvent>(&mut rd) => event,
            };
            m.touch();
            let broken = match event {
                Ok(Some(GuestEvent::Attached { stdout, stderr, .. })) => {
                    resumable = true;
                    got = [stdout, stderr];
                    continue;
                }
                Ok(Some(GuestEvent::Done) | None) => {
                    "the guest agent ended the command without an exit status".to_owned()
                }
                Err(e) => format!("guest agent: {e:#}"),
                Ok(Some(event)) => {
                    let (event, last) = match event {
                        GuestEvent::Exec(e) => {
                            let exit = matches!(e, ExecEvent::Exit { .. });
                            (e, exit)
                        }
                        GuestEvent::Error { message } => (ExecEvent::Error { message }, false),
                        other => (
                            ExecEvent::Error {
                                message: format!("unexpected from the guest agent: {other:?}"),
                            },
                            false,
                        ),
                    };
                    let mut events = Vec::new();
                    match event {
                        ExecEvent::Stdout { data } => {
                            got[0] += data.len() as u64;
                            events.push(ExecEvent::Stdout {
                                data: stdout.push(&data),
                            });
                        }
                        ExecEvent::Stderr { data } => {
                            got[1] += data.len() as u64;
                            events.push(ExecEvent::Stderr {
                                data: stderr.push(&data),
                            });
                        }
                        ExecEvent::Lost {
                            stdout: a,
                            stderr: b,
                        } => {
                            got[0] += a;
                            got[1] += b;
                            events.push(ExecEvent::Lost {
                                stdout: a,
                                stderr: b,
                            });
                        }
                        other => {
                            if last {
                                events.push(ExecEvent::Stdout {
                                    data: stdout.finish(),
                                });
                                events.push(ExecEvent::Stderr {
                                    data: stderr.finish(),
                                });
                            }
                            events.push(other);
                        }
                    }
                    if listening {
                        listening = send_lines(&tx, events).await;
                    }
                    if last {
                        break;
                    }
                    continue;
                }
            };
            // The connection ended without an exit. If the machine went to
            // another host, it goes on there from what was sent: what the
            // scrubbers hold back wasn't (§9.6).
            let ended = if resumable && m.moved_away().await {
                let moved = ExecEvent::Moved {
                    stdout: got[0] - stdout.held() as u64,
                    stderr: got[1] - stderr.held() as u64,
                };
                tracing::info!(machine = %m.id, ?moved, "the machine moved: its exec goes on elsewhere");
                vec![moved]
            } else {
                vec![
                    ExecEvent::Stdout {
                        data: stdout.finish(),
                    },
                    ExecEvent::Stderr {
                        data: stderr.finish(),
                    },
                    ExecEvent::Error { message: broken },
                ]
            };
            if listening {
                send_lines(&tx, ended).await;
            }
            break;
        }
    });
    let body = futures::stream::unfold(rx, |mut rx| async move {
        rx.recv().await.map(|b| (Ok::<_, Infallible>(b), rx))
    });
    (
        [(header::CONTENT_TYPE, "application/x-ndjson")],
        Body::from_stream(body),
    )
        .into_response()
}

/// Events as lines, leaving out empty output; false once nobody listens.
async fn send_lines(tx: &mpsc::Sender<Bytes>, events: Vec<ExecEvent>) -> bool {
    for event in events {
        let empty = matches!(&event, ExecEvent::Stdout { data } | ExecEvent::Stderr { data } if data.is_empty());
        if empty {
            continue;
        }
        let mut line = serde_json::to_vec(&event).expect("serializes");
        line.push(b'\n');
        if tx.send(line.into()).await.is_err() {
            return false;
        }
    }
    true
}

async fn signal(
    State(manager): State<Arc<Manager>>,
    Path(id): Path<Uuid>,
    Json(req): Json<SignalRequest>,
) -> Result<StatusCode, Problem> {
    let m = machine(&manager, id)?;
    let n = m.signal(req.signal);
    if n == 0 && m.state() == ObservedState::Running {
        // A command whose host is changing (§9.6) has no stream here yet.
        if let Err(e) = guest::signal(&m.vsock(), req.signal).await {
            tracing::warn!(machine = %id, error = format!("{e:#}"), "signalling the guest's commands");
        }
    }
    tracing::info!(machine = %id, signal = req.signal, execs = n, "signal");
    m.touch();
    Ok(StatusCode::NO_CONTENT)
}

/// How long the guest has to flush for a checkpoint (§13.7).
const GUEST_SYNC: std::time::Duration = std::time::Duration::from_secs(30);

async fn checkpoint(
    State(manager): State<Arc<Manager>>,
    Path(id): Path<Uuid>,
    Json(req): Json<CheckpointRequest>,
) -> Result<Json<Checkpointed>, Problem> {
    let m = machine(&manager, id)?;
    if m.workspace().is_none() {
        return Err(Problem(
            StatusCode::CONFLICT,
            format!("machine {id} has no workspace"),
        ));
    }
    let dwfsd = manager
        .machine_dwfsd(id)
        .ok_or_else(|| Problem(StatusCode::CONFLICT, "this host runs no dwfsd".into()))?;
    if m.state() == ObservedState::Running {
        guest::sync(&m.vsock(), GUEST_SYNC)
            .await
            .map_err(unreachable)?;
    }
    let c = dwfsd
        .checkpoint(id, &CheckpointMount { link: req.link })
        .await
        .map_err(|e| {
            let status = match e.status {
                Some(StatusCode::CONFLICT | StatusCode::NOT_FOUND) => StatusCode::CONFLICT,
                Some(StatusCode::SERVICE_UNAVAILABLE) => StatusCode::SERVICE_UNAVAILABLE,
                _ => StatusCode::BAD_GATEWAY,
            };
            Problem(status, e.to_string())
        })?;
    tracing::info!(machine = %id, parent = ?c.parent, snapshot = c.snapshot, "checkpoint");
    Ok(Json(c))
}

/// How long the guest has to write a file.
const GUEST_WRITE: std::time::Duration = std::time::Duration::from_secs(30);

async fn write_file(
    State(manager): State<Arc<Manager>>,
    Path(id): Path<Uuid>,
    Json(req): Json<WriteFile>,
) -> Result<Json<FileWritten>, Problem> {
    let m = running(&manager, id)?;
    let written = guest::write_file(&m.vsock(), &req, GUEST_WRITE)
        .await
        .map_err(unreachable)?;
    m.touch();
    match written {
        guest::Written::Done(w) => {
            tracing::info!(machine = %id, path = req.path, "file written");
            Ok(Json(w))
        }
        guest::Written::Conflict(Some(_)) => Err(Problem(
            StatusCode::PRECONDITION_FAILED,
            format!("{} changed since it was read", req.path),
        )),
        guest::Written::Conflict(None) => Err(Problem(
            StatusCode::PRECONDITION_FAILED,
            format!("{} is gone since it was read", req.path),
        )),
        guest::Written::Refused(why) => Err(Problem(StatusCode::BAD_REQUEST, why)),
    }
}

fn dwfsd(manager: &Manager, machine: Option<Uuid>) -> Result<crate::dwfsd::Dwfsd, Problem> {
    machine
        .and_then(|id| manager.machine_dwfsd(id))
        .or_else(|| manager.dwfsd().cloned())
        .ok_or_else(|| Problem(StatusCode::CONFLICT, "this host runs no dwfsd".into()))
}

/// `dwfsd`'s refusal as it gave it; 502 if it didn't answer.
fn refused(e: crate::dwfsd::Refused) -> Problem {
    let status = e
        .status
        .filter(|s| s.is_client_error() || *s == StatusCode::SERVICE_UNAVAILABLE)
        .unwrap_or(StatusCode::BAD_GATEWAY);
    Problem(status, e.to_string())
}

fn json(body: Bytes) -> Response {
    ([(header::CONTENT_TYPE, "application/json")], body).into_response()
}

async fn fs_diff(
    State(manager): State<Arc<Manager>>,
    Json(req): Json<DiffRequest>,
) -> Result<Response, Problem> {
    let body = dwfsd(&manager, req.machine)?
        .diff(&req)
        .await
        .map_err(refused)?;
    tracing::info!(from = req.from, to = req.to, machine = ?req.machine, "diff");
    Ok(json(body))
}

async fn fs_read(
    State(manager): State<Arc<Manager>>,
    Json(req): Json<ReadRequest>,
) -> Result<Response, Problem> {
    Ok(json(
        dwfsd(&manager, req.machine)?
            .read(&req)
            .await
            .map_err(refused)?,
    ))
}

#[derive(Debug, Deserialize)]
struct TerminalQuery {
    rows: Option<u16>,
    cols: Option<u16>,
    /// A terminal the guest keeps, framed (§9.6).
    session: Option<String>,
    /// That session again, from here.
    offset: Option<u64>,
}

async fn terminal(
    State(manager): State<Arc<Manager>>,
    Path(id): Path<Uuid>,
    Query(q): Query<TerminalQuery>,
    req: Request,
) -> Result<Response, Problem> {
    let protocol = req
        .headers()
        .get(header::UPGRADE)
        .cloned()
        .ok_or_else(|| Problem(StatusCode::BAD_REQUEST, "a terminal needs Upgrade".into()))?;
    let m = running(&manager, id)?;
    let (env, patterns) = environment(&manager, &m).await;
    let (rows, cols) = (q.rows.unwrap_or(24), q.cols.unwrap_or(80));
    let framed = q.session.is_some();
    // A guest from before sessions takes no session, and answers raw.
    let kept = framed && guest::sessions(&m.vsock()).await;
    let mut stream = guest::connect(&m.vsock()).await.map_err(unreachable)?;
    let mut start = 0;
    let mut notice = None;
    match (&q.session, q.offset) {
        (Some(session), Some(offset)) => {
            if !kept {
                return Err(Problem(
                    StatusCode::GONE,
                    "the guest agent keeps no terminals".into(),
                ));
            }
            let req = GuestRequest::AttachTerminal {
                session: session.clone(),
                offset,
            };
            guest::send_request(&mut stream, &req)
                .await
                .map_err(unreachable)?;
            start = attached(&mut stream).await?;
            if start > offset {
                notice = Some(format!(
                    "\r\n[anastro: {} bytes of terminal output were lost while the machine moved]\r\n",
                    start - offset
                ));
            }
            // The window may have changed meanwhile.
            stream
                .write_all(format!("\x1b[8;{rows};{cols}t").as_bytes())
                .await
                .map_err(|e| unreachable(e.into()))?;
            tracing::info!(machine = %id, session, offset = start, "terminal attached again");
        }
        (session, _) => {
            let open = GuestRequest::Terminal {
                rows,
                cols,
                env,
                session: session.clone().filter(|_| kept),
            };
            guest::send_request(&mut stream, &open)
                .await
                .map_err(unreachable)?;
            if kept {
                start = attached(&mut stream).await?;
            }
        }
    }
    m.touch();
    let session = q.session.filter(|_| kept);
    let upgrade = hyper::upgrade::on(req);
    tokio::spawn(async move {
        let conn = match upgrade.await {
            Ok(conn) => conn,
            Err(e) => {
                tracing::warn!(machine = %m.id, error = %e, "terminal upgrade");
                if let Some(s) = &session {
                    close_terminal(&m, s).await;
                }
                return;
            }
        };
        let (client_rd, mut client_wr) = tokio::io::split(TokioIo::new(conn));
        if let Some(notice) = notice {
            let _ = client_wr
                .write_all(&frames::encode(frames::DATA, notice.as_bytes()))
                .await;
        }
        let (guest_rd, guest_wr) = stream.into_split();
        let input = keystrokes(client_rd, guest_wr, &m);
        let output = terminal_output(guest_rd, client_wr, &m, patterns, framed, start);
        tokio::pin!(input, output);
        let (gone, offset, mut client_wr) = tokio::select! {
            gone = &mut input => match gone {
                Gone::Client => {
                    if let Some(s) = &session {
                        close_terminal(&m, s).await;
                    }
                    return;
                }
                // What the guest has said comes before its end.
                Gone::Guest => output.await,
            },
            ended = &mut output => ended,
        };
        match gone {
            Gone::Client => {
                if let Some(s) = &session {
                    close_terminal(&m, s).await;
                }
            }
            Gone::Guest => {
                if session.is_some() && m.moved_away().await {
                    tracing::info!(machine = %m.id, offset, "the machine moved: its terminal goes on elsewhere");
                    let _ = client_wr.write_all(&frames::moved(offset)).await;
                    let _ = client_wr.flush().await;
                }
                let _ = client_wr.shutdown().await;
            }
        }
    });
    let mut resp = Response::builder()
        .status(StatusCode::SWITCHING_PROTOCOLS)
        .header(header::CONNECTION, "upgrade")
        .header(header::UPGRADE, protocol);
    if framed {
        resp = resp.header(frames::FRAMES, "1");
    }
    Ok(resp.body(Body::empty()).expect("response"))
}

/// How long the guest has to start its browser: longer than it gives
/// Chromium, and than one start waiting on another.
const BROWSER_WAIT: std::time::Duration = std::time::Duration::from_secs(200);

async fn browser(
    State(manager): State<Arc<Manager>>,
    Path(id): Path<Uuid>,
    req: Request,
) -> Result<Response, Problem> {
    let protocol = req
        .headers()
        .get(header::UPGRADE)
        .cloned()
        .ok_or_else(|| Problem(StatusCode::BAD_REQUEST, "a browser needs Upgrade".into()))?;
    let m = running(&manager, id)?;
    let mut stream = guest::connect(&m.vsock()).await.map_err(unreachable)?;
    guest::send_request(&mut stream, &GuestRequest::Browser)
        .await
        .map_err(unreachable)?;
    let answer = tokio::time::timeout(BROWSER_WAIT, guest::recv::<_, GuestEvent>(&mut stream))
        .await
        .map_err(|_| unreachable(anyhow::anyhow!("the browser didn't start")))?
        .map_err(unreachable)?;
    let path = match answer {
        Some(GuestEvent::Browser { path }) => path,
        // A guest agent from before browsers can't read the request.
        Some(GuestEvent::Error { message }) => {
            return Err(Problem(
                StatusCode::CONFLICT,
                format!("the machine has no browser: {message}"),
            ));
        }
        other => {
            return Err(unreachable(anyhow::anyhow!(
                "the guest agent answered a browser with {other:?}"
            )));
        }
    };
    let path_header = header::HeaderValue::from_str(&path)
        .map_err(|_| unreachable(anyhow::anyhow!("a DevTools path of {path:?}")))?;
    m.touch();
    let upgrade = hyper::upgrade::on(req);
    tokio::spawn(async move {
        let conn = match upgrade.await {
            Ok(conn) => conn,
            Err(e) => {
                tracing::warn!(machine = %m.id, error = %e, "browser upgrade");
                return;
            }
        };
        let (client_rd, mut client_wr) = tokio::io::split(TokioIo::new(conn));
        let (mut guest_rd, guest_wr) = stream.into_split();
        // What the agent or a person does in it counts as activity; what it
        // paints doesn't.
        tokio::select! {
            _ = keystrokes(client_rd, guest_wr, &m) => {}
            _ = tokio::io::copy(&mut guest_rd, &mut client_wr) => {}
        }
        let _ = client_wr.shutdown().await;
    });
    Ok(Response::builder()
        .status(StatusCode::SWITCHING_PROTOCOLS)
        .header(header::CONNECTION, "upgrade")
        .header(header::UPGRADE, protocol)
        .header(anastro_agent_proto::DEVTOOLS_PATH, path_header)
        .body(Body::empty())
        .expect("response"))
}

/// The guest's answer to opening or attaching a terminal session: where its
/// output starts.
async fn attached(stream: &mut tokio::net::UnixStream) -> Result<u64, Problem> {
    let first = tokio::time::timeout(ATTACH_WAIT, guest::recv::<_, GuestEvent>(stream))
        .await
        .map_err(|_| unreachable(anyhow::anyhow!("no answer for the terminal")))?
        .map_err(unreachable)?;
    match first {
        Some(GuestEvent::Attached { stdout, .. }) => Ok(stdout),
        Some(GuestEvent::Error { message }) => Err(Problem(StatusCode::GONE, message)),
        other => Err(unreachable(anyhow::anyhow!(
            "the guest agent answered a terminal with {other:?}"
        ))),
    }
}

/// `apid` hung up: the shell goes.
async fn close_terminal(m: &Machine, session: &str) {
    let closed = tokio::time::timeout(ATTACH_WAIT, guest::close(&m.vsock(), session)).await;
    if let Ok(Err(e)) = closed {
        tracing::warn!(machine = %m.id, session, error = format!("{e:#}"), "closing a terminal");
    }
}

/// Which side of a terminal's relay went.
enum Gone {
    Client,
    Guest,
}

/// Keystrokes from `apid` to the guest, counting as activity.
async fn keystrokes(
    mut from: impl AsyncRead + Unpin,
    mut to: impl AsyncWrite + Unpin,
    m: &Machine,
) -> Gone {
    let mut buf = vec![0u8; 16 << 10];
    loop {
        let n = match from.read(&mut buf).await {
            Ok(0) | Err(_) => return Gone::Client,
            Ok(n) => n,
        };
        m.touch();
        if to.write_all(&buf[..n]).await.is_err() || to.flush().await.is_err() {
            return Gone::Guest;
        }
    }
}

/// What the terminal prints, to `apid`, until either side goes: raw or
/// framed, and the offset in what the guest printed it got to. Scrubbed
/// chunk by chunk (§19.6): with no holding back, so typing stays live, a
/// value split across two reads gets through.
async fn terminal_output<W: AsyncWrite + Unpin>(
    mut from: impl AsyncRead + Unpin,
    mut to: W,
    m: &Machine,
    scrub: scrub::Shared,
    framed: bool,
    mut offset: u64,
) -> (Gone, u64, W) {
    let mut buf = vec![0u8; 16 << 10];
    loop {
        let n = match from.read(&mut buf).await {
            Ok(0) | Err(_) => return (Gone::Guest, offset, to),
            Ok(n) => n,
        };
        m.touch();
        offset += n as u64;
        let scrubbed = {
            let p = scrub.read().expect("patterns");
            (!p.is_empty()).then(|| p.scrub(&buf[..n]))
        };
        let out = scrubbed.as_deref().unwrap_or(&buf[..n]);
        let framed_out;
        let out = if framed {
            framed_out = frames::encode(frames::DATA, out);
            &framed_out[..]
        } else {
            out
        };
        if to.write_all(out).await.is_err() || to.flush().await.is_err() {
            return (Gone::Client, offset, to);
        }
    }
}

#[cfg(test)]
mod tests {
    use anastro_agent_proto::DesiredState;
    use anastro_iroh_transport::{Client, Method, SecretKey};

    use super::*;
    use crate::vm::tests::{desired, host, spec, until};

    /// The router behind a real iroh endpoint, as `apid` reaches it.
    async fn serve(
        manager: Arc<Manager>,
    ) -> (
        Client,
        anastro_iroh_transport::Endpoint,
        anastro_iroh_transport::ProtocolRouter,
    ) {
        use anastro_iroh_transport as iroh;
        let opts = iroh::Options {
            listen: Some("127.0.0.1:0".parse().unwrap()),
            ..Default::default()
        };
        let server = iroh::bind(SecretKey::generate(), &opts).await.unwrap();
        let addr = server.addr();
        let router = iroh::serve(
            server,
            vec![(
                anastro_agent_proto::HOST_ALPN,
                iroh::Handler::Router(super::router(manager)),
            )],
            None,
        );
        let client_ep = iroh::bind(SecretKey::generate(), &opts).await.unwrap();
        let client = Client::connect(&client_ep, addr, anastro_agent_proto::HOST_ALPN)
            .await
            .unwrap();
        (client, client_ep, router)
    }

    async fn events(client: &Client, id: Uuid, command: &str) -> (StatusCode, Vec<ExecEvent>) {
        let req = ExecRequest {
            command: command.into(),
            env: [("FROM_REQUEST".into(), "2".into())].into(),
            cwd: None,
            timeout_secs: None,
            session: None,
        };
        let resp = client
            .request(
                Method::POST,
                &format!("/v1/machines/{id}/exec"),
                Some(serde_json::to_vec(&req).unwrap()),
            )
            .await
            .unwrap();
        let status = resp.status();
        let body = String::from_utf8(resp.into_body().to_vec()).unwrap();
        if !status.is_success() {
            return (status, vec![]);
        }
        (
            status,
            body.lines()
                .map(|l| serde_json::from_str(l).unwrap())
                .collect(),
        )
    }

    #[tokio::test]
    async fn writes_files_through_the_guest() {
        let h = host().await;
        let id = Uuid::new_v4();
        let (client, _ep, _router) = serve(h.manager.clone()).await;
        let put = |content: &str, expected: Option<String>| {
            let client = client.clone();
            let body = serde_json::to_vec(&WriteFile {
                path: "notes.md".into(),
                content: data_encoding::BASE64.encode(content.as_bytes()),
                expected_sha256: expected,
            })
            .unwrap();
            async move {
                let resp = client
                    .request(Method::PUT, &format!("/v1/machines/{id}/files"), Some(body))
                    .await
                    .unwrap();
                (resp.status(), resp.into_body().to_vec())
            }
        };
        assert_eq!(put("x", None).await.0, StatusCode::NOT_FOUND);
        let run = [desired(id, 1, DesiredState::Running, spec("box"))];
        until(&h.manager, &run, |s| s[0].state == ObservedState::Running).await;

        let (status, body) = put("first", None).await;
        assert_eq!(status, StatusCode::OK);
        let first: FileWritten = serde_json::from_slice(&body).unwrap();
        let file = guest::fake::workspace(&h.manager.get(id).unwrap().vsock()).join("notes.md");
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "first");

        let (status, body) = put("second", Some(first.sha256.clone())).await;
        assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
        let second: FileWritten = serde_json::from_slice(&body).unwrap();
        assert_ne!(second.sha256, first.sha256);
        // Saved over a version that's gone: refused, and the file kept.
        let (status, body) = put("stale", Some(first.sha256)).await;
        assert_eq!(
            status,
            StatusCode::PRECONDITION_FAILED,
            "{}",
            String::from_utf8_lossy(&body)
        );
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "second");
        std::fs::create_dir(file.with_file_name("dir")).unwrap();
        let resp = client
            .request(
                Method::PUT,
                &format!("/v1/machines/{id}/files"),
                Some(
                    serde_json::to_vec(&WriteFile {
                        path: "dir".into(),
                        content: String::new(),
                        expected_sha256: None,
                    })
                    .unwrap(),
                ),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn exec_signal_and_terminal() {
        let h = host().await;
        let id = Uuid::new_v4();
        let (client, _ep, _router) = serve(h.manager.clone()).await;

        let (status, _) = events(&client, id, "echo hi").await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        let stopped = [desired(id, 1, DesiredState::Stopped, spec("box"))];
        until(&h.manager, &stopped, |s| s[0].generation == 1).await;
        assert_eq!(events(&client, id, "echo hi").await.0, StatusCode::CONFLICT);

        let run = [desired(id, 2, DesiredState::Running, spec("box"))];
        until(&h.manager, &run, |s| s[0].state == ObservedState::Running).await;
        let before = h.manager.observed()[0].last_activity.unwrap();

        let (status, ev) = events(&client, id, "echo hello there").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            ev,
            [
                ExecEvent::Stdout {
                    data: "hello there\n".into()
                },
                ExecEvent::Exit {
                    code: Some(0),
                    signal: None
                },
            ]
        );
        assert!(h.manager.observed()[0].last_activity.unwrap() > before);

        let (_, ev) = events(&client, id, "env").await;
        assert_eq!(
            ev[0],
            ExecEvent::Stdout {
                data: "FROM_REQUEST=2\nFROM_SPEC=1\n".into()
            }
        );

        // A long command, then a signal for it.
        let sleeping = {
            let client = client.clone();
            tokio::spawn(async move { events(&client, id, "sleep").await })
        };
        while h.manager.get(id).unwrap().execs() == 0 {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        let resp = client
            .request(
                Method::POST,
                &format!("/v1/machines/{id}/signal"),
                Some(serde_json::to_vec(&SignalRequest { signal: 15 }).unwrap()),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::NO_CONTENT);
        let (_, ev) = sleeping.await.unwrap();
        assert_eq!(
            ev,
            [ExecEvent::Exit {
                code: None,
                signal: Some(15)
            }]
        );
        assert_eq!(h.manager.get(id).unwrap().execs(), 0);

        // The terminal: raw bytes both ways once upgraded.
        let req = hyper::Request::builder()
            .method(Method::GET)
            .uri(format!("/v1/machines/{id}/terminal?rows=40&cols=120"))
            .header(header::HOST, "anastro")
            .header(header::CONNECTION, "upgrade")
            .header(header::UPGRADE, "anastro-terminal")
            .body(http_body_util::Full::new(Bytes::new()))
            .unwrap();
        let resp = client.send_streaming(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::SWITCHING_PROTOCOLS);
        let mut io = TokioIo::new(hyper::upgrade::on(resp).await.unwrap());
        // The shell gets the machine's environment.
        let mut env = [0u8; 12];
        io.read_exact(&mut env).await.unwrap();
        assert_eq!(&env, b"FROM_SPEC=1\n");
        io.write_all(b"ls\r").await.unwrap();
        let mut buf = [0u8; 3];
        io.read_exact(&mut buf).await.unwrap();
        assert_eq!(&buf, b"LS\r");
        drop(io);

        let resp = client
            .request(Method::GET, &format!("/v1/machines/{id}/terminal"), None)
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST, "no Upgrade");

        // The browser: its DevTools path, then raw bytes both ways.
        let req = hyper::Request::builder()
            .method(Method::GET)
            .uri(format!("/v1/machines/{id}/browser"))
            .header(header::HOST, "anastro")
            .header(header::CONNECTION, "upgrade")
            .header(header::UPGRADE, anastro_agent_proto::BROWSER_UPGRADE)
            .body(http_body_util::Full::new(Bytes::new()))
            .unwrap();
        let resp = client.send_streaming(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::SWITCHING_PROTOCOLS);
        assert_eq!(
            resp.headers()[anastro_agent_proto::DEVTOOLS_PATH],
            "/devtools/browser/fake"
        );
        let mut io = TokioIo::new(hyper::upgrade::on(resp).await.unwrap());
        io.write_all(b"get /json").await.unwrap();
        let mut buf = [0u8; 9];
        io.read_exact(&mut buf).await.unwrap();
        assert_eq!(&buf, b"GET /JSON");
    }

    /// A stand-in for `apid`'s side of §19, counting what it's asked.
    #[derive(Default)]
    struct FakeSource {
        secrets: std::sync::Mutex<u32>,
        credentials: std::sync::Mutex<u32>,
        /// Machine tokens minted; none while off.
        tokens: std::sync::Mutex<u32>,
        tokens_on: std::sync::atomic::AtomicBool,
        /// What the gateway was sent: the path and the bearer token.
        gateway: std::sync::Mutex<Vec<(String, String)>>,
        /// A token the gateway refuses, as `apid` does a revoked one.
        refused: std::sync::Mutex<Option<String>>,
    }

    impl crate::secrets::Source for FakeSource {
        fn secrets<'a>(
            &'a self,
            _: Uuid,
            req: &'a anastro_agent_proto::secrets::SecretsRequest,
        ) -> futures::future::BoxFuture<
            'a,
            anyhow::Result<anastro_agent_proto::secrets::MachineSecrets>,
        > {
            use anastro_agent_proto::secrets::*;
            *self.secrets.lock().unwrap() += 1;
            assert_eq!(req.declared.len(), 1, "from .dwfs.toml");
            Box::pin(async {
                Ok(MachineSecrets {
                    version: "v1".into(),
                    unchanged: false,
                    env: [
                        ("GIT_AUTHOR_NAME".into(), "bot".into()),
                        ("ANASTRO_GIT_ENFORCE_BRANCH_PREFIX".into(), "true".into()),
                        ("ANASTRO_GIT_BRANCH_PREFIX".into(), "anastro/".into()),
                    ]
                    .into(),
                    secrets: vec![
                        SecretValue {
                            name: "TOKEN".into(),
                            value: "sk_live_abcdef123".into(),
                            target: SecretTarget::Env {
                                var: "TOKEN".into(),
                            },
                        },
                        SecretValue {
                            name: "app-env".into(),
                            value: "A=supersecretline".into(),
                            target: SecretTarget::File {
                                path: ".env".into(),
                                mode: 0o600,
                            },
                        },
                    ],
                    withheld: vec![],
                    recheck_secs: 3600,
                })
            })
        }

        fn git_credential<'a>(
            &'a self,
            _: Uuid,
            _: &'a anastro_agent_proto::secrets::GitCredentialRequest,
        ) -> futures::future::BoxFuture<
            'a,
            anyhow::Result<anastro_agent_proto::secrets::GitCredential>,
        > {
            *self.credentials.lock().unwrap() += 1;
            Box::pin(async {
                Ok(anastro_agent_proto::secrets::GitCredential {
                    username: "x-access-token".into(),
                    password: "ghs_minted".into(),
                    expires_at: time::OffsetDateTime::now_utc() + time::Duration::hours(1),
                })
            })
        }

        fn save<'a>(
            &'a self,
            _: Uuid,
            req: &'a anastro_agent_proto::secrets::SaveSecret,
        ) -> futures::future::BoxFuture<'a, anyhow::Result<anastro_agent_proto::secrets::SecretSaved>>
        {
            Box::pin(async move {
                Ok(anastro_agent_proto::secrets::SecretSaved {
                    id: Uuid::nil(),
                    name: req.name.clone(),
                    reference: "op://v/i/credential".into(),
                    pending_approval: true,
                    message: format!(
                        "saved {} → op://v/i/credential (pending approval)",
                        req.name
                    ),
                })
            })
        }

        fn inference_token<'a>(
            &'a self,
            _: Uuid,
            _: &'a anastro_agent_proto::secrets::InferenceTokenRequest,
        ) -> futures::future::BoxFuture<
            'a,
            anyhow::Result<anastro_agent_proto::secrets::MachineInference>,
        > {
            use anastro_agent_proto::secrets::MachineInference;
            let on = self.tokens_on.load(std::sync::atomic::Ordering::SeqCst);
            let got = if on {
                let mut n = self.tokens.lock().unwrap();
                *n += 1;
                MachineInference {
                    token: Some(format!("agw1.machine-token-{n}")),
                    expires_at: Some(time::OffsetDateTime::now_utc() + time::Duration::hours(1)),
                    reason: None,
                    recheck_secs: 3600,
                }
            } else {
                MachineInference {
                    token: None,
                    expires_at: None,
                    reason: Some("the project doesn't".into()),
                    recheck_secs: 3600,
                }
            };
            Box::pin(async move { Ok(got) })
        }

        fn gateway(
            &self,
            _: Uuid,
            req: crate::gateway::GatewayRequest,
        ) -> futures::future::BoxFuture<
            '_,
            anyhow::Result<hyper::Response<crate::gateway::GatewayBody>>,
        > {
            use http_body_util::BodyExt;
            let auth = req
                .headers()
                .get(header::AUTHORIZATION)
                .and_then(|v| v.to_str().ok())
                .unwrap_or("")
                .to_owned();
            self.gateway
                .lock()
                .unwrap()
                .push((req.uri().to_string(), auth.clone()));
            let refused = self
                .refused
                .lock()
                .unwrap()
                .as_ref()
                .map(|t| format!("Bearer {t}"));
            let status = if refused == Some(auth) {
                StatusCode::UNAUTHORIZED
            } else {
                StatusCode::OK
            };
            Box::pin(async move {
                Ok(hyper::Response::builder()
                    .status(status)
                    .body(
                        http_body_util::Full::new(Bytes::from_static(b"from the gateway"))
                            .map_err(|never| match never {})
                            .boxed(),
                    )
                    .unwrap())
            })
        }
    }

    /// A request on the machine's gateway port, as the guest agent relays
    /// one from a program in the machine.
    async fn from_machine(
        m: &Machine,
        method: Method,
        path: &str,
        headers: &[(&str, &str)],
    ) -> (StatusCode, String) {
        use anastro_agent_proto::secrets::{GATEWAY_PORT, host_socket};
        let path_ = host_socket(&m.vsock(), GATEWAY_PORT);
        let s = loop {
            match tokio::net::UnixStream::connect(&path_).await {
                Ok(s) => break s,
                Err(_) => tokio::time::sleep(std::time::Duration::from_millis(20)).await,
            }
        };
        let mut req = hyper::Request::builder()
            .method(method)
            .uri(path)
            .header(header::HOST, "127.0.0.1:7446");
        for (k, v) in headers {
            req = req.header(*k, *v);
        }
        let req = req.body(http_body_util::Full::new(Bytes::new())).unwrap();
        let resp = anastro_iroh_transport::send_over(s, req).await.unwrap();
        let status = resp.status();
        use http_body_util::BodyExt;
        let body = resp.into_body().collect().await.unwrap().to_bytes();
        (status, String::from_utf8_lossy(&body).into_owned())
    }

    async fn ask(
        m: &Machine,
        req: &anastro_agent_proto::secrets::HostRequest,
    ) -> anastro_agent_proto::secrets::HostReply {
        use anastro_agent_proto::guest::{read_frame, write_frame};
        use anastro_agent_proto::secrets::{HOST_PORT, host_socket};
        let path = host_socket(&m.vsock(), HOST_PORT);
        let mut s = loop {
            match tokio::net::UnixStream::connect(&path).await {
                Ok(s) => break s,
                Err(_) => tokio::time::sleep(std::time::Duration::from_millis(20)).await,
            }
        };
        write_frame(&mut s, req).await.unwrap();
        read_frame(&mut s).await.unwrap().unwrap()
    }

    /// What a command printed, however the scrubber split it.
    fn stdout(ev: &[ExecEvent]) -> String {
        ev.iter()
            .filter_map(|e| match e {
                ExecEvent::Stdout { data } => Some(data.as_str()),
                _ => None,
            })
            .collect()
    }

    #[tokio::test]
    async fn secrets_reach_commands_and_never_their_output() {
        use anastro_agent_proto::secrets::{
            GitCredentialRequest, HostReply, HostRequest, SaveSecret,
        };
        let h = host().await;
        let id = Uuid::new_v4();
        let source = Arc::new(FakeSource::default());
        let workspace = h.manager.settings().workspaces.join(id.to_string());
        std::fs::create_dir_all(&workspace).unwrap();
        std::fs::write(
            workspace.join(".dwfs.toml"),
            "format = 1\n[[secret]]\nname = \"app-env\"\npath = \".env\"\n",
        )
        .unwrap();
        let delivery =
            crate::secrets::Delivery::new(source.clone(), h.manager.settings().workspaces.clone());
        h.manager.set_secrets(delivery.clone());
        tokio::spawn(crate::secrets::serve_host_ports(
            h.manager.clone(),
            delivery.clone(),
            None,
        ));
        let (client, _ep, _router) = serve(h.manager.clone()).await;
        let run = [desired(id, 1, DesiredState::Running, spec("box"))];
        until(&h.manager, &run, |s| s[0].state == ObservedState::Running).await;

        let (_, ev) = events(&client, id, "env").await;
        let data = &stdout(&ev);
        assert!(data.contains("TOKEN=[secret:TOKEN]\n"), "{data}");
        assert!(data.contains("GIT_AUTHOR_NAME=bot\n") && data.contains("FROM_SPEC=1\n"));
        let (_, ev) = events(&client, id, "echo sk_live_abcdef123 supersecretline").await;
        assert_eq!(stdout(&ev), "[secret:TOKEN] supersecretline\n");
        let (_, ev) = events(&client, id, "echo A=supersecretline").await;
        assert_eq!(stdout(&ev), "[secret:app-env]\n");
        use std::os::unix::fs::PermissionsExt;
        let env = workspace.join(".env");
        assert_eq!(std::fs::read_to_string(&env).unwrap(), "A=supersecretline");
        assert_eq!(
            std::fs::metadata(&env).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(
            *source.secrets.lock().unwrap(),
            1,
            "once per boot, not per command"
        );

        // Git credentials from inside the machine, kept until near expiry.
        let m = h.manager.get(id).unwrap();
        let req = GitCredentialRequest {
            protocol: "https".into(),
            host: "github.com".into(),
            path: Some("acme/api.git".into()),
        };
        for _ in 0..2 {
            let HostReply::GitCredential(c) =
                ask(&m, &HostRequest::GitCredential(req.clone())).await
            else {
                panic!()
            };
            assert_eq!(c.password, "ghs_minted");
        }
        assert_eq!(*source.credentials.lock().unwrap(), 1);
        ask(&m, &HostRequest::GitReject(req.clone())).await;
        ask(&m, &HostRequest::GitCredential(req)).await;
        assert_eq!(*source.credentials.lock().unwrap(), 2);

        // A saved value is scrubbed from then on.
        let reply = ask(
            &m,
            &HostRequest::SaveSecret(SaveSecret {
                name: "NEW_KEY".into(),
                value: "rk_live_newvalue".into(),
                kind: "api-credential".into(),
                host: None,
                bind: true,
                replace: false,
                command: None,
            }),
        )
        .await;
        assert!(matches!(reply, HostReply::Saved(s) if s.pending_approval));
        let (_, ev) = events(&client, id, "echo rk_live_newvalue").await;
        assert_eq!(stdout(&ev), "[secret:NEW_KEY]\n");

        // Terminals are scrubbed too (the stand-in echoes in upper case).
        ask(
            &m,
            &HostRequest::SaveSecret(SaveSecret {
                name: "UPPER".into(),
                value: "TOPSECRETVALUE".into(),
                kind: "password".into(),
                host: None,
                bind: false,
                replace: false,
                command: None,
            }),
        )
        .await;
        let req = hyper::Request::builder()
            .method(Method::GET)
            .uri(format!("/v1/machines/{id}/terminal"))
            .header(header::HOST, "anastro")
            .header(header::CONNECTION, "upgrade")
            .header(header::UPGRADE, "anastro-terminal")
            .body(http_body_util::Full::new(Bytes::new()))
            .unwrap();
        let resp = client.send_streaming(req).await.unwrap();
        let mut io = TokioIo::new(hyper::upgrade::on(resp).await.unwrap());
        io.write_all(b"echo topsecretvalue\r").await.unwrap();
        // The fake guest prints the terminal's environment, then echoes.
        let want = "ECHO [secret:UPPER]\r";
        let mut got = String::new();
        while !got.contains(want) {
            let mut buf = [0u8; 256];
            let n = tokio::time::timeout(std::time::Duration::from_secs(5), io.read(&mut buf))
                .await
                .expect("terminal output")
                .unwrap();
            assert!(n > 0, "terminal closed: {got:?}");
            got.push_str(&String::from_utf8_lossy(&buf[..n]));
        }
        assert!(!got.contains("topsecretvalue"), "{got:?}");
        drop(io);

        // Stopped: the values and file secrets go.
        let stop = [desired(id, 2, DesiredState::Stopped, spec("box"))];
        until(&h.manager, &stop, |s| s[0].state == ObservedState::Stopped).await;
        delivery.release_stopped(&h.manager);
        assert!(!env.exists());
    }

    #[tokio::test]
    async fn git_writes_are_checked_by_the_host_and_do_not_forward_guest_credentials() {
        let h = host().await;
        let id = Uuid::new_v4();
        let source = Arc::new(FakeSource::default());
        let workspace = h.manager.settings().workspaces.join(id.to_string());
        std::fs::create_dir_all(&workspace).unwrap();
        std::fs::write(
            workspace.join(".dwfs.toml"),
            "format = 1\n[[secret]]\nname = \"app-env\"\npath = \".env\"\n",
        )
        .unwrap();
        let delivery =
            crate::secrets::Delivery::new(source.clone(), h.manager.settings().workspaces.clone());
        h.manager.set_secrets(delivery.clone());
        let run = [desired(id, 1, DesiredState::Running, spec("box"))];
        until(&h.manager, &run, |s| s[0].state == ObservedState::Running).await;
        let m = h.manager.get(id).unwrap();
        let packet = |branch: &str| {
            let command = format!(
                "{} {} refs/heads/{branch}\0report-status",
                "a".repeat(40),
                "b".repeat(40)
            );
            format!("{:04x}{command}0000PACK", command.len() + 4)
        };
        for (branch, want) in [
            ("main", StatusCode::FORBIDDEN),
            ("anastro/task", StatusCode::OK),
        ] {
            let request = hyper::Request::builder()
                .method(Method::POST)
                .uri("/v1/git/acme/api.git/git-receive-pack")
                .header(header::AUTHORIZATION, "Bearer guest-secret")
                .header("x-api-key", "guest-secret")
                .body(http_body_util::Full::new(Bytes::from(packet(branch))))
                .unwrap();
            let response = crate::gateway::forward(&delivery, &m, request).await;
            assert_eq!(response.status(), want);
        }
        let seen = source.gateway.lock().unwrap();
        assert_eq!(
            seen.len(),
            1,
            "default-branch push never reached the broker"
        );
        assert_eq!(
            seen[0],
            (
                format!("/v1/agent/machines/{id}/git/acme/api.git/git-receive-pack"),
                String::new()
            )
        );
    }

    #[tokio::test]
    async fn github_api_requests_go_to_apids_proxy_without_the_guests_authorization() {
        let h = host().await;
        let id = Uuid::new_v4();
        let source = Arc::new(FakeSource::default());
        let delivery =
            crate::secrets::Delivery::new(source.clone(), h.manager.settings().workspaces.clone());
        h.manager.set_secrets(delivery.clone());
        let run = [desired(id, 1, DesiredState::Running, spec("box"))];
        until(&h.manager, &run, |s| s[0].state == ObservedState::Running).await;
        let m = h.manager.get(id).unwrap();
        let request = hyper::Request::builder()
            .method(Method::POST)
            .uri("/repos/acme/api/issues?x=1")
            .header(header::HOST, "api.github.com")
            .header(header::AUTHORIZATION, "token acme/api")
            .body(http_body_util::Full::new(Bytes::from("{}")))
            .unwrap();
        let response = crate::gateway::forward(&delivery, &m, request).await;
        assert_eq!(response.status(), StatusCode::OK);
        let seen = source.gateway.lock().unwrap();
        assert_eq!(
            seen.as_slice(),
            [(
                format!("/v1/agent/machines/{id}/github/repos/acme/api/issues?x=1"),
                String::new()
            )]
        );
    }

    #[tokio::test]
    async fn machine_tokens_reach_commands_and_the_gateway_only() {
        let h = host().await;
        let id = Uuid::new_v4();
        let source = Arc::new(FakeSource::default());
        let workspace = h.manager.settings().workspaces.join(id.to_string());
        std::fs::create_dir_all(&workspace).unwrap();
        std::fs::write(
            workspace.join(".dwfs.toml"),
            "format = 1\n[[secret]]\nname = \"app-env\"\npath = \".env\"\n",
        )
        .unwrap();
        let delivery =
            crate::secrets::Delivery::new(source.clone(), h.manager.settings().workspaces.clone());
        h.manager.set_secrets(delivery.clone());
        tokio::spawn(crate::secrets::serve_host_ports(
            h.manager.clone(),
            delivery.clone(),
            None,
        ));
        let (client, _ep, _router) = serve(h.manager.clone()).await;
        let run = [desired(id, 1, DesiredState::Running, spec("box"))];
        until(&h.manager, &run, |s| s[0].state == ObservedState::Running).await;
        let m = h.manager.get(id).unwrap();

        // Off for the project: no token, and the gateway port only forwards.
        let (_, ev) = events(&client, id, "env").await;
        assert!(!stdout(&ev).contains("OPENAI"), "{}", stdout(&ev));
        let (status, _) = from_machine(&m, Method::GET, "/v1/inference/models", &[]).await;
        assert_eq!(status, StatusCode::OK, "apid decides");
        assert_eq!(source.gateway.lock().unwrap()[0].1, "", "with no token");

        // On, at the next boot: in every command's environment, scrubbed.
        source
            .tokens_on
            .store(true, std::sync::atomic::Ordering::SeqCst);
        let restart = [desired(id, 2, DesiredState::Stopped, spec("box"))];
        until(&h.manager, &restart, |s| {
            s[0].state == ObservedState::Stopped
        })
        .await;
        let run = [desired(id, 3, DesiredState::Running, spec("box"))];
        until(&h.manager, &run, |s| s[0].state == ObservedState::Running).await;
        let m = h.manager.get(id).unwrap();
        let (_, ev) = events(&client, id, "env").await;
        let out = stdout(&ev);
        for line in [
            "OPENAI_BASE_URL=http://127.0.0.1:7446/v1/inference\n",
            "OPENAI_API_KEY=[secret:machine-token]\n",
            "ANTHROPIC_BASE_URL=http://127.0.0.1:7446/v1/inference/anthropic\n",
            "ANTHROPIC_API_KEY=[secret:machine-token]\n",
        ] {
            assert!(out.contains(line), "{line}: {out}");
        }
        let (_, ev) = events(&client, id, "echo agw1.machine-token-1").await;
        assert_eq!(stdout(&ev), "[secret:machine-token]\n");
        assert_eq!(*source.tokens.lock().unwrap(), 1, "once per boot");

        // The gateway's endpoints, with the token as a bearer whichever way
        // the caller sent it; nothing else.
        for auth in [
            ("authorization", "Bearer agw1.machine-token-1"),
            ("x-api-key", "agw1.machine-token-1"),
        ] {
            let (status, body) =
                from_machine(&m, Method::GET, "/v1/inference/models", &[auth]).await;
            assert_eq!(
                (status, body.as_str()),
                (StatusCode::OK, "from the gateway")
            );
        }
        let seen = source.gateway.lock().unwrap().clone();
        assert_eq!(
            seen[1],
            (
                format!("/v1/agent/machines/{id}/inference/models"),
                "Bearer agw1.machine-token-1".into()
            )
        );
        assert_eq!(seen[2], seen[1]);
        for (method, path) in [
            (Method::GET, "/v1/projects"),
            (Method::POST, "/v1/inference/tokens"),
            (Method::GET, "/v1/inference/accounts"),
            (Method::GET, "/v1/inference/../projects"),
            (Method::GET, "/v1/agent/heartbeat"),
        ] {
            let (status, _) = from_machine(&m, method, path, &[]).await;
            assert_eq!(status, StatusCode::NOT_FOUND, "{path}");
        }
        assert_eq!(
            source.gateway.lock().unwrap().len(),
            3,
            "none of those passed"
        );

        // Refused (revoked): a new token, and the request again with it; an
        // older token of this boot gets the current one swapped in.
        *source.refused.lock().unwrap() = Some("agw1.machine-token-1".into());
        let old = ("authorization", "Bearer agw1.machine-token-1");
        let (status, _) = from_machine(&m, Method::GET, "/v1/inference/models", &[old]).await;
        assert_eq!(status, StatusCode::OK);
        let seen = source.gateway.lock().unwrap().clone();
        assert_eq!(seen[3].1, "Bearer agw1.machine-token-1");
        assert_eq!(seen[4].1, "Bearer agw1.machine-token-2");
        from_machine(&m, Method::GET, "/v1/inference/models", &[old]).await;
        assert_eq!(
            source.gateway.lock().unwrap()[5].1,
            "Bearer agw1.machine-token-2"
        );
        let (_, ev) = events(
            &client,
            id,
            "echo agw1.machine-token-2 agw1.machine-token-1",
        )
        .await;
        assert_eq!(
            stdout(&ev),
            "[secret:machine-token] [secret:machine-token]\n",
            "old and new scrubbed"
        );
        // Someone else's token passes as it is, for apid to refuse.
        let other = ("authorization", "Bearer agw1.someone-else");
        from_machine(&m, Method::GET, "/v1/inference/models", &[other]).await;
        assert_eq!(
            source.gateway.lock().unwrap()[6].1,
            "Bearer agw1.someone-else"
        );
    }
}
