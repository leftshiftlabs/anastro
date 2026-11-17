//! Threads (§14, §15.5): `anastroctl thread …`, over the cluster API.

use std::process::ExitCode;
use std::time::{Duration, Instant};

use anastro_api_types::machines::Machine;
use anastro_api_types::threads::{
    Approval, DeletedThread, Forked, MachineAction, MachineAtEntry, RolledBack, SteerMode,
    Submitted, Thread, ThreadAccess, ThreadDetail, ThreadEntries, ThreadStatus, TodoStatus,
};
use anastro_iroh_transport::Method;
use anyhow::bail;
use clap::{Subcommand, ValueEnum};
use serde_json::{Value, json};
use time::format_description::well_known::Rfc3339;
use uuid::Uuid;

use crate::remote::Session;

#[derive(Subcommand)]
pub enum ThreadCmd {
    /// Start a thread, using a one-off scope when no project is selected.
    Create {
        #[command(flatten)]
        project: crate::orgs::ProjectScope,
        /// Start without a project, overriding the context's project.
        #[arg(long, conflicts_with = "project")]
        one_off: bool,
        #[arg(long, default_value = "")]
        title: String,
        /// The model to ask the inference gateway for.
        #[arg(long)]
        model: Option<String>,
        /// Default: `[threads] default_access`.
        #[arg(long, value_enum)]
        access: Option<Access>,
        message: Option<String>,
    },
    /// A project's threads, or your one-off threads, newest first.
    #[command(alias = "ls")]
    List {
        #[command(flatten)]
        project: crate::orgs::ProjectScope,
        /// List one-off threads, overriding the context's project.
        #[arg(long, conflicts_with = "project")]
        one_off: bool,
        #[arg(long)]
        archived: bool,
    },
    /// A thread: its state, its machines and its log, oldest first.
    #[command(alias = "show")]
    Get {
        thread: Uuid,
        /// A side branch a rollback left (`branches`), instead of the current one.
        #[arg(long)]
        branch: Option<i64>,
        /// Also the system prompt entries.
        #[arg(long)]
        all: bool,
    },
    /// Change its title or access, or your own view of it: pinned, settled, snoozed.
    #[command(group(clap::ArgGroup::new("changes")
        .required(true)
        .multiple(true)
        .args(["title", "access", "pinned", "settled", "snooze", "wake"])))]
    Set {
        thread: Uuid,
        /// A new title.
        #[arg(long)]
        title: Option<String>,
        /// Supervised or full access: its next tool call goes by the new mode.
        #[arg(long, value_enum)]
        access: Option<Access>,
        /// Pin it to the top of your list, or not (yours alone, as the rest).
        #[arg(long, action = clap::ArgAction::Set, num_args = 0..=1, default_missing_value = "true", value_name = "BOOL")]
        pinned: Option<bool>,
        /// Settle it: out of your way until its next activity.
        #[arg(long, action = clap::ArgAction::Set, num_args = 0..=1, default_missing_value = "true", value_name = "BOOL")]
        settled: Option<bool>,
        /// Snooze it for a while, e.g. `3h` or `2days`.
        #[arg(long, value_parser = humantime::parse_duration, value_name = "FOR", conflicts_with = "wake")]
        snooze: Option<Duration>,
        /// End its snooze now.
        #[arg(long)]
        wake: bool,
    },
    /// Send a message.
    ///
    /// It starts work if the thread is idle, and runs after the current work
    /// otherwise.
    Send { thread: Uuid, message: String },
    /// Steer the running work (§14.6).
    Steer {
        thread: Uuid,
        message: String,
        #[arg(long, value_enum, default_value = "next-round")]
        mode: Mode,
    },
    /// Wait until the thread is idle (or `--status`).
    ///
    /// Fails if its run failed, or on the timeout.
    Wait {
        thread: Uuid,
        #[arg(long, value_enum, default_value = "idle")]
        status: Wanted,
        /// Seconds.
        #[arg(long, default_value_t = 300)]
        timeout: u64,
    },
    /// Roll the thread and its machines back to an entry (§14.7).
    Rollback {
        thread: Uuid,
        entry: i64,
        /// Roll forward onto this side branch instead.
        #[arg(long)]
        branch: Option<i64>,
    },
    /// A new thread from this one's log up to an entry.
    ///
    /// It gets copies of this one's machines as they were there.
    Fork {
        thread: Uuid,
        entry: i64,
        #[arg(long)]
        title: Option<String>,
    },
    /// Ask a side question while it keeps working.
    ///
    /// A side chat (T3 Code's `/side`) forked from the thread's latest stable
    /// point, listed under it.
    Side { thread: Uuid, question: String },
    /// The thread's side chats, newest first.
    SideChats { thread: Uuid },
    /// Start a new context with the next message; the log stays.
    Clear {
        thread: Uuid,
        /// Withdraw a clear no message has taken yet.
        #[arg(long)]
        undo: bool,
    },
    /// Decide on a pending approval.
    Approve {
        thread: Uuid,
        approval: String,
        #[arg(long)]
        deny: bool,
        /// Always allow this command in the project (owners).
        #[arg(long)]
        remember: bool,
    },
    /// Stop the current work and withdraw what was queued.
    Abort { thread: Uuid },
    /// Continue a run that ended without an answer.
    Retry { thread: Uuid },
    /// Archive it: its work stops and its tokens are revoked.
    Archive { thread: Uuid },
    /// Delete it for good.
    ///
    /// Its work stops, its machines are detached (and keep running) and its
    /// log goes. Threads forked from it stay.
    #[command(alias = "rm")]
    Delete {
        thread: Uuid,
        /// Delete the machines attached to it instead of detaching them.
        #[arg(long)]
        delete_machines: bool,
    },
    /// Take it over: from now on it acts as you.
    Takeover { thread: Uuid },
    /// Take it out of the archive.
    Unarchive { thread: Uuid },
}

#[derive(Clone, Copy, ValueEnum)]
pub enum Access {
    Supervised,
    Full,
}

#[derive(Clone, Copy, ValueEnum)]
pub enum Mode {
    NextRound,
    Interrupt,
    Queue,
}

#[derive(Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum Wanted {
    Idle,
    Running,
    Waiting,
}

pub(crate) fn status(s: ThreadStatus) -> &'static str {
    match s {
        ThreadStatus::Starting => "starting",
        ThreadStatus::Idle => "idle",
        ThreadStatus::Running => "running",
        ThreadStatus::Waiting => "waiting",
        ThreadStatus::Failed => "failed",
        ThreadStatus::Archived => "archived",
    }
}

fn action(a: MachineAction) -> &'static str {
    match a {
        MachineAction::Restored => "restored",
        MachineAction::Unchanged => "unchanged",
        MachineAction::Reattached => "reattached",
        MachineAction::Recreated => "recreated",
        MachineAction::Copied => "copied",
        MachineAction::Failed => "failed",
    }
}

/// One line: newlines shown as `\n`.
fn line(s: &str) -> String {
    s.trim_end().replace('\n', "\\n")
}

pub(crate) fn text_of(content: &Value) -> String {
    match content {
        Value::String(s) => s.clone(),
        Value::Array(parts) => parts
            .iter()
            .filter_map(|p| p["text"].as_str())
            .collect::<Vec<_>>()
            .join(""),
        _ => String::new(),
    }
}

/// An entry of the log as `(kind, text)` lines: what was said, each tool
/// call and its result.
fn describe(entry: &Value) -> Vec<(String, String)> {
    let kind = entry["kind"].as_str().unwrap_or("?");
    let messages = entry["model"].as_array().cloned().unwrap_or_default();
    // A person's action on a machine (§14.5), as the agent was told it; the
    // entry that told it repeats it.
    match kind {
        "anastro.activity" => {
            let told = entry["data"]["text"].as_str().unwrap_or("");
            return vec![("activity".into(), line(told))];
        }
        "anastro.activity-told" => return Vec::new(),
        _ => {}
    }
    if messages.is_empty() {
        let data = entry.get("data").map_or(String::new(), Value::to_string);
        return vec![(kind.to_owned(), data)];
    }
    let mut out = Vec::new();
    for m in messages {
        match m["role"].as_str() {
            Some("user") => out.push(("user".into(), line(&text_of(&m["content"])))),
            Some("assistant") => {
                for part in m["content"].as_array().cloned().unwrap_or_default() {
                    match part["type"].as_str() {
                        Some("text") => out.push((
                            "assistant".into(),
                            line(part["text"].as_str().unwrap_or("")),
                        )),
                        Some("toolCall") => out.push((
                            "call".into(),
                            format!(
                                "{} {}",
                                part["name"].as_str().unwrap_or("?"),
                                part["arguments"]
                            ),
                        )),
                        _ => {}
                    }
                }
                if let Some(e) = m["errorMessage"].as_str() {
                    out.push(("error".into(), line(e)));
                }
            }
            Some("toolResult") => out.push((
                if m["isError"] == true {
                    "result!"
                } else {
                    "result"
                }
                .into(),
                format!(
                    "{}: {}",
                    m["toolName"].as_str().unwrap_or("?"),
                    line(&text_of(&m["content"]))
                ),
            )),
            Some("system") => out.push(("system".into(), String::new())),
            Some(role) => out.push((role.to_owned(), line(&text_of(&m["content"])))),
            None => {}
        }
    }
    out
}

fn print_machines(list: &[MachineAtEntry]) {
    for m in list {
        println!(
            "machine {} at entry {} ({}): {}{}",
            m.machine,
            m.entry,
            m.snapshot,
            action(m.action),
            match (&m.current, &m.error) {
                (_, Some(e)) => format!(": {e}"),
                (Some(c), None) if *c != m.machine => format!(" as {c}"),
                _ => String::new(),
            }
        );
    }
}

/// `abort` or `archive`.
async fn stop(session: &Session, thread: Uuid, op: &str) -> anyhow::Result<()> {
    let d: ThreadDetail = session
        .call(
            None,
            Method::POST,
            &format!("/v1/threads/{thread}/{op}"),
            Some(&json!({})),
        )
        .await?;
    println!("{}", status(d.thread.status));
    Ok(())
}

/// Change your state of the thread, and say what it is now.
async fn mark(session: &Session, thread: Uuid, change: Value) -> anyhow::Result<()> {
    let t: Thread = session
        .call(
            None,
            Method::PATCH,
            &format!("/v1/threads/{thread}/state"),
            Some(&change),
        )
        .await?;
    let mut said = Vec::new();
    if t.pinned {
        said.push("pinned".to_owned());
    }
    if t.settled_at.is_some() {
        said.push("settled".to_owned());
    }
    if let Some(until) = t.snoozed_until {
        said.push(format!("snoozed until {}", until.format(&Rfc3339)?));
    }
    println!(
        "{}",
        if said.is_empty() {
            "active".to_owned()
        } else {
            said.join(", ")
        }
    );
    Ok(())
}

pub(crate) async fn detail(session: &Session, thread: Uuid) -> anyhow::Result<ThreadDetail> {
    session
        .call(None, Method::GET, &format!("/v1/threads/{thread}"), None)
        .await
}

async fn thread_scope(
    session: &Session,
    org: Option<&str>,
    project: &crate::orgs::ProjectScope,
    one_off: bool,
) -> anyhow::Result<Uuid> {
    if !one_off && let Some(name) = project.optional_name(session) {
        return crate::orgs::project_id(session, org, name).await;
    }
    let org = crate::orgs::org(session, org).await?;
    let scope: anastro_api_types::orgs::Project = session
        .call(
            None,
            Method::POST,
            &format!("/v1/orgs/{}/one-off-project", org.id),
            None,
        )
        .await?;
    Ok(scope.id)
}

pub async fn run(session: &Session, org: Option<&str>, cmd: ThreadCmd) -> anyhow::Result<ExitCode> {
    match cmd {
        ThreadCmd::Create {
            project,
            one_off,
            title,
            model,
            access,
            message,
        } => {
            let project = thread_scope(session, org, &project, one_off).await?;
            let body = json!({
                "project": project,
                "title": title,
                "model": model,
                "message": message,
                "access": access.map(|a| match a {
                    Access::Full => ThreadAccess::Full,
                    Access::Supervised => ThreadAccess::Supervised,
                }),
            });
            let t: ThreadDetail = session
                .call(None, Method::POST, "/v1/threads", Some(&body))
                .await?;
            println!("{} ({})", t.thread.id, status(t.thread.status));
        }
        ThreadCmd::List {
            project,
            one_off,
            archived,
        } => {
            let project = thread_scope(session, org, &project, one_off).await?;
            let list: Vec<Thread> = session
                .call(
                    None,
                    Method::GET,
                    &format!("/v1/threads?project={project}&archived={archived}"),
                    None,
                )
                .await?;
            println!("{:<36} {:<9} {:<20} TITLE", "ID", "STATUS", "CREATED");
            for t in list {
                println!(
                    "{:<36} {:<9} {:<20} {}",
                    t.id,
                    status(t.status),
                    t.created_at.format(&Rfc3339)?,
                    t.title
                );
            }
        }
        ThreadCmd::Get {
            thread,
            branch,
            all,
        } => {
            let d = detail(session, thread).await?;
            let t = &d.thread;
            println!("id           {}", t.id);
            println!("title        {}", t.title);
            println!("project      {}", t.project);
            println!("status       {}", status(t.status));
            println!(
                "access       {}",
                match t.access {
                    ThreadAccess::Full => "full",
                    ThreadAccess::Supervised => "supervised",
                }
            );
            println!("acting as    {}", t.acting_as);
            if let (Some(from), Some(at)) = (t.forked_from, t.forked_at_entry) {
                println!("forked from  {from} at entry {at}");
            }
            if let Some(parent) = t.side_of {
                println!("side chat of {parent}");
            }
            if d.clear_pending {
                println!("clear        pending: the next message starts a new context");
            }
            if let Some(c) = d.conversation_id {
                println!("conversation {c}");
            }
            for b in &d.branches {
                println!(
                    "branch       {} (left at entry {})",
                    b.conversation_id, b.left_at_entry
                );
            }
            if let Some(f) = &d.run_failure {
                println!("failure      {}", line(f));
            }
            for a in &d.pending_approvals {
                println!("approval     {} {}: {}", a.id, a.tool, line(&a.summary));
            }
            for s in d.todos.iter().flat_map(|t| &t.steps) {
                let mark = match s.status {
                    TodoStatus::Completed => "[x]",
                    TodoStatus::InProgress => "[>]",
                    TodoStatus::Pending => "[ ]",
                };
                println!("task         {mark} {}", line(&s.step));
            }
            let machines: Vec<Machine> = session
                .call(
                    None,
                    Method::GET,
                    &format!("/v1/machines?project={}&thread={thread}", t.project),
                    None,
                )
                .await?;
            for m in machines {
                println!(
                    "machine      {} {} {} {}",
                    m.name,
                    m.id,
                    serde_json::to_value(m.state)?.as_str().unwrap_or(""),
                    m.head.as_deref().unwrap_or("-")
                );
            }
            println!("entries:");
            let mut after = 0;
            loop {
                let mut path = format!("/v1/threads/{thread}/entries?after={after}&limit=500");
                if let Some(b) = branch {
                    path.push_str(&format!("&branch={b}"));
                }
                let page: ThreadEntries = session.call(None, Method::GET, &path, None).await?;
                for e in &page.entries {
                    let id = e.entry["id"].as_i64().unwrap_or(0);
                    after = after.max(id);
                    for (kind, text) in describe(&e.entry) {
                        if kind == "system" && !all {
                            continue;
                        }
                        println!("{id:>6} {kind:<10} {text}");
                    }
                }
                match page.next_after {
                    Some(n) if !page.entries.is_empty() => after = after.max(n),
                    _ => break,
                }
            }
        }
        ThreadCmd::Set {
            thread,
            title,
            access,
            pinned,
            settled,
            snooze,
            wake,
        } => {
            let mut patch = serde_json::Map::new();
            if let Some(title) = title {
                patch.insert("title".into(), json!(title));
            }
            if let Some(access) = access {
                let access = match access {
                    Access::Full => ThreadAccess::Full,
                    Access::Supervised => ThreadAccess::Supervised,
                };
                patch.insert("access".into(), json!(access));
            }
            let mut state = serde_json::Map::new();
            if let Some(pinned) = pinned {
                state.insert("pinned".into(), json!(pinned));
            }
            if let Some(settled) = settled {
                state.insert("settled".into(), json!(settled));
            }
            if let Some(d) = snooze {
                let until = time::OffsetDateTime::now_utc() + d;
                state.insert("snoozed_until".into(), json!(until.format(&Rfc3339)?));
            }
            if wake {
                state.insert("snoozed_until".into(), Value::Null);
            }
            if patch.is_empty() && state.is_empty() {
                anyhow::bail!(
                    "nothing to set: pass --title, --access, --pinned, --settled, --snooze or --wake"
                );
            }
            if !patch.is_empty() {
                let d: ThreadDetail = session
                    .call(
                        None,
                        Method::PATCH,
                        &format!("/v1/threads/{thread}"),
                        Some(&Value::Object(patch)),
                    )
                    .await?;
                println!(
                    "{} ({})",
                    d.thread.title,
                    serde_json::to_value(d.thread.access)?
                        .as_str()
                        .unwrap_or("")
                );
            }
            if !state.is_empty() {
                mark(session, thread, Value::Object(state)).await?;
            }
        }
        ThreadCmd::Send { thread, message } => {
            let s: Submitted = session
                .call(
                    None,
                    Method::POST,
                    &format!("/v1/threads/{thread}/messages"),
                    Some(&json!({ "message": message })),
                )
                .await?;
            println!("submitted {}", s.submission_id);
        }
        ThreadCmd::Steer {
            thread,
            message,
            mode,
        } => {
            let mode = match mode {
                Mode::NextRound => SteerMode::NextRound,
                Mode::Interrupt => SteerMode::Interrupt,
                Mode::Queue => SteerMode::Queue,
            };
            let s: Submitted = session
                .call(
                    None,
                    Method::POST,
                    &format!("/v1/threads/{thread}/steer"),
                    Some(&json!({ "message": message, "mode": mode })),
                )
                .await?;
            println!("submitted {}", s.submission_id);
        }
        ThreadCmd::Wait {
            thread,
            status: wanted,
            timeout,
        } => {
            let deadline = Instant::now() + Duration::from_secs(timeout);
            loop {
                let d = detail(session, thread).await?;
                let now = d.thread.status;
                let done = match wanted {
                    Wanted::Idle => now == ThreadStatus::Idle,
                    Wanted::Running => now == ThreadStatus::Running,
                    Wanted::Waiting => now == ThreadStatus::Waiting,
                };
                if done {
                    println!("{}", status(now));
                    return Ok(ExitCode::SUCCESS);
                }
                if now == ThreadStatus::Failed && wanted != Wanted::Running {
                    bail!(
                        "the thread's run failed: {}",
                        d.run_failure.as_deref().unwrap_or("no reason given")
                    );
                }
                if now == ThreadStatus::Archived {
                    bail!("the thread is archived");
                }
                if Instant::now() > deadline {
                    bail!("still {} after {timeout}s", status(now));
                }
                tokio::time::sleep(Duration::from_millis(500)).await;
            }
        }
        ThreadCmd::Rollback {
            thread,
            entry,
            branch,
        } => {
            let r: RolledBack = session
                .call(
                    None,
                    Method::POST,
                    &format!("/v1/threads/{thread}/rollback"),
                    Some(&json!({ "to_entry": entry, "branch": branch })),
                )
                .await?;
            println!(
                "rolled back to entry {entry}: conversation {}, left {} as a side branch",
                r.thread.conversation_id.unwrap_or_default(),
                r.previous_conversation_id
            );
            print_machines(&r.machines);
            for m in r.stopped {
                println!("machine {m}: detached and spun down");
            }
        }
        ThreadCmd::Fork {
            thread,
            entry,
            title,
        } => {
            let f: Forked = session
                .call(
                    None,
                    Method::POST,
                    &format!("/v1/threads/{thread}/fork"),
                    Some(&json!({ "at_entry": entry, "title": title })),
                )
                .await?;
            println!(
                "{} ({})",
                f.thread.thread.id,
                status(f.thread.thread.status)
            );
            print_machines(&f.machines);
        }
        ThreadCmd::Side { thread, question } => {
            let f: Forked = session
                .call(
                    None,
                    Method::POST,
                    &format!("/v1/threads/{thread}/fork"),
                    Some(&json!({ "side_chat": true, "message": question })),
                )
                .await?;
            println!(
                "{} ({}) at entry {}",
                f.thread.thread.id,
                status(f.thread.thread.status),
                f.thread.thread.forked_at_entry.unwrap_or_default()
            );
            print_machines(&f.machines);
        }
        ThreadCmd::SideChats { thread } => {
            let list: Vec<Thread> = session
                .call(
                    None,
                    Method::GET,
                    &format!("/v1/threads/{thread}/side-chats"),
                    None,
                )
                .await?;
            println!("{:<36} {:<9} {:<20} TITLE", "ID", "STATUS", "CREATED");
            for t in list {
                println!(
                    "{:<36} {:<9} {:<20} {}",
                    t.id,
                    status(t.status),
                    t.created_at.format(&Rfc3339)?,
                    t.title
                );
            }
        }
        ThreadCmd::Clear { thread, undo } => {
            let path = if undo { "clear/undo" } else { "clear" };
            let d: ThreadDetail = session
                .call(
                    None,
                    Method::POST,
                    &format!("/v1/threads/{thread}/{path}"),
                    None,
                )
                .await?;
            println!(
                "{}",
                if d.clear_pending {
                    "cleared: the next message starts a new context"
                } else {
                    "the next message goes on in the current context"
                }
            );
        }
        ThreadCmd::Approve {
            thread,
            approval,
            deny,
            remember,
        } => {
            let a: Approval = session
                .call(
                    None,
                    Method::POST,
                    &format!("/v1/threads/{thread}/approvals/{approval}"),
                    Some(&json!({
                        "decision": if deny { "deny" } else { "approve" },
                        "remember": remember,
                    })),
                )
                .await?;
            println!(
                "{}: {}",
                a.id,
                serde_json::to_value(a.status)?.as_str().unwrap_or("")
            );
        }
        ThreadCmd::Abort { thread } => stop(session, thread, "abort").await?,
        ThreadCmd::Archive { thread } => stop(session, thread, "archive").await?,
        ThreadCmd::Delete {
            thread,
            delete_machines: destroy_machines,
        } => {
            let d: DeletedThread = session
                .call(
                    None,
                    Method::DELETE,
                    &format!("/v1/threads/{thread}?destroy_machines={destroy_machines}"),
                    None,
                )
                .await?;
            println!("deleted {}", d.id);
            for t in d.side_chats {
                println!("side chat {t} deleted");
            }
            for m in d.detached {
                println!("{m} detached");
            }
            for m in d.destroyed {
                println!("{m} destroyed");
            }
        }
        ThreadCmd::Retry { thread } => {
            let s: Submitted = session
                .call(
                    None,
                    Method::POST,
                    &format!("/v1/threads/{thread}/retry"),
                    Some(&json!({})),
                )
                .await?;
            println!("submitted {}", s.submission_id);
        }
        ThreadCmd::Takeover { thread } => {
            let t: Thread = session
                .call(
                    None,
                    Method::POST,
                    &format!("/v1/threads/{thread}/takeover"),
                    Some(&json!({})),
                )
                .await?;
            println!("acting as {}", t.acting_as);
        }
        ThreadCmd::Unarchive { thread } => stop(session, thread, "unarchive").await?,
    }
    Ok(ExitCode::SUCCESS)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn entries_read_as_lines() {
        let user = json!({ "kind": "pi.user", "model": [{ "role": "user", "content": "a\nb" }] });
        assert_eq!(describe(&user), [("user".into(), "a\\nb".into())]);
        let call = json!({ "kind": "pi.assistant", "model": [{ "role": "assistant", "content": [
            { "type": "text", "text": "ok" },
            { "type": "toolCall", "name": "bash", "arguments": { "command": "ls" } },
        ] }] });
        assert_eq!(
            describe(&call),
            [
                ("assistant".into(), "ok".into()),
                ("call".into(), r#"bash {"command":"ls"}"#.into())
            ]
        );
        let result = json!({ "kind": "pi.tool-result", "model": [{ "role": "toolResult", "toolName": "bash",
            "isError": true, "content": [{ "type": "text", "text": "no\n" }] }] });
        assert_eq!(describe(&result), [("result!".into(), "bash: no".into())]);
        let activity = json!({ "kind": "anastro.activity",
            "data": { "action": "saved", "text": "frank saved `a.rs` in machine `box`." } });
        assert_eq!(
            describe(&activity),
            [(
                "activity".into(),
                "frank saved `a.rs` in machine `box`.".into()
            )]
        );
        let told = json!({ "kind": "anastro.activity-told", "data": {},
            "model": [{ "role": "user", "content": "<activity>frank saved `a.rs` in machine `box`.</activity>" }] });
        assert!(describe(&told).is_empty());
        let other = json!({ "kind": "anastro.approval", "data": { "id": "a1" } });
        assert_eq!(
            describe(&other),
            [("anastro.approval".into(), r#"{"id":"a1"}"#.into())]
        );
    }
}
