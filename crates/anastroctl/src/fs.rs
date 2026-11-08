//! `anastroctl fs`: the workspace filesystem's GC and restore state (§13.12,
//! §13.14).

use anastro_api_types::dwfs::{FsStatus, Reindex};
use anastro_iroh_transport::Method;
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
}

fn time(t: Option<OffsetDateTime>) -> String {
    t.and_then(|t| t.format(&Rfc3339).ok())
        .unwrap_or_else(|| "-".into())
}

fn print(st: &FsStatus) {
    println!("reindex since: {}", time(st.reindex_since));
    println!("restored to:   {}", time(st.restore_target));
    println!("last GC:       {}", time(st.last_gc_at));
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
    };
    print(&st);
    Ok(())
}
