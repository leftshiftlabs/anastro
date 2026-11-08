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
//! or a missed wake-up simply catches up. TODO: DWFS GC, repacking and usage
//! accounting run here too (§13.12), under the same leadership.

pub mod place;

use std::time::Duration;

use anastro_db::Db;
use anastro_db::leader::{self, Leadership};
use anastro_db::machines::{self as db, HostChange};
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
