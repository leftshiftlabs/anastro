//! `anastroctl cluster fs`: the workspace filesystem's GC and restore state (§13.12,
//! §13.14), and snapshots compared and read (§13.11).

use std::time::Duration;

use anastro_api_types::dwfs::{FsStatus, Reindex};
use anastro_api_types::machines::{FsChangeKind, FsDiff, FsEntry, FsKind, Machine};
use anastro_iroh_transport::Method;
use anyhow::bail;
use clap::Subcommand;
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;
use uuid::Uuid;

use crate::remote::Session;

#[derive(Subcommand)]
pub enum FsCmd {
    /// Mount a Portable snapshot, or take over the live branch with --write.
    Mount {
        machine: String,
        path: std::path::PathBuf,
        #[arg(long)]
        snapshot: Option<String>,
        /// Stop the machine and take its live branch under an exclusive writer lease.
        #[arg(long, conflicts_with = "snapshot", requires = "confirm")]
        write: bool,
        /// Must be exactly 'take over <machine UUID>'.
        #[arg(long, requires = "write")]
        confirm: Option<String>,
    },
    /// Cryptographic destruction of an org's workspace keys.
    Org {
        #[command(subcommand)]
        cmd: FsOrgCmd,
    },
    /// Whether GC waits for a reindex after a restore, and its last pass.
    Status,
    /// Rebuild the location index from the pack indexes in the workspaces store.
    ///
    /// For objects written since <T> (after a restore to T). GC pauses and
    /// runs it first on its next pass.
    Reindex {
        /// RFC 3339.
        #[arg(long, value_parser = crate::rfc3339)]
        since: OffsetDateTime,
    },
    /// The last GC pass in full: what it tombstoned and deleted.
    ///
    /// With --now, the schedd leader runs a pass now, and this waits for it;
    /// it fails if the pass reports errors.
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

#[derive(Subcommand)]
pub enum FsOrgCmd {
    /// Destroy every workspace key in this org. Backup copies last until backup expiry.
    Shred {
        id: Uuid,
        /// Must be exactly 'shred <org UUID>'.
        #[arg(long)]
        confirm: String,
    },
}

#[derive(Subcommand)]
pub enum SnapshotCmd {
    /// Keep a snapshot until you unpin it.
    Pin {
        fs_id: String,
        #[arg(long)]
        machine: Option<String>,
        #[arg(long)]
        note: Option<String>,
    },
    /// Remove your retention pin.
    Unpin {
        fs_id: String,
        #[arg(long)]
        machine: Option<String>,
    },
    /// Your pins in a machine's workspace.
    Pins { machine: String },
    /// What changed between two snapshots (§13.11).
    ///
    /// Computed on a worker host: a unified diff of the text files and a
    /// line for every other change.
    Diff {
        from: String,
        /// Default: the machine's head.
        to: Option<String>,
        /// The machine whose snapshots they are (ID or name). Default: the
        /// one whose workspace holds <FROM>.
        #[arg(long)]
        machine: Option<String>,
        /// Only the paths, a letter each: A, D, M or R (renamed).
        #[arg(long)]
        name_status: bool,
    },
    /// A file's contents at a snapshot, to stdout.
    Cat {
        fs_id: String,
        path: String,
        #[arg(long)]
        machine: Option<String>,
    },
    /// A directory's entries at a snapshot.
    Ls {
        fs_id: String,
        #[arg(default_value = "")]
        path: String,
        #[arg(long)]
        machine: Option<String>,
    },
}

/// The machine named, or the one whose workspace holds `fs_id`.
async fn machine_of(
    session: &Session,
    machine: Option<&str>,
    fs_id: &str,
) -> anyhow::Result<uuid::Uuid> {
    if let Some(m) = machine {
        return crate::machines::resolve(session, m).await;
    }
    let found: Vec<Machine> = session
        .call(
            None,
            Method::GET,
            &format!("/v1/machines?fs_id={}", crate::orgs::seg(fs_id)),
            None,
        )
        .await?;
    match found.first() {
        Some(m) => Ok(m.id),
        None => {
            anyhow::bail!("no machine you can see has snapshot {fs_id}: name one with --machine")
        }
    }
}

async fn entry(
    session: &Session,
    machine: Option<&str>,
    fs_id: &str,
    path: &str,
) -> anyhow::Result<FsEntry> {
    let id = machine_of(session, machine, fs_id).await?;
    session
        .call(
            None,
            Method::GET,
            &format!(
                "/v1/machines/{id}/files?fs_id={}&path={}&limit={}",
                crate::orgs::seg(fs_id),
                crate::orgs::seg(path),
                16 << 20
            ),
            None,
        )
        .await
}

pub async fn browse(session: &Session, cmd: SnapshotCmd) -> anyhow::Result<()> {
    match cmd {
        SnapshotCmd::Pin {
            fs_id,
            machine,
            note,
        } => {
            let id = machine_of(session, machine.as_deref(), &fs_id).await?;
            let body = serde_json::to_value(anastro_api_types::dwfs::UserPin { note })?;
            session
                .call::<serde_json::Value>(
                    None,
                    Method::PUT,
                    &format!("/v1/machines/{id}/pins/{}", crate::orgs::seg(&fs_id)),
                    Some(&body),
                )
                .await?;
        }
        SnapshotCmd::Unpin { fs_id, machine } => {
            let id = machine_of(session, machine.as_deref(), &fs_id).await?;
            session
                .call::<serde_json::Value>(
                    None,
                    Method::DELETE,
                    &format!("/v1/machines/{id}/pins/{}", crate::orgs::seg(&fs_id)),
                    None,
                )
                .await?;
        }
        SnapshotCmd::Pins { machine } => {
            let id = crate::machines::resolve(session, &machine).await?;
            let pins: Vec<anastro_api_types::dwfs::SnapshotPin> = session
                .call(None, Method::GET, &format!("/v1/machines/{id}/pins"), None)
                .await?;
            for p in pins {
                println!("{}\t{}", p.snapshot, p.note.unwrap_or_default());
            }
        }
        SnapshotCmd::Diff {
            from,
            to,
            machine,
            name_status,
        } => {
            let id = machine_of(session, machine.as_deref(), &from).await?;
            let mut path = format!(
                "/v1/machines/{id}/diff?from={}&patch={}",
                crate::orgs::seg(&from),
                !name_status
            );
            if let Some(to) = &to {
                path += &format!("&to={}", crate::orgs::seg(to));
            }
            let d: FsDiff = session.call(None, Method::GET, &path, None).await?;
            if name_status {
                for c in &d.changes {
                    let letter = match c.change {
                        FsChangeKind::Added => "A",
                        FsChangeKind::Deleted => "D",
                        FsChangeKind::Modified => "M",
                        FsChangeKind::Renamed => "R",
                    };
                    match &c.from {
                        Some(f) => println!("{letter}\t{f}\t{}", c.path),
                        None => println!("{letter}\t{}", c.path),
                    }
                }
            } else {
                print!("{}", d.diff);
                if d.truncated {
                    eprintln!("(the diff stops here: it reached its size cap)");
                }
            }
            eprintln!("{} -> {}: {} changes", d.from, d.to, d.changes.len());
        }
        SnapshotCmd::Cat {
            fs_id,
            path,
            machine,
        } => {
            let e = entry(session, machine.as_deref(), &fs_id, &path).await?;
            let Some(content) = e.content else {
                anyhow::bail!("{path} is a {:?}, not a file", e.kind);
            };
            let bytes = data_encoding::BASE64
                .decode(content.as_bytes())
                .map_err(|_| anyhow::anyhow!("the answer's content isn't base64"))?;
            std::io::Write::write_all(&mut std::io::stdout(), &bytes)?;
            if e.truncated {
                eprintln!(
                    "({path} is {} bytes; this is the first {})",
                    e.size,
                    bytes.len()
                );
            }
        }
        SnapshotCmd::Ls {
            fs_id,
            path,
            machine,
        } => {
            let e = entry(session, machine.as_deref(), &fs_id, &path).await?;
            let Some(entries) = e.entries else {
                println!("{:?} {:o} {:>10} {}", e.kind, e.mode, e.size, e.path);
                return Ok(());
            };
            for x in entries {
                let suffix = if x.kind == FsKind::Dir { "/" } else { "" };
                println!("{:>10} {}{suffix}", x.size, x.name);
            }
            if e.truncated {
                eprintln!("(more entries than listed)");
            }
        }
    }
    Ok(())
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
    for org in report["deleted_orgs"].as_array().into_iter().flatten() {
        println!(
            "deleted org {}: {} objects deleted{}",
            org["org"].as_str().unwrap_or("?"),
            org["deleted_objects"],
            if org["done"] == true {
                "; nothing left"
            } else {
                ""
            }
        );
        for item in org["errors"].as_array().into_iter().flatten() {
            println!("  error {}", item.as_str().unwrap_or("?"));
            errors += 1;
        }
    }
    errors
}

pub async fn run(session: &Session, cmd: FsCmd) -> anyhow::Result<()> {
    let st: FsStatus = match cmd {
        FsCmd::Mount {
            machine,
            path,
            snapshot,
            write,
            confirm,
        } => {
            if write {
                return crate::fs_mount::mount_writable(
                    session,
                    &machine,
                    &path,
                    confirm.as_deref().expect("clap requires confirmation"),
                )
                .await;
            }
            let (machine, snapshot) = if machine
                .parse::<anastro_dwfs_engine::ids::SnapshotId>()
                .is_ok()
            {
                anyhow::ensure!(
                    snapshot.is_none(),
                    "a snapshot argument cannot be combined with --snapshot"
                );
                let id = machine_of(session, None, &machine).await?;
                (id.to_string(), Some(machine))
            } else {
                (machine, snapshot)
            };
            let snapshot = match snapshot {
                Some(s) => s,
                None => {
                    let id = crate::machines::resolve(session, &machine).await?;
                    let m: Machine = session
                        .call(None, Method::GET, &format!("/v1/machines/{id}"), None)
                        .await?;
                    m.head
                        .ok_or_else(|| anyhow::anyhow!("the machine has no committed snapshot"))?
                }
            };
            return crate::fs_mount::mount(session, &machine, &snapshot, &path).await;
        }
        FsCmd::Org {
            cmd: FsOrgCmd::Shred { id, confirm },
        } => {
            anyhow::ensure!(
                confirm == format!("shred {id}"),
                "--confirm must be 'shred {id}'"
            );
            let body = serde_json::json!({"confirmation":confirm});
            let _: serde_json::Value = session
                .call(
                    None,
                    Method::POST,
                    &format!("/v1/fs/orgs/{id}/shred"),
                    Some(&body),
                )
                .await?;
            println!(
                "destroyed workspace KEK for {id}; copies in backups remain until those backups expire"
            );
            return Ok(());
        }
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
