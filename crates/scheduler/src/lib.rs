//! `schedd` (§2.1): on the leader only, place pending machines on hosts and
//! reconcile what hosts report with what was asked for.
//!
//! Each pass, in order:
//! 1. Hosts that stopped heartbeating become unreachable, then lost; a lost
//!    host's machines go back to pending and its bash runs are interrupted
//!    (§6.7, §14.10). Only silence the leader watched counts
//!    ([`pass_watching`]). A cluster's only host is never lost: its machines
//!    have nowhere else to go, and wait for it (§9.6).
//! 2. Machines a host was given but didn't start in time fail.
//! 3. A rebalance under way (§9.6, [`rebalance`]) asks for the live moves
//!    that even hosts out, as `Machine.Move` would. Live moves (§9.6) that
//!    another host in the machine's migration group has room for begin an
//!    attempt, `parallel` at a time per host: the
//!    machine runs on while both hosts' agents move it, and the heartbeat
//!    that reports the attempt done puts it on the target; one that failed
//!    is tried once more, then gives up and waits (or, allowed to stop the
//!    machine, moves gracefully; with no room anywhere, it's stopped).
//!    Machines asked to move gracefully (§13.7) that another host has room
//!    for begin the handover: they go pending, so their host checkpoints,
//!    stops and unmounts them and releases the lease. Then pending machines are placed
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
pub mod rebalance;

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
    /// operator asked for one (`anastroctl cluster fs gc --now`).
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
    pub destroy_after_archive: Duration,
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
    /// `[machines.drain] parallel`: live moves at a time off one host.
    pub parallel: u32,
    /// `[machines.drain] max_pause`, which each live move's source holds
    /// itself to.
    pub max_pause: Duration,
    /// `[machines.drain] on_no_capacity = "stop"`: a cordoned host's machines
    /// may be stopped, as `--allow-stop` allows.
    pub stop_on_no_capacity: bool,
    /// A live attempt the hosts haven't reported on by then failed.
    pub live_move_timeout: Duration,
    /// `[machines.drain] rebalance`: a rebalance a rollout asks for moves
    /// machines (§9.6). One an operator asks for always does.
    pub rebalance: bool,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            idle_spin_down: Duration::from_secs(15 * 60),
            destroy_after_archive: Duration::from_secs(7 * 86400),
            unreachable_after: Duration::from_secs(15),
            lost_after: Duration::from_secs(60),
            start_timeout: Duration::from_secs(600),
            interval: Duration::from_secs(2),
            gc: None,
            parallel: 2,
            max_pause: Duration::from_secs(1),
            stop_on_no_capacity: false,
            live_move_timeout: Duration::from_secs(15 * 60),
            rebalance: true,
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
    /// Machine and the host a rebalance asked it to live-move to.
    pub rebalancing: Vec<(Uuid, Uuid)>,
    /// Machine and why it waits.
    pub waiting: Vec<(Uuid, String)>,
    /// Workspace and the runner granted it.
    pub granted: Vec<(Uuid, String)>,
    /// Branches whose writer was fenced.
    pub fenced: Vec<Uuid>,
    pub retired: Vec<Uuid>,
    pub spun_down: Vec<Uuid>,
    pub archive_destroyed: Vec<Uuid>,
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
    pass_watching(db, opts, Duration::MAX).await
}

/// A pass by a scheduler that has watched for `watched` without a gap
/// ([`run`]): a host's silence counts only as far as it was watched, so a
/// scheduler that just took over, or that was frozen with its node (a VM
/// paused while the machine running it slept, or the database down), loses
/// no host to silence it wasn't there to see; heartbeats couldn't have
/// reached it either.
pub async fn pass_watching(db: &Db, opts: &Options, watched: Duration) -> Result<Pass, Error> {
    let hosts = if watched >= opts.unreachable_after {
        let lost = (watched >= opts.lost_after).then_some(opts.lost_after);
        db::expire_hosts(db, opts.unreachable_after, lost).await?
    } else {
        Vec::new()
    };
    let mut out = Pass {
        hosts,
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

    for id in db::expire_live_moves(db, opts.live_move_timeout).await? {
        tracing::warn!(machine = %id, "a live move's attempt never finished");
    }

    rebalance::step(db, opts, &mut out).await?;

    let (live, under_way) = db::live_moves(db).await?;
    let moves = db::moves(db).await?;
    let pending = db::pending(db, 256).await?;
    if !live.is_empty() || !moves.is_empty() || !pending.is_empty() {
        place_all(db, opts, (live, under_way), moves, pending, &mut out).await?;
    }

    out.archive_destroyed = db::destroy_archived(db, opts.destroy_after_archive).await?;
    workspaces(db, &mut out).await?;

    for id in db::spin_down_idle(db, opts.idle_spin_down).await? {
        tracing::info!(machine = %id, "spun down idle machine");
        out.spun_down.push(id);
    }
    Ok(out)
}

/// Steps 3 and 4: start the moves that have somewhere to go, live ones
/// first, then place pending machines (a graceful move begun now is placed
/// on a later pass).
async fn place_all(
    db: &Db,
    opts: &Options,
    (live, under_way): (Vec<db::Machine>, Vec<db::Machine>),
    moves: Vec<db::Machine>,
    pending: Vec<db::Machine>,
    out: &mut Pass,
) -> Result<(), Error> {
    let single = db::converged_only(db).await?;
    let listed = db::list_hosts(db).await?;
    let mut hosts: Vec<Candidate> = listed
        .iter()
        .map(|h| Candidate::from_host(h, single))
        .collect();

    // Live moves (§9.6), `parallel` at a time off each host. Their targets'
    // room is held already: the hosts' usage counts the attempts under way.
    let mut busy: std::collections::HashMap<Uuid, u32> = std::collections::HashMap::new();
    for m in &under_way {
        if let Some(from) = m.host_id {
            *busy.entry(from).or_default() += 1;
        }
    }
    for m in live {
        let Some(from) = m.move_from else { continue };
        let Some(source) = hosts.iter().find(|h| h.id == from).cloned() else {
            continue;
        };
        let may_stop = m.move_allow_stop
            || (opts.stop_on_no_capacity && listed.iter().any(|h| h.id == from && h.cordoned));
        if m.move_failures >= db::LIVE_ATTEMPTS {
            // Given up: it waits, unless it may be stopped.
            if may_stop
                && db::move_gracefully(db, m.id, "live moves failed: moving it gracefully").await?
            {
                tracing::info!(machine = %m.id, name = m.name, "live moves failed; moving it gracefully");
            }
            continue;
        }
        if busy.get(&from).copied().unwrap_or(0) >= opts.parallel.max(1) {
            let why = format!(
                "waiting for its host's other live moves (parallel = {})",
                opts.parallel.max(1)
            );
            db::move_waits(db, m.id, &why).await?;
            out.waiting.push((m.id, why));
            continue;
        }
        let need = Need::live(&m, &source);
        match choose(&need, &hosts) {
            Ok(host) => {
                let node = hosts
                    .iter()
                    .find(|h| h.id == host)
                    .map(|h| h.node.clone())
                    .unwrap_or_default();
                if let Some(attempt) =
                    db::begin_live_move(db, m.id, m.generation, host, &node, opts.max_pause).await?
                {
                    tracing::info!(machine = %m.id, name = m.name, from = m.host_node, to = node, %attempt, "live-moving");
                    place::reserve(&mut hosts, host, &need);
                    *busy.entry(from).or_default() += 1;
                    out.moving.push((m.id, host));
                }
            }
            Err(why) => {
                // Anywhere at all, gracefully?
                let fits = choose(&Need::moving(&m, from, need.pinned), &hosts).is_ok();
                if may_stop && !fits && db::stop_unplaceable(db, m.id, &why).await? {
                    tracing::info!(machine = %m.id, name = m.name, why, "no room for it: stopped");
                    out.spun_down.push(m.id);
                } else if may_stop && fits {
                    db::move_gracefully(db, m.id, &format!("{why}: moving it gracefully")).await?;
                } else {
                    db::move_waits(db, m.id, &why).await?;
                    out.waiting.push((m.id, why));
                }
            }
        }
    }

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
                let may_stop = m.move_allow_stop
                    || (opts.stop_on_no_capacity
                        && listed.iter().any(|h| h.id == from && h.cordoned));
                if may_stop && db::stop_unplaceable(db, m.id, &why).await? {
                    tracing::info!(machine = %m.id, name = m.name, why, "no room for it: stopped");
                    out.spun_down.push(m.id);
                } else {
                    db::move_waits(db, m.id, &why).await?;
                    out.waiting.push((m.id, why));
                }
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
        // Since when this leader has watched without a gap, and its last
        // pass, by the database's clock, which heartbeats are stamped with.
        let mut watch: Option<(OffsetDateTime, OffsetDateTime)> = None;
        loop {
            if !lead.held().await {
                tracing::warn!("lost leadership");
                break;
            }
            match db_now(&db).await {
                Ok(now) => {
                    let since = match watch {
                        Some((since, last)) if now - last <= opts.unreachable_after => since,
                        Some((_, last)) => {
                            tracing::warn!(
                                gap_s = (now - last).whole_seconds(),
                                "no pass for a while; judging no host by its silence until it's been watched again"
                            );
                            now
                        }
                        None => now,
                    };
                    let watched = (now - since).try_into().unwrap_or(Duration::ZERO);
                    match pass_watching(&db, &opts, watched).await {
                        Ok(_) => watch = Some((since, now)),
                        Err(e) => tracing::warn!(error = %e, "scheduling pass"),
                    }
                }
                Err(e) => tracing::warn!(error = %e, "scheduling pass"),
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

async fn db_now(db: &Db) -> Result<OffsetDateTime, sqlx::Error> {
    let mut conn = db.read().await?;
    sqlx::query_scalar("select now()")
        .fetch_one(&mut *conn)
        .await
}
