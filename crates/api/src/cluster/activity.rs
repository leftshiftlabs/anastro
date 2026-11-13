//! People's actions on a thread's machines, recorded in the thread's log
//! (§14.3, §14.5): a file saved from the Files tab, a terminal session or a
//! command that changed files, a restore, and attaching, detaching,
//! spinning down, resuming, moving and destroying. Each is an
//! `anastro.activity` entry, which the log shows at once, even while the
//! thread works, and an `anastro.activity-told` the agent reads at its next
//! turn, as a user message it's told isn't a request; nothing runs because of
//! either.
//!
//! A change to the files is linked to the activity entry, at the moment of
//! the change in the log, so rollbacks and `machines_at` see it. The link is
//! written only while the change is still the machine's head and no
//! committing command runs in it; otherwise a tool call's own link, ordered
//! after, covers it.
//!
//! An action is queued in `threads.activity_outbox` before the sidecar is
//! asked, and delivered at once when nothing of its thread waits ahead of it.
//! One the sidecar couldn't take stays queued and `apid` tries again, backing
//! off, in order per thread, for up to a day; the sidecar admits its request
//! ID once, so a retry after a lost answer makes no second entry. A thread
//! that's gone or archived drops it.

use anastro_agents_client as agents;
use anastro_db::machines as db;
use serde::Serialize;
use uuid::Uuid;

use crate::AppState;
use crate::auth::Principal;

/// What a person did.
#[derive(Debug, Clone, Copy)]
pub(super) enum Action<'a> {
    Saved {
        path: &'a str,
    },
    Terminal,
    Ran {
        command: &'a str,
        exit_code: Option<i32>,
    },
    Restored,
    Attached,
    Detached,
    /// Attached to another thread, with `force`, away from this one.
    Taken,
    SpunDown,
    Resumed,
    Moved,
    Destroyed,
}

/// A change to the machine's files: the head before and after it.
#[derive(Debug, Clone, Copy)]
pub(super) struct Change<'a> {
    pub before: Option<&'a str>,
    pub after: &'a str,
}

impl<'a> Change<'a> {
    /// What a checkpoint found, if it changed anything.
    pub fn of(c: &'a anastro_agent_proto::Checkpointed) -> Option<Self> {
        (c.parent.as_deref() != Some(c.snapshot.as_str())).then(|| Self {
            before: c.parent.as_deref(),
            after: &c.snapshot,
        })
    }
}

/// An `anastro.activity` entry's `data`, as the web UI reads it.
#[derive(Debug, Serialize)]
struct Data<'a> {
    action: &'static str,
    by: By<'a>,
    machine: MachineRef<'a>,
    #[serde(skip_serializing_if = "Option::is_none")]
    path: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    command: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    exit_code: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    fs_before: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    fs_after: Option<&'a str>,
}

#[derive(Debug, Serialize)]
struct By<'a> {
    kind: &'static str,
    id: Uuid,
    name: &'a str,
}

#[derive(Debug, Serialize)]
struct MachineRef<'a> {
    id: Uuid,
    name: &'a str,
}

/// A command as the agent reads it: one line, at most this many characters.
const COMMAND_MAX: usize = 200;

fn one_line(s: &str) -> String {
    let line: String = s.split_whitespace().collect::<Vec<_>>().join(" ");
    match line.char_indices().nth(COMMAND_MAX) {
        Some((i, _)) => format!("{}…", &line[..i]),
        None => line,
    }
}

/// Who did it, if a person did: people and service accounts, not threads
/// (a thread's own calls are its tool calls) or the system.
fn actor(principal: &Principal) -> Option<By<'_>> {
    match principal {
        Principal::User { id, name, .. } => Some(By {
            kind: "user",
            id: *id,
            name,
        }),
        Principal::ServiceAccount { id, name, .. } => Some(By {
            kind: "service_account",
            id: *id,
            name,
        }),
        _ => None,
    }
}

/// What the agent reads.
fn text(by: &str, machine: &str, action: Action<'_>, change: Option<Change<'_>>) -> String {
    let m = format!("machine `{machine}`");
    match action {
        Action::Saved { path } => format!("{by} saved `{path}` in {m}."),
        Action::Terminal => format!("{by} changed files in {m} from a terminal."),
        Action::Ran { command, exit_code } => {
            let code =
                exit_code.map_or_else(|| "it was stopped".to_owned(), |c| format!("exit code {c}"));
            format!(
                "{by} ran `{}` in {m} ({code}), changing its files.",
                one_line(command)
            )
        }
        Action::Restored => match change {
            Some(c) => format!("{by} restored {m}'s files to snapshot {}.", c.after),
            None => format!("{by} restored {m}'s files to an earlier snapshot."),
        },
        Action::Attached => format!("{by} attached {m} to this thread."),
        Action::Detached => {
            format!("{by} detached {m} from this thread; use `machine_attach` to take it back.")
        }
        Action::Taken => {
            format!("{by} gave {m} to another thread: it is no longer attached to this one.")
        }
        Action::SpunDown => format!("{by} spun down {m}; it resumes when it's next used."),
        Action::Resumed => format!("{by} resumed {m}."),
        Action::Moved => format!("{by} moved {m} to another host."),
        Action::Destroyed => format!("{by} destroyed {m}."),
    }
}

fn name(action: Action<'_>) -> &'static str {
    match action {
        Action::Saved { .. } => "saved",
        Action::Terminal => "terminal",
        Action::Ran { .. } => "ran",
        Action::Restored => "restored",
        Action::Attached => "attached",
        Action::Detached => "detached",
        Action::Taken => "taken",
        Action::SpunDown => "spun_down",
        Action::Resumed => "resumed",
        Action::Moved => "moved",
        Action::Destroyed => "destroyed",
    }
}

/// Record `action` on `m` in `thread`'s log, linking `change` (§14.5).
/// Nothing when no person did it.
pub(super) async fn record(
    app: &AppState,
    principal: &Principal,
    m: &db::Machine,
    thread: Uuid,
    action: Action<'_>,
    change: Option<Change<'_>>,
) {
    let Some(by) = actor(principal) else { return };
    if app.agents.is_none() {
        return;
    }
    let (path, command, exit_code) = match action {
        Action::Saved { path } => (Some(path), None, None),
        Action::Ran { command, exit_code } => (None, Some(command), exit_code),
        _ => (None, None, None),
    };
    let text = text(by.name, &m.name, action, change);
    let data = Data {
        action: name(action),
        by,
        machine: MachineRef {
            id: m.id,
            name: &m.name,
        },
        path,
        command,
        exit_code,
        fs_before: change.and_then(|c| c.before),
        fs_after: change.map(|c| c.after),
    };
    let serde_json::Value::Object(data) = serde_json::to_value(&data).expect("serializes") else {
        unreachable!("a struct serializes to an object")
    };
    let body = serde_json::json!({ "text": text, "data": data });
    let Some(db) = app.db.as_ref() else { return };
    let id = Uuid::now_v7();
    let snapshot = change.map(|c| c.after);
    // Queued first, so it isn't lost if the sidecar can't take it now.
    match anastro_db::threads::queue_activity(db, id, thread, m.id, &body, snapshot).await {
        Ok(true) => {} // Behind others of the thread: the outbox delivers it after them.
        Ok(false) => {
            let pending = anastro_db::threads::PendingActivity {
                id,
                thread_id: thread,
                machine_id: m.id,
                body,
                snapshot_id: snapshot.map(str::to_owned),
                attempts: 0,
                created_at: time::OffsetDateTime::now_utc(),
            };
            deliver(app, &pending).await;
        }
        Err(e) => {
            tracing::warn!(%thread, machine = %m.id, error = %e, "queueing a person's action for the thread")
        }
    }
}

/// How a delivery went.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Delivered {
    Done,
    /// It will be tried again.
    Retry,
    /// The thread won't take it (gone, or archived), or it waited a day.
    Dropped,
}

/// Hand a queued action to the sidecar and link its change (§14.5); on a
/// failure the outbox keeps it for another try.
pub async fn deliver(app: &AppState, p: &anastro_db::threads::PendingActivity) -> Delivered {
    let (Some(db), Some(sidecar)) = (app.db.as_ref(), app.agents.as_ref()) else {
        return Delivered::Retry;
    };
    let field = |k: &str| p.body.get(k).cloned();
    let (Some(serde_json::Value::String(text)), Some(serde_json::Value::Object(data))) =
        (field("text"), field("data"))
    else {
        anastro_db::threads::activity_done(db, p.id).await.ok();
        return Delivered::Dropped;
    };
    let body = agents::Activity {
        text,
        data,
        request_id: p.id.to_string(),
    };
    let (thread, machine) = (p.thread_id, p.machine_id);
    let recorded = match sidecar.client.record_activity(&thread, &body).await {
        Ok(r) => r,
        Err(agents::Error::Status { status, problem }) if matches!(status, 400 | 404 | 409) => {
            let why = problem.and_then(|p| p.detail).unwrap_or_default();
            tracing::info!(%thread, %machine, status, why, "the thread won't take a person's action");
            anastro_db::threads::activity_done(db, p.id).await.ok();
            return Delivered::Dropped;
        }
        Err(e) => {
            let attempts = p.attempts + 1;
            return match anastro_db::threads::activity_failed(db, p.id, &e.to_string()).await {
                Ok(true) => {
                    tracing::warn!(%thread, %machine, attempts, error = %e, "a person's action waits for the agents sidecar");
                    Delivered::Retry
                }
                Ok(false) => {
                    tracing::error!(%thread, %machine, attempts, error = %e, "a person's action never reached its thread");
                    Delivered::Dropped
                }
                Err(db_err) => {
                    tracing::warn!(%thread, %machine, error = %db_err, "noting a failed delivery");
                    Delivered::Retry
                }
            };
        }
    };
    if p.body["data"]["action"] == "destroyed" {
        let linked = async {
            let mut conn = db.write().await?;
            anastro_db::threads::link_machine_deletion(
                &mut conn,
                thread,
                recorded.conversation_id,
                recorded.at,
                machine,
            )
            .await
        }
        .await;
        if let Err(e) = linked {
            // Keep the outbox entry until its deletion is linked. Redelivery
            // uses the same request ID and returns the same log position.
            tracing::warn!(%thread, %machine, error = %e, "linking a person's deletion");
            return Delivered::Retry;
        }
    }
    if let Some(snapshot) = &p.snapshot_id {
        let linked = anastro_db::threads::link_activity(
            db,
            thread,
            recorded.conversation_id,
            recorded.at,
            machine,
            snapshot,
        )
        .await;
        match linked {
            Ok(true) => {}
            Ok(false) => {
                tracing::debug!(%thread, %machine, "the change is no longer the head: not linked")
            }
            Err(e) => tracing::warn!(%thread, %machine, error = %e, "linking a person's change"),
        }
    }
    if let Err(e) = anastro_db::threads::activity_done(db, p.id).await {
        // Delivered again later: the sidecar admits the request ID once.
        tracing::warn!(%thread, %machine, error = %e, "clearing a delivered action");
    }
    Delivered::Done
}

/// One pass over the outbox: deliver what's due, oldest first; a thread
/// whose action failed keeps the rest of its actions waiting behind it.
pub async fn deliver_due(app: &AppState) -> Result<usize, sqlx::Error> {
    let Some(db) = app.db.as_ref() else {
        return Ok(0);
    };
    let due = anastro_db::threads::due_activity(db, 50).await?;
    let mut failed = std::collections::HashSet::new();
    let mut done = 0;
    for p in &due {
        if failed.contains(&p.thread_id) {
            anastro_db::threads::activity_release(db, p.id).await?;
            continue;
        }
        match deliver(app, p).await {
            Delivered::Done => done += 1,
            Delivered::Retry => {
                failed.insert(p.thread_id);
            }
            Delivered::Dropped => {}
        }
    }
    Ok(done)
}

/// How often `apid` looks for actions due another try.
const OUTBOX_EVERY: std::time::Duration = std::time::Duration::from_secs(5);

/// Deliver the outbox in the background, for as long as `apid` runs.
pub fn spawn(app: AppState) {
    if app.db.is_none() || app.agents.is_none() {
        return;
    }
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(OUTBOX_EVERY);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tick.tick().await;
            if let Err(e) = deliver_due(&app).await {
                tracing::warn!(error = %e, "delivering people's actions to their threads");
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn commands_are_one_short_line() {
        assert_eq!(one_line("cargo  fmt\n&& git diff"), "cargo fmt && git diff");
        let long = "x".repeat(300);
        assert_eq!(one_line(&long).chars().count(), COMMAND_MAX + 1);
    }

    #[test]
    fn checkpoints_that_changed_nothing_are_no_change() {
        let same = anastro_agent_proto::Checkpointed {
            parent: Some("s1".into()),
            snapshot: "s1".into(),
        };
        assert!(Change::of(&same).is_none());
        let first = anastro_agent_proto::Checkpointed {
            parent: None,
            snapshot: "s1".into(),
        };
        assert_eq!(Change::of(&first).map(|c| c.after), Some("s1"));
    }
}
