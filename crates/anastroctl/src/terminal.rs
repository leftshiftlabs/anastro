//! `anastroctl machine shell`: a login shell in a machine (§15.3), over the
//! WebSocket `apid` bridges to the machine's host agent.
//!
//! On a TTY it runs raw and follows the window's size. Otherwise stdin goes
//! in as it is, and the output comes out until the shell exits, so scripts
//! (and the KVM end-to-end test) can drive it.

use std::io::{IsTerminal, Read, Write};
use std::process::ExitCode;

use anastro_iroh_transport::{API_ALPN, Method, build, header, upgraded};
use anyhow::{Context as _, bail};
use futures::{SinkExt, StreamExt};
use http_body_util::BodyExt;
use rustix::termios::{OptionalActions, Termios, tcgetattr, tcsetattr};
use tokio::sync::mpsc;
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::protocol::Role;

use crate::machines;
use crate::remote::{self, Session};

pub async fn terminal(session: &Session, machine: &str) -> anyhow::Result<ExitCode> {
    let id = machines::resolve(session, machine).await?;
    let tty = std::io::stdin().is_terminal() && std::io::stdout().is_terminal();
    let (rows, cols) = if tty { window() } else { (24, 80) };
    let mut last = None;
    for node in session.nodes(&[])? {
        let client = match session.client(&node, API_ALPN).await {
            Ok(c) => c,
            Err(e) => {
                last = Some(e);
                continue;
            }
        };
        let mut key = [0u8; 16];
        getrandom::fill(&mut key).map_err(|e| anyhow::anyhow!("random: {e}"))?;
        let mut req = build(
            Method::GET,
            &format!("/v1/machines/{id}/terminal?rows={rows}&cols={cols}"),
            None,
        )?;
        let headers = req.headers_mut();
        let value = header::HeaderValue::from_static;
        headers.insert(header::CONNECTION, value("upgrade"));
        headers.insert(header::UPGRADE, value("websocket"));
        headers.insert(header::SEC_WEBSOCKET_VERSION, value("13"));
        headers.insert(
            header::SEC_WEBSOCKET_KEY,
            header::HeaderValue::from_str(&data_encoding::BASE64.encode(&key))?,
        );
        let resp = client.send_streaming(req).await?;
        if resp.status() != hyper::StatusCode::SWITCHING_PROTOCOLS {
            let status = resp.status().as_u16();
            let bytes = resp.into_body().collect().await?.to_bytes();
            bail!("{}: {}", node.name, remote::problem(status, &bytes));
        }
        let ws = WebSocketStream::from_raw_socket(upgraded(resp).await?, Role::Client, None).await;
        let _raw = tty.then(Raw::enter).transpose()?;
        run(ws, tty).await?;
        return Ok(ExitCode::SUCCESS);
    }
    Err(last.unwrap_or_else(|| anyhow::anyhow!("context has no nodes")))
}

async fn run<S>(mut ws: WebSocketStream<S>, tty: bool) -> anyhow::Result<()>
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    // A thread, not tokio's stdin: a read blocked on it would hold up the
    // runtime's shutdown once the shell has exited.
    let (tx, mut input) = mpsc::channel::<Vec<u8>>(16);
    std::thread::spawn(move || {
        let mut stdin = std::io::stdin();
        let mut buf = vec![0u8; 4096];
        while let Ok(n @ 1..) = stdin.read(&mut buf) {
            if tx.blocking_send(buf[..n].to_vec()).is_err() {
                break;
            }
        }
    });
    let mut resized =
        tokio::signal::unix::signal(tokio::signal::unix::SignalKind::window_change())?;
    let mut stdin_open = true;
    loop {
        tokio::select! {
            bytes = input.recv(), if stdin_open => match bytes {
                Some(b) => ws.send(Message::Binary(b.into())).await.context("sending keystrokes")?,
                // Piped input ran out: the shell carries on until it exits.
                None => stdin_open = false,
            },
            _ = resized.recv(), if tty => {
                let (rows, cols) = window();
                let msg = serde_json::json!({ "type": "resize", "rows": rows, "cols": cols });
                ws.send(Message::Text(msg.to_string().into())).await?;
            }
            msg = ws.next() => match msg {
                Some(Ok(Message::Binary(b))) => out(&b)?,
                Some(Ok(Message::Text(t))) => out(t.as_bytes())?,
                Some(Ok(Message::Close(_))) | None => return Ok(()),
                Some(Ok(_)) => {}
                Some(Err(e)) => return Err(e).context("the terminal"),
            },
        }
    }
}

fn out(bytes: &[u8]) -> std::io::Result<()> {
    let mut out = std::io::stdout();
    out.write_all(bytes)?;
    out.flush()
}

/// The terminal's rows and columns.
fn window() -> (u16, u16) {
    match rustix::termios::tcgetwinsize(std::io::stdout()) {
        Ok(w) if w.ws_row > 0 => (w.ws_row, w.ws_col),
        _ => (24, 80),
    }
}

/// The local TTY in raw mode, so keys go to the machine's shell as they are
/// typed; restored when dropped.
struct Raw(Termios);

impl Raw {
    fn enter() -> anyhow::Result<Self> {
        let stdin = std::io::stdin();
        let saved = tcgetattr(&stdin).context("reading the TTY's mode")?;
        let mut raw = saved.clone();
        raw.make_raw();
        tcsetattr(&stdin, OptionalActions::Now, &raw).context("making the TTY raw")?;
        Ok(Self(saved))
    }
}

impl Drop for Raw {
    fn drop(&mut self) {
        tcsetattr(std::io::stdin(), OptionalActions::Now, &self.0).ok();
    }
}
