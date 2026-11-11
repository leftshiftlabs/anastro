//! People's actions on a thread's machines, recorded in the thread's log
//! (§14.3, §14.5): a file saved from the Files tab, a terminal session or a
//! command that changed files, a restore, and attaching, detaching,
//! spinning down, resuming, moving and destroying. Each is an
//! `anastro.activity` entry the agent reads at its next turn, as a user
//! message it's told isn't a request; nothing runs because of it.
//!
//! A change to the files is linked to the entry's place in the log, so
//! rollbacks and `machines_at` see it: the entry itself when the thread was
//! idle, else the submission that places it at the next turn boundary, whose
//! ID was minted at the change, before the tool calls after it. The link is
//! written only while the change is still the machine's head; once a tool
//! call has checkpointed after it, that call's own link covers it.
//!
//! Recording is best effort: the action has happened, and a sidecar that
//! can't be reached only costs the entry.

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
    let Some(sidecar) = app.agents.as_ref() else {
        return;
    };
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
    let body = agents::Activity {
        text,
        data,
        request_id: Uuid::new_v4().to_string(),
    };
    let recorded = match sidecar.client.record_activity(&thread, &body).await {
        Ok(r) => r,
        Err(e) => {
            tracing::warn!(%thread, machine = %m.id, error = %e, "recording a person's action in the thread");
            return;
        }
    };
    let (Some(change), Some(db)) = (change, app.db.as_ref()) else {
        return;
    };
    match anastro_db::threads::link_activity(
        db,
        thread,
        recorded.conversation_id,
        recorded.at,
        m.id,
        change.after,
    )
    .await
    {
        Ok(true) => {}
        Ok(false) => {
            tracing::debug!(%thread, machine = %m.id, "the change is no longer the head: not linked")
        }
        Err(e) => {
            tracing::warn!(%thread, machine = %m.id, error = %e, "linking a person's change")
        }
    }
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
