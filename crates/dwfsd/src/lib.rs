//! `anastrod dwfsd`: the DWFS runner on a Linux host (§13.2, §13.7), one per
//! host. The host agent asks it, on [`anastro_agent_proto::dwfsd::SOCKET`],
//! to mount a machine's workspace before the machine boots, to checkpoint
//! it, and to unmount it; `dwfsd` holds the leases and keys, so neither the
//! host agent nor the guest ever sees a key (§13.13).
//!
//! Runners authenticate with the host agent's iroh key (§13.2): `dwfsd`
//! reaches `dwfs/1` and `dwfs-key/1` through the host agent
//! ([`anastro_agent_proto::dwfsd::UPSTREAM_SOCKET`]) rather than holding
//! the key itself, since two endpoints with one ID would confuse iroh's
//! paths to it, and a key of its own would need an enrollment and grants of
//! its own.
//!
//! - [`control`]: `dwfs/1` and `dwfs-key/1` as a trait, and its real client.
//! - [`store`]: the engine's seams (store, uploads, locations, keys) over a
//!   lease.
//! - [`runner`]: the mounts, checkpoints, renewals and uploads.
//! - [`browse`]: diffs and reads of snapshots, for `Fs.Diff` (§13.11).
//! - [`server`]: the host agent's API.

pub mod browse;
pub mod control;
#[cfg(target_os = "linux")]
pub mod fuse;
pub mod peer;
pub mod runner;
pub mod server;
pub mod store;

use std::path::{Path, PathBuf};

use anastro_agent_proto::dwfsd::{SOCKET, UPSTREAM_SOCKET};

#[derive(Debug, Clone, clap::Args)]
pub struct Args {
    /// Where the host agent asks for mounts and checkpoints (mode 0600).
    #[arg(long, env = "ANASTRO_DWFSD_SOCKET", default_value = SOCKET)]
    pub socket: PathBuf,

    /// The host agent's socket to the control plane.
    #[arg(long, env = "ANASTRO_DWFSD_UPSTREAM", default_value = UPSTREAM_SOCKET)]
    pub upstream: PathBuf,

    /// Runner state (§13.6): journals, local packs and the cache, on the
    /// machines' disk.
    #[arg(
        long,
        env = "ANASTRO_DWFSD_STATE",
        default_value = "/var/lib/anastro-vms/dwfs"
    )]
    pub state_dir: PathBuf,

    /// The block cache's cap on disk, in bytes. Default: 20% of the free
    /// space where the state is, and at least 10 GiB (§13.6).
    #[arg(long, env = "ANASTRO_DWFSD_CACHE_BYTES")]
    pub cache_bytes: Option<u64>,

    /// Decrypted blocks and tree nodes kept in memory, per mount.
    #[arg(long, env = "ANASTRO_DWFSD_MEMORY_BYTES", default_value_t = 256 << 20)]
    pub memory_bytes: usize,

    /// Every file reports this owner (§13.4): the guest's root.
    #[arg(long, default_value_t = 0)]
    pub uid: u32,
    #[arg(long, default_value_t = 0)]
    pub gid: u32,

    /// FUSE request threads per mount.
    #[arg(long, env = "ANASTRO_DWFSD_THREADS", default_value_t = 8)]
    pub threads: usize,
}

/// §13.6: 20% of free disk, at least 10 GiB.
pub fn default_cache_bytes(free: u64) -> u64 {
    (free / 5).max(10 << 30)
}

/// Free bytes on the filesystem holding `path` (or its nearest ancestor).
#[cfg(target_os = "linux")]
fn free_bytes(path: &Path) -> u64 {
    let mut p = Some(path);
    while let Some(dir) = p {
        if let Ok(s) = rustix::fs::statvfs(dir) {
            return s.f_bavail * s.f_frsize;
        }
        p = dir.parent();
    }
    0
}

pub async fn run(args: Args) -> anyhow::Result<()> {
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (args, Path::new(""));
        anyhow::bail!("dwfsd's FUSE frontend runs on Linux only; macOS's NFS frontend isn't built");
    }
    #[cfg(target_os = "linux")]
    linux::run(args).await
}

#[cfg(target_os = "linux")]
mod linux {
    use std::os::unix::fs::PermissionsExt;
    use std::sync::Arc;

    use anastro_dwfs_engine::Owner;
    use anastro_dwfs_engine::pack::PackSize;
    use anastro_dwfs_engine::volume::CacheLimits;
    use anyhow::Context;

    use super::*;
    use crate::control::Upstream;
    use crate::runner::{Runner, Settings};

    pub async fn run(args: Args) -> anyhow::Result<()> {
        // The engine keeps a data file open per dirty inode until it syncs it.
        let mut lim = rustix::process::getrlimit(rustix::process::Resource::Nofile);
        lim.current = lim.maximum;
        if let Err(e) = rustix::process::setrlimit(rustix::process::Resource::Nofile, lim) {
            tracing::warn!(error = %e, "raising the open-file limit");
        }
        crate::fuse::detach_stale();
        let cache = CacheLimits {
            memory_bytes: args.memory_bytes,
            disk_bytes: args
                .cache_bytes
                .unwrap_or_else(|| default_cache_bytes(free_bytes(&args.state_dir))),
        };
        let runner = Runner::new(
            Arc::new(Upstream::new(&args.upstream)),
            Arc::new(crate::fuse::Fuse {
                threads: args.threads,
            }),
            Settings {
                state_dir: args.state_dir.clone(),
                cache,
                owner: Owner {
                    uid: args.uid,
                    gid: args.gid,
                },
                pack_size: PackSize::default(),
            },
        );
        let peer = std::sync::Arc::new(crate::peer::PeerClient::new(&args.upstream));
        runner.enable_peers(peer.clone());
        let peer_socket = args.socket.with_extension("peer.sock");
        if let Some(dir) = peer_socket.parent() {
            std::fs::create_dir_all(dir)?;
        }
        if peer_socket.exists() {
            std::fs::remove_file(&peer_socket)?;
        }
        let peer_listener = tokio::net::UnixListener::bind(&peer_socket)?;
        std::fs::set_permissions(&peer_socket, std::fs::Permissions::from_mode(0o600))?;
        let peer_app = crate::peer::router(runner.clone(), peer);
        let peer_task = tokio::spawn(anastro_iroh_transport::serve_forwarded(
            peer_listener,
            peer_app,
        ));
        if let Some(dir) = args.socket.parent() {
            std::fs::create_dir_all(dir)?;
        }
        match std::fs::remove_file(&args.socket) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                return Err(e).with_context(|| format!("removing {}", args.socket.display()));
            }
            _ => {}
        }
        let listener = tokio::net::UnixListener::bind(&args.socket)
            .with_context(|| format!("binding {}", args.socket.display()))?;
        std::fs::set_permissions(&args.socket, std::fs::Permissions::from_mode(0o600))?;
        tracing::info!(socket = %args.socket.display(), state = %args.state_dir.display(), cache_bytes = cache.disk_bytes, "dwfsd serving the host agent");
        let app = crate::server::router(runner.clone());
        tokio::select! {
            r = axum::serve(listener, app) => r.context("serving")?,
            () = shutdown_signal() => {}
        }
        runner.shutdown().await;
        peer_task.abort();
        Ok(())
    }

    async fn shutdown_signal() {
        let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
            .expect("SIGTERM handler");
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {}
            _ = term.recv() => {}
        }
    }
}
