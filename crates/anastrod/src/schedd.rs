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

    /// A host that misses heartbeats this long is unreachable.
    #[arg(long, env = "ANASTRO_HOST_UNREACHABLE_AFTER", value_parser = humantime::parse_duration, default_value = "15s")]
    unreachable_after: Duration,

    /// And lost after this long: its machines are placed elsewhere (§14.10).
    #[arg(long, env = "ANASTRO_HOST_LOST_AFTER", value_parser = humantime::parse_duration, default_value = "60s")]
    lost_after: Duration,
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
    let opts = anastro_scheduler::Options {
        idle_spin_down: args.idle_spin_down,
        unreachable_after: args.unreachable_after,
        lost_after: args.lost_after,
        ..Default::default()
    };
    tracing::info!(idle_spin_down = ?opts.idle_spin_down, "schedd waiting to lead");
    tokio::select! {
        () = anastro_scheduler::run(db, opts) => {}
        () = crate::shutdown_signal() => {}
    }
    Ok(())
}

async fn schema_ready(db: &anastro_db::Db) -> bool {
    anastro_db::machines::list_hosts(db).await.is_ok()
}
