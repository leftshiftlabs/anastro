//! The mounts on this host (§13.7, §13.11): per machine, an RW lease on its
//! branch, the volume, the FUSE mount, and two tasks: one renews the lease
//! (pausing writes when it can't, §13.7 `pause_after`), the other makes
//! committed snapshots Portable in order.
//!
//! A checkpoint is the flush barrier (`syncfs()` on the mount, after the
//! host agent's guest `sync`), the seal, and the head CAS with the
//! checkpoint link. The bounded snapshot object is published before that CAS
//! so the catalog can authenticate it; pack uploads, `RegisterLocations` and
//! `MarkPortable` follow in the background (§13.11: portability arrives
//! later). A forced move resumes from the last Portable snapshot, which is
//! how far back that lag reaches.
//!
//! An unmount takes the mount away, checkpoints and keeps the lease until
//! the uploads are done (at most [`DRAIN`]), so a graceful move never loses
//! work; mounting the same branch again meanwhile takes the volume back.
//! After a restart, a runner's local state for the branch resumes where it
//! was: seals that never committed are committed first, and the snapshots
//! the head still needs uploaded are queued.

use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant, SystemTime};

use anastro_agent_proto::dwfsd::{HandedOver, Mount, MountRequest};
use anastro_agent_proto::{CheckpointLink, Checkpointed, WorkspaceSpec};
use anastro_api_types::dwfs::{
    self as api, CommitOutcome, CommitSnapshot, LookupLocations, RegisterLocations,
};
use anastro_dwfs_engine::crypto::{KeyKind, KeyProvider, UnwrapRequest, VolumeKeys};
use anastro_dwfs_engine::ids::SnapshotId;
use anastro_dwfs_engine::pack::PackSize;
use anastro_dwfs_engine::transfer::{self, Export, Import};
use anastro_dwfs_engine::volume::{CacheLimits, DEFAULT_COMPACT_AT};
use anastro_dwfs_engine::{Mode, Owner, Volume, VolumeOptions, snapshot};
use axum::http::StatusCode;
use data_encoding::{BASE64, HEXLOWER};
use tokio::sync::Notify;
use uuid::Uuid;

use crate::control::{ControlPlane, Lease, status};
use crate::store::{self, Access, Keyd, LeaseCell, Locations, PresignedPuts, Renewed, lease_id};

/// How long an unmounted volume keeps its lease to finish uploading.
pub const DRAIN: Duration = Duration::from_secs(600);
const LOCATIONS_PER_CALL: usize = 5000;
/// About how much of a machine's local state one call carries.
const LOCAL_CHUNK: usize = 1 << 20;
// 64-byte hex IDs plus JSON framing must stay below apid's 2 MiB body limit.
const LOCATIONS_PER_LOOKUP: usize = 20_000;

/// How a volume reaches the kernel: FUSE on Linux ([`crate::fuse`]).
pub trait Frontend: Send + Sync {
    /// Make `path` a directory nothing is mounted on (a dead mount from a
    /// previous run is taken away).
    fn prepare(&self, path: &Path) -> anyhow::Result<()>;
    fn attach(
        &self,
        vol: Arc<Volume>,
        path: &Path,
        name: &str,
    ) -> anyhow::Result<Arc<dyn Attached>>;
}

pub trait Attached: Send + Sync {
    /// The flush barrier (§13.7): `syncfs()` on the mount, so whatever the
    /// kernel holds reaches the volume.
    fn sync(&self) -> anyhow::Result<()>;
    fn detach(&self) -> anyhow::Result<()>;
}

/// What the runner was started with.
#[derive(Debug, Clone)]
pub struct Settings {
    /// `/var/lib/anastro-vms/dwfs` on Anastro hosts (§13.6).
    pub state_dir: PathBuf,
    pub cache: CacheLimits,
    pub owner: Owner,
    pub pack_size: PackSize,
}

#[derive(Debug)]
pub struct RunError {
    pub status: StatusCode,
    pub detail: String,
}

impl RunError {
    pub(crate) fn new(status: StatusCode, detail: impl Into<String>) -> Self {
        Self {
            status,
            detail: detail.into(),
        }
    }

    pub(crate) fn internal(e: impl std::fmt::Display) -> Self {
        Self::new(StatusCode::INTERNAL_SERVER_ERROR, e.to_string())
    }

    /// The control plane's refusal, or 502 if it didn't answer.
    pub(crate) fn upstream(what: &str, e: anyhow::Error) -> Self {
        let status = match status(&e) {
            Some(s @ (StatusCode::CONFLICT | StatusCode::FORBIDDEN | StatusCode::NOT_FOUND)) => s,
            Some(StatusCode::SERVICE_UNAVAILABLE) => StatusCode::SERVICE_UNAVAILABLE,
            _ => StatusCode::BAD_GATEWAY,
        };
        Self::new(status, format!("{what}: {e:#}"))
    }
}

impl std::fmt::Display for RunError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.status, self.detail)
    }
}

impl From<tokio::task::JoinError> for RunError {
    fn from(e: tokio::task::JoinError) -> Self {
        Self::internal(e)
    }
}

impl From<anastro_dwfs_engine::Error> for RunError {
    fn from(e: anastro_dwfs_engine::Error) -> Self {
        Self::internal(format!("dwfs: {e}"))
    }
}

pub struct Mounted {
    machine: Mutex<Uuid>,
    spec: WorkspaceSpec,
    path: PathBuf,
    vol: Arc<Volume>,
    lease: LeaseCell,
    renewed: Option<Arc<Renewed>>,
    sink: Arc<PresignedPuts>,
    session: Mutex<Uuid>,
    attached: Mutex<Option<Arc<dyn Attached>>>,
    /// The branch head as last committed.
    head: Mutex<Option<SnapshotId>>,
    /// Sealed here but not committed (the CAS didn't answer), oldest first.
    uncommitted: Mutex<Vec<SnapshotId>>,
    /// Committed, not yet Portable, oldest first.
    queue: Mutex<VecDeque<SnapshotId>>,
    /// When each snapshot in `uncommitted` or `queue` was sealed; one sealed
    /// before this mount counts from `mounted`. Wall-clock time: a host
    /// asleep still owes the uploads.
    sealed_at: Mutex<HashMap<SnapshotId, SystemTime>>,
    mounted: SystemTime,
    paused: AtomicBool,
    fenced: AtomicBool,
    /// Handed to another host in a live move: read-only, the lease released.
    handed_over: AtomicBool,
    /// Its local state, on its way to a live move's target.
    export: Mutex<Option<Export>>,
    warm_cancel: Arc<AtomicBool>,
    releasing: Mutex<Option<Instant>>,
    wake: Notify,
    tasks: Mutex<Vec<tokio::task::JoinHandle<()>>>,
}

impl Mounted {
    pub fn volume(&self) -> &Arc<Volume> {
        &self.vol
    }

    pub(crate) fn lineage(&self) -> Uuid {
        self.lease.read().expect("lease").lineage
    }

    fn view(&self) -> Mount {
        Mount {
            machine: *self.machine.lock().expect("machine"),
            branch: self.spec.branch,
            epoch: self.epoch() as u64,
            head: self.head().map(|h| h.to_string()),
            session: *self.session.lock().expect("session"),
            paused: self.paused.load(Ordering::SeqCst),
            fenced: self.fenced.load(Ordering::SeqCst),
            handed_over: self.handed_over.load(Ordering::SeqCst),
            portability_lag_secs: self.portability_lag().map(|d| d.as_secs()),
        }
    }

    /// How long the oldest snapshot not yet Portable has waited since it
    /// was sealed.
    fn portability_lag(&self) -> Option<Duration> {
        if self.fenced.load(Ordering::SeqCst) || self.handed_over.load(Ordering::SeqCst) {
            return None;
        }
        // One lock at a time: `done_uploading` takes them the other way.
        let mut owed: Vec<SnapshotId> = self.queue.lock().expect("queue").iter().copied().collect();
        owed.extend(
            self.uncommitted
                .lock()
                .expect("uncommitted")
                .iter()
                .copied(),
        );
        let mut sealed = self.sealed_at.lock().expect("sealed_at");
        sealed.retain(|s, _| owed.contains(s));
        owed.iter()
            .map(|s| sealed.get(s).copied().unwrap_or(self.mounted))
            .min()
            .map(|t| t.elapsed().unwrap_or_default())
    }

    fn head(&self) -> Option<SnapshotId> {
        *self.head.lock().expect("head")
    }

    fn epoch(&self) -> i64 {
        self.lease.read().expect("lease").epoch
    }

    fn pause(&self, fenced: bool) {
        if fenced {
            self.vol.set_read_only();
            self.fenced.store(true, Ordering::SeqCst);
        } else {
            self.vol
                .set_paused(true)
                .expect("pausing a mounted read-write volume is infallible");
        }
        self.paused.store(true, Ordering::SeqCst);
    }

    fn attached(&self) -> Option<Arc<dyn Attached>> {
        self.attached.lock().expect("attached").clone()
    }

    fn stop_tasks(&self) {
        self.warm_cancel.store(true, Ordering::Relaxed);
        for t in self.tasks.lock().expect("tasks").drain(..) {
            t.abort();
        }
    }

    fn done_uploading(&self) -> bool {
        self.queue.lock().expect("queue").is_empty()
            && self.uncommitted.lock().expect("uncommitted").is_empty()
    }
}

pub struct Runner {
    pub(crate) cp: Arc<dyn ControlPlane>,
    frontend: Arc<dyn Frontend>,
    pub(crate) settings: Settings,
    pub(crate) handle: tokio::runtime::Handle,
    http: reqwest::Client,
    peers: RwLock<Option<Arc<crate::peer::PeerClient>>>,
    mounts: Mutex<HashMap<Uuid, Arc<Mounted>>>,
    /// Unmounted, keeping their leases until their uploads are done; by
    /// branch.
    draining: Mutex<HashMap<Uuid, Arc<Mounted>>>,
    /// Local state coming in from a live move's source, by branch.
    imports: Mutex<HashMap<Uuid, Import>>,
    ops: Mutex<HashMap<Uuid, Arc<tokio::sync::Mutex<()>>>>,
}

impl Runner {
    pub fn new(
        cp: Arc<dyn ControlPlane>,
        frontend: Arc<dyn Frontend>,
        settings: Settings,
    ) -> Arc<Self> {
        Arc::new(Self {
            cp,
            frontend,
            settings,
            handle: tokio::runtime::Handle::current(),
            http: reqwest::Client::new(),
            peers: RwLock::new(None),
            mounts: Mutex::default(),
            draining: Mutex::default(),
            imports: Mutex::default(),
            ops: Mutex::default(),
        })
    }

    pub(crate) fn peer_client(&self) -> Option<Arc<crate::peer::PeerClient>> {
        self.peers.read().expect("peers").clone()
    }

    pub fn enable_peers(&self, peers: Arc<crate::peer::PeerClient>) {
        *self.peers.write().expect("peers") = Some(peers);
    }

    /// One operation at a time per machine.
    async fn lock(&self, machine: Uuid) -> tokio::sync::OwnedMutexGuard<()> {
        let m = self
            .ops
            .lock()
            .expect("ops")
            .entry(machine)
            .or_default()
            .clone();
        m.lock_owned().await
    }

    pub(crate) fn mounted(&self, machine: Uuid) -> Option<Arc<Mounted>> {
        self.mounts.lock().expect("mounts").get(&machine).cloned()
    }

    pub fn get(&self, machine: Uuid) -> Option<Mount> {
        self.mounted(machine).map(|m| m.view())
    }

    pub fn list(&self) -> Vec<Mount> {
        let mut out: Vec<Mount> = self
            .mounts
            .lock()
            .expect("mounts")
            .values()
            .map(|m| m.view())
            .collect();
        out.sort_by_key(|m| m.machine);
        out
    }

    /// The machine's volume, for tests that write without a kernel.
    pub fn volume(&self, machine: Uuid) -> Option<Arc<Volume>> {
        self.mounted(machine).map(|m| m.vol.clone())
    }

    pub async fn mount(
        self: &Arc<Self>,
        machine: Uuid,
        req: MountRequest,
    ) -> Result<Mount, RunError> {
        let _op = self.lock(machine).await;
        let path = PathBuf::from(&req.path);
        if let Some(m) = self.mounted(machine) {
            if m.spec == req.workspace && m.path == path {
                return Ok(m.view());
            }
            tracing::info!(%machine, from = %m.spec.branch, to = %req.workspace.branch, "another branch: unmounting the old one");
            self.unmount_locked(&m, true).await?;
        }

        // One volume per branch on a runner: two would share its local state.
        let other = self
            .mounts
            .lock()
            .expect("mounts")
            .values()
            .find(|m| m.spec.branch == req.workspace.branch)
            .map(|m| *m.machine.lock().expect("machine"));
        if let Some(other) = other {
            return Err(RunError::new(
                StatusCode::CONFLICT,
                format!("the branch is mounted here for machine {other}"),
            ));
        }
        let draining = self
            .draining
            .lock()
            .expect("draining")
            .remove(&req.workspace.branch);
        let reused = match draining {
            Some(m) if !req.staged && m.spec == req.workspace && m.path == path => Some(m),
            Some(m) => {
                self.retire(&m).await;
                None
            }
            None => None,
        };
        let m = match reused {
            Some(m) => {
                tracing::info!(%machine, branch = %m.spec.branch, "taking back a volume still uploading");
                *m.releasing.lock().expect("releasing") = None;
                *m.machine.lock().expect("machine") = machine;
                m
            }
            None => {
                self.frontend
                    .prepare(&path)
                    .map_err(|e| RunError::internal(format!("{e:#}")))?;
                let lease = self
                    .cp
                    .acquire(req.workspace.branch)
                    .await
                    .map_err(|e| RunError::upstream("AcquireLease", e))?;
                let id = lease.id;
                match self
                    .open(
                        machine,
                        req.workspace.clone(),
                        path.clone(),
                        lease,
                        req.staged,
                    )
                    .await
                {
                    Ok(m) => m,
                    Err(e) => {
                        if let Err(e) = self.cp.release(id).await {
                            tracing::warn!(lease = %id, error = format!("{e:#}"), "releasing");
                        }
                        return Err(e);
                    }
                }
            }
        };

        let attached = {
            let (vol, path) = (m.vol.clone(), path.clone());
            let frontend = self.frontend.clone();
            let name = format!("dwfs:{machine}");
            tokio::task::spawn_blocking(move || frontend.attach(vol, &path, &name)).await?
        };
        let attached = match attached {
            Ok(a) => a,
            Err(e) => {
                self.drain(m);
                return Err(RunError::internal(format!("mounting: {e:#}")));
            }
        };
        *m.attached.lock().expect("attached") = Some(attached);
        *m.session.lock().expect("session") = Uuid::new_v4();
        self.mounts
            .lock()
            .expect("mounts")
            .insert(machine, m.clone());
        tracing::info!(%machine, branch = %m.spec.branch, epoch = m.epoch(), head = ?m.head(), path = %path.display(), "mounted");
        Ok(m.view())
    }

    /// The volume for a fresh lease, with what this runner's local state
    /// still owes the branch committed.
    async fn open(
        self: &Arc<Self>,
        machine: Uuid,
        spec: WorkspaceSpec,
        path: PathBuf,
        lease: Lease,
        staged: bool,
    ) -> Result<Arc<Mounted>, RunError> {
        if lease.org != spec.org
            || lease.workspace != spec.workspace
            || lease.branch != Some(spec.branch)
        {
            return Err(RunError::new(
                StatusCode::BAD_GATEWAY,
                "the lease is for another workspace than the spec's",
            ));
        }
        let wrapped = |w: &Option<String>, what: &str| {
            let w = w.as_deref().ok_or_else(|| {
                RunError::new(
                    StatusCode::SERVICE_UNAVAILABLE,
                    format!("the catalog has no wrapped {what} for this workspace yet"),
                )
            })?;
            BASE64
                .decode(w.as_bytes())
                .map_err(|_| RunError::new(StatusCode::BAD_GATEWAY, format!("wrapped {what}")))
        };
        let (lmk_w, ock_w) = (
            wrapped(&lease.wrapped_lmk, "LMK")?,
            wrapped(&lease.wrapped_ock, "OCK")?,
        );
        let keyd = Keyd(self.cp.clone());
        let mut keys = Vec::new();
        for (kind, wrapped) in [(KeyKind::Lmk, &lmk_w), (KeyKind::Ock, &ock_w)] {
            let k = keyd
                .unwrap(UnwrapRequest {
                    lease_token: &lease.token,
                    kind,
                    org: lease.org,
                    lineage: lease.lineage,
                    wrapped,
                })
                .await
                .map_err(|e| RunError::new(StatusCode::BAD_GATEWAY, format!("unwrapping: {e}")))?;
            keys.push(k);
        }
        let (ock, lmk) = (keys.pop().expect("ock"), keys.pop().expect("lmk"));

        let access = store::access(&lease).map_err(|e| RunError::internal(format!("{e:#}")))?;
        let renewed = match &access {
            Some(Access::S3 { credential, .. }) => Some(Renewed::new(credential)),
            _ => None,
        };
        let mut remote = access
            .as_ref()
            .map(|a| store::remote(a, lease.org, renewed.clone(), self.handle.clone()))
            .transpose()?;
        let head = lease
            .snapshot
            .as_deref()
            .map(str::parse::<SnapshotId>)
            .transpose()
            .map_err(|_| RunError::new(StatusCode::BAD_GATEWAY, "the lease's head"))?;
        let cell: LeaseCell = Arc::new(RwLock::new(lease.clone()));
        let peer_client = self.peers.read().expect("peers").clone();
        if let (Some(peer), Some(head)) = (peer_client, head)
            && let Some(r) = remote.take()
        {
            let hints = self
                .cp
                .snapshot(&head.to_string())
                .await
                .map(|s| s.providers)
                .unwrap_or_default();
            remote = Some(
                r.with_peers(Arc::new(crate::peer::Sources::new(
                    peer,
                    cell.clone(),
                    hints,
                )))
                .with_object_cache(&self.settings.state_dir),
            );
        }
        let locations = Arc::new(Locations {
            cp: self.cp.clone(),
            lease: cell.clone(),
            handle: self.handle.clone(),
        });

        let settings = self.settings.clone();
        let (org, lineage, branch, epoch) = (lease.org, lease.lineage, spec.branch, lease.epoch);
        self.imports.lock().expect("imports").remove(&branch);
        let (vol, owed) = tokio::task::spawn_blocking(move || {
            if staged {
                if transfer::install(&settings.state_dir, branch)? {
                    tracing::info!(%branch, "resuming the local state a live move brought");
                } else {
                    tracing::warn!(%branch, "a live move brought no complete local state; starting from the head");
                }
            } else {
                transfer::discard(&settings.state_dir, branch)?;
            }
            let opts = |base| VolumeOptions {
                state_dir: settings.state_dir.clone(),
                org,
                lineage,
                mode: Mode::ReadWrite {
                    branch,
                    epoch: epoch as u64,
                },
                base,
                keys: VolumeKeys::new(&lmk, Some(&ock)),
                remote: remote.clone(),
                locations: Some(locations.clone() as _),
                pack_size: settings.pack_size,
                cache: settings.cache,
                owner: settings.owner,
                compact_journal_at: DEFAULT_COMPACT_AT,
            };
            let local = Volume::local_head(&settings.state_dir, branch)?;
            if let Some(l) = local.filter(|l| Some(*l) != head) {
                let v = Volume::mount(opts(Some(l)))?;
                match descends(&v, l, head) {
                    Some(owed) => return Ok((v, owed)),
                    None => tracing::warn!(%branch, local = %l, ?head, "local state isn't ahead of the branch head; starting from the head"),
                }
            }
            Ok::<_, anastro_dwfs_engine::Error>((Volume::mount(opts(head))?, Vec::new()))
        })
        .await??;

        let m = Arc::new(Mounted {
            machine: Mutex::new(machine),
            spec,
            path,
            vol: Arc::new(vol),
            sink: Arc::new(PresignedPuts {
                cp: self.cp.clone(),
                lease: cell.clone(),
                http: self.http.clone(),
            }),
            lease: cell,
            renewed,
            session: Mutex::new(Uuid::nil()),
            attached: Mutex::new(None),
            head: Mutex::new(head),
            uncommitted: Mutex::new(owed),
            queue: Mutex::default(),
            sealed_at: Mutex::default(),
            mounted: SystemTime::now(),
            paused: AtomicBool::new(false),
            fenced: AtomicBool::new(false),
            handed_over: AtomicBool::new(false),
            export: Mutex::new(None),
            warm_cancel: Arc::new(AtomicBool::new(false)),
            releasing: Mutex::new(None),
            wake: Notify::new(),
            tasks: Mutex::default(),
        });
        warm(&m);
        if !m.uncommitted.lock().expect("uncommitted").is_empty() {
            tracing::info!(%machine, %branch, "committing seals from before a restart");
            self.commit_owed(&m, None).await?;
        }
        self.start_tasks(&m);
        Ok(m)
    }

    async fn stage_handoff(&self, m: &Mounted) -> anyhow::Result<bool> {
        let Some(peer) = self.peer_client() else {
            return Ok(false);
        };
        let lease = m.lease.read().expect("lease").clone();
        let Some(head) = m.head() else {
            return Ok(false);
        };
        let result = peer.stage(&lease, &head.to_string()).await;
        if let Err(e) = &result {
            tracing::warn!(branch=%m.spec.branch,error=%e,"peer staging failed; retaining upload duty");
        }
        result
    }

    /// The lease's renewals and the uploads, in the background.
    fn start_tasks(self: &Arc<Self>, m: &Arc<Mounted>) {
        let tasks = vec![
            tokio::spawn(self.clone().renew_loop(m.clone())),
            tokio::spawn(self.clone().replicate_loop(m.clone())),
        ];
        *m.tasks.lock().expect("tasks") = tasks;
    }

    /// Hand the workspace over for a live move (§9.6, §13.7), as
    /// [`anastro_agent_proto::dwfsd::Handover`] says: first, while the
    /// machine runs, everything committed so far made Portable; then, in the
    /// pause, the rest sealed, committed and uploaded here, in order, and
    /// the lease released for the target to take.
    pub async fn handover(
        self: &Arc<Self>,
        machine: Uuid,
        release: bool,
    ) -> Result<HandedOver, RunError> {
        let _op = self.lock(machine).await;
        let m = self.mounted(machine).ok_or_else(|| {
            RunError::new(StatusCode::NOT_FOUND, format!("no mount for {machine}"))
        })?;
        let t0 = Instant::now();
        let done = |m: &Mounted| HandedOver {
            head: m.head().map(|h| h.to_string()),
            ms: t0.elapsed().as_millis() as u64,
        };
        if m.handed_over.load(Ordering::SeqCst) {
            return Ok(done(&m));
        }
        if !release {
            self.checkpoint_locked(&m, None).await?;
            if self.stage_handoff(&m).await.unwrap_or(false) {
                return Ok(done(&m));
            }
            let deadline = Instant::now() + DRAIN;
            while !m.done_uploading() {
                if m.fenced.load(Ordering::SeqCst) {
                    return Err(RunError::new(StatusCode::CONFLICT, "the lease was fenced"));
                }
                if Instant::now() > deadline {
                    return Err(RunError::new(
                        StatusCode::GATEWAY_TIMEOUT,
                        "its snapshots didn't become Portable in time",
                    ));
                }
                m.wake.notify_one();
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            tracing::info!(%machine, branch = %m.spec.branch, head = ?m.head(), ms = t0.elapsed().as_millis() as u64, "portable, for a live move");
            return Ok(done(&m));
        }
        // This task uploads now, so nothing else may: the background loop
        // could be halfway through the same snapshot.
        let tasks = std::mem::take(&mut *m.tasks.lock().expect("tasks"));
        for t in tasks {
            t.abort();
            let _ = t.await;
        }
        let handed = async {
            self.checkpoint_locked(&m, None).await?;
            if self.stage_handoff(&m).await.unwrap_or(false) {
                return Ok(());
            }
            let queue: Vec<SnapshotId> = m.queue.lock().expect("queue").iter().copied().collect();
            for s in queue {
                self.replicate(&m, s)
                    .await
                    .map_err(|e| RunError::upstream("making it Portable", e))?;
                m.queue.lock().expect("queue").retain(|q| *q != s);
            }
            Ok::<_, RunError>(())
        }
        .await;
        if let Err(e) = handed {
            // The move is off: back to how it was.
            self.start_tasks(&m);
            return Err(e);
        }
        if let Err(e) = self.cp.release(lease_id(&m.lease)).await {
            m.pause(false);
            self.start_tasks(&m);
            return Err(RunError::upstream("ReleaseLease", e));
        }
        m.vol.set_read_only();
        m.handed_over.store(true, Ordering::SeqCst);
        m.paused.store(true, Ordering::SeqCst);
        tracing::info!(%machine, branch = %m.spec.branch, head = ?m.head(), ms = t0.elapsed().as_millis() as u64, "handed over");
        Ok(done(&m))
    }

    /// The next chunk of the machine's local state for a live move's target
    /// ([`anastro_agent_proto::dwfsd::LocalStateRequest`]); empty when
    /// there's no more for now.
    pub async fn export_local(
        self: &Arc<Self>,
        machine: Uuid,
        restart: bool,
        rest: bool,
    ) -> Result<Vec<u8>, RunError> {
        let _op = self.lock(machine).await;
        let m = self.mounted(machine).ok_or_else(|| {
            RunError::new(StatusCode::NOT_FOUND, format!("no mount for {machine}"))
        })?;
        if rest && !m.handed_over.load(Ordering::SeqCst) {
            return Err(RunError::new(
                StatusCode::CONFLICT,
                "the rest of its local state goes once it's handed over",
            ));
        }
        let vol = m.vol.clone();
        let current = m.export.lock().expect("export").take();
        let (export, chunk) = tokio::task::spawn_blocking(move || {
            let mut e = match current {
                Some(e) if !restart => e,
                _ if rest => {
                    return Err(anastro_dwfs_engine::Error::Other(
                        "no copy of its local state is under way".into(),
                    ));
                }
                _ => vol.export_local()?,
            };
            if rest && !e.is_finished() {
                e.finish(&vol)?;
            }
            let chunk = e.next_chunk(LOCAL_CHUNK)?;
            Ok((e, chunk))
        })
        .await?
        .map_err(|e| RunError::new(StatusCode::CONFLICT, format!("{e}")))?;
        *m.export.lock().expect("export") = Some(export);
        Ok(chunk)
    }

    /// A chunk of a branch's local state from a live move's source; true
    /// once all of it is in, for a `staged` mount to resume.
    pub async fn import_local(&self, branch: Uuid, chunk: bytes::Bytes) -> Result<bool, RunError> {
        let state_dir = self.settings.state_dir.clone();
        let current = self.imports.lock().expect("imports").remove(&branch);
        let (import, done) = tokio::task::spawn_blocking(move || {
            let mut i = current.unwrap_or_else(|| Import::new(&state_dir, branch));
            let done = i.apply(&chunk);
            (i, done)
        })
        .await?;
        let done = done?;
        self.imports.lock().expect("imports").insert(branch, import);
        Ok(done)
    }

    pub async fn checkpoint(
        self: &Arc<Self>,
        machine: Uuid,
        link: Option<CheckpointLink>,
    ) -> Result<Checkpointed, RunError> {
        let _op = self.lock(machine).await;
        let m = self.mounted(machine).ok_or_else(|| {
            RunError::new(StatusCode::NOT_FOUND, format!("no mount for {machine}"))
        })?;
        self.checkpoint_locked(&m, link).await
    }

    async fn checkpoint_locked(
        &self,
        m: &Arc<Mounted>,
        link: Option<CheckpointLink>,
    ) -> Result<Checkpointed, RunError> {
        if m.fenced.load(Ordering::SeqCst) {
            return Err(RunError::new(
                StatusCode::CONFLICT,
                "the lease was fenced: a newer writer holds the branch",
            ));
        }
        if m.handed_over.load(Ordering::SeqCst) {
            return Err(RunError::new(
                StatusCode::CONFLICT,
                "the workspace was handed over to another host",
            ));
        }
        let t0 = Instant::now();
        if let Some(a) = m.attached() {
            tokio::task::spawn_blocking(move || a.sync())
                .await?
                .map_err(|e| RunError::internal(format!("syncfs: {e:#}")))?;
        }
        let flushed = t0.elapsed();
        let vol = m.vol.clone();
        let sealed = tokio::task::spawn_blocking(move || vol.checkpoint()).await??;
        tracing::info!(
            branch = %m.spec.branch,
            snapshot = %sealed.snapshot_id,
            unchanged = sealed.unchanged,
            blocks = sealed.blocks_written,
            flush_ms = (flushed + sealed.flush).as_millis() as u64,
            seal_ms = sealed.seal.as_millis() as u64,
            "checkpoint sealed"
        );
        let before = m.head();
        if !sealed.unchanged {
            m.sealed_at
                .lock()
                .expect("sealed_at")
                .entry(sealed.snapshot_id)
                .or_insert_with(SystemTime::now);
            m.uncommitted
                .lock()
                .expect("uncommitted")
                .push(sealed.snapshot_id);
        }
        let owed = !m.uncommitted.lock().expect("uncommitted").is_empty();
        if owed {
            self.commit_owed(m, link).await?;
        } else if let (Some(link), Some(head)) = (link, before) {
            // Nothing changed: the link names the head (§14.5).
            self.commit(m, head, Some(link)).await?;
        }
        let after = m
            .head()
            .ok_or_else(|| RunError::internal("a checkpoint left the branch without a head"))?;
        Ok(Checkpointed {
            parent: before.map(|s| s.to_string()),
            snapshot: after.to_string(),
        })
    }

    /// Commit what's sealed and uncommitted, in order; the link goes with
    /// the last.
    async fn commit_owed(
        &self,
        m: &Arc<Mounted>,
        link: Option<CheckpointLink>,
    ) -> Result<(), RunError> {
        let owed = m.uncommitted.lock().expect("uncommitted").clone();
        for (i, s) in owed.iter().enumerate() {
            let link = (i + 1 == owed.len()).then(|| link.clone()).flatten();
            self.commit(m, *s, link).await?;
            m.uncommitted
                .lock()
                .expect("uncommitted")
                .retain(|u| u != s);
        }
        Ok(())
    }

    /// The head CAS (§13.9), with the checkpoint link in its transaction.
    async fn commit(
        &self,
        m: &Arc<Mounted>,
        snap: SnapshotId,
        link: Option<CheckpointLink>,
    ) -> Result<(), RunError> {
        m.vol
            .store()
            .publish_snapshot(&snap, m.sink.as_ref())
            .await
            .map_err(|e| RunError::upstream("publishing snapshot", e.into()))?;
        let (lease, org) = {
            let l = m.lease.read().expect("lease");
            (l.id, l.org)
        };
        let parent = m.head();
        let req = CommitSnapshot {
            lease,
            expected_parent: parent.filter(|p| *p != snap).map(|p| p.to_string()),
            epoch: m.epoch(),
            snapshot: snap.to_string(),
            manifest_key: format!("o/{org}/snap/{snap}"),
            format_version: Some(snapshot::format_version()),
            checkpoint_link: link.map(|l| api::CheckpointLink {
                thread: l.thread,
                entry: l.entry,
                machine: l.machine,
            }),
        };
        let r = self
            .cp
            .commit(m.spec.branch, &req)
            .await
            .map_err(|e| RunError::upstream("CommitSnapshot", e))?;
        match r.outcome {
            CommitOutcome::Ok => {
                if parent != Some(snap) {
                    *m.head.lock().expect("head") = Some(snap);
                    let mut q = m.queue.lock().expect("queue");
                    if !q.contains(&snap) {
                        q.push_back(snap);
                    }
                    m.wake.notify_one();
                }
                Ok(())
            }
            outcome => {
                tracing::error!(branch = %m.spec.branch, snapshot = %snap, ?outcome, head = ?r.head, epoch = r.epoch, "the head CAS failed: the snapshot is orphaned and the mount read-only");
                m.pause(true);
                Err(RunError::new(
                    StatusCode::CONFLICT,
                    format!(
                        "CommitSnapshot: {outcome:?} (head {:?}, epoch {})",
                        r.head, r.epoch
                    ),
                ))
            }
        }
    }

    pub async fn unmount(
        self: &Arc<Self>,
        machine: Uuid,
        checkpoint: bool,
    ) -> Result<Option<Checkpointed>, RunError> {
        let _op = self.lock(machine).await;
        match self.mounted(machine) {
            Some(m) => self.unmount_locked(&m, checkpoint).await,
            None => Ok(None),
        }
    }

    /// Checkpoint (unless fenced, or told not to), take the mount away,
    /// and let the lease go once the uploads are done. A checkpoint that
    /// fails for any other reason keeps the mount, for a retry.
    async fn unmount_locked(
        &self,
        m: &Arc<Mounted>,
        checkpoint: bool,
    ) -> Result<Option<Checkpointed>, RunError> {
        let handed_over = m.handed_over.load(Ordering::SeqCst);
        // Stop the kernel client before the last seal. A checkpoint before
        // detach can omit writes accepted while the kernel unmounts.
        self.detach(m).await?;
        let out = if checkpoint && !handed_over && !m.fenced.load(Ordering::SeqCst) {
            match self.checkpoint_locked(m, None).await {
                Ok(c) => Some(c),
                Err(_) if m.fenced.load(Ordering::SeqCst) => None,
                Err(e) => return Err(e),
            }
        } else {
            None
        };
        let machine = *m.machine.lock().expect("machine");
        self.mounts.lock().expect("mounts").remove(&machine);
        tracing::info!(%machine, branch = %m.spec.branch, "unmounted");
        let staged = if !handed_over && !m.fenced.load(Ordering::SeqCst) {
            self.stage_handoff(m).await.unwrap_or(false)
        } else {
            false
        };
        if staged && self.cp.release(lease_id(&m.lease)).await.is_ok() {
            m.stop_tasks();
        } else if handed_over {
            // Its lease is gone, and its uploads are done.
            m.stop_tasks();
        } else {
            self.drain(m.clone());
        }
        Ok(out)
    }

    async fn detach(&self, m: &Mounted) -> Result<(), RunError> {
        if let Some(a) = m.attached() {
            tokio::task::spawn_blocking(move || {
                a.sync()?;
                a.detach()
            })
            .await?
            .map_err(|e| RunError::internal(format!("unmounting: {e:#}")))?;
            *m.attached.lock().expect("attached") = None;
        }
        Ok(())
    }

    /// Release the lease once the volume's uploads are done.
    fn drain(&self, m: Arc<Mounted>) {
        *m.releasing.lock().expect("releasing") = Some(Instant::now());
        m.wake.notify_one();
        self.draining
            .lock()
            .expect("draining")
            .insert(m.spec.branch, m);
    }

    /// Stop a draining volume now (its uploads wait for the next mount of
    /// the branch), so another can open its local state.
    async fn retire(&self, m: &Arc<Mounted>) {
        tracing::warn!(branch = %m.spec.branch, "dropping a volume still uploading, for another mount of its branch");
        let tasks = std::mem::take(&mut *m.tasks.lock().expect("tasks"));
        for t in tasks {
            t.abort();
            let _ = t.await;
        }
        self.release(m).await;
    }

    async fn release(&self, m: &Arc<Mounted>) {
        let id = lease_id(&m.lease);
        if let Err(e) = self.cp.release(id).await {
            tracing::warn!(lease = %id, error = format!("{e:#}"), "releasing the lease");
        }
        tracing::info!(branch = %m.spec.branch, lease = %id, "released");
    }

    async fn renew_loop(self: Arc<Self>, m: Arc<Mounted>) {
        let mut last_ok = Instant::now();
        loop {
            let (every, pause_after, id) = {
                let l = m.lease.read().expect("lease");
                (
                    Duration::from_secs(l.renew_every_secs.max(1)),
                    Duration::from_secs(l.pause_after_secs.max(1)),
                    l.id,
                )
            };
            let remaining = || {
                let expires = m.lease.read().expect("lease").expires_at;
                let ttl = (expires - time::OffsetDateTime::now_utc())
                    .try_into()
                    .unwrap_or(Duration::ZERO);
                pause_after.saturating_sub(last_ok.elapsed()).min(ttl)
            };
            let sleep = if m.paused.load(Ordering::SeqCst) {
                every
            } else {
                every.min(remaining())
            };
            tokio::time::sleep(sleep).await;
            let left = remaining();
            if left.is_zero() {
                m.pause(false);
            }
            // A stalled authorization/network call must not keep a mount
            // writable beyond pause_after or the signed lease's expiry.
            let renewed =
                tokio::time::timeout(if left.is_zero() { every } else { left }, self.cp.renew(id))
                    .await;
            let renewed =
                renewed.unwrap_or_else(|_| Err(anyhow::anyhow!("lease renewal timed out")));
            match renewed {
                Ok(l) => {
                    if let (Some(r), Ok(Some(Access::S3 { credential, .. }))) =
                        (&m.renewed, store::access(&l))
                    {
                        r.set(&credential);
                    }
                    {
                        let mut cur = m.lease.write().expect("lease");
                        let (lmk, ock) = (cur.wrapped_lmk.take(), cur.wrapped_ock.take());
                        *cur = l;
                        cur.wrapped_lmk = cur.wrapped_lmk.take().or(lmk);
                        cur.wrapped_ock = cur.wrapped_ock.take().or(ock);
                    }
                    last_ok = Instant::now();
                    if m.paused.load(Ordering::SeqCst) && !m.fenced.load(Ordering::SeqCst) {
                        match m.vol.set_paused(false) {
                            Ok(()) => {
                                m.paused.store(false, Ordering::SeqCst);
                                tracing::info!(branch = %m.spec.branch, "lease renewed: writable again");
                            }
                            Err(error) => {
                                tracing::error!(branch = %m.spec.branch, %error, "lease renewed but the volume remains fenced");
                            }
                        }
                    }
                }
                Err(e)
                    if matches!(
                        status(&e),
                        Some(
                            StatusCode::CONFLICT
                                | StatusCode::NOT_FOUND
                                | StatusCode::FORBIDDEN
                                | StatusCode::UNAUTHORIZED
                        )
                    ) =>
                {
                    tracing::error!(branch = %m.spec.branch, error = format!("{e:#}"), "fenced: the mount is read-only");
                    m.pause(true);
                    m.wake.notify_one();
                    return;
                }
                Err(e) => {
                    tracing::warn!(branch = %m.spec.branch, error = format!("{e:#}"), "renewing the lease");
                    if remaining().is_zero() && !m.paused.load(Ordering::SeqCst) {
                        tracing::warn!(branch = %m.spec.branch, "no renewal for pause_after: the mount is read-only until one succeeds");
                        m.vol
                            .set_paused(true)
                            .expect("pausing a mounted read-write volume is infallible");
                        m.paused.store(true, Ordering::SeqCst);
                    }
                }
            }
        }
    }

    /// Upload, register and mark Portable each committed snapshot in order;
    /// once the volume is unmounted and nothing's left, release the lease.
    async fn replicate_loop(self: Arc<Self>, m: Arc<Mounted>) {
        loop {
            match self.unportable(&m).await {
                Ok(chain) => {
                    let mut q = m.queue.lock().expect("queue");
                    let rest: Vec<_> = q.drain(..).filter(|s| !chain.contains(s)).collect();
                    q.extend(chain);
                    q.extend(rest);
                    break;
                }
                Err(e) => {
                    tracing::warn!(branch = %m.spec.branch, error = format!("{e:#}"), "finding what the head still needs uploaded");
                    if m.fenced.load(Ordering::SeqCst) {
                        break;
                    }
                    tokio::time::sleep(Duration::from_secs(5)).await;
                }
            }
        }
        let mut backoff = Duration::from_secs(1);
        let mut said = None;
        loop {
            let releasing = *m.releasing.lock().expect("releasing");
            let fenced = m.fenced.load(Ordering::SeqCst);
            if let Some(since) = releasing
                && (fenced || m.done_uploading() || since.elapsed() > DRAIN)
            {
                if !fenced && !m.done_uploading() {
                    tracing::error!(branch = %m.spec.branch, "stopping upload retries with incomplete snapshots; leaving the lease to expire for recovery");
                }
                if self.claim(&m) {
                    if let Some(renew) = m.tasks.lock().expect("tasks").first() {
                        renew.abort();
                    }
                    // Incomplete uploads must look like a lost writer, not
                    // a graceful release: a different runner must rewind to
                    // Portable instead of mounting missing ciphertext.
                    if m.done_uploading() && !fenced {
                        self.release(&m).await;
                    }
                    return;
                }
                // Mounted again meanwhile.
                continue;
            }
            let next = m.queue.lock().expect("queue").front().copied();
            let Some(s) = next.filter(|_| !fenced) else {
                tokio::select! {
                    () = m.wake.notified() => {}
                    () = tokio::time::sleep(Duration::from_secs(5)) => {}
                }
                continue;
            };
            match self.replicate(&m, s).await {
                Ok(()) => {
                    m.queue.lock().expect("queue").retain(|q| *q != s);
                    backoff = Duration::from_secs(1);
                    said = None;
                    tracing::info!(branch = %m.spec.branch, snapshot = %s, "portable");
                }
                Err(e) => {
                    let e = format!("{e:#}");
                    if said.as_ref() != Some(&e) {
                        tracing::warn!(branch = %m.spec.branch, snapshot = %s, error = e, "making a snapshot portable");
                        said = Some(e);
                    }
                    tokio::select! {
                        () = m.wake.notified() => {}
                        () = tokio::time::sleep(backoff) => {}
                    }
                    backoff = (backoff * 2).min(Duration::from_secs(60));
                }
            }
        }
    }

    /// Wait for an unmounted branch's final snapshot to become Portable.
    /// Workstation processes must not exit while they still owe upload duty.
    pub async fn finish_uploads(&self, branch: Uuid) -> Result<(), RunError> {
        let m = self
            .draining
            .lock()
            .expect("draining")
            .get(&branch)
            .cloned();
        let Some(m) = m else { return Ok(()) };
        let deadline = Instant::now() + DRAIN;
        loop {
            if m.fenced.load(Ordering::SeqCst) || Instant::now() >= deadline {
                return Err(RunError::new(
                    StatusCode::CONFLICT,
                    "the final snapshot could not become Portable",
                ));
            }
            let portable = match m.head() {
                Some(head) => self
                    .cp
                    .snapshot(&head.to_string())
                    .await
                    .map(|s| s.portable)
                    .unwrap_or(false),
                None => false,
            };
            if m.done_uploading() && portable {
                self.cp
                    .release(lease_id(&m.lease))
                    .await
                    .map_err(|e| RunError::upstream("ReleaseLease", e))?;
                self.claim(&m);
                m.stop_tasks();
                return Ok(());
            }
            m.wake.notify_one();
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    /// Take a draining volume out of the list, to release it; false if it
    /// was mounted again.
    fn claim(&self, m: &Arc<Mounted>) -> bool {
        let mut d = self.draining.lock().expect("draining");
        if d.get(&m.spec.branch).is_some_and(|x| Arc::ptr_eq(x, m)) {
            d.remove(&m.spec.branch);
            true
        } else {
            false
        }
    }

    /// Snapshots from the head back that aren't Portable, oldest first.
    async fn unportable(&self, m: &Mounted) -> anyhow::Result<Vec<SnapshotId>> {
        let mut chain = Vec::new();
        let mut cur = m.head();
        while let Some(s) = cur {
            let snap = self.cp.snapshot(&s.to_string()).await?;
            if snap.portable {
                break;
            }
            chain.push(s);
            cur = snap.parent.as_deref().map(str::parse).transpose()?;
        }
        chain.reverse();
        Ok(chain)
    }

    async fn replicate(&self, m: &Mounted, s: SnapshotId) -> anyhow::Result<()> {
        let up = m.vol.store().upload(&s, m.sink.as_ref()).await?;
        let lease = lease_id(&m.lease);
        let mut locations: Vec<api::Location> = up
            .locations
            .iter()
            .map(|l| api::Location {
                id: HEXLOWER.encode(&l.id),
                pack: l.pack_id.to_string(),
                offset: l.offset,
                len: l.len,
            })
            .collect();
        let mut existing = std::collections::HashSet::new();
        for chunk in locations.chunks(LOCATIONS_PER_LOOKUP) {
            let found = self
                .cp
                .lookup(&LookupLocations {
                    lease,
                    ids: chunk.iter().map(|location| location.id.clone()).collect(),
                })
                .await?;
            existing.extend(found.locations.into_iter().map(|location| location.id));
        }
        locations.retain(|location| !existing.contains(&location.id));
        for pack in locations.chunk_by(|a, b| a.pack == b.pack) {
            for chunk in pack.chunks(LOCATIONS_PER_CALL) {
                self.cp
                    .register(&RegisterLocations {
                        lease,
                        locations: chunk.to_vec(),
                    })
                    .await?;
            }
        }
        self.cp.mark_portable(&s.to_string(), lease).await
    }

    /// At shutdown: detach, then seal and commit what each mount has (no guest
    /// flush: the host agent isn't asking). Leases stay: a restarted
    /// runner takes them up again. Return false while a frontend still needs
    /// this process to serve it; callers must retry before exiting.
    pub async fn shutdown(self: &Arc<Self>) -> bool {
        let mut detached = true;
        let mounts: Vec<_> = self
            .mounts
            .lock()
            .expect("mounts")
            .values()
            .cloned()
            .collect();
        for m in mounts {
            let machine = *m.machine.lock().expect("machine");
            let _op = self.lock(machine).await;
            if let Err(e) = self.detach(&m).await {
                tracing::warn!(%machine, error = %e, "unmounting at shutdown; keeping writer alive for retry");
                detached = false;
                continue;
            }
            match tokio::time::timeout(Duration::from_secs(20), self.checkpoint_locked(&m, None))
                .await
            {
                Ok(Ok(_)) => {}
                Ok(Err(e)) => tracing::warn!(%machine, error = %e, "checkpoint at shutdown"),
                Err(_) => tracing::warn!(%machine, "checkpoint at shutdown timed out"),
            }
            m.stop_tasks();
        }
        detached
    }
}

/// The chain of local seals from `local` back to `head`, oldest first, if
/// `local` descends from it.
fn descends(v: &Volume, local: SnapshotId, head: Option<SnapshotId>) -> Option<Vec<SnapshotId>> {
    let mut chain = vec![local];
    let mut cur = local;
    for _ in 0..10_000 {
        let parent = v.store().read_snapshot(&cur).ok()?.header.parent;
        if parent == head {
            chain.reverse();
            return Some(chain);
        }
        cur = parent?;
        chain.push(cur);
    }
    None
}

/// Fetches what the head's writer touched last (its prefetch hints, §13.7)
/// in the background, so the first commands after a move don't wait on the
/// store. Demand reads don't wait for it.
fn warm(mounted: &Arc<Mounted>) {
    let hints = mounted.vol.prefetch_hints().to_vec();
    if hints.is_empty() {
        return;
    }
    let vol = mounted.vol.clone();
    let cancelled = mounted.warm_cancel.clone();
    let _task = tokio::task::spawn_blocking(move || {
        let t = Instant::now();
        match vol.warm_with(
            &hints,
            anastro_dwfs_engine::volume::WarmLimits::default(),
            &cancelled,
        ) {
            Ok(report) if report.stop == anastro_dwfs_engine::volume::WarmStop::Complete => {
                tracing::info!(
                    items = report.items,
                    blocks = report.blocks,
                    bytes = report.bytes,
                    ms = t.elapsed().as_millis() as u64,
                    "fetched the prefetch hints"
                );
            }
            Ok(report) => tracing::warn!(
                stop = ?report.stop,
                items = report.items,
                blocks = report.blocks,
                bytes = report.bytes,
                ms = t.elapsed().as_millis() as u64,
                "prefetch warm-up stopped at its safety budget; the validated mount remains usable"
            ),
            Err(e) => tracing::warn!(error = %e, "fetching the prefetch hints"),
        }
    });
}
