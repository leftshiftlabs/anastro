//! Node operations over `anastro/node/1` (§5.4).

use anastro_api_types::{
    BackupStatus, BackupVerification, BaseBackup, EtcdMember, HealthStatus, LogEntry, NodeHealth,
    NodeVersion, PgUpgradeCutover, PgUpgradePlan, PgUpgradeRequest, PgUpgradeStatus, PgUpgradeStep,
    PgUpgradeStepRequest, PgUpgradeStepResult, PostgresMode, PostgresStatus, ResetRequest,
    ResetResult, RestoreRelease, RestoreRequest, RestoreResult, RestoreStep, ServiceInfo,
    Switchover, SwitchoverResult,
};
use anastro_iroh_transport::Method;
use anyhow::bail;
use http_body_util::BodyExt;
use time::format_description::well_known::Rfc3339;

use crate::drain;
use crate::remote::Session;

fn decode_health(response: &hyper::Response<hyper::body::Bytes>) -> anyhow::Result<NodeHealth> {
    serde_json::from_slice(response.body()).map_err(|_| {
        anyhow::anyhow!(
            "{}",
            crate::remote::problem(response.status().as_u16(), response.body())
        )
    })
}

/// Each node as its machined sees it, the version it runs, and what its apid
/// answers. False if a node is degraded or can't be reached.
pub async fn status(session: &Session, nodes: &[String]) -> anyhow::Result<bool> {
    let nodes = session.nodes(nodes)?;
    let checks = nodes.iter().map(|node| async {
        let name = Some(node.name.as_str());
        // Degraded health returns 503 with a useful NodeHealth body. Decode it
        // too, so the failing services and alerts remain visible.
        let response = session.get_node(node, "/v1/health").await?;
        let health = decode_health(&response)?;
        let healthy = response.status().is_success()
            && health.status == HealthStatus::Ok
            && health.failing.is_empty();
        let version = session
            .call_node::<NodeVersion>(name, Method::GET, "/v1/version", None)
            .await
            .map(|v| (v.version, v.git_sha.unwrap_or_else(|| "-".into())))
            .unwrap_or_else(|_| ("-".into(), "-".into()));
        // apid isn't reached with a key it doesn't know, or when it's down:
        // machined's view says which.
        let api = match session.client(node, anastro_iroh_transport::API_ALPN).await {
            Ok(client) => client
                .get("/healthz")
                .await
                .ok()
                .map(|r| r.status().is_success()),
            Err(_) => None,
        };
        anyhow::Ok((health, healthy, version, api))
    });
    let results = futures::future::join_all(checks).await;
    let mut ok = true;
    println!(
        "{:<8} {:<9} {:<10} {:<9} GIT",
        "NODE", "STATE", "VERSION", "API"
    );
    for (node, result) in nodes.iter().zip(results) {
        match result {
            Ok((h, healthy, (version, git), api)) => {
                ok &= healthy && api != Some(false);
                let api = match api {
                    Some(true) => "ok",
                    Some(false) => "degraded",
                    None => "-",
                };
                let state = if healthy { "ok" } else { "degraded" };
                if healthy {
                    println!("{:<8} {state:<9} {version:<10} {api:<9} {git}", node.name);
                } else {
                    println!(
                        "{:<8} {state:<9} {version:<10} {api:<9} {git} failing: {}",
                        node.name,
                        h.failing.join(", ")
                    );
                }
                for a in &h.alerts {
                    println!("  alert {}: {}", a.name, a.detail);
                }
            }
            Err(e) => {
                ok = false;
                println!("{:<8} error: {e:#}", node.name);
            }
        }
    }
    Ok(ok)
}

pub async fn services(session: &Session, nodes: &[String]) -> anyhow::Result<bool> {
    let mut ok = true;
    println!(
        "{:<8} {:<10} {:<26} {:<20} {:<8} SINCE",
        "NODE", "SERVICE", "UNIT", "STATE", "PID"
    );
    for node in session.nodes(nodes)? {
        let services: Vec<ServiceInfo> = match session
            .call_node(Some(&node.name), Method::GET, "/v1/services", None)
            .await
        {
            Ok(s) => s,
            Err(e) => {
                ok = false;
                println!("{:<8} error: {e:#}", node.name);
                continue;
            }
        };
        for s in services {
            ok &= s.active_state == "active";
            println!(
                "{:<8} {:<10} {:<26} {:<20} {:<8} {}",
                node.name,
                s.name,
                s.unit,
                format!("{}/{}", s.active_state, s.sub_state),
                s.main_pid.map_or("-".into(), |p| p.to_string()),
                s.since
                    .map(|t| t.format(&Rfc3339))
                    .transpose()?
                    .unwrap_or_else(|| "-".into())
            );
        }
    }
    Ok(ok)
}

pub async fn restart(session: &Session, node: &str, service: &str) -> anyhow::Result<()> {
    let s: ServiceInfo = session
        .call_node(
            Some(node),
            Method::POST,
            &format!("/v1/services/{service}/restart"),
            None,
        )
        .await?;
    println!(
        "{node}: restarted {} ({}/{})",
        s.unit, s.active_state, s.sub_state
    );
    Ok(())
}

/// Print a service's journal; with `follow`, until interrupted.
pub async fn logs(
    session: &Session,
    node: &str,
    service: &str,
    lines: u32,
    follow: bool,
) -> anyhow::Result<()> {
    let mut body = session
        .stream_node(
            node,
            &format!("/v1/services/{service}/logs?lines={lines}&follow={follow}"),
        )
        .await?;
    let mut buf = String::new();
    while let Some(frame) = body.frame().await {
        let Ok(data) = frame?.into_data() else {
            continue;
        };
        buf.push_str(&String::from_utf8_lossy(&data));
        while let Some(end) = buf.find("\n\n") {
            let event: String = buf.drain(..end + 2).collect();
            if let Some(entry) = log_event(&event) {
                println!("{} {}", entry.time.format(&Rfc3339)?, entry.message);
            }
        }
    }
    Ok(())
}

/// A `log` Server-Sent Event's entry; `None` for keep-alives and other events.
fn log_event(event: &str) -> Option<LogEntry> {
    let mut kind = "message";
    let mut data = String::new();
    for line in event.lines() {
        if let Some(v) = line.strip_prefix("event:") {
            kind = v.trim();
        } else if let Some(v) = line.strip_prefix("data:") {
            data.push_str(v.strip_prefix(' ').unwrap_or(v));
        }
    }
    (kind == "log").then(|| serde_json::from_str(&data).ok())?
}

pub async fn postgres_status(session: &Session, node: Option<&str>) -> anyhow::Result<()> {
    let s: PostgresStatus = session
        .call_node(node, Method::GET, "/v1/postgres", None)
        .await?;
    println!(
        "{:<8} {:<13} {:<10} {:<9} LAG",
        "MEMBER", "ROLE", "STATE", "TIMELINE"
    );
    for m in s.members {
        println!(
            "{:<8} {:<13} {:<10} {:<9} {}",
            m.name,
            m.role,
            m.state,
            m.timeline.map_or("-".into(), |t| t.to_string()),
            m.lag_bytes.map_or("-".into(), |l| l.to_string())
        );
    }
    Ok(())
}

pub async fn switchover(
    session: &Session,
    node: Option<&str>,
    target: Option<String>,
) -> anyhow::Result<()> {
    let body = serde_json::to_value(Switchover { target })?;
    let r: SwitchoverResult = session
        .call_node(node, Method::POST, "/v1/postgres/switchover", Some(&body))
        .await?;
    match r.to {
        Some(to) => println!("switched over from {} to {to}", r.from),
        None => bail!(
            "Patroni accepted the switchover from {}, but no new leader is reported yet; check `anastroctl cluster postgres status`",
            r.from
        ),
    }
    Ok(())
}

pub async fn backup_status(session: &Session, node: Option<&str>) -> anyhow::Result<()> {
    let s: BackupStatus = session
        .call_node(node, Method::GET, "/v1/backups", None)
        .await?;
    match (&s.store, s.enabled) {
        (Some(store), true) => println!("backups on, to store {store} (asked {})", s.node),
        _ => println!("backups off (backup.enabled; asked {})", s.node),
    }
    if s.other_database == Some(true) {
        println!(
            "the store holds another database's base backups: this one takes none until it's restored from them"
        );
    }
    if !s.backups.is_empty() {
        println!("{:<32} {:<22} SIZE", "BASE BACKUP", "FINISHED");
    }
    for b in &s.backups {
        println!(
            "{:<32} {:<22} {}",
            b.name,
            b.finished
                .map(|t| t.replace_nanosecond(0).unwrap_or(t).format(&Rfc3339))
                .transpose()?
                .unwrap_or_else(|| "-".into()),
            b.compressed_size.map_or("-".into(), mib)
        );
    }
    if let Some(a) = s.archiver.filter(|_| s.primary) {
        println!(
            "WAL archive on {}: last {} at {}, {} failed",
            s.node,
            a.last_archived_wal.as_deref().unwrap_or("-"),
            a.last_archived_time
                .map(|t| t.format(&Rfc3339))
                .transpose()?
                .unwrap_or_else(|| "-".into()),
            a.failed_count
        );
    }
    Ok(())
}

/// Take a base backup on the Postgres primary.
pub async fn backup_now(session: &Session) -> anyhow::Result<()> {
    let status: PostgresStatus = session
        .call_node(None, Method::GET, "/v1/postgres", None)
        .await?;
    let primary = match status.mode {
        PostgresMode::Single => status.members.first(),
        PostgresMode::Ha => status.members.iter().find(|m| m.role == "leader"),
    }
    .map(|m| m.name.clone())
    .ok_or_else(|| anyhow::anyhow!("the cluster has no Postgres primary"))?;
    let b: BaseBackup = session
        .call_node(Some(&primary), Method::POST, "/v1/backups", None)
        .await?;
    println!(
        "{primary}: base backup {} ({})",
        b.name,
        b.compressed_size.map_or("-".into(), mib)
    );
    Ok(())
}

pub async fn etcd_members(session: &Session, node: Option<&str>) -> anyhow::Result<()> {
    let members: Vec<EtcdMember> = session
        .call_node(node, Method::GET, "/v1/etcd/members", None)
        .await?;
    println!("{:<8} {:<17} {:<8} PEER URLS", "NAME", "ID", "STARTED");
    for m in members {
        println!(
            "{:<8} {:<17} {:<8} {}",
            m.name,
            m.id,
            if m.started { "yes" } else { "no" },
            m.peer_urls.join(",")
        );
    }
    Ok(())
}

/// Remove `name`'s etcd member, asking the first other node that answers.
pub async fn etcd_remove_member(session: &Session, name: &str) -> anyhow::Result<()> {
    let path = format!("/v1/etcd/members/{name}");
    let mut last = None;
    for other in session.nodes(&[])?.into_iter().filter(|n| n.name != name) {
        match session
            .call_node::<EtcdMember>(Some(&other.name), Method::DELETE, &path, None)
            .await
        {
            Ok(m) => {
                println!("{}: removed etcd member {name} ({})", other.name, m.id);
                return Ok(());
            }
            Err(e) => last = Some(e.context(format!("asking {}", other.name))),
        }
    }
    Err(last.unwrap_or_else(|| anyhow::anyhow!("no other node to ask")))
}

pub enum PgUpgrade {
    Plan(u32),
    Start(u32),
    Status,
    Cutover,
    Rollback,
    Finish,
    Abort,
}

/// A Postgres major upgrade (§6.5): on the one node of a single-mode cluster,
/// or across every node of a Patroni cluster.
pub async fn pg_upgrade(session: &Session, cmd: PgUpgrade) -> anyhow::Result<()> {
    let path = "/v1/postgres/upgrade";
    let post = |sub: &'static str| format!("{path}/{sub}");
    if !matches!(cmd, PgUpgrade::Status) {
        let pg: PostgresStatus = session
            .call_node(None, Method::GET, "/v1/postgres", None)
            .await?;
        if pg.mode == PostgresMode::Ha {
            return pg_upgrade_ha(session, cmd).await;
        }
    }
    match cmd {
        PgUpgrade::Plan(to) => {
            if !pg_plan(session, None, to).await? {
                bail!("preflight failed");
            }
        }
        PgUpgrade::Start(to) => {
            let body = serde_json::to_value(PgUpgradeRequest { to, attempt: None })?;
            let s: PgUpgradeStatus = session
                .call_node(None, Method::POST, path, Some(&body))
                .await?;
            print_pg_upgrade(&s);
        }
        PgUpgrade::Status => {
            let s: PgUpgradeStatus = session.call_node(None, Method::GET, path, None).await?;
            print_pg_upgrade(&s);
        }
        PgUpgrade::Cutover | PgUpgrade::Rollback => {
            let sub = if matches!(cmd, PgUpgrade::Cutover) {
                "cutover"
            } else {
                "rollback"
            };
            let c: PgUpgradeCutover = session
                .call_node(None, Method::POST, &post(sub), None)
                .await?;
            println!(
                "writes moved from Postgres {} to {} at {}; they paused {} ms",
                c.from, c.to, c.lsn, c.pause_ms
            );
        }
        PgUpgrade::Finish | PgUpgrade::Abort => {
            let sub = if matches!(cmd, PgUpgrade::Finish) {
                "finish"
            } else {
                "abort"
            };
            let s: PgUpgradeStatus = session
                .call_node(None, Method::POST, &post(sub), None)
                .await?;
            print_pg_upgrade(&s);
        }
    }
    Ok(())
}

/// Print `node`'s preflight for an upgrade to `to`. Whether it passed.
async fn pg_plan(session: &Session, node: Option<&str>, to: u32) -> anyhow::Result<bool> {
    let p: PgUpgradePlan = session
        .call_node(
            node,
            Method::GET,
            &format!("/v1/postgres/upgrade/plan?to={to}"),
            None,
        )
        .await?;
    println!(
        "{}Postgres {} -> {}: {}",
        node.map(|n| format!("{n}: ")).unwrap_or_default(),
        p.from,
        p.to,
        if p.ok { "ready" } else { "not ready" }
    );
    for c in &p.checks {
        println!(
            "  {} {}: {}",
            if c.ok { "ok" } else { "FAILED" },
            c.name,
            c.detail
        );
    }
    Ok(p.ok)
}

/// A Patroni cluster's upgrade: green on every node, the first node's leading
/// it; a cutover or rollback is a step on each node in turn (§6.5).
async fn pg_upgrade_ha(session: &Session, cmd: PgUpgrade) -> anyhow::Result<()> {
    let path = "/v1/postgres/upgrade";
    let nodes: Vec<String> = session.nodes(&[])?.into_iter().map(|n| n.name).collect();
    let first = nodes
        .first()
        .ok_or_else(|| anyhow::anyhow!("no nodes in this context"))?
        .clone();
    match cmd {
        PgUpgrade::Plan(to) => {
            let mut ok = true;
            for n in &nodes {
                ok &= pg_plan(session, Some(n), to).await?;
            }
            if !ok {
                bail!("preflight failed");
            }
        }
        PgUpgrade::Start(to) => {
            for n in &nodes {
                if !pg_plan(session, Some(n), to).await? {
                    bail!("{n}: preflight failed");
                }
            }
            let body = serde_json::to_value(PgUpgradeRequest { to, attempt: None })?;
            let mut s: PgUpgradeStatus = session
                .call_node(Some(&first), Method::POST, path, Some(&body))
                .await?;
            let attempt = s.attempt.clone();
            println!(
                "{first}: Postgres {to} leads green ({})",
                attempt.as_deref().unwrap_or("-")
            );
            for n in &nodes[1..] {
                let body = serde_json::to_value(PgUpgradeRequest {
                    to,
                    attempt: attempt.clone(),
                })?;
                s = session
                    .call_node(Some(n), Method::POST, path, Some(&body))
                    .await
                    .map_err(|e| {
                        e.context(format!(
                            "{n}: joining green; `anastroctl cluster postgres upgrade abort` drops it"
                        ))
                    })?;
                println!("{n}: joined green, copying from {first}");
            }
            print_pg_upgrade(&s);
        }
        PgUpgrade::Status => unreachable!("the same in both modes"),
        PgUpgrade::Cutover | PgUpgrade::Rollback => {
            let forward = matches!(cmd, PgUpgrade::Cutover);
            let s: PgUpgradeStatus = session
                .call_node(Some(&first), Method::GET, path, None)
                .await?;
            let to = if forward { s.to } else { s.from }
                .ok_or_else(|| anyhow::anyhow!("no major upgrade under way"))?;
            // Before anything pauses.
            if forward && (s.tables == 0 || s.tables_ready < s.tables) {
                bail!(
                    "green has copied {} of {} tables: wait for `anastroctl cluster postgres upgrade status`",
                    s.tables_ready,
                    s.tables
                );
            }
            let on_every = |step| {
                futures::future::join_all(nodes.iter().map(move |n| pg_step(session, n, step, to)))
            };
            let started = std::time::Instant::now();
            let mut failed = Vec::new();
            let paused = on_every(PgUpgradeStep::Pause).await;
            print_steps(&paused, &mut failed);
            let sub = if forward { "cutover" } else { "rollback" };
            let c: anyhow::Result<PgUpgradeCutover> = if failed.is_empty() {
                session
                    .call_node(Some(&first), Method::POST, &format!("{path}/{sub}"), None)
                    .await
            } else {
                Err(anyhow::anyhow!("not every node paused"))
            };
            let c = match c {
                Ok(c) => c,
                Err(e) => {
                    print_steps(&on_every(PgUpgradeStep::Resume).await, &mut failed);
                    return Err(e.context("nothing changed: writes resumed where they were"));
                }
            };
            print_steps(&on_every(PgUpgradeStep::Move).await, &mut failed);
            print_steps(
                &[pg_step(session, &first, PgUpgradeStep::Open, to).await],
                &mut failed,
            );
            print_steps(&on_every(PgUpgradeStep::Resume).await, &mut failed);
            println!(
                "writes moved from Postgres {} to {} at {}; they paused {} ms",
                c.from,
                c.to,
                c.lsn,
                started.elapsed().as_millis()
            );
            if forward && failed.is_empty() {
                // Its machined restarts after resuming.
                let deadline = std::time::Instant::now() + std::time::Duration::from_secs(120);
                let followed = loop {
                    match pg_step(session, &first, PgUpgradeStep::Follow, to).await {
                        Err(_) if std::time::Instant::now() < deadline => {
                            tokio::time::sleep(std::time::Duration::from_secs(2)).await
                        }
                        r => break r,
                    }
                };
                print_steps(&[followed], &mut failed);
            }
            if !failed.is_empty() {
                bail!(
                    "{}; `anastroctl cluster postgres upgrade status` shows where it is",
                    failed.join("; ")
                );
            }
        }
        PgUpgrade::Finish | PgUpgrade::Abort => {
            let (sub, done) = if matches!(cmd, PgUpgrade::Finish) {
                ("finish", "dropped the old major")
            } else {
                ("abort", "dropped the new major")
            };
            let mut last = None;
            for n in &nodes {
                let s: PgUpgradeStatus = session
                    .call_node(Some(n), Method::POST, &format!("{path}/{sub}"), None)
                    .await
                    .map_err(|e| e.context(format!("{n}: {sub}")))?;
                println!("{n}: {done}");
                last = Some(s);
            }
            if let Some(s) = last {
                print_pg_upgrade(&s);
            }
        }
    }
    Ok(())
}

async fn pg_step(
    session: &Session,
    node: &str,
    step: PgUpgradeStep,
    to: u32,
) -> anyhow::Result<PgUpgradeStepResult> {
    let body = serde_json::to_value(PgUpgradeStepRequest { step, to })?;
    session
        .call_node(
            Some(node),
            Method::POST,
            "/v1/postgres/upgrade/step",
            Some(&body),
        )
        .await
        .map_err(|e| e.context(format!("{node}: {step:?}")))
}

fn print_steps(results: &[anyhow::Result<PgUpgradeStepResult>], failed: &mut Vec<String>) {
    for r in results {
        match r {
            Ok(r) => println!("{}: {}", r.node, r.actions.join(", ")),
            Err(e) => {
                eprintln!("{e:#}");
                failed.push(format!("{e:#}"));
            }
        }
    }
}

fn print_pg_upgrade(s: &PgUpgradeStatus) {
    match (s.from, s.to, s.phase) {
        (Some(from), Some(to), Some(phase)) => {
            let phase = match phase {
                anastro_api_types::PgUpgradePhase::Replicating => {
                    format!("Postgres {to} follows {from}")
                }
                anastro_api_types::PgUpgradePhase::CutOver => {
                    format!("cut over: writes go to {to}; {from} follows it for a rollback")
                }
            };
            println!("{phase}");
            println!(
                "  tables copied: {}/{}; lag: {}",
                s.tables_ready,
                s.tables,
                s.lag_bytes.map_or("-".into(), |l| format!("{l} bytes"))
            );
            for d in &s.differing {
                println!("  differs: {d}");
            }
        }
        _ => println!("Postgres {}; no major upgrade under way", s.active),
    }
}

/// Verify the newest base backup on `node`, by default the node the cluster
/// verifies on itself.
pub async fn verify(session: &Session, node: Option<String>) -> anyhow::Result<()> {
    let node = match node {
        Some(n) => n,
        None => {
            let status: PostgresStatus = session
                .call_node(None, Method::GET, "/v1/postgres", None)
                .await?;
            status
                .verifier()
                .ok_or_else(|| anyhow::anyhow!("no Postgres member to verify on"))?
                .to_owned()
        }
    };
    let v: BackupVerification = session
        .call_node(Some(&node), Method::POST, "/v1/backups/verify", None)
        .await?;
    println!(
        "{}: {} {}",
        v.node,
        v.backup.as_deref().unwrap_or("the newest base backup"),
        if v.ok {
            "passed verification"
        } else {
            "failed verification"
        }
    );
    for c in &v.checks {
        println!(
            "  {} {}: {}",
            if c.ok { "ok" } else { "FAILED" },
            c.name,
            c.detail
        );
    }
    if !v.ok {
        bail!("{}: the backup failed verification", v.node);
    }
    Ok(())
}

/// Replace the database with one restored from the backups store, on `node`.
/// In a Patroni cluster every node is held first, and released once `node`
/// leads the restored cluster; if the restore fails, each goes back to its
/// previous database.
pub async fn restore(
    session: &Session,
    node: &str,
    target_time: Option<time::OffsetDateTime>,
) -> anyhow::Result<()> {
    let first = hold(session, node).await?;
    let mut held = vec![node.to_owned()];
    if first.ha {
        for other in session.nodes(&[])? {
            if other.name == node {
                continue;
            }
            if let Err(e) = hold(session, &other.name).await {
                release_all(session, &held, true).await;
                return Err(e.context(format!("holding {}; released every node again", other.name)));
            }
            held.push(other.name);
        }
    }
    let body = serde_json::to_value(RestoreRequest { target_time })?;
    let r: RestoreResult = match session
        .call_node(Some(node), Method::POST, "/v1/backups/restore", Some(&body))
        .await
    {
        Ok(r) => r,
        Err(e) if first.ha => {
            release_all(session, &held, true).await;
            return Err(e.context("restore failed; every node is back on its previous database"));
        }
        Err(e) => return Err(e),
    };
    let to = match r.target_time {
        Some(t) => t.format(&Rfc3339)?,
        None => "the end of the archive".into(),
    };
    println!(
        "{}: restored {} to {to}; it writes on timeline {}",
        r.node, r.backup, r.timeline
    );
    release_all(session, &held[1..], false).await;
    Ok(())
}

async fn hold(session: &Session, node: &str) -> anyhow::Result<RestoreStep> {
    let step: RestoreStep = session
        .call_node(Some(node), Method::POST, "/v1/backups/restore/hold", None)
        .await?;
    if step.ha {
        println!("{node}: held: {}", step.actions.join(", "));
    }
    Ok(step)
}

async fn release_all(session: &Session, nodes: &[String], abort: bool) {
    let body = serde_json::to_value(RestoreRelease { abort }).expect("serializes");
    for node in nodes {
        let step: anyhow::Result<RestoreStep> = session
            .call_node(
                Some(node),
                Method::POST,
                "/v1/backups/restore/release",
                Some(&body),
            )
            .await;
        match step {
            Ok(step) => println!("{node}: released: {}", step.actions.join(", ")),
            Err(e) => eprintln!("{node}: not released: {e:#}"),
        }
    }
}

/// Reset `node` into maintenance mode (§9.4), drained first (§9.6). It comes
/// back cordoned, once it's given a config again.
pub async fn reset(
    session: &Session,
    node: &str,
    full: bool,
    force: bool,
    allow_stop: bool,
) -> anyhow::Result<()> {
    let body = serde_json::to_value(ResetRequest { full, force })?;
    let settings = drain::Settings::of_node(session, node).await?;
    let mut rollout = drain::Rollout::new(session, allow_stop);
    let drained = rollout.before_reboot(session, node, &settings).await?;
    let r: ResetResult = match session
        .call_node(Some(node), Method::POST, "/v1/reset", Some(&body))
        .await
    {
        Ok(r) => r,
        Err(e) => {
            rollout.cancel(session, node, drained).await;
            return Err(e);
        }
    };
    println!("{}: reset", r.node);
    for action in &r.actions {
        println!("  {action}");
    }
    let id = match &r.endpoint_id {
        Some(id) => format!("as endpoint {id}"),
        None => "as a new endpoint".into(),
    };
    println!(
        "{}: comes back in maintenance mode {id}; bring it back with `anastroctl cluster apply -n {} --maintenance <ticket>`, the ticket on its console",
        r.node, r.node
    );
    if drained == drain::Drained::Yes {
        println!(
            "{}: stays cordoned while it's away; `anastroctl cluster host uncordon {}` once it's back",
            r.node, r.node
        );
    }
    Ok(())
}

fn mib(bytes: u64) -> String {
    format!("{:.1} MiB", bytes as f64 / (1024.0 * 1024.0))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn degraded_health_keeps_its_checks_and_alerts() {
        let response = hyper::Response::builder()
            .status(503)
            .body(hyper::body::Bytes::from_static(
                br#"{
                "node":"cp1", "status":"degraded", "failing":["etcd-member"],
                "alerts":[{"name":"EtcdQuorumAtRisk","detail":"one peer down"}]
            }"#,
            ))
            .unwrap();
        let health = decode_health(&response).unwrap();
        assert_eq!(health.status, HealthStatus::Degraded);
        assert_eq!(health.failing, ["etcd-member"]);
        assert_eq!(health.alerts[0].name, "EtcdQuorumAtRisk");
    }

    #[test]
    fn health_errors_keep_the_api_problem_detail() {
        let response = hyper::Response::builder()
            .status(403)
            .body(hyper::body::Bytes::from_static(
                br#"{"detail":"not allowed"}"#,
            ))
            .unwrap();
        assert_eq!(
            decode_health(&response).unwrap_err().to_string(),
            "403: not allowed"
        );
    }

    #[test]
    fn reads_log_events() {
        let e = log_event(
            "event: log\ndata: {\"time\":\"2026-11-03T12:00:00Z\",\"priority\":6,\"message\":\"hi\"}\n\n",
        )
        .unwrap();
        assert_eq!(e.message, "hi");
        assert!(log_event(":\n\n").is_none());
        assert!(log_event("event: other\ndata: {}\n\n").is_none());
    }
}
