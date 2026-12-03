//! The machines on this host, kept as the control plane wants them (§14.2).
//!
//! Each heartbeat's answer is the full desired set; [`Manager::converge`]
//! moves every machine toward its entry, one operation at a time per machine,
//! and destroys machines that aren't listed. A machine is a directory on
//! `vm_disk` (its record, its writable disk, the sockets of its processes),
//! one `cloud-hypervisor` and one `virtiofsd`. Its record says what it should
//! be, so a host agent that restarts adopts the VMs that are still running
//! rather than restarting them.
//!
//! The guest sees (the guest image's half of this contract):
//! - `/dev/vda`: the guest image's root filesystem, read-only;
//! - `/dev/vdb`: the machine's own disk, ext4 labeled `anastro-rw`, kept
//!   while it's stopped (the writable layer over the root);
//! - virtio-fs tag `workspace`: the machine's workspace (§13.15): the
//!   host's `dwfsd` mounts its branch there before the machine boots, and
//!   checkpoints and unmounts it once the machine is stopped;
//! - vsock CID 3, the guest agent listening on port
//!   [`anastro_agent_proto::guest::VSOCK_PORT`];
//! - `eth0` configured by the kernel's `ip=` (address, gateway, DNS), and
//!   `anastro.machine=<id>` on the command line.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anastro_agent_proto::dwfsd::MountRequest;
use anastro_agent_proto::{
    DesiredMachine, DesiredState, Environment, MachineSpec, MigrateIn, MigrateOut,
    MigrationOutcome, MigrationReport, ObservedMachine, ObservedState, Resources, WorkspaceSpec,
};
use anyhow::{Context, bail};
use serde::{Deserialize, Serialize};
use time::OffsetDateTime;
use tokio::sync::mpsc;
use uuid::Uuid;

use crate::ch::{self, Ch};
use crate::dwfsd::Dwfsd;
use crate::guest;
use crate::net::{Network, Port};
use crate::supervise::{Supervisor, Unit};

/// How long a booted guest has to answer the host agent.
const GUEST_READY: Duration = Duration::from_secs(120);
/// How long a guest has to power off when asked, before it's stopped.
const GRACE: Duration = Duration::from_secs(20);
/// How long a mount `dwfsd` answers 503 is tried again before the start fails.
const MOUNT_UNAVAILABLE: Duration = Duration::from_secs(10);
const RECORD: &str = "machine.json";
/// Where a machine saved across a reboot keeps its VM (§9.6).
const SAVED: &str = "saved";
/// Longest a guest connection that ended waits to learn whether the live
/// move under way went through.
const MOVE_SETTLES: Duration = Duration::from_secs(120);
/// How often the heartbeat asks `dwfsd` how far behind each workspace's
/// uploads are, and how long it waits for the answer.
const LAG_EVERY: Duration = Duration::from_secs(10);
const LAG_WITHIN: Duration = Duration::from_secs(1);

/// What a machine boots: the guest image (a Nix package with a kernel and a
/// root filesystem; §14). A directory holding `kernel`, `rootfs` (a raw
/// filesystem image), and optionally `initrd` and `cmdline` (kernel
/// arguments the image needs, e.g. `root=/dev/vda ro init=…`).
#[derive(Debug, Clone)]
pub struct GuestImage {
    pub kernel: PathBuf,
    pub initrd: Option<PathBuf>,
    pub rootfs: PathBuf,
    pub cmdline: String,
}

impl GuestImage {
    pub fn load(dir: &Path) -> anyhow::Result<Self> {
        Self::load_rooted(dir, None)
    }

    /// [`GuestImage::load`] from a store of its own at `root`, whose
    /// symlinks name paths inside it (§14.2, [`crate::envs`]).
    pub fn load_rooted(dir: &Path, root: Option<&Path>) -> anyhow::Result<Self> {
        let at = |f: &str| match root {
            Some(root) => crate::envs::rooted(root, dir.join(f)),
            None => Ok(dir.join(f)),
        };
        let kernel = at("kernel")?;
        // `rootfs.img` is what nix/guest builds; plain `rootfs` too.
        let rootfs = match at("rootfs.img")? {
            p if p.exists() => p,
            p => Some(at("rootfs")?).filter(|r| r.exists()).unwrap_or(p),
        };
        for f in [&kernel, &rootfs] {
            anyhow::ensure!(f.exists(), "guest image: no {}", f.display());
        }
        let initrd = Some(at("initrd")?).filter(|p| p.exists());
        let cmdline = match std::fs::read_to_string(dir.join("cmdline")) {
            Ok(s) => s.trim().to_owned(),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => "root=/dev/vda ro".into(),
            Err(e) => return Err(e).context("guest image: cmdline"),
        };
        Ok(Self {
            kernel,
            initrd,
            rootfs,
            cmdline,
        })
    }
}

#[derive(Debug, Clone)]
pub struct Settings {
    pub tart: Option<crate::tart::Tart>,
    pub devices: crate::devices::Devices,
    /// On `node.worker.vm_disk`: `machines/<id>/` per machine.
    pub vm_dir: PathBuf,
    /// Each machine's workspace is `<workspaces>/<id>`, shared into it with
    /// virtio-fs: `dwfsd`'s FUSE mount of its branch, or a plain directory
    /// for a machine without one (§13.15).
    pub workspaces: PathBuf,
    /// The host's `dwfsd`; without it, a machine with a workspace can't
    /// start.
    pub dwfsd: Option<Dwfsd>,
    pub guest: Option<GuestImage>,
    /// Where `Environment::Nix` machines' images come from; without it they
    /// fail to start.
    pub nix: Option<Arc<crate::envs::NixEnvs>>,
    pub cloud_hypervisor: String,
    pub virtiofsd: String,
    /// `virtiofsd --sandbox`: `namespace` (the default), `chroot` or `none`.
    pub virtiofsd_sandbox: String,
    /// The user `cloud-hypervisor` runs as; root without it.
    pub vm_user: Option<String>,
    /// Without it (tests, a host without networking) machines get no NIC.
    pub net: Option<Network>,
    /// What all machines together may use.
    pub capacity: Resources,
}

/// What the host agent keeps of a machine on disk.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct Record {
    pub(crate) machine_id: Uuid,
    pub(crate) generation: u64,
    pub(crate) state: DesiredState,
    pub(crate) spec: MachineSpec,
    /// Its place on the bridge: the spec's (the machine's own, §9.6), or
    /// one this host picked. Changed only while it doesn't run.
    pub(crate) slot: u32,
    /// Its tap. None: `antap<slot>`, as host agents before live moves named
    /// it.
    #[serde(default)]
    pub(crate) tap: Option<String>,
    /// What the running VM was booted with, if it runs.
    pub(crate) booted: Option<MachineSpec>,
    /// The `dwfsd` mount its `virtiofsd` shares, while it's mounted: a new
    /// session means the one the VM sees is dead.
    #[serde(default)]
    pub(crate) session: Option<Uuid>,
    /// Live-moving here (§9.6): not booted, but taken from the host named.
    #[serde(default)]
    pub(crate) incoming: Option<MigrateIn>,
    /// Live-moved away by this attempt: it runs elsewhere now.
    #[serde(default)]
    pub(crate) moved_out: Option<Uuid>,
    /// Saved across a reboot (§9.6): its next start restores the VM in
    /// `saved/` rather than booting it.
    #[serde(default)]
    pub(crate) saved: Option<Saved>,
    /// Its own CA for the package firewall (`docs/package-firewall.md`):
    /// certificate then key, PEM. Made the first time it boots with the
    /// egress proxy on, and kept, live moves included.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) egress_ca: Option<String>,
    /// The running VM was booted trusting it.
    #[serde(default)]
    pub(crate) egress_trusted: bool,
}

/// What a saved VM was, to restore it only into what it left.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct Saved {
    /// What it was booted with.
    pub(crate) spec: MachineSpec,
    /// Its guest image's root filesystem, which the guest goes on reading.
    pub(crate) rootfs: PathBuf,
    /// The Cloud Hypervisor that saved it.
    pub(crate) hypervisor: String,
}

impl Record {
    pub(crate) fn tap(&self) -> String {
        self.tap
            .clone()
            .unwrap_or_else(|| format!("antap{}", self.slot))
    }
}

/// A live move out under way: its attempt, and how to call it off.
struct Migrating {
    attempt: Uuid,
    cancel: tokio::sync::watch::Sender<bool>,
}

/// A running machine's workspace mount, as `dwfsd` reports it.
enum Share {
    /// The mount its `virtiofsd` shares; `hold` while its lease can't be
    /// renewed.
    Live { hold: bool },
    /// The mount its `virtiofsd` shares, whose lease was fenced: it's
    /// read-only for good (§13.7).
    Fenced,
    /// `dwfsd` holds no mount for it, or a newer one.
    Lost,
    /// No workspace, or no answer from `dwfsd`.
    Unknown,
}

#[derive(Debug, Clone)]
struct Status {
    state: ObservedState,
    generation: u64,
    error: Option<String>,
    last_activity: Option<OffsetDateTime>,
    failures: u32,
    retry_at: Option<Instant>,
}

pub struct Machine {
    pub id: Uuid,
    dir: PathBuf,
    record: Mutex<Record>,
    status: Mutex<Status>,
    /// One lifecycle operation at a time; a live move holds it throughout.
    op: Arc<tokio::sync::Mutex<()>>,
    /// The live move out under way.
    migrating: Mutex<Option<Migrating>>,
    /// How its last live move ended here, for the heartbeat (§9.6).
    migration: Mutex<Option<MigrationReport>>,
    /// Its tap is up: the firewall lets it through.
    tapped: AtomicBool,
    /// The running execs' signal senders (`POST /signal`).
    execs: Mutex<HashMap<u64, mpsc::UnboundedSender<i32>>>,
    /// How many times this host agent booted it: secrets are delivered
    /// again for each boot (§19.6).
    boots: AtomicU64,
    /// Held for writing while a boot's `[[rebuild]]` hooks run; commands
    /// wait on it (§13.5, [`crate::hooks`]).
    pub hooks: Arc<tokio::sync::RwLock<()>>,
    hooks_task: Mutex<Option<tokio::task::JoinHandle<()>>>,
    /// The manager's [`Manager::changed`].
    changed: Arc<tokio::sync::Notify>,
}

static EXEC_IDS: AtomicU64 = AtomicU64::new(0);

impl Machine {
    pub fn macos(&self) -> bool {
        self.record.lock().expect("record").spec.environment == Environment::Macos
    }

    pub fn vsock(&self) -> PathBuf {
        self.dir.join(if self.macos() {
            "guest.sock"
        } else {
            "vsock.sock"
        })
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn boots(&self) -> u64 {
        self.boots.load(Ordering::Relaxed)
    }

    fn api(&self) -> Ch {
        Ch::new(self.dir.join("api.sock"))
    }

    fn vm_unit(&self) -> String {
        format!("anastro-vm-{}", self.id)
    }

    fn fs_unit(&self) -> String {
        format!("anastro-vfs-{}", self.id)
    }

    pub fn state(&self) -> ObservedState {
        self.status.lock().expect("status").state
    }

    pub fn boot_workspace(&self) -> Option<WorkspaceSpec> {
        let r = self.record.lock().expect("record");
        r.booted.as_ref().unwrap_or(&r.spec).workspace.clone()
    }

    pub fn workspace(&self) -> Option<WorkspaceSpec> {
        self.record.lock().expect("record").spec.workspace.clone()
    }

    /// The environment every process in it gets (`MachineSpec.env`).
    pub fn env(&self) -> BTreeMap<String, String> {
        self.record.lock().expect("record").spec.env.clone()
    }

    /// A command, terminal or service did something (idle spin-down, §14.2).
    pub fn touch(&self) {
        self.status.lock().expect("status").last_activity = Some(OffsetDateTime::now_utc());
    }

    /// Register a running exec for signals; dropped with the guard.
    pub fn exec_started(self: &Arc<Self>) -> (ExecGuard, mpsc::UnboundedReceiver<i32>) {
        let id = EXEC_IDS.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = mpsc::unbounded_channel();
        self.execs.lock().expect("execs").insert(id, tx);
        (
            ExecGuard {
                machine: self.clone(),
                id,
            },
            rx,
        )
    }

    /// How many execs run in it.
    pub fn execs(&self) -> usize {
        self.execs.lock().expect("execs").len()
    }

    /// Send `signal` to every running exec; how many there were.
    pub fn signal(&self, signal: i32) -> usize {
        let execs = self.execs.lock().expect("execs");
        execs.values().filter(|tx| tx.send(signal).is_ok()).count()
    }

    /// Whether it live-moved off this host: once a move under way has ended
    /// (its guest's connections here end as it goes), whether it went. A
    /// connection that ends for that resumes on the new host (§9.6).
    pub async fn moved_away(&self) -> bool {
        let deadline = Instant::now() + MOVE_SETTLES;
        while self.migrating.lock().expect("migrating").is_some() && Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        self.record.lock().expect("record").moved_out.is_some()
    }

    fn set(&self, f: impl FnOnce(&mut Status)) {
        let changed = {
            let mut s = self.status.lock().expect("status");
            let before = s.state;
            f(&mut s);
            s.state != before
        };
        if changed {
            self.changed.notify_one();
        }
    }

    pub(crate) fn record(&self) -> Record {
        self.record.lock().expect("record").clone()
    }

    /// Change its record, and save it.
    pub(crate) fn update(&self, f: impl FnOnce(&mut Record)) -> anyhow::Result<()> {
        f(&mut self.record.lock().expect("record"));
        self.save()
    }

    /// Its place on the bridge.
    pub(crate) fn port(&self, net: &Network) -> Option<Port> {
        let r = self.record.lock().expect("record");
        net.port(r.slot, self.id, Some(&r.tap()))
    }

    pub(crate) fn disk(&self) -> PathBuf {
        self.dir.join("rw.img")
    }

    pub(crate) fn api_client(&self) -> Ch {
        self.api()
    }

    pub(crate) fn op(&self) -> Arc<tokio::sync::Mutex<()>> {
        self.op.clone()
    }

    pub(crate) fn report(&self, attempt: Uuid, outcome: MigrationOutcome) {
        *self.migration.lock().expect("migration") = Some(MigrationReport { attempt, outcome });
        self.changed.notify_one();
    }

    pub(crate) fn set_running(&self, generation: u64) {
        self.set(|s| {
            s.state = ObservedState::Running;
            s.generation = generation;
            s.error = None;
            s.failures = 0;
            s.retry_at = None;
        });
        self.touch();
    }

    pub(crate) fn set_stopped(&self) {
        self.set(|s| s.state = ObservedState::Stopped);
    }

    fn save(&self) -> anyhow::Result<()> {
        let record = self.record.lock().expect("record").clone();
        std::fs::create_dir_all(&self.dir)?;
        anastro_iroh_transport::write_atomic(
            &self.dir.join(RECORD),
            &serde_json::to_vec_pretty(&record)?,
            0o644,
        )
        .with_context(|| format!("writing {}", self.dir.join(RECORD).display()))
    }
}

pub struct ExecGuard {
    machine: Arc<Machine>,
    id: u64,
}

impl Drop for ExecGuard {
    fn drop(&mut self) {
        self.machine.execs.lock().expect("execs").remove(&self.id);
    }
}

pub struct Manager {
    settings: Settings,
    supervisor: Supervisor,
    machines: Mutex<BTreeMap<Uuid, Arc<Machine>>>,
    /// Firewall updates, one at a time.
    net_lock: tokio::sync::Mutex<()>,
    device_lock: tokio::sync::Mutex<()>,
    /// The host's routed networks the firewall was last loaded with.
    #[cfg(target_os = "linux")]
    routed: Mutex<Vec<String>>,
    /// Git credentials and secrets for the machines (§19), once the agent
    /// has a control-plane link.
    secrets: std::sync::OnceLock<Arc<crate::secrets::Delivery>>,
    /// How a live move reaches its target (§9.6), once there's an endpoint.
    dialer: std::sync::OnceLock<Arc<dyn crate::migrate::Dial>>,
    /// The host is going down, its machines saved: nothing starts again.
    stopping: AtomicBool,
    /// Rung when a machine's state or a live move's outcome changes, so the
    /// agent heartbeats then rather than at its next interval.
    changed: Arc<tokio::sync::Notify>,
    lags: Mutex<Lags>,
}

/// What `dwfsd` last said of its mounts' portability lags.
#[derive(Default, Clone)]
struct Lags {
    asked: Option<Instant>,
    answered: Option<Instant>,
    by_machine: HashMap<Uuid, u64>,
}

impl Manager {
    /// Load every machine on disk, adopting the VMs still running.
    pub async fn open(settings: Settings, supervisor: Supervisor) -> anyhow::Result<Arc<Self>> {
        let root = settings.vm_dir.join("machines");
        std::fs::create_dir_all(&root).with_context(|| format!("creating {}", root.display()))?;
        std::fs::create_dir_all(&settings.workspaces)?;
        let manager = Arc::new(Self {
            settings,
            supervisor,
            machines: Mutex::default(),
            net_lock: tokio::sync::Mutex::new(()),
            device_lock: tokio::sync::Mutex::new(()),
            #[cfg(target_os = "linux")]
            routed: Mutex::new(Vec::new()),
            secrets: std::sync::OnceLock::new(),
            dialer: std::sync::OnceLock::new(),
            stopping: AtomicBool::new(false),
            changed: Arc::default(),
            lags: Mutex::default(),
        });
        #[cfg(target_os = "linux")]
        if let Some(net) = &manager.settings.net {
            net.up().await.context("setting up the machines' bridge")?;
        }
        for entry in std::fs::read_dir(&root)? {
            let dir = entry?.path();
            let record: Record = match std::fs::read(dir.join(RECORD))
                .map_err(anyhow::Error::from)
                .and_then(|b| Ok(serde_json::from_slice(&b)?))
            {
                Ok(r) => r,
                Err(e) => {
                    tracing::error!(dir = %dir.display(), error = format!("{e:#}"), "unreadable machine record; leaving it");
                    continue;
                }
            };
            let m = Arc::new(Machine::new(dir, record, manager.changed.clone()));
            let alive = manager.alive(&m).await;
            if alive {
                tracing::info!(machine = %m.id, "adopted a running VM");
                // A live move here that finished as the last host agent went.
                if m.record().incoming.is_some() {
                    m.update(|r| {
                        r.incoming = None;
                        r.booted = Some(r.spec.clone());
                    })?;
                }
                m.tapped.store(true, Ordering::Relaxed);
                let generation = m.record.lock().expect("record").generation;
                m.set(|s| {
                    s.state = ObservedState::Running;
                    s.generation = generation;
                    s.last_activity = Some(OffsetDateTime::now_utc());
                });
            } else if manager.settings.tart.is_some()
                && (manager.supervisor.running(&m.vm_unit()).await || m.record().session.is_some())
            {
                // A lost SSH tunnel is not a stopped VM. Keep its disk and
                // runner alive so reconciliation can reconnect and checkpoint.
                m.set(|s| s.state = ObservedState::Starting);
            } else {
                // Whatever is left of it goes; it starts again if it should run.
                manager.release(&m).await;
            }
            manager.machines.lock().expect("machines").insert(m.id, m);
        }
        manager.firewall().await?;
        Ok(manager)
    }

    pub fn machine_dwfsd(&self, id: Uuid) -> Option<Dwfsd> {
        if let Some(m) = self.get(id)
            && m.macos()
        {
            return Some(Dwfsd::new(m.dir.join("dwfsd.sock")));
        }
        self.settings.dwfsd.clone()
    }

    pub fn dwfsd(&self) -> Option<&Dwfsd> {
        self.settings.dwfsd.as_ref()
    }

    pub fn get(&self, id: Uuid) -> Option<Arc<Machine>> {
        self.machines.lock().expect("machines").get(&id).cloned()
    }

    pub fn machines(&self) -> Vec<Arc<Machine>> {
        self.machines
            .lock()
            .expect("machines")
            .values()
            .cloned()
            .collect()
    }

    pub fn settings(&self) -> &Settings {
        &self.settings
    }

    pub fn set_secrets(&self, delivery: Arc<crate::secrets::Delivery>) {
        let _ = self.secrets.set(delivery);
    }

    pub fn secrets(&self) -> Option<&Arc<crate::secrets::Delivery>> {
        self.secrets.get()
    }

    pub fn set_dialer(&self, dialer: Arc<dyn crate::migrate::Dial>) {
        let _ = self.dialer.set(dialer);
    }

    pub(crate) fn dialer(&self) -> Option<&Arc<dyn crate::migrate::Dial>> {
        self.dialer.get()
    }

    /// After a restart: the workspaces of machines that don't run any more
    /// are checkpointed and unmounted; one that should run mounts again
    /// when it starts.
    pub async fn adopt_mounts(&self) {
        let Some(d) = &self.settings.dwfsd else {
            return;
        };
        let mounts = match d.list().await {
            Ok(m) => m,
            Err(e) => {
                tracing::warn!(error = %e, "listing dwfsd's mounts");
                return;
            }
        };
        for mount in mounts {
            let running = self
                .get(mount.machine)
                .is_some_and(|m| m.state() == ObservedState::Running);
            if !running {
                tracing::info!(machine = %mount.machine, "unmounting the workspace of a machine that isn't running");
                if let Err(e) = d.unmount(mount.machine, true).await {
                    tracing::warn!(machine = %mount.machine, error = %e, "unmounting");
                }
            }
        }
    }

    /// Rung when what [`Manager::observed`] says has changed.
    pub fn changed(&self) -> Arc<tokio::sync::Notify> {
        self.changed.clone()
    }

    /// Ask `dwfsd` for each mount's portability lag, at most every
    /// [`LAG_EVERY`]; the last answer stands while it doesn't give one.
    pub async fn refresh_lags(&self) {
        let Some(d) = &self.settings.dwfsd else {
            return;
        };
        if self
            .lags
            .lock()
            .expect("lags")
            .asked
            .is_some_and(|at| at.elapsed() < LAG_EVERY)
        {
            return;
        }
        let answer = tokio::time::timeout(LAG_WITHIN, d.list()).await;
        let mut lags = self.lags.lock().expect("lags");
        lags.asked = Some(Instant::now());
        match answer {
            Ok(Ok(mounts)) => {
                lags.answered = Some(Instant::now());
                lags.by_machine = mounts
                    .into_iter()
                    .filter_map(|m| Some((m.machine, m.portability_lag_secs?)))
                    .collect();
            }
            Ok(Err(e)) => tracing::warn!(error = %e, "asking dwfsd how far behind its uploads are"),
            Err(_) => tracing::warn!("dwfsd didn't say in time how far behind its uploads are"),
        }
    }

    pub fn observed(&self) -> Vec<ObservedMachine> {
        let Lags {
            answered,
            by_machine: lags,
            ..
        } = self.lags.lock().expect("lags").clone();
        let since = answered.map_or(0, |at| at.elapsed().as_secs());
        let machines: Vec<_> = self
            .machines
            .lock()
            .expect("machines")
            .values()
            .cloned()
            .collect();
        machines
            .iter()
            .map(|m| {
                let s = m.status.lock().expect("status").clone();
                ObservedMachine {
                    machine_id: m.id,
                    generation: s.generation,
                    state: s.state,
                    ip: self
                        .settings
                        .net
                        .as_ref()
                        .and_then(|n| m.port(n))
                        .map(|p| p.ip.to_string()),
                    last_activity: s.last_activity,
                    error: s.error,
                    migration: m.migration.lock().expect("migration").clone(),
                    portability_lag_secs: lags.get(&m.id).map(|lag| lag + since),
                }
            })
            .collect()
    }

    /// What's left for new machines: compute that running (or starting)
    /// machines hold, and disk that every machine here holds.
    pub fn free(&self) -> Resources {
        let cap = self.settings.capacity;
        let mut used = Resources::default();
        for m in self.machines.lock().expect("machines").values() {
            let r = m.record.lock().expect("record");
            if r.moved_out.is_some() {
                continue;
            }
            let state = m.status.lock().expect("status").state;
            let computing = r.state == DesiredState::Running
                || matches!(state, ObservedState::Starting | ObservedState::Running);
            if computing {
                used.cpus += r.spec.cpus;
                used.memory_bytes += r.spec.memory_bytes;
            }
            used.disk_bytes += r.spec.disk_bytes;
        }
        Resources {
            cpus: cap.cpus.saturating_sub(used.cpus),
            memory_bytes: cap.memory_bytes.saturating_sub(used.memory_bytes),
            disk_bytes: cap.disk_bytes.saturating_sub(used.disk_bytes),
        }
    }

    /// Move toward `desired`, in the background: a machine busy with an
    /// operation is looked at again on the next heartbeat.
    pub fn converge(self: &Arc<Self>, desired: Vec<DesiredMachine>) {
        if self.stopping.load(Ordering::Relaxed) {
            return;
        }
        let mut machines = self.machines.lock().expect("machines");
        let wanted: std::collections::HashSet<Uuid> =
            desired.iter().map(|d| d.machine_id).collect();
        for d in desired {
            let m = match machines.get(&d.machine_id) {
                Some(m) => m.clone(),
                None => {
                    let Some(slot) = self.free_slot(&machines, d.spec.slot, d.machine_id) else {
                        tracing::error!(machine = %d.machine_id, "no address left for another machine");
                        continue;
                    };
                    let record = Record {
                        machine_id: d.machine_id,
                        generation: d.generation,
                        state: d.state,
                        spec: d.spec.clone(),
                        slot,
                        tap: Some(crate::net::tap_name(d.machine_id)),
                        booted: None,
                        session: None,
                        incoming: d.incoming.clone(),
                        moved_out: None,
                        saved: None,
                        egress_ca: None,
                        egress_trusted: false,
                    };
                    let dir = self
                        .settings
                        .vm_dir
                        .join("machines")
                        .join(d.machine_id.to_string());
                    let m = Arc::new(Machine::new(dir, record, self.changed.clone()));
                    machines.insert(m.id, m.clone());
                    m
                }
            };
            {
                let mut r = m.record.lock().expect("record");
                // Another attempt at moving it here, after one that failed.
                let incoming = match (&d.incoming, &r.incoming) {
                    (Some(new), Some(old)) if new != old => Some(new.clone()),
                    _ => None,
                };
                if r.generation != d.generation
                    || r.state != d.state
                    || r.spec != d.spec
                    || incoming.is_some()
                {
                    // Moved away, and placed here again since.
                    if r.moved_out.is_some() && r.generation != d.generation {
                        r.moved_out = None;
                        r.booted = None;
                    }
                    r.generation = d.generation;
                    r.state = d.state;
                    r.spec = d.spec.clone();
                    if incoming.is_some() {
                        r.incoming = incoming;
                    }
                    drop(r);
                    if let Err(e) = m.save() {
                        tracing::error!(machine = %m.id, error = format!("{e:#}"), "saving the machine's record");
                    }
                }
            }
            self.live_move(&m, d.migrate.as_ref());
            let this = self.clone();
            tokio::spawn(async move {
                let Ok(_op) = m.op.try_lock() else { return };
                this.reconcile(&m).await;
            });
        }
        for m in machines
            .values()
            .filter(|m| !wanted.contains(&m.id))
            .cloned()
        {
            let this = self.clone();
            tokio::spawn(async move {
                let Ok(_op) = m.op.try_lock() else { return };
                this.destroy(&m).await;
            });
        }
    }

    /// Hold every machine to its record, as the last heartbeat left it: a VM
    /// that exits comes back while the control plane is out of reach.
    pub fn refresh(self: &Arc<Self>) {
        if self.stopping.load(Ordering::Relaxed) {
            return;
        }
        // Restarting nftables.service flushes every table, ours included.
        #[cfg(target_os = "linux")]
        if self.settings.net.is_some() {
            let this = self.clone();
            tokio::spawn(async move {
                let net = this.settings.net.as_ref().expect("checked");
                let reload = if !net.present().await {
                    tracing::warn!("the machines' firewall was gone; loading it again");
                    true
                } else {
                    // A new LAN (DHCP, a cable), VPN or route: machines may not reach it either.
                    let now = net.routes().await.unwrap_or_default();
                    let changed = *this.routed.lock().expect("routed") != now;
                    if changed {
                        tracing::info!(routed = ?now, "the host's routes changed; loading the machines' firewall again");
                    }
                    changed
                };
                if reload && let Err(e) = this.firewall().await {
                    tracing::error!(error = format!("{e:#}"), "loading the machines' firewall");
                }
            });
        }
        let machines: Vec<_> = self
            .machines
            .lock()
            .expect("machines")
            .values()
            .cloned()
            .collect();
        for m in machines {
            let this = self.clone();
            tokio::spawn(async move {
                let Ok(_op) = m.op.try_lock() else { return };
                this.reconcile(&m).await;
            });
        }
    }

    /// A slot for a machine new here: its own (the spec's), if it's free
    /// here and on the network; else the lowest free one.
    fn free_slot(
        &self,
        machines: &BTreeMap<Uuid, Arc<Machine>>,
        want: Option<u32>,
        id: Uuid,
    ) -> Option<u32> {
        let taken = |s: u32| {
            machines
                .values()
                .any(|m| m.id != id && m.record.lock().expect("record").slot == s)
        };
        let fits = |s: u32| {
            self.settings
                .net
                .as_ref()
                .is_none_or(|n| s < n.cidr.slots())
        };
        if let Some(s) = want.filter(|s| *s > 0 && fits(*s) && !taken(*s)) {
            return Some(s);
        }
        (1..).find(|s| !taken(*s)).filter(|s| fits(*s))
    }

    /// Start, or call off, the live move the heartbeat asks for (§9.6).
    fn live_move(self: &Arc<Self>, m: &Arc<Machine>, out: Option<&MigrateOut>) {
        let mut migrating = m.migrating.lock().expect("migrating");
        let Some(out) = out else {
            if let Some(g) = migrating.as_ref() {
                let _ = g.cancel.send(true);
            }
            return;
        };
        let ended = m
            .migration
            .lock()
            .expect("migration")
            .as_ref()
            .is_some_and(|r| r.attempt == out.attempt);
        if ended
            || migrating.as_ref().is_some_and(|g| g.attempt == out.attempt)
            || m.record.lock().expect("record").moved_out.is_some()
        {
            return;
        }
        if let Some(old) = migrating.take() {
            let _ = old.cancel.send(true);
        }
        let (cancel, rx) = tokio::sync::watch::channel(false);
        *migrating = Some(Migrating {
            attempt: out.attempt,
            cancel,
        });
        tokio::spawn(self.clone().move_out(m.clone(), out.clone(), rx));
    }

    /// Send the machine to the target `out` names, holding its operation
    /// lock throughout, and say how it went.
    async fn move_out(
        self: Arc<Self>,
        m: Arc<Machine>,
        out: MigrateOut,
        mut cancel: tokio::sync::watch::Receiver<bool>,
    ) {
        let op = m.op();
        let _op = op.lock().await;
        let attempt = out.attempt;
        tracing::info!(machine = %m.id, to = out.to, %attempt, "live-moving");
        let outcome = match crate::migrate::send(&self, &m, &out, &mut cancel).await {
            Ok(sent) => {
                tracing::info!(machine = %m.id, to = out.to, pause_ms = sent.pause_ms, max_pause_ms = out.max_pause_ms, "live-moved");
                if let Err(e) = m.update(|r| {
                    r.moved_out = Some(attempt);
                    r.booted = None;
                }) {
                    tracing::error!(machine = %m.id, error = format!("{e:#}"), "saving the machine's record");
                }
                // Its Cloud Hypervisor is done; what's left of it here goes.
                self.release(&m).await;
                self.unmount(&m).await;
                m.set_stopped();
                MigrationOutcome::Done {
                    pause_ms: Some(sent.pause_ms),
                }
            }
            Err(f) => {
                let error = format!("{:#}", f.error);
                if f.handed_over {
                    // Its workspace went: it boots again on a fresh mount.
                    tracing::error!(machine = %m.id, error, "the live move failed after the workspace was handed over; restarting the machine");
                    self.stop(&m).await;
                } else {
                    tracing::warn!(machine = %m.id, error, "the live move failed; the machine runs on here");
                    self.resume_after_failure(&m).await;
                }
                MigrationOutcome::Failed {
                    error,
                    restarted: f.handed_over,
                }
            }
        };
        m.report(attempt, outcome);
        let mut migrating = m.migrating.lock().expect("migrating");
        if migrating.as_ref().is_some_and(|g| g.attempt == attempt) {
            *migrating = None;
        }
    }

    /// Cloud Hypervisor resumes a VM whose migration failed; make sure.
    async fn resume_after_failure(&self, m: &Machine) {
        let api = m.api();
        for _ in 0..50 {
            match api.info().await {
                Ok(i) if i.state == "Running" => return,
                Ok(i) if i.state == "Paused" => {
                    if let Err(e) = api.resume().await {
                        tracing::warn!(machine = %m.id, error = format!("{e:#}"), "resuming after a failed live move");
                    }
                }
                _ => {}
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    async fn reconcile(&self, m: &Arc<Machine>) {
        let record = m.record.lock().expect("record").clone();
        let status = m.status.lock().expect("status").clone();
        if record.moved_out.is_some() || record.incoming.is_some() {
            // It runs elsewhere now, or isn't here yet (§9.6).
            return;
        }
        if status.retry_at.is_some_and(|t| Instant::now() < t)
            && status.generation == record.generation
        {
            return;
        }
        if self.settings.tart.is_some()
            && self.supervisor.running(&m.vm_unit()).await
            && !self.supervisor.running(&m.fs_unit()).await
        {
            match self.reconnect_tart(m).await {
                Ok(()) => m.set(|s| s.state = ObservedState::Running),
                Err(e) => {
                    // A connection failure must not kill a VM holding unsealed writes.
                    m.set(|s| s.error = Some(format!("reconnecting Tart: {e:#}")));
                    return;
                }
            }
        }
        let result = match record.state {
            DesiredState::Running => {
                let alive = self.alive(m).await;
                let stale = record
                    .booted
                    .as_ref()
                    .is_some_and(|b| needs_restart(b, &record.spec));
                if alive && stale {
                    tracing::info!(machine = %m.id, "restarting for a new spec");
                    self.stop(m).await;
                    if m.state() != ObservedState::Stopped {
                        return;
                    }
                    self.start(m, &record).await
                } else if !alive {
                    if matches!(status.state, ObservedState::Running) {
                        tracing::warn!(machine = %m.id, "the VM exited; starting it again");
                    }
                    self.release(m).await;
                    self.start(m, &record).await
                } else {
                    match self.share(m, &record).await {
                        Share::Lost => {
                            tracing::warn!(machine = %m.id, "its workspace mount is gone (dwfsd restarted?); restarting it");
                            self.stop(m).await;
                            if m.state() != ObservedState::Stopped {
                                return;
                            }
                            self.start(m, &record).await
                        }
                        // Still wanted here: a lost host's machine placed on
                        // it again. Its lease will never renew, so it
                        // restarts on a new one, from the workspace's last
                        // portable snapshot, as on any host it was moved to.
                        Share::Fenced => {
                            tracing::warn!(machine = %m.id, "its workspace lease was fenced; restarting it on a new one");
                            self.stop(m).await;
                            if m.state() != ObservedState::Stopped {
                                return;
                            }
                            self.start(m, &record).await
                        }
                        Share::Live { hold } => {
                            self.hold(m, hold).await;
                            Ok(())
                        }
                        Share::Unknown => Ok(()),
                    }
                }
            }
            DesiredState::Stopped => {
                self.forget_saved(m);
                if status.state != ObservedState::Stopped || self.alive(m).await {
                    self.stop(m).await;
                    if m.state() != ObservedState::Stopped {
                        return;
                    }
                } else if record.session.is_some() {
                    self.unmount(m).await;
                }
                Ok(())
            }
        };
        match result {
            Ok(()) => m.set(|s| {
                s.generation = record.generation;
                s.error = None;
                s.failures = 0;
                s.retry_at = None;
            }),
            Err(e) => {
                let e = format!("{e:#}");
                tracing::error!(machine = %m.id, error = e, "starting the machine");
                self.release(m).await;
                m.set(|s| {
                    s.state = ObservedState::Failed;
                    s.generation = record.generation;
                    s.error = Some(e);
                    s.failures += 1;
                    // 5 s, 10 s, 20 s, ... up to 5 min.
                    let backoff = Duration::from_secs(5 << s.failures.min(6).saturating_sub(1))
                        .min(Duration::from_secs(300));
                    s.retry_at = Some(Instant::now() + backoff);
                });
            }
        }
    }

    /// Whether the workspace its VM shares is still `dwfsd`'s live mount. An
    /// unreachable `dwfsd` isn't a reason to restart anything.
    async fn share(&self, m: &Machine, record: &Record) -> Share {
        let (Some(d), Some(_)) = (self.machine_dwfsd(m.id), &record.spec.workspace) else {
            return Share::Unknown;
        };
        match d.get(m.id).await {
            Ok(Some(mount)) if Some(mount.session) == record.session => {
                if mount.fenced {
                    Share::Fenced
                } else {
                    Share::Live { hold: mount.paused }
                }
            }
            Ok(_) => Share::Lost,
            Err(e) => {
                tracing::warn!(machine = %m.id, error = %e, "asking dwfsd about its mount");
                Share::Unknown
            }
        }
    }

    /// §13.7: while its workspace's lease can't be renewed, the machine is
    /// paused along with its mount, and resumed once the lease renews.
    async fn hold(&self, m: &Machine, hold: bool) {
        if let Some(tart) = &self.settings.tart {
            if let Err(e) = tart.hold(m.id, hold).await {
                tracing::warn!(machine = %m.id, error = %e, "pausing/resuming the Mac sandbox");
            }
            return;
        }
        let api = m.api();
        let Ok(info) = api.info().await else {
            return;
        };
        let done = match (hold, info.state.as_str()) {
            (true, "Running") => {
                tracing::warn!(machine = %m.id, "its workspace lease can't be renewed; pausing it");
                api.pause().await
            }
            (false, "Paused") => {
                tracing::info!(machine = %m.id, "its workspace lease renewed; resuming it");
                api.resume().await
            }
            _ => return,
        };
        if let Err(e) = done {
            tracing::warn!(machine = %m.id, error = format!("{e:#}"), "pausing or resuming");
        }
    }

    /// `dwfsd` mounts the machine's workspace at `path` before `virtiofsd`
    /// shares it (§13.15); the mount's session. `staged`: a live move's
    /// target, resuming the local state the source sent.
    pub(crate) async fn mount(
        &self,
        m: &Machine,
        record: &Record,
        path: &Path,
        staged: bool,
    ) -> anyhow::Result<Option<Uuid>> {
        let Some(ws) = &record.spec.workspace else {
            return Ok(None);
        };
        let dwfsd = self
            .machine_dwfsd(m.id)
            .context("the machine has a workspace, and this host runs no dwfsd")?;
        let req = MountRequest {
            workspace: ws.clone(),
            path: path.display().to_string(),
            staged,
        };
        // 503: not yet, e.g. `keyd` hasn't wrapped a new workspace's key.
        let deadline = Instant::now() + MOUNT_UNAVAILABLE;
        let mount = loop {
            match dwfsd.mount(m.id, &req).await {
                Err(e)
                    if e.status == Some(hyper::StatusCode::SERVICE_UNAVAILABLE)
                        && Instant::now() < deadline =>
                {
                    tokio::time::sleep(Duration::from_millis(250)).await;
                }
                r => break r.context("mounting the workspace")?,
            }
        };
        tracing::info!(machine = %m.id, branch = %mount.branch, head = ?mount.head, "workspace mounted");
        Ok(Some(mount.session))
    }

    /// Checkpoint and unmount the workspace, once nothing in the machine
    /// uses it; whether it's unmounted.
    pub(crate) async fn unmount(&self, m: &Machine) -> bool {
        let had = {
            let r = m.record.lock().expect("record");
            r.spec.workspace.is_some() || r.session.is_some()
        };
        let Some(d) = self.machine_dwfsd(m.id).filter(|_| had) else {
            return true;
        };
        match d.unmount(m.id, true).await {
            Ok(c) => {
                if let Some(c) = c {
                    tracing::info!(machine = %m.id, snapshot = c.snapshot, "workspace checkpointed and unmounted");
                }
                let had = m.record.lock().expect("record").session.take().is_some();
                if had && let Err(e) = m.save() {
                    tracing::error!(machine = %m.id, error = format!("{e:#}"), "saving the machine's record");
                }
                true
            }
            Err(e) => {
                tracing::error!(machine = %m.id, error = %e, "unmounting the workspace");
                false
            }
        }
    }

    /// Its VM runs.
    /// Booted, and not shut down: running, or paused with its workspace.
    pub(crate) async fn alive(&self, m: &Machine) -> bool {
        if self.settings.tart.is_some() {
            return self.supervisor.running(&m.vm_unit()).await
                && self.supervisor.running(&m.fs_unit()).await;
        }
        self.supervisor.running(&m.vm_unit()).await
            && m.api()
                .info()
                .await
                .is_ok_and(|i| matches!(i.state.as_str(), "Running" | "Paused"))
    }

    /// The guest image a machine boots (§14.2).
    pub(crate) async fn guest_image(&self, spec: &MachineSpec) -> anyhow::Result<GuestImage> {
        match &spec.environment {
            Environment::Macos => bail!("macOS machines require a Tart worker"),
            Environment::Base => self
                .settings
                .guest
                .clone()
                .context("this host has no guest image (--guest-image)"),
            Environment::Nix { flake } => {
                let envs = self.settings.nix.as_ref().with_context(|| {
                    format!(
                        "environment {flake}: this host can't fetch Nix environments (no --nix)"
                    )
                })?;
                envs.image(flake).await
            }
        }
    }

    /// Where its workspace is mounted, and `virtiofsd` shares from.
    pub(crate) fn workspace_path(&self, m: &Machine) -> PathBuf {
        self.settings.workspaces.join(m.id.to_string())
    }

    /// The user the VM runs as owns its directory; sockets of a process that
    /// ran before go.
    pub(crate) fn prepare_dir(&self, m: &Machine) -> anyhow::Result<Option<(u32, u32)>> {
        std::fs::create_dir_all(&m.dir)?;
        let owner = self.settings.vm_user.as_deref().map(user_ids).transpose()?;
        if let Some((uid, gid)) = owner {
            std::os::unix::fs::chown(&m.dir, Some(uid), Some(gid))?;
        }
        for sock in [
            "api.sock",
            "vsock.sock",
            "fs.sock",
            crate::migrate::IN_SOCKET,
            crate::migrate::OUT_SOCKET,
        ] {
            let _ = std::fs::remove_file(m.dir.join(sock));
        }
        Ok(owner)
    }

    /// Its tap, on the bridge and in the firewall.
    pub(crate) async fn plug(&self, m: &Machine) -> anyhow::Result<Option<Port>> {
        let Some(net) = &self.settings.net else {
            return Ok(None);
        };
        let port = m.port(net).context("no address for its slot")?;
        #[cfg(target_os = "linux")]
        net.add_tap(&port).await.context("adding its tap")?;
        m.tapped.store(true, Ordering::Relaxed);
        self.firewall().await?;
        Ok(Some(port))
    }

    /// Its `virtiofsd`, sharing `workspace` (§13.15). A live move's target
    /// takes the guest's open files from the source's as paths in it, and
    /// any it can't open fail in the guest rather than the move (§9.6).
    pub(crate) async fn start_virtiofsd(
        &self,
        m: &Machine,
        workspace: &Path,
    ) -> anyhow::Result<()> {
        let fs_sock = m.dir.join("fs.sock");
        let _ = std::fs::remove_file(&fs_sock);
        let mut vfs = vec![
            self.settings.virtiofsd.clone(),
            format!("--socket-path={}", fs_sock.display()),
            format!("--shared-dir={}", workspace.display()),
            "--cache=auto".into(),
            format!("--sandbox={}", self.settings.virtiofsd_sandbox),
            "--xattr".into(),
            "--migration-on-error=guest-error".into(),
        ];
        if let Some(user) = &self.settings.vm_user {
            vfs.push(format!("--socket-group={user}"));
        }
        self.supervisor
            .start(&Unit {
                name: m.fs_unit(),
                argv: vfs,
                user: None,
                sandboxed: false,
                writable: vec![],
            })
            .await
            .context("starting virtiofsd")?;
        self.wait_for(&fs_sock, &m.fs_unit()).await
    }

    /// Its `cloud-hypervisor`, with no VM yet.
    pub(crate) async fn start_vmm(&self, m: &Machine) -> anyhow::Result<Ch> {
        let api = m.api();
        self.supervisor
            .start(&Unit {
                name: m.vm_unit(),
                argv: vec![
                    self.settings.cloud_hypervisor.clone(),
                    "--api-socket".into(),
                    format!("path={}", api.socket().display()),
                ],
                user: self.settings.vm_user.clone(),
                sandboxed: true,
                writable: vec![m.dir.clone()],
            })
            .await
            .context("starting cloud-hypervisor")?;
        self.wait_for(api.socket(), &m.vm_unit()).await?;
        // The socket's file is there once Cloud Hypervisor binds it, a moment
        // before it listens: until it answers, a call is refused, and a
        // restore that took that for an answer would boot the machine afresh.
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        loop {
            match api.ping().await {
                Ok(_) => break,
                Err(e) if tokio::time::Instant::now() > deadline => {
                    return Err(e.context("cloud-hypervisor didn't answer on its API socket"));
                }
                Err(_) if !self.supervisor.running(&m.vm_unit()).await => {
                    bail!("{} exited before it answered", m.vm_unit());
                }
                Err(_) => tokio::time::sleep(Duration::from_millis(50)).await,
            }
        }
        Ok(api)
    }

    async fn start(&self, m: &Arc<Machine>, record: &Record) -> anyhow::Result<()> {
        m.set(|s| s.state = ObservedState::Starting);
        if self.settings.tart.is_some() {
            return self.start_tart(m, record).await;
        }
        let _device_lock = if record
            .spec
            .capabilities
            .iter()
            .any(|c| crate::devices::exclusive(c))
        {
            Some(self.device_lock.lock().await)
        } else {
            None
        };
        let devices = self.settings.devices.paths(&record.spec.capabilities)?;
        for other in self.machines() {
            if other.id != m.id && self.supervisor.running(&other.vm_unit()).await {
                let other = other.record();
                let other = other.booted.as_ref().unwrap_or(&other.spec);
                anyhow::ensure!(
                    !other
                        .capabilities
                        .iter()
                        .any(|c| crate::devices::exclusive(c)
                            && record.spec.capabilities.contains(c)),
                    "a passthrough device is already assigned to another machine"
                );
            }
        }
        self.settings.devices.validate_paths(&devices)?;
        let guest = self.guest_image(&record.spec).await?;
        // Its own address and a tap named after it, which live moves keep
        // (§9.6), unless another machine here has that address.
        let slot = {
            let machines = self.machines.lock().expect("machines");
            self.free_slot(&machines, record.spec.slot, m.id)
                .context("no address left for it")?
        };
        if record.slot != slot || record.tap.is_none() {
            m.update(|r| {
                r.slot = slot;
                r.tap = Some(crate::net::tap_name(m.id));
            })?;
        }
        let record = &m.record();
        let workspace = self.workspace_path(m);
        std::fs::create_dir_all(&m.dir)?;
        // `dwfsd` makes the directory it mounts on (and clears a dead mount).
        if record.spec.workspace.is_none() {
            std::fs::create_dir_all(&workspace)?;
        }
        let session = self.mount(m, record, &workspace, false).await?;
        let owner = self.prepare_dir(m)?;
        let disk = m.disk();
        ensure_disk(&disk, record.spec.disk_bytes).await?;
        if let Some((uid, gid)) = owner {
            std::os::unix::fs::chown(&disk, Some(uid), Some(gid))?;
        }
        // A VM booted now trusts its CA if the proxy is on; one restored
        // goes on as it was.
        if record.saved.is_none() {
            self.trust_egress(m)?;
        }
        let record = &m.record();
        let port = self.plug(m).await?;
        self.start_virtiofsd(m, &workspace).await?;
        let mut api = self.start_vmm(m).await?;
        let mut booted = record.spec.clone();
        let restored = match &record.saved {
            Some(saved) => match self.restore(m, record, saved, &guest, &api).await {
                Ok(()) => {
                    booted = saved.spec.clone();
                    true
                }
                Err(e) => {
                    tracing::warn!(machine = %m.id, error = format!("{e:#}"), "couldn't restore the machine saved here; booting it");
                    // A fresh VMM, rather than one a restore may have half done.
                    let _ = api.shutdown_vmm().await;
                    let _ = self.supervisor.stop(&m.vm_unit()).await;
                    api = self.start_vmm(m).await?;
                    self.trust_egress(m)?;
                    self.firewall().await?;
                    false
                }
            },
            None => false,
        };
        if !restored {
            let record = &m.record();
            api.create(&self.vm_config(m, record, &guest, port.as_ref()))
                .await?;
            api.boot().await?;
        }
        {
            let mut r = m.record.lock().expect("record");
            r.booted = Some(booted);
            r.session = session;
        }
        m.save()?;
        self.forget_saved(m);

        let version = self.guest_answers(m, GUEST_READY).await?;
        if restored {
            // Its processes and services run on, as in a VM adopted.
            tracing::info!(machine = %m.id, guest = version, ip = ?port.map(|p| p.ip), "machine restored where it was");
            m.set(|s| s.state = ObservedState::Running);
            m.touch();
            return Ok(());
        }
        tracing::info!(machine = %m.id, guest = version, ip = ?port.map(|p| p.ip), "machine running");
        m.boots.fetch_add(1, Ordering::Relaxed);
        let hooks = m.hooks.clone().write_owned().await;
        m.set(|s| s.state = ObservedState::Running);
        m.touch();
        self.hooks(m, workspace, hooks);
        Ok(())
    }

    async fn start_tart(&self, m: &Arc<Machine>, record: &Record) -> anyhow::Result<()> {
        let tart = self.settings.tart.as_ref().context("no Tart runtime")?;
        anyhow::ensure!(
            record.spec.environment == Environment::Macos,
            "a Tart worker only runs macOS environments"
        );
        let _capacity = self.device_lock.lock().await;
        let mut running = 0;
        for other in self.machines() {
            if other.id != m.id && self.supervisor.running(&other.vm_unit()).await {
                running += 1;
            }
        }
        anyhow::ensure!(
            running < tart.max_vms,
            "this Mac already runs its configured maximum of {} VMs",
            tart.max_vms
        );
        std::fs::create_dir_all(&m.dir)?;
        tart.prepare(m.id, &m.dir, &record.spec).await?;
        self.supervisor
            .start(&Unit {
                name: m.vm_unit(),
                argv: tart.run_argv(m.id),
                user: None,
                sandboxed: false,
                writable: vec![m.dir.clone()],
            })
            .await?;
        // The base image boots its guest agent and root-owned DWFS runner.
        // Its runner holds leases under this host's identity via SSH upstream.
        tart.connect(m.id, &m.dir, &self.supervisor).await?;
        self.guest_answers(m, GUEST_READY).await?;
        let session = self
            .mount(m, record, Path::new(crate::tart::WORKSPACE), false)
            .await?;
        m.update(|r| {
            r.session = session;
            r.booted = Some(record.spec.clone());
        })?;
        m.boots.fetch_add(1, Ordering::Relaxed);
        let hooks = m.hooks.clone().write_owned().await;
        m.set(|s| s.state = ObservedState::Running);
        m.touch();
        self.hooks(m, self.workspace_path(m), hooks);
        Ok(())
    }

    async fn reconnect_tart(&self, m: &Machine) -> anyhow::Result<()> {
        self.settings
            .tart
            .as_ref()
            .context("no Tart runtime")?
            .connect(m.id, &m.dir, &self.supervisor)
            .await?;
        self.guest_answers(m, GUEST_READY).await?;
        Ok(())
    }

    /// The VM saved here, into `api`'s fresh process, running again: only
    /// as it was booted, from the guest image and Cloud Hypervisor that
    /// saved it.
    async fn restore(
        &self,
        m: &Machine,
        record: &Record,
        saved: &Saved,
        guest: &GuestImage,
        api: &Ch,
    ) -> anyhow::Result<()> {
        if needs_restart(&saved.spec, &record.spec) {
            bail!("its spec changed since");
        }
        if saved.rootfs != guest.rootfs {
            bail!("its guest image changed since");
        }
        let hypervisor = api.ping().await?.version;
        if hypervisor != saved.hypervisor {
            bail!(
                "Cloud Hypervisor {} saved it, and this is {hypervisor}",
                saved.hypervisor
            );
        }
        api.restore(&m.dir.join(SAVED)).await?;
        api.resume().await
    }

    /// At a reboot or power-off (§9.6): each running machine is paused,
    /// saved to its directory and stopped, its workspace checkpointed and
    /// unmounted, so that its next start here restores it where it was.
    /// Nothing starts again after. One that can't be saved is stopped.
    pub async fn save_all(&self) {
        self.stopping.store(true, Ordering::Relaxed);
        for m in self.machines() {
            let op = m.op();
            let _op = op.lock().await;
            if m.state() != ObservedState::Running || !self.alive(&m).await {
                continue;
            }
            if self.settings.tart.is_some() {
                self.stop(&m).await;
                continue;
            }
            match self.save(&m).await {
                Ok(()) => tracing::info!(machine = %m.id, "machine saved across the reboot"),
                Err(e) => {
                    tracing::error!(machine = %m.id, error = format!("{e:#}"), "couldn't save the machine; stopping it");
                    self.forget_saved(&m);
                    self.stop(&m).await;
                }
            }
        }
    }

    async fn save(&self, m: &Machine) -> anyhow::Result<()> {
        let record = m.record();
        let spec = record.booted.clone().unwrap_or(record.spec.clone());
        anyhow::ensure!(
            !spec
                .capabilities
                .iter()
                .any(|c| crate::devices::exclusive(c)),
            "VFIO machines cannot save VM state; checkpoint and stop them instead"
        );
        let guest = self.guest_image(&spec).await?;
        let api = m.api();
        let hypervisor = api.ping().await?.version;
        let dir = m.dir.join(SAVED);
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir)?;
        // Cloud Hypervisor writes it.
        if let Some((uid, gid)) = self.settings.vm_user.as_deref().map(user_ids).transpose()? {
            std::os::unix::fs::chown(&dir, Some(uid), Some(gid))?;
        }
        m.set(|s| s.state = ObservedState::Stopping);
        api.pause().await?;
        if let Err(e) = api.snapshot(&dir).await {
            let _ = api.resume().await;
            return Err(e);
        }
        m.update(|r| {
            r.saved = Some(Saved {
                spec,
                rootfs: guest.rootfs.clone(),
                hypervisor,
            });
        })?;
        let _ = api.shutdown_vmm().await;
        self.release(m).await;
        self.unmount(m).await;
        m.set(|s| s.state = ObservedState::Stopped);
        Ok(())
    }

    /// A saved VM is restored once at most: a later start boots.
    fn forget_saved(&self, m: &Machine) {
        if m.record.lock().expect("record").saved.take().is_some()
            && let Err(e) = m.save()
        {
            tracing::error!(machine = %m.id, error = format!("{e:#}"), "saving the machine's record");
        }
        let dir = m.dir.join(SAVED);
        if let Err(e) = std::fs::remove_dir_all(&dir)
            && e.kind() != std::io::ErrorKind::NotFound
        {
            tracing::warn!(dir = %dir.display(), error = %e, "removing a saved VM");
        }
    }

    /// The guest agent's version, once it answers within `within`.
    pub(crate) async fn guest_answers(
        &self,
        m: &Machine,
        within: Duration,
    ) -> anyhow::Result<String> {
        let deadline = Instant::now() + within;
        loop {
            match guest::ping(&m.vsock()).await {
                Ok(v) => return Ok(v),
                Err(e) if Instant::now() > deadline => {
                    bail!("the guest agent didn't answer within {within:?}: {e:#}")
                }
                Err(_) => {
                    if !self.supervisor.running(&m.vm_unit()).await {
                        bail!("cloud-hypervisor exited while the guest booted");
                    }
                    tokio::time::sleep(Duration::from_millis(250)).await;
                }
            }
        }
    }

    /// The workspace's `[[rebuild]]` hooks, then its `[[service]]`s, in the
    /// background; commands wait for the hooks (§13.5).
    pub(crate) fn hooks(
        &self,
        m: &Arc<Machine>,
        workspace: PathBuf,
        hooks: tokio::sync::OwnedRwLockWriteGuard<()>,
    ) {
        let secrets = self.secrets().cloned();
        let m2 = m.clone();
        let task = tokio::spawn(async move {
            let m = m2;
            let mut env = m.env();
            if let Some(d) = &secrets {
                env.extend(d.session(&m).await.env);
            }
            let shell = crate::hooks::GuestShell {
                vsock: m.vsock(),
                env,
            };
            let report = if m.macos() {
                crate::hooks::run_remote(&m.vsock(), &shell, move || drop(hooks)).await
            } else {
                crate::hooks::run(&workspace, &shell, move || drop(hooks)).await
            };
            if report != crate::hooks::Report::default() {
                tracing::info!(machine = %m.id, rebuilt = ?report.rebuilt, unchanged = ?report.unchanged, failed = ?report.failed, services = ?report.started, ready = ?report.ready, "workspace hooks");
            }
            m.touch();
        });
        if let Some(old) = m.hooks_task.lock().expect("hooks").replace(task) {
            old.abort();
        }
    }

    fn vm_config(
        &self,
        m: &Machine,
        record: &Record,
        guest: &GuestImage,
        port: Option<&Port>,
    ) -> ch::VmConfig {
        let console = if cfg!(target_arch = "aarch64") {
            "ttyAMA0"
        } else {
            "ttyS0"
        };
        let mut cmdline = format!(
            "{} console={console} anastro.machine={}",
            guest.cmdline, m.id
        );
        if let (Some(net), Some(port)) = (&self.settings.net, port) {
            cmdline.push(' ');
            cmdline.push_str(&net.cmdline(port, &hostname(&record.spec.name)));
        }
        // The guest's init adds it to the system's trusted certificates.
        if record.egress_trusted
            && let Some(der) = record
                .egress_ca
                .as_deref()
                .and_then(|pem| anastro_egress::ca::certificate(pem).ok())
        {
            use base64::Engine;
            cmdline.push_str(" anastro.ca=");
            cmdline.push_str(&base64::engine::general_purpose::STANDARD.encode(der));
        }
        let off = || ch::Console {
            mode: "Off".into(),
            file: None,
        };
        ch::VmConfig {
            devices: self
                .settings
                .devices
                .paths(&record.spec.capabilities)
                .expect("validated before VM creation")
                .into_iter()
                .map(|path| ch::Device { path })
                .collect(),
            cpus: ch::Cpus {
                boot_vcpus: record.spec.cpus,
                max_vcpus: record.spec.cpus,
            },
            memory: ch::Memory {
                size: record.spec.memory_bytes,
                shared: true,
            },
            payload: ch::Payload {
                kernel: guest.kernel.clone(),
                initramfs: guest.initrd.clone(),
                cmdline,
            },
            disks: vec![
                ch::Disk {
                    path: guest.rootfs.clone(),
                    readonly: true,
                    image_type: "Raw".into(),
                },
                ch::Disk {
                    path: m.dir.join("rw.img"),
                    readonly: false,
                    image_type: "Raw".into(),
                },
            ],
            net: port
                .map(|p| ch::Net {
                    tap: p.tap.clone(),
                    mac: p.mac.clone(),
                })
                .into_iter()
                .collect(),
            fs: vec![ch::Fs {
                tag: "workspace".into(),
                socket: m.dir.join("fs.sock"),
                num_queues: 1,
                queue_size: 1024,
            }],
            vsock: ch::Vsock {
                cid: 3,
                socket: m.vsock(),
            },
            rng: ch::Rng {
                src: "/dev/urandom".into(),
            },
            serial: ch::Console {
                mode: "File".into(),
                file: Some(m.dir.join("serial.log")),
            },
            console: off(),
        }
    }

    /// A socket a unit creates, once it's there.
    async fn wait_for(&self, path: &Path, unit: &str) -> anyhow::Result<()> {
        for _ in 0..200 {
            if path.exists() {
                return Ok(());
            }
            if !self.supervisor.running(unit).await {
                bail!("{unit} exited before it made {}", path.display());
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        bail!("{unit}: no {} after 10s", path.display())
    }

    /// Shut the machine down, its disk kept: the guest first, then Cloud
    /// Hypervisor, then whatever is left.
    pub(crate) async fn stop(&self, m: &Machine) {
        // Restored after this, it would run on what it saw before.
        self.forget_saved(m);
        m.set(|s| s.state = ObservedState::Stopping);
        if let Some(tart) = &self.settings.tart {
            if !self.supervisor.running(&m.vm_unit()).await {
                if m.record().session.is_some() {
                    // A crashed VM may hold the only copy of a sealed or
                    // dirty workspace. Boot its existing disk to replay it.
                    let recovered = async {
                        self.supervisor
                            .start(&Unit {
                                name: m.vm_unit(),
                                argv: tart.run_argv(m.id),
                                user: None,
                                sandboxed: false,
                                writable: vec![m.dir.clone()],
                            })
                            .await?;
                        self.reconnect_tart(m).await
                    }
                    .await;
                    if let Err(e) = recovered {
                        m.set(|s| {
                            s.error = Some(format!("recovering Tart before checkpoint: {e:#}"))
                        });
                        return;
                    }
                } else {
                    self.release(m).await;
                    m.set(|s| s.state = ObservedState::Stopped);
                    return;
                }
            }
            let _ = tart.hold(m.id, false).await;
            if let Some(delivery) = self.secrets() {
                delivery.clear_machine_files(m).await;
            }
            let _ = guest::sync(&m.vsock(), Duration::from_secs(30)).await;
            if let Err(e) = tart.quiesce(m.id).await {
                tracing::warn!(machine = %m.id, error = %e, "quiescing Tart before checkpoint");
                m.set(|s| s.error = Some(format!("quiescing Tart before checkpoint: {e:#}")));
                return;
            }
            // Unlike the Linux host runner, the Mac runner goes down with
            // the VM. An unmount alone only queues asynchronous uploads.
            // Finish handover before powering off or deleting its only disk.
            if let Some(workspace) = m.boot_workspace() {
                let durable = async {
                    let d = self.machine_dwfsd(m.id).context("no Mac DWFS runner")?;
                    if d.get(m.id).await?.is_none() {
                        d.mount(
                            m.id,
                            &MountRequest {
                                workspace,
                                path: crate::tart::WORKSPACE.into(),
                                staged: false,
                            },
                        )
                        .await?;
                    }
                    d.handover(m.id, true).await?;
                    Ok::<_, anyhow::Error>(())
                }
                .await;
                if let Err(e) = durable {
                    m.set(|s| s.error = Some(format!("making Tart workspace durable: {e:#}")));
                    return;
                }
            }
            if !self.unmount(m).await {
                m.set(|s| {
                    s.error = Some("Tart workspace checkpoint/unmount failed; keeping VM".into())
                });
                return;
            }
            if let Err(e) = tart.stop(m.id).await {
                tracing::warn!(machine = %m.id, error = %e, "stopping Tart");
                m.set(|s| s.error = Some(format!("stopping Tart: {e:#}")));
                return;
            }
            self.release(m).await;
            m.set(|s| s.state = ObservedState::Stopped);
            return;
        }
        if self.supervisor.running(&m.vm_unit()).await {
            let api = m.api();
            // A paused guest can't power itself off.
            if api.info().await.is_ok_and(|i| i.state == "Paused") {
                let _ = api.resume().await;
            }
            let asked = match guest::shutdown(&m.vsock()).await {
                Ok(()) => true,
                Err(_) => api.power_button().await.is_ok(),
            };
            if asked {
                let deadline = Instant::now() + GRACE;
                while Instant::now() < deadline && self.alive(m).await {
                    tokio::time::sleep(Duration::from_millis(200)).await;
                }
            }
            if self.alive(m).await {
                tracing::warn!(machine = %m.id, "the guest didn't power off; stopping its VM");
            }
            let _ = api.shutdown().await;
            let _ = api.shutdown_vmm().await;
        }
        self.release(m).await;
        self.unmount(m).await;
        m.set(|s| s.state = ObservedState::Stopped);
    }

    /// Stop its processes and take its tap away. No grace.
    pub(crate) async fn release(&self, m: &Machine) {
        if let Some(t) = m.hooks_task.lock().expect("hooks").take() {
            t.abort();
        }
        for unit in [m.vm_unit(), m.fs_unit()] {
            if let Err(e) = self.supervisor.stop(&unit).await {
                tracing::warn!(unit, error = format!("{e:#}"), "stopping");
            }
        }
        if let Some(net) = &self.settings.net
            && let Some(port) = m.port(net)
        {
            #[cfg(target_os = "linux")]
            if let Err(e) = net.del_tap(&port.tap).await {
                tracing::warn!(tap = port.tap, error = format!("{e:#}"), "removing tap");
            }
            let _ = port;
        }
        if m.tapped.swap(false, Ordering::Relaxed)
            && let Err(e) = self.firewall().await
        {
            tracing::error!(error = format!("{e:#}"), "updating the machines' firewall");
        }
        let had = m.record.lock().expect("record").booted.take().is_some();
        if had && let Err(e) = m.save() {
            tracing::error!(machine = %m.id, error = format!("{e:#}"), "saving the machine's record");
        }
        let _ = std::fs::remove_file(m.vsock());
    }

    /// Stop it and delete everything it had here.
    async fn destroy(&self, m: &Arc<Machine>) {
        self.stop(m).await;
        if self.settings.tart.is_some()
            && (m.state() != ObservedState::Stopped || m.record().session.is_some())
        {
            return;
        }
        if let Some(tart) = &self.settings.tart
            && let Err(e) = tart.delete(m.id, &m.dir).await
        {
            tracing::error!(machine = %m.id, error = %e, "deleting the machine's Tart VM; retrying later");
            return;
        }
        let workspace = self.settings.workspaces.join(m.id.to_string());
        if is_mount_point(&workspace) {
            // Deleting through the mount would delete the branch's files.
            tracing::error!(machine = %m.id, "its workspace is still mounted; destroying it later");
            return;
        }
        for dir in [
            m.dir.clone(),
            self.settings.workspaces.join(m.id.to_string()),
        ] {
            if let Err(e) = std::fs::remove_dir_all(&dir)
                && e.kind() != std::io::ErrorKind::NotFound
            {
                tracing::error!(dir = %dir.display(), error = %e, "removing a destroyed machine's files");
                return;
            }
        }
        tracing::info!(machine = %m.id, "destroyed");
        self.machines.lock().expect("machines").remove(&m.id);
    }

    /// Whether the VM about to boot trusts its CA: with the egress proxy on,
    /// it does, and gets one if it has none, or a new one if its CA can't
    /// vouch for every registry (one made before a registry was added) or is
    /// P-256.
    pub(crate) fn trust_egress(&self, m: &Machine) -> anyhow::Result<()> {
        let on = self
            .settings
            .net
            .as_ref()
            .is_some_and(|n| n.egress.is_some());
        let ca = match (on, m.record().egress_ca) {
            (true, None) => Some(anastro_egress::ca::generate().context("its egress CA")?),
            (true, Some(ca)) if !anastro_egress::ca::current(&ca) => {
                tracing::info!(machine = %m.id, "a new egress CA: its old one is P-256 or predates a registry");
                Some(anastro_egress::ca::generate().context("its egress CA")?)
            }
            (_, ca) => ca,
        };
        m.update(|r| {
            r.egress_ca = ca;
            r.egress_trusted = on;
        })
    }

    /// The machines' firewall, for the taps that are up, and what the egress
    /// proxy is told of them.
    pub(crate) async fn firewall(&self) -> anyhow::Result<()> {
        let Some(net) = &self.settings.net else {
            return Ok(());
        };
        let _lock = self.net_lock.lock().await;
        let (ports, egress): (Vec<Port>, Vec<anastro_egress::Machine>) = {
            let machines = self.machines.lock().expect("machines");
            let tapped: Vec<_> = machines
                .values()
                .filter(|m| m.tapped.load(Ordering::Relaxed))
                .filter_map(|m| Some((m, m.port(net)?)))
                .collect();
            let egress = tapped
                .iter()
                .map(|(m, port)| {
                    let r = m.record();
                    anastro_egress::Machine {
                        id: m.id,
                        ip: port.ip,
                        ca: r.egress_ca.filter(|_| r.egress_trusted),
                    }
                })
                .collect();
            (tapped.into_iter().map(|(_, p)| p).collect(), egress)
        };
        if let Some(e) = &net.egress {
            let mut egress = egress;
            egress.sort_by_key(|m| m.ip);
            let json = serde_json::to_vec(&anastro_egress::Machines { machines: egress })?;
            anastro_iroh_transport::write_atomic(&e.machines, &json, 0o600)
                .context("telling the egress proxy of the machines")?;
        }
        #[cfg(target_os = "linux")]
        {
            let routed = net.routes().await.context("reading the host's routes")?;
            net.apply(&ports, &routed)
                .await
                .context("loading the machines' firewall")?;
            *self.routed.lock().expect("routed") = routed;
        }
        let _ = ports;
        Ok(())
    }
}

impl Machine {
    fn new(dir: PathBuf, record: Record, changed: Arc<tokio::sync::Notify>) -> Self {
        Self {
            id: record.machine_id,
            dir,
            status: Mutex::new(Status {
                state: ObservedState::Stopped,
                generation: 0,
                error: None,
                last_activity: None,
                failures: 0,
                retry_at: None,
            }),
            record: Mutex::new(record),
            op: Arc::default(),
            migrating: Mutex::default(),
            migration: Mutex::default(),
            tapped: AtomicBool::new(false),
            execs: Mutex::default(),
            boots: AtomicU64::new(0),
            hooks: Arc::default(),
            hooks_task: Mutex::default(),
            changed,
        }
    }
}

/// A change only a reboot applies. Its env reaches each new process without
/// one, and its name is only a label.
fn needs_restart(booted: &MachineSpec, spec: &MachineSpec) -> bool {
    booted.capabilities != spec.capabilities
        || booted.cpus != spec.cpus
        || booted.memory_bytes != spec.memory_bytes
        || booted.disk_bytes != spec.disk_bytes
        || booted.environment != spec.environment
        || booted.workspace != spec.workspace
}

/// Something is mounted on `path`.
fn is_mount_point(path: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    let dev = |p: &Path| std::fs::metadata(p).map(|m| m.dev());
    match (dev(path), path.parent().map(dev)) {
        (Ok(d), Some(Ok(p))) => d != p,
        // A mount whose daemon died answers ENOTCONN.
        (Err(e), _) => e.kind() != std::io::ErrorKind::NotFound,
        _ => false,
    }
}

/// The machine's name as a hostname.
fn hostname(name: &str) -> String {
    let h: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .take(63)
        .collect();
    let h = h.trim_matches('-');
    if h.is_empty() {
        "machine".into()
    } else {
        h.into()
    }
}

/// The machine's own disk: a sparse file, ext4, grown when its spec grows.
async fn ensure_disk(path: &Path, size: u64) -> anyhow::Result<()> {
    let have = std::fs::metadata(path).map(|m| m.len()).ok();
    match have {
        Some(len) if len >= size => return Ok(()),
        Some(_) => {
            std::fs::OpenOptions::new()
                .write(true)
                .open(path)?
                .set_len(size)?;
            #[cfg(target_os = "linux")]
            {
                use tokio::process::Command;
                // A clean check first: resize2fs won't grow a filesystem it hasn't.
                let _ = Command::new("e2fsck")
                    .args(["-f", "-p"])
                    .arg(path)
                    .output()
                    .await;
                crate::command(Command::new("resize2fs").arg(path)).await?;
            }
        }
        None => {
            let tmp = path.with_extension("tmp");
            std::fs::File::create(&tmp)?.set_len(size)?;
            #[cfg(target_os = "linux")]
            crate::command(
                tokio::process::Command::new("mkfs.ext4")
                    .args([
                        "-q",
                        "-F",
                        "-L",
                        "anastro-rw",
                        "-E",
                        "lazy_itable_init=1,lazy_journal_init=1",
                    ])
                    .arg(&tmp),
            )
            .await
            .context("formatting the machine's disk")?;
            std::fs::rename(&tmp, path)?;
        }
    }
    Ok(())
}

/// A user's uid and primary gid, from `/etc/passwd`.
pub(crate) fn user_ids(user: &str) -> anyhow::Result<(u32, u32)> {
    let passwd = std::fs::read_to_string("/etc/passwd")?;
    passwd
        .lines()
        .map(|l| l.split(':').collect::<Vec<_>>())
        .find(|f| f.first() == Some(&user))
        .and_then(|f| Some((f.get(2)?.parse().ok()?, f.get(3)?.parse().ok()?)))
        .with_context(|| format!("no user {user}"))
}

/// Cloud Hypervisor and `virtiofsd` stand-ins, for tests: a VM unit serves
/// the mock API, and booting it starts a fake guest agent on its vsock socket.
#[cfg(test)]
pub mod fake {
    use std::collections::HashMap;
    use std::sync::{Arc, Mutex};

    use tokio::task::JoinHandle;

    use crate::ch::mock;
    use crate::supervise::Unit;

    #[derive(Debug, Default)]
    pub struct Vmm {
        units: Arc<Mutex<HashMap<String, Vec<JoinHandle<()>>>>>,
        pub vms: Mutex<HashMap<String, mock::Shared>>,
        pub argvs: Mutex<HashMap<String, Vec<String>>>,
    }

    impl Vmm {
        pub fn start(&self, unit: &Unit) -> anyhow::Result<()> {
            self.argvs
                .lock()
                .unwrap()
                .insert(unit.name.clone(), unit.argv.clone());
            let arg = |prefix: &str| {
                unit.argv
                    .iter()
                    .find_map(|a| a.strip_prefix(prefix))
                    .map(std::path::PathBuf::from)
            };
            let mut tasks = Vec::new();
            if unit.argv.iter().any(|a| a == "--net-softnet") {
                let dir = unit.writable.first().expect("Tart machine directory");
                tasks.push(crate::guest::fake::serve_direct(
                    &dir.join("guest.sock"),
                    || {},
                ));
            } else if unit.argv.iter().any(|a| a == "-T") {
                // A Tart SSH tunnel. Its sockets are the test's stand-ins.
            } else if unit.name.starts_with("anastro-vfs-") {
                let socket = arg("--socket-path=").expect("socket path");
                let listener = tokio::net::UnixListener::bind(&socket)?;
                tasks.push(tokio::spawn(async move {
                    let _keep = listener;
                    std::future::pending::<()>().await;
                }));
            } else {
                let socket = arg("path=").expect("api socket");
                let units = self.units.clone();
                let name = unit.name.clone();
                let (vm, task) = mock::serve(&socket, move |config| {
                    let guest = crate::guest::fake::serve(&config.vsock.socket, {
                        let (units, name) = (units.clone(), name.clone());
                        move || {
                            // The guest powered off: so does its VMM.
                            if let Some(tasks) = units.lock().unwrap().remove(&name) {
                                tasks.iter().for_each(JoinHandle::abort);
                            }
                        }
                    });
                    units
                        .lock()
                        .unwrap()
                        .get_mut(&name)
                        .expect("running")
                        .push(guest);
                });
                self.vms.lock().unwrap().insert(unit.name.clone(), vm);
                tasks.push(task);
            }
            self.units.lock().unwrap().insert(unit.name.clone(), tasks);
            Ok(())
        }

        pub fn stop(&self, name: &str) {
            if let Some(tasks) = self.units.lock().unwrap().remove(name) {
                tasks.iter().for_each(JoinHandle::abort);
            }
        }

        pub fn running(&self, name: &str) -> bool {
            let migrated = self
                .vms
                .lock()
                .unwrap()
                .get(name)
                .is_some_and(|vm| vm.lock().unwrap().exited);
            self.units.lock().unwrap().contains_key(name) && !migrated
        }

        /// How many times each VM was created.
        pub fn creates(&self, name: &str) -> usize {
            self.vms.lock().unwrap().get(name).map_or(0, |vm| {
                vm.lock()
                    .unwrap()
                    .calls
                    .iter()
                    .filter(|c| *c == "vm.create")
                    .count()
            })
        }
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;

    pub fn spec(name: &str) -> MachineSpec {
        MachineSpec {
            capabilities: Vec::new(),
            name: name.into(),
            cpus: 2,
            memory_bytes: 1 << 30,
            disk_bytes: 1 << 20,
            environment: Environment::Base,
            env: BTreeMap::from([("FROM_SPEC".into(), "1".into())]),
            workspace: None,
            slot: None,
        }
    }

    pub fn desired(
        id: Uuid,
        generation: u64,
        state: DesiredState,
        spec: MachineSpec,
    ) -> DesiredMachine {
        DesiredMachine {
            machine_id: id,
            generation,
            state,
            spec,
            migrate: None,
            incoming: None,
        }
    }

    pub struct Host {
        pub dir: tempfile::TempDir,
        pub vmm: Arc<fake::Vmm>,
        pub manager: Arc<Manager>,
    }

    pub async fn host() -> Host {
        let dir = tempfile::tempdir_in("/tmp").unwrap();
        let vmm = Arc::new(fake::Vmm::default());
        let manager = open(dir.path(), &vmm, None).await;
        Host { dir, vmm, manager }
    }

    async fn open(
        dir: &Path,
        vmm: &Arc<fake::Vmm>,
        nix: Option<Arc<crate::envs::NixEnvs>>,
    ) -> Arc<Manager> {
        open_with(dir, vmm, None, nix).await
    }

    async fn open_with(
        dir: &Path,
        vmm: &Arc<fake::Vmm>,
        dwfsd: Option<Dwfsd>,
        nix: Option<Arc<crate::envs::NixEnvs>>,
    ) -> Arc<Manager> {
        open_imaged(dir, &dir.join("image"), vmm, dwfsd, nix).await
    }

    /// A host in `dir`, booting the guest image at `image`.
    pub async fn open_imaged(
        dir: &Path,
        image: &Path,
        vmm: &Arc<fake::Vmm>,
        dwfsd: Option<Dwfsd>,
        nix: Option<Arc<crate::envs::NixEnvs>>,
    ) -> Arc<Manager> {
        open_networked(dir, image, vmm, dwfsd, nix, None).await
    }

    pub async fn open_networked(
        dir: &Path,
        image: &Path,
        vmm: &Arc<fake::Vmm>,
        dwfsd: Option<Dwfsd>,
        nix: Option<Arc<crate::envs::NixEnvs>>,
        net: Option<Network>,
    ) -> Arc<Manager> {
        let image = image.to_owned();
        std::fs::create_dir_all(&image).unwrap();
        std::fs::write(image.join("kernel"), "").unwrap();
        std::fs::write(image.join("rootfs"), "").unwrap();
        Manager::open(
            Settings {
                tart: None,
                devices: Default::default(),
                vm_dir: dir.join("vms"),
                workspaces: dir.join("ws"),
                dwfsd,
                guest: Some(GuestImage::load(&image).unwrap()),
                nix,
                cloud_hypervisor: "cloud-hypervisor".into(),
                virtiofsd: "virtiofsd".into(),
                virtiofsd_sandbox: "none".into(),
                vm_user: None,
                net,
                capacity: Resources {
                    cpus: 8,
                    memory_bytes: 16 << 30,
                    disk_bytes: 100 << 30,
                },
            },
            Supervisor::Fake(vmm.clone()),
        )
        .await
        .unwrap()
    }

    /// Converge on `desired` until `done` holds for what's observed.
    pub async fn until(
        manager: &Arc<Manager>,
        desired: &[DesiredMachine],
        done: impl Fn(&[ObservedMachine]) -> bool,
    ) -> Vec<ObservedMachine> {
        for _ in 0..200 {
            manager.converge(desired.to_vec());
            tokio::time::sleep(Duration::from_millis(25)).await;
            let seen = manager.observed();
            if done(&seen) {
                return seen;
            }
        }
        panic!("never converged: {:?}", manager.observed());
    }

    fn state(seen: &[ObservedMachine], id: Uuid) -> Option<ObservedState> {
        seen.iter().find(|m| m.machine_id == id).map(|m| m.state)
    }

    /// With the egress proxy on, a machine boots trusting a CA of its own,
    /// which the proxy is told of, whatever its env says. Not on Linux, where plugging a machine in makes a
    /// real tap.
    #[cfg(not(target_os = "linux"))]
    #[tokio::test]
    async fn machines_boot_trusting_their_own_ca() {
        let dir = tempfile::tempdir_in("/tmp").unwrap();
        let vmm = Arc::new(fake::Vmm::default());
        let list = dir.path().join("egress.json");
        let net = Network {
            bridge: "anbr0".into(),
            cidr: "10.213.0.0/16".parse().unwrap(),
            dns: Vec::new(),
            deny: Vec::new(),
            tap_user: None,
            egress: Some(crate::net::Egress {
                port: anastro_egress::PORT,
                machines: list.clone(),
            }),
        };
        let manager = open_networked(
            dir.path(),
            &dir.path().join("image"),
            &vmm,
            None,
            None,
            Some(net),
        )
        .await;
        let (a, b) = (Uuid::new_v4(), Uuid::new_v4());
        let mut off = spec("off");
        off.env
            .insert("ANASTRO_PACKAGE_FIREWALL".into(), "off".into());
        let run = [
            desired(a, 1, DesiredState::Running, spec("on")),
            desired(b, 1, DesiredState::Running, off),
        ];
        until(&manager, &run, |s| {
            s.len() == 2 && s.iter().all(|m| m.state == ObservedState::Running)
        })
        .await;
        let cmdline = |id: Uuid| {
            vmm.vms.lock().unwrap()[&format!("anastro-vm-{id}")]
                .lock()
                .unwrap()
                .config
                .clone()
                .unwrap()
                .payload
                .cmdline
        };
        let ca = |id: Uuid| manager.get(id).unwrap().record().egress_ca.unwrap();
        let (ca_a, ca_b) = (ca(a), ca(b));
        assert_ne!(ca_a, ca_b, "each its own");
        use base64::Engine;
        let der = |pem: &str| {
            base64::engine::general_purpose::STANDARD
                .encode(anastro_egress::ca::certificate(pem).unwrap())
        };
        assert!(cmdline(a).contains(&format!(" anastro.ca={}", der(&ca_a))));
        assert!(cmdline(b).contains(&format!(" anastro.ca={}", der(&ca_b))));
        let told: anastro_egress::Machines =
            serde_json::from_slice(&std::fs::read(&list).unwrap()).unwrap();
        let entry = |id: Uuid| told.machines.iter().find(|m| m.id == id).unwrap().clone();
        assert_eq!(entry(a).ca.as_deref(), Some(ca_a.as_str()));
        assert_eq!(
            entry(b).ca.as_deref(),
            Some(ca_b.as_str()),
            "a machine can't turn it off"
        );
        assert_ne!(entry(a).ip, entry(b).ip);
    }

    #[tokio::test]
    async fn runs_stops_and_destroys() {
        let h = host().await;
        let id = Uuid::new_v4();
        let vm = format!("anastro-vm-{id}");
        let run = [desired(id, 1, DesiredState::Running, spec("box"))];
        let seen = until(&h.manager, &run, |s| {
            state(s, id) == Some(ObservedState::Running)
        })
        .await;
        assert_eq!(seen[0].generation, 1);
        assert!(seen[0].last_activity.is_some());

        let config = h.vmm.vms.lock().unwrap()[&vm]
            .lock()
            .unwrap()
            .config
            .clone()
            .unwrap();
        assert_eq!(config.cpus.boot_vcpus, 2);
        assert_eq!(config.memory.size, 1 << 30);
        assert!(config.memory.shared, "virtio-fs needs shared memory");
        assert_eq!(config.disks.len(), 2);
        assert!(config.disks[0].readonly && !config.disks[1].readonly);
        assert_eq!(config.fs[0].tag, "workspace");
        assert_eq!(config.vsock.cid, 3);
        assert!(
            config
                .payload
                .cmdline
                .contains(&format!("anastro.machine={id}"))
        );
        let disk = h
            .dir
            .path()
            .join("vms/machines")
            .join(id.to_string())
            .join("rw.img");
        assert_eq!(std::fs::metadata(&disk).unwrap().len(), 1 << 20);
        assert_eq!(h.manager.free().cpus, 6);

        let stop = [desired(id, 2, DesiredState::Stopped, spec("box"))];
        let seen = until(&h.manager, &stop, |s| {
            s[0].state == ObservedState::Stopped && s[0].generation == 2
        })
        .await;
        assert_eq!(seen.len(), 1);
        assert!(!h.vmm.running(&vm), "its VM is gone");
        assert!(!h.vmm.running(&format!("anastro-vfs-{id}")));
        assert!(disk.exists(), "a stopped machine keeps its disk");
        assert_eq!(h.manager.free().cpus, 8);

        until(&h.manager, &run, |s| {
            state(s, id) == Some(ObservedState::Running)
        })
        .await;
        assert_eq!(h.vmm.creates(&vm), 1, "a fresh process per start");

        until(&h.manager, &[], |s| s.is_empty()).await;
        assert!(!h.vmm.running(&vm));
        assert!(!disk.parent().unwrap().exists(), "destroyed with its files");
    }

    #[tokio::test]
    async fn a_machine_saved_as_the_host_goes_down_is_restored_once() {
        let h = host().await;
        let id = Uuid::new_v4();
        let vm = format!("anastro-vm-{id}");
        let run = [desired(id, 1, DesiredState::Running, spec("box"))];
        until(&h.manager, &run, |s| {
            state(s, id) == Some(ObservedState::Running)
        })
        .await;

        h.manager.save_all().await;
        let dir = h.dir.path().join("vms/machines").join(id.to_string());
        assert!(dir.join("saved/config.json").exists(), "its VM saved");
        assert!(!h.vmm.running(&vm), "and stopped");
        assert_eq!(h.manager.observed()[0].state, ObservedState::Stopped);
        h.manager.converge(run.to_vec());
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(
            !h.vmm.running(&vm),
            "nothing starts again as the host goes down"
        );

        // The host is back: its next host agent restores the VM.
        let manager = open(h.dir.path(), &h.vmm, None).await;
        until(&manager, &run, |s| {
            state(s, id) == Some(ObservedState::Running)
        })
        .await;
        let calls = h.vmm.vms.lock().unwrap()[&vm].lock().unwrap().calls.clone();
        assert!(calls.contains(&"vm.restore".into()), "{calls:?}");
        assert!(!calls.contains(&"vm.create".into()), "restored, not booted");
        assert!(!dir.join("saved").exists(), "restored once");

        // Saved again, it boots if its spec changed while it was down.
        manager.save_all().await;
        let manager = open(h.dir.path(), &h.vmm, None).await;
        let mut bigger = spec("box");
        bigger.memory_bytes *= 2;
        let run = [desired(id, 2, DesiredState::Running, bigger)];
        until(&manager, &run, |s| {
            state(s, id) == Some(ObservedState::Running)
        })
        .await;
        let calls = h.vmm.vms.lock().unwrap()[&vm].lock().unwrap().calls.clone();
        assert!(calls.contains(&"vm.create".into()), "{calls:?}");
        assert!(!dir.join("saved").exists());
    }

    #[tokio::test]
    async fn diffs_pass_to_dwfsd() {
        use tower::ServiceExt;

        let dir = tempfile::tempdir_in("/tmp").unwrap();
        let vmm = Arc::new(fake::Vmm::default());
        let socket = dir.path().join("dwfsd.sock");
        let dwfsd = crate::dwfsd::fake::serve(&socket);
        let manager = open_with(dir.path(), &vmm, Some(Dwfsd::new(&socket)), None).await;
        let diff = |from: &str| {
            let router = crate::host_api::router(manager.clone());
            let body = serde_json::json!({"from": from, "to": "b", "patch": true});
            async move {
                let resp = router
                    .oneshot(
                        axum::http::Request::post("/v1/fs/diff")
                            .header("content-type", "application/json")
                            .body(axum::body::Body::from(body.to_string()))
                            .unwrap(),
                    )
                    .await
                    .unwrap();
                let status = resp.status();
                let body = axum::body::to_bytes(resp.into_body(), 1 << 20)
                    .await
                    .unwrap();
                (
                    status,
                    serde_json::from_slice::<serde_json::Value>(&body).unwrap(),
                )
            }
        };
        let (status, body) = diff("a").await;
        assert_eq!(status, axum::http::StatusCode::OK, "{body}");
        assert_eq!(
            (body["from"].as_str(), body["diff"].as_str()),
            (Some("a"), Some("d"))
        );
        assert_eq!(dwfsd.calls(), ["diff a b None"]);
        let (status, body) = diff("busy").await;
        assert_eq!(status, axum::http::StatusCode::CONFLICT, "{body}");
        assert!(body["detail"].as_str().unwrap().contains("not portable"));

        // Without dwfsd, nothing to ask.
        let bare = host().await;
        let resp = crate::host_api::router(bare.manager.clone())
            .oneshot(
                axum::http::Request::post("/v1/fs/diff")
                    .header("content-type", "application/json")
                    .body(axum::body::Body::from(r#"{"from":"a","to":"b"}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), axum::http::StatusCode::CONFLICT);
    }

    #[tokio::test]
    async fn a_workspace_is_mounted_checkpointed_and_unmounted() {
        use tower::ServiceExt;

        let dir = tempfile::tempdir_in("/tmp").unwrap();
        let vmm = Arc::new(fake::Vmm::default());
        let socket = dir.path().join("dwfsd.sock");
        let dwfsd = crate::dwfsd::fake::serve(&socket);
        let manager = open_with(dir.path(), &vmm, Some(Dwfsd::new(&socket)), None).await;
        let id = Uuid::new_v4();
        let ws = WorkspaceSpec {
            org: Uuid::new_v4(),
            workspace: Uuid::new_v4(),
            branch: Uuid::new_v4(),
        };
        let mut with_ws = spec("box");
        with_ws.workspace = Some(ws.clone());
        let run = [desired(id, 1, DesiredState::Running, with_ws.clone())];
        until(&manager, &run, |s| s[0].state == ObservedState::Running).await;
        assert_eq!(dwfsd.calls(), [format!("mount {}", ws.branch)]);

        // host/1: the guest flushes, then dwfsd seals and commits with the link.
        let checkpoint = |body: serde_json::Value| {
            let router = crate::host_api::router(manager.clone());
            async move {
                let resp = router
                    .oneshot(
                        axum::http::Request::post(format!("/v1/machines/{id}/checkpoint"))
                            .header("content-type", "application/json")
                            .body(axum::body::Body::from(body.to_string()))
                            .unwrap(),
                    )
                    .await
                    .unwrap();
                let status = resp.status();
                let body = axum::body::to_bytes(resp.into_body(), 1 << 20)
                    .await
                    .unwrap();
                (
                    status,
                    serde_json::from_slice::<serde_json::Value>(&body).unwrap(),
                )
            }
        };
        let link =
            serde_json::json!({"link": {"thread": Uuid::new_v4(), "entry": "c/7", "machine": id}});
        let (status, body) = checkpoint(link).await;
        assert_eq!(status, axum::http::StatusCode::OK, "{body}");
        assert_eq!(body["snapshot"], "s1");
        assert_eq!(dwfsd.calls().last().unwrap(), "checkpoint c/7");

        // A lease that can't be renewed pauses the machine with its mount,
        // until it renews.
        let vm_state = || {
            vmm.vms.lock().unwrap()[&format!("anastro-vm-{id}")]
                .lock()
                .unwrap()
                .state
                .clone()
        };
        dwfsd.pause(id, true);
        until(&manager, &run, |_| vm_state() == "Paused").await;
        assert_eq!(manager.observed()[0].state, ObservedState::Running);
        dwfsd.pause(id, false);
        until(&manager, &run, |_| vm_state() == "Running").await;
        dwfsd.pause(id, true);
        until(&manager, &run, |_| vm_state() == "Paused").await;

        // dwfsd restarted: the VM's share is dead, so the machine restarts
        // on a new mount.
        dwfsd.forget();
        until(&manager, &run, |_| dwfsd.calls().len() == 4).await;
        until(&manager, &run, |s| s[0].state == ObservedState::Running).await;
        assert_eq!(
            dwfsd.calls()[2..],
            [
                "unmount checkpoint=true".to_string(),
                format!("mount {}", ws.branch)
            ]
        );

        // A fenced lease never renews: the machine, still wanted here,
        // restarts on a new one rather than staying paused.
        dwfsd.fence(id);
        until(&manager, &run, |_| dwfsd.calls().len() == 6).await;
        until(&manager, &run, |s| s[0].state == ObservedState::Running).await;
        assert_eq!(
            dwfsd.calls()[4..],
            [
                "unmount checkpoint=true".to_string(),
                format!("mount {}", ws.branch)
            ]
        );
        assert_eq!(vm_state(), "Running");

        // Stopping checkpoints and unmounts once the VM is down.
        let stop = [desired(id, 2, DesiredState::Stopped, with_ws.clone())];
        until(&manager, &stop, |s| s[0].state == ObservedState::Stopped).await;
        assert_eq!(dwfsd.calls().last().unwrap(), "unmount checkpoint=true");
        let (status, _) = checkpoint(serde_json::json!({})).await;
        assert_eq!(status, axum::http::StatusCode::CONFLICT, "nothing mounted");

        // A machine without a workspace has nothing to checkpoint.
        let other = Uuid::new_v4();
        let plain = [
            desired(id, 2, DesiredState::Stopped, with_ws),
            desired(other, 1, DesiredState::Running, spec("plain")),
        ];
        until(&manager, &plain, |s| {
            state(s, other) == Some(ObservedState::Running)
        })
        .await;
        let resp = crate::host_api::router(manager.clone())
            .oneshot(
                axum::http::Request::post(format!("/v1/machines/{other}/checkpoint"))
                    .header("content-type", "application/json")
                    .body(axum::body::Body::from("{}"))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), axum::http::StatusCode::CONFLICT);
    }

    #[tokio::test]
    async fn adopts_running_vms_after_a_restart() {
        let h = host().await;
        let id = Uuid::new_v4();
        let vm = format!("anastro-vm-{id}");
        let run = [desired(id, 1, DesiredState::Running, spec("box"))];
        until(&h.manager, &run, |s| {
            state(s, id) == Some(ObservedState::Running)
        })
        .await;
        drop(h.manager);

        let manager = open(h.dir.path(), &h.vmm, None).await;
        assert_eq!(state(&manager.observed(), id), Some(ObservedState::Running));
        until(&manager, &run, |s| s[0].generation == 1).await;
        assert_eq!(h.vmm.creates(&vm), 1, "not restarted");
        assert!(h.vmm.running(&vm));
    }

    #[tokio::test]
    async fn restarts_for_a_new_spec_and_when_the_vm_exits() {
        let h = host().await;
        let id = Uuid::new_v4();
        let vm = format!("anastro-vm-{id}");
        let run = [desired(id, 1, DesiredState::Running, spec("box"))];
        until(&h.manager, &run, |s| {
            state(s, id) == Some(ObservedState::Running)
        })
        .await;

        // The env alone doesn't restart it.
        let mut env_only = spec("box");
        env_only.env.insert("MORE".into(), "x".into());
        let next = [desired(id, 2, DesiredState::Running, env_only.clone())];
        until(&h.manager, &next, |s| s[0].generation == 2).await;
        assert_eq!(h.vmm.creates(&vm), 1);
        assert_eq!(h.manager.get(id).unwrap().env()["MORE"], "x");

        let mut bigger = env_only;
        bigger.cpus = 4;
        let next = [desired(id, 3, DesiredState::Running, bigger)];
        until(&h.manager, &next, |s| {
            s[0].generation == 3 && s[0].state == ObservedState::Running
        })
        .await;
        let config = h.vmm.vms.lock().unwrap()[&vm]
            .lock()
            .unwrap()
            .config
            .clone()
            .unwrap();
        assert_eq!(config.cpus.boot_vcpus, 4);

        // The guest powers itself off: it's started again.
        crate::guest::shutdown(&h.manager.get(id).unwrap().vsock())
            .await
            .unwrap();
        assert!(!h.vmm.running(&vm));
        until(&h.manager, &next, |_| h.vmm.running(&vm)).await;
        until(&h.manager, &next, |s| s[0].state == ObservedState::Running).await;
    }

    #[tokio::test]
    async fn fails_without_a_buildable_environment() {
        let h = host().await;
        let id = Uuid::new_v4();
        let mut nix = spec("box");
        nix.environment = Environment::Nix {
            flake: "github:you/envs#python".into(),
        };
        let seen = until(
            &h.manager,
            &[desired(id, 1, DesiredState::Running, nix)],
            |s| state(s, id) == Some(ObservedState::Failed),
        )
        .await;
        assert!(
            seen[0]
                .error
                .as_deref()
                .unwrap()
                .contains("Nix environments")
        );
        assert_eq!(
            h.manager.free().cpus,
            6,
            "still wanted running: it keeps its share"
        );
    }

    #[tokio::test]
    async fn boots_nix_environments_from_its_own_store() {
        let dir = tempfile::tempdir_in("/tmp").unwrap();
        let vmm = Arc::new(fake::Vmm::default());
        let envs = crate::envs::NixEnvs::new(
            crate::envs::tests::fake_nix(dir.path(), false),
            dir.path().join("vms"),
            vec!["https://cache.example.com".into()],
            vec![],
        );
        let manager = open(dir.path(), &vmm, Some(Arc::new(envs))).await;
        let id = Uuid::new_v4();
        let mut nix = spec("box");
        nix.environment = Environment::Nix {
            flake: "github:you/envs#python".into(),
        };
        until(
            &manager,
            &[desired(id, 1, DesiredState::Running, nix)],
            |s| state(s, id) == Some(ObservedState::Running),
        )
        .await;
        let config = vmm.vms.lock().unwrap()[&format!("anastro-vm-{id}")]
            .lock()
            .unwrap()
            .config
            .clone()
            .unwrap();
        let store = dir.path().join("vms/nix/nix/store");
        assert_eq!(config.payload.kernel, store.join("def-kernel/Image"));
        assert_eq!(config.disks[0].path, store.join("abc-rootfs.img"));
        assert!(
            config
                .payload
                .cmdline
                .starts_with("root=/dev/vda ro init=/usr/bin/anastro-guest")
        );
    }

    #[test]
    fn hostnames() {
        assert_eq!(hostname("Auth Repro_2"), "auth-repro-2");
        assert_eq!(hostname("--"), "machine");
    }
}
