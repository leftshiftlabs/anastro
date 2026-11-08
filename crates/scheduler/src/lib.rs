//! `schedd` (§2.1): on the leader only, place pending machines on hosts and
//! reconcile what hosts report with what was asked for.
//!
//! Each pass, in order:
//! 1. Hosts that stopped heartbeating become unreachable, then lost; a lost
//!    host's machines go back to pending and its bash runs are interrupted
//!    (§6.7, §14.10).
//! 2. Machines a host was given but didn't start in time fail.
//! 3. Machines asked to move (§13.7) that another host has room for begin
//!    the handover: they go pending, so their host checkpoints, stops and
//!    unmounts them and releases the lease. Then pending machines are placed
//!    ([`place`]), oldest first; a moving one only once its old host no
//!    longer holds its branch, and never back on that host.
//! 4. Workspaces follow their machines (§13.10, §13.11): each machine's host
//!    holds an RW grant on its workspace and other hosts lose theirs; a
//!    writer on a branch whose machine went elsewhere (a lost host) is
//!    fenced; destroyed machines' branches are retired.
//! 5. Running machines idle for `[machines] idle_spin_down` are spun down
//!    (§14.2).
//!
//! Every step is level-triggered and idempotent, so a pass after a failover
//! or a missed wake-up simply catches up.
//!
//! Under the same leadership, DWFS GC, repacking and usage accounting
//! (§13.12) run on `[filesystem.gc] schedule` ([`Gc`]), beside the passes
//! rather than in them: a GC pass reads every org's manifests and packs.

pub mod place;

use std::sync::Arc;
use std::time::Duration;

use anastro_api_types::dwfs::LeaseMode;
use anastro_config::Schedule;
use anastro_db::Db;
use anastro_db::leader::{self, Leadership};
use anastro_db::machines::{self as db, HostChange};
use dwfs_control::catalog;
use dwfs_control::gc::GcOptions;
use dwfs_control::store::ObjectStore;
use time::OffsetDateTime;
use uuid::Uuid;

pub use place::{Candidate, Need, place as choose};

/// DWFS GC on the leader (§13.12).
pub struct Gc {
    pub schedule: Schedule,
    pub options: GcOptions,
    /// The workspaces store, with its root credentials.
    pub store: Arc<dyn ObjectStore>,
    /// After a failed pass, the next waits this long.
    pub retry_after: Duration,
}

impl std::fmt::Debug for Gc {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Gc")
            .field("schedule", &self.schedule.to_string())
            .field("options", &self.options)
            .finish_non_exhaustive()
    }
}

impl Gc {
    /// Whether a pass is due at `now`: the schedule fired since the last
    /// one (or there never was one), a reindex is waiting (§13.14), or an
    /// operator asked for one (`anastroctl fs gc --now`).
    pub async fn due(&self, db: &Db, now: OffsetDateTime) -> anyhow::Result<bool> {
        let mut conn = db.read().await?;
        let state = dwfs_control::restore::state(&mut conn).await?;
        Ok(state.reindex_since.is_some()
            || state.gc_requested_at.is_some()
            || state
                .last_gc_at
                .is_none_or(|last| self.schedule.next_after(last) <= now))
    }

    /// One pass, logged.
    pub async fn run(&self, db: &Db) -> anyhow::Result<dwfs_control::gc::GcReport> {
        let report = dwfs_control::gc::run_once(db, self.store.as_ref(), &self.options).await?;
        for o in &report.orgs {
            tracing::info!(
                org = %o.org,
                live = o.live_snapshots,
                repacked = o.repacked.len(),
                tombstoned = o.tombstoned.len(),
                deleted_packs = o.deleted_packs.len(),
                deleted_snapshots = o.deleted_snapshots.len(),
                errors = o.errors.len(),
                "dwfs gc"
            );
            for e in &o.errors {
                tracing::warn!(org = %o.org, error = e, "dwfs gc");
            }
        }
        if let Some(why) = &report.skipped {
            tracing::info!(why, "dwfs gc skipped");
        }
        Ok(report)
    }
}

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
    /// With the filesystem on.
    pub gc: Option<Arc<Gc>>,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            idle_spin_down: Duration::from_secs(15 * 60),
            unreachable_after: Duration::from_secs(15),
            lost_after: Duration::from_secs(60),
            start_timeout: Duration::from_secs(600),
            interval: Duration::from_secs(2),
            gc: None,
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
    /// Machine and the host it began moving to.
    pub moving: Vec<(Uuid, Uuid)>,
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

    let moves = db::moves(db).await?;
    let pending = db::pending(db, 256).await?;
    if !moves.is_empty() || !pending.is_empty() {
        place_all(db, moves, pending, &mut out).await?;
    }

    workspaces(db, &mut out).await?;

    out.spun_down = db::spin_down_idle(db, opts.idle_spin_down).await?;
    for id in &out.spun_down {
        tracing::info!(machine = %id, "spun down idle machine");
    }
    Ok(out)
}

/// Steps 3 and 4: start the moves that have somewhere to go, then place
/// pending machines (a move begun now is placed on a later pass).
async fn place_all(
    db: &Db,
    moves: Vec<db::Machine>,
    pending: Vec<db::Machine>,
    out: &mut Pass,
) -> Result<(), Error> {
    let single = db::single_node(db).await?;
    let listed = db::list_hosts(db).await?;
    let mut hosts: Vec<Candidate> = listed
        .iter()
        .map(|h| Candidate::from_host(h, single))
        .collect();

    // Moves asked for (§13.7): a machine leaves its host only once another
    // has room for it, so it keeps running while it waits.
    for m in moves {
        let Some(from) = m.move_from else { continue };
        let need = Need::moving(&m, from, m.move_to);
        match choose(&need, &hosts) {
            Ok(host) => {
                let node = hosts
                    .iter()
                    .find(|h| h.id == host)
                    .map(|h| h.node.clone())
                    .unwrap_or_default();
                if db::begin_move(db, m.id, m.generation, host, &node).await? {
                    tracing::info!(machine = %m.id, name = m.name, from = m.host_node, to = node, "moving");
                    place::reserve(&mut hosts, host, &need);
                    out.moving.push((m.id, host));
                }
            }
            Err(why) => {
                db::move_waits(db, m.id, &why).await?;
                out.waiting.push((m.id, why));
            }
        }
    }

    for m in pending {
        let mut need = Need::of(&m);
        if let Some(from) = m.move_from {
            // Its target counts it already; one that went away or was cordoned
            // meanwhile doesn't hold it (it's stopped by now: anywhere else will do).
            let to = m.move_to.filter(|t| {
                listed
                    .iter()
                    .any(|h| h.id == *t && h.state == "ready" && !h.cordoned)
            });
            need = Need::moving(&m, from, to);
            if let Some(to) = to {
                place::unreserve(&mut hosts, to, &need);
            }
            // The handover (§13.7): the old host checkpoints, unmounts
            // and releases the lease once its uploads are done; until
            // then the head may not be Portable, so the machine waits.
            if let Some(branch) = m.branch_id
                && let Some(writer) = db::branch_writer(db, branch).await?
                && listed
                    .iter()
                    .any(|h| h.endpoint_id == writer && h.state == "ready" && Some(h.id) != to)
            {
                if let Some(to) = to {
                    place::reserve(&mut hosts, to, &need);
                }
                let why = format!(
                    "waiting for {} to hand over its workspace",
                    m.move_from_node.as_deref().unwrap_or("its old host")
                );
                db::move_waits(db, m.id, &why).await?;
                out.waiting.push((m.id, why));
                continue;
            }
        } else if let (Some(previous), Some(branch)) = (m.host_id, m.branch_id)
            && let Some(writer) = db::branch_writer(db, branch).await?
            && listed
                .iter()
                .any(|h| h.id == previous && h.endpoint_id == writer && h.state == "ready")
        {
            // Still unmounting on its last host: it waits for it there.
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
    Ok(())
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
        let mut gc_task: Option<tokio::task::JoinHandle<bool>> = None;
        let mut gc_retry = OffsetDateTime::UNIX_EPOCH;
        loop {
            if !lead.held().await {
                tracing::warn!("lost leadership");
                break;
            }
            if let Err(e) = pass(&db, &opts).await {
                tracing::warn!(error = %e, "scheduling pass");
            }
            if let Some(gc) = &opts.gc {
                if let Some(t) = gc_task.take_if(|t| t.is_finished())
                    && !t.await.unwrap_or(false)
                {
                    gc_retry = OffsetDateTime::now_utc() + gc.retry_after;
                }
                let now = OffsetDateTime::now_utc();
                if gc_task.is_none() && now >= gc_retry {
                    match gc.due(&db, now).await {
                        Ok(true) => {
                            let (gc, db) = (gc.clone(), db.clone());
                            gc_task = Some(tokio::spawn(async move {
                                match gc.run(&db).await {
                                    Ok(_) => true,
                                    Err(e) => {
                                        tracing::warn!(error = format!("{e:#}"), "dwfs gc");
                                        false
                                    }
                                }
                            }));
                        }
                        Ok(false) => {}
                        Err(e) => tracing::warn!(error = %e, "checking whether dwfs gc is due"),
                    }
                }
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
