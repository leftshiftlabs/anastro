//! A host agent in the test's own process (§16.3): it registers and
//! heartbeats against `apid`'s `anastro/agent/1` router, and serves
//! `anastro/host/1` to `apid` through [`FakeLink`], with nothing but memory
//! behind it. Machines reach the desired state at the heartbeat that asks
//! for it, and are reported at the next; commands run from a script. Tests
//! drive every step, so scheduling, exec routing and host failures replay
//! the same way every time.
//!
//! Machines with a workspace are mounted before they run and unmounted when
//! they stop or go, and checkpoints are answered (`anastro/host/1`, §13.7):
//! in memory, or with [`FakeHost::with_dwfs`] against the real catalog (see
//! [`dwfsd`]).

pub mod dwfsd;

use std::collections::{BTreeMap, HashMap};
use std::convert::Infallible;
use std::sync::{Arc, Mutex};

use anastro_agent_proto::dwfsd::{DiffRequest, ReadRequest};
use anastro_agent_proto::{
    CheckpointLink, CheckpointRequest, DesiredState, Environment, ExecEvent, ExecRequest,
    Heartbeat, HeartbeatResponse, Inventory, MachineSpec, MigrateOut, MigrationOutcome,
    MigrationReport, ObservedMachine, ObservedState, RegisterRequest, RegisterResponse, Resources,
    SignalRequest, node_proof_message,
};
use anastro_api::agent::{HostLink, Io};
use anastro_api_types::machines::{FsDiff, FsEntry, FsKind};
use anastro_iroh_transport::{EndpointId, Peer, SecretKey, serve_http};
use anyhow::Context as _;
use axum::Router;
use axum::body::Body;
use axum::extract::{Path, State};
use axum::http::{Request, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use futures::StreamExt as _;
use futures::future::BoxFuture;
use http_body_util::BodyExt;
use time::OffsetDateTime;
use tokio::sync::mpsc;
use tower::ServiceExt;
use uuid::Uuid;

/// What a command does in a fake machine.
#[derive(Debug, Clone)]
pub enum Script {
    /// Print these and exit with the code.
    Exit {
        stdout: String,
        stderr: String,
        code: i32,
    },
    /// Print this, then never finish: until the host is killed, or a signal.
    Hang { stdout: String },
    /// As [`Script::Hang`], but only SIGKILL ends it.
    IgnoreSigint { stdout: String },
}

type Scripts = Arc<dyn Fn(&str) -> Script + Send + Sync>;

#[derive(Debug, Clone)]
pub struct FakeMachine {
    pub generation: u64,
    pub state: ObservedState,
    pub spec: MachineSpec,
    pub last_activity: Option<OffsetDateTime>,
}

#[derive(Default)]
struct Inner {
    host_id: Option<Uuid>,
    machines: BTreeMap<Uuid, FakeMachine>,
    /// Commands run, by machine, in order.
    ran: Vec<(Uuid, String)>,
    signals: Vec<(Uuid, i32)>,
    /// Output streams of commands still running, to break when killed, and
    /// whether they ignore SIGINT.
    running: HashMap<Uuid, Vec<(mpsc::Sender<ExecEvent>, bool)>>,
    /// Machines to report as failed instead of starting.
    fail: Vec<Uuid>,
    down: bool,
    trusted: Vec<String>,
    /// Workspaces mounted, by machine.
    mounts: dwfsd::Mounts,
    /// Checkpoints asked for, in order.
    checkpoints: Vec<(Uuid, Option<CheckpointLink>)>,
    /// Make each snapshot ID new.
    seq: u64,
    /// Answer checkpoints with this error instead.
    refuse_checkpoints: Option<String>,
    diffs: Vec<DiffRequest>,
    /// Live moves out the last heartbeat asked for (§9.6), by machine.
    live_moves: BTreeMap<Uuid, MigrateOut>,
    /// And how they ended, reported from then on.
    migrations: BTreeMap<Uuid, MigrationReport>,
}

/// One fake host agent on one node.
#[derive(Clone)]
pub struct FakeHost {
    pub node: String,
    key: SecretKey,
    node_key: SecretKey,
    pub inventory: Inventory,
    pub taints: Vec<String>,
    agent: Router,
    inner: Arc<Mutex<Inner>>,
    scripts: Scripts,
    dwfsd: Option<dwfsd::Dwfsd>,
}

impl FakeHost {
    /// A host on `node`, whose key is `node_key`, talking to `agent` (`apid`'s
    /// `anastro/agent/1` router).
    pub fn new(node: &str, node_key: SecretKey, agent: Router) -> Self {
        Self {
            node: node.into(),
            key: SecretKey::generate(),
            node_key,
            inventory: Inventory {
                arch: "x86_64".into(),
                cpus: 8,
                memory_bytes: 32 << 30,
                disk_bytes: 500 << 30,
                migration_group: "test".into(),
                hypervisor: "fake".into(),
                addrs: Vec::new(),
                environments: vec!["base".into()],
            },
            taints: Vec::new(),
            agent,
            inner: Arc::default(),
            scripts: Arc::new(|cmd| Script::Exit {
                stdout: format!("ran: {cmd}\n"),
                stderr: String::new(),
                code: 0,
            }),
            dwfsd: None,
        }
    }

    /// Lease, commit and link in the real catalog, as this host's `dwfsd`
    /// (its runner is the host agent's endpoint).
    pub fn with_dwfs(mut self, db: anastro_db::Db) -> Self {
        self.dwfsd = Some(dwfsd::Dwfsd {
            db,
            runner: self.endpoint_id().to_string(),
        });
        self
    }

    pub fn with_capacity(mut self, cpus: u32, memory_bytes: u64) -> Self {
        self.inventory.cpus = cpus;
        self.inventory.memory_bytes = memory_bytes;
        self
    }

    pub fn with_taints(mut self, taints: &[&str]) -> Self {
        self.taints = taints.iter().map(|t| (*t).to_owned()).collect();
        self
    }

    pub fn with_scripts(mut self, f: impl Fn(&str) -> Script + Send + Sync + 'static) -> Self {
        self.scripts = Arc::new(f);
        self
    }

    pub fn endpoint_id(&self) -> EndpointId {
        self.key.public()
    }

    pub fn host_id(&self) -> Option<Uuid> {
        self.inner.lock().unwrap().host_id
    }

    /// The node key's proof for this host agent's endpoint, as `machined`
    /// writes it.
    pub fn proof(&self) -> String {
        let sig = self
            .node_key
            .sign(&node_proof_message(&self.endpoint_id().to_string()));
        data_encoding::HEXLOWER.encode(&sig.to_bytes())
    }

    async fn call<T: serde::de::DeserializeOwned>(
        &self,
        path: &str,
        body: &impl serde::Serialize,
    ) -> anyhow::Result<T> {
        let mut req = Request::post(path)
            .header("content-type", "application/json")
            .body(Body::from(serde_json::to_vec(body)?))?;
        req.extensions_mut().insert(Peer(self.endpoint_id()));
        let resp = self.agent.clone().oneshot(req).await?;
        let status = resp.status();
        let bytes = resp.into_body().collect().await?.to_bytes();
        anyhow::ensure!(
            status.is_success(),
            "{path}: {status}: {}",
            String::from_utf8_lossy(&bytes)
        );
        Ok(serde_json::from_slice(&bytes)?)
    }

    pub async fn register(&self) -> anyhow::Result<Uuid> {
        self.register_with(self.proof()).await
    }

    pub async fn register_with(&self, node_proof: String) -> anyhow::Result<Uuid> {
        let resp: RegisterResponse = self
            .call(
                "/v1/agent/register",
                &RegisterRequest {
                    node: self.node.clone(),
                    node_proof,
                    inventory: self.inventory.clone(),
                    taints: self.taints.clone(),
                },
            )
            .await?;
        self.inner.lock().unwrap().host_id = Some(resp.host_id);
        Ok(resp.host_id)
    }

    /// Report what runs, then converge on the desired set it gets back.
    pub async fn heartbeat(&self) -> anyhow::Result<HeartbeatResponse> {
        let hb = {
            let inner = self.inner.lock().unwrap();
            anyhow::ensure!(!inner.down, "{} is down", self.node);
            let used = inner
                .machines
                .values()
                .filter(|m| m.state == ObservedState::Running)
                .fold((0, 0), |(c, m), x| {
                    (c + x.spec.cpus, m + x.spec.memory_bytes)
                });
            Heartbeat {
                host_id: inner.host_id.context("not registered")?,
                machines: inner
                    .machines
                    .iter()
                    .map(|(id, m)| ObservedMachine {
                        machine_id: *id,
                        generation: m.generation,
                        state: m.state,
                        ip: (m.state == ObservedState::Running).then(|| "10.200.0.2".into()),
                        last_activity: m.last_activity,
                        error: (m.state == ObservedState::Failed).then(|| "fake failure".into()),
                        migration: inner.migrations.get(id).cloned(),
                    })
                    .collect(),
                free: Resources {
                    cpus: self.inventory.cpus.saturating_sub(used.0),
                    memory_bytes: self.inventory.memory_bytes.saturating_sub(used.1),
                    disk_bytes: self.inventory.disk_bytes,
                },
            }
        };
        let resp: HeartbeatResponse = self.call("/v1/agent/heartbeat", &hb).await?;
        let (unmount, mount) = self.converge(&resp);
        self.converge_mounts(unmount, mount).await?;
        Ok(resp)
    }

    /// Take the desired set; return the mounts to drop and to make.
    #[allow(clippy::type_complexity)]
    fn converge(
        &self,
        resp: &HeartbeatResponse,
    ) -> (
        Vec<dwfsd::FakeMount>,
        Vec<(Uuid, anastro_agent_proto::WorkspaceSpec)>,
    ) {
        let mut inner = self.inner.lock().unwrap();
        inner.trusted = resp.trusted.clone();
        let mut machines = BTreeMap::new();
        inner.live_moves = resp
            .desired
            .iter()
            .filter_map(|d| Some((d.machine_id, d.migrate.clone()?)))
            .collect();
        for d in &resp.desired {
            if d.incoming.is_some() {
                // Taken in only once the source says it's done.
                continue;
            }
            let fail = inner.fail.contains(&d.machine_id);
            let state = match d.state {
                DesiredState::Running if fail => ObservedState::Failed,
                DesiredState::Running => ObservedState::Running,
                DesiredState::Stopped => ObservedState::Stopped,
            };
            let last_activity = inner
                .machines
                .get(&d.machine_id)
                .and_then(|m| m.last_activity);
            machines.insert(
                d.machine_id,
                FakeMachine {
                    generation: d.generation,
                    state,
                    spec: d.spec.clone(),
                    last_activity,
                },
            );
        }
        // Anything not desired is destroyed.
        inner.machines = machines;
        let running: Vec<(Uuid, anastro_agent_proto::WorkspaceSpec)> = inner
            .machines
            .iter()
            .filter(|(_, m)| m.state == ObservedState::Running)
            .filter_map(|(id, m)| Some((*id, m.spec.workspace.clone()?)))
            .collect();
        let unmount: Vec<Uuid> = inner
            .mounts
            .iter()
            .filter(|(id, mount)| {
                !running
                    .iter()
                    .any(|(r, w)| r == *id && w.branch == mount.workspace.branch)
            })
            .map(|(id, _)| *id)
            .collect();
        let unmount: Vec<_> = unmount
            .into_iter()
            .filter_map(|id| inner.mounts.remove(&id))
            .collect();
        let mount: Vec<_> = running
            .into_iter()
            .filter(|(id, _)| !inner.mounts.contains_key(id))
            .collect();
        (unmount, mount)
    }

    /// Unmount what shouldn't be mounted (checkpointing), then mount what
    /// should. A machine whose mount fails stays starting.
    async fn converge_mounts(
        &self,
        unmount: Vec<dwfsd::FakeMount>,
        mount: Vec<(Uuid, anastro_agent_proto::WorkspaceSpec)>,
    ) -> anyhow::Result<()> {
        for m in unmount {
            if let Some(d) = &self.dwfsd {
                let seq = self.next_seq();
                d.unmount(m, seq).await?;
            }
        }
        for (id, workspace) in mount {
            let mounted = match &self.dwfsd {
                Some(d) => d.mount(&workspace).await,
                None => Ok(dwfsd::FakeMount {
                    workspace,
                    lease: Uuid::nil(),
                    epoch: 0,
                    head: None,
                    dirty: false,
                }),
            };
            let mut inner = self.inner.lock().unwrap();
            match mounted {
                Ok(m) => {
                    inner.mounts.insert(id, m);
                }
                Err(e) => {
                    if let Some(m) = inner.machines.get_mut(&id) {
                        m.state = ObservedState::Starting;
                    }
                    eprintln!("{}: mounting {id}: {e:#}", self.node);
                }
            }
        }
        Ok(())
    }

    fn next_seq(&self) -> u64 {
        let mut inner = self.inner.lock().unwrap();
        inner.seq += 1;
        inner.seq
    }

    /// The workspace mounted for a machine.
    /// The live moves out of here the last heartbeat asked for.
    pub fn live_moves(&self) -> BTreeMap<Uuid, MigrateOut> {
        self.inner.lock().unwrap().live_moves.clone()
    }

    /// Finish the live move asked for `machine`: its workspace handed over
    /// (checkpointed and released, as in the pause) and the move reported
    /// done at the next heartbeat.
    pub async fn finish_live_move(&self, machine: Uuid, pause_ms: u64) -> anyhow::Result<()> {
        let (out, mount) = {
            let mut inner = self.inner.lock().unwrap();
            let out = inner
                .live_moves
                .get(&machine)
                .cloned()
                .context("no live move asked for")?;
            (out, inner.mounts.remove(&machine))
        };
        if let (Some(d), Some(m)) = (&self.dwfsd, mount) {
            let seq = self.next_seq();
            d.unmount(m, seq).await?;
        }
        let mut inner = self.inner.lock().unwrap();
        inner.migrations.insert(
            machine,
            MigrationReport {
                attempt: out.attempt,
                outcome: MigrationOutcome::Done {
                    pause_ms: Some(pause_ms),
                },
            },
        );
        if let Some(m) = inner.machines.get_mut(&machine) {
            m.state = ObservedState::Stopped;
        }
        Ok(())
    }

    /// Fail the live move asked for `machine`: it runs on here.
    pub fn fail_live_move(&self, machine: Uuid, error: &str) -> anyhow::Result<()> {
        let mut inner = self.inner.lock().unwrap();
        let out = inner
            .live_moves
            .get(&machine)
            .cloned()
            .context("no live move asked for")?;
        inner.migrations.insert(
            machine,
            MigrationReport {
                attempt: out.attempt,
                outcome: MigrationOutcome::Failed {
                    error: error.into(),
                    restarted: false,
                },
            },
        );
        Ok(())
    }

    pub fn mount(&self, machine: Uuid) -> Option<dwfsd::FakeMount> {
        self.inner.lock().unwrap().mounts.get(&machine).cloned()
    }

    /// Checkpoints asked for, oldest first, with their links.
    pub fn checkpoints(&self) -> Vec<(Uuid, Option<CheckpointLink>)> {
        self.inner.lock().unwrap().checkpoints.clone()
    }

    /// Answer every checkpoint with a 409 saying `why` (a fenced lease).
    pub fn refuse_checkpoints(&self, why: &str) {
        self.inner.lock().unwrap().refuse_checkpoints = Some(why.into());
    }

    pub fn machines(&self) -> BTreeMap<Uuid, FakeMachine> {
        self.inner.lock().unwrap().machines.clone()
    }

    /// Commands it has run, oldest first.
    pub fn ran(&self) -> Vec<(Uuid, String)> {
        self.inner.lock().unwrap().ran.clone()
    }

    pub fn signals(&self) -> Vec<(Uuid, i32)> {
        self.inner.lock().unwrap().signals.clone()
    }

    pub fn trusted(&self) -> Vec<String> {
        self.inner.lock().unwrap().trusted.clone()
    }

    /// Report this machine as failed whenever it should run.
    pub fn fail(&self, machine: Uuid) {
        self.inner.lock().unwrap().fail.push(machine);
    }

    /// The host dies: it stops heartbeating, refuses connections, and every
    /// command's stream breaks.
    pub fn kill(&self) {
        let mut inner = self.inner.lock().unwrap();
        inner.down = true;
        inner.running.clear();
    }

    pub fn revive(&self) {
        self.inner.lock().unwrap().down = false;
    }

    pub fn is_down(&self) -> bool {
        self.inner.lock().unwrap().down
    }

    /// `anastro/host/1`.
    pub fn router(&self) -> Router {
        Router::new()
            .route("/v1/machines/{id}/exec", post(exec))
            .route("/v1/machines/{id}/signal", post(signal))
            .route("/v1/machines/{id}/checkpoint", post(checkpoint))
            .route("/v1/machines/{id}/terminal", axum::routing::get(terminal))
            .route("/v1/fs/diff", post(fs_diff))
            .route("/v1/fs/read", post(fs_read))
            .with_state(self.clone())
    }

    /// `Fs.Diff` requests asked of this host, in order.
    pub fn diffs(&self) -> Vec<DiffRequest> {
        self.inner.lock().unwrap().diffs.clone()
    }
}

/// Reading snapshots (§13.11): with the machine's mount if it's here, else
/// under RO leases in the catalog (with [`FakeHost::with_dwfs`]).
async fn readable(host: &FakeHost, machine: Option<Uuid>, snaps: &[&str]) -> Option<Response> {
    let mounted = machine.is_some_and(|m| host.inner.lock().unwrap().mounts.contains_key(&m));
    let d = host.dwfsd.as_ref().filter(|_| !mounted)?;
    for s in snaps {
        match d.read_only(s).await {
            Ok(Ok(())) => {}
            Ok(Err((status, why))) => {
                let status = StatusCode::from_u16(status).expect("a status");
                return Some(
                    (status, axum::Json(serde_json::json!({ "detail": why }))).into_response(),
                );
            }
            Err(e) => {
                return Some((StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}")).into_response());
            }
        }
    }
    None
}

/// No files behind it: an empty diff, with a line naming the snapshots.
async fn fs_diff(
    State(host): State<FakeHost>,
    axum::Json(req): axum::Json<DiffRequest>,
) -> Response {
    host.inner.lock().unwrap().diffs.push(req.clone());
    if let Some(refused) = readable(&host, req.machine, &[&req.from, &req.to]).await {
        return refused;
    }
    axum::Json(FsDiff {
        diff: format!("fake diff {}..{}\n", req.from, req.to),
        from: req.from,
        to: req.to,
        changes: Vec::new(),
        truncated: false,
    })
    .into_response()
}

/// Every snapshot is an empty root directory.
async fn fs_read(
    State(host): State<FakeHost>,
    axum::Json(req): axum::Json<ReadRequest>,
) -> Response {
    if let Some(refused) = readable(&host, req.machine, &[&req.fs_id]).await {
        return refused;
    }
    if !req.path.trim_matches('/').is_empty() {
        return (
            StatusCode::NOT_FOUND,
            axum::Json(serde_json::json!({ "detail": "no such file" })),
        )
            .into_response();
    }
    axum::Json(FsEntry {
        fs_id: req.fs_id,
        path: String::new(),
        kind: FsKind::Dir,
        size: 0,
        mode: 0o755,
        mtime: OffsetDateTime::UNIX_EPOCH,
        entries: Some(Vec::new()),
        content: None,
        truncated: false,
    })
    .into_response()
}

async fn exec(
    State(host): State<FakeHost>,
    Path(id): Path<Uuid>,
    axum::Json(req): axum::Json<ExecRequest>,
) -> Response {
    let script = {
        let mut inner = host.inner.lock().unwrap();
        match inner.machines.get_mut(&id) {
            Some(m) if m.state == ObservedState::Running => {
                m.last_activity = Some(OffsetDateTime::now_utc());
            }
            _ => return (StatusCode::NOT_FOUND, "no such running machine").into_response(),
        }
        inner.ran.push((id, req.command.clone()));
        if let Some(m) = inner.mounts.get_mut(&id) {
            m.dirty = true;
        }
        (host.scripts)(&req.command)
    };
    let (tx, mut rx) = mpsc::channel::<ExecEvent>(16);
    match script {
        Script::Exit {
            stdout,
            stderr,
            code,
        } => {
            for event in [
                (!stdout.is_empty()).then_some(ExecEvent::Stdout { data: stdout }),
                (!stderr.is_empty()).then_some(ExecEvent::Stderr { data: stderr }),
                Some(ExecEvent::Exit {
                    code: Some(code),
                    signal: None,
                }),
            ]
            .into_iter()
            .flatten()
            {
                tx.try_send(event).expect("room for a script");
            }
        }
        Script::Hang { stdout } => hang(&host, id, tx, stdout, false),
        Script::IgnoreSigint { stdout } => hang(&host, id, tx, stdout, true),
    }
    let lines = futures::stream::poll_fn(move |cx| rx.poll_recv(cx)).map(|e| {
        let mut line = serde_json::to_vec(&e).expect("exec events serialize");
        line.push(b'\n');
        Ok::<_, Infallible>(line)
    });
    Response::builder()
        .header("content-type", "application/x-ndjson")
        .body(Body::from_stream(lines))
        .expect("valid response")
}

fn hang(host: &FakeHost, id: Uuid, tx: mpsc::Sender<ExecEvent>, stdout: String, stubborn: bool) {
    tx.try_send(ExecEvent::Stdout { data: stdout }).ok();
    host.inner
        .lock()
        .unwrap()
        .running
        .entry(id)
        .or_default()
        .push((tx, stubborn));
}

async fn signal(
    State(host): State<FakeHost>,
    Path(id): Path<Uuid>,
    axum::Json(req): axum::Json<SignalRequest>,
) -> StatusCode {
    let mut inner = host.inner.lock().unwrap();
    inner.signals.push((id, req.signal));
    let running = inner.running.remove(&id).unwrap_or_default();
    let (ended, left): (Vec<_>, Vec<_>) = running
        .into_iter()
        .partition(|(_, stubborn)| !stubborn || req.signal == 9);
    for (tx, _) in ended {
        tx.try_send(ExecEvent::Exit {
            code: None,
            signal: Some(req.signal),
        })
        .ok();
    }
    if !left.is_empty() {
        inner.running.insert(id, left);
    }
    StatusCode::NO_CONTENT
}

/// The guest flushes, `dwfsd` commits (§13.7): 409 without a mount.
async fn checkpoint(
    State(host): State<FakeHost>,
    Path(id): Path<Uuid>,
    axum::Json(req): axum::Json<CheckpointRequest>,
) -> Response {
    let (mount, refused) = {
        let mut inner = host.inner.lock().unwrap();
        inner.checkpoints.push((id, req.link.clone()));
        (
            inner.mounts.get(&id).cloned(),
            inner.refuse_checkpoints.clone(),
        )
    };
    let Some(mut mount) = mount else {
        return (
            StatusCode::CONFLICT,
            "no workspace mounted for that machine",
        )
            .into_response();
    };
    if let Some(why) = refused {
        return (StatusCode::CONFLICT, why).into_response();
    }
    let seq = host.next_seq();
    let answer = match &host.dwfsd {
        Some(d) => match d.checkpoint(&mut mount, req.link.as_ref(), seq).await {
            Ok(Ok(c)) => c,
            Ok(Err(why)) => return (StatusCode::CONFLICT, why).into_response(),
            Err(e) => {
                return (StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}")).into_response();
            }
        },
        None => {
            let parent = mount.head.clone();
            if mount.dirty || parent.is_none() {
                mount.head = Some(format!("{:064x}", u128::from(seq)));
            }
            mount.dirty = false;
            anastro_agent_proto::Checkpointed {
                parent,
                snapshot: mount.head.clone().expect("set"),
            }
        }
    };
    host.inner.lock().unwrap().mounts.insert(id, mount);
    axum::Json(answer).into_response()
}

/// A terminal that echoes what it's sent, upper-cased so it's told apart.
async fn terminal(
    State(host): State<FakeHost>,
    Path(id): Path<Uuid>,
    mut req: Request<Body>,
) -> Response {
    let running = host
        .inner
        .lock()
        .unwrap()
        .machines
        .get(&id)
        .is_some_and(|m| m.state == ObservedState::Running);
    let wants = req
        .headers()
        .get("upgrade")
        .is_some_and(|v| v == anastro_agent_proto::TERMINAL_UPGRADE);
    if !running || !wants {
        return (StatusCode::BAD_REQUEST, "no terminal").into_response();
    }
    let on = hyper::upgrade::on(&mut req);
    tokio::spawn(async move {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let Ok(upgraded) = on.await else { return };
        let mut io = hyper_util::rt::TokioIo::new(upgraded);
        let mut buf = [0u8; 1024];
        while let Ok(n) = io.read(&mut buf).await {
            if n == 0 || io.write_all(&buf[..n].to_ascii_uppercase()).await.is_err() {
                break;
            }
        }
    });
    Response::builder()
        .status(StatusCode::SWITCHING_PROTOCOLS)
        .header("connection", "upgrade")
        .header("upgrade", anastro_agent_proto::TERMINAL_UPGRADE)
        .body(Body::empty())
        .expect("valid response")
}

/// `apid`'s way to the fake hosts: each stream is served in process.
#[derive(Clone, Default)]
pub struct FakeLink {
    hosts: Arc<Mutex<HashMap<String, FakeHost>>>,
    /// Who `apid` dials as: a control-plane node's endpoint.
    pub caller: Option<EndpointId>,
}

impl FakeLink {
    pub fn add(&self, host: &FakeHost) {
        self.hosts
            .lock()
            .unwrap()
            .insert(host.endpoint_id().to_string(), host.clone());
    }
}

impl HostLink for FakeLink {
    fn open<'a>(
        &'a self,
        endpoint_id: &'a str,
        _addrs: &'a [String],
    ) -> BoxFuture<'a, anyhow::Result<Box<dyn Io>>> {
        Box::pin(async move {
            let host = self
                .hosts
                .lock()
                .unwrap()
                .get(endpoint_id)
                .cloned()
                .with_context(|| format!("no host agent at {endpoint_id}"))?;
            anyhow::ensure!(!host.is_down(), "{}: connection refused", host.node);
            let (client, server) = tokio::io::duplex(64 << 10);
            let caller = self
                .caller
                .unwrap_or_else(|| SecretKey::generate().public());
            tokio::spawn(serve_http(server, Peer(caller), host.router()));
            Ok(Box::new(client) as Box<dyn Io>)
        })
    }
}

/// A spec for tests that build desired machines by hand.
pub fn spec(name: &str) -> MachineSpec {
    MachineSpec {
        name: name.into(),
        cpus: 1,
        memory_bytes: 1 << 30,
        disk_bytes: 10 << 30,
        environment: Environment::Base,
        env: BTreeMap::new(),
        workspace: None,
        slot: None,
    }
}
