//! `schedd` (§2.1): on the leader only, place pending machines on hosts and
//! reconcile what hosts report with what was asked for.
//!
//! Each pass, in order:
//! 1. Hosts that stopped heartbeating become unreachable, then lost; a lost
//!    host's machines go back to pending and its bash runs are interrupted
//!    (§6.7, §14.10).
//! 2. Machines a host was given but didn't start in time fail.
//! 3. Pending machines are placed ([`place`]), oldest first.
//! 4. Workspaces follow their machines (§13.10, §13.11): each machine's host
//!    holds an RW grant on its workspace and other hosts lose theirs; a
//!    writer on a branch whose machine went elsewhere (a lost host) is
//!    fenced; destroyed machines' branches are retired.
//! 5. Running machines idle for `[machines] idle_spin_down` are spun down
//!    (§14.2).
//!
//! Every step is level-triggered and idempotent, so a pass after a failover
//! or a missed wake-up simply catches up. TODO: DWFS GC, repacking and usage
//! accounting run here too (§13.12), under the same leadership.

pub mod place;

use std::time::Duration;

use anastro_api_types::dwfs::LeaseMode;
use anastro_db::Db;
use anastro_db::leader::{self, Leadership};
use anastro_db::machines::{self as db, HostChange};
use dwfs_control::catalog;
use uuid::Uuid;

pub use place::{Candidate, Need, place as choose};

#[derive(Debug, Clone)]
pub struct Options {
    /// `[machines] idle_spin_down`.
    pub idle_spin_down: Duration,
    /// Silence after which a host is unreachable: three heartbeats.
    pub unreachable_after: Duration,
    /// After which it is lost, and its machines are placed elsewhere.
    pub lost_after: Duration,
    /// How long a host has to start a machine it was given.
    pub start_timeout: Duration,
    /// The fallback between passes when no event wakes it.
    pub interval: Duration,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            idle_spin_down: Duration::from_secs(15 * 60),
            unreachable_after: Duration::from_secs(15),
            lost_after: Duration::from_secs(60),
            start_timeout: Duration::from_secs(600),
            interval: Duration::from_secs(2),
        }
    }
}

/// What a pass did.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Pass {
    pub hosts: Vec<HostChange>,
    pub failed: Vec<Uuid>,
    /// Machine and the host it went to.
    pub placed: Vec<(Uuid, Uuid)>,
    /// Machine and why it waits.
    pub waiting: Vec<(Uuid, String)>,
    /// Workspace and the runner granted it.
    pub granted: Vec<(Uuid, String)>,
    /// Branches whose writer was fenced.
    pub fenced: Vec<Uuid>,
    pub retired: Vec<Uuid>,
    pub spun_down: Vec<Uuid>,
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error(transparent)]
    Db(#[from] sqlx::Error),
    #[error(transparent)]
    Catalog(#[from] catalog::Error),
}

/// One pass. Safe to run at any time, but only the leader should.
pub async fn pass(db: &Db, opts: &Options) -> Result<Pass, Error> {
    let mut out = Pass {
        hosts: db::expire_hosts(db, opts.unreachable_after, opts.lost_after).await?,
        failed: db::fail_stuck(db, opts.start_timeout).await?,
        ..Default::default()
    };
    for change in &out.hosts {
        tracing::warn!(host = %change.host, node = change.node, state = change.state, moved = change.machines.len(), "host");
        for m in &change.machines {
            if let Some(branch) = db::get(db, *m).await?.and_then(|m| m.branch_id) {
                catalog::fence_branch(&mut *db.write().await?, branch).await?;
                out.fenced.push(branch);
            }
        }
    }

    let pending = db::pending(db, 256).await?;
    if !pending.is_empty() {
        let single = db::single_node(db).await?;
        let listed = db::list_hosts(db).await?;
        let mut hosts: Vec<Candidate> = listed
            .iter()
            .map(|h| Candidate::from_host(h, single))
            .collect();
        for m in pending {
            let mut need = Need::of(&m);
            // Still unmounting on its last host: it waits for it there.
            if let (Some(previous), Some(branch)) = (m.host_id, m.branch_id)
                && let Some(writer) = db::branch_writer(db, branch).await?
                && listed
                    .iter()
                    .any(|h| h.id == previous && h.endpoint_id == writer && h.state == "ready")
            {
                need.pinned = Some(previous);
            }
            match choose(&need, &hosts) {
                Ok(host) => {
                    let node = hosts
                        .iter()
                        .find(|h| h.id == host)
                        .map(|h| h.node.clone())
                        .unwrap_or_default();
                    if db::assign(db, m.id, m.generation, host, &node).await? {
                        tracing::info!(machine = %m.id, name = m.name, node, "placed");
                        place::reserve(&mut hosts, host, &need);
                        out.placed.push((m.id, host));
                    }
                }
                Err(why) => {
                    db::unschedulable(db, m.id, &why).await?;
                    out.waiting.push((m.id, why));
                }
            }
        }
    }

    workspaces(db, &mut out).await?;

    out.spun_down = db::spin_down_idle(db, opts.idle_spin_down).await?;
    for id in &out.spun_down {
        tracing::info!(machine = %id, "spun down idle machine");
    }
    Ok(out)
}

/// Step 4: grants, fences and retirements, each found afresh every pass.
async fn workspaces(db: &Db, out: &mut Pass) -> Result<(), Error> {
    for (workspace, runner) in db::missing_grants(db).await? {
        catalog::grant(
            &mut *db.write().await?,
            workspace,
            &runner,
            LeaseMode::Rw,
            None,
        )
        .await?;
        out.granted.push((workspace, runner));
    }
    for (branch, runner) in db::foreign_writers(db).await? {
        tracing::warn!(%branch, runner, "fencing a writer its machine left");
        catalog::fence_branch(&mut *db.write().await?, branch).await?;
        out.fenced.push(branch);
    }
    for (workspace, runner) in db::stale_grants(db).await? {
        catalog::revoke_grant(&mut *db.write().await?, workspace, &runner).await?;
    }
    for branch in db::retirable_branches(db).await? {
        if catalog::retire_branch(&mut *db.write().await?, branch).await? {
            out.retired.push(branch);
        }
    }
    Ok(())
}

/// Run until the process stops: wait to lead, then pass on every event (the
/// `pg_notify` doorbell, §6.7) or every `interval`, until leadership is lost.
pub async fn run(db: Db, opts: Options) {
    loop {
        let mut lead = match Leadership::try_acquire(&db, leader::SCHEDD).await {
            Ok(Some(lead)) => lead,
            Ok(None) => {
                tokio::time::sleep(opts.interval).await;
                continue;
            }
            Err(e) => {
                tracing::warn!(error = %e, "trying to lead");
                tokio::time::sleep(opts.interval).await;
                continue;
            }
        };
        tracing::info!("leading: scheduling and reconciling");
        let mut doorbell = match sqlx::postgres::PgListener::connect_with(db.pool()).await {
            Ok(mut l) => match l.listen("anastro_events").await {
                Ok(()) => Some(l),
                Err(e) => {
                    tracing::warn!(error = %e, "listening for events; polling instead");
                    None
                }
            },
            Err(e) => {
                tracing::warn!(error = %e, "listening for events; polling instead");
                None
            }
        };
        loop {
            if !lead.held().await {
                tracing::warn!("lost leadership");
                break;
            }
            if let Err(e) = pass(&db, &opts).await {
                tracing::warn!(error = %e, "scheduling pass");
            }
            match &mut doorbell {
                Some(l) => {
                    // Events come in bursts; one pass takes them all.
                    let _ = tokio::time::timeout(opts.interval, l.try_recv()).await;
                }
                None => tokio::time::sleep(opts.interval).await,
            }
        }
    }
}
