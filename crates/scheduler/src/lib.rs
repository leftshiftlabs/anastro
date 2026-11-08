//! `schedd` (§2.1): on the leader only, place pending machines on hosts and
//! reconcile what hosts report with what was asked for.
//!
//! Each pass, in order:
//! 1. Hosts that stopped heartbeating become unreachable, then lost; a lost
//!    host's machines go back to pending and its bash runs are interrupted
//!    (§6.7, §14.10).
//! 2. Machines a host was given but didn't start in time fail.
//! 3. Pending machines are placed ([`place`]), oldest first.
//! 4. Running machines idle for `[machines] idle_spin_down` are spun down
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

use anastro_config::Schedule;
use anastro_db::Db;
use anastro_db::leader::{self, Leadership};
use anastro_db::machines::{self as db, HostChange};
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
    /// one (or there never was one), or a reindex is waiting (§13.14).
    pub async fn due(&self, db: &Db, now: OffsetDateTime) -> anyhow::Result<bool> {
        let mut conn = db.read().await?;
        let state = dwfs_control::restore::state(&mut conn).await?;
        Ok(state.reindex_since.is_some()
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
    /// Machine and why it waits.
    pub waiting: Vec<(Uuid, String)>,
    pub spun_down: Vec<Uuid>,
}

/// One pass. Safe to run at any time, but only the leader should.
pub async fn pass(db: &Db, opts: &Options) -> Result<Pass, sqlx::Error> {
    let mut out = Pass {
        hosts: db::expire_hosts(db, opts.unreachable_after, opts.lost_after).await?,
        failed: db::fail_stuck(db, opts.start_timeout).await?,
        ..Default::default()
    };
    for change in &out.hosts {
        tracing::warn!(host = %change.host, node = change.node, state = change.state, moved = change.machines.len(), "host");
    }

    let pending = db::pending(db, 256).await?;
    if !pending.is_empty() {
        let single = db::single_node(db).await?;
        let mut hosts: Vec<Candidate> = db::list_hosts(db)
            .await?
            .iter()
            .map(|h| Candidate::from_host(h, single))
            .collect();
        for m in pending {
            let need = Need::of(&m);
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

    out.spun_down = db::spin_down_idle(db, opts.idle_spin_down).await?;
    for id in &out.spun_down {
        tracing::info!(machine = %id, "spun down idle machine");
    }
    Ok(out)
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
