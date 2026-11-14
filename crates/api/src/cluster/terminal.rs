//! Terminals (§15.3): a WebSocket on `apid`, bridged to the host agent's
//! terminal on `anastro/host/1`, so it reaches the machine by its ID wherever
//! it runs.
//!
//! Binary (or text) messages from the client are keystrokes; a text message
//! `{"type":"resize","rows":R,"cols":C}` resizes the PTY. Everything the
//! terminal prints comes back as binary messages. When the shell exits, the
//! socket closes with code 1000 and the reason `exited`; any other close
//! means the terminal was lost, not ended.
//!
//! The shell is a session the guest keeps (§9.6): when the machine live-moves,
//! the old host's stream ends saying how far it got, and the bridge attaches
//! to the session on the new host from there, the WebSocket staying open.
//! Keystrokes meanwhile wait for it.
//!
//! A machine attached to a thread is checkpointed while the session is open
//! too: once it has had input and then goes quiet (no input or output) for
//! `terminal_quiet`, at least every ten of those while it stays busy, and when
//! it ends. What each checkpoint found changed is recorded in the thread's
//! log (§14.5, [`super::activity`]), so a long session's changes reach the
//! agent and rollbacks as they happen rather than when it closes.

use anastro_agent_proto::terminal::{Decoder, Frame};
use anastro_api_types::Problem;
use axum::Extension;
use axum::extract::ws::{CloseFrame, Message, WebSocket, WebSocketUpgrade, close_code};
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::Response;
use serde::Deserialize;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::time::Instant;
use utoipa::IntoParams;
use utoipa::openapi::extensions::Extensions;
use utoipa_axum::{router::OpenApiRouter, routes};
use uuid::Uuid;

use super::activity::{self, Action, Change};
use super::db as database;
use super::exec::{Host, moved_to};
use super::machines::machine_for;
use crate::auth::live::LiveAuthorization;
use crate::auth::{Principal, Resource};
use crate::{ApiError, AppState};

const PATH: &str = "/v1/machines/{id}/terminal";

/// Keystrokes held while the terminal moves; past this, the oldest go.
const HELD: usize = 64 << 10;

/// `terminal_quiet`'s default.
const QUIET: Duration = Duration::from_secs(30);

pub fn router() -> OpenApiRouter<AppState> {
    let mut router = OpenApiRouter::new().routes(routes!(terminal));
    // On the path, not the operation: one extension per map keeps the
    // generated document stable.
    if let Some(item) = router.get_openapi_mut().paths.paths.get_mut(PATH) {
        item.extensions = Some(Extensions::from_iter([(
            "x-websocket",
            serde_json::json!({
                "client": {
                    "binary": "keystrokes",
                    "text": { "type": "resize", "rows": "integer", "cols": "integer" },
                },
                "server": {
                    "binary": "terminal output",
                    "close": { "code": 1000, "reason": "exited" },
                },
            }),
        )]));
    }
    router
}

#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct TerminalQuery {
    /// Default 24.
    rows: Option<u16>,
    /// Default 80.
    cols: Option<u16>,
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Control {
    Resize { rows: u16, cols: u16 },
}

/// A login shell in the machine, over a WebSocket. Counts as activity.
#[utoipa::path(
    get,
    path = "/v1/machines/{id}/terminal",
    tag = "machines",
    operation_id = "machine_terminal",
    extensions(
        ("x-roles" = json!(["project:editor"])),
        ("x-resource" = json!({ "kind": "machine", "path": "id" })),
    ),
    params(("id" = Uuid, Path), TerminalQuery),
    responses(
        (status = 101, description = "Switching to the WebSocket"),
        (status = 404, body = Problem),
        (status = 409, description = "The machine isn't running", body = Problem),
        (status = 503, body = Problem),
    )
)]
async fn terminal(
    State(app): State<AppState>,
    Extension(principal): Extension<Principal>,
    Extension(resource): Extension<Resource>,
    Path(id): Path<Uuid>,
    Query(q): Query<TerminalQuery>,
    ws: WebSocketUpgrade,
) -> Result<Response, ApiError> {
    let db = database(&app)?;
    let m = machine_for(db, &principal, id).await?;
    if m.host_id.is_none() || m.state != "running" {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "the machine isn't running",
        ));
    }
    let host = Host::of(&app, &m).await?;
    let size = (q.rows.unwrap_or(24), q.cols.unwrap_or(80));
    let session = Uuid::new_v4().to_string();
    let path = format!(
        "/v1/machines/{id}/terminal?rows={}&cols={}&session={session}",
        size.0, size.1
    );
    let (remote, framed) = match host.terminal(&path).await {
        Ok(Ok(opened)) => opened,
        Ok(Err(status)) => {
            return Err(unavailable(&format!(
                "opening the terminal: the host answered {status}"
            )));
        }
        Err(e) => return Err(unavailable(&format!("opening the terminal: {e:#}"))),
    };
    anastro_db::machines::touch(db, id).await?;
    let quiet = app.terminal_quiet.unwrap_or(QUIET);
    let authorization = LiveAuthorization::new(&app, &principal, resource);
    let bridge = Bridge {
        app,
        authorization,
        principal,
        quiet,
        pending: None,
        last_io: Instant::now(),
        machine: id,
        host,
        session,
        size,
        framed,
    };
    Ok(ws.on_upgrade(move |socket| bridge.run(socket, remote)))
}

fn unavailable(detail: &str) -> ApiError {
    ApiError::new(StatusCode::SERVICE_UNAVAILABLE, detail)
}

struct Bridge {
    app: AppState,
    authorization: LiveAuthorization,
    principal: Principal,
    /// How long it goes quiet before a checkpoint.
    quiet: Duration,
    /// Since when there's been input the last checkpoint doesn't hold.
    pending: Option<Instant>,
    /// The last input or output.
    last_io: Instant,
    machine: Uuid,
    host: Host,
    session: String,
    size: (u16, u16),
    /// The host's output comes in frames (a host agent from before
    /// sessions sends it raw, and can't resume it).
    framed: bool,
}

/// How a host's stream ended.
enum Ended {
    /// The client went, or the stream broke.
    Done,
    /// The host ended it: the shell exited.
    Exited,
    /// The opening credential or current machine access was revoked.
    Revoked,
    /// The machine moved: go on from this offset on its new host.
    Moved(u64),
}

impl Bridge {
    async fn run(mut self, mut socket: WebSocket, mut remote: anastro_iroh_transport::Upgraded) {
        let mut held = Vec::new();
        let mut revoked = false;
        loop {
            let ended = self.relay(&mut socket, &mut remote, &mut held).await;
            remote.shutdown().await.ok();
            if let Ended::Exited = ended {
                let exited = CloseFrame {
                    code: close_code::NORMAL,
                    reason: "exited".into(),
                };
                socket.send(Message::Close(Some(exited))).await.ok();
                self.ended().await;
                return;
            }
            if let Ended::Revoked = ended {
                revoked = true;
                break;
            }
            let Ended::Moved(offset) = ended else { break };
            let authorization = self.authorization.clone();
            let resumed = tokio::select! {
                remote = self.resume(offset) => Some(remote),
                () = authorization.cancelled("project:editor") => None,
            };
            let Some(resumed) = resumed else {
                revoked = true;
                break;
            };
            match resumed {
                Ok(r) => remote = r,
                Err(why) => {
                    tracing::warn!(machine = %self.machine, error = why, "a terminal lost in a move");
                    let notice = format!(
                        "\r\n[anastro: the terminal was lost as the machine moved: {why}]\r\n"
                    );
                    socket
                        .send(Message::Binary(notice.into_bytes().into()))
                        .await
                        .ok();
                    break;
                }
            }
        }
        let close = revoked.then(|| CloseFrame {
            code: close_code::POLICY,
            reason: "terminal authorization changed".into(),
        });
        socket.send(Message::Close(close)).await.ok();
        self.ended().await;
    }

    /// The session is over: checkpoint a thread's machine and tell the
    /// thread if the session changed its files.
    async fn ended(&self) {
        if self.pending.is_some() {
            checkpoint(self.app.clone(), self.principal.clone(), self.machine).await;
        }
    }

    /// When the input since the last checkpoint should be checkpointed: once
    /// the terminal goes quiet, or ten quiet periods after it began.
    fn due(&self) -> Option<Instant> {
        let since = self.pending?;
        Some((self.last_io + self.quiet).min(since + self.quiet * 10))
    }

    /// Both ways until either side ends.
    async fn relay(
        &mut self,
        socket: &mut WebSocket,
        remote: &mut anastro_iroh_transport::Upgraded,
        held: &mut Vec<u8>,
    ) -> Ended {
        let (mut from_host, mut to_host) = tokio::io::split(remote);
        if !held.is_empty() {
            if !self.authorization.authorized("project:editor").await {
                return Ended::Revoked;
            }
            if to_host.write_all(held).await.is_ok() {
                held.clear();
            }
        }
        let mut authorization = self.authorization.interval();
        let mut frames = Decoder::default();
        let mut buf = vec![0u8; 16 << 10];
        loop {
            let due = self.due();
            tokio::select! {
                _ = authorization.tick() => {
                    if !self.authorization.authorized("project:editor").await {
                        return Ended::Revoked;
                    }
                }
                () = async {
                    match due {
                        Some(at) => tokio::time::sleep_until(at).await,
                        None => std::future::pending().await,
                    }
                } => {
                    // In the background: keystrokes go on meanwhile.
                    self.pending = None;
                    let (app, principal) = (self.app.clone(), self.principal.clone());
                    tokio::spawn(checkpoint(app, principal, self.machine));
                }
                msg = socket.recv() => {
                    let bytes = match msg {
                        Some(Ok(Message::Binary(b))) => b.to_vec(),
                        Some(Ok(Message::Text(t))) => match serde_json::from_str::<Control>(&t) {
                            // The guest agent takes window sizes in its byte stream.
                            Ok(Control::Resize { rows, cols }) => {
                                self.size = (rows, cols);
                                format!("\x1b[8;{rows};{cols}t").into_bytes()
                            }
                            Err(_) => t.as_bytes().to_vec(),
                        },
                        Some(Ok(Message::Ping(_) | Message::Pong(_))) => continue,
                        Some(Ok(Message::Close(_)) | Err(_)) | None => return Ended::Done,
                    };
                    // Never forward terminal input using authority cached at
                    // the WebSocket upgrade.
                    if !self.authorization.authorized("project:editor").await {
                        return Ended::Revoked;
                    }
                    self.last_io = Instant::now();
                    self.pending.get_or_insert(self.last_io);
                    if to_host.write_all(&bytes).await.is_err() {
                        // Kept for the next host, if the machine is moving.
                        held.extend_from_slice(&bytes);
                        let over = held.len().saturating_sub(HELD);
                        held.drain(..over);
                    }
                }
                n = from_host.read(&mut buf) => {
                    let n = match n {
                        Ok(0) => return Ended::Exited,
                        Err(_) => return Ended::Done,
                        Ok(n) => n,
                    };
                    self.last_io = Instant::now();
                    if !self.framed {
                        if socket.send(Message::Binary(buf[..n].to_vec().into())).await.is_err() {
                            return Ended::Done;
                        }
                        continue;
                    }
                    frames.push(&buf[..n]);
                    loop {
                        match frames.next_frame() {
                            Ok(Some(Frame::Data(data))) => {
                                if socket.send(Message::Binary(data.into())).await.is_err() {
                                    return Ended::Done;
                                }
                            }
                            Ok(Some(Frame::Moved(offset))) => return Ended::Moved(offset),
                            Ok(None) => break,
                            Err(e) => {
                                tracing::warn!(machine = %self.machine, error = e, "a host's terminal stream");
                                return Ended::Done;
                            }
                        }
                    }
                }
            }
        }
    }

    /// The session again on the machine's new host, from `offset`.
    async fn resume(&mut self, offset: u64) -> Result<anastro_iroh_transport::Upgraded, String> {
        tracing::info!(machine = %self.machine, from = %self.host.id, offset, "the machine moved: resuming its terminal");
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(120);
        let path = format!(
            "/v1/machines/{}/terminal?rows={}&cols={}&session={}&offset={offset}",
            self.machine, self.size.0, self.size.1, self.session
        );
        loop {
            let host = moved_to(&self.app, self.machine, self.host.id).await?;
            let why = match host.terminal(&path).await {
                Ok(Ok((remote, framed))) => {
                    self.host = host;
                    self.framed = framed;
                    return Ok(remote);
                }
                Ok(Err(StatusCode::GONE)) => return Err("the guest no longer has it".into()),
                Ok(Err(status)) => format!("the new host answered {status}"),
                Err(e) => format!("reaching the new host: {e:#}"),
            };
            if tokio::time::Instant::now() > deadline {
                return Err(why);
            }
            tokio::time::sleep(std::time::Duration::from_millis(250)).await;
        }
    }
}

/// Checkpoint a thread's machine after terminal input and tell the thread if
/// its files changed. A machine that isn't a running thread's is left alone.
async fn checkpoint(app: AppState, principal: Principal, machine: Uuid) {
    let Some(db) = app.db.as_ref() else {
        return;
    };
    let m = match anastro_db::machines::get(db, machine).await {
        Ok(Some(m)) => m,
        _ => return,
    };
    let Some(thread) = m.thread_id else { return };
    if m.workspace_id.is_none() || m.state != "running" || m.desired_state != "running" {
        return;
    }
    let checkpointed = match Host::current(&app, machine).await {
        Ok(host) => host.checkpoint(machine, None).await,
        Err(e) => Err(e),
    };
    match checkpointed {
        Ok(c) => {
            if let Some(change) = Change::of(&c) {
                let terminal = Action::Terminal;
                activity::record(&app, &principal, &m, thread, terminal, Some(change)).await;
            }
        }
        Err(e) => tracing::warn!(%machine, error = %e, "checkpointing after terminal input"),
    }
}
