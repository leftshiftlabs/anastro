//! `schedd` (§2.1): runs on every control-plane node; the one holding the
//! advisory lock schedules machines and runs the reconcilers.

use std::path::PathBuf;
use std::time::Duration;

use anyhow::Context;

#[derive(clap::Args)]
pub struct Args {
    /// Postgres URL, as `apid`'s.
    #[arg(long, env = "ANASTRO_DATABASE_URL")]
    database_url: String,

    /// File holding the database password.
    #[arg(long, env = "ANASTRO_DATABASE_PASSWORD_FILE")]
    database_password_file: Option<PathBuf>,

    /// `[machines] idle_spin_down`: stop running machines with no activity
    /// for this long (§14.2).
    #[arg(long, env = "ANASTRO_IDLE_SPIN_DOWN", value_parser = humantime::parse_duration, default_value = "15m")]
    idle_spin_down: Duration,

    /// Destroy unretained machines after their creating thread is archived.
    #[arg(long, env = "ANASTRO_DESTROY_AFTER_ARCHIVE", value_parser = humantime::parse_duration, default_value = "7d")]
    destroy_after_archive: Duration,

    /// A host that misses heartbeats this long is unreachable.
    #[arg(long, env = "ANASTRO_HOST_UNREACHABLE_AFTER", value_parser = humantime::parse_duration, default_value = "15s")]
    unreachable_after: Duration,

    /// And lost after this long: its machines are placed elsewhere (§14.10).
    #[arg(long, env = "ANASTRO_HOST_LOST_AFTER", value_parser = humantime::parse_duration, default_value = "60s")]
    lost_after: Duration,

    /// `[machines.drain] parallel`: live moves at a time off one host (§9.6).
    #[arg(long, env = "ANASTRO_DRAIN_PARALLEL", default_value_t = 2)]
    drain_parallel: u32,

    /// `[machines.drain] max_pause`: longest a machine may be paused in a
    /// live move.
    #[arg(long, env = "ANASTRO_DRAIN_MAX_PAUSE", value_parser = humantime::parse_duration, default_value = "1s")]
    drain_max_pause: Duration,

    /// `[machines.drain] on_no_capacity`: `wait`, or `stop` what a drain
    /// can't move.
    #[arg(long, env = "ANASTRO_DRAIN_ON_NO_CAPACITY", default_value = "wait")]
    drain_on_no_capacity: String,

    /// `[machines.drain] rebalance`: a rebalance a rollout asks for after
    /// its last node moves machines (§9.6).
    #[arg(long, env = "ANASTRO_DRAIN_REBALANCE", default_value_t = true, action = clap::ArgAction::Set)]
    drain_rebalance: bool,

    /// The workspaces store and `[filesystem]`, as `machined` renders them:
    /// with it, the leader runs DWFS GC on `[filesystem.gc] schedule`.
    #[arg(long, env = "ANASTRO_DWFS_CONFIG", requires = "dwfs_secrets")]
    dwfs_config: Option<PathBuf>,

    /// Where the store's root credentials are, at their secret paths.
    #[arg(long, env = "ANASTRO_DWFS_SECRETS")]
    dwfs_secrets: Option<PathBuf>,
}

pub async fn run(args: Args) -> anyhow::Result<()> {
    let password = args
        .database_password_file
        .as_ref()
        .map(|path| {
            std::fs::read_to_string(path)
                .with_context(|| format!("reading {}", path.display()))
                .map(|p| p.trim_end().to_owned())
        })
        .transpose()?;
    // apid runs the migrations; wait for the schema rather than racing it.
    let db = loop {
        match anastro_db::connect(&args.database_url, password.as_deref()).await {
            Ok(db) if schema_ready(&db).await => break db,
            Ok(_) => tracing::info!("waiting for apid to create the machines schema"),
            Err(e) => tracing::warn!(error = %e, "connecting to postgres"),
        }
        tokio::time::sleep(Duration::from_secs(5)).await;
    };
    // GC that can't be set up mustn't hold back scheduling.
    let gc = match (&args.dwfs_config, &args.dwfs_secrets) {
        (Some(config), Some(secrets)) => match gc(config, secrets) {
            Ok(gc) => Some(std::sync::Arc::new(gc)),
            Err(e) => {
                tracing::error!(error = format!("{e:#}"), "dwfs gc won't run");
                None
            }
        },
        _ => None,
    };
    let opts = anastro_scheduler::Options {
        idle_spin_down: args.idle_spin_down,
        destroy_after_archive: args.destroy_after_archive,
        unreachable_after: args.unreachable_after,
        lost_after: args.lost_after,
        gc,
        parallel: args.drain_parallel,
        max_pause: args.drain_max_pause,
        stop_on_no_capacity: args.drain_on_no_capacity == "stop",
        rebalance: args.drain_rebalance,
        ..Default::default()
    };
    tracing::info!(idle_spin_down = ?opts.idle_spin_down, "schedd waiting to lead");
    tokio::select! {
        () = anastro_scheduler::run(db, opts) => {}
        () = crate::shutdown_signal() => {}
    }
    Ok(())
}

fn gc(
    config: &std::path::Path,
    secrets: &std::path::Path,
) -> anyhow::Result<anastro_scheduler::Gc> {
    let dwfs = dwfs_control::config::DwfsConfig::load(config)?;
    let mut options = dwfs.gc_options()?;
    // Links whose tool call Pi's log still has keep their snapshots (§13.11).
    options
        .extra_roots
        .push(anastro_db::threads::LINK_ROOTS.into());
    let schedule = dwfs
        .filesystem
        .gc
        .schedule
        .parse()
        .map_err(|e| anyhow::anyhow!("filesystem.gc.schedule: {e}"))?;
    tracing::info!(store = dwfs.store_name, %schedule, "dwfs gc on the leader");
    Ok(anastro_scheduler::Gc {
        schedule,
        options,
        store: dwfs.object_store(secrets)?,
        retry_after: Duration::from_secs(300),
    })
}

async fn schema_ready(db: &anastro_db::Db) -> bool {
    anastro_db::machines::list_hosts(db).await.is_ok()
}
