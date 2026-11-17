//! `anastroctl assistant` (docs/assistant.md §10): your assistant in the
//! current org. You talk to it on its home thread, through the thread API;
//! the rest is its settings, notices, memory, timers and runs.

use std::io::{BufRead as _, IsTerminal as _, Write as _};
use std::path::Path;
use std::time::{Duration, Instant};

use anastro_api_types::assistant::{
    Assistant, MemoryEntry, MemoryFile, Notice, Run, SetTimer, Timer,
};
use anastro_api_types::threads::{Submitted, ThreadEntries, ThreadStatus};
use anastro_iroh_transport::Method;
use anyhow::{Context as _, bail};
use clap::Subcommand;
use serde_json::{Value, json};
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;
use uuid::Uuid;

use crate::orgs::seg;
use crate::remote::Session;
use crate::threads;

#[derive(Subcommand)]
pub enum Cmd {
    /// Turn it on: its home thread and its built-in timers.
    On {
        /// An IANA name, such as `Europe/Berlin` (default: this computer's).
        #[arg(long)]
        timezone: Option<String>,
        /// A weekday morning brief at this local time.
        #[arg(long, value_name = "HH:MM", value_parser = clock)]
        brief: Option<String>,
    },
    /// Turn it off, deleting its memory, timers and notices. Its threads stay.
    Off {
        /// Don't ask first.
        #[arg(long, short = 'y')]
        yes: bool,
    },
    /// Whether it's on, what it's doing, and its settings.
    Status {
        #[arg(long)]
        json: bool,
    },
    /// Its model for chat, and for background runs; shown without arguments.
    Model {
        /// The home thread's model; `""` for the project's default.
        model: Option<String>,
        /// Background runs' model; `""` for the chat's.
        #[arg(long, value_name = "MODEL")]
        runs: Option<String>,
        /// Reasoning effort for its chat: off, minimal, low, medium, high, xhigh or max; `""` to clear.
        #[arg(long)]
        effort: Option<String>,
        /// Fast mode for its chat.
        #[arg(long)]
        fast: Option<bool>,
        /// Reasoning effort for background runs; `""` to clear.
        #[arg(long, value_name = "EFFORT")]
        runs_effort: Option<String>,
        /// Fast mode for background runs.
        #[arg(long, value_name = "BOOL")]
        runs_fast: Option<bool>,
    },
    /// Send it a message on its home thread.
    Say {
        message: String,
        /// Wait for its answer, and print it.
        #[arg(long)]
        wait: bool,
        /// Seconds, with --wait.
        #[arg(long, default_value_t = 300, requires = "wait")]
        timeout: u64,
    },
    /// What it told you, newest first. Their read state stays as it is.
    Notices {
        /// Only the ones you haven't read.
        #[arg(long)]
        unread: bool,
        #[arg(long)]
        limit: Option<i64>,
        #[arg(long)]
        json: bool,
    },
    /// What it remembers: files you and it both edit.
    Memory {
        #[command(subcommand)]
        cmd: MemoryCmd,
    },
    /// When it wakes: follow-ups and schedules.
    #[command(alias = "timer")]
    Timers {
        #[command(subcommand)]
        cmd: TimerCmd,
    },
    /// Its background runs, newest first: what woke each and how it went.
    Runs {
        #[arg(long)]
        limit: Option<i64>,
        #[arg(long)]
        json: bool,
    },
}

#[derive(Subcommand)]
pub enum MemoryCmd {
    /// Its files, with their first lines.
    #[command(alias = "list")]
    Ls {
        #[arg(long)]
        json: bool,
    },
    /// Print a file.
    #[command(alias = "show")]
    Cat { path: String },
    /// Edit a file in $EDITOR, or start one.
    ///
    /// It's saved only if no one changed it meanwhile.
    Edit { path: String },
    /// Delete a file.
    #[command(alias = "delete")]
    Rm { path: String },
}

#[derive(Subcommand)]
pub enum TimerCmd {
    #[command(alias = "list")]
    Ls {
        #[arg(long)]
        json: bool,
    },
    /// Set one: once (--at, --in) or on a schedule (--every).
    #[command(group(clap::ArgGroup::new("when").required(true).args(["at", "in_", "every"])))]
    Add {
        /// Once, at this time (RFC 3339).
        #[arg(long, value_parser = rfc3339)]
        at: Option<OffsetDateTime>,
        /// Once, after this long, e.g. `2h` or `3days`.
        #[arg(long = "in", id = "in_", value_name = "DURATION", value_parser = humantime::parse_duration)]
        in_: Option<Duration>,
        /// `every 4h`, `every 30m`, `daily 08:00` or `weekdays 08:00`, in
        /// its timezone.
        #[arg(long, value_parser = every)]
        every: Option<String>,
        /// A schedule's name; setting one that exists replaces it.
        #[arg(long, requires = "every")]
        name: Option<String>,
        /// What to do when it fires.
        note: String,
    },
    #[command(alias = "delete")]
    Rm { id: Uuid },
}

pub async fn run(session: &Session, org: Option<&str>, cmd: Cmd) -> anyhow::Result<()> {
    let o = crate::orgs::org(session, org).await?;
    let api = Api { session, org: o.id };
    match cmd {
        Cmd::On { timezone, brief } => {
            if let Some(a) = api.current().await? {
                println!("already on in {}", o.name);
                print_status(&a)?;
                return Ok(());
            }
            let timezone = timezone.or_else(local_timezone);
            let body = json!({ "timezone": timezone, "morning_brief": brief });
            let a: Assistant = api
                .call(Method::POST, "/v1/assistant", "", Some(&body))
                .await?;
            println!("on in {}", o.name);
            print_status(&a)?;
        }
        Cmd::Off { yes } => {
            if !yes {
                let what = format!(
                    "This turns off your assistant in {} and deletes its memory, timers and notices; its threads stay.",
                    o.name
                );
                if !std::io::stdin().is_terminal() {
                    bail!("{what} Pass --yes to turn it off");
                }
                eprint!("{what}\nTurn it off? [y/N] ");
                std::io::stderr().flush()?;
                let mut answer = String::new();
                std::io::stdin().lock().read_line(&mut answer)?;
                if !matches!(answer.trim(), "y" | "Y" | "yes") {
                    bail!("left on");
                }
            }
            let _: Value = api.call(Method::DELETE, "/v1/assistant", "", None).await?;
            println!("off in {}", o.name);
        }
        Cmd::Status { json } => {
            let Some(a) = api.current().await? else {
                bail!(
                    "your assistant is off in {}; `anastroctl assistant on` turns it on",
                    o.name
                );
            };
            if json {
                println!("{}", serde_json::to_string_pretty(&a)?);
            } else {
                print_status(&a)?;
            }
        }
        Cmd::Model {
            model,
            runs,
            effort,
            fast,
            runs_effort,
            runs_fast,
        } => {
            let unchanged = model.is_none()
                && runs.is_none()
                && effort.is_none()
                && fast.is_none()
                && runs_effort.is_none()
                && runs_fast.is_none();
            let a: Assistant = if unchanged {
                api.call(Method::GET, "/v1/assistant", "", None).await?
            } else {
                let body = json!({ "model": model, "run_model": runs, "effort": effort, "fast": fast,
                    "run_effort": runs_effort, "run_fast": runs_fast });
                api.call(Method::PATCH, "/v1/assistant", "", Some(&body))
                    .await?
            };
            print_models(&a);
        }
        Cmd::Say {
            message,
            wait,
            timeout,
        } => {
            let a: Assistant = api.call(Method::GET, "/v1/assistant", "", None).await?;
            let home = a.home_thread.context("your assistant has no home thread")?;
            say(
                session,
                home,
                &message,
                wait.then(|| Duration::from_secs(timeout)),
            )
            .await?;
        }
        Cmd::Notices {
            unread,
            limit,
            json,
        } => {
            let extra = limit.map(|l| format!("&limit={l}")).unwrap_or_default();
            let mut list: Vec<Notice> = api
                .call(Method::GET, "/v1/assistant/notices", &extra, None)
                .await?;
            if unread {
                list.retain(|n| n.read_at.is_none());
            }
            if json {
                println!("{}", serde_json::to_string_pretty(&list)?);
                return Ok(());
            }
            if list.is_empty() {
                eprintln!("no {}notices", if unread { "unread " } else { "" });
            }
            for n in list {
                print_notice(&n)?;
            }
        }
        Cmd::Memory { cmd } => memory(&api, cmd).await?,
        Cmd::Timers { cmd } => timers(&api, cmd).await?,
        Cmd::Runs { limit, json } => {
            let extra = limit.map(|l| format!("&limit={l}")).unwrap_or_default();
            let list: Vec<Run> = api
                .call(Method::GET, "/v1/assistant/runs", &extra, None)
                .await?;
            if json {
                println!("{}", serde_json::to_string_pretty(&list)?);
                return Ok(());
            }
            println!(
                "{:<36} {:<9} {:<20} {:<7} TITLE",
                "THREAD", "STATUS", "CREATED", "NOTICES"
            );
            for r in list {
                println!(
                    "{:<36} {:<9} {:<20} {:<7} {}",
                    r.thread,
                    threads::status(r.status),
                    stamp(r.created_at)?,
                    r.notices,
                    r.title
                );
                for w in r.woke_on {
                    println!("  woke on {} {}: {}", w.source, w.subject, line(&w.summary));
                }
            }
        }
    }
    Ok(())
}

/// The assistant's endpoints, in one org.
struct Api<'a> {
    session: &'a Session,
    org: Uuid,
}

impl Api<'_> {
    /// `extra` goes after `?org=…`, starting with `&`.
    async fn call<T: serde::de::DeserializeOwned>(
        &self,
        method: Method,
        path: &str,
        extra: &str,
        body: Option<&Value>,
    ) -> anyhow::Result<T> {
        let path = format!("{path}?org={}{extra}", self.org);
        self.session.call(None, method, &path, body).await
    }

    /// The assistant, or none when it's off.
    async fn current(&self) -> anyhow::Result<Option<Assistant>> {
        match self.call(Method::GET, "/v1/assistant", "", None).await {
            Ok(a) => Ok(Some(a)),
            Err(e) if code(&e) == Some(404) => Ok(None),
            Err(e) => Err(e),
        }
    }
}

/// The HTTP status the API answered with, if it was a refusal.
fn code(e: &anyhow::Error) -> Option<u16> {
    e.downcast_ref::<anastro_dwfsd::control::Status>()
        .map(|s| s.code.as_u16())
}

fn print_status(a: &Assistant) -> anyhow::Result<()> {
    let now = OffsetDateTime::now_utc();
    println!("status       {}", word(&a.status));
    if let Some(until) = a.paused_until {
        println!("paused until {} ({})", stamp(until)?, relative(until, now));
    }
    println!("timezone     {}", a.timezone);
    print_models(a);
    if let Some(home) = a.home_thread {
        println!("home thread  {home}");
    }
    if let Some(run) = a.active_run {
        println!("running      {run}");
    }
    println!("notices      {} unread, {} urgent", a.unread, a.urgent);
    if let Some(next) = a.next_timer_at {
        println!("next timer   {} ({})", stamp(next)?, relative(next, now));
    }
    println!("projects     {}", a.projects.len());
    Ok(())
}

fn print_models(a: &Assistant) {
    println!(
        "model        {}",
        a.model.as_deref().unwrap_or("the project's default")
    );
    println!(
        "runs' model  {}",
        a.run_model.as_deref().unwrap_or("the chat's")
    );
    let traits = |effort: Option<&str>, fast: bool| {
        format!(
            "{}{}",
            effort.unwrap_or("default effort"),
            if fast { ", fast" } else { "" }
        )
    };
    println!("chat         {}", traits(a.effort.as_deref(), a.fast));
    println!(
        "runs         {}",
        traits(a.run_effort.as_deref(), a.run_fast)
    );
}

fn print_notice(n: &Notice) -> anyhow::Result<()> {
    println!(
        "{} {} {} {:<6} {}",
        if n.read_at.is_none() { "*" } else { " " },
        stamp(n.created_at)?,
        word(&n.kind),
        word(&n.urgency),
        n.title
    );
    for l in n.body.lines() {
        println!("    {l}");
    }
    for l in &n.links {
        println!(
            "    -> {} {}{}",
            l.kind,
            l.id,
            l.title
                .as_deref()
                .map(|t| format!(" ({t})"))
                .unwrap_or_default()
        );
    }
    if let Some(run) = n.run {
        println!("    from run {run}");
    }
    Ok(())
}

/// Send `message` to the home thread; with `wait`, until it's answered, and
/// print the answer.
async fn say(
    session: &Session,
    home: Uuid,
    message: &str,
    wait: Option<Duration>,
) -> anyhow::Result<()> {
    // The log's newest entry, so the answer is whatever comes after it.
    let newest: ThreadEntries = session
        .call(
            None,
            Method::GET,
            &format!("/v1/threads/{home}/entries?limit=1"),
            None,
        )
        .await?;
    let mut after = newest
        .entries
        .first()
        .and_then(|e| e.entry["id"].as_i64())
        .unwrap_or(0);
    let body = json!({ "message": message, "request_id": Uuid::now_v7().to_string() });
    let path = format!("/v1/threads/{home}/messages");
    // The request ID makes a retry after a dropped connection safe.
    let mut tries = 0;
    let s: Submitted = loop {
        tries += 1;
        match session.call(None, Method::POST, &path, Some(&body)).await {
            Ok(s) => break s,
            Err(e) if code(&e).is_none() && tries < 3 => {
                eprintln!("retrying: {e:#}");
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
            Err(e) => return Err(e),
        }
    };
    let Some(timeout) = wait else {
        println!("submitted {} to {home}", s.submission_id);
        return Ok(());
    };
    let deadline = Instant::now() + timeout;
    let mut seen = Vec::new();
    loop {
        // The status first: once it's done, the log already holds the answer.
        let d = threads::detail(session, home).await?;
        loop {
            let page: ThreadEntries = session
                .call(
                    None,
                    Method::GET,
                    &format!("/v1/threads/{home}/entries?after={after}&limit=500"),
                    None,
                )
                .await?;
            let more = page.next_after.is_some() && !page.entries.is_empty();
            for e in page.entries {
                after = after.max(e.entry["id"].as_i64().unwrap_or(0));
                seen.push(e.entry);
            }
            if !more {
                break;
            }
        }
        let started = seen.iter().any(|e| said(e, "user").is_some());
        let now = d.thread.status;
        if started
            && matches!(
                now,
                ThreadStatus::Idle | ThreadStatus::Waiting | ThreadStatus::Failed
            )
        {
            if let Some(answer) = seen.iter().rev().find_map(|e| said(e, "assistant")) {
                println!("{}", answer.trim_end());
            }
            if now == ThreadStatus::Failed {
                bail!(
                    "its run failed: {}",
                    d.run_failure.as_deref().unwrap_or("no reason given")
                );
            }
            for a in &d.pending_approvals {
                eprintln!(
                    "waiting on your approval {} for {}: {}",
                    a.id,
                    a.tool,
                    line(&a.summary)
                );
            }
            for q in &d.pending_questions {
                for item in &q.questions {
                    eprintln!("waiting on your answer {}: {}", q.id, line(&item.question));
                }
            }
            return Ok(());
        }
        if now == ThreadStatus::Archived {
            bail!("its home thread is archived");
        }
        if Instant::now() > deadline {
            bail!(
                "still {} after {}s; `anastroctl thread get {home}` shows where it is",
                threads::status(now),
                timeout.as_secs()
            );
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
}

/// The text of an entry's messages in `role`, if it has any.
fn said(entry: &Value, role: &str) -> Option<String> {
    let text: String = entry["model"]
        .as_array()?
        .iter()
        .filter(|m| m["role"] == role)
        .map(|m| threads::text_of(&m["content"]))
        .collect();
    (!text.trim().is_empty()).then_some(text)
}

async fn memory(api: &Api<'_>, cmd: MemoryCmd) -> anyhow::Result<()> {
    let file = "/v1/assistant/memory/file";
    match cmd {
        MemoryCmd::Ls { json } => {
            let list: Vec<MemoryEntry> = api
                .call(Method::GET, "/v1/assistant/memory", "", None)
                .await?;
            if json {
                println!("{}", serde_json::to_string_pretty(&list)?);
                return Ok(());
            }
            println!(
                "{:<28} {:>7} {:>6} {:<20} SUMMARY",
                "PATH", "VERSION", "BYTES", "UPDATED"
            );
            for m in list {
                println!(
                    "{:<28} {:>7} {:>6} {:<20} {}",
                    m.path,
                    m.version,
                    m.bytes,
                    stamp(m.updated_at)?,
                    line(&m.summary)
                );
            }
        }
        MemoryCmd::Cat { path } => {
            let f: MemoryFile = api
                .call(Method::GET, file, &format!("&path={}", seg(&path)), None)
                .await?;
            print!("{}", f.content);
            if !f.content.is_empty() && !f.content.ends_with('\n') {
                println!();
            }
        }
        MemoryCmd::Rm { path } => {
            let _: Value = api
                .call(Method::DELETE, file, &format!("&path={}", seg(&path)), None)
                .await?;
            println!("deleted {path}");
        }
        MemoryCmd::Edit { path } => edit(api, &path).await?,
    }
    Ok(())
}

async fn edit(api: &Api<'_>, path: &str) -> anyhow::Result<()> {
    let file = "/v1/assistant/memory/file";
    let query = format!("&path={}", seg(path));
    let (content, version) = match api
        .call::<MemoryFile>(Method::GET, file, &query, None)
        .await
    {
        Ok(f) => (f.content, f.version),
        Err(e) if code(&e) == Some(404) => (String::new(), 0),
        Err(e) => return Err(e),
    };
    let tmp = std::env::temp_dir().join(format!(
        "anastro-memory-{}-{}",
        Uuid::now_v7(),
        path.replace('/', "-")
    ));
    std::fs::write(&tmp, &content)?;
    let edited = run_editor(&tmp)
        .await
        .and_then(|()| Ok(std::fs::read_to_string(&tmp)?));
    let edited = match edited {
        Ok(e) => e,
        Err(e) => {
            std::fs::remove_file(&tmp).ok();
            return Err(e);
        }
    };
    if edited == content {
        std::fs::remove_file(&tmp).ok();
        println!("{path}: no changes");
        return Ok(());
    }
    let body = json!({ "content": edited, "expected_version": version });
    match api
        .call::<MemoryFile>(Method::PUT, file, &query, Some(&body))
        .await
    {
        Ok(f) => {
            std::fs::remove_file(&tmp).ok();
            println!("saved {path} (version {})", f.version);
            Ok(())
        }
        Err(e) if code(&e) == Some(409) => {
            let now = api
                .call::<MemoryFile>(Method::GET, file, &query, None)
                .await
                .ok();
            let kept = tmp.display();
            match now {
                Some(f) if f.version != version => bail!(
                    "{path} changed while you edited it (now version {}, by {}); not saved. \
                     Your edit is in {kept}",
                    f.version,
                    f.updated_by
                ),
                None if version != 0 => {
                    bail!(
                        "{path} was deleted while you edited it; not saved. Your edit is in {kept}"
                    )
                }
                _ => bail!("not saved: {e:#}. Your edit is in {kept}"),
            }
        }
        Err(e) => Err(e.context(format!("not saved; your edit is in {}", tmp.display()))),
    }
}

/// `$VISUAL` or `$EDITOR` (with its arguments), else `vi`, on `file`.
async fn run_editor(file: &Path) -> anyhow::Result<()> {
    let editor = ["VISUAL", "EDITOR"]
        .iter()
        .find_map(|v| std::env::var(v).ok().filter(|e| !e.trim().is_empty()))
        .unwrap_or_else(|| "vi".into());
    let status = tokio::process::Command::new("sh")
        .arg("-c")
        .arg(format!("{editor} \"$1\""))
        .arg("sh")
        .arg(file)
        .status()
        .await
        .with_context(|| format!("running {editor}"))?;
    if !status.success() {
        bail!("{editor} exited with {status}; not saved");
    }
    Ok(())
}

async fn timers(api: &Api<'_>, cmd: TimerCmd) -> anyhow::Result<()> {
    let now = OffsetDateTime::now_utc();
    match cmd {
        TimerCmd::Ls { json } => {
            let list: Vec<Timer> = api
                .call(Method::GET, "/v1/assistant/timers", "", None)
                .await?;
            if json {
                println!("{}", serde_json::to_string_pretty(&list)?);
                return Ok(());
            }
            println!(
                "{:<36} {:<9} {:<32} {:<15} NOTE",
                "ID", "KIND", "NEXT", "EVERY"
            );
            for t in list {
                let next = if t.enabled {
                    format!(
                        "{} ({})",
                        stamp(t.next_fire_at)?,
                        relative(t.next_fire_at, now)
                    )
                } else {
                    "off".into()
                };
                println!(
                    "{:<36} {:<9} {:<32} {:<15} {}{}",
                    t.id,
                    t.kind,
                    next,
                    t.every.as_deref().unwrap_or("-"),
                    t.name.map(|n| format!("[{n}] ")).unwrap_or_default(),
                    line(&t.note)
                );
            }
        }
        TimerCmd::Add {
            at,
            in_,
            every,
            name,
            note,
        } => {
            let body = SetTimer {
                at,
                in_secs: in_.map(|d| d.as_secs() as i64),
                every,
                note,
                name,
            };
            let t: Timer = api
                .call(
                    Method::POST,
                    "/v1/assistant/timers",
                    "",
                    Some(&serde_json::to_value(&body)?),
                )
                .await?;
            println!(
                "{} {} next {} ({})",
                t.id,
                t.kind,
                stamp(t.next_fire_at)?,
                relative(t.next_fire_at, now)
            );
        }
        TimerCmd::Rm { id } => {
            let _: Value = api
                .call(
                    Method::DELETE,
                    &format!("/v1/assistant/timers/{id}"),
                    "",
                    None,
                )
                .await?;
            println!("deleted {id}");
        }
    }
    Ok(())
}

/// An enum's wire name, such as `over_budget`.
fn word<T: serde::Serialize>(v: &T) -> String {
    serde_json::to_value(v)
        .ok()
        .and_then(|v| v.as_str().map(str::to_owned))
        .unwrap_or_default()
}

/// One line: newlines shown as `\n`.
fn line(s: &str) -> String {
    s.trim_end().replace('\n', "\\n")
}

/// RFC 3339 to the second.
fn stamp(t: OffsetDateTime) -> anyhow::Result<String> {
    Ok(t.replace_nanosecond(0)?.format(&Rfc3339)?)
}

/// `in 3h 20m`, or `2d 4h ago`: the two largest units.
fn relative(t: OffsetDateTime, now: OffsetDateTime) -> String {
    let secs = (t - now).whole_seconds();
    let abs = secs.unsigned_abs();
    if abs < 60 {
        return "now".into();
    }
    let parts: Vec<String> = [(86_400, "d"), (3_600, "h"), (60, "m")]
        .iter()
        .scan(abs, |left, &(unit, name)| {
            let n = *left / unit;
            *left %= unit;
            Some((n, name))
        })
        .skip_while(|(n, _)| *n == 0)
        .take(2)
        .filter(|(n, _)| *n > 0)
        .map(|(n, name)| format!("{n}{name}"))
        .collect();
    let d = parts.join(" ");
    if secs > 0 {
        format!("in {d}")
    } else {
        format!("{d} ago")
    }
}

fn rfc3339(s: &str) -> Result<OffsetDateTime, String> {
    OffsetDateTime::parse(s, &Rfc3339)
        .map_err(|e| format!("expected RFC 3339, such as 2026-11-16T09:00:00+01:00: {e}"))
}

/// `HH:MM`, a time of day.
fn clock(s: &str) -> Result<String, String> {
    let ok = s.split_once(':').is_some_and(|(h, m)| {
        (1..=2).contains(&h.len())
            && m.len() == 2
            && h.parse::<u8>().is_ok_and(|h| h < 24)
            && m.parse::<u8>().is_ok_and(|m| m < 60)
    });
    if ok {
        Ok(s.to_owned())
    } else {
        Err("expected HH:MM, such as 08:00".into())
    }
}

/// A schedule as the API takes it: `every <n>m|h`, `daily HH:MM` or
/// `weekdays HH:MM`.
fn every(s: &str) -> Result<String, String> {
    let words: Vec<&str> = s.split_whitespace().collect();
    let ok = match words.as_slice() {
        ["every", n] => n
            .strip_suffix(['m', 'h'])
            .is_some_and(|d| !d.is_empty() && d.bytes().all(|b| b.is_ascii_digit())),
        ["daily" | "weekdays", at] => clock(at).is_ok(),
        _ => false,
    };
    if ok {
        Ok(words.join(" "))
    } else {
        Err("expected `every 4h`, `every 30m`, `daily 08:00` or `weekdays 08:00`".into())
    }
}

/// This computer's IANA timezone: `$TZ`, else where /etc/localtime points.
fn local_timezone() -> Option<String> {
    if let Ok(tz) = std::env::var("TZ") {
        let tz = tz.trim_start_matches(':');
        if let Some(z) = zone_of(tz) {
            return Some(z);
        }
        if tz.contains('/') && !tz.starts_with('/') {
            return Some(tz.to_owned());
        }
    }
    zone_of(std::fs::read_link("/etc/localtime").ok()?.to_str()?)
}

fn zone_of(path: &str) -> Option<String> {
    let (_, zone) = path.split_once("zoneinfo/")?;
    (!zone.is_empty()).then(|| zone.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn schedules() {
        assert_eq!(every("every 4h").unwrap(), "every 4h");
        assert_eq!(every("  every   30m ").unwrap(), "every 30m");
        assert_eq!(every("daily 8:00").unwrap(), "daily 8:00");
        assert_eq!(every("weekdays 08:00").unwrap(), "weekdays 08:00");
        for bad in [
            "every h",
            "every 4d",
            "every -4h",
            "4h",
            "daily 24:00",
            "daily 08:60",
            "weekly 08:00",
        ] {
            assert!(every(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn clocks() {
        assert!(clock("08:00").is_ok());
        assert!(clock("23:59").is_ok());
        assert!(clock("8:5").is_err());
        assert!(clock("0800").is_err());
    }

    #[test]
    fn relative_times() {
        let now = OffsetDateTime::UNIX_EPOCH;
        let at = |s: i64| now + time::Duration::seconds(s);
        assert_eq!(relative(at(30), now), "now");
        assert_eq!(relative(at(5 * 60 + 10), now), "in 5m");
        assert_eq!(relative(at(3 * 3600 + 20 * 60), now), "in 3h 20m");
        assert_eq!(
            relative(at(-(2 * 86_400 + 4 * 3600 + 59)), now),
            "2d 4h ago"
        );
        assert_eq!(relative(at(86_400 + 5 * 60), now), "in 1d");
    }

    #[test]
    fn timezones_from_paths() {
        assert_eq!(
            zone_of("/var/db/timezone/zoneinfo/America/New_York").as_deref(),
            Some("America/New_York")
        );
        assert_eq!(zone_of("/usr/share/zoneinfo/UTC").as_deref(), Some("UTC"));
        assert_eq!(zone_of("/etc/localtime"), None);
    }

    #[test]
    fn answers_are_the_assistants_text() {
        let answer = json!({ "kind": "pi.assistant", "model": [{ "role": "assistant", "content": [
            { "type": "thinking", "thinking": "hm" },
            { "type": "text", "text": "Two PRs need you." },
            { "type": "toolCall", "name": "notify", "arguments": {} },
        ] }] });
        assert_eq!(
            said(&answer, "assistant").as_deref(),
            Some("Two PRs need you.")
        );
        assert_eq!(said(&answer, "user"), None);
        let calls = json!({ "kind": "pi.assistant", "model": [{ "role": "assistant", "content": [
            { "type": "toolCall", "name": "notify", "arguments": {} },
        ] }] });
        assert_eq!(said(&calls, "assistant"), None);
        let user = json!({ "kind": "pi.user", "model": [{ "role": "user", "content": "hi" }] });
        assert_eq!(said(&user, "user").as_deref(), Some("hi"));
    }
}
