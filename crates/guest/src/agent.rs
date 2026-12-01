//! The guest agent: one [`GuestRequest`] per connection from the host agent
//! (§14). Linux commands run as `bash -lc` in the workspace, each in a process
//! group for interactive signals and a cgroup for its complete descendant tree.
//! macOS production listeners reject process creation because this crate has no
//! equivalent descendant-containment backend. A steer's `interrupt` is SIGINT
//! to the group, then SIGKILL after
//! `steer_grace` (§14.6), both sent by the host. Cleanup kills the cgroup too,
//! so changing session or parent cannot outlive the command. The environment
//! a process gets is a fixed base plus what the request carries: secrets reach
//! the guest per process this way, never in a file (§19.6).
//!
//! Commands and terminals are [`session`]s: kept by ID apart from the
//! connection that started them, so they run on across a live move, when
//! every connection resets, and the host agent on the new host attaches
//! again (§9.6).

use std::collections::BTreeMap;
use std::io;
#[cfg(target_os = "macos")]
use std::os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt};
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use agent_proto::guest::{
    GuestEvent, GuestRequest, GuestRequestClass, GuestRequestKind, MAX_CONTROL_REQUEST,
    SESSION_ID_MAX, WORKSPACE_READ_MAX, read_request_body, read_request_header,
};
use agent_proto::{ExecEvent, ExecRequest};
use anastro_agent_proto as agent_proto;
use rustix::process::{Pid, Signal, kill_process_group, test_kill_process_group};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::sync::{mpsc, oneshot, watch};
use tokio::time::{Instant, sleep_until};

use crate::browser::Browser;
use crate::containment::{BROWSER_PROCESS_LIMIT, Containment, Containments, SESSION_PROCESS_LIMIT};
use crate::response::{ResponseWriter, Responses};
use crate::session::{
    self, BoxFuture, CHILD_PROCESS_LIMIT, Control, End, Kind, STDERR, STDOUT, Session, Sessions,
};
use crate::text::Utf8Stream;
use crate::workspace_io::WorkspaceOwner;
use crate::workspace_root::WorkspaceRoot;

/// Where the host's `virtiofsd` share with the tag `workspace` is mounted.
#[cfg(target_os = "linux")]
pub const WORKSPACE: &str = "/workspace";
#[cfg(target_os = "macos")]
pub const WORKSPACE: &str = "/Users/anastro/workspace";

/// How long output is still read after a command exits, for what it wrote
/// last. A background job holding the pipes open past it loses the rest.
const DRAIN: Duration = Duration::from_millis(500);

/// How often sessions without a host are looked at.
const SWEEP: Duration = Duration::from_secs(5);

/// How often a terminal's foreground process is looked at.
const FOREGROUND_POLL: Duration = Duration::from_millis(500);

/// A terminal has one writer task and at most this many input or resize
/// commands waiting behind the write in progress. Terminal input arrives in
/// 16 KiB reads, so the production path retains at most 144 KiB between the
/// active write and this eight-command queue. Close has a separate priority
/// path and never waits for queue capacity.
const PTY_INPUT_QUEUE: usize = 8;

/// At most this many workspace filesystem operations may occupy Tokio
/// blocking threads. Acquiring a slot never waits, so a stuck filesystem
/// cannot grow an unbounded queue of more work behind it.
const WORKSPACE_FILESYSTEM_LIMIT: usize = 4;

/// Accepted sockets are bounded before a task is spawned. Header/body reads
/// have tighter limits so idle connections cannot consume all runtime work.
/// The pre-classification stage retains one fixed 12-byte header per task,
/// never a peer-declared allocation. A peer can use at most half of the
/// global connection budget, leaving room for a different management peer.
const INGRESS_CONNECTION_LIMIT: usize = 64;
const INGRESS_CONNECTIONS_PER_PEER: usize = 32;
const INGRESS_REQUEST_LIMIT: usize = 16;
const INGRESS_CLOSE_REQUEST_LIMIT: usize = 4;
const INGRESS_MANAGEMENT_REQUEST_LIMIT: usize = 4;
/// Charge twice the wire body for its receive buffer and deserialized values.
const INGRESS_BYTE_LIMIT: usize = 64 << 20;
const INGRESS_CLOSE_BYTE_LIMIT: usize = INGRESS_CLOSE_REQUEST_LIMIT * MAX_CONTROL_REQUEST * 2;
const INGRESS_MANAGEMENT_BYTE_LIMIT: usize =
    INGRESS_MANAGEMENT_REQUEST_LIMIT * MAX_CONTROL_REQUEST * 2;
const INGRESS_HEADER_TIMEOUT: Duration = Duration::from_secs(1);
const INGRESS_BODY_TIMEOUT: Duration = Duration::from_secs(30);

/// Operations have separate lifetime pools after bounded ingress. Interactive
/// requests use the ordinary pool and their 48-slot sublimit. Filesystem and
/// ordinary control work can use the remaining eight ordinary slots. Close
/// gets four slots, while Ping, Signal, Sync, and Shutdown get four protected
/// slots that invalid Close requests cannot consume. The total remains 64 and
/// every acquisition is fail-fast.
const OPERATION_LIMIT: usize = 64;
const CRITICAL_OPERATION_RESERVE: usize = 16;
const INTERACTIVE_OPERATION_LIMIT: usize = OPERATION_LIMIT - CRITICAL_OPERATION_RESERVE;
const MANAGEMENT_OPERATION_LIMIT: usize = 4;
const CLOSE_OPERATION_LIMIT: usize = 4;
const ORDINARY_OPERATION_LIMIT: usize =
    OPERATION_LIMIT - MANAGEMENT_OPERATION_LIMIT - CLOSE_OPERATION_LIMIT;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum OperationClass {
    Interactive,
    Ordinary,
    Close,
    Management,
}

impl OperationClass {
    fn for_kind(kind: GuestRequestKind) -> Self {
        match kind {
            GuestRequestKind::Exec
            | GuestRequestKind::AttachExec
            | GuestRequestKind::Terminal
            | GuestRequestKind::AttachTerminal
            | GuestRequestKind::Browser => Self::Interactive,
            GuestRequestKind::WorkspaceRead
            | GuestRequestKind::WorkspaceReadBounded
            | GuestRequestKind::WorkspaceWrite
            | GuestRequestKind::WorkspaceRemove
            | GuestRequestKind::WriteFile => Self::Ordinary,
            GuestRequestKind::Close => Self::Close,
            GuestRequestKind::Ping
            | GuestRequestKind::Signal
            | GuestRequestKind::Sync
            | GuestRequestKind::Shutdown => Self::Management,
        }
    }
}

#[derive(Clone)]
struct Operations {
    ordinary: Arc<tokio::sync::Semaphore>,
    interactive: Arc<tokio::sync::Semaphore>,
    close: Arc<tokio::sync::Semaphore>,
    management: Arc<tokio::sync::Semaphore>,
}

impl Operations {
    fn new(ordinary: usize, interactive: usize, close: usize, management: usize) -> Self {
        assert!(ordinary > 0);
        assert!(interactive > 0);
        assert!(interactive < ordinary);
        assert!(close > 0);
        assert!(management > 0);
        Self {
            ordinary: Arc::new(tokio::sync::Semaphore::new(ordinary)),
            interactive: Arc::new(tokio::sync::Semaphore::new(interactive)),
            close: Arc::new(tokio::sync::Semaphore::new(close)),
            management: Arc::new(tokio::sync::Semaphore::new(management)),
        }
    }

    fn try_acquire(&self, class: OperationClass) -> Result<OperationPermit, OperationError> {
        let (ordinary, interactive, dedicated) = match class {
            OperationClass::Interactive => {
                let ordinary = self
                    .ordinary
                    .clone()
                    .try_acquire_owned()
                    .map_err(|_| OperationError::Ordinary)?;
                let interactive = self
                    .interactive
                    .clone()
                    .try_acquire_owned()
                    .map_err(|_| OperationError::Interactive)?;
                (Some(ordinary), Some(interactive), None)
            }
            OperationClass::Ordinary => (
                Some(
                    self.ordinary
                        .clone()
                        .try_acquire_owned()
                        .map_err(|_| OperationError::Ordinary)?,
                ),
                None,
                None,
            ),
            OperationClass::Close => (
                None,
                None,
                Some(
                    self.close
                        .clone()
                        .try_acquire_owned()
                        .map_err(|_| OperationError::Close)?,
                ),
            ),
            OperationClass::Management => (
                None,
                None,
                Some(
                    self.management
                        .clone()
                        .try_acquire_owned()
                        .map_err(|_| OperationError::Management)?,
                ),
            ),
        };
        Ok(OperationPermit {
            _ordinary: ordinary,
            _interactive: interactive,
            _dedicated: dedicated,
        })
    }
}

impl Default for Operations {
    fn default() -> Self {
        Self::new(
            ORDINARY_OPERATION_LIMIT,
            INTERACTIVE_OPERATION_LIMIT,
            CLOSE_OPERATION_LIMIT,
            MANAGEMENT_OPERATION_LIMIT,
        )
    }
}

struct OperationPermit {
    _ordinary: Option<tokio::sync::OwnedSemaphorePermit>,
    _interactive: Option<tokio::sync::OwnedSemaphorePermit>,
    _dedicated: Option<tokio::sync::OwnedSemaphorePermit>,
}

#[derive(Debug, PartialEq, Eq)]
enum OperationError {
    Ordinary,
    Interactive,
    Close,
    Management,
}

impl std::fmt::Display for OperationError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.message())
    }
}

impl OperationError {
    fn message(&self) -> &'static str {
        match self {
            Self::Ordinary => "guest operation limit reached; retry later",
            Self::Interactive => "guest interactive operation limit reached; retry later",
            Self::Close => "guest close operation limit reached; retry later",
            Self::Management => "guest management operation limit reached; retry later",
        }
    }
}

#[derive(Clone)]
struct Ingress {
    connections: Arc<tokio::sync::Semaphore>,
    connections_per_peer: usize,
    peer_connections: Arc<Mutex<BTreeMap<IngressPeer, usize>>>,
    requests: Arc<tokio::sync::Semaphore>,
    close_requests: Arc<tokio::sync::Semaphore>,
    management_requests: Arc<tokio::sync::Semaphore>,
    bytes: Arc<tokio::sync::Semaphore>,
    close_bytes: Arc<tokio::sync::Semaphore>,
    management_bytes: Arc<tokio::sync::Semaphore>,
    header_timeout: Duration,
    body_timeout: Duration,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum IngressPeer {
    #[cfg(target_os = "linux")]
    Vsock(u32),
    Unix {
        pid: Option<i32>,
        uid: u32,
    },
    #[cfg(test)]
    Test(u64),
}

struct IngressConnection {
    _global: tokio::sync::OwnedSemaphorePermit,
    peer: IngressPeer,
    peers: Arc<Mutex<BTreeMap<IngressPeer, usize>>>,
}

impl Drop for IngressConnection {
    fn drop(&mut self) {
        let mut peers = self.peers.lock().expect("guest ingress peer counts");
        let count = peers
            .get_mut(&self.peer)
            .expect("admitted guest peer has a connection count");
        *count -= 1;
        if *count == 0 {
            peers.remove(&self.peer);
        }
    }
}

impl Ingress {
    #[cfg(test)]
    fn new(connections: usize, requests: usize, bytes: usize) -> Self {
        Self::with_limits(connections, connections, requests, bytes)
    }

    fn with_limits(
        connections: usize,
        connections_per_peer: usize,
        requests: usize,
        bytes: usize,
    ) -> Self {
        assert!(connections > 0);
        assert!(connections_per_peer > 0);
        assert!(connections_per_peer <= connections);
        assert!(requests > 0);
        assert!(bytes > 0);
        Self {
            connections: Arc::new(tokio::sync::Semaphore::new(connections)),
            connections_per_peer,
            peer_connections: Arc::new(Mutex::new(BTreeMap::new())),
            requests: Arc::new(tokio::sync::Semaphore::new(requests)),
            close_requests: Arc::new(tokio::sync::Semaphore::new(INGRESS_CLOSE_REQUEST_LIMIT)),
            management_requests: Arc::new(tokio::sync::Semaphore::new(
                INGRESS_MANAGEMENT_REQUEST_LIMIT,
            )),
            bytes: Arc::new(tokio::sync::Semaphore::new(bytes)),
            close_bytes: Arc::new(tokio::sync::Semaphore::new(INGRESS_CLOSE_BYTE_LIMIT)),
            management_bytes: Arc::new(tokio::sync::Semaphore::new(INGRESS_MANAGEMENT_BYTE_LIMIT)),
            header_timeout: INGRESS_HEADER_TIMEOUT,
            body_timeout: INGRESS_BODY_TIMEOUT,
        }
    }

    #[cfg(test)]
    fn with_timeouts(mut self, header: Duration, body: Duration) -> Self {
        self.header_timeout = header;
        self.body_timeout = body;
        self
    }

    fn try_connection(&self, peer: IngressPeer) -> Result<IngressConnection, IngressError> {
        let global = self
            .connections
            .clone()
            .try_acquire_owned()
            .map_err(|_| IngressError::Connections)?;
        let mut peers = self
            .peer_connections
            .lock()
            .expect("guest ingress peer counts");
        let count = peers.entry(peer).or_default();
        if *count >= self.connections_per_peer {
            return Err(IngressError::PeerConnections);
        }
        *count += 1;
        drop(peers);
        Ok(IngressConnection {
            _global: global,
            peer,
            peers: self.peer_connections.clone(),
        })
    }

    fn try_request(
        &self,
        kind: GuestRequestKind,
    ) -> Result<tokio::sync::OwnedSemaphorePermit, IngressError> {
        let (pool, error) = match OperationClass::for_kind(kind) {
            OperationClass::Interactive | OperationClass::Ordinary => {
                (&self.requests, IngressError::Requests)
            }
            OperationClass::Close => (&self.close_requests, IngressError::CloseRequests),
            OperationClass::Management => {
                (&self.management_requests, IngressError::ManagementRequests)
            }
        };
        pool.clone().try_acquire_owned().map_err(|_| error)
    }

    fn try_body(
        &self,
        kind: GuestRequestKind,
        body_len: usize,
    ) -> Result<tokio::sync::OwnedSemaphorePermit, IngressError> {
        let charge = body_len
            .checked_mul(2)
            .and_then(|charge| u32::try_from(charge).ok())
            .ok_or(IngressError::Bytes)?;
        let bytes = match OperationClass::for_kind(kind) {
            OperationClass::Interactive | OperationClass::Ordinary => &self.bytes,
            OperationClass::Close => &self.close_bytes,
            OperationClass::Management => &self.management_bytes,
        };
        bytes
            .clone()
            .try_acquire_many_owned(charge)
            .map_err(|_| IngressError::Bytes)
    }
}

impl Default for Ingress {
    fn default() -> Self {
        Self::with_limits(
            INGRESS_CONNECTION_LIMIT,
            INGRESS_CONNECTIONS_PER_PEER,
            INGRESS_REQUEST_LIMIT,
            INGRESS_BYTE_LIMIT,
        )
    }
}

#[derive(Debug)]
enum IngressError {
    Connections,
    PeerConnections,
    Requests,
    CloseRequests,
    ManagementRequests,
    Bytes,
}

impl std::fmt::Display for IngressError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.message())
    }
}

impl IngressError {
    fn message(&self) -> &'static str {
        match self {
            Self::Connections => "guest connection limit reached; retry later",
            Self::PeerConnections => "guest peer connection limit reached; retry later",
            Self::Requests => "guest request limit reached; retry later",
            Self::CloseRequests => "guest close request limit reached; retry later",
            Self::ManagementRequests => "guest management request limit reached; retry later",
            Self::Bytes => "guest request byte limit reached; retry later",
        }
    }
}

/// At most this many bounded read responses may retain a source buffer or a
/// serialized frame. The byte quota below bounds their source buffers; this
/// separate limit also bounds empty responses and per-frame encoding memory.
const WORKSPACE_READ_RESPONSE_LIMIT: usize = 8;

/// Source bytes reserved by bounded workspace reads. A request reserves its
/// full permitted size before it enters the filesystem and keeps the
/// reservation through the last response frame. One maximum-sized request
/// cannot consume the whole budget.
const WORKSPACE_READ_RESPONSE_BYTES: usize = WORKSPACE_READ_MAX * 2;

#[derive(Clone)]
struct WorkspaceFilesystem {
    slots: Arc<tokio::sync::Semaphore>,
}

impl WorkspaceFilesystem {
    fn new(limit: usize) -> Self {
        assert!(limit > 0);
        Self {
            slots: Arc::new(tokio::sync::Semaphore::new(limit)),
        }
    }

    fn try_acquire(&self) -> Result<WorkspaceFilesystemPermit, WorkspaceFilesystemError> {
        self.slots
            .clone()
            .try_acquire_owned()
            .map(|permit| WorkspaceFilesystemPermit { permit })
            .map_err(|_| WorkspaceFilesystemError::Busy)
    }
}

struct WorkspaceFilesystemPermit {
    permit: tokio::sync::OwnedSemaphorePermit,
}

impl WorkspaceFilesystemPermit {
    async fn run<T: Send + 'static>(
        self,
        operation: impl FnOnce() -> anyhow::Result<T> + Send + 'static,
    ) -> Result<T, WorkspaceFilesystemError> {
        match tokio::task::spawn_blocking(move || {
            // A cancelled, timed-out, or disconnected request drops its
            // JoinHandle, not the blocking syscall. Keep the slot until the
            // syscall itself returns.
            let _permit = self.permit;
            operation()
        })
        .await
        {
            Ok(result) => result.map_err(WorkspaceFilesystemError::Operation),
            Err(error) => Err(WorkspaceFilesystemError::Join(error)),
        }
    }
}

impl Default for WorkspaceFilesystem {
    fn default() -> Self {
        Self::new(WORKSPACE_FILESYSTEM_LIMIT)
    }
}

#[derive(Clone)]
struct WorkspaceReadResponses {
    slots: Arc<tokio::sync::Semaphore>,
    bytes: Arc<tokio::sync::Semaphore>,
}

impl WorkspaceReadResponses {
    fn new(slots: usize, byte_limit: usize) -> Self {
        assert!(byte_limit > WORKSPACE_READ_MAX);
        Self::with_limits(slots, byte_limit)
    }

    fn with_limits(slots: usize, byte_limit: usize) -> Self {
        assert!(slots > 0);
        assert!(byte_limit > 0);
        assert!(byte_limit <= u32::MAX as usize);
        assert!(byte_limit <= tokio::sync::Semaphore::MAX_PERMITS);
        Self {
            slots: Arc::new(tokio::sync::Semaphore::new(slots)),
            bytes: Arc::new(tokio::sync::Semaphore::new(byte_limit)),
        }
    }

    fn try_reserve(
        &self,
        bytes: usize,
    ) -> Result<WorkspaceReadResponsePermit, WorkspaceReadResponseError> {
        // Both acquisitions are fail-fast. acquire_many is atomic, so a
        // rejected request leaves no partial byte reservation or queued
        // waiter that could fragment or starve the remaining capacity.
        let bytes = u32::try_from(bytes).map_err(|_| WorkspaceReadResponseError::TooLarge)?;
        let slot = self
            .slots
            .clone()
            .try_acquire_owned()
            .map_err(|_| WorkspaceReadResponseError::SlotsBusy)?;
        let bytes = self
            .bytes
            .clone()
            .try_acquire_many_owned(bytes)
            .map_err(|_| WorkspaceReadResponseError::BytesBusy)?;
        Ok(WorkspaceReadResponsePermit {
            _slot: slot,
            _bytes: bytes,
        })
    }

    #[cfg(test)]
    fn available_slots(&self) -> usize {
        self.slots.available_permits()
    }

    #[cfg(test)]
    fn available_bytes(&self) -> usize {
        self.bytes.available_permits()
    }
}

impl Default for WorkspaceReadResponses {
    fn default() -> Self {
        Self::new(WORKSPACE_READ_RESPONSE_LIMIT, WORKSPACE_READ_RESPONSE_BYTES)
    }
}

struct WorkspaceReadResponsePermit {
    _slot: tokio::sync::OwnedSemaphorePermit,
    _bytes: tokio::sync::OwnedSemaphorePermit,
}

#[derive(Debug, PartialEq, Eq)]
enum WorkspaceReadResponseError {
    SlotsBusy,
    BytesBusy,
    TooLarge,
}

impl std::fmt::Display for WorkspaceReadResponseError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::SlotsBusy | Self::BytesBusy => {
                f.write_str("workspace read response capacity is busy; retry later")
            }
            Self::TooLarge => f.write_str("workspace read response reservation is too large"),
        }
    }
}

#[derive(Debug)]
enum WorkspaceFilesystemError {
    Busy,
    Operation(anyhow::Error),
    Join(tokio::task::JoinError),
}

impl std::fmt::Display for WorkspaceFilesystemError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Busy => f.write_str("workspace filesystem is busy; retry later"),
            Self::Operation(error) => error.fmt(f),
            Self::Join(error) => write!(f, "workspace filesystem task failed: {error}"),
        }
    }
}

pub enum Listen {
    #[cfg(target_os = "linux")]
    Vsock(u32),
    /// A standalone production-like listener for Linux development.
    #[cfg(target_os = "linux")]
    Unix(PathBuf),
    /// The macOS production listener, with the transport and workspace owner
    /// identities explicit.
    #[cfg(target_os = "macos")]
    Unix {
        socket: PathBuf,
        trusted_peer_uid: u32,
        workspace_owner: WorkspaceOwner,
    },
    /// A standalone test agent with a descriptor-pinned ordinary directory.
    /// Production launchers never use this variant.
    TestUnix { socket: PathBuf, workspace: PathBuf },
}

/// The browser's profile, on the machine's disk.
#[cfg(target_os = "linux")]
const BROWSER_PROFILE: &str = "/root/.cache/anastro/browser";
#[cfg(target_os = "macos")]
const BROWSER_PROFILE: &str = "/Users/anastro/Library/Caches/anastro/browser";

#[derive(Clone)]
struct HandlerState {
    sessions: Sessions,
    containment: Containments,
    browser: Arc<Browser>,
    workspace_filesystem: WorkspaceFilesystem,
    workspace_root: WorkspaceRoot,
    workspace_read_responses: WorkspaceReadResponses,
    ingress: Ingress,
    operations: Operations,
    responses: Responses,
    in_vm: bool,
    workspace_owner: Option<WorkspaceOwner>,
}

pub async fn serve(listen: Listen) -> anyhow::Result<()> {
    let sessions = Sessions::default();
    let test_fixture = matches!(&listen, Listen::TestUnix { .. });
    if let Listen::TestUnix { workspace, .. } = &listen
        && let Some(home) = workspace.parent().and_then(Path::to_str)
    {
        let _ = TEST_HOME.set(home.to_owned());
    }
    #[cfg(target_os = "macos")]
    let workspace_owner = match &listen {
        Listen::Unix {
            trusted_peer_uid,
            workspace_owner,
            ..
        } => {
            validate_macos_identities(*trusted_peer_uid, *workspace_owner)?;
            Some(*workspace_owner)
        }
        _ => None,
    };
    #[cfg(target_os = "linux")]
    let workspace_owner = None;
    let process_limit = CHILD_PROCESS_LIMIT * SESSION_PROCESS_LIMIT + BROWSER_PROCESS_LIMIT;
    let containment = Containments::new(test_fixture, process_limit)?;
    let browser = Arc::new(Browser::new(
        BROWSER_PROFILE,
        browser_env(),
        containment.clone(),
    ));
    let workspace_filesystem = WorkspaceFilesystem::default();
    // This is the only production pathname lookup. Every request receives a
    // close-on-exec duplicate of this attested descriptor.
    let workspace_root = match &listen {
        Listen::TestUnix { workspace, .. } => WorkspaceRoot::open_fixture(workspace)?,
        #[cfg(target_os = "linux")]
        Listen::Vsock(_) | Listen::Unix(_) => WorkspaceRoot::open_production(Path::new(WORKSPACE))?,
        #[cfg(not(target_os = "linux"))]
        Listen::Unix { .. } => WorkspaceRoot::open_production(Path::new(WORKSPACE))?,
    };
    let ingress = Ingress::default();
    let operations = Operations::default();
    let responses = Responses::default();
    let workspace_read_responses = WorkspaceReadResponses::default();
    #[cfg(target_os = "macos")]
    tokio::spawn(crate::gateway::run());
    tokio::spawn({
        let sessions = sessions.clone();
        async move {
            loop {
                tokio::time::sleep(SWEEP).await;
                sessions.sweep(std::time::Instant::now());
            }
        }
    });
    #[cfg(target_os = "linux")]
    let in_vm = matches!(listen, Listen::Vsock(_));
    #[cfg(not(target_os = "linux"))]
    let in_vm = false;
    let handler = HandlerState {
        sessions,
        containment,
        browser,
        workspace_filesystem,
        workspace_root,
        workspace_read_responses,
        ingress,
        operations,
        responses,
        in_vm,
        workspace_owner,
    };
    match listen {
        #[cfg(target_os = "linux")]
        Listen::Vsock(port) => {
            use tokio_vsock::{VMADDR_CID_ANY, VMADDR_CID_HOST, VsockAddr, VsockListener};
            tokio::spawn(crate::gateway::run());
            let listener = VsockListener::bind(VsockAddr::new(VMADDR_CID_ANY, port))?;
            log(format!("listening on vsock port {port}"));
            loop {
                let (stream, peer) = listener.accept().await?;
                // Only the host agent: not a process in the guest.
                if peer.cid() != VMADDR_CID_HOST {
                    continue;
                }
                let Ok(connection) = handler
                    .ingress
                    .try_connection(IngressPeer::Vsock(peer.cid()))
                else {
                    continue;
                };
                let handler = handler.clone();
                tokio::spawn(async move {
                    handle(stream, connection, handler).await;
                });
            }
        }
        #[cfg(target_os = "linux")]
        Listen::Unix(socket) => {
            let _ = std::fs::remove_file(&socket);
            let listener = tokio::net::UnixListener::bind(&socket)?;
            loop {
                let (stream, _) = listener.accept().await?;
                let Ok(peer) = unix_ingress_peer(&stream, None) else {
                    continue;
                };
                let Ok(connection) = handler.ingress.try_connection(peer) else {
                    continue;
                };
                let handler = handler.clone();
                tokio::spawn(async move {
                    handle(stream, connection, handler).await;
                });
            }
        }
        #[cfg(target_os = "macos")]
        Listen::Unix {
            socket,
            trusted_peer_uid,
            ..
        } => {
            let listener = bind_production_unix(&socket)?;
            loop {
                let (stream, _) = listener.accept().await?;
                let Ok(peer) = unix_ingress_peer(&stream, Some(trusted_peer_uid)) else {
                    continue;
                };
                let Ok(connection) = handler.ingress.try_connection(peer) else {
                    continue;
                };
                let handler = handler.clone();
                tokio::spawn(async move {
                    handle(stream, connection, handler).await;
                });
            }
        }
        Listen::TestUnix { socket, .. } => {
            let _ = std::fs::remove_file(&socket);
            let listener = tokio::net::UnixListener::bind(&socket)?;
            loop {
                let (stream, _) = listener.accept().await?;
                let Ok(peer) = unix_ingress_peer(&stream, None) else {
                    continue;
                };
                let Ok(connection) = handler.ingress.try_connection(peer) else {
                    continue;
                };
                let handler = handler.clone();
                tokio::spawn(async move {
                    handle(stream, connection, handler).await;
                });
            }
        }
    }
}

fn unix_ingress_peer(
    stream: &tokio::net::UnixStream,
    trusted_peer_uid: Option<u32>,
) -> io::Result<IngressPeer> {
    ensure_cloexec(stream)?;
    let credentials = stream.peer_cred()?;
    authorize_unix_peer(trusted_peer_uid, credentials.uid())?;
    Ok(IngressPeer::Unix {
        pid: credentials.pid(),
        uid: credentials.uid(),
    })
}

fn ensure_cloexec(fd: &impl std::os::fd::AsFd) -> io::Result<()> {
    let flags = rustix::io::fcntl_getfd(fd)?;
    if !flags.contains(rustix::io::FdFlags::CLOEXEC) {
        rustix::io::fcntl_setfd(fd, flags | rustix::io::FdFlags::CLOEXEC)?;
    }
    if !rustix::io::fcntl_getfd(fd)?.contains(rustix::io::FdFlags::CLOEXEC) {
        return Err(io::Error::other("Unix socket is inheritable"));
    }
    Ok(())
}

#[cfg(target_os = "macos")]
fn bind_production_unix(socket: &Path) -> io::Result<tokio::net::UnixListener> {
    if rustix::process::getuid().as_raw() != 0 {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "the production macOS guest listener must run as root",
        ));
    }
    bind_secure_unix(socket, 0)
}

#[cfg(target_os = "macos")]
fn bind_secure_unix(socket: &Path, owner_uid: u32) -> io::Result<tokio::net::UnixListener> {
    let parent = socket
        .parent()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "Unix socket has no parent"))?;
    let parent_metadata = std::fs::symlink_metadata(parent)?;
    if !parent_metadata.file_type().is_dir()
        || parent_metadata.uid() != owner_uid
        || parent_metadata.mode() & 0o022 != 0
    {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "Unix socket parent is not protected by its owner",
        ));
    }

    match std::fs::symlink_metadata(socket) {
        Ok(metadata) if metadata.file_type().is_socket() && metadata.uid() == owner_uid => {
            std::fs::remove_file(socket)?;
        }
        Ok(_) => {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "refusing to replace an untrusted Unix socket path",
            ));
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }

    let listener = tokio::net::UnixListener::bind(socket)?;
    let result = (|| {
        std::fs::set_permissions(socket, std::fs::Permissions::from_mode(0o600))?;
        let metadata = std::fs::symlink_metadata(socket)?;
        if !metadata.file_type().is_socket()
            || metadata.uid() != owner_uid
            || metadata.mode() & 0o777 != 0o600
        {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "bound Unix socket identity changed",
            ));
        }
        ensure_cloexec(&listener)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(socket);
    }
    result.map(|()| listener)
}

fn authorize_unix_peer(trusted_peer_uid: Option<u32>, actual_uid: u32) -> io::Result<()> {
    if trusted_peer_uid.is_some_and(|expected| expected != actual_uid) {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "untrusted Unix peer",
        ));
    }
    Ok(())
}

#[cfg(target_os = "macos")]
fn validate_macos_identities(
    trusted_peer_uid: u32,
    workspace_owner: WorkspaceOwner,
) -> anyhow::Result<()> {
    anyhow::ensure!(
        trusted_peer_uid == 0,
        "the trusted macOS transport peer must be root"
    );
    anyhow::ensure!(
        workspace_owner.uid != 0 && workspace_owner.gid != 0,
        "the macOS workspace owner must be unprivileged"
    );
    Ok(())
}

pub fn log(msg: impl std::fmt::Display) {
    eprintln!("anastro-guest: {msg}");
}

async fn handle<S: AsyncRead + AsyncWrite + Send + 'static>(
    stream: S,
    ingress_connection: IngressConnection,
    state: HandlerState,
) {
    let HandlerState {
        sessions,
        containment,
        browser,
        workspace_filesystem,
        workspace_root,
        workspace_read_responses,
        ingress,
        operations,
        responses,
        in_vm,
        workspace_owner,
    } = state;
    let (mut r, w) = tokio::io::split(stream);
    let mut w = ResponseWriter::new(w, responses);
    let header_deadline = Instant::now() + ingress.header_timeout;
    let header = match tokio::time::timeout_at(header_deadline, read_request_header(&mut r)).await {
        Ok(Ok(Some(header))) => header,
        Ok(Ok(None)) => return,
        Ok(Err(_)) => {
            let _ = reply_error(&mut w, "bad request").await;
            return;
        }
        Err(_) => {
            let _ = reply_error(&mut w, "bad request: header timed out").await;
            return;
        }
    };
    // Classification happens before request admission. Partial headers hold
    // only the bounded connection and peer reservations. Once the kind is
    // known, ordinary traffic cannot consume Close or management ingress or
    // response capacity.
    w.configure(header.kind());
    let request_slot = match ingress.try_request(header.kind()) {
        Ok(permit) => permit,
        Err(error) => {
            let _ = reply_error(&mut w, error.message()).await;
            return;
        }
    };
    let mut filesystem_permit = if header.class() == GuestRequestClass::Filesystem {
        match workspace_filesystem.try_acquire() {
            Ok(permit) => Some(permit),
            Err(_) => {
                let _ = reply_error(&mut w, "workspace filesystem is busy; retry later").await;
                return;
            }
        }
    } else {
        None
    };
    let body_bytes = match ingress.try_body(header.kind(), header.body_len()) {
        Ok(permit) => permit,
        Err(error) => {
            let _ = reply_error(&mut w, error.message()).await;
            return;
        }
    };
    let req =
        match tokio::time::timeout(ingress.body_timeout, read_request_body(&mut r, header)).await {
            Ok(Ok(req)) => req,
            Ok(Err(_)) => {
                let _ = reply_error(&mut w, "bad request").await;
                return;
            }
            Err(_) => {
                let _ = reply_error(&mut w, "bad request: body timed out").await;
                return;
            }
        };
    drop(request_slot);
    drop(ingress_connection);
    if !valid_request_identifiers(&req) {
        let _ = reply_error(&mut w, "session identifier is too long").await;
        return;
    }
    let _operation = match operations.try_acquire(OperationClass::for_kind(header.kind())) {
        Ok(permit) => permit,
        Err(error) => {
            let _ = reply_error(&mut w, error.message()).await;
            return;
        }
    };
    // Keep the lifetime permit in the handler's outer scope. Every dispatch
    // exit drops it, including terminal/browser disconnects, errors, and task
    // cancellation.
    let mut body_bytes = Some(body_bytes);
    if header.class() == GuestRequestClass::Other {
        drop(body_bytes.take());
    }
    let result: io::Result<()> = async move {
        match req {
            GuestRequest::Ping => {
                w.write_event(&GuestEvent::Ready {
                    version: env!("CARGO_PKG_VERSION").into(),
                    sessions: true,
                })
                .await
            }
            GuestRequest::Exec(req) => exec(req, r, w, &sessions, &containment).await,
            GuestRequest::AttachExec {
                session,
                stdout,
                stderr,
            } => match sessions.get(&session).filter(|s| s.kind == Kind::Exec) {
                Some(s) => {
                    session::serve_exec_bounded(s.attach([stdout, stderr]), r, w, false).await
                }
                None => reply_error(&mut w, "command session not found").await,
            },
            GuestRequest::Signal { signal } => match sessions.signal_execs(signal) {
                Ok(()) => w.write_event(&GuestEvent::Done).await,
                Err(_) => reply_error(&mut w, "signal failed").await,
            },
            GuestRequest::Terminal {
                rows,
                cols,
                env,
                session,
            } => terminal(rows, cols, &env, session, r, w, (&sessions, &containment)).await,
            GuestRequest::AttachTerminal { session, offset } => {
                match sessions.get(&session).filter(|s| s.kind == Kind::Terminal) {
                    Some(s) => {
                        session::serve_terminal_bounded(s.attach([offset, 0]), r, w, false).await
                    }
                    None => reply_error(&mut w, "terminal session not found").await,
                }
            }
            GuestRequest::Close { session } => {
                if sessions.close(&session) {
                    w.write_event(&GuestEvent::Done).await
                } else {
                    reply_error(&mut w, "session not found").await
                }
            }
            GuestRequest::Sync => {
                let permit = filesystem_permit
                    .take()
                    .expect("filesystem header acquired a permit");
                let body_bytes = body_bytes.take().expect("filesystem body is reserved");
                let workspace_root = workspace_root.clone();
                sync_workspace(&mut w, permit, move || {
                    let _body_bytes = body_bytes;
                    sync_all(&workspace_root)
                })
                .await
            }
            GuestRequest::WriteFile(req) => {
                let permit = filesystem_permit
                    .take()
                    .expect("filesystem header acquired a permit");
                let body_bytes = body_bytes.take().expect("filesystem body is reserved");
                let workspace_root = workspace_root.clone();
                match permit
                    .run(move || {
                        let _body_bytes = body_bytes;
                        crate::files::write_owned(&workspace_root, &req, workspace_owner)
                            .map_err(anyhow::Error::from)
                    })
                    .await
                {
                    Ok(crate::files::Outcome::Written(done)) => {
                        w.write_event(&GuestEvent::Written(done)).await
                    }
                    Ok(crate::files::Outcome::Conflict(sha256)) => {
                        w.write_event(&GuestEvent::Conflict { sha256 }).await
                    }
                    Err(WorkspaceFilesystemError::Operation(_)) => {
                        reply_error(&mut w, "workspace write failed").await
                    }
                    Err(_) => reply_error(&mut w, "workspace write failed").await,
                }
            }
            GuestRequest::Browser => match sessions.acquire_browser() {
                Err(error) => reply_error(&mut w, &error).await,
                Ok(_browser_permit) => match browser.connect().await {
                    Ok((mut devtools, path)) => {
                        w.write_event(&GuestEvent::Browser { path }).await?;
                        // Until either side hangs up; a reset is how they do.
                        let mut stream = tokio::io::join(r, w.into_inner());
                        let _ = tokio::io::copy_bidirectional(&mut stream, &mut devtools).await;
                        Ok(())
                    }
                    Err(_) => reply_error(&mut w, "browser unavailable").await,
                },
            },
            GuestRequest::WorkspaceRead { .. } => {
                drop(filesystem_permit.take());
                drop(body_bytes.take());
                reply_error(
                    &mut w,
                    "unbounded workspace reads are unsupported; restart the host agent",
                )
                .await
            }
            GuestRequest::WorkspaceReadBounded { path, max } => {
                let max = match usize::try_from(max) {
                    Ok(max) if max <= WORKSPACE_READ_MAX => max,
                    Ok(_) | Err(_) => {
                        return reply_error(&mut w, "workspace read limit is too large").await;
                    }
                };
                let response = match workspace_read_responses.try_reserve(max) {
                    Ok(response) => response,
                    Err(_) => {
                        return reply_error(
                            &mut w,
                            "workspace read response capacity is busy; retry later",
                        )
                        .await;
                    }
                };
                let permit = filesystem_permit
                    .take()
                    .expect("filesystem header acquired a permit");
                let body_bytes = body_bytes.take().expect("filesystem body is reserved");
                let workspace_root = workspace_root.clone();
                read_workspace_bounded(&mut w, permit, response, move || {
                    let _body_bytes = body_bytes;
                    // Keep parent traversal, descriptor pinning, open, and
                    // read in one admitted operation.
                    crate::workspace_io::read_file(&workspace_root, &path, max)
                })
                .await
            }
            GuestRequest::WorkspaceWrite {
                path,
                mode,
                content,
            } => {
                let permit = filesystem_permit
                    .take()
                    .expect("filesystem header acquired a permit");
                let body_bytes = body_bytes.take().expect("filesystem body is reserved");
                let workspace_root = workspace_root.clone();
                match permit
                    .run(move || {
                        let _body_bytes = body_bytes;
                        crate::workspace_io::write_file_owned(
                            &workspace_root,
                            &path,
                            mode,
                            &content,
                            workspace_owner,
                        )
                    })
                    .await
                {
                    Ok(()) => w.write_event(&GuestEvent::Done).await,
                    Err(_) => reply_error(&mut w, "workspace write failed").await,
                }
            }
            GuestRequest::WorkspaceRemove { path } => {
                let permit = filesystem_permit
                    .take()
                    .expect("filesystem header acquired a permit");
                let body_bytes = body_bytes.take().expect("filesystem body is reserved");
                let workspace_root = workspace_root.clone();
                match permit
                    .run(move || {
                        let _body_bytes = body_bytes;
                        crate::workspace_io::remove_file(&workspace_root, &path)
                    })
                    .await
                {
                    Ok(()) => w.write_event(&GuestEvent::Done).await,
                    Err(_) => reply_error(&mut w, "workspace remove failed").await,
                }
            }
            GuestRequest::Shutdown => {
                sessions.begin_shutdown();
                browser.shutdown().await;
                sessions.wait_all().await;
                containment.shutdown();
                let _ = w.write_event(&GuestEvent::Done).await;
                let _ = w.shutdown().await;
                if !in_vm {
                    std::process::exit(0);
                }
                tokio::task::spawn_blocking(power_off).await?;
                Ok(())
            }
        }
    }
    .await;
    if let Err(e) = result
        && e.kind() != io::ErrorKind::BrokenPipe
    {
        log(format!("connection: {e}"));
    }
}

fn valid_request_identifiers(request: &GuestRequest) -> bool {
    let session = match request {
        GuestRequest::Exec(request) => request.session.as_deref(),
        GuestRequest::AttachExec { session, .. }
        | GuestRequest::AttachTerminal { session, .. }
        | GuestRequest::Close { session } => Some(session.as_str()),
        GuestRequest::Terminal { session, .. } => session.as_deref(),
        _ => None,
    };
    session.is_none_or(|session| session.len() <= SESSION_ID_MAX)
}

async fn reply_error<W: AsyncWrite + Unpin>(
    w: &mut ResponseWriter<W>,
    message: &str,
) -> io::Result<()> {
    w.write_error(message).await
}

async fn sync_workspace(
    w: &mut ResponseWriter<impl AsyncWrite + Unpin>,
    permit: WorkspaceFilesystemPermit,
    operation: impl FnOnce() -> io::Result<()> + Send + 'static,
) -> io::Result<()> {
    match permit
        .run(move || operation().map_err(anyhow::Error::from))
        .await
    {
        Ok(()) => w.write_event(&GuestEvent::Done).await,
        Err(_) => reply_error(w, "workspace sync failed").await,
    }
}

async fn read_workspace_bounded(
    w: &mut ResponseWriter<impl AsyncWrite + Unpin>,
    permit: WorkspaceFilesystemPermit,
    response: WorkspaceReadResponsePermit,
    operation: impl FnOnce() -> anyhow::Result<Vec<u8>> + Send + 'static,
) -> io::Result<()> {
    match permit
        .run(move || operation().map(|data| (data, response)))
        .await
    {
        // The blocking operation has returned and released its slot. Network
        // backpressure must not consume workspace filesystem capacity. Keep
        // the response reservation until all source bytes and the terminal
        // frame have been transmitted.
        Ok((data, _response)) => write_workspace_data(w, &data).await,
        Err(_) => reply_error(w, "workspace read failed").await,
    }
}

async fn write_workspace_data(
    w: &mut ResponseWriter<impl AsyncWrite + Unpin>,
    data: &[u8],
) -> io::Result<()> {
    // Base64 keeps binary compact in JSON. Keep each frame well below the
    // protocol's 16 MiB ceiling.
    for data in data.chunks(anastro_agent_proto::guest::WORKSPACE_READ_CHUNK) {
        w.write_workspace_chunk(data).await?;
    }
    w.write_event(&GuestEvent::WorkspaceDataEnd).await
}

fn parse_signal(signal: i32) -> Result<Signal, String> {
    Signal::from_named_raw(signal).ok_or_else(|| format!("unknown signal {signal}"))
}

/// A command's process group.
struct Group {
    pgid: Pid,
    containment: Arc<Containment>,
}

impl Control for Group {
    fn signal(&self, signal: i32) -> Result<(), String> {
        let sig = parse_signal(signal)?;
        if sig == Signal::KILL {
            self.containment.kill();
        }
        kill_process_group(self.pgid, sig).map_err(|e| e.to_string())
    }

    fn close(&self) {
        self.containment.kill();
        let _ = kill_process_group(self.pgid, Signal::KILL);
    }
}

/// A `--test-workspace` agent's HOME: it runs as the test's user, who can't
/// read the machine's.
static TEST_HOME: std::sync::OnceLock<String> = std::sync::OnceLock::new();

/// What every process the agent starts gets, under the request's own.
fn base_env() -> BTreeMap<&'static str, &'static str> {
    let mut env = machine_env();
    if let Some(home) = TEST_HOME.get() {
        env.insert("HOME", home);
    }
    env
}

#[cfg(target_os = "linux")]
fn machine_env() -> BTreeMap<&'static str, &'static str> {
    BTreeMap::from([
        (
            "PATH",
            "/root/.local/bin:/root/.nix-profile/bin:/nix/var/nix/profiles/default/bin:/usr/local/bin:/usr/bin:/bin",
        ),
        ("HOME", "/root"),
        ("USER", "root"),
        ("LOGNAME", "root"),
        ("SHELL", "/bin/bash"),
        ("LANG", "C.UTF-8"),
        ("SSL_CERT_FILE", "/etc/ssl/certs/ca-certificates.crt"),
        ("NIX_SSL_CERT_FILE", "/etc/ssl/certs/ca-certificates.crt"),
        // Node and Bun, and Python's requests, which bring their own CAs
        // otherwise: the system's, with the package firewall's (init.rs).
        ("NODE_EXTRA_CA_CERTS", "/etc/ssl/certs/ca-certificates.crt"),
        ("REQUESTS_CA_BUNDLE", "/etc/ssl/certs/ca-certificates.crt"),
        // nix-ld runs binaries built for other Linuxes with these (rootfs.nix).
        ("NIX_LD", "/usr/lib/nix-ld/ld.so"),
        ("NIX_LD_LIBRARY_PATH", "/usr/lib/nix-ld/lib"),
        // uv's own Python, which runs prebuilt wheels through nix-ld.
        ("UV_PYTHON_PREFERENCE", "only-managed"),
    ])
}

#[cfg(target_os = "macos")]
fn machine_env() -> BTreeMap<&'static str, &'static str> {
    BTreeMap::from([
        (
            "PATH",
            "/var/lib/anastro-guest/bin:/Users/anastro/.nix-profile/bin:/nix/var/nix/profiles/default/bin:/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin",
        ),
        ("HOME", "/Users/anastro"),
        ("USER", "anastro"),
        ("LOGNAME", "anastro"),
        ("SHELL", "/bin/bash"),
        ("LANG", "en_US.UTF-8"),
        ("ANASTRO_HOST_SOCKET", "/var/lib/anastro-guest/host.sock"),
        ("GIT_CONFIG_SYSTEM", "/var/lib/anastro-guest/gitconfig"),
    ])
}

/// The browser's: fontconfig's file is in the image's `/etc` (rootfs.nix).
fn browser_env() -> Vec<(String, String)> {
    base_env()
        .into_iter()
        .chain([("FONTCONFIG_FILE", "/etc/fonts/fonts.conf")])
        .map(|(k, v)| (k.to_owned(), v.to_owned()))
        .collect()
}

/// A command's directory: relative to the workspace, which is the default.
fn resolve_cwd(cwd: Option<&str>) -> PathBuf {
    let ws = Path::new(WORKSPACE);
    match cwd {
        Some(c) => ws.join(c),
        None if ws.is_dir() => ws.into(),
        None => "/".into(),
    }
}

async fn exec(
    req: ExecRequest,
    r: impl AsyncRead + Unpin + Send + 'static,
    mut w: ResponseWriter<impl AsyncWrite + Unpin>,
    sessions: &Sessions,
    containments: &Containments,
) -> io::Result<()> {
    let legacy = req.session.is_none();
    let id = req.session.clone().unwrap_or_else(|| sessions.new_id());
    if sessions.get(&id).is_some() {
        return reply_error(
            &mut w,
            "command session already exists; a command is never run twice",
        )
        .await;
    }
    let started = sessions.start(&id, Kind::Exec, || {
        let containment = Arc::new(containments.session()?);
        let env = base_env()
            .into_iter()
            .map(|(key, value)| (key.to_owned(), value.to_owned()))
            .chain(
                req.env
                    .iter()
                    .map(|(key, value)| (key.clone(), value.clone())),
            )
            .collect::<Vec<_>>();
        let mut child = containment
            .command("bash", &env)
            .arg("-lc")
            .arg(&req.command)
            .current_dir(resolve_cwd(req.cwd.as_deref()))
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .process_group(0)
            .kill_on_drop(true)
            .spawn()
            .map_err(|_| "command start failed".to_owned())?;
        let pgid = child
            .id()
            .and_then(|id| Pid::from_raw(id as i32))
            .expect("a running child has a pid");
        let out = (
            child.stdout.take().expect("piped"),
            child.stderr.take().expect("piped"),
        );
        Ok((
            Arc::new(Group {
                pgid,
                containment: containment.clone(),
            }) as Arc<dyn Control>,
            (child, pgid, out, containment),
        ))
    });
    let (session, (child, pgid, (stdout, stderr), containment)) = match started {
        Ok(started) => started,
        Err(message) => {
            return w
                .write_event(&GuestEvent::Exec(ExecEvent::Error { message }))
                .await;
        }
    };
    let att = session.attach([0, 0]);
    tokio::spawn(run_exec(
        session,
        child,
        pgid,
        stdout,
        stderr,
        req.timeout_secs,
        containment,
    ));
    session::serve_exec_bounded(att, r, w, legacy).await
}

/// A command from its start to its end, whoever is attached.
async fn run_exec(
    session: Arc<Session>,
    mut child: tokio::process::Child,
    pgid: Pid,
    stdout: impl AsyncRead + Unpin + Send + 'static,
    stderr: impl AsyncRead + Unpin + Send + 'static,
    timeout_secs: Option<u64>,
    containment: Arc<Containment>,
) {
    let mut pumps = [
        tokio::spawn(pump(stdout, STDOUT, session.clone())),
        tokio::spawn(pump(stderr, STDERR, session.clone())),
    ];
    let deadline = timeout_secs.map(|s| Instant::now() + Duration::from_secs(s));
    let mut timed_out = false;
    let status = loop {
        tokio::select! {
            status = child.wait() => break status,
            _ = sleep_until(deadline.unwrap_or_else(Instant::now)), if deadline.is_some() && !timed_out => {
                timed_out = true;
                containment.kill();
                let _ = kill_process_group(pgid, Signal::KILL);
            }
        }
    };
    // The shell may exit while jobs it started still hold its pipes. End the
    // complete contained tree before draining and releasing its lifetime
    // permit. The process-group kill retains the macOS behavior.
    containment.kill();
    let _ = kill_process_group(pgid, Signal::KILL);
    let _ = tokio::time::timeout(DRAIN, async {
        for p in &mut pumps {
            let _ = p.await;
        }
    })
    .await;
    for p in pumps {
        p.abort();
    }
    containment.kill_and_wait().await;
    while test_kill_process_group(pgid).is_ok() {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let mut events = Vec::new();
    if timed_out {
        let message = format!("timed out after {}s", timeout_secs.expect("had a deadline"));
        events.push(ExecEvent::Error { message });
    }
    match status {
        Ok(status) => events.push(ExecEvent::Exit {
            code: status.code(),
            signal: status.signal(),
        }),
        Err(_) => events.push(ExecEvent::Error {
            message: "waiting for command failed".into(),
        }),
    }
    session.end(End::Exec(events));
}

async fn pump(mut out: impl AsyncRead + Unpin, stream: usize, session: Arc<Session>) {
    let mut text = Utf8Stream::default();
    let mut buf = vec![0; 64 << 10];
    loop {
        let (data, eof) = match out.read(&mut buf).await {
            Ok(0) | Err(_) => (text.finish(), true),
            Ok(n) => (text.push(&buf[..n]), false),
        };
        session.push(stream, data.into_bytes()).await;
        if eof {
            return;
        }
    }
}

/// A terminal's PTY and shell. Closing it drops the PTY, which hangs up the
/// shell's session.
struct Pty {
    leader: Pid,
    containment: Arc<Containment>,
    input: mpsc::Sender<PtyCommand>,
    closing: watch::Sender<bool>,
    closed: AtomicBool,
    output: Mutex<Option<tokio::task::AbortHandle>>,
}

enum PtyCommand {
    Write(Vec<u8>, oneshot::Sender<io::Result<()>>),
    Resize(u16, u16),
}

trait TerminalWriter: AsyncWrite + Unpin + Send + 'static {
    fn resize(&self, rows: u16, cols: u16);
}

impl TerminalWriter for pty_process::OwnedWritePty {
    fn resize(&self, rows: u16, cols: u16) {
        let _ = self.resize(pty_process::Size::new(rows, cols));
    }
}

impl Pty {
    fn new(
        leader: Pid,
        containment: Arc<Containment>,
        writer: pty_process::OwnedWritePty,
    ) -> (Arc<Self>, tokio::task::JoinHandle<()>) {
        let (input, commands) = mpsc::channel(PTY_INPUT_QUEUE);
        let (closing, close) = watch::channel(false);
        let writer = tokio::spawn(run_pty_writer(writer, commands, close));
        (
            Arc::new(Self {
                leader,
                containment,
                input,
                closing,
                closed: AtomicBool::new(false),
                output: Mutex::new(None),
            }),
            writer,
        )
    }

    /// Starts the one close transition. Later calls perform only the atomic
    /// check: they allocate nothing, queue nothing and spawn no task.
    fn begin_close(&self) -> bool {
        if self.closed.swap(true, Ordering::AcqRel) {
            return false;
        }
        if let Some(output) = self.output.lock().expect("output").take() {
            output.abort();
        }
        self.closing.send_replace(true);
        true
    }
}

/// Owns the PTY writer for its whole lifetime. Close is selected before new
/// commands and before progress on a possibly blocked write. Dropping a
/// cancelled write future followed by `writer` closes the writer half without
/// waiting for the PTY to become writable.
async fn run_pty_writer<W: TerminalWriter>(
    mut writer: W,
    mut commands: mpsc::Receiver<PtyCommand>,
    mut closing: watch::Receiver<bool>,
) {
    loop {
        if *closing.borrow() {
            return;
        }
        let command = tokio::select! {
            biased;
            changed = closing.changed() => {
                let _ = changed;
                return;
            }
            command = commands.recv() => match command {
                Some(command) => command,
                None => return,
            },
        };
        match command {
            PtyCommand::Write(bytes, done) => {
                let result = tokio::select! {
                    biased;
                    changed = closing.changed() => {
                        let _ = changed;
                        return;
                    }
                    result = writer.write_all(&bytes) => result,
                };
                let failed = result.is_err();
                let _ = done.send(result);
                if failed {
                    return;
                }
            }
            PtyCommand::Resize(rows, cols) => writer.resize(rows, cols),
        }
    }
}

impl Control for Pty {
    fn signal(&self, signal: i32) -> Result<(), String> {
        let sig = parse_signal(signal)?;
        if sig == Signal::KILL {
            self.containment.kill();
        }
        kill_process_group(self.leader, sig).map_err(|e| e.to_string())
    }

    fn close(&self) {
        self.begin_close();
    }

    fn write<'a>(&'a self, bytes: &'a [u8]) -> BoxFuture<'a, io::Result<()>> {
        Box::pin(async move {
            if self.closed.load(Ordering::Acquire) {
                return Err(io::ErrorKind::BrokenPipe.into());
            }
            let (done, result) = oneshot::channel();
            self.input
                .try_send(PtyCommand::Write(bytes.to_vec(), done))
                .map_err(|error| match error {
                    mpsc::error::TrySendError::Full(_) => {
                        io::Error::new(io::ErrorKind::WouldBlock, "terminal input queue is full")
                    }
                    mpsc::error::TrySendError::Closed(_) => io::ErrorKind::BrokenPipe.into(),
                })?;
            result
                .await
                .unwrap_or_else(|_| Err(io::ErrorKind::BrokenPipe.into()))
        })
    }

    fn resize(&self, rows: u16, cols: u16) {
        if !self.closed.load(Ordering::Acquire) {
            // Resize was opportunistic before the writer actor too: a resize
            // racing a busy writer could be skipped. The bounded actor keeps
            // accepted resizes ordered with accepted input and still skips
            // one rather than waiting or growing work when the ring is full.
            let _ = self.input.try_send(PtyCommand::Resize(rows, cols));
        }
    }
}

/// A login shell on a PTY, its own session. It ends when the shell exits,
/// when it's closed, or (without a session) when the host hangs up; closing
/// the PTY then hangs up the shell's jobs.
async fn terminal(
    rows: u16,
    cols: u16,
    env: &BTreeMap<String, String>,
    session: Option<String>,
    r: impl AsyncRead + Unpin,
    mut w: ResponseWriter<impl AsyncWrite + Unpin>,
    processes: (&Sessions, &Containments),
) -> io::Result<()> {
    let (sessions, containments) = processes;
    let legacy = session.is_none();
    let id = session.unwrap_or_else(|| sessions.new_id());
    let started = sessions.start(&id, Kind::Terminal, || {
        let containment = Arc::new(containments.session()?);
        let child_env = base_env()
            .into_iter()
            .map(|(key, value)| (key.to_owned(), value.to_owned()))
            .chain([("TERM".to_owned(), "xterm-256color".to_owned())])
            .chain(env.iter().map(|(key, value)| (key.clone(), value.clone())))
            .collect::<Vec<_>>();
        let spawned = (|| {
            let (pty, pts) = pty_process::open()?;
            pty.resize(pty_process::Size::new(rows, cols))?;
            let child = containment
                .pty_command("bash", &child_env)
                .arg("-l")
                .current_dir(resolve_cwd(None))
                .kill_on_drop(true)
                .spawn(pts)?;
            Ok::<_, pty_process::Error>((pty, child))
        })();
        let (pty, child) = spawned.map_err(|_| "terminal start failed".to_owned())?;
        let leader = child
            .id()
            .and_then(|id| Pid::from_raw(id as i32))
            .expect("a running child has a pid");
        let (pr, pw) = pty.into_split();
        let (pty, writer) = Pty::new(leader, containment, pw);
        Ok((pty.clone() as Arc<dyn Control>, (pty, writer, pr, child)))
    });
    let (session, (pty, writer, pr, child)) = match started {
        Ok(started) => started,
        Err(_) if legacy => {
            return w
                .inner_mut()
                .write_all(b"anastro-guest: terminal start failed\r\n")
                .await;
        }
        Err(error) => return reply_error(&mut w, &error).await,
    };
    let att = session.attach([0, 0]);
    tokio::spawn(run_terminal(session, pty, writer, pr, child));
    session::serve_terminal_bounded(att, r, w, legacy).await
}

/// A terminal from its start to its end, whoever is attached.
async fn run_terminal(
    session: Arc<Session>,
    pty: Arc<Pty>,
    mut writer: tokio::task::JoinHandle<()>,
    mut pr: pty_process::OwnedReadPty,
    mut child: tokio::process::Child,
) {
    let mut output = tokio::spawn({
        let session = session.clone();
        async move {
            let mut buf = vec![0; 64 << 10];
            loop {
                match pr.read(&mut buf).await {
                    // EIO once no process has the terminal open.
                    Ok(0) | Err(_) => return,
                    Ok(n) => session.push(STDOUT, buf[..n].to_vec()).await,
                }
            }
        }
    });
    *pty.output.lock().expect("output") = Some(output.abort_handle());
    let foreground = tokio::spawn(watch_foreground(session.clone(), pty.leader));
    let mut writer_done = false;
    tokio::select! {
        _ = &mut output => {}
        _ = child.wait() => {
            let _ = tokio::time::timeout(DRAIN, &mut output).await;
        }
        result = &mut writer => {
            writer_done = true;
            if let Err(error) = result {
                log(format!("terminal writer: {error}"));
            }
        }
    }
    foreground.abort();
    output.abort();
    pty.begin_close();
    if !writer_done && let Err(error) = writer.await {
        log(format!("terminal writer: {error}"));
    }
    if tokio::time::timeout(Duration::from_secs(2), child.wait())
        .await
        .is_err()
    {
        let _ = kill_process_group(pty.leader, Signal::KILL);
        let _ = child.wait().await;
    }
    pty.containment.kill();
    let _ = kill_process_group(pty.leader, Signal::KILL);
    pty.containment.kill_and_wait().await;
    while test_kill_process_group(pty.leader).is_ok() {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    session.end(End::Terminal);
}

/// Says in a terminal's output when what runs in its foreground changes: a
/// program other than its shell, or the shell again (`term::process_sequence`).
async fn watch_foreground(session: Arc<Session>, leader: Pid) {
    let mut shown = None;
    let mut tick = tokio::time::interval(FOREGROUND_POLL);
    loop {
        tick.tick().await;
        let now = foreground(leader).await;
        if now != shown {
            let seq = crate::term::process_sequence(now.as_deref());
            session.push(STDOUT, seq.into_bytes()).await;
            shown = now;
        }
    }
}

/// The name of the foreground process group's leader on the shell's
/// terminal, unless that's the shell.
#[cfg(target_os = "linux")]
async fn foreground(leader: Pid) -> Option<String> {
    let shell = leader.as_raw_nonzero().get();
    let stat = std::fs::read_to_string(format!("/proc/{shell}/stat")).ok()?;
    let group = crate::term::foreground_group(&stat).filter(|&g| g != shell)?;
    let comm = std::fs::read_to_string(format!("/proc/{group}/comm")).ok()?;
    Some(comm.trim_end().to_owned())
}

#[cfg(target_os = "macos")]
async fn foreground(leader: Pid) -> Option<String> {
    let shell = leader.as_raw_nonzero().get();
    // macOS has no /proc. Ask ps for the shell's terminal foreground group,
    // then its leader's executable. Both calls stay off the async worker.
    let out = tokio::process::Command::new("/bin/ps")
        .args(["-p", &shell.to_string(), "-o", "tpgid="])
        .output()
        .await
        .ok()?;
    let group: i32 = String::from_utf8_lossy(&out.stdout).trim().parse().ok()?;
    if !out.status.success() || group <= 0 || group == shell {
        return None;
    }
    let out = tokio::process::Command::new("/bin/ps")
        .args(["-p", &group.to_string(), "-o", "comm="])
        .output()
        .await
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let comm = String::from_utf8_lossy(&out.stdout);
    Path::new(comm.trim())
        .file_name()?
        .to_str()
        .map(str::to_owned)
}

/// The checkpoint barrier's guest half (§13.7, §13.15): dirty pages in the
/// guest reach the host's FUSE mount only through `syncfs()` on virtiofs.
#[cfg(target_os = "linux")]
fn sync_all(workspace: &WorkspaceRoot) -> io::Result<()> {
    use rustix::fs::{Mode, OFlags};
    // The pinned root is O_PATH, which syncfs refuses (EBADF): open the
    // directory itself through it, and check it's still on the pinned mount.
    let root = workspace.duplicate().map_err(io::Error::other)?;
    let dir = rustix::fs::openat(
        &root,
        ".",
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC | OFlags::NOFOLLOW,
        Mode::empty(),
    )?;
    workspace
        .attest_descriptor(&dir)
        .map_err(io::Error::other)?;
    rustix::fs::syncfs(&dir)?;
    let root = std::fs::File::open("/")?;
    rustix::fs::syncfs(&root)?;
    Ok(())
}

/// The Mac checkpoint barrier flushes the whole dedicated Tart VM (§13.15).
#[cfg(target_os = "macos")]
fn sync_all(workspace: &WorkspaceRoot) -> io::Result<()> {
    workspace.duplicate().map_err(io::Error::other)?;
    let status = std::process::Command::new("/bin/sync").status()?;
    if status.success() {
        Ok(())
    } else {
        Err(io::Error::other("sync failed"))
    }
}

#[cfg(target_os = "linux")]
fn power_off() {
    log("powering off");
    // kill(-1): every process but init and this one.
    let _ = kill_process_group(Pid::INIT, Signal::TERM);
    std::thread::sleep(Duration::from_millis(500));
    let _ = kill_process_group(Pid::INIT, Signal::KILL);
    rustix::fs::sync();
    let _ = rustix::mount::unmount(WORKSPACE, rustix::mount::UnmountFlags::DETACH);
    if let Err(e) = rustix::system::reboot(rustix::system::RebootCommand::PowerOff) {
        log(format!("power off: {e}"));
    }
}

#[cfg(target_os = "macos")]
fn power_off() { /* Tart owns the VM's power state. */
}

#[cfg(test)]
mod tests {
    /// The checkpoint barrier syncs through the pinned root, which on Linux
    /// is O_PATH: syncfs on that descriptor itself fails with EBADF.
    #[cfg(target_os = "linux")]
    #[test]
    fn syncs_through_the_pinned_root() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("f"), b"x").unwrap();
        let root = WorkspaceRoot::open_fixture(dir.path()).unwrap();
        super::sync_all(&root).unwrap();
    }

    use std::io;
    use std::pin::Pin;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::{Arc, Condvar, Mutex};
    use std::task::{Context, Poll};
    use std::time::Duration;

    use anastro_agent_proto::WriteFile;
    use anastro_agent_proto::guest::{
        GuestEvent, GuestRequest, GuestRequestClass, GuestRequestHeader, GuestRequestKind,
        MAX_CONTROL_REQUEST, MAX_FRAME, WORKSPACE_READ_CHUNK, WORKSPACE_READ_MAX, read_frame,
        read_request_body, read_request_header, write_frame, write_request,
    };
    use tokio::io::{AsyncWrite, AsyncWriteExt};
    use tokio::sync::{mpsc, oneshot, watch};
    use tokio::time::timeout;

    use super::{
        HandlerState, INGRESS_BYTE_LIMIT, INGRESS_CLOSE_BYTE_LIMIT, INGRESS_CLOSE_REQUEST_LIMIT,
        INGRESS_MANAGEMENT_BYTE_LIMIT, INGRESS_MANAGEMENT_REQUEST_LIMIT, Ingress, IngressError,
        IngressPeer, OperationClass, Operations, PTY_INPUT_QUEUE, Pty, PtyCommand, TerminalWriter,
        WORKSPACE_FILESYSTEM_LIMIT, WORKSPACE_READ_RESPONSE_BYTES, WORKSPACE_READ_RESPONSE_LIMIT,
        WorkspaceFilesystem, WorkspaceFilesystemError, WorkspaceReadResponseError,
        WorkspaceReadResponses, WorkspaceRoot, authorize_unix_peer, handle, read_workspace_bounded,
        run_pty_writer, sync_workspace,
    };
    use crate::browser::Browser;
    use crate::containment::Containments;
    use crate::response::{ResponseWriter, Responses};
    use crate::session::Sessions;

    #[derive(Clone)]
    struct BlockingGate(Arc<(Mutex<bool>, Condvar)>);

    impl BlockingGate {
        fn new() -> Self {
            Self(Arc::new((Mutex::new(false), Condvar::new())))
        }

        fn wait(&self) {
            let (open, changed) = &*self.0;
            drop(
                changed
                    .wait_while(open.lock().expect("gate"), |open| !*open)
                    .expect("gate"),
            );
        }

        fn open(&self) {
            let (open, changed) = &*self.0;
            *open.lock().expect("gate") = true;
            changed.notify_all();
        }
    }

    impl Drop for BlockingGate {
        fn drop(&mut self) {
            self.open();
        }
    }

    #[test]
    fn production_unix_peer_must_match_the_trusted_uid() {
        assert!(authorize_unix_peer(Some(0), 0).is_ok());
        let error = authorize_unix_peer(Some(0), 501).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
        assert!(authorize_unix_peer(None, 501).is_ok());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn production_macos_identities_cannot_weaken_the_boundary() {
        use crate::workspace_io::WorkspaceOwner;

        let owner = WorkspaceOwner { uid: 501, gid: 20 };
        super::validate_macos_identities(0, owner).unwrap();
        assert!(super::validate_macos_identities(501, owner).is_err());
        assert!(super::validate_macos_identities(0, WorkspaceOwner { uid: 0, gid: 0 }).is_err());
        assert!(super::validate_macos_identities(0, WorkspaceOwner { uid: 501, gid: 0 }).is_err());
    }

    #[tokio::test]
    async fn accepted_unix_stream_is_made_close_on_exec_before_use() {
        let (stream, _peer) = tokio::net::UnixStream::pair().unwrap();
        rustix::io::fcntl_setfd(&stream, rustix::io::FdFlags::empty()).unwrap();
        let uid = rustix::process::getuid().as_raw();
        super::unix_ingress_peer(&stream, Some(uid)).unwrap();
        assert!(
            rustix::io::fcntl_getfd(&stream)
                .unwrap()
                .contains(rustix::io::FdFlags::CLOEXEC)
        );
    }

    #[cfg(target_os = "macos")]
    #[tokio::test]
    async fn production_socket_path_is_private_and_never_replaces_other_entries() {
        use std::os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt};

        let directory = tempfile::tempdir().unwrap();
        std::fs::set_permissions(directory.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        let socket = directory.path().join("guest.sock");
        let uid = rustix::process::getuid().as_raw();
        let listener = super::bind_secure_unix(&socket, uid).unwrap();
        let metadata = std::fs::symlink_metadata(&socket).unwrap();
        assert!(metadata.file_type().is_socket());
        assert_eq!(metadata.uid(), uid);
        assert_eq!(metadata.mode() & 0o777, 0o600);
        assert!(
            rustix::io::fcntl_getfd(&listener)
                .unwrap()
                .contains(rustix::io::FdFlags::CLOEXEC)
        );
        drop(listener);
        std::fs::remove_file(&socket).unwrap();

        let victim = directory.path().join("victim");
        std::fs::write(&victim, b"preserved").unwrap();
        std::os::unix::fs::symlink(&victim, &socket).unwrap();
        let error = super::bind_secure_unix(&socket, uid).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
        assert_eq!(std::fs::read(&victim).unwrap(), b"preserved");
        assert!(
            std::fs::symlink_metadata(&socket)
                .unwrap()
                .file_type()
                .is_symlink()
        );

        std::fs::remove_file(&socket).unwrap();
        std::fs::set_permissions(directory.path(), std::fs::Permissions::from_mode(0o777)).unwrap();
        let error = super::bind_secure_unix(&socket, uid).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
        assert!(!socket.exists());
    }

    struct PendingWriter {
        writes: Arc<AtomicUsize>,
        drops: Arc<AtomicUsize>,
    }

    impl AsyncWrite for PendingWriter {
        fn poll_write(
            self: Pin<&mut Self>,
            _cx: &mut Context<'_>,
            _buf: &[u8],
        ) -> Poll<io::Result<usize>> {
            self.writes.fetch_add(1, Ordering::SeqCst);
            Poll::Pending
        }

        fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
            Poll::Ready(Ok(()))
        }

        fn poll_shutdown(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
            Poll::Ready(Ok(()))
        }
    }

    impl TerminalWriter for PendingWriter {
        fn resize(&self, _rows: u16, _cols: u16) {}
    }

    impl Drop for PendingWriter {
        fn drop(&mut self) {
            self.drops.fetch_add(1, Ordering::SeqCst);
        }
    }

    #[derive(Clone)]
    struct RecordingWriter(Arc<Mutex<Vec<String>>>);

    impl AsyncWrite for RecordingWriter {
        fn poll_write(
            self: Pin<&mut Self>,
            _cx: &mut Context<'_>,
            buf: &[u8],
        ) -> Poll<io::Result<usize>> {
            self.0
                .lock()
                .expect("recording")
                .push(format!("write:{}", String::from_utf8_lossy(buf)));
            Poll::Ready(Ok(buf.len()))
        }

        fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
            Poll::Ready(Ok(()))
        }

        fn poll_shutdown(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
            Poll::Ready(Ok(()))
        }
    }

    impl TerminalWriter for RecordingWriter {
        fn resize(&self, rows: u16, cols: u16) {
            self.0
                .lock()
                .expect("recording")
                .push(format!("resize:{rows}x{cols}"));
        }
    }

    #[tokio::test]
    async fn pty_writer_close_supersedes_a_full_eight_command_queue() {
        let writes = Arc::new(AtomicUsize::new(0));
        let drops = Arc::new(AtomicUsize::new(0));
        let (input, commands) = mpsc::channel(PTY_INPUT_QUEUE);
        let (closing, close) = watch::channel(false);
        let writer = tokio::spawn(run_pty_writer(
            PendingWriter {
                writes: writes.clone(),
                drops: drops.clone(),
            },
            commands,
            close,
        ));

        let (done, first) = oneshot::channel();
        input
            .try_send(PtyCommand::Write(vec![0], done))
            .expect("the active write is accepted");
        timeout(Duration::from_secs(1), async {
            while writes.load(Ordering::SeqCst) == 0 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("the first write is polled");

        let mut queued = Vec::new();
        for byte in 0..PTY_INPUT_QUEUE {
            let (done, result) = oneshot::channel();
            input
                .try_send(PtyCommand::Write(vec![byte as u8], done))
                .expect("the exact queue bound is accepted");
            queued.push(result);
        }
        assert_eq!(input.capacity(), 0);
        let (done, _result) = oneshot::channel();
        assert!(matches!(
            input.try_send(PtyCommand::Write(vec![0xff], done)),
            Err(mpsc::error::TrySendError::Full(_))
        ));

        closing.send_replace(true);
        timeout(Duration::from_secs(1), writer)
            .await
            .expect("priority close cancels the blocked write")
            .expect("writer task does not panic");
        assert_eq!(drops.load(Ordering::SeqCst), 1, "one owned writer");
        assert!(first.await.is_err(), "the active write is cancelled");
        for result in queued {
            assert!(result.await.is_err(), "queued input is superseded");
        }
    }

    #[tokio::test]
    async fn pty_writer_preserves_accepted_write_and_resize_order() {
        let events = Arc::new(Mutex::new(Vec::new()));
        let (input, commands) = mpsc::channel(PTY_INPUT_QUEUE);
        let (closing, close) = watch::channel(false);
        let writer = tokio::spawn(run_pty_writer(
            RecordingWriter(events.clone()),
            commands,
            close,
        ));

        let (first_done, first) = oneshot::channel();
        input
            .try_send(PtyCommand::Write(b"one".to_vec(), first_done))
            .unwrap();
        input.try_send(PtyCommand::Resize(33, 101)).unwrap();
        let (second_done, second) = oneshot::channel();
        input
            .try_send(PtyCommand::Write(b"two".to_vec(), second_done))
            .unwrap();
        first.await.unwrap().unwrap();
        second.await.unwrap().unwrap();
        closing.send_replace(true);
        writer.await.unwrap();

        assert_eq!(
            *events.lock().unwrap(),
            ["write:one", "resize:33x101", "write:two"]
        );
    }

    #[tokio::test]
    async fn pty_close_has_one_state_transition_under_racing_and_repeated_calls() {
        let (input, _commands) = mpsc::channel(PTY_INPUT_QUEUE);
        let (closing, mut close) = watch::channel(false);
        let containments = Containments::disabled();
        let pty = Arc::new(Pty {
            leader: rustix::process::Pid::INIT,
            containment: Arc::new(containments.session().expect("session containment")),
            input,
            closing,
            closed: AtomicBool::new(false),
            output: Mutex::new(None),
        });
        let barrier = Arc::new(tokio::sync::Barrier::new(3));
        let first = {
            let pty = pty.clone();
            let barrier = barrier.clone();
            tokio::spawn(async move {
                barrier.wait().await;
                pty.begin_close()
            })
        };
        let second = {
            let pty = pty.clone();
            let barrier = barrier.clone();
            tokio::spawn(async move {
                barrier.wait().await;
                pty.begin_close()
            })
        };
        barrier.wait().await;
        let (first, second) = tokio::join!(first, second);
        assert_ne!(first.unwrap(), second.unwrap(), "exactly one close wins");
        close.changed().await.expect("the close state changes once");
        assert!(*close.borrow_and_update());
        for _ in 0..5_000 {
            assert!(!pty.begin_close());
        }
        assert!(
            !close.has_changed().unwrap(),
            "repeated closes add no watched states"
        );
    }

    async fn test_handle<S>(stream: S, filesystem: WorkspaceFilesystem, ingress: Ingress)
    where
        S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Send + 'static,
    {
        let connection = ingress
            .try_connection(IngressPeer::Test(0))
            .expect("test connection is admitted");
        let workspace = tempfile::tempdir().expect("test workspace");
        let workspace_root = WorkspaceRoot::open_fixture(workspace.path()).expect("pin workspace");
        let containment = Containments::disabled();
        handle(
            stream,
            connection,
            HandlerState {
                sessions: Sessions::default(),
                containment: containment.clone(),
                browser: Arc::new(Browser::new("/unused", Vec::new(), containment)),
                workspace_filesystem: filesystem,
                workspace_root,
                workspace_read_responses: WorkspaceReadResponses::default(),
                ingress,
                operations: Operations::default(),
                responses: Responses::default(),
                in_vm: false,
                workspace_owner: None,
            },
        )
        .await;
    }

    fn response_writer<W>(writer: W, kind: GuestRequestKind) -> ResponseWriter<W> {
        let mut writer = ResponseWriter::new(writer, Responses::default());
        writer.configure(kind);
        writer
    }

    struct RetainedPayload {
        bytes: Vec<u8>,
        retained: Arc<AtomicUsize>,
    }

    impl RetainedPayload {
        fn new(bytes: Vec<u8>, retained: Arc<AtomicUsize>, maximum: Arc<AtomicUsize>) -> Self {
            let now = retained.fetch_add(1, Ordering::SeqCst) + 1;
            maximum.fetch_max(now, Ordering::SeqCst);
            Self { bytes, retained }
        }
    }

    impl Drop for RetainedPayload {
        fn drop(&mut self) {
            self.retained.fetch_sub(1, Ordering::SeqCst);
        }
    }

    async fn logical_write(
        filesystem: &WorkspaceFilesystem,
        payload: RetainedPayload,
        ran: Arc<AtomicBool>,
    ) -> Result<(), WorkspaceFilesystemError> {
        // This mirrors the request handlers: admission happens before the
        // payload is captured by a closure that can enter Tokio's blocking
        // pool. A rejected request drops its payload on return.
        let permit = filesystem.try_acquire()?;
        permit
            .run(move || {
                std::hint::black_box(payload.bytes.len());
                ran.store(true, Ordering::SeqCst);
                Ok(())
            })
            .await
    }

    #[tokio::test(flavor = "current_thread")]
    async fn blocked_write_does_not_block_runtime_and_keeps_its_slot_when_cancelled() {
        let filesystem = WorkspaceFilesystem::new(1);
        let gate = BlockingGate::new();
        let worker_gate = gate.clone();
        let (started_tx, started_rx) = tokio::sync::oneshot::channel();
        let permit = filesystem.try_acquire().expect("write is admitted");
        let task = tokio::spawn({
            async move {
                permit
                    .run(move || {
                        started_tx.send(()).expect("test is listening");
                        worker_gate.wait();
                        Ok(())
                    })
                    .await
            }
        });
        started_rx.await.expect("blocking operation started");

        timeout(
            Duration::from_millis(250),
            tokio::time::sleep(Duration::from_millis(10)),
        )
        .await
        .expect("the async runtime remains responsive");

        task.abort();
        assert!(task.await.unwrap_err().is_cancelled());
        assert!(matches!(
            filesystem.try_acquire(),
            Err(WorkspaceFilesystemError::Busy)
        ));

        gate.open();
        timeout(Duration::from_secs(1), async {
            loop {
                match filesystem.try_acquire() {
                    Ok(permit) => {
                        permit
                            .run(|| Ok(()))
                            .await
                            .expect("released slot accepts a write");
                        break;
                    }
                    Err(WorkspaceFilesystemError::Busy) => tokio::task::yield_now().await,
                    Err(error) => panic!("unexpected workspace filesystem error: {error}"),
                }
            }
        })
        .await
        .expect("the slot is released when the blocking operation returns");
    }

    #[tokio::test(flavor = "current_thread")]
    async fn disconnected_request_keeps_its_slot_until_the_blocking_operation_returns() {
        let filesystem = WorkspaceFilesystem::new(1);
        let gate = BlockingGate::new();
        let worker_gate = gate.clone();
        let (started_tx, started_rx) = tokio::sync::oneshot::channel();
        let (client, mut server) = tokio::io::duplex(64);
        let permit = filesystem.try_acquire().expect("request is admitted");
        let task = tokio::spawn(async move {
            permit
                .run(move || {
                    started_tx.send(()).expect("test is listening");
                    worker_gate.wait();
                    Ok(())
                })
                .await
                .expect("blocking operation succeeds");
            write_frame(&mut server, &GuestEvent::Done).await
        });
        started_rx.await.expect("blocking operation started");

        drop(client);
        assert!(matches!(
            filesystem.try_acquire(),
            Err(WorkspaceFilesystemError::Busy)
        ));

        gate.open();
        task.await
            .expect("request task")
            .expect_err("the disconnected transport rejects the response");
        filesystem
            .try_acquire()
            .expect("the syscall return releases the slot")
            .run(|| Ok(()))
            .await
            .expect("the recovered slot accepts another operation");
    }

    #[tokio::test(flavor = "current_thread")]
    async fn cancelled_sync_keeps_its_slot_until_sync_returns() {
        let filesystem = WorkspaceFilesystem::new(1);
        let gate = BlockingGate::new();
        let worker_gate = gate.clone();
        let (started_tx, started_rx) = tokio::sync::oneshot::channel();
        let (_reader, writer) = tokio::io::duplex(4096);
        let mut writer = response_writer(writer, GuestRequestKind::Sync);
        let permit = filesystem.try_acquire().expect("sync is admitted");
        let task = tokio::spawn(async move {
            sync_workspace(&mut writer, permit, move || {
                started_tx.send(()).expect("test is listening");
                worker_gate.wait();
                Ok(())
            })
            .await
        });
        started_rx.await.expect("blocking sync started");

        timeout(
            Duration::from_millis(250),
            tokio::time::sleep(Duration::from_millis(10)),
        )
        .await
        .expect("the async runtime remains responsive");
        task.abort();
        assert!(task.await.unwrap_err().is_cancelled());
        assert!(matches!(
            filesystem.try_acquire(),
            Err(WorkspaceFilesystemError::Busy)
        ));

        gate.open();
        timeout(Duration::from_secs(1), async {
            loop {
                match filesystem.try_acquire() {
                    Ok(permit) => {
                        permit
                            .run(|| Ok(()))
                            .await
                            .expect("released slot accepts another operation");
                        break;
                    }
                    Err(WorkspaceFilesystemError::Busy) => tokio::task::yield_now().await,
                    Err(error) => panic!("unexpected workspace filesystem error: {error}"),
                }
            }
        })
        .await
        .expect("the slot is released when sync returns");
    }

    #[tokio::test]
    async fn stalled_reads_reject_overload_without_entering_the_blocking_pool() {
        const OVERLOAD: usize = 32;

        let filesystem = WorkspaceFilesystem::default();
        let gate = BlockingGate::new();
        let active = Arc::new(AtomicUsize::new(0));
        let maximum = Arc::new(AtomicUsize::new(0));
        let (started_tx, mut started_rx) = tokio::sync::mpsc::unbounded_channel();
        let mut admitted = Vec::new();
        for _ in 0..WORKSPACE_FILESYSTEM_LIMIT {
            let permit = filesystem.try_acquire().expect("read is admitted");
            let gate = gate.clone();
            let active = active.clone();
            let maximum = maximum.clone();
            let started_tx = started_tx.clone();
            admitted.push(tokio::spawn(async move {
                permit
                    .run(move || {
                        let now = active.fetch_add(1, Ordering::SeqCst) + 1;
                        maximum.fetch_max(now, Ordering::SeqCst);
                        started_tx.send(()).expect("test is listening");
                        // Stand in for read(2) stalled on a hostile filesystem.
                        gate.wait();
                        active.fetch_sub(1, Ordering::SeqCst);
                        Ok(())
                    })
                    .await
            }));
        }
        for _ in 0..WORKSPACE_FILESYSTEM_LIMIT {
            started_rx.recv().await.expect("admitted read started");
        }

        timeout(Duration::from_secs(1), async {
            for _ in 0..OVERLOAD {
                assert!(matches!(
                    filesystem.try_acquire(),
                    Err(WorkspaceFilesystemError::Busy)
                ));
            }
        })
        .await
        .expect("overload is rejected promptly");
        assert_eq!(active.load(Ordering::SeqCst), WORKSPACE_FILESYSTEM_LIMIT);
        assert_eq!(maximum.load(Ordering::SeqCst), WORKSPACE_FILESYSTEM_LIMIT);

        gate.open();
        for task in admitted {
            task.await
                .expect("admitted request task")
                .expect("admitted read succeeds");
        }
        assert_eq!(active.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn write_overload_above_tokios_pool_limit_is_bounded_without_retaining_payloads() {
        const LOGICAL_REQUESTS: usize = 1024;
        const PAYLOAD_BYTES: usize = 64 << 10;

        let filesystem = WorkspaceFilesystem::default();
        let gate = BlockingGate::new();
        let active = Arc::new(AtomicUsize::new(0));
        let maximum_active = Arc::new(AtomicUsize::new(0));
        let retained = Arc::new(AtomicUsize::new(0));
        let maximum_retained = Arc::new(AtomicUsize::new(0));
        let (started_tx, mut started_rx) = tokio::sync::mpsc::unbounded_channel();
        let mut admitted = Vec::new();
        for _ in 0..WORKSPACE_FILESYSTEM_LIMIT {
            let permit = filesystem.try_acquire().expect("write is admitted");
            let gate = gate.clone();
            let active = active.clone();
            let maximum_active = maximum_active.clone();
            let started_tx = started_tx.clone();
            let payload = RetainedPayload::new(
                vec![0xa5; PAYLOAD_BYTES],
                retained.clone(),
                maximum_retained.clone(),
            );
            admitted.push(tokio::spawn(async move {
                permit
                    .run(move || {
                        std::hint::black_box(payload.bytes.len());
                        let now = active.fetch_add(1, Ordering::SeqCst) + 1;
                        maximum_active.fetch_max(now, Ordering::SeqCst);
                        started_tx.send(()).expect("test is listening");
                        gate.wait();
                        active.fetch_sub(1, Ordering::SeqCst);
                        Ok(())
                    })
                    .await
            }));
        }
        for _ in 0..WORKSPACE_FILESYSTEM_LIMIT {
            started_rx.recv().await.expect("admitted operation started");
        }

        let overload_ran = Arc::new(AtomicBool::new(false));
        timeout(Duration::from_secs(1), async {
            for _ in 0..LOGICAL_REQUESTS {
                let payload = RetainedPayload::new(
                    vec![0x5a; PAYLOAD_BYTES],
                    retained.clone(),
                    maximum_retained.clone(),
                );
                assert!(matches!(
                    logical_write(&filesystem, payload, overload_ran.clone()).await,
                    Err(WorkspaceFilesystemError::Busy)
                ));
            }
        })
        .await
        .expect("overload is rejected promptly");
        assert!(!overload_ran.load(Ordering::SeqCst));
        assert_eq!(active.load(Ordering::SeqCst), WORKSPACE_FILESYSTEM_LIMIT);
        assert_eq!(
            maximum_active.load(Ordering::SeqCst),
            WORKSPACE_FILESYSTEM_LIMIT
        );
        assert_eq!(retained.load(Ordering::SeqCst), WORKSPACE_FILESYSTEM_LIMIT);
        assert_eq!(
            maximum_retained.load(Ordering::SeqCst),
            WORKSPACE_FILESYSTEM_LIMIT + 1,
            "only the four admitted payloads and the current rejected request coexist"
        );

        gate.open();
        for task in admitted {
            task.await
                .expect("admitted request task")
                .expect("admitted write succeeds");
        }
        assert_eq!(active.load(Ordering::SeqCst), 0);
        assert_eq!(retained.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn maximum_read_reservations_have_a_measurable_fail_fast_bound() {
        const OVERLOAD: usize = 128;

        let responses = WorkspaceReadResponses::default();
        let first = responses
            .try_reserve(WORKSPACE_READ_MAX)
            .expect("first maximum response is admitted");
        assert_eq!(
            responses.available_bytes(),
            WORKSPACE_READ_RESPONSE_BYTES - WORKSPACE_READ_MAX,
            "one client cannot reserve all source-buffer bytes"
        );
        let second = responses
            .try_reserve(WORKSPACE_READ_MAX)
            .expect("second maximum response reaches the exact boundary");
        assert_eq!(responses.available_bytes(), 0);
        assert_eq!(
            responses.available_slots(),
            WORKSPACE_READ_RESPONSE_LIMIT - 2
        );

        for _ in 0..OVERLOAD {
            assert!(matches!(
                responses.try_reserve(WORKSPACE_READ_MAX),
                Err(WorkspaceReadResponseError::BytesBusy)
            ));
            assert_eq!(responses.available_bytes(), 0);
        }

        drop(first);
        drop(second);
        assert_eq!(responses.available_bytes(), WORKSPACE_READ_RESPONSE_BYTES);
        assert_eq!(responses.available_slots(), WORKSPACE_READ_RESPONSE_LIMIT);
    }

    #[test]
    fn response_slots_and_bytes_are_independent_and_exact() {
        let responses = WorkspaceReadResponses::with_limits(2, 10);
        let first = responses.try_reserve(3).expect("first small read");
        let second = responses.try_reserve(3).expect("second small read");
        assert_eq!(responses.available_bytes(), 4);
        assert!(matches!(
            responses.try_reserve(0),
            Err(WorkspaceReadResponseError::SlotsBusy)
        ));
        assert_eq!(responses.available_bytes(), 4);

        drop(first);
        drop(second);
        let exact = responses.try_reserve(10).expect("exact byte boundary");
        assert_eq!(responses.available_slots(), 1);
        assert_eq!(responses.available_bytes(), 0);
        assert!(matches!(
            responses.try_reserve(1),
            Err(WorkspaceReadResponseError::BytesBusy)
        ));
        assert_eq!(responses.available_slots(), 1);
        drop(exact);

        let small = responses.try_reserve(2).expect("mixed small read");
        let large = responses.try_reserve(8).expect("mixed large read");
        assert_eq!(responses.available_bytes(), 0);
        drop((small, large));

        let empty_one = responses.try_reserve(0).expect("first empty read");
        let empty_two = responses.try_reserve(0).expect("second empty read");
        assert!(matches!(
            responses.try_reserve(0),
            Err(WorkspaceReadResponseError::SlotsBusy)
        ));
        drop((empty_one, empty_two));
        assert!(matches!(
            responses.try_reserve(usize::MAX),
            Err(WorkspaceReadResponseError::TooLarge)
        ));
        assert_eq!(responses.available_slots(), 2);
        assert_eq!(responses.available_bytes(), 10);
    }

    #[tokio::test]
    async fn workspace_read_frames_progress_in_order_and_end_once() {
        let data = (0..WORKSPACE_READ_CHUNK * 2 + 17)
            .map(|index| (index % 251) as u8)
            .collect::<Vec<_>>();
        let expected = data.clone();
        let filesystem = WorkspaceFilesystem::new(1);
        let permit = filesystem.try_acquire().expect("read is admitted");
        let responses = WorkspaceReadResponses::with_limits(1, data.len());
        let response_permit = responses
            .try_reserve(data.len())
            .expect("response is admitted");
        let (mut reader, writer) = tokio::io::duplex(4096);
        let mut writer = response_writer(writer, GuestRequestKind::WorkspaceReadBounded);
        let sender = tokio::spawn(async move {
            read_workspace_bounded(&mut writer, permit, response_permit, move || Ok(data)).await
        });

        let mut received = Vec::new();
        let mut chunks = 0;
        loop {
            let event = read_frame::<GuestEvent>(&mut reader)
                .await
                .expect("valid frame")
                .expect("frame before stream end");
            match event {
                GuestEvent::WorkspaceDataChunk { data } => {
                    chunks += 1;
                    received.extend(
                        data_encoding::BASE64
                            .decode(data.as_bytes())
                            .expect("valid base64 chunk"),
                    );
                }
                GuestEvent::WorkspaceDataEnd => break,
                other => panic!("unexpected workspace read event: {other:?}"),
            }
        }

        sender
            .await
            .expect("sender task")
            .expect("workspace response written");
        assert_eq!(chunks, 3);
        assert_eq!(received, expected);
        assert_eq!(responses.available_slots(), 1);
        assert_eq!(responses.available_bytes(), expected.len());
        assert!(
            read_frame::<GuestEvent>(&mut reader)
                .await
                .expect("clean stream end")
                .is_none(),
            "the terminal frame is emitted exactly once"
        );
    }

    #[tokio::test]
    async fn filesystem_slot_is_released_before_backpressured_response_and_abort() {
        let filesystem = WorkspaceFilesystem::new(1);
        let permit = filesystem.try_acquire().expect("read is admitted");
        let responses = WorkspaceReadResponses::with_limits(1, WORKSPACE_READ_CHUNK);
        let response_permit = responses
            .try_reserve(WORKSPACE_READ_CHUNK)
            .expect("response is admitted");
        let data = vec![b'x'; WORKSPACE_READ_CHUNK];
        let (reader, writer) = tokio::io::duplex(1);
        let mut writer = response_writer(writer, GuestRequestKind::WorkspaceReadBounded);
        let response = tokio::spawn(async move {
            read_workspace_bounded(&mut writer, permit, response_permit, move || Ok(data)).await
        });

        timeout(Duration::from_secs(1), async {
            loop {
                match filesystem.try_acquire() {
                    Ok(permit) => {
                        permit
                            .run(|| Ok(()))
                            .await
                            .expect("another operation uses the released slot");
                        break;
                    }
                    Err(WorkspaceFilesystemError::Busy) => tokio::task::yield_now().await,
                    Err(error) => panic!("unexpected workspace filesystem error: {error}"),
                }
            }
        })
        .await
        .expect("response backpressure does not retain the filesystem slot");
        assert!(
            !response.is_finished(),
            "one-byte transport is backpressured"
        );
        assert_eq!(responses.available_slots(), 0);
        assert_eq!(responses.available_bytes(), 0);

        response.abort();
        assert!(response.await.unwrap_err().is_cancelled());
        assert_eq!(responses.available_slots(), 1);
        assert_eq!(responses.available_bytes(), WORKSPACE_READ_CHUNK);
        drop(reader);
        filesystem
            .try_acquire()
            .expect("response abort did not consume filesystem capacity")
            .run(|| Ok(()))
            .await
            .expect("the slot remains usable");
    }

    #[tokio::test]
    async fn partial_consumer_and_disconnect_release_the_response_reservation() {
        let filesystem = WorkspaceFilesystem::new(1);
        let responses = WorkspaceReadResponses::with_limits(1, WORKSPACE_READ_CHUNK * 2);
        let response_permit = responses
            .try_reserve(WORKSPACE_READ_CHUNK * 2)
            .expect("response is admitted");
        let data = vec![b'x'; WORKSPACE_READ_CHUNK * 2];
        let (mut reader, writer) = tokio::io::duplex(4096);
        let mut writer = response_writer(writer, GuestRequestKind::WorkspaceReadBounded);
        let response = tokio::spawn(async move {
            let permit = filesystem.try_acquire().expect("read is admitted");
            read_workspace_bounded(&mut writer, permit, response_permit, move || Ok(data)).await
        });

        assert!(matches!(
            read_frame::<GuestEvent>(&mut reader)
                .await
                .expect("valid first frame")
                .expect("first frame"),
            GuestEvent::WorkspaceDataChunk { .. }
        ));
        assert!(!response.is_finished(), "the second chunk is backpressured");
        assert_eq!(responses.available_slots(), 0);
        assert_eq!(responses.available_bytes(), 0);

        drop(reader);
        response
            .await
            .expect("response task")
            .expect_err("a partial consumer disconnects");
        assert_eq!(responses.available_slots(), 1);
        assert_eq!(responses.available_bytes(), WORKSPACE_READ_CHUNK * 2);
    }

    #[tokio::test]
    async fn timed_out_response_releases_quota_after_partial_write() {
        let filesystem = WorkspaceFilesystem::new(1);
        let responses = WorkspaceReadResponses::with_limits(1, WORKSPACE_READ_CHUNK);
        let response_permit = responses
            .try_reserve(WORKSPACE_READ_CHUNK)
            .expect("response is admitted");
        let data = vec![b'x'; WORKSPACE_READ_CHUNK];
        let (_reader, writer) = tokio::io::duplex(1);
        let mut writer = response_writer(writer, GuestRequestKind::WorkspaceReadBounded);
        let permit = filesystem.try_acquire().expect("read is admitted");

        timeout(
            Duration::from_millis(25),
            read_workspace_bounded(&mut writer, permit, response_permit, move || Ok(data)),
        )
        .await
        .expect_err("the stalled response times out");
        assert_eq!(responses.available_slots(), 1);
        assert_eq!(responses.available_bytes(), WORKSPACE_READ_CHUNK);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn cancelled_blocking_read_keeps_quota_until_the_worker_returns() {
        let filesystem = WorkspaceFilesystem::new(1);
        let responses = WorkspaceReadResponses::with_limits(1, 16);
        let response_permit = responses.try_reserve(16).expect("response is admitted");
        let gate = BlockingGate::new();
        let worker_gate = gate.clone();
        let (started_tx, started_rx) = tokio::sync::oneshot::channel();
        let (_reader, writer) = tokio::io::duplex(1);
        let mut writer = response_writer(writer, GuestRequestKind::WorkspaceReadBounded);
        let permit = filesystem.try_acquire().expect("read is admitted");
        let response = tokio::spawn(async move {
            read_workspace_bounded(&mut writer, permit, response_permit, move || {
                started_tx.send(()).expect("test is listening");
                worker_gate.wait();
                Ok(vec![b'x'; 16])
            })
            .await
        });
        started_rx.await.expect("blocking read started");

        response.abort();
        assert!(response.await.unwrap_err().is_cancelled());
        assert_eq!(responses.available_slots(), 0);
        assert_eq!(responses.available_bytes(), 0);
        assert!(matches!(
            filesystem.try_acquire(),
            Err(WorkspaceFilesystemError::Busy)
        ));

        gate.open();
        timeout(Duration::from_secs(1), async {
            while responses.available_slots() == 0 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("the completed worker releases its response reservation");
        assert_eq!(responses.available_bytes(), 16);
    }

    #[tokio::test]
    async fn read_errors_and_worker_panics_release_response_quota() {
        for panic in [false, true] {
            let filesystem = WorkspaceFilesystem::new(1);
            let responses = WorkspaceReadResponses::with_limits(1, 32);
            let response_permit = responses.try_reserve(32).expect("response is admitted");
            let (mut reader, writer) = tokio::io::duplex(4096);
            let mut writer = response_writer(writer, GuestRequestKind::WorkspaceReadBounded);
            let permit = filesystem.try_acquire().expect("read is admitted");
            read_workspace_bounded(&mut writer, permit, response_permit, move || {
                if panic {
                    panic!("simulated read panic");
                }
                anyhow::bail!("simulated read error")
            })
            .await
            .expect("error frame is written");
            assert!(matches!(
                read_frame::<GuestEvent>(&mut reader)
                    .await
                    .expect("valid error frame")
                    .expect("error frame"),
                GuestEvent::Error { .. }
            ));
            assert_eq!(responses.available_slots(), 1);
            assert_eq!(responses.available_bytes(), 32);
        }
    }

    #[tokio::test]
    async fn sync_operation_errors_do_not_leak_filesystem_details() {
        let filesystem = WorkspaceFilesystem::new(1);
        let permit = filesystem.try_acquire().expect("sync is admitted");
        let (mut reader, writer) = tokio::io::duplex(4096);
        let mut writer = response_writer(writer, GuestRequestKind::Sync);
        sync_workspace(&mut writer, permit, || {
            Err(io::Error::new(io::ErrorKind::PermissionDenied, "denied"))
        })
        .await
        .expect("error frame is written");

        assert!(matches!(
            read_frame::<GuestEvent>(&mut reader)
                .await
                .expect("valid frame")
                .expect("response frame"),
            GuestEvent::Error { message } if message == "workspace sync failed"
        ));
    }

    #[tokio::test]
    async fn blocking_worker_panic_is_reported_and_releases_its_slot() {
        let filesystem = WorkspaceFilesystem::new(1);
        let error = filesystem
            .try_acquire()
            .expect("write is admitted")
            .run(|| -> anyhow::Result<()> { panic!("simulated filesystem worker panic") })
            .await
            .unwrap_err();
        assert!(matches!(
            error,
            WorkspaceFilesystemError::Join(ref error) if error.is_panic()
        ));
        filesystem
            .try_acquire()
            .expect("panic released the filesystem slot")
            .run(|| Ok(()))
            .await
            .expect("the next write succeeds");
    }

    #[test]
    fn connection_request_and_byte_budgets_fail_fast_at_each_boundary() {
        let ingress = Ingress::with_limits(2, 1, 2, INGRESS_BYTE_LIMIT);

        let connection_a = ingress.try_connection(IngressPeer::Test(1)).unwrap();
        assert!(matches!(
            ingress.try_connection(IngressPeer::Test(1)),
            Err(IngressError::PeerConnections)
        ));
        let connection_b = ingress.try_connection(IngressPeer::Test(2)).unwrap();
        assert!(matches!(
            ingress.try_connection(IngressPeer::Test(3)),
            Err(IngressError::Connections)
        ));
        drop(connection_a);
        let connection_c = ingress.try_connection(IngressPeer::Test(3)).unwrap();

        let request_a = ingress.try_request(GuestRequestKind::Exec).unwrap();
        let request_b = ingress.try_request(GuestRequestKind::Exec).unwrap();
        assert!(matches!(
            ingress.try_request(GuestRequestKind::Exec),
            Err(IngressError::Requests)
        ));
        drop(request_a);
        let request_c = ingress.try_request(GuestRequestKind::Exec).unwrap();

        let close = (0..INGRESS_CLOSE_REQUEST_LIMIT)
            .map(|_| ingress.try_request(GuestRequestKind::Close).unwrap())
            .collect::<Vec<_>>();
        assert!(matches!(
            ingress.try_request(GuestRequestKind::Close),
            Err(IngressError::CloseRequests)
        ));
        let management = (0..INGRESS_MANAGEMENT_REQUEST_LIMIT)
            .map(|_| ingress.try_request(GuestRequestKind::Ping).unwrap())
            .collect::<Vec<_>>();
        assert!(matches!(
            ingress.try_request(GuestRequestKind::Ping),
            Err(IngressError::ManagementRequests)
        ));

        let empty = ingress.try_body(GuestRequestKind::Exec, 0).unwrap();
        assert_eq!(ingress.bytes.available_permits(), INGRESS_BYTE_LIMIT);
        let first = ingress.try_body(GuestRequestKind::Exec, MAX_FRAME).unwrap();
        assert_eq!(
            ingress.bytes.available_permits(),
            INGRESS_BYTE_LIMIT - 2 * MAX_FRAME
        );
        let second = ingress.try_body(GuestRequestKind::Exec, MAX_FRAME).unwrap();
        assert_eq!(ingress.bytes.available_permits(), 0);
        assert!(matches!(
            ingress.try_body(GuestRequestKind::Exec, 1),
            Err(IngressError::Bytes)
        ));
        let management_body = ingress
            .try_body(GuestRequestKind::Ping, MAX_CONTROL_REQUEST)
            .expect("ordinary bodies cannot consume management bytes");
        let close_body = ingress
            .try_body(GuestRequestKind::Close, MAX_CONTROL_REQUEST)
            .expect("ordinary bodies cannot consume Close bytes");
        drop(first);
        assert_eq!(ingress.bytes.available_permits(), 2 * MAX_FRAME);
        let one = ingress.try_body(GuestRequestKind::Exec, 1).unwrap();
        assert_eq!(ingress.bytes.available_permits(), 2 * MAX_FRAME - 2);

        drop((connection_b, connection_c, request_b, request_c));
        drop((close, management));
        drop((empty, second, one, management_body, close_body));
        assert_eq!(ingress.connections.available_permits(), 2);
        assert!(ingress.peer_connections.lock().unwrap().is_empty());
        assert_eq!(ingress.requests.available_permits(), 2);
        assert_eq!(
            ingress.close_requests.available_permits(),
            INGRESS_CLOSE_REQUEST_LIMIT
        );
        assert_eq!(
            ingress.management_requests.available_permits(),
            INGRESS_MANAGEMENT_REQUEST_LIMIT
        );
        assert_eq!(ingress.bytes.available_permits(), INGRESS_BYTE_LIMIT);
        assert_eq!(
            ingress.close_bytes.available_permits(),
            INGRESS_CLOSE_BYTE_LIMIT
        );
        assert_eq!(
            ingress.management_bytes.available_permits(),
            INGRESS_MANAGEMENT_BYTE_LIMIT
        );
    }

    #[test]
    fn operation_classes_and_reserved_capacity_are_explicit_and_fail_fast() {
        assert_eq!(super::OPERATION_LIMIT, 64);
        assert_eq!(super::CRITICAL_OPERATION_RESERVE, 16);
        assert_eq!(super::INTERACTIVE_OPERATION_LIMIT, 48);
        for kind in [
            GuestRequestKind::Exec,
            GuestRequestKind::AttachExec,
            GuestRequestKind::Terminal,
            GuestRequestKind::AttachTerminal,
            GuestRequestKind::Browser,
        ] {
            assert_eq!(OperationClass::for_kind(kind), OperationClass::Interactive);
        }
        for kind in [
            GuestRequestKind::WorkspaceRead,
            GuestRequestKind::WorkspaceReadBounded,
            GuestRequestKind::WorkspaceWrite,
            GuestRequestKind::WorkspaceRemove,
            GuestRequestKind::WriteFile,
        ] {
            assert_eq!(OperationClass::for_kind(kind), OperationClass::Ordinary);
        }
        assert_eq!(
            OperationClass::for_kind(GuestRequestKind::Close),
            OperationClass::Close
        );
        for kind in [
            GuestRequestKind::Ping,
            GuestRequestKind::Signal,
            GuestRequestKind::Sync,
            GuestRequestKind::Shutdown,
        ] {
            assert_eq!(OperationClass::for_kind(kind), OperationClass::Management);
        }

        let operations = Operations::new(4, 2, 1, 1);
        let interactive = [
            operations.try_acquire(OperationClass::Interactive).unwrap(),
            operations.try_acquire(OperationClass::Interactive).unwrap(),
        ];
        assert_eq!(operations.ordinary.available_permits(), 2);
        assert_eq!(operations.interactive.available_permits(), 0);
        assert!(matches!(
            operations.try_acquire(OperationClass::Interactive),
            Err(super::OperationError::Interactive)
        ));
        assert_eq!(
            operations.ordinary.available_permits(),
            2,
            "failed interactive admission returns its ordinary slot"
        );

        let ordinary = [
            operations.try_acquire(OperationClass::Ordinary).unwrap(),
            operations.try_acquire(OperationClass::Ordinary).unwrap(),
        ];
        assert_eq!(operations.ordinary.available_permits(), 0);
        assert!(matches!(
            operations.try_acquire(OperationClass::Ordinary),
            Err(super::OperationError::Ordinary)
        ));

        let close = operations.try_acquire(OperationClass::Close).unwrap();
        assert!(matches!(
            operations.try_acquire(OperationClass::Close),
            Err(super::OperationError::Close)
        ));
        let management = operations.try_acquire(OperationClass::Management).unwrap();
        assert!(matches!(
            operations.try_acquire(OperationClass::Management),
            Err(super::OperationError::Management)
        ));

        drop(interactive);
        drop((ordinary, close, management));
        assert_eq!(operations.ordinary.available_permits(), 4);
        assert_eq!(operations.interactive.available_permits(), 2);
        assert_eq!(operations.close.available_permits(), 1);
        assert_eq!(operations.management.available_permits(), 1);
    }

    #[tokio::test]
    async fn many_partial_maximum_filesystem_frames_have_bounded_reservations() {
        const CLIENTS: usize = 24;

        let filesystem = WorkspaceFilesystem::default();
        let ingress =
            Ingress::default().with_timeouts(Duration::from_secs(5), Duration::from_secs(5));
        let header = GuestRequestHeader::new(GuestRequestKind::WorkspaceWrite, MAX_FRAME)
            .unwrap()
            .encode();
        let mut clients = Vec::new();
        let mut tasks = Vec::new();
        for _ in 0..CLIENTS {
            let (mut client, server) = tokio::io::duplex(2048);
            tasks.push(tokio::spawn(test_handle(
                server,
                filesystem.clone(),
                ingress.clone(),
            )));
            client.write_all(&header).await.unwrap();
            client.write_all(&[b'x'; 64]).await.unwrap();
            clients.push(client);
        }

        timeout(Duration::from_secs(1), async {
            loop {
                if filesystem.slots.available_permits() == WORKSPACE_FILESYSTEM_LIMIT - 2
                    && ingress.bytes.available_permits() == 0
                {
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("only two maximum frames hold the byte budget");
        assert_eq!(
            ingress.requests.available_permits(),
            super::INGRESS_REQUEST_LIMIT - 2
        );

        drop(clients);
        for task in tasks {
            task.await.expect("request handler exits on EOF");
        }
        assert_eq!(
            filesystem.slots.available_permits(),
            WORKSPACE_FILESYSTEM_LIMIT
        );
        assert_eq!(
            ingress.requests.available_permits(),
            super::INGRESS_REQUEST_LIMIT
        );
        assert_eq!(ingress.bytes.available_permits(), INGRESS_BYTE_LIMIT);
    }

    #[tokio::test]
    async fn slowloris_eof_and_cancellation_release_every_reservation() {
        let filesystem = WorkspaceFilesystem::new(1);
        let ingress = Ingress::new(4, 4, INGRESS_BYTE_LIMIT)
            .with_timeouts(Duration::from_millis(30), Duration::from_millis(30));

        let (mut header_client, header_server) = tokio::io::duplex(4096);
        let header_task = tokio::spawn(test_handle(
            header_server,
            filesystem.clone(),
            ingress.clone(),
        ));
        let header_error = timeout(
            Duration::from_secs(1),
            read_frame::<GuestEvent>(&mut header_client),
        )
        .await
        .unwrap()
        .unwrap()
        .unwrap();
        assert!(matches!(
            header_error,
            GuestEvent::Error { message } if message.contains("header timed out")
        ));
        header_task.await.unwrap();

        let request = GuestRequest::WorkspaceRemove { path: "x".into() };
        let body = serde_json::to_vec(&request).unwrap();
        let header = GuestRequestHeader::new(request.kind(), body.len())
            .unwrap()
            .encode();

        let (mut body_client, body_server) = tokio::io::duplex(4096);
        let body_task = tokio::spawn(test_handle(
            body_server,
            filesystem.clone(),
            ingress.clone(),
        ));
        body_client.write_all(&header).await.unwrap();
        body_client
            .write_all(&body[..body.len() - 1])
            .await
            .unwrap();
        let body_error = timeout(
            Duration::from_secs(1),
            read_frame::<GuestEvent>(&mut body_client),
        )
        .await
        .unwrap()
        .unwrap()
        .unwrap();
        assert!(matches!(
            body_error,
            GuestEvent::Error { message } if message.contains("body timed out")
        ));
        body_task.await.unwrap();

        let long_ingress = Ingress::new(4, 4, INGRESS_BYTE_LIMIT)
            .with_timeouts(Duration::from_secs(5), Duration::from_secs(5));
        let (mut cancel_header_client, cancel_header_server) = tokio::io::duplex(4096);
        let cancel_header_task = tokio::spawn(test_handle(
            cancel_header_server,
            filesystem.clone(),
            long_ingress.clone(),
        ));
        cancel_header_client.write_all(&header[..1]).await.unwrap();
        timeout(Duration::from_secs(1), async {
            while long_ingress.connections.available_permits() != 3 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        assert_eq!(long_ingress.requests.available_permits(), 4);
        assert_eq!(
            long_ingress.close_requests.available_permits(),
            INGRESS_CLOSE_REQUEST_LIMIT
        );
        assert_eq!(
            long_ingress.management_requests.available_permits(),
            INGRESS_MANAGEMENT_REQUEST_LIMIT
        );
        assert_eq!(
            long_ingress.close_bytes.available_permits(),
            INGRESS_CLOSE_BYTE_LIMIT
        );
        assert_eq!(
            long_ingress.management_bytes.available_permits(),
            INGRESS_MANAGEMENT_BYTE_LIMIT
        );
        cancel_header_task.abort();
        assert!(cancel_header_task.await.unwrap_err().is_cancelled());
        assert_eq!(long_ingress.connections.available_permits(), 4);
        assert!(long_ingress.peer_connections.lock().unwrap().is_empty());

        let (mut cancel_client, cancel_server) = tokio::io::duplex(4096);
        let cancel_task = tokio::spawn(test_handle(
            cancel_server,
            filesystem.clone(),
            long_ingress.clone(),
        ));
        cancel_client.write_all(&header).await.unwrap();
        cancel_client.write_all(&body[..1]).await.unwrap();
        timeout(Duration::from_secs(1), async {
            while filesystem.slots.available_permits() != 0 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        cancel_task.abort();
        assert!(cancel_task.await.unwrap_err().is_cancelled());
        assert_eq!(filesystem.slots.available_permits(), 1);
        assert_eq!(long_ingress.connections.available_permits(), 4);
        assert!(long_ingress.peer_connections.lock().unwrap().is_empty());
        assert_eq!(long_ingress.requests.available_permits(), 4);
        assert_eq!(
            long_ingress.close_requests.available_permits(),
            INGRESS_CLOSE_REQUEST_LIMIT
        );
        assert_eq!(
            long_ingress.management_requests.available_permits(),
            INGRESS_MANAGEMENT_REQUEST_LIMIT
        );
        assert_eq!(long_ingress.bytes.available_permits(), INGRESS_BYTE_LIMIT);
        assert_eq!(
            long_ingress.close_bytes.available_permits(),
            INGRESS_CLOSE_BYTE_LIMIT
        );
        assert_eq!(
            long_ingress.management_bytes.available_permits(),
            INGRESS_MANAGEMENT_BYTE_LIMIT
        );

        let (mut eof_client, eof_server) = tokio::io::duplex(4096);
        let eof_task = tokio::spawn(test_handle(
            eof_server,
            filesystem.clone(),
            long_ingress.clone(),
        ));
        eof_client.write_all(&header).await.unwrap();
        eof_client.write_all(&body[..body.len() - 1]).await.unwrap();
        drop(eof_client);
        eof_task.await.unwrap();
        assert_eq!(filesystem.slots.available_permits(), 1);
        assert_eq!(long_ingress.connections.available_permits(), 4);
        assert!(long_ingress.peer_connections.lock().unwrap().is_empty());
        assert_eq!(long_ingress.requests.available_permits(), 4);
        assert_eq!(long_ingress.bytes.available_permits(), INGRESS_BYTE_LIMIT);
        assert_eq!(
            long_ingress.close_bytes.available_permits(),
            INGRESS_CLOSE_BYTE_LIMIT
        );
        assert_eq!(
            long_ingress.management_bytes.available_permits(),
            INGRESS_MANAGEMENT_BYTE_LIMIT
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn framed_ingress_read_cancellation_releases_independent_quotas_after_worker() {
        const RESPONSE_BYTES: usize = 16;
        const INGRESS_BYTES: usize = 1024;

        let filesystem = WorkspaceFilesystem::new(1);
        let responses = WorkspaceReadResponses::with_limits(1, RESPONSE_BYTES);
        let ingress = Ingress::new(1, 1, INGRESS_BYTES);
        let connection = ingress
            .try_connection(IngressPeer::Test(0))
            .expect("connection is admitted");

        let request = GuestRequest::WorkspaceReadBounded {
            path: "input".into(),
            max: RESPONSE_BYTES as u64,
        };
        let mut wire = Vec::new();
        write_request(&mut wire, &request)
            .await
            .expect("versioned request frame");
        let mut wire = wire.as_slice();
        let header = read_request_header(&mut wire)
            .await
            .expect("valid request header")
            .expect("request header");
        assert_eq!(header.class(), GuestRequestClass::Filesystem);
        let request_slot = ingress
            .try_request(header.kind())
            .expect("request is admitted after classification");

        let filesystem_permit = filesystem
            .try_acquire()
            .expect("filesystem request is admitted before its body");
        let body_len = header.body_len();
        let body_permit = ingress
            .try_body(header.kind(), body_len)
            .expect("request body is charged before allocation");
        let parsed = read_request_body(&mut wire, header)
            .await
            .expect("request body matches its exact opcode");
        assert!(wire.is_empty());
        assert!(matches!(
            parsed,
            GuestRequest::WorkspaceReadBounded { max, .. }
                if max == RESPONSE_BYTES as u64
        ));
        drop(request_slot);

        let response_permit = responses
            .try_reserve(RESPONSE_BYTES)
            .expect("read response is admitted before allocation");
        let gate = BlockingGate::new();
        let worker_gate = gate.clone();
        let (started_tx, started_rx) = tokio::sync::oneshot::channel();
        let (_reader, writer) = tokio::io::duplex(1);
        let mut writer = response_writer(writer, GuestRequestKind::WorkspaceReadBounded);
        let response = tokio::spawn(async move {
            let _connection = connection;
            read_workspace_bounded(&mut writer, filesystem_permit, response_permit, move || {
                let _body_permit = body_permit;
                started_tx.send(()).expect("test is listening");
                worker_gate.wait();
                Ok(vec![b'x'; RESPONSE_BYTES])
            })
            .await
        });
        started_rx.await.expect("blocking filesystem read started");

        assert_eq!(filesystem.slots.available_permits(), 0);
        assert_eq!(responses.available_slots(), 0);
        assert_eq!(responses.available_bytes(), 0);
        assert_eq!(ingress.connections.available_permits(), 0);
        assert_eq!(ingress.requests.available_permits(), 1);
        assert_eq!(
            ingress.bytes.available_permits(),
            INGRESS_BYTES - body_len * 2
        );

        response.abort();
        assert!(response.await.unwrap_err().is_cancelled());
        assert_eq!(ingress.connections.available_permits(), 1);
        assert_eq!(filesystem.slots.available_permits(), 0);
        assert_eq!(responses.available_bytes(), 0);
        assert_eq!(
            ingress.bytes.available_permits(),
            INGRESS_BYTES - body_len * 2
        );

        gate.open();
        timeout(Duration::from_secs(1), async {
            while filesystem.slots.available_permits() == 0
                || responses.available_slots() == 0
                || ingress.bytes.available_permits() != INGRESS_BYTES
            {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("blocking worker releases filesystem, response, and body permits");
        assert_eq!(responses.available_bytes(), RESPONSE_BYTES);
    }

    async fn request(filesystem: WorkspaceFilesystem, request: GuestRequest) -> GuestEvent {
        let (mut client, server) = tokio::io::duplex(4096);
        let server = tokio::spawn(test_handle(server, filesystem, Ingress::default()));
        write_request(&mut client, &request)
            .await
            .expect("write request");
        let event = timeout(
            Duration::from_secs(1),
            read_frame::<GuestEvent>(&mut client),
        )
        .await
        .expect("request is rejected promptly")
        .expect("read response")
        .expect("response frame");
        drop(client);
        server.await.expect("request handler");
        event
    }

    fn assert_busy(event: GuestEvent) {
        assert!(matches!(
            event,
            GuestEvent::Error { message }
                if message == "workspace filesystem is busy; retry later"
        ));
    }

    #[tokio::test]
    async fn all_five_operations_share_one_four_slot_fail_fast_budget() {
        let filesystem = WorkspaceFilesystem::default();
        let held = (0..WORKSPACE_FILESYSTEM_LIMIT)
            .map(|_| filesystem.try_acquire().expect("slot is available"))
            .collect::<Vec<_>>();

        assert!(matches!(
            request(filesystem.clone(), GuestRequest::Ping).await,
            GuestEvent::Ready { .. }
        ));

        let read = request(
            filesystem.clone(),
            GuestRequest::WorkspaceReadBounded {
                path: "never-read".into(),
                max: 1,
            },
        );
        let sync = request(filesystem.clone(), GuestRequest::Sync);
        let write_file = request(
            filesystem.clone(),
            GuestRequest::WriteFile(WriteFile {
                path: "never-written".into(),
                content: "eA==".into(),
                expected_sha256: None,
            }),
        );
        let workspace_write = request(
            filesystem.clone(),
            GuestRequest::WorkspaceWrite {
                path: "never-written".into(),
                mode: 0o600,
                content: "unused".into(),
            },
        );
        let workspace_remove = request(
            filesystem.clone(),
            GuestRequest::WorkspaceRemove {
                path: "never-removed".into(),
            },
        );
        let (read, sync, write_file, workspace_write, workspace_remove) =
            tokio::join!(read, sync, write_file, workspace_write, workspace_remove);
        for event in [read, sync, write_file, workspace_write, workspace_remove] {
            assert_busy(event);
        }

        drop(held);
        filesystem
            .try_acquire()
            .expect("shared capacity returns after permit release")
            .run(|| Ok(()))
            .await
            .expect("filesystem operation succeeds");
    }
}
