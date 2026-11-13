//! Running things in machines (§14.3, §14.5, §14.6, §14.9, §14.10): `apid`
//! looks up the machine's host and proxies to its host agent's
//! `anastro/host/1`.
//!
//! A bash call is recorded under its idempotency key before it runs, and its
//! result when it ends; a retry with the same key gets the record back and the
//! command never runs twice. A call whose host or connection goes away first
//! is recorded as interrupted, and isn't run again either. A caller that goes
//! away (an interrupt-mode steer aborts its request) interrupts the command:
//! SIGINT, then SIGKILL after `steer_grace`. A committing call then
//! checkpoints the machine's workspace, interrupted or not, so the thread's
//! log matches its files; from a thread, the checkpoint links the call's
//! entry in the head CAS's transaction.

use std::convert::Infallible;
use std::sync::Arc;
use std::time::Duration;

use anastro_agent_proto::dwfsd::{DiffRequest, ReadRequest};
use anastro_agent_proto::{
    CheckpointLink, CheckpointRequest, Checkpointed, ExecAttach, ExecEvent, ExecRequest,
    SignalRequest,
};
use anastro_api_types::Problem;
use anastro_api_types::machines::{
    BashEvent, BashRequest, BashResult, FsDiff, FsEntry, FsGrep, MachineState, OutputStream,
    SignalMachine,
};
use anastro_db::Db;
use anastro_db::machines::{self as db, BashRun, Request, RunResult, StartRun};
use anastro_iroh_transport::{Method, send_over};
use axum::body::Bytes;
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

use super::activity::{self, Action, Change};
use super::db as database;
use super::machines::{machine_for, state};
use crate::agent::HostLink;
use crate::auth::Principal;
use crate::{ApiError, AppState};

/// Longest a call waits for its machine to start (§15.4: "resuming …").
const START_WAIT: Duration = Duration::from_secs(180);
/// Longest a retry waits for the run it repeats to end.
const REPLAY_WAIT: Duration = Duration::from_secs(600);
const POLL: Duration = Duration::from_millis(250);
/// `[pidurable] steer_grace` unless configured.
const STEER_GRACE: Duration = Duration::from_secs(5);
/// How long a command has to end after SIGKILL before the call gives up on it.
const KILL_WAIT: Duration = Duration::from_secs(30);
const SIGINT: i32 = 2;
const SIGKILL: i32 = 9;

/// The idempotency key the agents sidecar sends with every tool call (§14.9).
pub const IDEMPOTENCY_KEY: &str = "idempotency-key";
/// `<conversation>/<task>`: the thread entry a tool call's checkpoint links (§14.5).
pub const THREAD_ENTRY: &str = "x-anastro-thread-entry";

pub fn router() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(bash))
        .routes(routes!(signal_machine))
}

/// The checkpoint link for a call from a thread naming its entry. Other
/// callers' checkpoints link nothing.
pub(super) fn link(
    principal: &Principal,
    headers: &HeaderMap,
    machine: Uuid,
) -> Option<CheckpointLink> {
    let Principal::Thread { id, .. } = principal else {
        return None;
    };
    let entry = headers.get(THREAD_ENTRY)?.to_str().ok()?.trim();
    (!entry.is_empty() && entry.len() <= 128).then(|| CheckpointLink {
        thread: *id,
        entry: entry.to_owned(),
        machine,
    })
}

/// Run a command in a machine: `bash -lc <cmd>`. A stopped machine is resumed
/// first. With `Accept: text/event-stream` the output streams as it comes
/// (`output` events, then a `result`); otherwise the call returns the result
/// once the command ends. If the caller goes away first, the command is
/// interrupted (SIGINT, then SIGKILL after `steer_grace`) and its result
/// recorded. With `commit` the machine's workspace is checkpointed after
/// it. The key is `idempotency_key`, or the `Idempotency-Key` header.
#[utoipa::path(
    post,
    path = "/v1/machines/{id}/bash",
    tag = "machines",
    operation_id = "bash",
    extensions(
        ("x-roles" = json!(["project:editor", "thread"])),
        ("x-resource" = json!({ "kind": "machine", "path": "id" })),
    ),
    params(
        ("id" = Uuid, Path),
        ("Idempotency-Key" = Option<String>, Header, description = "A retry with the same key gets the recorded result"),
        ("X-Anastro-Thread-Entry" = Option<String>, Header, description = "`<conversation>/<task>`: the thread entry the checkpoint links (thread tokens only)"),
    ),
    request_body = BashRequest,
    responses(
        (status = 200, content(
            (BashResult = "application/json"),
            (BashEvent = "text/event-stream"),
        )),
        (status = 403, description = "A thread may only use machines attached to it", body = Problem),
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
    machine_for(db, &principal, id).await?;
    let stream = headers
        .get(header::ACCEPT)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.contains("text/event-stream"));
    let key = req
        .idempotency_key
        .clone()
        .or_else(|| {
            headers
                .get(IDEMPOTENCY_KEY)
                .and_then(|v| v.to_str().ok())
                .map(str::to_owned)
        })
        .unwrap_or_else(|| Uuid::new_v4().to_string());
    let link = link(&principal, &headers, id);

    // A retry gets the record, whatever the machine does now.
    if let Some(run) = db::find_run(db, id, &key).await? {
        return replay(db, *run, stream).await;
    }
    let m = running(db, id, &principal).await?;
    let host = Host::of(&app, &m).await?;
    let apid = app.node_name.as_deref();
    let run = match db::start_run(db, id, &key, &req.cmd, req.commit, Some(host.id), apid).await? {
        StartRun::Started(run) => run,
        StartRun::Existing(run) => return replay(db, *run, stream).await,
    };

    let exec = ExecRequest {
        command: req.cmd,
        env: req.env,
        cwd: req.cwd,
        timeout_secs: req.timeout_secs,
        // The guest refuses a session it has: the command runs once.
        session: Some(run.to_string()),
    };
    let commit = req.commit && m.workspace_id.is_some();
    let command = exec.command.clone();
    let grace = app.steer_grace.unwrap_or(STEER_GRACE);
    let (events, rx) = mpsc::channel(64);
    let (mut done, result) = oneshot::channel();
    tokio::spawn({
        let db = db.clone();
        let app = app.clone();
        async move {
            let proxied = proxy(&app, &host, id, run, &exec, &events);
            tokio::pin!(proxied);
            let gone = async {
                if stream {
                    events.closed().await
                } else {
                    done.closed().await
                }
            };
            let first = tokio::select! {
                ended = &mut proxied => Some(ended),
                () = gone => None,
            };
            let mut ended = match first {
                Some(ended) => ended,
                None => interrupt(&app, &host, id, grace, proxied.as_mut()).await,
            };
            let mut checkpointed = None;
            if commit {
                // Where it runs now: it may have moved meanwhile.
                let host = Host::current(&app, id)
                    .await
                    .unwrap_or_else(|_| host.clone());
                match host.checkpoint(id, link).await {
                    Ok(c) => {
                        ended.fs_before = c.parent.clone();
                        ended.fs_after = Some(c.snapshot.clone());
                        checkpointed = Some(c);
                    }
                    Err(e) => {
                        tracing::warn!(machine = %id, %run, error = %e, "checkpoint after bash");
                        ended.checkpoint_error = Some(e.to_string());
                    }
                }
            }
            if let Err(e) = db::finish_run(&db, run, &ended).await {
                tracing::error!(error = %e, %run, "recording a bash run");
            }
            // A person's command that changed the files of a thread's machine (§14.5).
            if let (Some(thread), Some(change)) =
                (m.thread_id, checkpointed.as_ref().and_then(Change::of))
            {
                let ran = Action::Ran {
                    command: &command,
                    exit_code: ended.exit_code,
                };
                activity::record(&app, &principal, &m, thread, ran, Some(change)).await;
            }
            let result = BashResult {
                run,
                exit_code: ended.exit_code,
                signal: ended.signal,
                output: ended.output,
                interrupted: !ended.exited,
                error: ended.error,
                replayed: false,
                fs_before: ended.fs_before,
                fs_after: ended.fs_after,
                checkpoint_error: ended.checkpoint_error,
            };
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

/// The caller went away: SIGINT, SIGKILL after `grace`, and the run is
/// recorded as interrupted however it ends (§14.6).
async fn interrupt(
    app: &AppState,
    host: &Host,
    machine: Uuid,
    grace: Duration,
    mut proxied: std::pin::Pin<&mut impl Future<Output = RunResult>>,
) -> RunResult {
    tracing::info!(%machine, "caller went away: interrupting its command");
    // To wherever it runs now (§9.6).
    let current = || async {
        Host::current(app, machine)
            .await
            .unwrap_or_else(|_| host.clone())
    };
    if let Err(e) = current().await.signal(machine, SIGINT).await {
        tracing::warn!(%machine, error = %e, "sending SIGINT");
    }
    let mut ended = match tokio::time::timeout(grace, &mut proxied).await {
        Ok(ended) => ended,
        Err(_) => {
            if let Err(e) = current().await.signal(machine, SIGKILL).await {
                tracing::warn!(%machine, error = %e, "sending SIGKILL");
            }
            tokio::time::timeout(KILL_WAIT, &mut proxied)
                .await
                .unwrap_or_else(|_| RunResult {
                    error: Some("the command didn't end after SIGKILL".into()),
                    ..RunResult::default()
                })
        }
    };
    ended.exited = false;
    ended
        .error
        .get_or_insert_with(|| "interrupted: the caller went away".into());
    ended
}

fn unavailable(detail: &str) -> ApiError {
    ApiError::new(StatusCode::SERVICE_UNAVAILABLE, detail)
}

/// A machine's host agent, and the way to it.
#[derive(Clone)]
pub(super) struct Host {
    pub id: Uuid,
    endpoint: String,
    addrs: Vec<String>,
    link: Arc<dyn HostLink>,
}

impl Host {
    /// The host the machine is on now.
    pub async fn current(app: &AppState, machine: Uuid) -> Result<Self, ApiError> {
        let m = db::get(database(app)?, machine)
            .await?
            .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "no such machine"))?;
        Self::of(app, &m).await
    }

    /// A terminal on `anastro/host/1`: the stream, and whether its output
    /// is framed; or the host's refusal.
    pub async fn terminal(
        &self,
        path: &str,
    ) -> anyhow::Result<Result<(anastro_iroh_transport::Upgraded, bool), StatusCode>> {
        use anastro_iroh_transport::header;
        let io = self.link.open(&self.endpoint, &self.addrs).await?;
        let mut req = anastro_iroh_transport::build(Method::GET, path, None)?;
        req.headers_mut().insert(
            header::CONNECTION,
            header::HeaderValue::from_static("upgrade"),
        );
        req.headers_mut().insert(
            header::UPGRADE,
            header::HeaderValue::from_static(anastro_agent_proto::TERMINAL_UPGRADE),
        );
        let resp = send_over(io, req).await?;
        if resp.status() != StatusCode::SWITCHING_PROTOCOLS {
            return Ok(Err(resp.status()));
        }
        let framed = resp
            .headers()
            .contains_key(anastro_agent_proto::terminal::FRAMES);
        Ok(Ok((anastro_iroh_transport::upgraded(resp).await?, framed)))
    }

    /// The machine's browser on `anastro/host/1` (§15.3): the stream to its
    /// DevTools port and its WebSocket's path; or the host's refusal.
    pub async fn browser(
        &self,
        machine: Uuid,
    ) -> Result<(anastro_iroh_transport::Upgraded, String), ApiError> {
        use anastro_iroh_transport::header;
        let failed = |e: anyhow::Error| unavailable(&format!("opening the browser: {e:#}"));
        let io = self
            .link
            .open(&self.endpoint, &self.addrs)
            .await
            .map_err(failed)?;
        let path = format!("/v1/machines/{machine}/browser");
        let mut req = anastro_iroh_transport::build(Method::GET, &path, None).map_err(failed)?;
        req.headers_mut().insert(
            header::CONNECTION,
            header::HeaderValue::from_static("upgrade"),
        );
        req.headers_mut().insert(
            header::UPGRADE,
            header::HeaderValue::from_static(anastro_agent_proto::BROWSER_UPGRADE),
        );
        let resp = send_over(io, req).await.map_err(failed)?;
        let status = resp.status();
        if status != StatusCode::SWITCHING_PROTOCOLS {
            let bytes = resp
                .into_body()
                .collect()
                .await
                .map(|b| b.to_bytes())
                .unwrap_or_default();
            let detail = serde_json::from_slice::<Problem>(&bytes)
                .ok()
                .and_then(|p| p.detail)
                .unwrap_or_else(|| format!("the host answered {status}"));
            let status = if status == StatusCode::CONFLICT {
                StatusCode::CONFLICT
            } else {
                StatusCode::SERVICE_UNAVAILABLE
            };
            return Err(ApiError::new(
                status,
                format!("opening the browser: {detail}"),
            ));
        }
        let path = resp
            .headers()
            .get(anastro_agent_proto::DEVTOOLS_PATH)
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned)
            .ok_or_else(|| unavailable("opening the browser: the host named no DevTools path"))?;
        let upgraded = anastro_iroh_transport::upgraded(resp)
            .await
            .map_err(failed)?;
        Ok((upgraded, path))
    }

    /// The host `m` is on.
    pub async fn of(app: &AppState, m: &db::Machine) -> Result<Self, ApiError> {
        let db = database(app)?;
        let id = m
            .host_id
            .ok_or_else(|| ApiError::new(StatusCode::CONFLICT, "the machine has no host"))?;
        let host = db::get_host(db, id)
            .await?
            .ok_or_else(|| unavailable("the machine's host is gone"))?;
        Self::from_row(app, host)
    }

    pub fn from_row(app: &AppState, host: db::Host) -> Result<Self, ApiError> {
        let id = host.id;
        let link = app
            .hosts
            .clone()
            .ok_or_else(|| unavailable("this apid can't reach host agents"))?;
        Ok(Self {
            id,
            addrs: host.inventory().map(|i| i.addrs).unwrap_or_default(),
            endpoint: host.endpoint_id,
            link,
        })
    }

    /// One request on `anastro/host/1`.
    pub(super) async fn call(
        &self,
        method: Method,
        path: &str,
        body: Option<Vec<u8>>,
    ) -> anyhow::Result<axum::http::Response<anastro_iroh_transport::Incoming>> {
        let io = self.link.open(&self.endpoint, &self.addrs).await?;
        let req = anastro_iroh_transport::build(method, path, body)?;
        send_over(io, req).await
    }

    /// Signal every process a running bash call in the machine started.
    pub async fn signal(&self, machine: Uuid, signal: i32) -> Result<(), ApiError> {
        let body = serde_json::to_vec(&SignalRequest { signal }).expect("serializes");
        let resp = self
            .call(
                Method::POST,
                &format!("/v1/machines/{machine}/signal"),
                Some(body),
            )
            .await
            .map_err(|e| unavailable(&format!("signalling the machine: {e:#}")))?;
        if !resp.status().is_success() {
            return Err(unavailable(&format!(
                "signalling the machine: the host answered {}",
                resp.status()
            )));
        }
        Ok(())
    }

    /// Checkpoint the machine's workspace (§13.7): the guest flushes, the
    /// host's `dwfsd` seals and commits, writing `link` with the head CAS.
    pub async fn checkpoint(
        &self,
        machine: Uuid,
        link: Option<CheckpointLink>,
    ) -> Result<Checkpointed, ApiError> {
        let body = serde_json::to_vec(&CheckpointRequest { link }).expect("serializes");
        let resp = self
            .call(
                Method::POST,
                &format!("/v1/machines/{machine}/checkpoint"),
                Some(body),
            )
            .await
            .map_err(|e| unavailable(&format!("checkpointing: reaching the host: {e:#}")))?;
        let status = resp.status();
        let bytes: Bytes = resp
            .into_body()
            .collect()
            .await
            .map(|b| b.to_bytes())
            .map_err(|e| unavailable(&format!("checkpointing: the host's answer broke: {e}")))?;
        if !status.is_success() {
            let detail = serde_json::from_slice::<Problem>(&bytes)
                .ok()
                .and_then(|p| p.detail)
                .unwrap_or_else(|| String::from_utf8_lossy(&bytes).trim().to_owned());
            let status = if status == StatusCode::CONFLICT {
                StatusCode::CONFLICT
            } else {
                StatusCode::SERVICE_UNAVAILABLE
            };
            return Err(ApiError::new(status, format!("checkpointing: {detail}")));
        }
        serde_json::from_slice(&bytes)
            .map_err(|e| unavailable(&format!("checkpointing: the host's answer: {e}")))
    }

    /// `Fs.Diff` on the host's `dwfsd` (§13.11).
    pub async fn diff(&self, req: &DiffRequest) -> Result<FsDiff, ApiError> {
        self.post("/v1/fs/diff", req, "diffing").await
    }

    /// A file or directory at a snapshot, read by the host's `dwfsd`.
    pub async fn read(&self, req: &ReadRequest) -> Result<FsEntry, ApiError> {
        self.post("/v1/fs/read", req, "reading the snapshot").await
    }

    /// A content search at a snapshot (`req.grep`), by the host's `dwfsd`.
    pub async fn grep(&self, req: &ReadRequest) -> Result<FsGrep, ApiError> {
        self.post("/v1/fs/read", req, "searching the snapshot")
            .await
    }

    /// A JSON request on `anastro/host/1`; the host's refusals (400, 403,
    /// 404, 409) pass on as they are.
    async fn post<T: serde::de::DeserializeOwned>(
        &self,
        path: &str,
        req: &impl serde::Serialize,
        what: &str,
    ) -> Result<T, ApiError> {
        let body = serde_json::to_vec(req).expect("serializes");
        let resp = self
            .call(Method::POST, path, Some(body))
            .await
            .map_err(|e| unavailable(&format!("{what}: reaching the host: {e:#}")))?;
        let status = resp.status();
        let bytes: Bytes = resp
            .into_body()
            .collect()
            .await
            .map(|b| b.to_bytes())
            .map_err(|e| unavailable(&format!("{what}: the host's answer broke: {e}")))?;
        if !status.is_success() {
            let detail = serde_json::from_slice::<Problem>(&bytes)
                .ok()
                .and_then(|p| p.detail)
                .unwrap_or_else(|| String::from_utf8_lossy(&bytes).trim().to_owned());
            let status = match status {
                StatusCode::BAD_REQUEST
                | StatusCode::FORBIDDEN
                | StatusCode::NOT_FOUND
                | StatusCode::CONFLICT => status,
                _ => StatusCode::SERVICE_UNAVAILABLE,
            };
            return Err(ApiError::new(status, format!("{what}: {detail}")));
        }
        serde_json::from_slice(&bytes)
            .map_err(|e| unavailable(&format!("{what}: the host's answer: {e}")))
    }
}

/// Wait until the machine runs, resuming it if it's stopped (§15.4).
pub(super) async fn running(
    db: &Db,
    id: Uuid,
    principal: &Principal,
) -> Result<db::Machine, ApiError> {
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
            _ if !resumed
                && (m.desired_state != "running" || state(&m.state) == MachineState::Failed) =>
            {
                db::request(db, id, Request::Resume, &principal.subject()).await?;
                resumed = true;
                continue;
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

/// How an exec's stream from one host ended.
enum Streamed {
    Ended,
    Broken(String),
    /// The machine live-moved: its session goes on from these offsets.
    Moved(ExecAttach),
}

/// Run `exec` on the host and pass its output on, collecting it for the
/// record. Never run again: a broken connection is an interrupted run,
/// unless the machine live-moved (§9.6), when the guest's session for it goes
/// on from where the stream got to, through the machine's new host.
async fn proxy(
    app: &AppState,
    host: &Host,
    machine: Uuid,
    run: Uuid,
    exec: &ExecRequest,
    events: &mpsc::Sender<BashEvent>,
) -> RunResult {
    let mut result = RunResult::default();
    let interrupted = |mut result: RunResult, why: String| {
        result.error = Some(why);
        result
    };
    let session = exec.session.clone().expect("apid names the session");
    let mut host = host.clone();
    let body = serde_json::to_vec(exec).expect("exec serializes");
    let resp = match host
        .call(
            Method::POST,
            &format!("/v1/machines/{machine}/exec"),
            Some(body),
        )
        .await
    {
        Ok(r) => r,
        Err(e) => return interrupted(result, format!("reaching the host: {e:#}")),
    };
    let mut resp = match refused(resp).await {
        Ok(resp) => resp,
        Err((_, why)) => return interrupted(result, why),
    };
    loop {
        let from = match stream_events(resp, &mut result, events).await {
            Streamed::Ended => return result,
            Streamed::Broken(why) => return interrupted(result, why),
            Streamed::Moved(from) => from,
        };
        tracing::info!(%machine, %run, from = %host.id, stdout = from.stdout, stderr = from.stderr, "the machine moved mid-command: resuming its output");
        match resume(app, machine, host.id, &session, from).await {
            Ok((to, r)) => {
                if let Ok(db) = database(app)
                    && let Err(e) = db::move_run(db, run, to.id).await
                {
                    tracing::warn!(%run, error = %e, "recording a run's new host");
                }
                host = to;
                resp = r;
            }
            Err(why) => return interrupted(result, why),
        }
    }
}

/// How long a stream broken by a live move waits for the machine on its new
/// host.
const MOVE_WAIT: Duration = Duration::from_secs(120);

/// The host a machine live-moved to from `from`, once it runs there.
pub(super) async fn moved_to(app: &AppState, machine: Uuid, from: Uuid) -> Result<Host, String> {
    let db = database(app).map_err(|e| e.to_string())?;
    let deadline = tokio::time::Instant::now() + MOVE_WAIT;
    loop {
        let m = db::get(db, machine)
            .await
            .map_err(|e| e.to_string())?
            .ok_or("the machine is gone")?;
        match state(&m.state) {
            MachineState::Running if m.host_id.is_some_and(|h| h != from) => {
                return Host::of(app, &m).await.map_err(|e| e.to_string());
            }
            MachineState::Destroying
            | MachineState::Destroyed
            | MachineState::Failed
            | MachineState::Stopped => {
                return Err(format!("the machine moved, and is {} now", m.state));
            }
            _ => {}
        }
        if tokio::time::Instant::now() > deadline {
            return Err(format!(
                "the machine moved, and didn't come up on its new host within {}s",
                MOVE_WAIT.as_secs()
            ));
        }
        tokio::time::sleep(POLL).await;
    }
}

/// The session's output again from `from`, on the host the machine moved
/// to. 410: the guest no longer has it (it was restarted); anything else is
/// tried again until the move's time is up.
async fn resume(
    app: &AppState,
    machine: Uuid,
    from_host: Uuid,
    session: &str,
    from: ExecAttach,
) -> Result<(Host, axum::http::Response<anastro_iroh_transport::Incoming>), String> {
    let deadline = tokio::time::Instant::now() + MOVE_WAIT;
    let path = format!("/v1/machines/{machine}/exec/{session}/attach");
    let body = serde_json::to_vec(&from).expect("serializes");
    loop {
        let host = moved_to(app, machine, from_host).await?;
        let why = match host.call(Method::POST, &path, Some(body.clone())).await {
            Ok(resp) => match refused(resp).await {
                Ok(resp) => return Ok((host, resp)),
                Err((StatusCode::GONE, why)) => return Err(why),
                Err((_, why)) => why,
            },
            Err(e) => format!("reaching the machine's new host: {e:#}"),
        };
        if tokio::time::Instant::now() > deadline {
            return Err(why);
        }
        tokio::time::sleep(POLL).await;
    }
}

/// The response if it's a success, else its status and why.
async fn refused(
    resp: axum::http::Response<anastro_iroh_transport::Incoming>,
) -> Result<axum::http::Response<anastro_iroh_transport::Incoming>, (StatusCode, String)> {
    if resp.status().is_success() {
        return Ok(resp);
    }
    let status = resp.status();
    let body = resp
        .into_body()
        .collect()
        .await
        .map(|b| b.to_bytes())
        .unwrap_or_default();
    Err((
        status,
        format!(
            "the host refused it: {status}: {}",
            String::from_utf8_lossy(&body).trim()
        ),
    ))
}

/// One host's exec events, passed on and collected.
async fn stream_events(
    resp: axum::http::Response<anastro_iroh_transport::Incoming>,
    result: &mut RunResult,
    events: &mpsc::Sender<BashEvent>,
) -> Streamed {
    let mut body = resp.into_body();
    let mut buf = Vec::new();
    loop {
        let frame = match body.frame().await {
            Some(Ok(frame)) => frame,
            Some(Err(e)) => return Streamed::Broken(format!("the host's stream broke: {e}")),
            None => return Streamed::Broken("the host's stream ended early".into()),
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
                ExecEvent::Lost { stdout, stderr } => (
                    OutputStream::Stderr,
                    format!(
                        "\n[anastro: {} bytes of output were lost while the machine moved]\n",
                        stdout + stderr
                    ),
                ),
                ExecEvent::Exit { code, signal } => {
                    result.exited = true;
                    result.exit_code = code;
                    result.signal = signal;
                    return Streamed::Ended;
                }
                ExecEvent::Error { message } => return Streamed::Broken(message),
                ExecEvent::Moved { stdout, stderr } => {
                    return Streamed::Moved(ExecAttach { stdout, stderr });
                }
            };
            if result.output.len() < db::MAX_OUTPUT {
                result.output.push_str(&data);
            }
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
        fs_before: run.fs_before,
        fs_after: run.fs_after,
        checkpoint_error: run.checkpoint_error,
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
    extensions(
        ("x-roles" = json!(["project:editor", "thread"])),
        ("x-resource" = json!({ "kind": "machine", "path": "id" })),
    ),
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
    let m = machine_for(db, &principal, id).await?;
    if m.host_id.is_none() || m.state != "running" {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "the machine isn't running",
        ));
    }
    Host::of(&app, &m).await?.signal(id, req.signal).await?;
    db::touch(db, id).await?;
    Ok(StatusCode::NO_CONTENT)
}
