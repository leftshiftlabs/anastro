//! Live moves (§9.6) on `anastro/migrate/1`, from one host's agent to
//! another's. `apid` names the attempt to both: the source as `migrate`,
//! the target as `incoming`, with the source's endpoint, the only one the
//! target takes it from.
//!
//! The source asks for it (`POST /v1/migrations/{machine}` with `Upgrade:`
//! [`UPGRADE`] and a [`Hello`]: the attempt, the machine's place on the
//! bridge, its disk's size and the guest image it booted). The target checks
//! it can take it as it is (the same directory, guest image and address),
//! gets its directory, tap and an empty disk ready, starts a
//! `cloud-hypervisor` receiving on [`IN_SOCKET`], and answers 101. The
//! stream then carries frames both ways:
//!
//! 1. the machine's own disk, copied while it runs (only what has data);
//! 2. Cloud Hypervisor's migration, from the source's `send-migration` (to
//!    [`OUT_SOCKET`], which this module passes on) to the target's
//!    `receive-migration`: the guest's memory, copied while it runs, until
//!    the rest fits in the pause Cloud Hypervisor aims for; then, paused,
//!    the last of it and the VM's state, virtio-fs's (`virtiofsd`'s open
//!    files, as paths) included;
//! 3. in that pause, held back before the VM's state goes on: what changed
//!    on the disk since its copy, then the workspace: the source's `dwfsd`
//!    seals, uploads and releases it, and the target's leases and mounts it
//!    at the same path and starts `virtiofsd` on it, which opens the guest's
//!    files again from the state that follows.
//!
//! The pause runs from the last memory copy to the target's answer to
//! `Complete`, when the VM runs there. Past `max_pause` before the workspace
//! is handed over, the move is called off and the machine runs on where it
//! was; after, it can only be reported. A move that fails before the
//! handover leaves the machine running on the source (Cloud Hypervisor
//! resumes it); after, the source boots it again on a fresh mount.

use std::collections::{BTreeSet, HashMap};
use std::fs::File;
use std::io;
use std::net::SocketAddr;
use std::os::unix::fs::FileExt;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anastro_agent_proto::{MachineSpec, MigrateOut, MigrationOutcome};
use anastro_iroh_transport::{
    Client, EndpointAddr, EndpointId, Method, Peer, RelayUrl, StatusCode, TransportAddr, build,
    header, upgraded,
};
use anyhow::{Context, bail};
use axum::Router;
use axum::body::Body;
use axum::extract::{Path, Request, State};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use futures::future::BoxFuture;
use http_body_util::BodyExt;
use hyper_util::rt::TokioIo;
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::UnixStream;
use tokio::sync::{OwnedMutexGuard, mpsc, watch};
use uuid::Uuid;

use crate::ch::SendMigration;
use crate::vm::{Machine, Manager};

/// The `Upgrade:` protocol of a live move's stream.
pub const UPGRADE: &str = "anastro-migrate";
/// On the target's `101`: it takes the workspace's local state
/// ([`Frame::Local`]); an older target doesn't, and the source sends none.
pub const LOCAL_STATE: &str = "anastro-migrate-local-state";
/// The target's Cloud Hypervisor listens here, in the machine's directory.
pub const IN_SOCKET: &str = "migrate.sock";
/// And the source's sends here.
pub const OUT_SOCKET: &str = "migrate-out.sock";
/// The disk is compared and copied in pieces this big.
const CHUNK: u64 = 1 << 20;
/// Memory goes in frames this big.
const FRAME: usize = 1 << 20;
const MAX_FRAME: usize = 16 << 20;
/// How long the target has to take the workspace, in the pause.
const HANDOVER: Duration = Duration::from_secs(60);
/// How long the target waits to hear of a move the source asks for: a
/// heartbeat or two.
const EXPECT: Duration = if cfg!(test) {
    Duration::from_millis(500)
} else {
    Duration::from_secs(30)
};

/// Cloud Hypervisor's migration commands (`vm-migration`'s protocol: a
/// 16-byte request, `u16` command and `u64` payload length, little-endian;
/// `Memory`'s payload is its ranges, `{gpa, length}`, with their bytes
/// after it; one 16-byte response to each).
mod cmd {
    pub const STATE: u16 = 3;
    pub const MEMORY: u16 = 4;
    pub const COMPLETE: u16 = 5;
    pub const COMPLETE_PAUSED: u16 = 8;
    pub const OK: u16 = 1;
}

/// The source's ask.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Hello {
    pub attempt: Uuid,
    pub spec: MachineSpec,
    /// Its place on the bridge, and its tap: the VM's config names it.
    pub slot: u32,
    pub tap: String,
    /// Its address: the target's network must give it the same.
    pub ip: Option<String>,
    /// Its own disk's size.
    pub disk_bytes: u64,
    /// Its directory: the VM's config names paths in it.
    pub dir: PathBuf,
    /// The read-only root it booted, resolved: the target must have the
    /// same.
    pub rootfs: Option<PathBuf>,
    /// Its package firewall CA, and whether the guest trusts it: the target's
    /// egress proxy goes on with the same.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub egress_ca: Option<String>,
    #[serde(default)]
    pub egress_trusted: bool,
}

/// What goes over the stream.
#[derive(Debug)]
enum Frame {
    /// Cloud Hypervisor's bytes, either way.
    Ch(Vec<u8>),
    /// The disk at `offset`.
    Disk {
        offset: u64,
        data: Vec<u8>,
    },
    /// A range of the disk that's zero now.
    Hole {
        offset: u64,
        len: u64,
    },
    /// A chunk of the workspace's local state from the source's `dwfsd`,
    /// for the target's, as is: its local layer and what isn't sealed yet,
    /// copied while the machine runs and the rest in the pause (§13.7).
    Local(Vec<u8>),
    Ctl(Ctl),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "ctl", rename_all = "snake_case")]
enum Ctl {
    /// The disk is copied, as far as it can be while the machine runs.
    Precopied,
    /// Source to target, in the pause: the workspace is released at `head`;
    /// take it.
    Handover {
        head: Option<String>,
    },
    /// Target to source: its `virtiofsd` shares the workspace.
    Ready,
    Error {
        message: String,
    },
    /// Source to target, once the VM runs there: how long it was paused, for
    /// whichever reports the move first.
    Done {
        pause_ms: u64,
    },
}

const CH: u8 = 1;
const DISK: u8 = 2;
const HOLE: u8 = 3;
const CTL: u8 = 4;
const LOCAL: u8 = 5;

async fn write_raw<W: AsyncWrite + Unpin>(w: &mut W, kind: u8, parts: &[&[u8]]) -> io::Result<()> {
    let len: usize = parts.iter().map(|p| p.len()).sum();
    let mut head = [0u8; 5];
    head[0] = kind;
    head[1..].copy_from_slice(&(len as u32).to_be_bytes());
    w.write_all(&head).await?;
    for p in parts {
        w.write_all(p).await?;
    }
    Ok(())
}

async fn write_frame<W: AsyncWrite + Unpin>(w: &mut W, f: &Frame) -> io::Result<()> {
    match f {
        Frame::Ch(b) => write_raw(w, CH, &[b]).await,
        Frame::Disk { offset, data } => write_raw(w, DISK, &[&offset.to_be_bytes(), data]).await,
        Frame::Hole { offset, len } => {
            write_raw(w, HOLE, &[&offset.to_be_bytes(), &len.to_be_bytes()]).await
        }
        Frame::Local(b) => write_raw(w, LOCAL, &[b]).await,
        Frame::Ctl(c) => {
            write_raw(w, CTL, &[&serde_json::to_vec(c)?]).await?;
            w.flush().await
        }
    }
}

async fn read_frame<R: AsyncRead + Unpin>(r: &mut R) -> io::Result<Option<Frame>> {
    let kind = match r.read_u8().await {
        Ok(k) => k,
        Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(e) => return Err(e),
    };
    let len = r.read_u32().await? as usize;
    if len > MAX_FRAME {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "frame too big"));
    }
    let mut buf = vec![0; len];
    r.read_exact(&mut buf).await?;
    let bad = || io::Error::new(io::ErrorKind::InvalidData, "short frame");
    let u64_at = |b: &[u8], at: usize| -> io::Result<u64> {
        Ok(u64::from_be_bytes(
            b.get(at..at + 8)
                .ok_or_else(bad)?
                .try_into()
                .expect("8 bytes"),
        ))
    };
    Ok(Some(match kind {
        CH => Frame::Ch(buf),
        DISK => Frame::Disk {
            offset: u64_at(&buf, 0)?,
            data: buf.split_off(8),
        },
        HOLE => Frame::Hole {
            offset: u64_at(&buf, 0)?,
            len: u64_at(&buf, 8)?,
        },
        CTL => Frame::Ctl(serde_json::from_slice(&buf)?),
        LOCAL => Frame::Local(buf),
        _ => return Err(io::Error::new(io::ErrorKind::InvalidData, "unknown frame")),
    }))
}

// ---- The disk ----

/// What changed on the disk since the last scan.
#[derive(Debug, PartialEq, Eq)]
pub enum Change {
    Data { offset: u64, data: Vec<u8> },
    Hole { offset: u64, len: u64 },
}

/// The machine's own disk, as last sent: a hash per [`CHUNK`] with data.
/// The guest's writes reach the file through the host's page cache, so a
/// scan of a paused machine's disk sees all of them.
#[derive(Debug)]
pub struct DiskScan {
    path: PathBuf,
    sent: HashMap<u64, blake3::Hash>,
}

impl DiskScan {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self {
            path: path.into(),
            sent: HashMap::new(),
        }
    }

    /// Each change since the last scan (everything with data, the first
    /// time), until `emit` says stop. Chunks are read and hashed on several
    /// threads: in the pause, the whole disk's data is read again.
    pub fn scan(&mut self, mut emit: impl FnMut(Change) -> bool) -> io::Result<()> {
        let stopped = || io::Error::new(io::ErrorKind::Interrupted, "stopped");
        let file = File::open(&self.path)?;
        let len = file.metadata()?.len();
        let chunk_len = |c: u64| CHUNK.min(len - c * CHUNK);
        let with_data = data_chunks(&file, len)?;
        let gone: Vec<u64> = self
            .sent
            .keys()
            .copied()
            .filter(|c| !with_data.contains(c))
            .collect();
        for c in gone {
            self.sent.remove(&c);
            if !emit(Change::Hole {
                offset: c * CHUNK,
                len: chunk_len(c),
            }) {
                return Err(stopped());
            }
        }
        let chunks: Vec<u64> = with_data.into_iter().collect();
        let threads = std::thread::available_parallelism().map_or(2, |n| n.get().min(8));
        for batch in chunks.chunks(threads * 8) {
            let read: Vec<io::Result<Read>> = std::thread::scope(|s| {
                let parts: Vec<_> = batch
                    .chunks(batch.len().div_ceil(threads))
                    .map(|part| {
                        let file = &file;
                        s.spawn(move || {
                            part.iter()
                                .map(|&c| {
                                    let mut buf = vec![0; chunk_len(c) as usize];
                                    file.read_exact_at(&mut buf, c * CHUNK)?;
                                    let hash = blake3::hash(&buf);
                                    let zero = buf.iter().all(|b| *b == 0);
                                    Ok((c, buf, hash, zero))
                                })
                                .collect::<Vec<_>>()
                        })
                    })
                    .collect();
                parts
                    .into_iter()
                    .flat_map(|p| p.join().expect("reading the disk"))
                    .collect()
            });
            for r in read {
                let (c, data, hash, zero) = r?;
                let before = self.sent.insert(c, hash);
                if before == Some(hash) {
                    continue;
                }
                let change = if zero {
                    if before.is_none() {
                        // The target's copy starts out zero.
                        continue;
                    }
                    Change::Hole {
                        offset: c * CHUNK,
                        len: data.len() as u64,
                    }
                } else {
                    Change::Data {
                        offset: c * CHUNK,
                        data,
                    }
                };
                if !emit(change) {
                    return Err(stopped());
                }
            }
        }
        Ok(())
    }
}

/// A chunk as read: its index, bytes and hash, and whether it's all zero.
type Read = (u64, Vec<u8>, blake3::Hash, bool);

/// The chunks a sparse file has data in.
fn data_chunks(file: &File, len: u64) -> io::Result<BTreeSet<u64>> {
    use rustix::fs::{SeekFrom, seek};
    use rustix::io::Errno;
    let mut out = BTreeSet::new();
    let mut pos = 0u64;
    while pos < len {
        let data = match seek(file, SeekFrom::Data(pos)) {
            Ok(d) => d,
            Err(Errno::NXIO) => break,
            // No hole support: all of it.
            Err(Errno::INVAL) => return Ok((0..len.div_ceil(CHUNK)).collect()),
            Err(e) => return Err(e.into()),
        };
        let end = seek(file, SeekFrom::Hole(data)).map_or(len, |h| h.min(len));
        if end <= data {
            break;
        }
        out.extend((data / CHUNK)..=((end - 1) / CHUNK));
        pos = end;
    }
    Ok(out)
}

/// Apply a change to the target's copy.
fn apply(file: &File, change: Change) -> io::Result<()> {
    match change {
        Change::Data { offset, data } => file.write_all_at(&data, offset),
        Change::Hole { offset, len } => {
            #[cfg(target_os = "linux")]
            {
                use rustix::fs::{FallocateFlags, fallocate};
                let punch = FallocateFlags::PUNCH_HOLE | FallocateFlags::KEEP_SIZE;
                if fallocate(file, punch, offset, len).is_ok() {
                    return Ok(());
                }
            }
            file.write_all_at(&vec![0; len as usize], offset)
        }
    }
}

/// Send what changed on the disk; how many changes and bytes.
async fn send_disk<W: AsyncWrite + Unpin>(
    mut disk: DiskScan,
    w: &mut W,
) -> anyhow::Result<(DiskScan, u64, u64)> {
    let (tx, mut rx) = mpsc::channel::<Change>(8);
    let scan = tokio::task::spawn_blocking(move || {
        let r = disk.scan(|c| tx.blocking_send(c).is_ok());
        (disk, r)
    });
    let (mut n, mut bytes) = (0u64, 0u64);
    let mut sent = Ok(());
    while let Some(c) = rx.recv().await {
        n += 1;
        let frame = match c {
            Change::Data { offset, data } => {
                bytes += data.len() as u64;
                Frame::Disk { offset, data }
            }
            Change::Hole { offset, len } => Frame::Hole { offset, len },
        };
        if let Err(e) = write_frame(w, &frame).await {
            sent = Err(e);
            break;
        }
    }
    drop(rx);
    let (disk, scanned) = scan.await?;
    sent.context("sending the disk")?;
    scanned.context("reading the disk")?;
    Ok((disk, n, bytes))
}

// ---- Dialing ----

pub trait Io: AsyncRead + AsyncWrite + Unpin + Send + 'static {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send + 'static> Io for T {}
pub type Stream = Box<dyn Io>;

/// The stream to the target, and whether it takes the local state.
pub struct Dialed {
    pub stream: Stream,
    pub local_state: bool,
}

/// How the source reaches its target.
pub trait Dial: Send + Sync {
    fn dial<'a>(
        &'a self,
        out: &'a MigrateOut,
        machine: Uuid,
        hello: &'a Hello,
    ) -> BoxFuture<'a, anyhow::Result<Dialed>>;
}

/// Over the host agent's iroh endpoint (`anastro/migrate/1`).
pub struct Iroh(pub anastro_iroh_transport::Endpoint);

impl Dial for Iroh {
    fn dial<'a>(
        &'a self,
        out: &'a MigrateOut,
        machine: Uuid,
        hello: &'a Hello,
    ) -> BoxFuture<'a, anyhow::Result<Dialed>> {
        Box::pin(async move {
            let id: EndpointId = out.to.parse().context("the target's endpoint ID")?;
            let hints = out
                .addrs
                .iter()
                .filter_map(|a| match a.parse::<SocketAddr>() {
                    Ok(s) => Some(TransportAddr::Ip(s)),
                    Err(_) => a.parse::<RelayUrl>().ok().map(TransportAddr::Relay),
                });
            let addr = EndpointAddr::new(id).with_addrs(hints);
            let client = tokio::time::timeout(
                Duration::from_secs(15),
                Client::connect(&self.0, addr, anastro_agent_proto::MIGRATE_ALPN),
            )
            .await
            .context("connecting to the target: timed out")??;
            let mut req = build(
                Method::POST,
                &format!("/v1/migrations/{machine}"),
                Some(serde_json::to_vec(hello)?),
            )?;
            req.headers_mut()
                .insert(header::UPGRADE, header::HeaderValue::from_static(UPGRADE));
            req.headers_mut().insert(
                header::CONNECTION,
                header::HeaderValue::from_static("upgrade"),
            );
            let resp = tokio::time::timeout(Duration::from_secs(300), client.send_streaming(req))
                .await
                .context("the target didn't get ready in time")??;
            if resp.status() != StatusCode::SWITCHING_PROTOCOLS {
                let status = resp.status();
                let body = resp.into_body().collect().await?.to_bytes();
                let detail = serde_json::from_slice::<serde_json::Value>(&body)
                    .ok()
                    .and_then(|v| v.get("detail")?.as_str().map(str::to_owned))
                    .unwrap_or_else(|| String::from_utf8_lossy(&body).into_owned());
                bail!("the target refused: {status}: {detail}");
            }
            let local_state = resp.headers().contains_key(LOCAL_STATE);
            let io = upgraded(resp).await?;
            Ok(Dialed {
                stream: Box::new(Held {
                    io,
                    _client: client,
                }),
                local_state,
            })
        })
    }
}

/// A stream with the connection it's on.
struct Held<S> {
    io: S,
    _client: Client,
}

impl<S: AsyncRead + Unpin> AsyncRead for Held<S> {
    fn poll_read(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &mut tokio::io::ReadBuf<'_>,
    ) -> std::task::Poll<io::Result<()>> {
        std::pin::Pin::new(&mut self.io).poll_read(cx, buf)
    }
}

impl<S: AsyncWrite + Unpin> AsyncWrite for Held<S> {
    fn poll_write(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &[u8],
    ) -> std::task::Poll<io::Result<usize>> {
        std::pin::Pin::new(&mut self.io).poll_write(cx, buf)
    }

    fn poll_flush(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<io::Result<()>> {
        std::pin::Pin::new(&mut self.io).poll_flush(cx)
    }

    fn poll_shutdown(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<io::Result<()>> {
        std::pin::Pin::new(&mut self.io).poll_shutdown(cx)
    }
}

// ---- The source ----

#[derive(Debug)]
pub struct Sent {
    /// How long the machine was paused.
    pub pause_ms: u64,
}

#[derive(Debug)]
pub struct Failed {
    pub error: anyhow::Error,
    /// The workspace went to the target before it failed: the machine has to
    /// boot again here.
    pub handed_over: bool,
}

async fn called_off(rx: &mut watch::Receiver<bool>) {
    loop {
        if *rx.borrow_and_update() {
            return;
        }
        if rx.changed().await.is_err() {
            std::future::pending::<()>().await;
        }
    }
}

/// Send the machine to `out.to`. The caller holds its operation lock.
pub async fn send(
    mgr: &Arc<Manager>,
    m: &Arc<Machine>,
    out: &MigrateOut,
    cancel: &mut watch::Receiver<bool>,
) -> Result<Sent, Failed> {
    let mut handed_over = false;
    let r = send_inner(mgr, m, out, cancel, &mut handed_over).await;
    let _ = std::fs::remove_file(m.dir().join(OUT_SOCKET));
    r.map_err(|error| Failed { error, handed_over })
}

async fn send_inner(
    mgr: &Arc<Manager>,
    m: &Arc<Machine>,
    out: &MigrateOut,
    cancel: &mut watch::Receiver<bool>,
    handed_over: &mut bool,
) -> anyhow::Result<Sent> {
    let record = m.record();
    anyhow::ensure!(mgr.alive(m).await, "it doesn't run here");
    anyhow::ensure!(record.booted.is_some(), "it isn't booted");
    anyhow::ensure!(
        record.spec.workspace.is_some() && record.session.is_some(),
        "it has no workspace mounted"
    );
    let dwfsd = mgr.dwfsd().context("this host runs no dwfsd")?.clone();
    let dialer = mgr
        .dialer()
        .context("this host agent can't reach other hosts yet")?
        .clone();

    // While it runs: everything so far Portable, so the pause uploads only
    // what's written since.
    let t = Instant::now();
    tokio::select! {
        r = dwfsd.handover(m.id, false) => { r.context("making its workspace Portable")?; }
        () = called_off(cancel) => bail!("called off"),
    }
    tracing::info!(machine = %m.id, ms = t.elapsed().as_millis() as u64, "workspace Portable");

    let api = m.api_client();
    let info = api.info().await?;
    let rootfs = info
        .config
        .and_then(|c| c.disks)
        .and_then(|d| d.into_iter().find(|d| d.readonly))
        .and_then(|d| d.path)
        .map(|p| std::fs::canonicalize(&p).unwrap_or(p));
    let port = mgr.settings().net.as_ref().and_then(|n| m.port(n));
    let hello = Hello {
        attempt: out.attempt,
        spec: record.spec.clone(),
        slot: record.slot,
        tap: record.tap(),
        ip: port.map(|p| p.ip.to_string()),
        disk_bytes: std::fs::metadata(m.disk())?.len(),
        dir: m.dir().to_owned(),
        rootfs,
        egress_ca: record.egress_ca.clone(),
        egress_trusted: record.egress_trusted,
    };
    let dialed = tokio::select! {
        s = dialer.dial(out, m.id, &hello) => s?,
        () = called_off(cancel) => bail!("called off"),
    };
    let local = dialed.local_state;
    let (rd, mut wr) = tokio::io::split(dialed.stream);

    // 1. The disk, while it runs.
    let t = Instant::now();
    let (disk, n, bytes) = tokio::select! {
        r = send_disk(DiskScan::new(m.disk()), &mut wr) => r?,
        () = called_off(cancel) => bail!("called off"),
    };
    tracing::info!(machine = %m.id, chunks = n, mib = bytes >> 20, ms = t.elapsed().as_millis() as u64, "disk copied");
    if local {
        let t = Instant::now();
        let (n, bytes) = tokio::select! {
            r = send_local(&dwfsd, m.id, false, &mut wr) => r?,
            () = called_off(cancel) => bail!("called off"),
        };
        tracing::info!(machine = %m.id, chunks = n, mib = bytes >> 20, ms = t.elapsed().as_millis() as u64, "local state copied");
    }
    write_frame(&mut wr, &Frame::Ctl(Ctl::Precopied)).await?;

    // 2. Cloud Hypervisor's migration, through here.
    let sock = m.dir().join(OUT_SOCKET);
    let _ = std::fs::remove_file(&sock);
    let listener = tokio::net::UnixListener::bind(&sock)?;
    if let Some(user) = &mgr.settings().vm_user {
        let (uid, gid) = crate::vm::user_ids(user)?;
        std::os::unix::fs::chown(&sock, Some(uid), Some(gid))?;
    }
    api.send_migration(&SendMigration {
        destination_url: format!("unix:{}", sock.display()),
        // The disk and the workspace take some of the pause too.
        downtime_ms: (out.max_pause_ms / 3).clamp(50, 300),
        timeout_s: 300,
    })
    .await?;
    let (ch, _) = tokio::time::timeout(Duration::from_secs(30), listener.accept())
        .await
        .context("cloud-hypervisor didn't start sending")??;
    let (ch_rd, ch_wr) = ch.into_split();
    let (answers_tx, answers) = mpsc::unbounded_channel();
    let (ctl_tx, ctl) = mpsc::unbounded_channel();
    let back = tokio::spawn(back(rd, ch_wr, answers_tx, ctl_tx));
    let mut s = Source {
        mgr,
        m,
        out,
        dwfsd,
        local,
        disk: Some(disk),
        wr,
        answers,
        ctl,
    };
    let sent = s.forward(ch_rd, cancel, handed_over).await;
    back.abort();
    sent
}

/// The target's frames: Cloud Hypervisor's answers to it go to the source's
/// Cloud Hypervisor (their statuses to `answers`), the rest to `ctl`.
async fn back<R: AsyncRead + Unpin>(
    mut rd: R,
    mut ch: tokio::net::unix::OwnedWriteHalf,
    answers: mpsc::UnboundedSender<u16>,
    ctl: mpsc::UnboundedSender<Ctl>,
) -> anyhow::Result<()> {
    let mut pending: Vec<u8> = Vec::new();
    while let Some(f) = read_frame(&mut rd).await? {
        match f {
            Frame::Ch(b) => {
                ch.write_all(&b).await?;
                pending.extend_from_slice(&b);
                while pending.len() >= 16 {
                    let len = u64::from_le_bytes(pending[8..16].try_into().expect("8 bytes"));
                    let whole = 16 + len as usize;
                    if pending.len() < whole {
                        break;
                    }
                    let _ = answers.send(u16::from_le_bytes([pending[0], pending[1]]));
                    pending.drain(..whole);
                }
            }
            Frame::Ctl(c) => {
                let _ = ctl.send(c);
            }
            Frame::Disk { .. } | Frame::Hole { .. } | Frame::Local(_) => {}
        }
    }
    Ok(())
}

struct Source<'a, W> {
    mgr: &'a Arc<Manager>,
    m: &'a Arc<Machine>,
    out: &'a MigrateOut,
    dwfsd: crate::dwfsd::Dwfsd,
    /// The target takes the local state.
    local: bool,
    disk: Option<DiskScan>,
    wr: W,
    answers: mpsc::UnboundedReceiver<u16>,
    ctl: mpsc::UnboundedReceiver<Ctl>,
}

impl<W: AsyncWrite + Unpin> Source<'_, W> {
    /// Pass the source's requests on, one at a time, until `Complete` is
    /// answered; hold the VM's state back for the switch-over.
    async fn forward(
        &mut self,
        mut ch: tokio::net::unix::OwnedReadHalf,
        cancel: &mut watch::Receiver<bool>,
        handed_over: &mut bool,
    ) -> anyhow::Result<Sent> {
        let mut requests = 0usize;
        let mut last_memory: Option<Instant> = None;
        let mut paused: Option<Instant> = None;
        let mut buf = vec![0u8; FRAME];
        loop {
            let mut hdr = [0u8; 16];
            tokio::select! {
                r = ch.read_exact(&mut hdr) => {
                    r.context("cloud-hypervisor ended the migration (its log says why)")?;
                }
                () = called_off(cancel), if !*handed_over => bail!("called off"),
            }
            requests += 1;
            let command = u16::from_le_bytes([hdr[0], hdr[1]]);
            let len = u64::from_le_bytes(hdr[8..16].try_into().expect("8 bytes")) as usize;
            match command {
                cmd::MEMORY => {
                    last_memory = Some(Instant::now());
                    let mut table = vec![0; len];
                    ch.read_exact(&mut table).await?;
                    let total: u64 = table
                        .as_chunks::<16>()
                        .0
                        .iter()
                        .map(|r| u64::from_le_bytes(r[8..16].try_into().expect("8 bytes")))
                        .sum();
                    write_raw(&mut self.wr, CH, &[&hdr, &table]).await?;
                    let mut left = total;
                    while left > 0 {
                        let n = (left as usize).min(FRAME);
                        ch.read_exact(&mut buf[..n]).await?;
                        write_raw(&mut self.wr, CH, &[&buf[..n]]).await?;
                        left -= n as u64;
                    }
                }
                cmd::STATE => {
                    let mut state = vec![0; len];
                    ch.read_exact(&mut state).await?;
                    let since = last_memory.unwrap_or_else(Instant::now);
                    paused = Some(since);
                    self.switch_over(since, handed_over).await?;
                    write_raw(&mut self.wr, CH, &[&hdr, &state]).await?;
                    self.wr.flush().await?;
                }
                cmd::COMPLETE | cmd::COMPLETE_PAUSED => {
                    write_raw(&mut self.wr, CH, &[&hdr]).await?;
                    self.wr.flush().await?;
                    // One answer to each request; the last, to this one, once
                    // the VM runs there.
                    let mut status = 0;
                    for _ in 0..requests {
                        status = tokio::time::timeout(Duration::from_secs(60), self.answers.recv())
                            .await
                            .context("the target didn't complete it")?
                            .context("the target went away")?;
                    }
                    anyhow::ensure!(status == cmd::OK, "the target couldn't resume it");
                    let pause_ms = paused.map_or(0, |p| p.elapsed().as_millis() as u64);
                    let done = Frame::Ctl(Ctl::Done { pause_ms });
                    if write_frame(&mut self.wr, &done).await.is_ok() {
                        let _ = self.wr.shutdown().await;
                    }
                    return Ok(Sent { pause_ms });
                }
                _ => {
                    let mut payload = vec![0; len];
                    ch.read_exact(&mut payload).await?;
                    write_raw(&mut self.wr, CH, &[&hdr, &payload]).await?;
                    self.wr.flush().await?;
                }
            }
        }
    }

    /// In the pause, before the VM's state: the disk's last changes, then
    /// the workspace.
    async fn switch_over(&mut self, since: Instant, handed_over: &mut bool) -> anyhow::Result<()> {
        let m = self.m;
        let t = Instant::now();
        let disk = self.disk.take().expect("scanned once before");
        let (disk, n, bytes) = send_disk(disk, &mut self.wr).await?;
        self.disk = Some(disk);
        let disk_ms = t.elapsed().as_millis() as u64;
        let budget = Duration::from_millis(self.out.max_pause_ms);
        if since.elapsed() > budget {
            bail!(
                "the pause would pass max_pause ({} ms) before the workspace went: {} ms so far, {disk_ms} ms of it copying the disk's last {n} changes ({} KiB)",
                self.out.max_pause_ms,
                since.elapsed().as_millis(),
                bytes >> 10
            );
        }
        let t = Instant::now();
        let handed = self
            .dwfsd
            .handover(m.id, true)
            .await
            .context("handing the workspace over")?;
        *handed_over = true;
        let seal_ms = t.elapsed().as_millis() as u64;
        let t_local = Instant::now();
        if self.local {
            // Without it the target starts from the head, as before.
            if let Err(e) = send_local(&self.dwfsd, m.id, true, &mut self.wr).await {
                tracing::warn!(machine = %m.id, error = format!("{e:#}"), "the rest of its local state didn't go");
            }
        }
        let local_ms = t_local.elapsed().as_millis() as u64;
        write_frame(
            &mut self.wr,
            &Frame::Ctl(Ctl::Handover { head: handed.head }),
        )
        .await?;
        let reply = tokio::time::timeout(HANDOVER, self.ctl.recv())
            .await
            .context("the target didn't take the workspace in time")?;
        match reply {
            Some(Ctl::Ready) => {}
            Some(Ctl::Error { message }) => {
                bail!("the target couldn't take the workspace: {message}")
            }
            other => bail!("the target didn't take the workspace ({other:?})"),
        }
        tracing::info!(
            machine = %m.id,
            disk_ms,
            disk_changes = n,
            seal_ms,
            local_ms,
            take_ms = t.elapsed().as_millis() as u64 - seal_ms - local_ms,
            so_far_ms = since.elapsed().as_millis() as u64,
            "switched over"
        );
        let _ = self.mgr;
        Ok(())
    }
}

/// The machine's local state from its `dwfsd`, chunk by chunk, to the
/// target: from the start, or with `rest` what's left once it's handed
/// over. How many chunks and bytes.
async fn send_local<W: AsyncWrite + Unpin>(
    dwfsd: &crate::dwfsd::Dwfsd,
    machine: Uuid,
    rest: bool,
    wr: &mut W,
) -> anyhow::Result<(usize, u64)> {
    let (mut n, mut bytes) = (0, 0);
    loop {
        let chunk = dwfsd
            .local_state(machine, !rest && n == 0, rest)
            .await
            .context("its local state")?;
        if chunk.is_empty() {
            return Ok((n, bytes));
        }
        write_raw(wr, LOCAL, &[&chunk]).await?;
        n += 1;
        bytes += chunk.len() as u64;
    }
}

// ---- The target ----

/// `anastro/migrate/1`'s router.
pub fn router(manager: Arc<Manager>) -> Router {
    Router::new()
        .route("/v1/migrations/{id}", post(accept))
        .with_state(manager)
}

fn problem(status: StatusCode, detail: String) -> Response {
    let body = serde_json::json!({
        "type": "about:blank",
        "title": status.canonical_reason().unwrap_or(""),
        "status": status.as_u16(),
        "detail": detail,
    });
    (
        status,
        [(header::CONTENT_TYPE, "application/problem+json")],
        body.to_string(),
    )
        .into_response()
}

async fn accept(
    State(manager): State<Arc<Manager>>,
    Path(id): Path<Uuid>,
    mut req: Request,
) -> Response {
    let Some(peer) = req.extensions().get::<Peer>().copied() else {
        return problem(StatusCode::FORBIDDEN, "no peer".into());
    };
    if req.headers().get(header::UPGRADE).is_none() {
        return problem(StatusCode::BAD_REQUEST, "a live move needs Upgrade".into());
    }
    let upgrade = hyper::upgrade::on(&mut req);
    let hello: Hello = match req.into_body().collect().await {
        Ok(b) => match serde_json::from_slice(&b.to_bytes()) {
            Ok(h) => h,
            Err(e) => return problem(StatusCode::BAD_REQUEST, format!("hello: {e}")),
        },
        Err(e) => return problem(StatusCode::BAD_REQUEST, format!("hello: {e}")),
    };
    let incoming = match prepare(&manager, &peer.0.to_string(), id, hello).await {
        Ok(i) => i,
        Err((status, detail)) => return problem(status, detail),
    };
    tokio::spawn(async move {
        match upgrade.await {
            Ok(io) => incoming.run(TokioIo::new(io)).await,
            Err(e) => incoming.fail(anyhow::anyhow!("upgrading: {e}")).await,
        }
    });
    Response::builder()
        .status(StatusCode::SWITCHING_PROTOCOLS)
        .header(header::CONNECTION, "upgrade")
        .header(header::UPGRADE, UPGRADE)
        .header(LOCAL_STATE, "1")
        .body(Body::empty())
        .expect("response")
}

/// A machine ready to be taken in: its directory, tap and empty disk, and a
/// `cloud-hypervisor` listening on [`IN_SOCKET`].
pub struct Incoming {
    mgr: Arc<Manager>,
    m: Arc<Machine>,
    attempt: Uuid,
    receive: tokio::task::JoinHandle<anyhow::Result<()>>,
    _op: OwnedMutexGuard<()>,
}

/// Get ready for the move `from` asks for.
pub async fn prepare(
    mgr: &Arc<Manager>,
    from: &str,
    id: Uuid,
    hello: Hello,
) -> Result<Incoming, (StatusCode, String)> {
    // The source may hear of the move a heartbeat before this host does.
    let expected = |m: &Machine| {
        m.record()
            .incoming
            .is_some_and(|i| i.attempt == hello.attempt && i.from == from)
    };
    let deadline = Instant::now() + EXPECT;
    let m = loop {
        match mgr.get(id) {
            Some(m) if expected(&m) => break m,
            found if Instant::now() > deadline => {
                return Err(match found {
                    None => (
                        StatusCode::NOT_FOUND,
                        format!("no move of {id} to this host"),
                    ),
                    Some(_) => (
                        StatusCode::FORBIDDEN,
                        format!("this host expects no such move of {id} from {from}"),
                    ),
                });
            }
            _ => tokio::time::sleep(Duration::from_millis(250)).await,
        }
    };
    let op = m.op().lock_owned().await;
    if !expected(&m) {
        return Err((
            StatusCode::CONFLICT,
            format!("the move of {id} here was called off"),
        ));
    }
    let conflict = |d: String| (StatusCode::CONFLICT, d);
    if hello.dir.as_path() != m.dir() {
        return Err(conflict(format!(
            "its directory would be {} here, not {}",
            m.dir().display(),
            hello.dir.display()
        )));
    }
    let guest = mgr
        .guest_image(&hello.spec)
        .await
        .map_err(|e| conflict(format!("{e:#}")))?;
    if let Some(rootfs) = &hello.rootfs {
        let here = std::fs::canonicalize(&guest.rootfs).unwrap_or(guest.rootfs.clone());
        if &here != rootfs {
            return Err(conflict(format!(
                "its guest image differs here ({} rather than {})",
                here.display(),
                rootfs.display()
            )));
        }
    }
    if let Some(net) = &mgr.settings().net {
        let ip = net.cidr.nth(hello.slot + 1).map(|ip| ip.to_string());
        if ip != hello.ip {
            return Err(conflict(format!(
                "its address would be {} here, not {}",
                ip.as_deref().unwrap_or("none"),
                hello.ip.as_deref().unwrap_or("none")
            )));
        }
        let taken = mgr.machines().into_iter().any(|o| {
            o.id != id && {
                let or = o.record();
                or.moved_out.is_none() && (or.slot == hello.slot || or.tap() == hello.tap)
            }
        });
        if taken {
            return Err(conflict(format!(
                "another machine here has its address or tap ({})",
                hello.tap
            )));
        }
    }
    let ready = async {
        m.update(|r| {
            r.slot = hello.slot;
            r.tap = Some(hello.tap.clone());
            r.booted = None;
            r.session = None;
            r.egress_ca = hello.egress_ca.clone();
            r.egress_trusted = hello.egress_trusted;
        })?;
        let owner = mgr.prepare_dir(&m)?;
        let disk = m.disk();
        let file = File::create(&disk)?;
        file.set_len(hello.disk_bytes)?;
        if let Some((uid, gid)) = owner {
            std::os::unix::fs::chown(&disk, Some(uid), Some(gid))?;
        }
        mgr.plug(&m).await?;
        let api = mgr.start_vmm(&m).await?;
        let sock = m.dir().join(IN_SOCKET);
        let url = format!("unix:{}", sock.display());
        let receive = tokio::spawn(async move { api.receive_migration(&url).await });
        for _ in 0..200 {
            if sock.exists() || receive.is_finished() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        if receive.is_finished() {
            receive.await??;
            bail!("cloud-hypervisor stopped receiving");
        }
        anyhow::ensure!(sock.exists(), "cloud-hypervisor isn't receiving");
        Ok(receive)
    }
    .await;
    match ready {
        Ok(receive) => {
            tracing::info!(machine = %id, from, attempt = %hello.attempt, "ready for a live move");
            Ok(Incoming {
                mgr: mgr.clone(),
                m,
                attempt: hello.attempt,
                receive,
                _op: op,
            })
        }
        Err(e) => {
            mgr.release(&m).await;
            Err((StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}")))
        }
    }
}

impl Incoming {
    /// Take it in over `io`, and say how it went.
    pub async fn run(mut self, io: impl Io) {
        match self.take(io).await {
            Ok(pause_ms) => {
                let m = &self.m;
                if let Err(e) = self.mgr.guest_answers(m, Duration::from_secs(30)).await {
                    tracing::warn!(machine = %m.id, error = format!("{e:#}"), "the moved machine's guest agent doesn't answer yet");
                }
                if let Err(e) = m.update(|r| {
                    r.incoming = None;
                    r.booted = Some(r.spec.clone());
                }) {
                    tracing::error!(machine = %m.id, error = format!("{e:#}"), "saving the machine's record");
                }
                m.set_running(m.record().generation);
                m.report(self.attempt, MigrationOutcome::Done { pause_ms });
                tracing::info!(machine = %m.id, attempt = %self.attempt, "live-moved here");
            }
            Err(e) => self.fail(e).await,
        }
    }

    async fn fail(self, e: anyhow::Error) {
        let m = &self.m;
        tracing::warn!(machine = %m.id, attempt = %self.attempt, error = format!("{e:#}"), "a live move here failed");
        self.receive.abort();
        self.mgr.stop(m).await;
        m.report(
            self.attempt,
            MigrationOutcome::Failed {
                error: format!("on the target: {e:#}"),
                restarted: false,
            },
        );
    }

    async fn take(&mut self, io: impl Io) -> anyhow::Result<Option<u64>> {
        let m = self.m.clone();
        let (mut rd, wr) = tokio::io::split(io);
        let wr = Arc::new(tokio::sync::Mutex::new(wr));
        let sock = m.dir().join(IN_SOCKET);
        let ch = UnixStream::connect(&sock)
            .await
            .context("connecting to cloud-hypervisor")?;
        let (mut ch_rd, mut ch_wr) = ch.into_split();
        let up = {
            let wr = wr.clone();
            tokio::spawn(async move {
                let mut buf = vec![0u8; 64 << 10];
                loop {
                    let n = ch_rd.read(&mut buf).await?;
                    if n == 0 {
                        return Ok::<_, io::Error>(());
                    }
                    let mut w = wr.lock().await;
                    write_raw(&mut *w, CH, &[&buf[..n]]).await?;
                    w.flush().await?;
                }
            })
        };
        let disk = Arc::new(File::options().write(true).open(m.disk())?);
        // Frames come off the stream in a task of their own: a read cut
        // short when Cloud Hypervisor finishes would lose the frame it was
        // halfway through (the source's last word, the pause).
        let (frames_tx, mut frames) = mpsc::channel::<io::Result<Frame>>(16);
        let reader = tokio::spawn(async move {
            loop {
                let f = read_frame(&mut rd).await.transpose();
                let end = !matches!(f, Some(Ok(_)));
                if let Some(f) = f
                    && frames_tx.send(f).await.is_err()
                {
                    return;
                }
                if end {
                    return;
                }
            }
        });
        let mut pause_ms = None;
        // Whether the source's local state is staged here, if it sent any.
        let mut staged: Option<bool> = None;
        let result = loop {
            tokio::select! {
                r = &mut self.receive => break r.context("receiving")?,
                f = frames.recv() => match f.transpose().context("reading from the source")? {
                    // Done: its Cloud Hypervisor has the answer to `Complete`,
                    // and this one is about to answer the API.
                    None if pause_ms.is_some() => break (&mut self.receive).await.context("receiving")?,
                    None => bail!("the source went away"),
                    Some(Frame::Ctl(Ctl::Done { pause_ms: p })) => pause_ms = Some(p),
                    Some(Frame::Ch(b)) => ch_wr.write_all(&b).await?,
                    Some(Frame::Disk { offset, data }) => {
                        let disk = disk.clone();
                        tokio::task::spawn_blocking(move || apply(&disk, Change::Data { offset, data })).await??;
                    }
                    Some(Frame::Hole { offset, len }) => {
                        let disk = disk.clone();
                        tokio::task::spawn_blocking(move || apply(&disk, Change::Hole { offset, len })).await??;
                    }
                    Some(Frame::Local(b)) if staged != Some(false) => {
                        staged = Some(match self.stage_local(b).await {
                            Ok(_) => true,
                            Err(e) => {
                                tracing::warn!(machine = %m.id, error = format!("{e:#}"), "staging its local state; it starts from the head");
                                false
                            }
                        });
                    }
                    Some(Frame::Local(_)) => {}
                    Some(Frame::Ctl(Ctl::Handover { head })) => {
                        let t = Instant::now();
                        let reply = match self.take_workspace(staged == Some(true)).await {
                            Ok(()) => Ctl::Ready,
                            Err(e) => Ctl::Error { message: format!("{e:#}") },
                        };
                        tracing::info!(machine = %m.id, ?head, ok = reply == Ctl::Ready, ms = t.elapsed().as_millis() as u64, "took the workspace");
                        write_frame(&mut *wr.lock().await, &Frame::Ctl(reply)).await?;
                    }
                    Some(Frame::Ctl(_)) => {}
                }
            }
        };
        // Its last answers reach the source before the stream ends, and the
        // source says how long the pause was.
        let _ = tokio::time::timeout(Duration::from_secs(5), up).await;
        if result.is_ok() && pause_ms.is_none() {
            let _ = tokio::time::timeout(Duration::from_secs(5), async {
                while let Some(Ok(f)) = frames.recv().await {
                    if let Frame::Ctl(Ctl::Done { pause_ms: p }) = f {
                        pause_ms = Some(p);
                        break;
                    }
                }
            })
            .await;
        }
        reader.abort();
        let _ = wr.lock().await.shutdown().await;
        result
            .map(|()| pause_ms)
            .context("cloud-hypervisor didn't take it")
    }

    /// A chunk of the workspace's local state, to this host's `dwfsd`.
    async fn stage_local(&self, chunk: Vec<u8>) -> anyhow::Result<bool> {
        let m = &self.m;
        let branch = m
            .record()
            .spec
            .workspace
            .context("local state for a machine with no workspace")?
            .branch;
        let dwfsd = self
            .mgr
            .machine_dwfsd(m.id)
            .context("this host runs no dwfsd")?;
        Ok(dwfsd.stage_local(branch, chunk.into()).await?)
    }

    /// The workspace, mounted at the same path (with the local state the
    /// source sent, if `staged`), and `virtiofsd` on it.
    async fn take_workspace(&self, staged: bool) -> anyhow::Result<()> {
        let (mgr, m) = (&self.mgr, &self.m);
        let record = m.record();
        let workspace = mgr.workspace_path(m);
        if record.spec.workspace.is_none() {
            std::fs::create_dir_all(&workspace)?;
        }
        let session = mgr.mount(m, &record, &workspace, staged).await?;
        m.update(|r| r.session = session)?;
        mgr.start_virtiofsd(m, &workspace).await
    }
}

#[cfg(test)]
mod tests {
    use anastro_agent_proto::{
        DesiredState, MigrateIn, MigrationReport, ObservedState, WorkspaceSpec,
    };

    use super::*;
    use crate::dwfsd::Dwfsd;
    use crate::vm::fake::Vmm;
    use crate::vm::tests::{desired, open_imaged, spec, until};

    /// Straight to another manager in the same process, as if over iroh
    /// from `from`. Both hosts' directories differ here, unlike on real
    /// hosts, so the ask names the target's.
    struct Local {
        target: Arc<Manager>,
        from: String,
        /// The target is new enough to take the local state.
        local_state: bool,
    }

    impl Dial for Local {
        fn dial<'a>(
            &'a self,
            _: &'a MigrateOut,
            machine: Uuid,
            hello: &'a Hello,
        ) -> BoxFuture<'a, anyhow::Result<Dialed>> {
            Box::pin(async move {
                let mut hello = hello.clone();
                hello.dir = self
                    .target
                    .settings()
                    .vm_dir
                    .join("machines")
                    .join(machine.to_string());
                let incoming = prepare(&self.target, &self.from, machine, hello)
                    .await
                    .map_err(|(s, d)| anyhow::anyhow!("{s}: {d}"))?;
                let (a, b) = tokio::io::duplex(1 << 20);
                tokio::spawn(incoming.run(b));
                Ok(Dialed {
                    stream: Box::new(a),
                    local_state: self.local_state,
                })
            })
        }
    }

    struct Host {
        manager: Arc<Manager>,
        vmm: Arc<Vmm>,
        dwfsd: Arc<crate::dwfsd::fake::Fake>,
    }

    async fn host(dir: &std::path::Path, image: &std::path::Path) -> Host {
        let vmm = Arc::new(Vmm::default());
        std::fs::create_dir_all(dir).unwrap();
        let socket = dir.join("dwfsd.sock");
        let dwfsd = crate::dwfsd::fake::serve(&socket);
        let manager = open_imaged(dir, image, &vmm, Some(Dwfsd::new(&socket)), None).await;
        Host {
            manager,
            vmm,
            dwfsd,
        }
    }

    fn report(seen: &[anastro_agent_proto::ObservedMachine]) -> Option<MigrationReport> {
        seen.first().and_then(|m| m.migration.clone())
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_live_move_carries_the_running_machine_over() {
        live_move(true).await;
    }

    /// A target from before local state moved: it starts from the head.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_live_move_to_an_older_target_sends_no_local_state() {
        live_move(false).await;
    }

    async fn live_move(local_state: bool) {
        let dir = tempfile::tempdir_in("/tmp").unwrap();
        let image = dir.path().join("image");
        let a = host(&dir.path().join("a"), &image).await;
        let b = host(&dir.path().join("b"), &image).await;
        a.manager.set_dialer(Arc::new(Local {
            target: b.manager.clone(),
            from: "host-a".into(),
            local_state,
        }));
        let id = Uuid::new_v4();
        let mut with_ws = spec("box");
        with_ws.workspace = Some(WorkspaceSpec {
            org: Uuid::new_v4(),
            workspace: Uuid::new_v4(),
            branch: Uuid::new_v4(),
        });
        with_ws.slot = Some(7);
        let run = desired(id, 1, DesiredState::Running, with_ws.clone());
        until(&a.manager, std::slice::from_ref(&run), |s| {
            s[0].state == ObservedState::Running
        })
        .await;
        let source = a.manager.get(id).unwrap();
        // What the guest wrote to its own disk.
        let disk = std::fs::OpenOptions::new()
            .write(true)
            .open(source.disk())
            .unwrap();
        disk.write_all_at(b"the guest's own files", 4096).unwrap();

        // The target expects it; the source is told to send it.
        let attempt = Uuid::now_v7();
        let incoming = anastro_agent_proto::DesiredMachine {
            incoming: Some(MigrateIn {
                attempt,
                from: "host-a".into(),
            }),
            ..run.clone()
        };
        // The target hears of it a little after the source.
        tokio::spawn({
            let (b, incoming) = (b.manager.clone(), incoming.clone());
            async move {
                tokio::time::sleep(Duration::from_millis(200)).await;
                b.converge(vec![incoming]);
            }
        });
        let out = anastro_agent_proto::DesiredMachine {
            migrate: Some(MigrateOut {
                attempt,
                to: "host-b".into(),
                addrs: vec![],
                max_pause_ms: 5000,
            }),
            ..run.clone()
        };
        let seen = until(&a.manager, std::slice::from_ref(&out), |s| {
            report(s).is_some()
        })
        .await;
        let r = report(&seen).unwrap();
        assert!(
            matches!(r.outcome, MigrationOutcome::Done { pause_ms: Some(_) }),
            "{r:?}"
        );
        assert_eq!(r.attempt, attempt);
        assert_eq!(
            seen[0].state,
            ObservedState::Stopped,
            "it runs elsewhere now"
        );
        let vm = format!("anastro-vm-{id}");
        assert!(!a.vmm.running(&vm), "the source's VMM is gone");
        assert!(!a.vmm.running(&format!("anastro-vfs-{id}")));
        let branch = with_ws.workspace.as_ref().unwrap().branch;
        let local_calls = |calls: &[&str]| -> Vec<String> {
            calls
                .iter()
                .filter(|_| local_state)
                .map(|c| c.to_string())
                .collect()
        };
        let expected: Vec<String> = [format!("mount {branch}"), "handover release=false".into()]
            .into_iter()
            .chain(local_calls(&[
                "local-state restart=true rest=false",
                "local-state restart=false rest=false",
            ]))
            .chain(["handover release=true".into()])
            .chain(local_calls(&[
                "local-state restart=false rest=true",
                "local-state restart=false rest=true",
            ]))
            .chain(["unmount checkpoint=true".into()])
            .collect();
        assert_eq!(a.dwfsd.calls(), expected);

        // The target runs it, never booted: the same VM, its memory and disk.
        let seen = until(&b.manager, std::slice::from_ref(&incoming), |s| {
            s[0].state == ObservedState::Running
        })
        .await;
        let r = report(&seen).unwrap();
        assert_eq!(r.attempt, attempt);
        assert!(
            matches!(r.outcome, MigrationOutcome::Done { pause_ms: Some(_) }),
            "the target knows the pause too: {r:?}"
        );
        assert_eq!(b.vmm.creates(&vm), 0);
        let target_vm = b.vmm.vms.lock().unwrap()[&vm].clone();
        assert_eq!(target_vm.lock().unwrap().memory, b"guest memory");
        assert_eq!(target_vm.lock().unwrap().state, "Running");
        let moved = b.manager.get(id).unwrap();
        let mut buf = vec![0; 21];
        std::fs::File::open(moved.disk())
            .unwrap()
            .read_exact_at(&mut buf, 4096)
            .unwrap();
        assert_eq!(buf, b"the guest's own files");
        assert_eq!(
            std::fs::metadata(moved.disk()).unwrap().len(),
            std::fs::metadata(source.disk()).unwrap().len()
        );
        let expected: Vec<String> = local_calls(&["stage before", "stage rest"])
            .into_iter()
            .chain([format!(
                "mount {branch}{}",
                if local_state { " staged" } else { "" }
            )])
            .collect();
        assert_eq!(b.dwfsd.calls(), expected);
        assert!(
            b.vmm.running(&format!("anastro-vfs-{id}")),
            "virtiofsd shares it there"
        );
        let r = moved.record();
        assert_eq!((r.slot, r.incoming.is_none()), (7, true));
        crate::guest::ping(&moved.vsock()).await.unwrap();

        // Once the control plane has it there: the source drops its copy,
        // the target keeps it running.
        until(&a.manager, &[], |s| s.is_empty()).await;
        assert!(!source.dir().exists());
        let run2 = desired(id, 2, DesiredState::Running, with_ws);
        until(&b.manager, std::slice::from_ref(&run2), |s| {
            s[0].generation == 2 && s[0].state == ObservedState::Running
        })
        .await;
        assert_eq!(b.vmm.creates(&vm), 0, "never restarted");
    }

    /// A request to a host's `anastro/host/1`, as `apid` makes it.
    async fn ask(
        manager: &Arc<Manager>,
        req: hyper::Request<http_body_util::Full<bytes::Bytes>>,
    ) -> hyper::Response<anastro_iroh_transport::Incoming> {
        let (client, server) = tokio::io::duplex(1 << 16);
        tokio::spawn(anastro_iroh_transport::serve_http(
            server,
            Peer(anastro_iroh_transport::SecretKey::generate().public()),
            crate::host_api::router(manager.clone()),
        ));
        anastro_iroh_transport::send_over(client, req)
            .await
            .unwrap()
    }

    /// An exec's events until its stream ends.
    async fn events(
        resp: hyper::Response<anastro_iroh_transport::Incoming>,
    ) -> Vec<anastro_agent_proto::ExecEvent> {
        assert_eq!(resp.status(), StatusCode::OK);
        let body = resp.into_body().collect().await.unwrap().to_bytes();
        String::from_utf8(body.to_vec())
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect()
    }

    fn terminal_req(path: &str) -> hyper::Request<http_body_util::Full<bytes::Bytes>> {
        let mut req = build(Method::GET, path, None).unwrap();
        req.headers_mut()
            .insert(header::CONNECTION, "upgrade".parse().unwrap());
        req.headers_mut()
            .insert(header::UPGRADE, "anastro-terminal".parse().unwrap());
        req
    }

    /// Terminal frames until `want` is in their data, or a `moved` frame.
    async fn frames_until(
        io: &mut anastro_iroh_transport::Upgraded,
        want: &str,
    ) -> (String, Option<u64>) {
        use anastro_agent_proto::terminal::{Decoder, Frame};
        let mut d = Decoder::default();
        let mut text = String::new();
        let mut buf = [0u8; 4096];
        loop {
            while let Some(f) = d.next_frame().unwrap() {
                match f {
                    Frame::Data(b) => text.push_str(&String::from_utf8_lossy(&b)),
                    Frame::Moved(offset) => return (text, Some(offset)),
                }
            }
            if !want.is_empty() && text.contains(want) {
                return (text, None);
            }
            let n = tokio::time::timeout(Duration::from_secs(10), io.read(&mut buf))
                .await
                .expect("terminal output in time")
                .unwrap();
            assert!(n > 0, "the terminal closed: {text:?}");
            d.push(&buf[..n]);
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_command_and_a_terminal_go_on_across_a_live_move() {
        use anastro_agent_proto::{ExecAttach, ExecEvent, ExecRequest};
        let dir = tempfile::tempdir_in("/tmp").unwrap();
        let image = dir.path().join("image");
        let a = host(&dir.path().join("a"), &image).await;
        let b = host(&dir.path().join("b"), &image).await;
        a.manager.set_dialer(Arc::new(Local {
            target: b.manager.clone(),
            from: "host-a".into(),
            local_state: true,
        }));
        let id = Uuid::new_v4();
        let mut with_ws = spec("box");
        with_ws.workspace = Some(WorkspaceSpec {
            org: Uuid::new_v4(),
            workspace: Uuid::new_v4(),
            branch: Uuid::new_v4(),
        });
        let run = desired(id, 1, DesiredState::Running, with_ws);
        until(&a.manager, std::slice::from_ref(&run), |s| {
            s[0].state == ObservedState::Running
        })
        .await;

        // A command counting on, and a terminal, both through host A.
        let exec = ExecRequest {
            command: "count 150 20".into(),
            env: Default::default(),
            cwd: None,
            timeout_secs: None,
            session: Some("run-1".into()),
        };
        let path = format!("/v1/machines/{id}/exec");
        let req = build(
            Method::POST,
            &path,
            Some(serde_json::to_vec(&exec).unwrap()),
        )
        .unwrap();
        let first = tokio::spawn(events(ask(&a.manager, req).await));
        let resp = ask(
            &a.manager,
            terminal_req(&format!("/v1/machines/{id}/terminal?session=term-1")),
        )
        .await;
        assert_eq!(
            resp.headers()[anastro_agent_proto::terminal::FRAMES],
            "1",
            "framed, as asked"
        );
        let mut term = upgraded(resp).await.unwrap();
        term.write_all(b"echo hi\r").await.unwrap();
        let (seen, _) = frames_until(&mut term, "ECHO HI\r").await;
        assert!(seen.starts_with("FROM_SPEC=1\n"), "{seen:?}");
        tokio::time::sleep(Duration::from_millis(200)).await;

        // Live-moved to B.
        let attempt = Uuid::now_v7();
        let incoming = anastro_agent_proto::DesiredMachine {
            incoming: Some(MigrateIn {
                attempt,
                from: "host-a".into(),
            }),
            ..run.clone()
        };
        b.manager.converge(vec![incoming.clone()]);
        let out = anastro_agent_proto::DesiredMachine {
            migrate: Some(MigrateOut {
                attempt,
                to: "host-b".into(),
                addrs: vec![],
                max_pause_ms: 5000,
            }),
            ..run.clone()
        };
        until(&a.manager, std::slice::from_ref(&out), |s| {
            report(s).is_some()
        })
        .await;

        // A's streams end saying so, with how far they got.
        let before = first.await.unwrap();
        let Some(ExecEvent::Moved { stdout, stderr }) = before.last().cloned() else {
            panic!("the exec's stream ends with moved: {before:?}");
        };
        let mut text: String = before
            .iter()
            .filter_map(|e| match e {
                ExecEvent::Stdout { data } => Some(data.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(text.len() as u64, stdout);
        assert_eq!(stderr, 0);
        let (_, moved) = frames_until(&mut term, "").await;
        let offset = moved.expect("the terminal's stream ends with moved");
        assert_eq!(offset, seen.len() as u64);

        // B goes on from there: the command wasn't run again.
        until(&b.manager, std::slice::from_ref(&incoming), |s| {
            s[0].state == ObservedState::Running
        })
        .await;
        let path = format!("/v1/machines/{id}/exec/run-1/attach");
        let from = serde_json::to_vec(&ExecAttach { stdout, stderr }).unwrap();
        let after =
            events(ask(&b.manager, build(Method::POST, &path, Some(from)).unwrap()).await).await;
        for e in &after {
            match e {
                ExecEvent::Stdout { data } => text.push_str(data),
                ExecEvent::Exit { code, .. } => assert_eq!(*code, Some(0)),
                other => panic!("{other:?}"),
            }
        }
        assert!(matches!(after.last(), Some(ExecEvent::Exit { .. })));
        let want: String = (1..=150).map(|i| format!("{i}\n")).collect();
        assert_eq!(text, want, "nothing lost, nothing twice");

        let resp = ask(
            &b.manager,
            terminal_req(&format!(
                "/v1/machines/{id}/terminal?session=term-1&offset={offset}"
            )),
        )
        .await;
        let mut term = upgraded(resp).await.unwrap();
        term.write_all(b"there\r").await.unwrap();
        let (after, moved) = frames_until(&mut term, "THERE\r").await;
        assert_eq!((after.as_str(), moved), ("THERE\r", None), "the same shell");

        // Gone sessions aren't there to attach to.
        let path = format!("/v1/machines/{id}/exec/nope/attach");
        let resp = ask(
            &b.manager,
            build(Method::POST, &path, Some(b"{}".to_vec())).unwrap(),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::GONE);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_move_the_target_refuses_leaves_it_running() {
        let dir = tempfile::tempdir_in("/tmp").unwrap();
        let image = dir.path().join("image");
        let a = host(&dir.path().join("a"), &image).await;
        let b = host(&dir.path().join("b"), &image).await;
        a.manager.set_dialer(Arc::new(Local {
            target: b.manager.clone(),
            from: "someone-else".into(),
            local_state: true,
        }));
        let id = Uuid::new_v4();
        let mut with_ws = spec("box");
        with_ws.workspace = Some(WorkspaceSpec {
            org: Uuid::new_v4(),
            workspace: Uuid::new_v4(),
            branch: Uuid::new_v4(),
        });
        let run = desired(id, 1, DesiredState::Running, with_ws);
        until(&a.manager, std::slice::from_ref(&run), |s| {
            s[0].state == ObservedState::Running
        })
        .await;
        let attempt = Uuid::now_v7();
        b.manager
            .converge(vec![anastro_agent_proto::DesiredMachine {
                incoming: Some(MigrateIn {
                    attempt,
                    from: "host-a".into(),
                }),
                ..run.clone()
            }]);
        let out = anastro_agent_proto::DesiredMachine {
            migrate: Some(MigrateOut {
                attempt,
                to: "host-b".into(),
                addrs: vec![],
                max_pause_ms: 1000,
            }),
            ..run.clone()
        };
        let seen = until(&a.manager, std::slice::from_ref(&out), |s| {
            report(s).is_some()
        })
        .await;
        match report(&seen).unwrap().outcome {
            MigrationOutcome::Failed { error, restarted } => {
                assert!(error.contains("expects no such move"), "{error}");
                assert!(!restarted);
            }
            other => panic!("{other:?}"),
        }
        assert_eq!(seen[0].state, ObservedState::Running);
        assert!(a.vmm.running(&format!("anastro-vm-{id}")));
        assert_eq!(
            a.vmm.creates(&format!("anastro-vm-{id}")),
            1,
            "not restarted"
        );
        // The same attempt isn't tried again.
        a.manager.converge(vec![out]);
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(
            a.dwfsd
                .calls()
                .iter()
                .filter(|c| c.starts_with("handover"))
                .count(),
            1
        );
    }

    #[test]
    fn disk_scans_send_only_what_changed() {
        let dir = tempfile::tempdir_in("/tmp").unwrap();
        let path = dir.path().join("rw.img");
        let f = File::create(&path).unwrap();
        f.set_len(64 * CHUNK).unwrap();
        f.write_all_at(b"superblock", 1024).unwrap();
        f.write_all_at(&vec![7; 3 * CHUNK as usize], 10 * CHUNK)
            .unwrap();
        // Written, but zero: nothing to send.
        f.write_all_at(&vec![0; CHUNK as usize], 20 * CHUNK)
            .unwrap();
        f.sync_all().unwrap();

        let target_path = dir.path().join("copy.img");
        let target = File::create(&target_path).unwrap();
        target.set_len(64 * CHUNK).unwrap();
        let mut scan = DiskScan::new(&path);
        let mut changes = Vec::new();
        scan.scan(|c| {
            changes.push(c);
            true
        })
        .unwrap();
        let offsets: Vec<u64> = changes
            .iter()
            .map(|c| match c {
                Change::Data { offset, .. } => *offset,
                Change::Hole { offset, .. } => *offset,
            })
            .collect();
        assert!(offsets.contains(&0) && offsets.contains(&(10 * CHUNK)));
        assert!(!offsets.contains(&(20 * CHUNK)), "zeros aren't sent");
        for c in changes {
            apply(&target, c).unwrap();
        }
        assert_eq!(
            std::fs::read(&path).unwrap(),
            std::fs::read(&target_path).unwrap()
        );

        // The guest zeroes three chunks but writes into one of them again,
        // and writes a new one.
        f.write_all_at(&vec![0; 3 * CHUNK as usize], 10 * CHUNK)
            .unwrap();
        f.write_all_at(b"x", 11 * CHUNK + 5).unwrap();
        f.write_all_at(&vec![1; 4096], 40 * CHUNK).unwrap();
        let mut changes = Vec::new();
        scan.scan(|c| {
            changes.push(c);
            true
        })
        .unwrap();
        let holes = changes
            .iter()
            .filter(|c| matches!(c, Change::Hole { .. }))
            .count();
        let data = changes
            .iter()
            .filter(|c| matches!(c, Change::Data { .. }))
            .count();
        assert_eq!((data, holes), (2, 2), "{changes:?}");
        for c in changes {
            apply(&target, c).unwrap();
        }
        assert_eq!(
            std::fs::read(&path).unwrap(),
            std::fs::read(&target_path).unwrap()
        );

        // Nothing changed: nothing sent.
        let mut n = 0;
        scan.scan(|_| {
            n += 1;
            true
        })
        .unwrap();
        assert_eq!(n, 0);
    }

    #[tokio::test]
    async fn frames_round_trip() {
        let (mut a, mut b) = tokio::io::duplex(1 << 20);
        write_frame(&mut a, &Frame::Ch(b"ch".to_vec()))
            .await
            .unwrap();
        write_frame(
            &mut a,
            &Frame::Disk {
                offset: 7,
                data: b"disk".to_vec(),
            },
        )
        .await
        .unwrap();
        write_frame(&mut a, &Frame::Hole { offset: 9, len: 10 })
            .await
            .unwrap();
        write_frame(&mut a, &Frame::Local(b"local".to_vec()))
            .await
            .unwrap();
        write_frame(
            &mut a,
            &Frame::Ctl(Ctl::Handover {
                head: Some("s".into()),
            }),
        )
        .await
        .unwrap();
        drop(a);
        assert!(matches!(read_frame(&mut b).await.unwrap(), Some(Frame::Ch(c)) if c == b"ch"));
        assert!(matches!(
            read_frame(&mut b).await.unwrap(),
            Some(Frame::Disk { offset: 7, data }) if data == b"disk"
        ));
        assert!(matches!(
            read_frame(&mut b).await.unwrap(),
            Some(Frame::Hole { offset: 9, len: 10 })
        ));
        assert!(matches!(
            read_frame(&mut b).await.unwrap(),
            Some(Frame::Local(l)) if l == b"local"
        ));
        assert!(matches!(
            read_frame(&mut b).await.unwrap(),
            Some(Frame::Ctl(Ctl::Handover { head: Some(h) })) if h == "s"
        ));
        assert!(read_frame(&mut b).await.unwrap().is_none());
    }
}
