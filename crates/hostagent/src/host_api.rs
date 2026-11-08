//! `anastro/host/1` (§5.2): what `apid` asks of a machine on this host. It
//! dials through `machined`'s endpoint, so only the endpoints the last
//! heartbeat named as trusted get this far (the endpoint refuses the rest
//! right after the handshake). Each request opens its own connection to the
//! guest agent.
//!
//! - `POST /v1/machines/{id}/exec`: an [`ExecRequest`]; the response streams
//!   newline-delimited [`ExecEvent`]s, ending with `exit` (or `error`, if the
//!   guest went away first). The machine's `MachineSpec.env` is merged
//!   under the request's.
//! - `POST /v1/machines/{id}/signal`: a [`SignalRequest`] for every exec
//!   running in the machine; `204`.
//! - `GET /v1/machines/{id}/terminal?rows=&cols=` with `Upgrade: <any>`:
//!   `101`, then the terminal's raw bytes both ways (window sizes in band,
//!   as [`anastro_agent_proto::guest::GuestRequest::Terminal`] says).
//! - `POST /v1/machines/{id}/checkpoint`: a [`CheckpointRequest`]; the
//!   guest flushes, then `dwfsd` seals and commits the workspace (§13.7),
//!   answering [`Checkpointed`]. 409 for a machine without a workspace or
//!   mount, or whose lease is fenced.
//!
//! Errors are `application/problem+json`: 404 for a machine this host
//! doesn't have, 409 for one that isn't running, 502 when its guest agent
//! doesn't answer.

use std::convert::Infallible;
use std::sync::Arc;

use anastro_agent_proto::dwfsd::CheckpointMount;
use anastro_agent_proto::guest::{GuestEvent, GuestRequest};
use anastro_agent_proto::{
    CheckpointRequest, Checkpointed, ExecEvent, ExecRequest, ObservedState, SignalRequest,
};
use axum::body::Body;
use axum::extract::{Path, Query, Request, State};
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use bytes::Bytes;
use hyper_util::rt::TokioIo;
use serde::Deserialize;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::sync::mpsc;
use uuid::Uuid;

use crate::guest;
use crate::vm::{Machine, Manager};

pub fn router(manager: Arc<Manager>) -> Router {
    Router::new()
        .route("/v1/machines/{id}/exec", post(exec))
        .route("/v1/machines/{id}/signal", post(signal))
        .route("/v1/machines/{id}/terminal", get(terminal))
        .route("/v1/machines/{id}/checkpoint", post(checkpoint))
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

async fn exec(
    State(manager): State<Arc<Manager>>,
    Path(id): Path<Uuid>,
    Json(mut req): Json<ExecRequest>,
) -> Result<Response, Problem> {
    let m = running(&manager, id)?;
    let mut env = m.env();
    env.append(&mut req.env);
    req.env = env;
    let stream = guest::connect(&m.vsock()).await.map_err(unreachable)?;
    let (mut rd, mut wr) = stream.into_split();
    guest::send(&mut wr, &GuestRequest::Exec(req))
        .await
        .map_err(unreachable)?;
    m.touch();
    let (guard, mut signals) = m.exec_started();
    let (tx, rx) = mpsc::channel::<Bytes>(64);
    tokio::spawn(async move {
        let _guard = guard;
        // Whoever asked may go away; the command runs to its end regardless.
        let mut listening = true;
        loop {
            let event = tokio::select! {
                Some(signal) = signals.recv() => {
                    if let Err(e) = guest::send(&mut wr, &GuestRequest::Signal { signal }).await {
                        tracing::warn!(machine = %m.id, error = format!("{e:#}"), "signalling an exec");
                    }
                    continue;
                }
                event = guest::recv::<_, GuestEvent>(&mut rd) => event,
            };
            m.touch();
            let (event, last) = match event {
                Ok(Some(GuestEvent::Exec(e))) => {
                    let exit = matches!(e, ExecEvent::Exit { .. });
                    (e, exit)
                }
                Ok(Some(GuestEvent::Error { message })) => (ExecEvent::Error { message }, false),
                Ok(Some(GuestEvent::Done) | None) => (
                    ExecEvent::Error {
                        message: "the guest agent ended the command without an exit status".into(),
                    },
                    true,
                ),
                Ok(Some(other)) => (
                    ExecEvent::Error {
                        message: format!("unexpected from the guest agent: {other:?}"),
                    },
                    false,
                ),
                Err(e) => (
                    ExecEvent::Error {
                        message: format!("guest agent: {e:#}"),
                    },
                    true,
                ),
            };
            if listening {
                let mut line = serde_json::to_vec(&event).expect("serializes");
                line.push(b'\n');
                listening = tx.send(line.into()).await.is_ok();
            }
            if last {
                break;
            }
        }
    });
    let body = futures::stream::unfold(rx, |mut rx| async move {
        rx.recv().await.map(|b| (Ok::<_, Infallible>(b), rx))
    });
    Ok((
        [(header::CONTENT_TYPE, "application/x-ndjson")],
        Body::from_stream(body),
    )
        .into_response())
}

async fn signal(
    State(manager): State<Arc<Manager>>,
    Path(id): Path<Uuid>,
    Json(req): Json<SignalRequest>,
) -> Result<StatusCode, Problem> {
    let m = machine(&manager, id)?;
    let n = m.signal(req.signal);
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
        .dwfsd()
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

#[derive(Debug, Deserialize)]
struct Size {
    rows: Option<u16>,
    cols: Option<u16>,
}

async fn terminal(
    State(manager): State<Arc<Manager>>,
    Path(id): Path<Uuid>,
    Query(size): Query<Size>,
    req: Request,
) -> Result<Response, Problem> {
    let protocol = req
        .headers()
        .get(header::UPGRADE)
        .cloned()
        .ok_or_else(|| Problem(StatusCode::BAD_REQUEST, "a terminal needs Upgrade".into()))?;
    let m = running(&manager, id)?;
    let mut stream = guest::connect(&m.vsock()).await.map_err(unreachable)?;
    let open = GuestRequest::Terminal {
        rows: size.rows.unwrap_or(24),
        cols: size.cols.unwrap_or(80),
    };
    guest::send(&mut stream, &open).await.map_err(unreachable)?;
    m.touch();
    let upgrade = hyper::upgrade::on(req);
    tokio::spawn(async move {
        match upgrade.await {
            Ok(conn) => {
                let (client_rd, client_wr) = tokio::io::split(TokioIo::new(conn));
                let (guest_rd, guest_wr) = stream.into_split();
                tokio::select! {
                    _ = pump(client_rd, guest_wr, &m) => {}
                    _ = pump(guest_rd, client_wr, &m) => {}
                }
            }
            Err(e) => tracing::warn!(machine = %m.id, error = %e, "terminal upgrade"),
        }
    });
    Ok(Response::builder()
        .status(StatusCode::SWITCHING_PROTOCOLS)
        .header(header::CONNECTION, "upgrade")
        .header(header::UPGRADE, protocol)
        .body(Body::empty())
        .expect("response"))
}

/// Copy until either side closes, counting every chunk as activity.
async fn pump(mut from: impl AsyncRead + Unpin, mut to: impl AsyncWrite + Unpin, m: &Machine) {
    let mut buf = vec![0u8; 16 << 10];
    loop {
        let n = match from.read(&mut buf).await {
            Ok(0) | Err(_) => return,
            Ok(n) => n,
        };
        m.touch();
        if to.write_all(&buf[..n]).await.is_err() || to.flush().await.is_err() {
            return;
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
    }
}
