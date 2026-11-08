//! `anastroctl fs`: the workspace filesystem's GC and restore state (§13.12,
//! §13.14).

use std::time::Duration;

use anastro_api_types::dwfs::{FsStatus, Reindex};
use anastro_iroh_transport::Method;
use anyhow::bail;
use clap::Subcommand;
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;

use crate::remote::Session;

#[derive(Subcommand)]
pub enum FsCmd {
    /// Whether GC waits for a reindex after a restore, and its last pass.
    Status,
    /// Rebuild the location index from the pack indexes in the workspaces
    /// store, for objects written since <T> (after a restore to T). GC pauses
    /// and runs it first on its next pass.
    Reindex {
        /// RFC 3339.
        #[arg(long, value_parser = crate::rfc3339)]
        since: OffsetDateTime,
    },
    /// The last GC pass in full: what it tombstoned and deleted. With --now,
    /// the schedd leader runs a pass now, and this waits for it; it fails if
    /// the pass reports errors.
    Gc {
        /// Run a pass now rather than on [filesystem.gc] schedule.
        #[arg(long)]
        now: bool,
        /// Return once the pass is asked for.
        #[arg(long, requires = "now")]
        no_wait: bool,
        /// How long to wait for the pass.
        #[arg(long, value_parser = humantime::parse_duration, default_value = "10m")]
        timeout: Duration,
    },
}

fn time(t: Option<OffsetDateTime>) -> String {
    t.and_then(|t| t.format(&Rfc3339).ok())
        .unwrap_or_else(|| "-".into())
}

fn print(st: &FsStatus) {
    println!("reindex since: {}", time(st.reindex_since));
    println!("restored to:   {}", time(st.restore_target));
    println!("last GC:       {}", time(st.last_gc_at));
    if st.gc_requested_at.is_some() {
        println!("GC asked for:  {}", time(st.gc_requested_at));
    }
    if let Some(report) = &st.last_gc {
        for org in report["orgs"].as_array().into_iter().flatten() {
            println!(
                "  org {}: {} snapshots ({} live), {} packs tombstoned, {} deleted{}",
                org["org"].as_str().unwrap_or("?"),
                org["snapshots"],
                org["live_snapshots"],
                org["tombstoned"].as_array().map_or(0, Vec::len),
                org["deleted_packs"].as_array().map_or(0, Vec::len),
                if org["deletion_blocked"] == true {
                    "; deletion waits for missing manifests"
                } else {
                    ""
                }
            );
        }
    }
}

fn started(report: &serde_json::Value) -> Option<OffsetDateTime> {
    OffsetDateTime::parse(report["started_at"].as_str()?, &Rfc3339).ok()
}

/// A pass's report, a line for each object it collected; returns how many
/// errors it reported.
fn print_pass(report: &serde_json::Value) -> usize {
    println!("started: {}", time(started(report)));
    if let Some(why) = report["skipped"].as_str() {
        println!("skipped: {why}");
    }
    let mut errors = 0;
    for org in report["orgs"].as_array().into_iter().flatten() {
        println!(
            "org {}: {} snapshots ({} live), {} live objects, {} packs repacked, {} revived{}",
            org["org"].as_str().unwrap_or("?"),
            org["snapshots"],
            org["live_snapshots"],
            org["live_objects"],
            org["repacked"].as_array().map_or(0, Vec::len),
            org["revived"],
            if org["deletion_blocked"] == true {
                "; deletion waits for missing manifests"
            } else {
                ""
            }
        );
        for (field, what) in [
            ("tombstoned", "tombstoned pack"),
            ("deleted_packs", "deleted pack"),
            ("deleted_snapshots", "deleted snapshot"),
            ("missing_manifests", "missing manifest"),
            ("errors", "error"),
        ] {
            for item in org[field].as_array().into_iter().flatten() {
                println!("  {what} {}", item.as_str().unwrap_or("?"));
                if field == "errors" {
                    errors += 1;
                }
            }
        }
    }
    errors
}

pub async fn run(session: &Session, cmd: FsCmd) -> anyhow::Result<()> {
    let st: FsStatus = match cmd {
        FsCmd::Status => {
            session
                .call(None, Method::GET, "/v1/fs/status", None)
                .await?
        }
        FsCmd::Reindex { since } => {
            let body = serde_json::to_value(Reindex { since })?;
            session
                .call(None, Method::POST, "/v1/fs/reindex", Some(&body))
                .await?
        }
        FsCmd::Gc {
            now,
            no_wait,
            timeout,
        } => return gc(session, now, no_wait, timeout).await,
    };
    print(&st);
    Ok(())
}

async fn gc(session: &Session, now: bool, no_wait: bool, timeout: Duration) -> anyhow::Result<()> {
    if !now {
        let st: FsStatus = session
            .call(None, Method::GET, "/v1/fs/status", None)
            .await?;
        match &st.last_gc {
            Some(report) => {
                print_pass(report);
            }
            None => println!("no GC pass has run"),
        }
        return Ok(());
    }
    let st: FsStatus = session.call(None, Method::POST, "/v1/fs/gc", None).await?;
    let Some(asked) = st.gc_requested_at else {
        bail!("the API didn't say when it asked for the pass");
    };
    println!("asked for a GC pass at {}", time(Some(asked)));
    if no_wait {
        return Ok(());
    }
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        let st: FsStatus = session
            .call(None, Method::GET, "/v1/fs/status", None)
            .await?;
        if let Some(report) = st
            .last_gc
            .as_ref()
            .filter(|r| started(r).is_some_and(|s| s >= asked))
        {
            let errors = print_pass(report);
            if errors > 0 {
                bail!("the GC pass reported {errors} errors");
            }
            return Ok(());
        }
        if tokio::time::Instant::now() >= deadline {
            bail!(
                "no GC pass started within {} (is schedd's leader running with the filesystem on? after a failed pass it waits 5 minutes)",
                humantime::format_duration(timeout)
            );
        }
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
}
