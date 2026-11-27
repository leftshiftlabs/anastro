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
//!
//! Commands and terminals are the guest agent's sessions
//! ([`anastro_guest::session`]), in [`FakeGuests`] that hosts can share: a
//! live move ([`FakeHost::finish_live_move`]) ends the source's streams with
//! `moved`, and the target attaches to the same sessions (§9.6).

pub mod dwfsd;

use std::collections::{BTreeMap, HashMap};
use std::convert::Infallible;
use std::sync::{Arc, Mutex};

use anastro_agent_proto::dwfsd::{DiffRequest, ReadRequest};
use anastro_agent_proto::{
    CheckpointLink, CheckpointRequest, DesiredState, Environment, ExecAttach, ExecEvent,
    ExecRequest, FileWritten, Heartbeat, HeartbeatResponse, Inventory, MachineSpec, MigrateOut,
    MigrationOutcome, MigrationReport, ObservedMachine, ObservedState, RegisterRequest,
    RegisterResponse, Resources, SignalRequest, WriteFile, node_proof_message, terminal as frames,
};
use anastro_api::agent::{HostLink, Io};
use anastro_api_types::machines::{
    FsDiff, FsDirEntry, FsEntry, FsGrep, FsKind, FsMatch, FsMatchRange,
};
use anastro_guest::files::sha256_hex;
use anastro_guest::session::{
    Attachment, BoxFuture as GuestFuture, Control, End, Item, Kind, STDERR, STDOUT, Session,
    Sessions,
};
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
use tokio::sync::{mpsc, oneshot};
use tower::ServiceExt;
use uuid::Uuid;

/// What a fake process is told.
enum Msg {
    Signal(i32),
    /// Print this and exit with the code ([`FakeGuests::finish`]).
    Finish {
        stdout: String,
        code: i32,
    },
}

struct Proc {
    tx: mpsc::UnboundedSender<Msg>,
    /// A terminal's keystrokes.
    keys: Option<mpsc::UnboundedSender<Vec<u8>>>,
}

impl Control for Proc {
    fn signal(&self, signal: i32) -> Result<(), String> {
        let _ = self.tx.send(Msg::Signal(signal));
        Ok(())
    }

    fn close(&self) {
        let _ = self.tx.send(Msg::Signal(9));
    }

    fn write<'a>(&'a self, bytes: &'a [u8]) -> GuestFuture<'a, std::io::Result<()>> {
        if let Some(k) = &self.keys {
            let _ = k.send(bytes.to_vec());
        }
        Box::pin(async { Ok(()) })
    }
}

/// The guests of fake machines: each one's sessions, which go with it when
/// it live-moves between hosts that share these.
#[derive(Clone, Default)]
pub struct FakeGuests {
    guests: Arc<Mutex<HashMap<Uuid, Guest>>>,
    /// Output each exec keeps, if not the guest agent's.
    buffer: Option<usize>,
}

struct Guest {
    sessions: Sessions,
    /// Running commands, to finish them.
    execs: Vec<mpsc::UnboundedSender<Msg>>,
}

impl FakeGuests {
    /// Guests whose commands keep only `exec` bytes of their output.
    pub fn with_buffer(exec: usize) -> Self {
        Self {
            guests: Arc::default(),
            buffer: Some(exec),
        }
    }

    fn sessions(&self, machine: Uuid) -> Sessions {
        self.guests
            .lock()
            .unwrap()
            .entry(machine)
            .or_insert_with(|| Guest {
                sessions: match self.buffer {
                    Some(n) => Sessions::with_buffers(n, anastro_guest::session::TERMINAL_BUFFER),
                    None => Sessions::default(),
                },
                execs: Vec::new(),
            })
            .sessions
            .clone()
    }

    /// Every command still running in the machine prints `stdout` and exits
    /// with `code`.
    pub fn finish(&self, machine: Uuid, stdout: &str, code: i32) {
        if let Some(g) = self.guests.lock().unwrap().get_mut(&machine) {
            g.execs.retain(|tx| {
                tx.send(Msg::Finish {
                    stdout: stdout.into(),
                    code,
                })
                .is_ok()
            });
        }
    }

    /// How many sessions the machine's guest holds.
    pub fn sessions_in(&self, machine: Uuid) -> usize {
        self.guests
            .lock()
            .unwrap()
            .get(&machine)
            .map_or(0, |g| g.sessions.len())
    }
}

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
    /// The streams of commands and terminals through this host, by machine:
    /// a send says the machine moved, dropping breaks them (the host died).
    streams: HashMap<Uuid, Vec<oneshot::Sender<()>>>,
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
    /// Files saved in each machine's workspace, by path.
    files: BTreeMap<(Uuid, String), Vec<u8>>,
    diffs: Vec<DiffRequest>,
    /// Live moves out the last heartbeat asked for (§9.6), by machine.
    live_moves: BTreeMap<Uuid, MigrateOut>,
    /// And how they ended, reported from then on.
    migrations: BTreeMap<Uuid, MigrationReport>,
    /// Portability lags to report, by machine.
    lags: BTreeMap<Uuid, u64>,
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
    guests: FakeGuests,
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
                max_machines: None,
                capabilities: Vec::new(),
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
            guests: FakeGuests::default(),
        }
    }

    /// Lease, commit and link in the real catalog, as this host's `dwfsd`
    /// (its runner is the host agent's endpoint).
    pub fn with_dwfs(mut self, db: anastro_db::Db) -> Self {
        self.dwfsd = Some(dwfsd::Dwfsd {
            db,
            runner: self.endpoint_id().to_string(),
            store: Arc::new(dwfs_control::store::MemoryStore::new()),
        });
        self
    }

    /// Machines' guests shared with other hosts, so live moves keep their
    /// commands and terminals.
    pub fn with_guests(mut self, guests: FakeGuests) -> Self {
        self.guests = guests;
        self
    }

    pub fn guests(&self) -> &FakeGuests {
        &self.guests
    }

    /// Register a stream through this host: resolves `Ok` if the machine
    /// moves off it, `Err` if the host dies.
    fn stream_for(&self, machine: Uuid) -> oneshot::Receiver<()> {
        let (tx, rx) = oneshot::channel();
        self.inner
            .lock()
            .unwrap()
            .streams
            .entry(machine)
            .or_default()
            .push(tx);
        rx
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
                        portability_lag_secs: inner.lags.get(id).copied(),
                    })
                    .collect(),
                free: Resources {
                    cpus: self.inventory.cpus.saturating_sub(used.0),
                    memory_bytes: self.inventory.memory_bytes.saturating_sub(used.1),
                    disk_bytes: self.inventory.disk_bytes,
                },
                hardware: None,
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
        // Its guest's connections here end: the streams say it moved.
        for tx in inner.streams.remove(&machine).unwrap_or_default() {
            let _ = tx.send(());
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

    /// Report this machine's workspace as `secs` behind on its uploads, or
    /// all Portable (None).
    pub fn lag(&self, machine: Uuid, secs: Option<u64>) {
        let mut inner = self.inner.lock().unwrap();
        match secs {
            Some(s) => inner.lags.insert(machine, s),
            None => inner.lags.remove(&machine),
        };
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
        inner.streams.clear();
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
            .route("/v1/machines/{id}/exec/{session}/attach", post(attach))
            .route("/v1/machines/{id}/signal", post(signal))
            .route("/v1/machines/{id}/checkpoint", post(checkpoint))
            .route("/v1/machines/{id}/terminal", axum::routing::get(terminal))
            .route("/v1/machines/{id}/browser", axum::routing::get(browser))
            .route("/v1/machines/{id}/files", axum::routing::put(write_file))
            .route("/v1/fs/diff", post(fs_diff))
            .route("/v1/fs/read", post(fs_read))
            .with_state(self.clone())
    }

    /// A file in the machine's workspace, as saves left it.
    pub fn file(&self, machine: Uuid, path: &str) -> Option<Vec<u8>> {
        let inner = self.inner.lock().unwrap();
        inner.files.get(&(machine, path.to_owned())).cloned()
    }

    /// Change a file in the machine's workspace, as a command would.
    pub fn put_file(&self, machine: Uuid, path: &str, content: &[u8]) {
        let mut inner = self.inner.lock().unwrap();
        inner
            .files
            .insert((machine, path.to_owned()), content.to_vec());
        if let Some(m) = inner.mounts.get_mut(&machine) {
            m.dirty = true;
        }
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

/// Every snapshot is an empty root directory; a search of it finds one
/// file, named for what was searched, and a content search one line of it.
async fn fs_read(
    State(host): State<FakeHost>,
    axum::Json(req): axum::Json<ReadRequest>,
) -> Response {
    if let Some(refused) = readable(&host, req.machine, &[&req.fs_id]).await {
        return refused;
    }
    if let Some(g) = req.grep {
        let end = g.pattern.encode_utf16().count() as u32;
        return axum::Json(FsGrep {
            fs_id: req.fs_id,
            matches: vec![FsMatch {
                path: format!("found/{}", g.pattern),
                line: 1,
                text: g.pattern,
                ranges: vec![FsMatchRange { start: 0, end }],
            }],
            truncated: false,
        })
        .into_response();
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
        entries: Some(
            req.search
                .map(|q| FsDirEntry {
                    name: format!("found/{q}"),
                    kind: FsKind::File,
                    size: 0,
                })
                .into_iter()
                .collect(),
        ),
        content: None,
        truncated: false,
    })
    .into_response()
}

fn running_here(host: &FakeHost, id: Uuid) -> bool {
    let mut inner = host.inner.lock().unwrap();
    match inner.machines.get_mut(&id) {
        Some(m) if m.state == ObservedState::Running => {
            m.last_activity = Some(OffsetDateTime::now_utc());
            true
        }
        _ => false,
    }
}

async fn exec(
    State(host): State<FakeHost>,
    Path(id): Path<Uuid>,
    axum::Json(req): axum::Json<ExecRequest>,
) -> Response {
    if !running_here(&host, id) {
        return (StatusCode::NOT_FOUND, "no such running machine").into_response();
    }
    let sessions = host.guests.sessions(id);
    let session = req
        .session
        .clone()
        .unwrap_or_else(|| Uuid::new_v4().to_string());
    let (tx, rx) = mpsc::unbounded_channel();
    let proc = Arc::new(Proc {
        tx: tx.clone(),
        keys: None,
    });
    let started = sessions.start(&session, Kind::Exec, || Ok((proc as Arc<dyn Control>, ())));
    let Ok((s, ())) = started else {
        return (StatusCode::CONFLICT, "that session exists").into_response();
    };
    let script = {
        let mut inner = host.inner.lock().unwrap();
        inner.ran.push((id, req.command.clone()));
        if let Some(m) = inner.mounts.get_mut(&id) {
            m.dirty = true;
        }
        (host.scripts)(&req.command)
    };
    if let Some(g) = host.guests.guests.lock().unwrap().get_mut(&id) {
        g.execs.push(tx);
    }
    let att = s.attach([0, 0]);
    tokio::spawn(run_script(s, script, rx));
    stream(&host, id, att, Vec::new())
}

/// A command in the fake guest, from its start to its end.
async fn run_script(session: Arc<Session>, script: Script, mut rx: mpsc::UnboundedReceiver<Msg>) {
    let exit =
        |code: Option<i32>, signal: Option<i32>| End::Exec(vec![ExecEvent::Exit { code, signal }]);
    let (stdout, stubborn) = match script {
        Script::Exit {
            stdout,
            stderr,
            code,
        } => {
            session.push(STDOUT, stdout.into_bytes()).await;
            session.push(STDERR, stderr.into_bytes()).await;
            session.end(exit(Some(code), None));
            return;
        }
        Script::Hang { stdout } => (stdout, false),
        Script::IgnoreSigint { stdout } => (stdout, true),
    };
    session.push(STDOUT, stdout.into_bytes()).await;
    while let Some(msg) = rx.recv().await {
        match msg {
            Msg::Signal(signal) if !stubborn || signal == 9 => {
                session.end(exit(None, Some(signal)));
                return;
            }
            Msg::Signal(_) => {}
            Msg::Finish { stdout, code } => {
                for line in stdout.split_inclusive('\n') {
                    session.push(STDOUT, line.as_bytes().to_vec()).await;
                }
                session.end(exit(Some(code), None));
                return;
            }
        }
    }
}

/// A session's output through this host as exec events, until it ends, the
/// machine moves (`moved`, with how far it got) or the host dies.
fn stream(host: &FakeHost, machine: Uuid, mut att: Attachment, first: Vec<ExecEvent>) -> Response {
    let mut gone = host.stream_for(machine);
    let (tx, mut rx) = mpsc::channel::<ExecEvent>(16);
    tokio::spawn(async move {
        for e in first {
            if tx.send(e).await.is_err() {
                return;
            }
        }
        loop {
            let events = tokio::select! {
                item = att.next() => match item {
                    Some(Item::Output { stream, data }) => {
                        let data = String::from_utf8_lossy(&data).into_owned();
                        vec![if stream == STDERR {
                            ExecEvent::Stderr { data }
                        } else {
                            ExecEvent::Stdout { data }
                        }]
                    }
                    Some(Item::Lost([stdout, stderr])) => vec![ExecEvent::Lost { stdout, stderr }],
                    Some(Item::End(End::Exec(events))) => {
                        for e in events {
                            let _ = tx.send(e).await;
                        }
                        return;
                    }
                    Some(Item::End(End::Terminal)) | None => return,
                },
                moved = &mut gone => {
                    if moved.is_ok() {
                        let [stdout, stderr] = att.position();
                        let _ = tx.send(ExecEvent::Moved { stdout, stderr }).await;
                    }
                    return;
                }
            };
            for e in events {
                if tx.send(e).await.is_err() {
                    return;
                }
            }
        }
    });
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

/// An exec's session again, after a live move.
async fn attach(
    State(host): State<FakeHost>,
    Path((id, session)): Path<(Uuid, String)>,
    axum::Json(from): axum::Json<ExecAttach>,
) -> Response {
    if !running_here(&host, id) {
        return (StatusCode::NOT_FOUND, "no such running machine").into_response();
    }
    let Some(s) = host.guests.sessions(id).get(&session) else {
        return (StatusCode::GONE, "no such session").into_response();
    };
    let att = s.attach([from.stdout, from.stderr]);
    let [stdout, stderr] = att.start();
    let lost = ExecEvent::Lost {
        stdout: stdout - from.stdout,
        stderr: stderr - from.stderr,
    };
    let first = if stdout > from.stdout || stderr > from.stderr {
        vec![lost]
    } else {
        Vec::new()
    };
    stream(&host, id, att, first)
}

async fn signal(
    State(host): State<FakeHost>,
    Path(id): Path<Uuid>,
    axum::Json(req): axum::Json<SignalRequest>,
) -> StatusCode {
    host.inner.lock().unwrap().signals.push((id, req.signal));
    let _ = host.guests.sessions(id).signal_execs(req.signal);
    StatusCode::NO_CONTENT
}

/// The guest replaces the file (§13.11): 409 if it doesn't hold what
/// `expected_sha256` says.
async fn write_file(
    State(host): State<FakeHost>,
    Path(id): Path<Uuid>,
    axum::Json(req): axum::Json<WriteFile>,
) -> Response {
    if !running_here(&host, id) {
        return (StatusCode::NOT_FOUND, "no such running machine").into_response();
    }
    let Ok(content) = data_encoding::BASE64.decode(req.content.as_bytes()) else {
        return (StatusCode::BAD_REQUEST, "not base64").into_response();
    };
    let mut inner = host.inner.lock().unwrap();
    let key = (id, req.path.clone());
    if let Some(expected) = &req.expected_sha256
        && inner.files.get(&key).map(|f| sha256_hex(f)).as_ref() != Some(expected)
    {
        return (
            StatusCode::PRECONDITION_FAILED,
            "the file changed since it was read",
        )
            .into_response();
    }
    let sha256 = sha256_hex(&content);
    inner.files.insert(key, content);
    if let Some(m) = inner.mounts.get_mut(&id) {
        m.dirty = true;
    }
    axum::Json(FileWritten { sha256 }).into_response()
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

#[derive(serde::Deserialize)]
struct TerminalQuery {
    session: Option<String>,
    offset: Option<u64>,
}

/// A browser whose DevTools sockets answer every command with its method
/// and the socket's path.
async fn browser(
    State(host): State<FakeHost>,
    Path(id): Path<Uuid>,
    mut req: Request<Body>,
) -> Response {
    let wants = req
        .headers()
        .get("upgrade")
        .is_some_and(|v| v == anastro_agent_proto::BROWSER_UPGRADE);
    if !running_here(&host, id) || !wants {
        return (StatusCode::BAD_REQUEST, "no browser").into_response();
    }
    let on = hyper::upgrade::on(&mut req);
    tokio::spawn(async move {
        use futures::{SinkExt, StreamExt};
        use tokio_tungstenite::tungstenite::Message;
        let Ok(upgraded) = on.await else { return };
        let io = hyper_util::rt::TokioIo::new(upgraded);
        let mut path = String::new();
        // Tungstenite's callback type, not ours, has the large error.
        #[allow(clippy::result_large_err)]
        let record = |req: &tokio_tungstenite::tungstenite::handshake::server::Request, res| {
            path = req.uri().path().to_owned();
            Ok(res)
        };
        let Ok(mut ws) = tokio_tungstenite::accept_hdr_async(io, record).await else {
            return;
        };
        while let Some(Ok(Message::Text(t))) = ws.next().await {
            let cmd: serde_json::Value = serde_json::from_str(t.as_str()).unwrap_or_default();
            let answer = serde_json::json!({
                "id": cmd["id"],
                "result": { "method": cmd["method"], "path": path },
            });
            if ws.send(Message::text(answer.to_string())).await.is_err() {
                break;
            }
        }
    });
    Response::builder()
        .status(StatusCode::SWITCHING_PROTOCOLS)
        .header("connection", "upgrade")
        .header("upgrade", anastro_agent_proto::BROWSER_UPGRADE)
        .header(anastro_agent_proto::DEVTOOLS_PATH, "/devtools/browser/fake")
        .body(Body::empty())
        .expect("valid response")
}

/// A terminal that echoes what it's sent, upper-cased so it's told apart.
/// With a session it's the guest's, framed, and goes on across a live move,
/// until it's sent `exit\n`.
async fn terminal(
    State(host): State<FakeHost>,
    Path(id): Path<Uuid>,
    axum::extract::Query(q): axum::extract::Query<TerminalQuery>,
    mut req: Request<Body>,
) -> Response {
    let wants = req
        .headers()
        .get("upgrade")
        .is_some_and(|v| v == anastro_agent_proto::TERMINAL_UPGRADE);
    if !running_here(&host, id) || !wants {
        return (StatusCode::BAD_REQUEST, "no terminal").into_response();
    }
    let on = hyper::upgrade::on(&mut req);
    let ok = |framed: bool| {
        let mut resp = Response::builder()
            .status(StatusCode::SWITCHING_PROTOCOLS)
            .header("connection", "upgrade")
            .header("upgrade", anastro_agent_proto::TERMINAL_UPGRADE);
        if framed {
            resp = resp.header(frames::FRAMES, "1");
        }
        resp.body(Body::empty()).expect("valid response")
    };
    let Some(session) = q.session else {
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
        return ok(false);
    };
    let sessions = host.guests.sessions(id);
    let s = match q.offset {
        Some(_) => match sessions.get(&session) {
            Some(s) => s,
            None => return (StatusCode::GONE, "no such session").into_response(),
        },
        None => {
            let (tx, mut rx) = mpsc::unbounded_channel();
            let (ktx, mut keys) = mpsc::unbounded_channel::<Vec<u8>>();
            let proc = Arc::new(Proc {
                tx,
                keys: Some(ktx),
            });
            let Ok((s, ())) = sessions.start(&session, Kind::Terminal, || {
                Ok((proc as Arc<dyn Control>, ()))
            }) else {
                return (StatusCode::CONFLICT, "that session exists").into_response();
            };
            tokio::spawn({
                let s = s.clone();
                let host = host.clone();
                async move {
                    loop {
                        tokio::select! {
                            // `exit` ends the shell.
                            Some(k) = keys.recv() => {
                                if k == b"exit\n" {
                                    break;
                                }
                                // Typing may change files, as a shell's commands do.
                                if let Some(m) = host.inner.lock().unwrap().mounts.get_mut(&id) {
                                    m.dirty = true;
                                }
                                s.push(STDOUT, k.to_ascii_uppercase()).await;
                            }
                            _ = rx.recv() => break,
                        }
                    }
                    s.end(End::Terminal);
                }
            });
            s
        }
    };
    let mut att = s.attach([q.offset.unwrap_or(0), 0]);
    let mut gone = host.stream_for(id);
    tokio::spawn(async move {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let Ok(upgraded) = on.await else { return };
        let (mut rd, mut wr) = tokio::io::split(hyper_util::rt::TokioIo::new(upgraded));
        let control = s.control().clone();
        let input = async move {
            let mut buf = [0u8; 1024];
            loop {
                match rd.read(&mut buf).await {
                    Ok(0) | Err(_) => return,
                    Ok(n) => {
                        let _ = control.write(&buf[..n]).await;
                    }
                }
            }
        };
        let output = async {
            loop {
                tokio::select! {
                    item = att.next() => match item {
                        Some(Item::Output { data, .. }) => {
                            if wr.write_all(&frames::encode(frames::DATA, &data)).await.is_err() {
                                return;
                            }
                        }
                        Some(Item::Lost(_)) => {}
                        Some(Item::End(_)) | None => return,
                    },
                    moved = &mut gone => {
                        if moved.is_ok() {
                            let _ = wr.write_all(&frames::moved(att.position()[STDOUT])).await;
                        }
                        return;
                    }
                }
            }
        };
        tokio::select! {
            // `apid` hung up: the shell goes.
            () = input => s.control().close(),
            () = output => {}
        }
        let _ = wr.shutdown().await;
    });
    ok(true)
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

    /// Lets go of the hosts. Each holds `apid`'s state, which holds this
    /// link, so a test must call this for its database pool to be freed.
    pub fn clear(&self) {
        self.hosts.lock().unwrap().clear();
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
        capabilities: Vec::new(),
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
