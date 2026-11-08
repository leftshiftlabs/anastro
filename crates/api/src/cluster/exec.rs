//! Running things in machines (§14.3, §14.9, §14.10): `apid` looks up the
//! machine's host and proxies to its host agent's `anastro/host/1`.
//!
//! A bash call is recorded under its idempotency key before it runs, and its
//! result when it ends; a retry with the same key gets the record back and the
//! command never runs twice. A call whose host or connection goes away first
//! is recorded as interrupted, and isn't run again either.

use std::convert::Infallible;
use std::time::Duration;

use anastro_agent_proto::{ExecEvent, ExecRequest, SignalRequest};
use anastro_api_types::Problem;
use anastro_api_types::machines::{
    BashEvent, BashRequest, BashResult, MachineState, OutputStream, SignalMachine,
};
use anastro_db::Db;
use anastro_db::machines::{self as db, BashRun, Request, RunResult, StartRun};
use anastro_iroh_transport::{Method, send_over};
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::sse::{Event, Sse};
use axum::response::{IntoResponse, Response};
use axum::{Extension, Json};
use futures::Stream;
use http_body_util::BodyExt;
use tokio::sync::{mpsc, oneshot};
use utoipa_axum::{router::OpenApiRouter, routes};
use uuid::Uuid;

use super::access::ProjectRole;
use super::db as database;
use super::machines::{authorized, state};
use crate::auth::Principal;
use crate::{ApiError, AppState};

/// Longest a call waits for its machine to start (§15.4: "resuming …").
const START_WAIT: Duration = Duration::from_secs(180);
/// Longest a retry waits for the run it repeats to end.
const REPLAY_WAIT: Duration = Duration::from_secs(600);
const POLL: Duration = Duration::from_millis(250);

pub fn router() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(bash))
        .routes(routes!(signal_machine))
}

/// Run a command in a machine: `bash -lc <cmd>`. A stopped machine is resumed
/// first. With `Accept: text/event-stream` the output streams as it comes
/// (`output` events, then a `result`); otherwise the call returns the result
/// once the command ends. The command keeps running, and its result is
/// recorded, if the caller goes away.
#[utoipa::path(
    post,
    path = "/v1/machines/{id}/bash",
    tag = "machines",
    operation_id = "bash",
    extensions(("x-roles" = json!(["authenticated"]))),
    params(("id" = Uuid, Path)),
    request_body = BashRequest,
    responses(
        (status = 200, content(
            (BashResult = "application/json"),
            (BashEvent = "text/event-stream"),
        )),
        (status = 404, body = Problem),
        (status = 409, description = "The machine is destroyed or failed", body = Problem),
        (status = 503, description = "The machine didn't start, or its host can't be reached", body = Problem),
    )
)]
async fn bash(
    State(app): State<AppState>,
    Extension(principal): Extension<Principal>,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
    Json(req): Json<BashRequest>,
) -> Result<Response, ApiError> {
    let db = database(&app)?;
    authorized(
        db,
        &principal,
        id,
        ProjectRole::Editor,
        "run commands in it",
    )
    .await?;
    let stream = headers
        .get(header::ACCEPT)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.contains("text/event-stream"));
    let key = req
        .idempotency_key
        .clone()
        .unwrap_or_else(|| Uuid::new_v4().to_string());

    // A retry gets the record, whatever the machine does now.
    if let Some(run) = db::find_run(db, id, &key).await? {
        return replay(db, *run, stream).await;
    }
    let m = running(db, id, &principal).await?;
    let host = db::get_host(db, m.host_id.expect("running on a host"))
        .await?
        .ok_or_else(|| unavailable("the machine's host is gone"))?;
    let link = app
        .hosts
        .clone()
        .ok_or_else(|| unavailable("this apid can't reach host agents"))?;
    let run = match db::start_run(db, id, &key, &req.cmd, req.commit, Some(host.id)).await? {
        StartRun::Started(run) => run,
        StartRun::Existing(run) => return replay(db, *run, stream).await,
    };

    let addrs = host.inventory().map(|i| i.addrs).unwrap_or_default();
    let exec = ExecRequest {
        command: req.cmd,
        env: req.env,
        cwd: req.cwd,
        timeout_secs: req.timeout_secs,
    };
    let (events, rx) = mpsc::channel(64);
    let (done, result) = oneshot::channel();
    tokio::spawn({
        let db = db.clone();
        async move {
            let ended = proxy(&*link, &host.endpoint_id, &addrs, id, &exec, &events).await;
            let result = BashResult {
                run,
                exit_code: ended.exit_code,
                signal: ended.signal,
                output: ended.output.clone(),
                interrupted: !ended.exited,
                error: ended.error.clone(),
                replayed: false,
                fs_before: None,
                fs_after: None,
            };
            if let Err(e) = db::finish_run(&db, run, &ended).await {
                tracing::error!(error = %e, %run, "recording a bash run");
            }
            events.send(BashEvent::Result(result.clone())).await.ok();
            done.send(result).ok();
        }
    });
    if stream {
        Ok(sse(rx).into_response())
    } else {
        drop(rx);
        let result = result
            .await
            .map_err(|_| unavailable("the run ended without a result"))?;
        Ok(Json(result).into_response())
    }
}

fn unavailable(detail: &str) -> ApiError {
    ApiError::new(StatusCode::SERVICE_UNAVAILABLE, detail)
}

/// Wait until the machine runs, resuming it if it's stopped (§15.4).
async fn running(db: &Db, id: Uuid, principal: &Principal) -> Result<db::Machine, ApiError> {
    let deadline = tokio::time::Instant::now() + START_WAIT;
    let mut resumed = false;
    loop {
        let m = db::get(db, id)
            .await?
            .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "no such machine"))?;
        match state(&m.state) {
            MachineState::Running if m.desired_state == "running" && m.host_id.is_some() => {
                return Ok(m);
            }
            MachineState::Destroying | MachineState::Destroyed => {
                return Err(ApiError::new(
                    StatusCode::CONFLICT,
                    "the machine is destroyed",
                ));
            }
            MachineState::Failed if resumed => {
                return Err(ApiError::new(
                    StatusCode::CONFLICT,
                    format!(
                        "the machine failed: {}",
                        m.error.as_deref().unwrap_or("no reason given")
                    ),
                ));
            }
            _ if m.desired_state != "running" || state(&m.state) == MachineState::Failed => {
                if !resumed {
                    db::request(db, id, Request::Resume, &principal.subject()).await?;
                    resumed = true;
                    continue;
                }
            }
            _ => {}
        }
        if tokio::time::Instant::now() > deadline {
            return Err(unavailable(&format!(
                "the machine didn't start within {}s{}",
                START_WAIT.as_secs(),
                m.error.map(|e| format!(": {e}")).unwrap_or_default()
            )));
        }
        tokio::time::sleep(POLL).await;
    }
}

/// Run `exec` on the host and pass its output on, collecting it for the
/// record. Never retried: a broken connection is an interrupted run.
async fn proxy(
    link: &dyn crate::agent::HostLink,
    endpoint: &str,
    addrs: &[String],
    machine: Uuid,
    exec: &ExecRequest,
    events: &mpsc::Sender<BashEvent>,
) -> RunResult {
    let mut result = RunResult::default();
    let interrupted = |mut result: RunResult, why: String| {
        result.error = Some(why);
        result
    };
    let io = match link.open(endpoint, addrs).await {
        Ok(io) => io,
        Err(e) => return interrupted(result, format!("reaching the host: {e:#}")),
    };
    let req = match anastro_iroh_transport::build(
        Method::POST,
        &format!("/v1/machines/{machine}/exec"),
        Some(serde_json::to_vec(exec).expect("exec serializes")),
    ) {
        Ok(r) => r,
        Err(e) => return interrupted(result, e.to_string()),
    };
    let resp = match send_over(io, req).await {
        Ok(r) => r,
        Err(e) => return interrupted(result, format!("sending to the host: {e:#}")),
    };
    if !resp.status().is_success() {
        let status = resp.status();
        let body = resp
            .into_body()
            .collect()
            .await
            .map(|b| b.to_bytes())
            .unwrap_or_default();
        return interrupted(
            result,
            format!(
                "the host refused it: {status}: {}",
                String::from_utf8_lossy(&body).trim()
            ),
        );
    }
    let mut body = resp.into_body();
    let mut buf = Vec::new();
    loop {
        let frame = match body.frame().await {
            Some(Ok(frame)) => frame,
            Some(Err(e)) => return interrupted(result, format!("the host's stream broke: {e}")),
            None => return interrupted(result, "the host's stream ended early".into()),
        };
        let Ok(data) = frame.into_data() else {
            continue;
        };
        buf.extend_from_slice(&data);
        while let Some(nl) = buf.iter().position(|b| *b == b'\n') {
            let line: Vec<u8> = buf.drain(..=nl).collect();
            let line = &line[..line.len() - 1];
            if line.iter().all(u8::is_ascii_whitespace) {
                continue;
            }
            let event: ExecEvent = match serde_json::from_slice(line) {
                Ok(e) => e,
                Err(e) => {
                    tracing::warn!(error = %e, "malformed exec event from a host");
                    continue;
                }
            };
            let (stream, data) = match event {
                ExecEvent::Stdout { data } => (OutputStream::Stdout, data),
                ExecEvent::Stderr { data } => (OutputStream::Stderr, data),
                ExecEvent::Exit { code, signal } => {
                    result.exited = true;
                    result.exit_code = code;
                    result.signal = signal;
                    return result;
                }
                ExecEvent::Error { message } => return interrupted(result, message),
            };
            if result.output.len() < db::MAX_OUTPUT {
                result.output.push_str(&data);
            }
            // A caller that went away doesn't stop the command.
            events.send(BashEvent::Output { stream, data }).await.ok();
        }
    }
}

/// The recorded result of an earlier call with the same key, once it ends.
async fn replay(db: &Db, mut run: BashRun, stream: bool) -> Result<Response, ApiError> {
    let deadline = tokio::time::Instant::now() + REPLAY_WAIT;
    while run.status == "running" {
        if tokio::time::Instant::now() > deadline {
            return Err(unavailable("the earlier run with this key is still going"));
        }
        tokio::time::sleep(POLL).await;
        run = db::get_run(db, run.id)
            .await?
            .ok_or_else(|| unavailable("the run went away"))?;
    }
    let result = BashResult {
        run: run.id,
        exit_code: run.exit_code,
        signal: run.signal,
        interrupted: run.status == "interrupted",
        error: run.error,
        replayed: true,
        fs_before: None,
        fs_after: None,
        output: run.output,
    };
    if !stream {
        return Ok(Json(result).into_response());
    }
    let (tx, rx) = mpsc::channel(2);
    if !result.output.is_empty() {
        tx.send(BashEvent::Output {
            stream: OutputStream::Stdout,
            data: result.output.clone(),
        })
        .await
        .ok();
    }
    tx.send(BashEvent::Result(result)).await.ok();
    Ok(sse(rx).into_response())
}

fn sse(rx: mpsc::Receiver<BashEvent>) -> Sse<impl Stream<Item = Result<Event, Infallible>>> {
    let stream = futures::stream::unfold(rx, |mut rx| async move {
        let event = rx.recv().await?;
        let name = match event {
            BashEvent::Output { .. } => "output",
            BashEvent::Result(_) => "result",
        };
        let event = Event::default()
            .event(name)
            .json_data(&event)
            .expect("bash events serialize");
        Some((Ok(event), rx))
    });
    Sse::new(stream)
}

/// Send a signal to every process a running bash call in the machine started.
#[utoipa::path(
    post,
    path = "/v1/machines/{id}/signal",
    tag = "machines",
    operation_id = "signal_machine",
    extensions(("x-roles" = json!(["authenticated"]))),
    params(("id" = Uuid, Path)),
    request_body = SignalMachine,
    responses(
        (status = 204, description = "Sent"),
        (status = 404, body = Problem),
        (status = 409, description = "The machine isn't running", body = Problem),
        (status = 503, body = Problem),
    )
)]
async fn signal_machine(
    State(app): State<AppState>,
    Extension(principal): Extension<Principal>,
    Path(id): Path<Uuid>,
    Json(req): Json<SignalMachine>,
) -> Result<StatusCode, ApiError> {
    let db = database(&app)?;
    let (m, _) = authorized(db, &principal, id, ProjectRole::Editor, "signal it").await?;
    let (Some(host), "running") = (m.host_id, m.state.as_str()) else {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "the machine isn't running",
        ));
    };
    let host = db::get_host(db, host)
        .await?
        .ok_or_else(|| unavailable("the machine's host is gone"))?;
    let link = app
        .hosts
        .clone()
        .ok_or_else(|| unavailable("this apid can't reach host agents"))?;
    let addrs = host.inventory().map(|i| i.addrs).unwrap_or_default();
    let sent = async {
        let io = link.open(&host.endpoint_id, &addrs).await?;
        let body = serde_json::to_vec(&SignalRequest { signal: req.signal })?;
        let req = anastro_iroh_transport::build(
            Method::POST,
            &format!("/v1/machines/{id}/signal"),
            Some(body),
        )?;
        let resp = send_over(io, req).await?;
        anyhow::ensure!(
            resp.status().is_success(),
            "the host answered {}",
            resp.status()
        );
        anyhow::Ok(())
    };
    sent.await
        .map_err(|e| unavailable(&format!("signalling the machine: {e:#}")))?;
    db::touch(db, id).await?;
    Ok(StatusCode::NO_CONTENT)
}
