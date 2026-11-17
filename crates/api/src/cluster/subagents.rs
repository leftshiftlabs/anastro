//! Sub-agents (§14.16): threads an agent starts to do part of its work, each
//! in a context of its own, on any model the org's inference accounts serve,
//! so a Claude thread can hand work to a Codex one and the other way round.
//!
//! A sub-agent is a thread in the parent's project, acting as the parent's
//! user with the parent's access mode, linked to it (`spawned_by`). It
//! starts with stopped copies of the parent's machines as they are now (a
//! machine has one writer), or none, and may be lent some of them: detached
//! from the parent until the sub-agent is done or cancelled, then given
//! back. The parent's agent starts it, reads where it is and its answer
//! (waiting for it, as long as it likes), steers it and cancels it; people
//! see all of it in the UI. Sub-agents go at most [`MAX_DEPTH`] deep, and a
//! thread has at most [`MAX_RUNNING`] at work at once.

use std::time::Duration;

use anastro_agents_client as agents;
use anastro_api_types::Problem;
use anastro_api_types::threads::{
    CreateThread, SpawnSubagent, SteerMode, Subagent, SubagentMachines, SubagentMessage,
    SubagentStatus, ThreadAccess,
};
use anastro_db::machines::{self as db_machines, Filter, Transition};
use anastro_db::threads::{self as db_threads};
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::{Extension, Json};
use dwfs_control::SnapshotId;
use serde::Deserialize;
use utoipa::IntoParams;
use utoipa_axum::{router::OpenApiRouter, routes};
use uuid::Uuid;

use super::exec::IDEMPOTENCY_KEY;
use super::threads::{Message, from_agents, sidecar, start, submit, thread};
use super::{db, machines};
use crate::auth::{Access, Principal};
use crate::{ApiError, AppState};

/// A sub-agent's sub-agent's sub-agent, at most.
pub const MAX_DEPTH: i64 = 3;
/// Sub-agents of one thread at work (running or waiting) at once.
pub const MAX_RUNNING: usize = 6;
/// The longest a read waits for a sub-agent to finish; the agent asks again.
const WAIT_MAX: u64 = 50;

pub fn router() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(spawn_subagent, list_subagents))
        .routes(routes!(get_subagent))
        .routes(routes!(message_subagent))
        .routes(routes!(cancel_subagent))
}

fn conflict(detail: impl Into<String>) -> ApiError {
    ApiError::new(StatusCode::CONFLICT, detail)
}

fn bad(detail: impl Into<String>) -> ApiError {
    ApiError::new(StatusCode::BAD_REQUEST, detail)
}

/// The parent thread, as its own agent or a project editor sees it. A
/// thread's token reaches only its own sub-agents.
async fn parent(
    state: &AppState,
    principal: &Principal,
    access: &Access,
    id: Uuid,
) -> Result<db_threads::Thread, ApiError> {
    let t = db_threads::get(db(state)?, id)
        .await?
        .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "no such thread"))?;
    let allowed = match principal {
        Principal::Thread { id: me, .. } => *me == id,
        _ => access.has("project:editor"),
    };
    if !allowed {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "a thread starts and reads only its own sub-agents",
        ));
    }
    Ok(t)
}

/// `child`, if it's `parent`'s sub-agent.
async fn child_of(
    state: &AppState,
    parent: Uuid,
    child: Uuid,
) -> Result<db_threads::Thread, ApiError> {
    db_threads::get(db(state)?, child)
        .await?
        .filter(|t| t.spawned_by == Some(parent))
        .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "no such sub-agent of this thread"))
}

/// The text of its latest answer on its current branch.
async fn answer(state: &AppState, child: Uuid) -> Option<String> {
    let page = sidecar(state)
        .ok()?
        .client
        .entries(&child, None, None, Some(50), None)
        .await
        .ok()?;
    page.entries.iter().find_map(|e| {
        (e.entry.get("kind")?.as_str()? == "pi.assistant").then_some(())?;
        let content = e.entry.get("model")?.get(0)?.get("content")?.as_array()?;
        let text: Vec<&str> = content
            .iter()
            .filter(|c| c.get("type").and_then(|t| t.as_str()) == Some("text"))
            .filter_map(|c| c.get("text")?.as_str())
            .collect();
        let text = text.join("\n");
        (!text.trim().is_empty()).then_some(text)
    })
}

/// Where it is, its answer, its machines; once it's done, failed or
/// cancelled, the machines it was lent go back to their lender.
async fn describe(state: &AppState, t: &db_threads::Thread) -> Result<Subagent, ApiError> {
    let live = sidecar(state)?.client.thread_state(&t.id).await.ok();
    let answer = answer(state, t.id).await;
    let failure = live.as_ref().and_then(|s| s.run_failure.clone());
    let status = match live.as_ref().map(|s| s.status) {
        _ if t.archived_at.is_some() => SubagentStatus::Cancelled,
        Some(agents::ThreadStateStatus::Archived) => SubagentStatus::Cancelled,
        Some(agents::ThreadStateStatus::Running) | None => SubagentStatus::Running,
        Some(agents::ThreadStateStatus::Waiting) => SubagentStatus::Waiting,
        Some(agents::ThreadStateStatus::Failed) => SubagentStatus::Failed,
        Some(agents::ThreadStateStatus::Idle) => match failure.as_deref() {
            Some("aborted") => SubagentStatus::Cancelled,
            Some(_) => SubagentStatus::Failed,
            // Started, its task not yet taken up.
            None if answer.is_none() => SubagentStatus::Running,
            None => SubagentStatus::Done,
        },
    };
    let mut returned = Vec::new();
    if matches!(
        status,
        SubagentStatus::Done | SubagentStatus::Failed | SubagentStatus::Cancelled
    ) {
        returned = give_back(state, t).await?;
    }
    let db = db(state)?;
    let machines = db_machines::list(
        db,
        &Filter {
            projects: vec![t.project_id],
            thread: Some(t.id),
            ..Default::default()
        },
    )
    .await?
    .into_iter()
    .map(|m| m.id)
    .collect();
    let mut thread = thread(
        t,
        live.as_ref().map(|s| super::threads::live_status(s.status)),
    );
    thread.spawned_by = t.spawned_by;
    Ok(Subagent {
        thread,
        status,
        answer,
        failure: matches!(status, SubagentStatus::Failed)
            .then_some(failure)
            .flatten(),
        machines,
        returned,
    })
}

/// The machines lent to `t` that are still its, back to their lender.
async fn give_back(state: &AppState, t: &db_threads::Thread) -> Result<Vec<Uuid>, ApiError> {
    let db = db(state)?;
    let mut back = Vec::new();
    for (machine, lender) in db_threads::lent_to(db, t.id).await? {
        let m = db_machines::get(db, machine).await?;
        if m.as_ref().is_some_and(|m| m.thread_id == Some(t.id)) {
            match db_machines::attach(db, machine, lender, true, &format!("thread:{}", t.id))
                .await?
            {
                Transition::Changed(_) | Transition::Unchanged(_) => back.push(machine),
                Transition::Conflict(why) => {
                    tracing::warn!(%machine, thread = %t.id, why, "giving a lent machine back");
                    continue;
                }
                Transition::NotFound => {}
            }
        }
        db_threads::lent_returned(db, t.id, machine).await?;
    }
    Ok(back)
}

/// A sub-agent's title: its task's first line, at most 80 characters.
fn title_of(task: &str) -> String {
    let line = task
        .lines()
        .find(|l| !l.trim().is_empty())
        .unwrap_or("Sub-agent")
        .trim();
    match line.char_indices().nth(80) {
        Some((i, _)) => format!("{}…", &line[..i]),
        None => line.to_owned(),
    }
}

/// Start a sub-agent of the thread (§14.16): a thread of its own on `model`
/// (any the org serves, the parent's otherwise), given `task` as its first
/// message, with copies of the parent's machines (or none), and the
/// machines `lend` names lent to it until it's done. From the parent's
/// agent, retried with the same `Idempotency-Key`, it starts no second one.
#[utoipa::path(
    post,
    path = "/v1/threads/{id}/subagents",
    tag = "threads",
    operation_id = "spawn_subagent",
    extensions(
        ("x-roles" = json!(["project:editor", "thread"])),
        ("x-resource" = json!({ "kind": "thread", "path": "id" })),
    ),
    params(("id" = Uuid, Path), ("Idempotency-Key" = Option<String>, Header, description = "The tool call that starts it")),
    request_body = SpawnSubagent,
    responses(
        (status = 201, body = Subagent),
        (status = 200, description = "That call started it already", body = Subagent),
        (status = 400, body = Problem),
        (status = 403, body = Problem),
        (status = 404, body = Problem),
        (status = 409, description = "Archived, too deep, or too many at work", body = Problem),
    )
)]
async fn spawn_subagent(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Extension(access): Extension<Access>,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
    Json(req): Json<SpawnSubagent>,
) -> Result<(StatusCode, Json<Subagent>), ApiError> {
    let p = parent(&state, &principal, &access, id).await?;
    let call = headers
        .get(IDEMPOTENCY_KEY)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    let (made, sub) = spawn(&state, &p, req, call).await?;
    let status = if made {
        StatusCode::CREATED
    } else {
        StatusCode::OK
    };
    Ok((status, Json(sub)))
}

/// Start a sub-agent of `p`: whether this call made it (false when `call`
/// started one already), and the sub-agent. A gate's agent reviewer starts
/// this way too (docs/board-automation.md §5.4).
pub(super) async fn spawn(
    state: &AppState,
    p: &db_threads::Thread,
    req: SpawnSubagent,
    call: Option<String>,
) -> Result<(bool, Subagent), ApiError> {
    let id = p.id;
    let db = db(state)?;
    if let Some(call) = &call
        && let Some(existing) = db_threads::subagent_by_call(db, id, call).await?
    {
        let t = db_threads::get(db, existing).await?.expect("just found");
        return Ok((false, describe(state, &t).await?));
    }
    let task = req.task.trim();
    if task.is_empty() {
        return Err(bad("a sub-agent needs a task"));
    }
    if p.archived_at.is_some() {
        return Err(conflict("the thread is archived"));
    }
    if db_threads::subagent_depth(db, id).await? + 1 > MAX_DEPTH {
        return Err(conflict(format!(
            "sub-agents go at most {MAX_DEPTH} deep: do this one yourself"
        )));
    }
    let mut at_work = 0;
    for c in db_threads::subagents(db, id).await? {
        if matches!(
            describe(state, &c).await?.status,
            SubagentStatus::Running | SubagentStatus::Waiting
        ) {
            at_work += 1;
        }
    }
    if at_work >= MAX_RUNNING {
        return Err(conflict(format!(
            "{at_work} sub-agents are at work already: wait for one first"
        )));
    }

    // The parent's machines it can copy or lend: attached, not destroyed.
    let attached = db_machines::list(
        db,
        &Filter {
            projects: vec![p.project_id],
            thread: Some(id),
            ..Default::default()
        },
    )
    .await?;
    let mut lent = Vec::new();
    for name in &req.lend {
        let m = attached
            .iter()
            .find(|m| m.id.to_string() == *name || m.name == *name)
            .ok_or_else(|| {
                bad(format!(
                    "no machine {name:?} attached to this thread to lend"
                ))
            })?;
        lent.push(m.clone());
    }

    let access = if p.access == "full" {
        ThreadAccess::Full
    } else {
        ThreadAccess::Supervised
    };
    let child = start(
        state,
        p.acting_as,
        CreateThread {
            project: p.project_id,
            title: req
                .title
                .clone()
                .filter(|t| !t.trim().is_empty())
                .unwrap_or_else(|| title_of(task)),
            message: None,
            attachments: Vec::new(),
            model: req.model.clone().or(p.model.clone()),
            effort: req.effort,
            fast: None,
            access: Some(access),
        },
        None,
    )
    .await?;
    let child_id = child.thread.id;
    let call = call.unwrap_or_else(|| Uuid::new_v4().to_string());
    if !db_threads::link_subagent(db, child_id, id, &call).await? {
        // Another try of the same call got there first: that one stands.
        db_threads::forget(db, child_id).await?;
        let existing = db_threads::subagent_by_call(db, id, &call)
            .await?
            .expect("linked");
        let t = db_threads::get(db, existing).await?.expect("just found");
        return Ok((false, describe(state, &t).await?));
    }

    let actor = format!("thread:{id}");
    if req.machines == SubagentMachines::Copy {
        for m in attached
            .iter()
            .filter(|m| !lent.iter().any(|l| l.id == m.id))
        {
            let Some(head) = m.head.as_deref() else {
                continue;
            };
            let snapshot: SnapshotId = match head.parse() {
                Ok(s) => s,
                Err(_) => continue,
            };
            if let Err(e) =
                machines::copy_machine(state, m, &snapshot, child_id, p.acting_as, false, &actor)
                    .await
            {
                tracing::warn!(machine = %m.id, subagent = %child_id, error = %e, "copying a machine for a sub-agent");
            }
        }
    }
    for m in &lent {
        match db_machines::attach(db, m.id, child_id, true, &actor).await? {
            Transition::Changed(_) | Transition::Unchanged(_) => {
                db_threads::lend_machine(db, child_id, m.id, id).await?;
            }
            Transition::Conflict(why) => {
                return Err(conflict(format!("lending {}: {why}", m.name)));
            }
            Transition::NotFound => return Err(bad(format!("lending {}: it's gone", m.name))),
        }
    }

    let _ = submit(
        state,
        child_id,
        Message {
            text: task.to_owned(),
            attachments: None,
            model: None,
            effort: None,
            fast: None,
            compact: false,
            request_id: Some(format!("spawn:{child_id}")),
            sent_by: actor,
        },
        SteerMode::Queue,
    )
    .await?;
    let t = db_threads::get(db, child_id).await?.expect("just made");
    Ok((true, describe(state, &t).await?))
}

/// The thread's sub-agents, oldest first, each with where it is and its answer.
#[utoipa::path(
    get,
    path = "/v1/threads/{id}/subagents",
    tag = "threads",
    operation_id = "list_subagents",
    extensions(
        ("x-roles" = json!(["project:viewer", "thread"])),
        ("x-resource" = json!({ "kind": "thread", "path": "id" })),
    ),
    params(("id" = Uuid, Path)),
    responses((status = 200, body = Vec<Subagent>), (status = 403, body = Problem), (status = 404, body = Problem))
)]
async fn list_subagents(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Path(id): Path<Uuid>,
) -> Result<Json<Vec<Subagent>>, ApiError> {
    if let Principal::Thread { id: me, .. } = &principal
        && *me != id
    {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "a thread reads only its own sub-agents",
        ));
    }
    let mut out = Vec::new();
    for c in db_threads::subagents(db(&state)?, id).await? {
        out.push(describe(&state, &c).await?);
    }
    Ok(Json(out))
}

#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
struct WaitQuery {
    /// Wait this long (at most 50 s) for it to stop working: to be done,
    /// fail, be cancelled, or need a person.
    wait_secs: Option<u64>,
}

/// One sub-agent: where it is and its answer; with `wait_secs`, once it
/// stops working, or when the wait is up.
#[utoipa::path(
    get,
    path = "/v1/threads/{id}/subagents/{child}",
    tag = "threads",
    operation_id = "get_subagent",
    extensions(
        ("x-roles" = json!(["project:viewer", "thread"])),
        ("x-resource" = json!({ "kind": "thread", "path": "id" })),
    ),
    params(("id" = Uuid, Path), ("child" = Uuid, Path), WaitQuery),
    responses((status = 200, body = Subagent), (status = 403, body = Problem), (status = 404, body = Problem))
)]
async fn get_subagent(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Path((id, child)): Path<(Uuid, Uuid)>,
    Query(q): Query<WaitQuery>,
) -> Result<Json<Subagent>, ApiError> {
    if let Principal::Thread { id: me, .. } = &principal
        && *me != id
    {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "a thread reads only its own sub-agents",
        ));
    }
    let t = child_of(&state, id, child).await?;
    let deadline =
        tokio::time::Instant::now() + Duration::from_secs(q.wait_secs.unwrap_or(0).min(WAIT_MAX));
    loop {
        let t = db_threads::get(db(&state)?, child)
            .await?
            .unwrap_or_else(|| t.clone());
        let s = describe(&state, &t).await?;
        if s.status != SubagentStatus::Running || tokio::time::Instant::now() >= deadline {
            return Ok(Json(s));
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
}

/// Send a sub-agent a message: it takes it up after what it's doing, or at
/// once when it's done, as a follow-up of its task.
#[utoipa::path(
    post,
    path = "/v1/threads/{id}/subagents/{child}/messages",
    tag = "threads",
    operation_id = "message_subagent",
    extensions(
        ("x-roles" = json!(["project:editor", "thread"])),
        ("x-resource" = json!({ "kind": "thread", "path": "id" })),
    ),
    params(("id" = Uuid, Path), ("child" = Uuid, Path), ("Idempotency-Key" = Option<String>, Header, description = "The tool call that sends it")),
    request_body = SubagentMessage,
    responses((status = 200, body = Subagent), (status = 403, body = Problem), (status = 404, body = Problem))
)]
async fn message_subagent(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Extension(access): Extension<Access>,
    Path((id, child)): Path<(Uuid, Uuid)>,
    headers: HeaderMap,
    Json(req): Json<SubagentMessage>,
) -> Result<Json<Subagent>, ApiError> {
    parent(&state, &principal, &access, id).await?;
    let t = child_of(&state, id, child).await?;
    if req.message.trim().is_empty() {
        return Err(bad("the message is empty"));
    }
    let key = headers.get(IDEMPOTENCY_KEY).and_then(|v| v.to_str().ok());
    let _ = submit(
        &state,
        child,
        Message {
            text: req.message,
            attachments: None,
            model: None,
            effort: None,
            fast: None,
            compact: false,
            request_id: Some(
                key.map_or_else(|| Uuid::new_v4().to_string(), |k| format!("parent:{k}")),
            ),
            sent_by: format!("thread:{id}"),
        },
        SteerMode::Queue,
    )
    .await?;
    Ok(Json(describe(&state, &t).await?))
}

/// Stop a sub-agent's work; the machines it was lent go back. A message
/// later starts it again.
#[utoipa::path(
    post,
    path = "/v1/threads/{id}/subagents/{child}/cancel",
    tag = "threads",
    operation_id = "cancel_subagent",
    extensions(
        ("x-roles" = json!(["project:editor", "thread"])),
        ("x-resource" = json!({ "kind": "thread", "path": "id" })),
    ),
    params(("id" = Uuid, Path), ("child" = Uuid, Path)),
    responses((status = 200, body = Subagent), (status = 403, body = Problem), (status = 404, body = Problem))
)]
async fn cancel_subagent(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Extension(access): Extension<Access>,
    Path((id, child)): Path<(Uuid, Uuid)>,
) -> Result<Json<Subagent>, ApiError> {
    parent(&state, &principal, &access, id).await?;
    let t = child_of(&state, id, child).await?;
    sidecar(&state)?
        .client
        .abort(&child)
        .await
        .map_err(from_agents)?;
    let mut s = describe(&state, &t).await?;
    // Stopped by its parent: cancelled, whatever its last run said.
    if s.status == SubagentStatus::Running || s.status == SubagentStatus::Waiting {
        s.status = SubagentStatus::Cancelled;
        s.returned = give_back(&state, &t).await?;
    }
    Ok(Json(s))
}

#[cfg(test)]
mod tests {
    #[test]
    fn titles_are_the_tasks_first_line() {
        assert_eq!(
            super::title_of("\n  Port the parser to Go\nthen test it"),
            "Port the parser to Go"
        );
        assert_eq!(super::title_of(&"x".repeat(100)).chars().count(), 81);
    }
}
