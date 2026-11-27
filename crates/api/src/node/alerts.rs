//! Built-in alerts (§10): what needs an operator though the node runs. Every
//! node checks itself every half minute and reports what it found in
//! `GET /v1/health`. Alerts about the whole cluster (its backups, replication
//! and etcd quorum) come from the Postgres primary, which also records each
//! alert raised or cleared as an event.

use std::collections::BTreeSet;
use std::path::Path;
use std::time::Duration;

use anastro_api_types::{Alert, BaseBackup, PostgresMember, WalArchiver};
use anastro_config::{Config, Schedule};
use anastro_objstore::Root;
use serde_json::Value;
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;

use super::NodeState;
use super::backup::{self, Backups};
use super::postgres::{self, Postgres};
use super::{etcd, otlp, services, verify};

const EVERY: Duration = Duration::from_secs(30);
/// Listing base backups reads the store, so not every round.
const LIST_EVERY: Duration = Duration::from_secs(600);
/// Archiving that has failed for this long has stalled.
const STALLED: time::Duration = time::Duration::minutes(5);
/// A base backup this late after its schedule's time is missed.
const LATE: time::Duration = time::Duration::hours(1);
/// A workspace further behind than this on its uploads raises
/// `PortabilityLagHigh` (§13.7).
const UNPORTABLE: time::Duration = time::Duration::minutes(15);
/// Replication further behind than this is high.
const LAG: u64 = 16 << 20;
/// A certificate ending within this is expiring soon.
const EXPIRING: time::Duration = time::Duration::days(30);
/// The stores in use are probed this often, and every round while one
/// doesn't answer.
const PROBE_EVERY: Duration = Duration::from_secs(300);
/// A store that doesn't answer in this long is unreachable.
const PROBE_WITHIN: Duration = Duration::from_secs(10);

/// What a round keeps for the next: reads that aren't made every round.
#[derive(Debug, Default)]
struct Kept {
    /// The base backups, as last listed.
    listed: Option<(std::time::Instant, Vec<BaseBackup>)>,
    /// When the stores were last probed, and each that didn't answer, why.
    probed: Option<(std::time::Instant, Vec<(String, String)>)>,
    /// When this node first found the filesystem on and no GC pass recorded.
    no_gc_since: Option<OffsetDateTime>,
}

/// What a round found besides its alerts, for the metrics (§10).
#[derive(Debug, Default)]
pub(super) struct Facts {
    /// This node leads the database cluster, or runs the only Postgres.
    pub primary: bool,
    /// HA: this node's Patroni member.
    pub member: Option<PostgresMember>,
    /// HA, on the primary: each etcd member, and whether it's healthy.
    pub etcd: Vec<(String, bool)>,
    /// On the primary, with backups on.
    pub archiver: Option<WalArchiver>,
    /// The latest verification: whether it passed, and when.
    pub verified: Option<(bool, OffsetDateTime)>,
}

pub fn spawn_alerts(state: NodeState) {
    tokio::spawn(async move {
        let mut raised = Raised::default();
        let mut kept = Kept::default();
        let mut exporter = otlp::Exporter::new();
        loop {
            if let Some(cfg) = state.config.config() {
                let (alerts, facts) = check(&state, &cfg, &mut kept).await;
                let primary = facts.primary;
                // Started on the primary, take what the events say is raised,
                // so a restart doesn't raise it again; a replica keeps its own.
                if !raised.seeded {
                    if !primary {
                        raised.seeded = true;
                    } else if let Some(names) = still_raised(&state).await {
                        raised.names = names;
                        raised.seeded = true;
                    }
                }
                if raised.seeded {
                    let changes = raised.round(&alerts, primary, &mut &state).await;
                    for a in &changes.raised {
                        tracing::warn!(alert = a.name, detail = a.detail, "alert raised");
                        exporter.raised(&cfg, a);
                    }
                    for a in &changes.cleared {
                        tracing::info!(alert = a.name, "alert cleared");
                        exporter.cleared(&cfg, a);
                    }
                }
                *state.alerts.lock().expect("alerts lock") = alerts.clone();
                let base_backups = kept
                    .listed
                    .as_ref()
                    .filter(|_| primary && cfg.backup.enabled)
                    .map(|(_, list)| list.as_slice());
                exporter
                    .export(&state, &cfg, &alerts, &facts, base_backups)
                    .await;
            }
            tokio::time::sleep(EVERY).await;
        }
    });
}

/// This node's alerts, and what else it found.
async fn check(state: &NodeState, cfg: &Config, kept: &mut Kept) -> (Vec<Alert>, Facts) {
    let mut alerts = Vec::new();
    let mut facts = Facts::default();
    let mut alert = |name: &str, detail: String| {
        alerts.push(Alert {
            name: name.into(),
            detail,
        })
    };
    if let Some(layout) = state.layout.as_deref()
        && services::controlplane(cfg)
        && services::keyd_wanted(cfg)
    {
        let missing = services::keyd_missing(cfg, layout);
        if !missing.is_empty() {
            alert(
                "KeyProviderUnavailable",
                format!(
                    "keyd doesn't run: the node lacks {} (`anastroctl cluster bundle init`, then `anastroctl cluster unseal`)",
                    missing.join(", ")
                ),
            );
        } else if !tokio::process::Command::new("systemctl")
            .args(["is-active", "--quiet", services::KEYD])
            .status()
            .await
            .is_ok_and(|s| s.success())
        {
            alert(
                "KeyProviderUnavailable",
                format!("{} isn't running", services::KEYD),
            );
        }
    }
    // §8.2: with the KEK, secretd should be up; without it the store is
    // merely off, as it is in clusters that never made one.
    if let Some(layout) = state.layout.as_deref()
        && services::secretd_runs(cfg, layout)
        && !tokio::process::Command::new("systemctl")
            .args(["is-active", "--quiet", services::SECRETD])
            .status()
            .await
            .is_ok_and(|s| s.success())
    {
        alert(
            "SecretStoreUnavailable",
            format!("{} isn't running", services::SECRETD),
        );
    }
    // Upgrades admit no release once the image's Secure Boot certificate
    // has ended; etcd peers stop trusting each other once theirs has (§11.1).
    let mut certs = Vec::new();
    if let Some(path) = std::env::var_os("ANASTRO_SECURE_BOOT_CERTIFICATE")
        && let Ok(pem) = std::fs::read(path)
    {
        certs.extend(ends(SECURE_BOOT, &pem));
    }
    if services::ha(cfg)
        && services::controlplane(cfg)
        && let Some(secrets) = state.secrets.as_deref()
    {
        for (what, path) in [
            (ETCD_PEER, "etcd/peer_certificate"),
            (ETCD_CA, "etcd/trusted_ca"),
        ] {
            if let Some(pem) = secrets.read(path) {
                certs.extend(ends(what, pem.as_bytes()));
            }
        }
    }
    if let Some(detail) = expiring(&certs, OffsetDateTime::now_utc()) {
        alert("CertExpiringSoon", detail);
    }
    // A worker-only node runs none of what the rest checks (§2.3).
    if !services::controlplane(cfg) {
        return (alerts, facts);
    }
    // §11.5: this node's tunnel connector, while the tunnel is on.
    if cfg.cloudflare.enabled {
        let answers = |url: String| async move {
            let Ok(http) = reqwest::Client::builder()
                .timeout(Duration::from_secs(3))
                .build()
            else {
                return false;
            };
            http.get(url)
                .send()
                .await
                .is_ok_and(|r| r.status().is_success())
        };
        let hooks = answers(format!("http://{}/healthz", services::HOOKS_LISTEN)).await;
        let ready = answers(format!("http://{}/ready", services::CLOUDFLARED_METRICS)).await;
        if let Some((name, detail)) = tunnel(cfg.cloudflare.healthz_watchdog, hooks, ready) {
            alert(name, detail);
        }
    }
    facts.primary = match &state.postgres {
        Postgres::Single { .. } => true,
        Postgres::Patroni { url, http } => {
            let members = postgres::cluster(url, http)
                .await
                .map(|c| postgres::members(&c))
                .unwrap_or_default();
            let leader = members.iter().find(|m| m.role == "leader");
            let primary = leader.is_some_and(|m| m.name == state.node);
            facts.member = members.iter().find(|m| m.name == state.node).cloned();
            if leader.is_none() {
                alert(
                    "PostgresNoPrimary",
                    "no member leads the Postgres cluster: nothing can write".into(),
                );
            }
            if primary {
                for m in members
                    .iter()
                    .filter(|m| m.lag_bytes.is_some_and(|l| l > LAG))
                {
                    alert(
                        "ReplicationLagHigh",
                        format!(
                            "{} is {} MiB behind the primary",
                            m.name,
                            m.lag_bytes.unwrap_or_default() >> 20
                        ),
                    );
                }
                facts.etcd = etcd_health(cfg).await;
                if let Some(detail) = quorum(&facts.etcd) {
                    alert("EtcdQuorumAtRisk", detail);
                }
            }
            primary
        }
    };
    if !facts.primary {
        return (alerts, facts);
    }
    // One HEAD per store in use, from the primary alone.
    if let Some(layout) = state.layout.as_deref() {
        let stores = in_use(cfg);
        let due = kept
            .probed
            .as_ref()
            .is_none_or(|(at, down)| !down.is_empty() || at.elapsed() >= PROBE_EVERY);
        if due {
            let mut down = Vec::new();
            for name in &stores {
                let probe = match Root::from_config(cfg, name, &layout.secrets_dir) {
                    Ok(root) => anastro_objstore::reachable(&root, PROBE_WITHIN).await,
                    Err(e) => Err(e),
                };
                if let Err(e) = probe {
                    down.push((name.to_string(), format!("{e:#}")));
                }
            }
            kept.probed = Some((std::time::Instant::now(), down));
        }
        if let Some((_, down)) = &kept.probed
            && let Some(detail) = unreachable(down)
        {
            alert("StoreUnreachable", detail);
        }
    }
    if cfg.filesystem.enabled
        && let Some(b) = state.backups.as_deref()
        && let Ok(schedule) = cfg.filesystem.gc.schedule.parse::<Schedule>()
        && let Some((last, report)) = last_gc(b).await
    {
        let now = OffsetDateTime::now_utc();
        let since = match last {
            Some(_) => {
                kept.no_gc_since = None;
                now
            }
            None => *kept.no_gc_since.get_or_insert(now),
        };
        if let Some(detail) = gc_stalled(last, &report, &schedule, since, now) {
            alert("GcStalled", detail);
        }
    }
    if cfg.filesystem.enabled
        && let Some(b) = state.backups.as_deref()
        && let Some(behind) = unportable(b).await
        && let Some(detail) = lagging(&behind)
    {
        alert("PortabilityLagHigh", detail);
    }
    if !cfg.backup.enabled {
        alert(
            "BackupsDisabled",
            if services::ha(cfg) {
                "backups are off (backup.enabled): losing the cluster loses its state".into()
            } else {
                "backups are off (backup.enabled): with one node, a lost disk loses all cluster state"
                    .into()
            },
        );
        return (alerts, facts);
    }
    let Some(b) = state.backups.as_deref() else {
        return (alerts, facts);
    };
    if let Ok(a) = backup::archiver(b).await {
        if let Some(detail) = stalled(&a, OffsetDateTime::now_utc()) {
            alert("WalArchiveStalled", detail);
        }
        facts.archiver = Some(a);
    }
    if let Ok(schedule) = cfg.backup.policy.base_backup.parse::<Schedule>() {
        let missing = |listed: &Option<(std::time::Instant, Vec<BaseBackup>)>| {
            let (_, list) = listed.as_ref()?;
            missed(list, &schedule, OffsetDateTime::now_utc())
        };
        // While it's missed, look again every round: a backup clears it.
        let stale = kept
            .listed
            .as_ref()
            .is_none_or(|(at, _)| at.elapsed() >= LIST_EVERY);
        if (stale || missing(&kept.listed).is_some())
            && let Ok(list) = backup::list(b).await
        {
            kept.listed = Some((std::time::Instant::now(), list));
        }
        if let Some(detail) = missing(&kept.listed) {
            alert("BaseBackupMissed", detail);
        }
    }
    // However it ran: on schedule, or by hand.
    if let Some((ok, at, payload)) = verification(b).await {
        if !ok {
            alert("BackupVerifyFailed", verify_failed(&payload));
        }
        facts.verified = Some((ok, at));
    }
    (alerts, facts)
}

/// The tunnel's alert, from whether the hooks listener answers `/healthz`
/// and `cloudflared`'s `/ready` (connected to Cloudflare's edge). The
/// watchdog stopping `cloudflared` for a failing hooks listener is its own
/// alert: the tunnel's other connectors carry this node's share meanwhile.
fn tunnel(watchdog: bool, hooks: bool, ready: bool) -> Option<(&'static str, String)> {
    if watchdog && !hooks {
        return Some((
            "TunnelStopped",
            "the hooks listener fails /healthz, so the watchdog stopped this node's cloudflared; the tunnel's other connectors carry its traffic".into(),
        ));
    }
    (!ready).then(|| {
        (
            "TunnelDown",
            "this node's cloudflared isn't connected to Cloudflare's edge".into(),
        )
    })
}

/// A certificate, and what to do about it ending.
type Kind = (&'static str, &'static str);

const SECURE_BOOT: Kind = (
    "this image's Secure Boot certificate",
    "past it the node admits no upgrade, so upgrade before then to a release whose image trusts a new one",
);
const ETCD_PEER: Kind = (
    "etcd's peer certificate",
    "`anastroctl cluster bundle renew-etcd`, then `anastroctl cluster unseal`",
);
const ETCD_CA: Kind = (
    "etcd's CA",
    "roll it over with `anastroctl cluster bundle etcd-ca prepare`, `activate` and `finish`, unsealing every node after each",
);

/// When each certificate in `pem` ends.
fn ends(kind: Kind, pem: &[u8]) -> Vec<(Kind, OffsetDateTime)> {
    x509_cert::Certificate::load_pem_chain(pem)
        .unwrap_or_default()
        .iter()
        .map(|c| {
            let end = c.tbs_certificate.validity.not_after.to_system_time();
            (kind, OffsetDateTime::from(end))
        })
        .collect()
}

/// The certificates that end within `EXPIRING`, or have ended.
fn expiring(certs: &[(Kind, OffsetDateTime)], now: OffsetDateTime) -> Option<String> {
    let soon: Vec<String> = certs
        .iter()
        .filter(|(_, end)| *end - now < EXPIRING)
        .map(|((what, fix), end)| {
            if *end <= now {
                format!("{what} expired at {}: {fix}", show(Some(*end)))
            } else {
                format!(
                    "{what} expires at {} (in {} days): {fix}",
                    show(Some(*end)),
                    (*end - now).whole_days()
                )
            }
        })
        .collect();
    (!soon.is_empty()).then(|| soon.join("; "))
}

/// The stores the config uses: for backups, the filesystem and Pi Durable's
/// payloads.
fn in_use(cfg: &Config) -> BTreeSet<&str> {
    [
        (cfg.backup.enabled, &cfg.backup.store),
        (cfg.filesystem.enabled, &cfg.filesystem.store),
        (cfg.pidurable.enabled, &cfg.pidurable.payload_store),
    ]
    .into_iter()
    .filter(|(on, _)| *on)
    .filter_map(|(_, store)| store.as_deref())
    .collect()
}

/// Each store that didn't answer, and why.
fn unreachable(down: &[(String, String)]) -> Option<String> {
    let each: Vec<String> = down
        .iter()
        .map(|(name, why)| {
            format!(
                "storage.{name} doesn't answer: {why} (`anastroctl cluster storage test {name}`)"
            )
        })
        .collect();
    (!each.is_empty()).then(|| each.join("; "))
}

/// The last DWFS GC pass recorded (§13.12): when it finished, and its report.
async fn last_gc(b: &Backups) -> Option<(Option<OffsetDateTime>, Value)> {
    let out = verify::query(
        b,
        Path::new(&b.pg_socket),
        "anastro",
        "select coalesce(extract(epoch from last_gc_at)::text, ''), \
         coalesce(last_gc::text, 'null') from dwfs.state",
    )
    .await
    .ok()?;
    let (at, report) = out.trim().split_once('|')?;
    Some((verify::epoch(at), serde_json::from_str(report).ok()?))
}

/// A workspace behind on its uploads by more than [`UNPORTABLE`], as its
/// host reports it.
struct Behind {
    machine: String,
    node: String,
    secs: i64,
}

/// The machines (not destroyed) whose workspaces are over [`UNPORTABLE`]
/// behind, furthest first.
async fn unportable(b: &Backups) -> Option<Vec<Behind>> {
    let out = verify::query(
        b,
        Path::new(&b.pg_socket),
        "anastro",
        &format!(
            "select extract(epoch from now() - m.unportable_since)::bigint, coalesce(h.node, ''), m.name \
             from machines.machines m left join machines.hosts h on h.id = m.host_id \
             where m.destroyed_at is null and m.unportable_since < now() - interval '{} seconds' \
             order by m.unportable_since",
            UNPORTABLE.whole_seconds()
        ),
    )
    .await
    .ok()?;
    Some(
        out.lines()
            .filter_map(|l| {
                let mut f = l.splitn(3, '|');
                Some(Behind {
                    secs: f.next()?.parse().ok()?,
                    node: f.next()?.to_owned(),
                    machine: f.next()?.to_owned(),
                })
            })
            .collect(),
    )
}

fn lagging(behind: &[Behind]) -> Option<String> {
    let worst = behind.first()?;
    let on = match worst.node.as_str() {
        "" => String::new(),
        n => format!(" on {n}"),
    };
    let more = match behind.len() - 1 {
        0 => String::new(),
        n => format!("; {n} more over {} min", UNPORTABLE.whole_minutes()),
    };
    Some(format!(
        "machine {}'s workspace{on} is {} min behind on its uploads: if its host were lost now, it would resume that far back{more} (dwfsd's logs on the host say why)",
        worst.machine,
        worst.secs / 60
    ))
}

/// No GC pass has finished `LATE` after one was due (or, with none recorded,
/// `LATE` after `since`), or the last one had errors.
fn gc_stalled(
    last: Option<OffsetDateTime>,
    report: &Value,
    schedule: &Schedule,
    since: OffsetDateTime,
    now: OffsetDateTime,
) -> Option<String> {
    let Some(last) = last else {
        return (now - since > LATE).then(|| {
            "no DWFS GC pass has finished yet, an hour after this node first found none (schedd's logs on its leader say why)"
                .into()
        });
    };
    let due = schedule.next_after(last);
    if now > due + LATE {
        return Some(format!(
            "no DWFS GC pass has finished since {}; the next was due at {} (schedd's logs on its leader say why)",
            show(Some(last)),
            show(Some(due))
        ));
    }
    let errors: Vec<&str> = ["orgs", "deleted_orgs"]
        .iter()
        .flat_map(|k| report[k].as_array().into_iter().flatten())
        .flat_map(|o| o["errors"].as_array().into_iter().flatten())
        .filter_map(Value::as_str)
        .collect();
    let first = errors.first()?;
    Some(format!(
        "the last DWFS GC pass, at {}, had {} error{}, the first: {first} (`anastroctl cluster fs gc` shows them, `--now` runs another)",
        show(Some(last)),
        errors.len(),
        if errors.len() == 1 { "" } else { "s" }
    ))
}

/// Archiving fails, and hasn't worked for `STALLED`.
fn stalled(a: &WalArchiver, now: OffsetDateTime) -> Option<String> {
    let failed = a.last_failed_time?;
    if a.last_archived_time
        .is_some_and(|t| t >= failed || now - t < STALLED)
    {
        return None;
    }
    Some(format!(
        "WAL hasn't archived since {}: {} keeps failing (journalctl -u postgresql or patroni)",
        show(a.last_archived_time),
        a.last_failed_wal.as_deref().unwrap_or("a segment")
    ))
}

/// The base backup after the newest was due over `LATE` ago.
fn missed(list: &[BaseBackup], schedule: &Schedule, now: OffsetDateTime) -> Option<String> {
    let Some(newest) = list.iter().filter_map(|b| b.finished).max() else {
        return Some(
            "the store holds no base backup: run `anastroctl cluster backup now`, or point-in-time restore covers nothing"
                .into(),
        );
    };
    let due = schedule.next_after(newest);
    (now > due + LATE).then(|| {
        format!(
            "the newest base backup finished at {}; the next was due at {}",
            show(Some(newest)),
            show(Some(due))
        )
    })
}

/// The latest verification, from the events: whether it passed, when, and
/// what it found.
async fn verification(b: &Backups) -> Option<(bool, OffsetDateTime, Value)> {
    let out = verify::query(
        b,
        Path::new(&b.pg_socket),
        "anastro",
        "select type, extract(epoch from created_at), payload::text from core.events \
         where type in ('backup.verified', 'backup.verify_failed') order by id desc limit 1",
    )
    .await
    .ok()?;
    let mut fields = out.trim().splitn(3, '|');
    let (kind, at, payload) = (fields.next()?, fields.next()?, fields.next()?);
    Some((
        kind == "backup.verified",
        verify::epoch(at)?,
        serde_json::from_str(payload).ok()?,
    ))
}

/// What a failed verification found.
fn verify_failed(v: &Value) -> String {
    let failed: Vec<String> = v["checks"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|c| c["ok"] == false)
        .map(|c| {
            format!(
                "{}: {}",
                c["name"].as_str().unwrap_or(""),
                c["detail"].as_str().unwrap_or("")
            )
        })
        .collect();
    format!(
        "the last verification, on {}, of {} failed: {}",
        v["node"].as_str().unwrap_or("?"),
        v["backup"].as_str().unwrap_or("the newest base backup"),
        failed.join("; ")
    )
}

/// Each etcd member, and whether it answers healthy; none if the local
/// member can't list them.
async fn etcd_health(cfg: &Config) -> Vec<(String, bool)> {
    let http = etcd::http();
    let Ok(listed) = etcd::list(&http, etcd::LOCAL).await else {
        return Vec::new();
    };
    let mut health = Vec::new();
    for m in etcd::named(&listed, &etcd::peers(cfg)) {
        let mut up = false;
        for url in &m.client_urls {
            let h: Option<Value> = async {
                http.get(format!("{url}/health"))
                    .send()
                    .await
                    .ok()?
                    .json()
                    .await
                    .ok()
            }
            .await;
            up |= h.is_some_and(|h| h["health"] == "true");
        }
        health.push((m.name, up));
    }
    health
}

/// One more member down and etcd loses quorum.
fn quorum(members: &[(String, bool)]) -> Option<String> {
    let down: Vec<&str> = members
        .iter()
        .filter(|(_, up)| !up)
        .map(|(name, _)| name.as_str())
        .collect();
    let healthy = members.len() - down.len();
    (!down.is_empty() && healthy <= members.len() / 2 + 1).then(|| {
        format!(
            "{healthy} of {} etcd members are healthy ({} down): one more and the cluster stops",
            members.len(),
            down.join(", ")
        )
    })
}

/// The alerts raised and not cleared since, round to round.
#[derive(Debug, Default)]
struct Raised {
    names: BTreeSet<String>,
    /// Whether `names` has been taken from the events since machined
    /// started (or needn't be, off the primary).
    seeded: bool,
}

/// What a round raised and cleared, to log and export.
#[derive(Debug, Default)]
struct Changes {
    raised: Vec<Alert>,
    cleared: Vec<Alert>,
}

/// Where the primary writes each alert raised or cleared as an event.
trait Events {
    /// Whether it did.
    async fn record(&mut self, kind: &str, a: &Alert) -> bool;
}

impl Events for &NodeState {
    async fn record(&mut self, kind: &str, a: &Alert) -> bool {
        record(self, kind, a).await
    }
}

impl Raised {
    /// One round's alerts. On the primary, each raise and clear is an event,
    /// and one that couldn't be written is tried again next round.
    async fn round(
        &mut self,
        alerts: &[Alert],
        primary: bool,
        events: &mut impl Events,
    ) -> Changes {
        let mut changes = Changes::default();
        let names: BTreeSet<&str> = alerts.iter().map(|a| a.name.as_str()).collect();
        let mut next = BTreeSet::new();
        for a in alerts {
            if next.contains(&a.name) {
                continue;
            }
            if self.names.contains(&a.name) || !primary || events.record("alert.raised", a).await {
                if !self.names.contains(&a.name) {
                    changes.raised.push(a.clone());
                }
                next.insert(a.name.clone());
            }
        }
        for name in self.names.iter().filter(|n| !names.contains(n.as_str())) {
            let a = Alert {
                name: name.clone(),
                detail: String::new(),
            };
            if !primary || events.record("alert.cleared", &a).await {
                changes.cleared.push(a);
            } else {
                next.insert(name.clone());
            }
        }
        self.names = next;
        changes
    }
}

/// On the primary: the alerts whose latest event raised them, or `None` if
/// the events can't be read yet.
async fn still_raised(state: &NodeState) -> Option<BTreeSet<String>> {
    let Some(b) = state.backups.as_deref() else {
        return Some(BTreeSet::new());
    };
    let sql = "select distinct on (subject) subject, type from core.events \
               where subject like 'alert:%' and type in ('alert.raised', 'alert.cleared') \
               order by subject, id desc";
    match verify::query(b, Path::new(&b.pg_socket), "anastro", sql).await {
        Ok(rows) => Some(latest(&rows)),
        Err(e) => {
            tracing::debug!(error = ?e.detail, "reading the raised alerts");
            None
        }
    }
}

/// From `subject|type` rows of alert events, oldest first: the alerts whose
/// last row raised them.
fn latest(rows: &str) -> BTreeSet<String> {
    let mut last = std::collections::BTreeMap::new();
    for row in rows.lines() {
        if let Some((subject, kind)) = row.trim().split_once('|')
            && let Some(name) = subject.strip_prefix("alert:")
        {
            last.insert(name, kind);
        }
    }
    last.into_iter()
        .filter(|&(_, kind)| kind == "alert.raised")
        .map(|(name, _)| name.to_string())
        .collect()
}

/// Record an alert raised or cleared, on this node: the primary.
async fn record(state: &NodeState, kind: &str, a: &Alert) -> bool {
    let Some(b) = state.backups.as_deref() else {
        return true;
    };
    let payload = serde_json::json!({ "node": state.node, "detail": a.detail }).to_string();
    let sql = format!(
        "insert into core.events (type, subject, payload) values ('{kind}', 'alert:{}', '{}'::jsonb)",
        a.name,
        payload.replace('\'', "''")
    );
    match verify::query(b, Path::new(&b.pg_socket), "anastro", &sql).await {
        Ok(_) => true,
        Err(e) => {
            tracing::debug!(error = ?e.detail, kind, "recording an alert");
            false
        }
    }
}

fn show(t: Option<OffsetDateTime>) -> String {
    t.and_then(|t| t.replace_nanosecond(0).ok()?.format(&Rfc3339).ok())
        .unwrap_or_else(|| "never".into())
}

#[cfg(test)]
mod tunnel_tests {
    use super::tunnel;

    #[test]
    fn the_tunnel_is_down_unless_the_watchdog_stopped_it() {
        let name = |watchdog, hooks, ready| tunnel(watchdog, hooks, ready).map(|(n, _)| n);
        assert_eq!(name(true, true, true), None);
        assert_eq!(name(true, true, false), Some("TunnelDown"));
        assert_eq!(name(false, false, false), Some("TunnelDown"));
        assert_eq!(name(false, false, true), None);
        // Stopped on purpose: said as such, not as the tunnel being down.
        assert_eq!(name(true, false, false), Some("TunnelStopped"));
        assert_eq!(name(true, false, true), Some("TunnelStopped"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(t: &str) -> OffsetDateTime {
        OffsetDateTime::parse(t, &Rfc3339).unwrap()
    }

    #[test]
    fn archiving_stalls_once_it_has_failed_for_five_minutes() {
        let now = at("2026-11-06T12:00:00Z");
        let a = |archived: Option<&str>, failed: Option<&str>| WalArchiver {
            last_archived_wal: None,
            last_archived_time: archived.map(at),
            failed_count: 1,
            last_failed_wal: Some("000000010000000000000009".into()),
            last_failed_time: failed.map(at),
        };
        assert!(stalled(&a(Some("2026-11-06T11:59:00Z"), None), now).is_none());
        assert!(
            stalled(
                &a(Some("2026-11-06T11:58:00Z"), Some("2026-11-06T11:59:00Z")),
                now
            )
            .is_none()
        );
        assert!(
            stalled(
                &a(Some("2026-11-06T11:50:00Z"), Some("2026-11-06T11:40:00Z")),
                now
            )
            .is_none()
        );
        let s = stalled(
            &a(Some("2026-11-06T11:50:00Z"), Some("2026-11-06T11:59:00Z")),
            now,
        )
        .unwrap();
        assert!(
            s.contains("since 2026-11-06T11:50:00Z: 000000010000000000000009"),
            "{s}"
        );
        assert!(stalled(&a(None, Some("2026-11-06T11:59:00Z")), now).is_some());
    }

    #[test]
    fn quorum_is_at_risk_when_one_more_member_down_loses_it() {
        let members = |up: &[bool]| -> Vec<(String, bool)> {
            up.iter()
                .enumerate()
                .map(|(i, up)| (format!("cp{}", i + 1), *up))
                .collect()
        };
        assert!(quorum(&members(&[true, true, true])).is_none());
        let q = quorum(&members(&[true, false, true])).unwrap();
        assert!(
            q.starts_with("2 of 3 etcd members are healthy (cp2 down)"),
            "{q}"
        );
        assert!(quorum(&members(&[true, false, true, true, true])).is_none());
        assert!(quorum(&members(&[true, false, false, true, true])).is_some());
        assert!(quorum(&[]).is_none());
    }

    #[test]
    fn a_base_backup_is_missed_an_hour_after_it_was_due() {
        let daily: Schedule = "daily 03:15".parse().unwrap();
        let b = |t: &str| BaseBackup {
            name: "base".into(),
            finished: Some(at(t)),
            compressed_size: None,
            uncompressed_size: None,
        };
        let list = [b("2026-11-05T03:16:00Z")];
        assert!(missed(&list, &daily, at("2026-11-06T04:00:00Z")).is_none());
        let m = missed(&list, &daily, at("2026-11-06T04:16:00Z")).unwrap();
        assert!(m.contains("next was due at 2026-11-06T03:15:00Z"), "{m}");
        assert!(missed(&[], &daily, at("2026-11-06T04:00:00Z")).is_some());
    }

    #[test]
    fn a_certificate_is_expiring_thirty_days_before_it_ends() {
        let pem = include_bytes!("../../../../nix/dev/secureboot/public/db.crt");
        let certs = ends(SECURE_BOOT, pem);
        assert_eq!(certs.len(), 1);
        assert_eq!(certs[0].1, at("2036-11-02T21:56:07Z"));
        assert!(expiring(&certs, at("2036-10-01T00:00:00Z")).is_none());
        let soon = expiring(&certs, at("2036-10-10T00:00:00Z")).unwrap();
        assert!(
            soon.starts_with(
                "this image's Secure Boot certificate expires at 2036-11-02T21:56:07Z (in 23 days)"
            ),
            "{soon}"
        );
        let gone = expiring(&certs, at("2036-12-01T00:00:00Z")).unwrap();
        assert!(gone.contains("expired at 2036-11-02T21:56:07Z"), "{gone}");

        // A rollover's trust holds both CAs; each is checked.
        let both = [pem.as_slice(), pem.as_slice()].concat();
        let mut certs = ends(ETCD_CA, &both);
        assert_eq!(certs.len(), 2);
        certs.push((ETCD_PEER, at("2037-01-01T00:00:00Z")));
        let soon = expiring(&certs, at("2036-12-15T00:00:00Z")).unwrap();
        assert_eq!(soon.matches("etcd's CA expired").count(), 2, "{soon}");
        assert!(
            soon.contains("etcd's peer certificate expires at"),
            "{soon}"
        );
        assert!(soon.contains("renew-etcd"), "{soon}");
        assert!(ends(ETCD_PEER, b"not a certificate").is_empty());
    }

    #[test]
    fn the_stores_probed_are_the_ones_in_use() {
        let cfg = |extra: &str| -> Config {
            toml::from_str(&format!(
                r#"
                [cluster]
                name = "prod"
                id = "c_1"
                control_plane = ["cp1"]
                [storage.backups]
                provider = "r2"
                account_id = "a"
                bucket = "b"
                [storage.workspaces]
                provider = "local"
                path = "/var/lib/anastro-objects/ws"
                [storage.old]
                provider = "local"
                path = "/var/lib/anastro-objects/old"
                read_only = true
                {extra}
                "#
            ))
            .unwrap()
        };
        assert!(in_use(&cfg("")).is_empty());
        let both = cfg(
            "[backup]\nenabled = true\nstore = \"backups\"\n[filesystem]\nenabled = true\nstore = \"workspaces\"\n[pidurable]\npayload_store = \"workspaces\"",
        );
        assert_eq!(in_use(&both), BTreeSet::from(["backups", "workspaces"]));
        let off = cfg("[backup]\nenabled = false\nstore = \"backups\"");
        assert!(in_use(&off).is_empty());

        assert!(unreachable(&[]).is_none());
        let u = unreachable(&[("backups".into(), "403 Forbidden".into())]).unwrap();
        assert_eq!(
            u,
            "storage.backups doesn't answer: 403 Forbidden (`anastroctl cluster storage test backups`)"
        );
    }

    #[test]
    fn names_the_workspace_furthest_behind() {
        assert_eq!(lagging(&[]), None);
        let b = |machine: &str, node: &str, secs| Behind {
            machine: machine.into(),
            node: node.into(),
            secs,
        };
        let one = lagging(&[b("auth-repro", "w1", 1500)]).unwrap();
        assert!(
            one.starts_with("machine auth-repro's workspace on w1 is 25 min behind"),
            "{one}"
        );
        assert!(!one.contains("more"), "{one}");
        let three = lagging(&[b("a", "", 3600), b("b", "w1", 1000), b("c", "w2", 950)]).unwrap();
        assert!(
            three.starts_with("machine a's workspace is 60 min behind"),
            "{three}"
        );
        assert!(three.contains("; 2 more over 15 min"), "{three}");
    }

    #[test]
    fn gc_stalls_an_hour_after_a_pass_was_due_or_when_the_last_had_errors() {
        let daily: Schedule = "daily 04:30".parse().unwrap();
        let ok = serde_json::json!({ "orgs": [{ "errors": [] }], "deleted_orgs": [] });
        let last = Some(at("2026-11-05T04:31:00Z"));
        let start = at("2026-11-01T00:00:00Z");
        assert!(gc_stalled(last, &ok, &daily, start, at("2026-11-06T05:00:00Z")).is_none());
        let s = gc_stalled(last, &ok, &daily, start, at("2026-11-06T05:31:00Z")).unwrap();
        assert!(
            s.contains("since 2026-11-05T04:31:00Z; the next was due at 2026-11-06T04:30:00Z"),
            "{s}"
        );

        let failed = serde_json::json!({
            "orgs": [{ "errors": ["deleting a pack: 503"] }, { "errors": [] }],
            "deleted_orgs": [{ "errors": ["listing: timeout"] }],
        });
        let s = gc_stalled(last, &failed, &daily, start, at("2026-11-05T05:00:00Z")).unwrap();
        assert!(
            s.contains("had 2 errors, the first: deleting a pack: 503"),
            "{s}"
        );

        // None recorded: an hour after this node first found none.
        let none = serde_json::Value::Null;
        let first = at("2026-11-06T12:00:00Z");
        assert!(gc_stalled(None, &none, &daily, first, at("2026-11-06T12:59:00Z")).is_none());
        assert!(gc_stalled(None, &none, &daily, first, at("2026-11-06T13:01:00Z")).is_some());
    }

    /// A round on the primary whose events all write, to `events` as
    /// `subject|type` rows.
    async fn primary_round(
        raised: &mut Raised,
        events: &mut Vec<String>,
        names: &[&str],
    ) -> Changes {
        let alerts: Vec<Alert> = names
            .iter()
            .map(|n| Alert {
                name: (*n).into(),
                detail: "why".into(),
            })
            .collect();
        raised.round(&alerts, true, events).await
    }

    impl Events for Vec<String> {
        async fn record(&mut self, kind: &str, a: &Alert) -> bool {
            self.push(format!("alert:{}|{kind}", a.name));
            true
        }
    }

    fn names(alerts: &[Alert]) -> Vec<&str> {
        alerts.iter().map(|a| a.name.as_str()).collect()
    }

    #[tokio::test]
    async fn a_restart_on_the_primary_takes_what_is_raised_from_the_events() {
        let mut events = Vec::new();
        let mut before = Raised {
            names: latest(""),
            seeded: true,
        };
        let c = primary_round(
            &mut before,
            &mut events,
            &["BackupsDisabled", "EtcdQuorumAtRisk"],
        )
        .await;
        assert_eq!(names(&c.raised), ["BackupsDisabled", "EtcdQuorumAtRisk"]);
        let all = ["BackupsDisabled", "EtcdQuorumAtRisk", "WalArchiveStalled"];
        let c = primary_round(&mut before, &mut events, &all).await;
        assert_eq!(names(&c.raised), ["WalArchiveStalled"]);
        let c = primary_round(&mut before, &mut events, &all[..2]).await;
        assert_eq!(names(&c.cleared), ["WalArchiveStalled"]);
        assert_eq!(events.len(), 4);

        // machined restarts: what's still raised isn't raised (nor exported)
        // again, what went while it was down is cleared, and what was
        // cleared is raised anew.
        let mut after = Raised {
            names: latest(&events.join("\n")),
            seeded: true,
        };
        let c = primary_round(
            &mut after,
            &mut events,
            &["BackupsDisabled", "WalArchiveStalled"],
        )
        .await;
        assert_eq!(names(&c.raised), ["WalArchiveStalled"]);
        assert_eq!(names(&c.cleared), ["EtcdQuorumAtRisk"]);
        assert_eq!(
            events[4..],
            [
                "alert:WalArchiveStalled|alert.raised",
                "alert:EtcdQuorumAtRisk|alert.cleared"
            ]
        );
        let c = primary_round(
            &mut after,
            &mut events,
            &["BackupsDisabled", "WalArchiveStalled"],
        )
        .await;
        assert!(c.raised.is_empty() && c.cleared.is_empty());
        assert_eq!(events.len(), 6);
    }

    #[test]
    fn the_latest_event_of_each_alert_says_whether_it_is_raised() {
        // As psql -tA prints `distinct on (subject)`, and a full history.
        assert_eq!(
            latest("alert:BackupsDisabled|alert.raised\nalert:WalArchiveStalled|alert.cleared\n"),
            BTreeSet::from(["BackupsDisabled".to_string()])
        );
        let history = "alert:A|alert.raised\nalert:B|alert.raised\nalert:A|alert.cleared\nalert:A|alert.raised\nalert:B|alert.cleared";
        assert_eq!(latest(history), BTreeSet::from(["A".to_string()]));
        assert!(latest("").is_empty());
        assert!(latest("other|alert.raised").is_empty());
    }
}
