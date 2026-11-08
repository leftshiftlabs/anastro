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
//!   its output is scrubbed of its secrets' values.
//! - `POST /v1/machines/{id}/signal`: a [`SignalRequest`] for every exec
//!   running in the machine; `204`.
//! - `GET /v1/machines/{id}/terminal?rows=&cols=` with `Upgrade: <any>`:
//!   `101`, then the terminal's raw bytes both ways (window sizes in band,
//!   as [`anastro_agent_proto::guest::GuestRequest::Terminal`] says).
//! - `POST /v1/machines/{id}/checkpoint`: a [`CheckpointRequest`]; the
//!   guest flushes, then `dwfsd` seals and commits the workspace (§13.7),
//!   answering [`Checkpointed`]. 409 for a machine without a workspace or
//!   mount, or whose lease is fenced.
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

use crate::vm::{Machine, Manager};
use crate::{guest, scrub};

pub fn router(manager: Arc<Manager>) -> Router {
    Router::new()
        .route("/v1/machines/{id}/exec", post(exec))
        .route("/v1/machines/{id}/signal", post(signal))
        .route("/v1/machines/{id}/terminal", get(terminal))
        .route("/v1/machines/{id}/checkpoint", post(checkpoint))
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

async fn exec(
    State(manager): State<Arc<Manager>>,
    Path(id): Path<Uuid>,
    Json(mut req): Json<ExecRequest>,
) -> Result<Response, Problem> {
    let m = running(&manager, id)?;
    // After its workspace's [[rebuild]] hooks (§13.5).
    drop(m.hooks.read().await);
    let session = match manager.secrets() {
        Some(d) => Some(d.session(&m).await),
        None => None,
    };
    let mut env = m.env();
    let patterns = match session {
        Some(s) => {
            env.extend(s.env);
            s.scrub
        }
        None => scrub::Shared::default(),
    };
    env.append(&mut req.env);
    req.env = env;
    let (mut stdout, mut stderr) = (
        scrub::Stream::new(patterns.clone()),
        scrub::Stream::new(patterns),
    );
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
            let mut events = Vec::new();
            match event {
                ExecEvent::Stdout { data } => events.push(ExecEvent::Stdout {
                    data: stdout.push(&data),
                }),
                ExecEvent::Stderr { data } => events.push(ExecEvent::Stderr {
                    data: stderr.push(&data),
                }),
                other => {
                    if last || matches!(other, ExecEvent::Exit { .. }) {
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
            for event in events {
                let empty = matches!(&event, ExecEvent::Stdout { data } | ExecEvent::Stderr { data } if data.is_empty());
                if listening && !empty {
                    let mut line = serde_json::to_vec(&event).expect("serializes");
                    line.push(b'\n');
                    listening = tx.send(line.into()).await.is_ok();
                }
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

fn dwfsd(manager: &Manager) -> Result<&crate::dwfsd::Dwfsd, Problem> {
    manager
        .dwfsd()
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
    let body = dwfsd(&manager)?.diff(&req).await.map_err(refused)?;
    tracing::info!(from = req.from, to = req.to, machine = ?req.machine, "diff");
    Ok(json(body))
}

async fn fs_read(
    State(manager): State<Arc<Manager>>,
    Json(req): Json<ReadRequest>,
) -> Result<Response, Problem> {
    Ok(json(dwfsd(&manager)?.read(&req).await.map_err(refused)?))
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
    let patterns = match manager.secrets() {
        Some(d) => d.session(&m).await.scrub,
        None => scrub::Shared::default(),
    };
    let mut stream = guest::connect(&m.vsock()).await.map_err(unreachable)?;
    let open = GuestRequest::Terminal {
        rows: size.rows.unwrap_or(24),
        cols: size.cols.unwrap_or(80),
        env: m.env(),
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
                    _ = pump(client_rd, guest_wr, &m, None) => {}
                    _ = pump(guest_rd, client_wr, &m, Some(patterns)) => {}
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

/// Copy until either side closes, counting every chunk as activity. What the
/// machine prints is scrubbed chunk by chunk (§19.6): with no holding back,
/// so typing stays live, a value split across two reads gets through.
async fn pump(
    mut from: impl AsyncRead + Unpin,
    mut to: impl AsyncWrite + Unpin,
    m: &Machine,
    scrub: Option<scrub::Shared>,
) {
    let mut buf = vec![0u8; 16 << 10];
    loop {
        let n = match from.read(&mut buf).await {
            Ok(0) | Err(_) => return,
            Ok(n) => n,
        };
        m.touch();
        let scrubbed = scrub.as_ref().and_then(|p| {
            let p = p.read().expect("patterns");
            (!p.is_empty()).then(|| p.scrub(&buf[..n]))
        });
        let out = scrubbed.as_deref().unwrap_or(&buf[..n]);
        if to.write_all(out).await.is_err() || to.flush().await.is_err() {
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
    }

    /// A stand-in for `apid`'s side of §19, counting what it's asked.
    #[derive(Default)]
    struct FakeSource {
        secrets: std::sync::Mutex<u32>,
        credentials: std::sync::Mutex<u32>,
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
                    env: [("GIT_AUTHOR_NAME".into(), "bot".into())].into(),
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
}
