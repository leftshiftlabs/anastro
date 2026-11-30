//! Machines and hosts (§14.8, §9.6): `anastroctl machine …`, `anastroctl
//! machine exec`, `anastroctl cluster host …`, over the cluster API.

use std::process::ExitCode;

use anastro_api_types::machines::{
    BashEvent, BashResult, Checkpoint, CreateMachine, Environment, Host, Machine, MachineSnapshot,
    MachineState, OutputStream,
};
use anastro_iroh_transport::{API_ALPN, Method, build, header};
use anyhow::{Context as _, bail};
use clap::Subcommand;
use http_body_util::BodyExt;
use serde_json::json;
use time::format_description::well_known::Rfc3339;
use uuid::Uuid;

use crate::remote::{self, Session};

#[derive(Subcommand)]
pub enum MachineCmd {
    /// Create a machine in a project; it starts once it's placed on a host.
    Create {
        #[command(flatten)]
        project: crate::orgs::ProjectScope,
        /// Boot this Nix flake output instead of the project's default environment.
        #[arg(long)]
        nix: Option<String>,
        /// Use the macOS image on a dedicated Tart worker.
        #[arg(long, conflicts_with = "nix", hide = true)]
        macos: bool,
        /// Use the base Linux image instead of the project's default environment.
        #[arg(long, conflicts_with_all = ["nix", "macos"])]
        base: bool,
        /// Require a worker capability, e.g. xcode, gpu:cuda or usb:lab.
        #[arg(long = "capability", conflicts_with = "no_capabilities")]
        capabilities: Vec<String>,
        /// Override project capabilities with an empty list.
        #[arg(long)]
        no_capabilities: bool,
        #[arg(long)]
        name: Option<String>,
        #[arg(long)]
        cpus: Option<u32>,
        /// e.g. 4GiB.
        #[arg(long, value_parser = size)]
        memory: Option<u64>,
        /// e.g. 20GiB.
        #[arg(long, value_parser = size)]
        disk: Option<u64>,
        /// Attach it to this thread.
        #[arg(long)]
        thread: Option<Uuid>,
        /// A host taint it may land on, e.g. controlplane:trusted-only.
        #[arg(long = "toleration")]
        tolerations: Vec<String>,
        /// `KEY=VALUE` in every process's environment.
        #[arg(long = "env", value_parser = env_pair)]
        env: Vec<(String, String)>,
        /// Start from this snapshot (an `fs_id`) instead of an empty workspace.
        #[arg(long)]
        from: Option<String>,
    },
    /// Machines in the projects you can see.
    List {
        /// The project, by name (in the current org) or ID.
        #[arg(short = 'p', long, env = "ANASTRO_PROJECT")]
        project: Option<String>,
        /// pending, running, stopped, failed, …
        #[arg(long)]
        state: Option<String>,
        #[arg(long, conflicts_with = "unattached")]
        attached: bool,
        #[arg(long)]
        unattached: bool,
    },
    /// One machine, by ID or name.
    Get { machine: String },
    /// Keep a machine after its creating thread is archived, or allow expiry.
    Keep {
        machine: String,
        #[arg(long, default_value_t = true, action = clap::ArgAction::Set)]
        retained: bool,
    },
    /// Stop it and release its compute; it resumes on next use.
    SpinDown { machine: String },
    /// Start a stopped or failed machine again.
    Resume { machine: String },
    /// Delete it and its disk.
    #[command(alias = "rm")]
    Delete { machine: String },
    /// Run a command in a machine, and exit with its code.
    ///
    /// A stopped machine is resumed first.
    Exec {
        /// The machine's ID or name.
        machine: String,
        /// Run as `bash -lc <cmd>`.
        cmd: String,
        /// Don't checkpoint the machine's workspace after it. A committing
        /// call prints the head before and after (`fs_before`, `fs_after`)
        /// on stderr.
        #[arg(long)]
        no_commit: bool,
        /// Retrying with the same key returns the first run's result and
        /// never runs the command again.
        #[arg(long)]
        idempotency_key: Option<String>,
    },
    /// A login shell in a running machine (§15.3).
    ///
    /// Piped input is sent as it is, and the output printed until the shell
    /// exits.
    Shell {
        /// The machine's ID or name.
        machine: String,
    },
    /// Hand it to a thread.
    Attach {
        machine: String,
        #[arg(long)]
        thread: Uuid,
        /// Take it from the thread that holds it (project owners).
        #[arg(long)]
        force: bool,
    },
    /// Let go of it; it keeps running until it's spun down.
    Detach { machine: String },
    /// Snapshot its workspace now.
    Checkpoint { machine: String },
    /// Its snapshots, newest first.
    History {
        machine: String,
        #[arg(long, default_value_t = 50)]
        limit: i64,
    },
    /// Remount an earlier snapshot, on a new branch (the current one is kept).
    Restore { machine: String, fs_id: String },
    #[command(flatten)]
    Fs(crate::fs::SnapshotCmd),
    /// Move it to another host, live (§9.6, §13.7).
    ///
    /// It keeps running, its memory, disk and workspace carried over in one
    /// short pause. A move that fails leaves it running here and is tried
    /// once more.
    Move {
        machine: String,
        /// The host, by node name (default: any other with room).
        host: Option<String>,
        /// Checkpoint it, hand its workspace over and boot it there instead:
        /// its processes restart and its own disk stays behind.
        #[arg(long)]
        graceful: bool,
        /// If live moves fail, move it gracefully.
        #[arg(long)]
        allow_stop: bool,
        /// Return once it's asked for, rather than once it runs there.
        #[arg(long)]
        no_wait: bool,
        /// How long to wait for it to run on the new host, in seconds.
        #[arg(long, default_value_t = 600)]
        timeout: u64,
    },
    /// Send a signal to the commands running in it.
    Signal {
        machine: String,
        /// Number, e.g. 2 (SIGINT) or 9 (SIGKILL).
        #[arg(default_value_t = 2)]
        signal: i32,
    },
}

#[derive(Subcommand)]
pub enum HostsCmd {
    /// Hosts, their state and what their machines take.
    #[command(alias = "ls")]
    List,
    /// No new machine lands on it (taint draining:NoSchedule).
    Cordon { host: String },
    /// Let machines land on it again.
    Uncordon { host: String },
    /// Cordon it and move its machines to other hosts (§9.6).
    ///
    /// Each keeps running until another host has room for it, then
    /// live-moves there, `[machines.drain] parallel` at a time. One that
    /// can't live-move holds the drain; nothing is stopped without
    /// --allow-stop.
    Drain {
        host: String,
        /// Move them gracefully (checkpointed, booted there) instead.
        #[arg(long)]
        graceful: bool,
        /// A machine that can't live-move moves gracefully, and one with no
        /// room anywhere is stopped (it resumes on next use).
        #[arg(long)]
        allow_stop: bool,
        /// Return once the moves are asked for, rather than once they're done.
        #[arg(long)]
        no_wait: bool,
        /// How long to wait for the host to run no machines, in seconds.
        #[arg(long, default_value_t = 1800)]
        timeout: u64,
    },
    /// Remove a drained worker and revoke its enrollment. Control-plane membership stays.
    Remove {
        host: String,
        /// Detach stopped DWFS machines so they can resume elsewhere. Never discards local disks.
        #[arg(long)]
        detach_stopped: bool,
    },
    /// Permit a removed worker to enroll again using its signed configuration.
    Admit { node: String },
    /// Even out the hosts (§9.6).
    ///
    /// Live-moves machines, `[machines.drain] parallel` at a time per host,
    /// until no host's load is more than one machine's share above the mean.
    Rebalance {
        /// Return once it's asked for, rather than once it's done.
        #[arg(long)]
        no_wait: bool,
        /// How long to wait for it to finish, in seconds.
        #[arg(long, default_value_t = 1800)]
        timeout: u64,
    },
}

fn size(s: &str) -> Result<u64, String> {
    let s = s.trim();
    let split = s.find(|c: char| !c.is_ascii_digit()).unwrap_or(s.len());
    let (n, unit) = s.split_at(split);
    let n: u64 = n.parse().map_err(|_| format!("{s:?} is not a size"))?;
    let shift = match unit.trim().to_ascii_lowercase().as_str() {
        "" | "b" => 0,
        "k" | "kib" => 10,
        "m" | "mib" => 20,
        "g" | "gib" => 30,
        "t" | "tib" => 40,
        u => return Err(format!("unknown unit {u:?}: use KiB, MiB, GiB or TiB")),
    };
    n.checked_shl(shift)
        .filter(|v| v >> shift == n)
        .ok_or_else(|| format!("{s:?} is too large"))
}

fn env_pair(s: &str) -> Result<(String, String), String> {
    s.split_once('=')
        .map(|(k, v)| (k.to_owned(), v.to_owned()))
        .ok_or_else(|| "expected KEY=VALUE".into())
}

/// A machine by ID, or by name among the machines you can see.
pub(crate) async fn resolve(session: &Session, machine: &str) -> anyhow::Result<Uuid> {
    if let Ok(id) = machine.parse() {
        return Ok(id);
    }
    let all: Vec<Machine> = session
        .call(None, Method::GET, "/v1/machines", None)
        .await?;
    let found: Vec<&Machine> = all.iter().filter(|m| m.name == machine).collect();
    match found.as_slice() {
        [m] => Ok(m.id),
        [] => bail!("no machine named {machine:?}"),
        _ => bail!("{} machines are named {machine:?}; use its ID", found.len()),
    }
}

fn state(s: MachineState) -> String {
    serde_json::to_value(s)
        .ok()
        .and_then(|v| v.as_str().map(str::to_owned))
        .unwrap_or_default()
}

fn gib(bytes: u64) -> String {
    format!("{}GiB", bytes as f64 / f64::from(1 << 30))
}

fn print_machine(m: &Machine) -> anyhow::Result<()> {
    println!("id           {}", m.id);
    println!("name         {}", m.name);
    println!("project      {}", m.project);
    println!(
        "state        {} (desired {})",
        state(m.state),
        serde_json::to_value(m.desired_state)?
            .as_str()
            .unwrap_or("")
    );
    println!("host         {}", m.node.as_deref().unwrap_or("-"));
    if let Some(mv) = &m.moving {
        println!(
            "moving       {} -> {}{}{}",
            mv.from,
            mv.to.as_deref().unwrap_or("?"),
            if mv.live { " live" } else { "" },
            mv.waiting
                .as_deref()
                .map(|w| format!(" ({w})"))
                .unwrap_or_default()
        );
    }
    if let Some(l) = &m.last_move {
        println!(
            "last move    {} -> {} {}",
            l.from.as_deref().unwrap_or("?"),
            l.to.as_deref().unwrap_or("?"),
            match (l.live, l.pause_ms) {
                (true, Some(p)) => format!("live, paused {p} ms"),
                (true, None) => "live".into(),
                (false, _) => "graceful".into(),
            }
        );
    }
    println!(
        "environment  {}",
        match &m.environment {
            Environment::Base => "base".to_owned(),
            Environment::Macos => "macos".to_owned(),
            Environment::Nix { flake } => flake.clone(),
        }
    );
    println!(
        "resources    {} CPUs, {} memory, {} disk",
        m.resources.cpus,
        gib(m.resources.memory_bytes),
        gib(m.resources.disk_bytes)
    );
    println!(
        "thread       {}",
        m.thread.map_or("-".into(), |t| t.to_string())
    );
    println!("owner        {}", m.owner);
    println!(
        "created by   {} {}",
        serde_json::to_value(m.created_by.kind)?
            .as_str()
            .unwrap_or(""),
        m.created_by.id
    );
    println!("capabilities {}", m.capabilities.join(", "));
    println!("kept         {}", m.retained);
    println!("ip           {}", m.ip.as_deref().unwrap_or("-"));
    if let Some(w) = m.workspace {
        println!("workspace    {w}");
        println!(
            "branch       {}",
            m.branch.map_or("-".into(), |b| b.to_string())
        );
        println!("head         {}", m.head.as_deref().unwrap_or("-"));
    }
    if let Some(e) = &m.error {
        println!("error        {e}");
    }
    if let Some(t) = m.last_activity {
        println!("last active  {}", t.format(&Rfc3339)?);
    }
    println!("created      {}", m.created_at.format(&Rfc3339)?);
    Ok(())
}

pub async fn machine(session: &Session, org: Option<&str>, cmd: MachineCmd) -> anyhow::Result<()> {
    let lifecycle = async |machine: &str, action: &str| -> anyhow::Result<Machine> {
        let id = resolve(session, machine).await?;
        let path = match action {
            "destroy" => format!("/v1/machines/{id}"),
            _ => format!("/v1/machines/{id}/{action}"),
        };
        let method = if action == "destroy" {
            Method::DELETE
        } else {
            Method::POST
        };
        session.call(None, method, &path, Some(&json!({}))).await
    };
    match cmd {
        MachineCmd::Create {
            project,
            nix,
            macos,
            base,
            capabilities,
            no_capabilities,
            name,
            cpus,
            memory,
            disk,
            thread,
            tolerations,
            env,
            from,
        } => {
            let req = CreateMachine {
                capabilities: if no_capabilities || !capabilities.is_empty() {
                    Some(capabilities)
                } else {
                    None
                },
                project: crate::orgs::project_id(session, org, project.name(session)?).await?,
                name,
                environment: if macos {
                    Some(Environment::Macos)
                } else if base {
                    Some(Environment::Base)
                } else {
                    nix.map(|flake| Environment::Nix { flake })
                },
                cpus,
                memory_bytes: memory,
                disk_bytes: disk,
                env: env.into_iter().collect(),
                tolerations,
                thread,
                from,
            };
            let m: Machine = session
                .call(
                    None,
                    Method::POST,
                    "/v1/machines",
                    Some(&serde_json::to_value(&req)?),
                )
                .await?;
            println!("{} {} ({})", m.id, m.name, state(m.state));
        }
        MachineCmd::Keep {
            machine: which,
            retained,
        } => {
            let id = resolve(session, &which).await?;
            let got: Machine = session
                .call(
                    None,
                    Method::PUT,
                    &format!("/v1/machines/{id}/retention"),
                    Some(&json!({"retained": retained})),
                )
                .await?;
            print_machine(&got)?;
        }
        MachineCmd::List {
            project,
            state: wanted,
            attached,
            unattached,
        } => {
            let mut query = Vec::new();
            if let Some(p) = project.as_deref().or(session.context().project.as_deref()) {
                let p = crate::orgs::project_id(session, org, p).await?;
                query.push(format!("project={p}"));
            }
            if let Some(s) = wanted {
                query.push(format!("state={s}"));
            }
            if attached || unattached {
                query.push(format!("attached={attached}"));
            }
            let path = if query.is_empty() {
                "/v1/machines".to_owned()
            } else {
                format!("/v1/machines?{}", query.join("&"))
            };
            let machines: Vec<Machine> = session.call(None, Method::GET, &path, None).await?;
            println!(
                "{:<20} {:<11} {:<10} {:<36} {:<12} ID",
                "NAME", "STATE", "HOST", "THREAD", "LAST ACTIVE"
            );
            let now = time::OffsetDateTime::now_utc();
            for m in machines {
                let idle = m.last_activity.map_or("-".into(), |t| ago(now - t));
                println!(
                    "{:<20} {:<11} {:<10} {:<36} {:<12} {}",
                    m.name,
                    state(m.state),
                    m.node.as_deref().unwrap_or("-"),
                    m.thread.map_or("-".into(), |t| t.to_string()),
                    idle,
                    m.id
                );
            }
        }
        MachineCmd::Get { machine } => {
            let id = resolve(session, &machine).await?;
            let m: Machine = session
                .call(None, Method::GET, &format!("/v1/machines/{id}"), None)
                .await?;
            print_machine(&m)?;
        }
        MachineCmd::SpinDown { machine } => {
            let m = lifecycle(&machine, "spin-down").await?;
            println!("{}: spinning down ({})", m.name, state(m.state));
        }
        MachineCmd::Resume { machine } => {
            let m = lifecycle(&machine, "resume").await?;
            println!("{}: resuming ({})", m.name, state(m.state));
        }
        MachineCmd::Exec { .. } | MachineCmd::Shell { .. } | MachineCmd::Fs(_) => {
            unreachable!("run from main")
        }
        MachineCmd::Delete { machine } => {
            let m = lifecycle(&machine, "destroy").await?;
            println!("{}: {}", m.name, state(m.state));
        }
        MachineCmd::Detach { machine } => {
            let m = lifecycle(&machine, "detach").await?;
            println!("{}: detached", m.name);
        }
        MachineCmd::Attach {
            machine,
            thread,
            force,
        } => {
            let id = resolve(session, &machine).await?;
            let m: Machine = session
                .call(
                    None,
                    Method::POST,
                    &format!("/v1/machines/{id}/attach"),
                    Some(&json!({ "thread": thread, "force": force })),
                )
                .await?;
            println!("{}: attached to {thread}", m.name);
        }
        MachineCmd::Checkpoint { machine } => {
            let id = resolve(session, &machine).await?;
            let c: Checkpoint = session
                .call(
                    None,
                    Method::POST,
                    &format!("/v1/machines/{id}/checkpoint"),
                    Some(&json!({})),
                )
                .await?;
            println!("{}", c.fs_id);
        }
        MachineCmd::History { machine, limit } => {
            let id = resolve(session, &machine).await?;
            let snapshots: Vec<MachineSnapshot> = session
                .call(
                    None,
                    Method::GET,
                    &format!("/v1/machines/{id}/history?limit={limit}"),
                    None,
                )
                .await?;
            println!("{:<64}  {:<9} {:<20} HEAD", "FS_ID", "STATE", "COMMITTED");
            for s in snapshots {
                println!(
                    "{:<64}  {:<9} {:<20} {}",
                    s.fs_id,
                    s.state,
                    s.committed_at
                        .map(|t| t.format(&Rfc3339))
                        .transpose()?
                        .unwrap_or_else(|| "-".into()),
                    if s.head { "*" } else { "" }
                );
            }
        }
        MachineCmd::Restore { machine, fs_id } => {
            let id = resolve(session, &machine).await?;
            let m: Machine = session
                .call(
                    None,
                    Method::POST,
                    &format!("/v1/machines/{id}/restore"),
                    Some(&json!({ "fs_id": fs_id })),
                )
                .await?;
            println!(
                "{}: restored {fs_id} on branch {}",
                m.name,
                m.branch.map_or("-".into(), |b| b.to_string())
            );
        }
        MachineCmd::Move {
            machine,
            host,
            graceful,
            allow_stop,
            no_wait,
            timeout,
        } => {
            let id = resolve(session, &machine).await?;
            let m: Machine = session
                .call(
                    None,
                    Method::POST,
                    &format!("/v1/machines/{id}/move"),
                    Some(&json!({ "selector": host, "graceful": graceful, "allow_stop": allow_stop })),
                )
                .await?;
            let from = m.node.clone().unwrap_or_default();
            println!(
                "{}: {} from {from} to {}",
                m.name,
                if graceful { "moving" } else { "live-moving" },
                host.as_deref().unwrap_or("another host")
            );
            if no_wait {
                return Ok(());
            }
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(timeout);
            let mut said = None;
            loop {
                let m: Machine = session
                    .call(None, Method::GET, &format!("/v1/machines/{id}"), None)
                    .await?;
                if m.moving.is_none() && m.state == MachineState::Running {
                    if m.node.as_deref() == Some(from.as_str()) {
                        bail!("{}: still on {from}: its move was called off", m.name);
                    }
                    let how = match &m.last_move {
                        Some(l) if l.live => match (l.pause_ms, l.max_pause_ms) {
                            (Some(p), Some(max)) if p > max => {
                                format!(" (live, paused {p} ms: more than max_pause, {max} ms)")
                            }
                            (Some(p), _) => format!(" (live, paused {p} ms)"),
                            _ => " (live)".into(),
                        },
                        _ => String::new(),
                    };
                    println!(
                        "{}: running on {}{how}",
                        m.name,
                        m.node.as_deref().unwrap_or("-")
                    );
                    return Ok(());
                }
                if let Some(mv) = &m.moving
                    && mv.live
                    && mv.failures >= 2
                    && !mv.allow_stop
                    && !mv.attempting
                {
                    bail!(
                        "{}: still on {from}: {}",
                        m.name,
                        mv.waiting.as_deref().unwrap_or("live moves failed")
                    );
                }
                if m.moving.is_none() && m.state != MachineState::Starting {
                    bail!(
                        "{}: {} before it reached a new host",
                        m.name,
                        state(m.state)
                    );
                }
                let waiting = m.moving.and_then(|mv| mv.waiting).or(m.error);
                if waiting.is_some() && waiting != said {
                    eprintln!("{}: {}", m.name, waiting.as_deref().unwrap_or_default());
                    said = waiting;
                }
                if std::time::Instant::now() > deadline {
                    bail!("{}: not running on a new host after {timeout}s", m.name);
                }
                tokio::time::sleep(std::time::Duration::from_secs(1)).await;
            }
        }
        MachineCmd::Signal { machine, signal } => {
            let id = resolve(session, &machine).await?;
            let () = session
                .call(
                    None,
                    Method::POST,
                    &format!("/v1/machines/{id}/signal"),
                    Some(&json!({ "signal": signal })),
                )
                .await?;
        }
    }
    Ok(())
}

fn ago(d: time::Duration) -> String {
    let s = d.whole_seconds().max(0);
    match s {
        0..60 => format!("{s}s ago"),
        60..3600 => format!("{}m ago", s / 60),
        3600..86400 => format!("{}h ago", s / 3600),
        _ => format!("{}d ago", s / 86400),
    }
}

/// `anastroctl machine exec`: run a command, streaming its output, and exit with its
/// code.
pub async fn bash(
    session: &Session,
    machine: &str,
    cmd: &str,
    commit: bool,
    key: Option<String>,
) -> anyhow::Result<ExitCode> {
    let id = resolve(session, machine).await?;
    let body = json!({ "cmd": cmd, "commit": commit, "idempotency_key": key });
    let mut last = None;
    for node in session.nodes(&[])? {
        let client = match session.client(&node, API_ALPN).await {
            Ok(c) => c,
            Err(e) => {
                last = Some(e);
                continue;
            }
        };
        let mut req = build(
            Method::POST,
            &format!("/v1/machines/{id}/bash"),
            Some(serde_json::to_vec(&body)?),
        )?;
        req.headers_mut().insert(
            header::ACCEPT,
            header::HeaderValue::from_static("text/event-stream"),
        );
        let resp = client.send_streaming(req).await?;
        if !resp.status().is_success() {
            let status = resp.status().as_u16();
            let bytes = resp.into_body().collect().await?.to_bytes();
            bail!("{}: {}", node.name, remote::problem(status, &bytes));
        }
        return follow(resp.into_body()).await;
    }
    Err(last.unwrap_or_else(|| anyhow::anyhow!("context has no nodes")))
}

/// Print `output` events as they come; the `result` decides the exit code.
async fn follow(mut body: anastro_iroh_transport::Incoming) -> anyhow::Result<ExitCode> {
    use std::io::Write as _;
    let mut buf = String::new();
    loop {
        let Some(frame) = body.frame().await else {
            bail!("the stream ended before the command did");
        };
        let Ok(data) = frame.context("reading the output")?.into_data() else {
            continue;
        };
        buf.push_str(&String::from_utf8_lossy(&data));
        while let Some(end) = buf.find("\n\n") {
            let event: String = buf.drain(..end + 2).collect();
            let data: String = event
                .lines()
                .filter_map(|l| l.strip_prefix("data:"))
                .map(|l| l.strip_prefix(' ').unwrap_or(l))
                .collect::<Vec<_>>()
                .join("\n");
            if data.is_empty() {
                continue;
            }
            match serde_json::from_str::<BashEvent>(&data)? {
                BashEvent::Output { stream, data } => match stream {
                    OutputStream::Stdout => {
                        let mut out = std::io::stdout();
                        out.write_all(data.as_bytes())?;
                        out.flush()?;
                    }
                    OutputStream::Stderr => {
                        let mut err = std::io::stderr();
                        err.write_all(data.as_bytes())?;
                        err.flush()?;
                    }
                },
                BashEvent::Result(r) => return Ok(finish(&r)),
            }
        }
    }
}

fn finish(r: &BashResult) -> ExitCode {
    if r.replayed {
        eprintln!("(the recorded result of run {})", r.run);
    }
    if let Some(fs) = &r.fs_before {
        eprintln!("fs_before {fs}");
    }
    if let Some(fs) = &r.fs_after {
        eprintln!("fs_after {fs}");
    }
    if let Some(e) = &r.checkpoint_error {
        eprintln!("no checkpoint: {e}");
    }
    if r.interrupted {
        eprintln!(
            "interrupted: {}",
            r.error.as_deref().unwrap_or("the host went away")
        );
        return ExitCode::from(255);
    }
    match (r.exit_code, r.signal) {
        (Some(code), _) => ExitCode::from(code.clamp(0, 255) as u8),
        (None, Some(sig)) => {
            eprintln!("killed by signal {sig}");
            ExitCode::from((128 + sig).clamp(0, 255) as u8)
        }
        (None, None) => ExitCode::FAILURE,
    }
}

pub async fn hosts(session: &Session, cmd: HostsCmd) -> anyhow::Result<()> {
    match cmd {
        HostsCmd::Remove {
            host,
            detach_stopped,
        } => {
            let _: serde_json::Value = session
                .call(
                    None,
                    Method::DELETE,
                    &format!("/v1/hosts/{host}"),
                    Some(&serde_json::json!({"detach_stopped": detach_stopped})),
                )
                .await?;
            println!(
                "{host}: removed worker; agent enrollment revoked (control-plane membership unchanged)"
            );
        }
        HostsCmd::Admit { node } => {
            let _: serde_json::Value = session
                .call(
                    None,
                    Method::POST,
                    &format!("/v1/hosts/enrollments/{node}"),
                    None,
                )
                .await?;
            println!("{node}: worker enrollment permitted");
        }
        HostsCmd::List => {
            let hosts: Vec<Host> = session.call(None, Method::GET, "/v1/hosts", None).await?;
            println!(
                "{:<12} {:<12} {:<9} {:<14} {:<18} TAINTS",
                "NODE", "STATE", "MACHINES", "CPUS", "MEMORY"
            );
            for h in hosts {
                let inv = h.inventory.as_ref();
                let state = format!(
                    "{}{}",
                    serde_json::to_value(h.state)?.as_str().unwrap_or(""),
                    if h.cordoned { ",cordoned" } else { "" }
                );
                println!(
                    "{:<12} {:<12} {:<9} {:<14} {:<18} {}",
                    h.node,
                    state,
                    h.machines,
                    format!("{}/{}", h.allocated.cpus, inv.map_or(0, |i| i.cpus)),
                    format!(
                        "{}/{}",
                        gib(h.allocated.memory_bytes),
                        gib(inv.map_or(0, |i| i.memory_bytes))
                    ),
                    if h.taints.is_empty() {
                        "-".into()
                    } else {
                        h.taints.join(",")
                    }
                );
            }
        }
        HostsCmd::Cordon { host } => {
            let h: Host = session
                .call(
                    None,
                    Method::POST,
                    &format!("/v1/hosts/{host}/cordon"),
                    None,
                )
                .await?;
            println!("{}: cordoned; its machines keep running", h.node);
        }
        HostsCmd::Uncordon { host } => {
            let h: Host = session
                .call(
                    None,
                    Method::POST,
                    &format!("/v1/hosts/{host}/uncordon"),
                    None,
                )
                .await?;
            println!("{}: uncordoned", h.node);
        }
        HostsCmd::Drain {
            host,
            graceful,
            allow_stop,
            no_wait,
            timeout,
        } => {
            let opts = crate::drain::Options {
                graceful,
                allow_stop,
                wait: !no_wait,
                timeout: std::time::Duration::from_secs(timeout),
                poll: std::time::Duration::from_secs(2),
            };
            let d = crate::drain::drain(session, &host, &opts).await?;
            if d.moving.is_empty() && d.unmovable.is_empty() {
                println!(
                    "{}: drained; uncordon it to take machines again",
                    d.host.node
                );
            } else {
                println!(
                    "{}: cordoned, {} machines moving off it",
                    d.host.node,
                    d.moving.len()
                );
            }
        }
        HostsCmd::Rebalance { no_wait, timeout } => {
            let wait = (!no_wait).then(|| std::time::Duration::from_secs(timeout));
            crate::drain::rebalance(session, false, wait, std::time::Duration::from_secs(2))
                .await?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base_override_conflicts_with_other_environments() {
        use clap::Parser;
        #[derive(Parser)]
        struct Cli {
            #[command(subcommand)]
            cmd: MachineCmd,
        }
        let create = Cli::try_parse_from(["machine", "create", "--base"]).unwrap();
        assert!(matches!(create.cmd, MachineCmd::Create { base: true, .. }));
        assert!(Cli::try_parse_from(["machine", "create", "--base", "--macos"]).is_err());
        assert!(Cli::try_parse_from(["machine", "create", "--base", "--nix", "image"]).is_err());
    }

    #[test]
    fn sizes() {
        assert_eq!(size("4GiB"), Ok(4 << 30));
        assert_eq!(size("512M"), Ok(512 << 20));
        assert_eq!(size("1024"), Ok(1024));
        assert!(size("4XB").is_err());
        assert!(size("99999999999999TiB").is_err());
    }
}
