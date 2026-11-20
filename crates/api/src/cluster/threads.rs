//! Threads (§14, §15.5): apid keeps their metadata and decides who may do
//! what; the agents sidecar runs them (§14.9), called through the client
//! generated from `api/openapi/agents.json`.
//!
//! A thread resolves to its project, whose roles decide (`x-resource`,
//! §18.5): viewer to read, editor to steer, approve, roll back and fork,
//! owner to add allow rules. Threads are steered by people: thread tokens
//! can't call these.

use std::collections::HashMap;

use anastro_agents_client as agents;
use anastro_api_types::Problem;
use anastro_api_types::inference::Effort;
use anastro_api_types::threads::{
    AnswerQuestion, Approval, ApprovalStatus, Attachment, AttachmentName, Branch, CompactThread,
    CreateThread, DecideApproval, Decision, DeletedThread, EditQueued, Fork, Forked, MachineAction,
    MachineAtEntry, Question, QuestionItem, QuestionOption, QuestionStatus, QueuedMessage,
    Rollback, RolledBack, SendMessage, SpeakerRole, Steer, SteerMode, Submitted, Thread,
    ThreadAccess, ThreadDefaults, ThreadDetail, ThreadEntries, ThreadEntry, ThreadKind,
    ThreadMatch, ThreadStatus, ThreadToken, ThreadUsage, TodoStatus, TodoStep, Todos, UpdateThread,
    UpdateThreadState, WaitingOn,
};
use anastro_db::machines as db_machines;
use anastro_db::threads::{self as db_threads, NewThread};
use anastro_inference::Dialect;
use axum::body::Body;
use axum::extract::{DefaultBodyLimit, Path, Query, State};
use axum::http::{StatusCode, header};
use axum::response::Response;
use axum::{Extension, Json};
use dwfs_control::SnapshotId;
use futures::StreamExt;
use serde::Deserialize;
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;
use utoipa::IntoParams;
use utoipa_axum::{router::OpenApiRouter, routes};
use uuid::Uuid;

use super::inference::Serving;
use super::{db, machines};
use crate::auth::live::LiveAuthorization;
use crate::auth::{Access, Principal, Resource};
use crate::{ApiError, AppState};

pub fn router() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .merge(super::limit_recovery::router())
        .routes(routes!(create_thread, list_threads))
        .routes(routes!(thread_defaults))
        .routes(routes!(search_threads))
        .routes(routes!(get_thread, update_thread, delete_thread))
        .routes(routes!(regenerate_thread_title))
        .routes(routes!(update_thread_state))
        .routes(routes!(archive_thread))
        .routes(routes!(unarchive_thread))
        .routes(routes!(send_message))
        .routes(routes!(steer_thread))
        .routes(routes!(withdraw_queued, edit_queued))
        .routes(routes!(steer_queued))
        .routes(routes!(decide_approval))
        .routes(routes!(answer_question))
        .routes(routes!(rollback_thread))
        .routes(routes!(fork_thread))
        .routes(routes!(side_chats))
        .routes(routes!(clear_thread))
        .routes(routes!(undo_clear))
        .routes(routes!(abort_thread))
        .routes(routes!(compact_thread))
        .routes(routes!(retry_thread))
        .routes(routes!(take_over_thread))
        .routes(routes!(thread_entries))
        .routes(routes!(thread_events))
        .routes(routes!(mint_thread_token))
        .layer(DefaultBodyLimit::max(MAX_BODY))
}

/// What a message may carry (§14.6): images go to the model as they are,
/// text is put in the message, so a text file is held to what fits in a
/// model's context with room to spare.
const MAX_ATTACHMENTS: usize = 10;
const MAX_IMAGE: usize = 5 << 20;
const MAX_TEXT: usize = 512 << 10;
const MAX_ATTACHED: usize = 20 << 20;
/// A body with the most a message may carry, as base64, and room for the rest.
const MAX_BODY: usize = 32 << 20;

/// Images the model gets as images, and how each begins: a provider refuses
/// an image that isn't what it says, and the thread would keep it.
const IMAGES: &[(&str, &[u8])] = &[
    ("image/png", b"\x89PNG\r\n\x1a\n"),
    ("image/jpeg", b"\xff\xd8\xff"),
    ("image/gif", b"GIF8"),
    ("image/webp", b"RIFF"),
];

fn text_like(media_type: &str) -> bool {
    media_type.starts_with("text/")
        || media_type.ends_with("+json")
        || media_type.ends_with("+xml")
        || matches!(
            media_type,
            "application/json"
                | "application/xml"
                | "application/yaml"
                | "application/x-yaml"
                | "application/toml"
                | "application/javascript"
                | "application/typescript"
                | "application/x-sh"
                | "application/sql"
                | "application/graphql"
                | "application/x-ndjson"
        )
}

fn unprocessable(detail: impl Into<String>) -> ApiError {
    ApiError::new(StatusCode::UNPROCESSABLE_ENTITY, detail)
}

fn mib(n: usize) -> String {
    if n >= 1 << 20 {
        format!("{:.1} MiB", n as f64 / f64::from(1 << 20))
    } else {
        format!("{} KiB", n.div_ceil(1 << 10))
    }
}

/// Check a message's attachments for the sidecar: known types, base64,
/// within the limits. The media type goes on without its parameters.
fn attachments(list: Vec<Attachment>) -> Result<Option<Vec<agents::Attachment>>, ApiError> {
    if list.is_empty() {
        return Ok(None);
    }
    if list.len() > MAX_ATTACHMENTS {
        return Err(unprocessable(format!(
            "at most {MAX_ATTACHMENTS} attachments a message"
        )));
    }
    let mut total = 0;
    let mut out = Vec::with_capacity(list.len());
    for a in list {
        let name = a.name.trim();
        if name.is_empty() || name.len() > 255 || name.contains(['\n', '\r']) {
            return Err(unprocessable(
                "an attachment's name is one line of at most 255 bytes",
            ));
        }
        let media_type = a
            .media_type
            .split(';')
            .next()
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase();
        let bytes = data_encoding::BASE64
            .decode(a.data.as_bytes())
            .map_err(|_| unprocessable(format!("{name}: data isn't base64")))?;
        let max = if let Some((_, magic)) = IMAGES.iter().find(|(t, _)| *t == media_type) {
            let webp = media_type != "image/webp" || bytes.get(8..12) == Some(b"WEBP");
            if !bytes.starts_with(magic) || !webp {
                return Err(unprocessable(format!("{name} isn't a {media_type} image")));
            }
            MAX_IMAGE
        } else if text_like(&media_type) {
            if std::str::from_utf8(&bytes).is_err() {
                return Err(unprocessable(format!("{name} isn't UTF-8 text")));
            }
            MAX_TEXT
        } else {
            return Err(unprocessable(format!(
                "{name}: {media_type} is neither an image (png, jpeg, gif, webp) nor text"
            )));
        };
        if bytes.len() > max {
            return Err(ApiError::new(
                StatusCode::PAYLOAD_TOO_LARGE,
                format!(
                    "{name} is {}; a {} may be at most {}",
                    mib(bytes.len()),
                    if max == MAX_IMAGE {
                        "image"
                    } else {
                        "text file"
                    },
                    mib(max)
                ),
            ));
        }
        total += bytes.len();
        if total > MAX_ATTACHED {
            return Err(ApiError::new(
                StatusCode::PAYLOAD_TOO_LARGE,
                format!(
                    "a message's attachments may come to at most {}",
                    mib(MAX_ATTACHED)
                ),
            ));
        }
        out.push(agents::Attachment {
            name: name.to_owned(),
            media_type,
            data: a.data,
        });
    }
    Ok(Some(out))
}

/// A model name for the gateway; whether it serves it is the gateway's to say.
pub(super) fn model_name(model: Option<String>) -> Result<Option<String>, ApiError> {
    let Some(model) = model else { return Ok(None) };
    let model = model.trim();
    if model.is_empty() || model.len() > 200 || model.chars().any(char::is_whitespace) {
        return Err(unprocessable(
            "model is a name of at most 200 bytes, without spaces",
        ));
    }
    Ok(Some(model.to_owned()))
}

fn agents_effort(e: Effort) -> agents::Effort {
    match e {
        Effort::Off => agents::Effort::Off,
        Effort::Minimal => agents::Effort::Minimal,
        Effort::Low => agents::Effort::Low,
        Effort::Medium => agents::Effort::Medium,
        Effort::High => agents::Effort::High,
        Effort::Xhigh => agents::Effort::Xhigh,
        Effort::Max => agents::Effort::Max,
    }
}

pub(super) fn effort(s: &str) -> Option<Effort> {
    serde_json::from_value(serde_json::Value::String(s.to_owned())).ok()
}

/// The model's context window, for Pi's compaction, when the gateway knows it.
fn context_window(model: Option<&str>) -> Option<i64> {
    model
        .and_then(anastro_inference::models::context_window)
        .and_then(|w| i64::try_from(w).ok())
}

/// Where a thread's model calls go (§17.3): the project's org account that
/// serves `model`, or with no model the org's default and its first model.
/// None when inference is off or no account does; the gateway then decides.
/// An assistant's threads keep to the account its person pinned (`pin`).
async fn serving(
    state: &AppState,
    project: Uuid,
    model: Option<&str>,
    pin: Option<Uuid>,
) -> Option<Serving> {
    let (inf, db) = (state.inference.as_ref()?, state.db.as_ref()?);
    let found = async {
        let Some(p) = anastro_db::orgs::get_project(db, project).await? else {
            return Ok(None);
        };
        super::inference::serving_pinned(inf, db, p.org_id, model, pin).await
    };
    match found.await {
        Ok(s) => s,
        Err(e) => {
            tracing::warn!(%project, error = %e, "finding the account that serves a thread's model");
            None
        }
    }
}

fn agents_dialect(d: Dialect) -> agents::Dialect {
    match d {
        Dialect::Responses => agents::Dialect::Responses,
        Dialect::ChatCompletions => agents::Dialect::ChatCompletions,
        Dialect::Messages => agents::Dialect::Messages,
    }
}

/// The sidecar on this node, and what new threads default to.
#[derive(Clone)]
pub struct Agents {
    pub client: agents::Client,
    /// `[threads] default_access`.
    pub default_access: ThreadAccess,
}

pub(super) fn sidecar(state: &AppState) -> Result<&Agents, ApiError> {
    state
        .agents
        .as_ref()
        .ok_or_else(|| ApiError::new(StatusCode::SERVICE_UNAVAILABLE, "threads aren't enabled"))
}

pub(super) fn from_agents(e: agents::Error) -> ApiError {
    match e {
        agents::Error::Status { status, problem } => {
            let detail = problem
                .and_then(|p| p.detail)
                .unwrap_or_else(|| "the agents sidecar refused".into());
            let status = match status {
                400 | 404 | 409 => StatusCode::from_u16(status).expect("valid"),
                _ => StatusCode::SERVICE_UNAVAILABLE,
            };
            ApiError::new(status, detail)
        }
        agents::Error::Http(e) => {
            tracing::warn!(error = %e, "calling the agents sidecar");
            ApiError::new(
                StatusCode::SERVICE_UNAVAILABLE,
                "the agents sidecar is unavailable",
            )
        }
    }
}

/// Threads are steered by people: thread tokens and machine principals can't.
pub(super) fn person(principal: &Principal) -> Result<Uuid, ApiError> {
    match principal {
        Principal::User { id, .. } => Ok(*id),
        _ => Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "only people use the thread API",
        )),
    }
}

/// The thread the gate resolved, and the person calling.
pub(super) async fn thread_for(
    state: &AppState,
    principal: &Principal,
    id: Uuid,
) -> Result<(db_threads::Thread, Uuid), ApiError> {
    let user = person(principal)?;
    let thread = db_threads::get(db(state)?, id)
        .await?
        // An assistant's threads are its person's alone, org admins included
        // (docs/assistant.md §6.9).
        .filter(|t| t.kind == "thread" || t.acting_as == user)
        .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "no such thread"))?;
    Ok((thread, user))
}

/// What a person may not do to an assistant's own threads: its home chat
/// stays while the assistant is on, and its background runs only read
/// (docs/assistant.md §6.4), so nobody steers them.
fn refuse(t: &db_threads::Thread, op: &str) -> Result<(), ApiError> {
    let why = match (t.kind.as_str(), op) {
        ("assistant_home", "archive" | "delete") => {
            "this is your assistant's chat: turn the assistant off to remove it"
        }
        ("assistant_run", "message" | "retry") => {
            "this is a background run of your assistant, which only reads: ask in its chat instead"
        }
        _ => return Ok(()),
    };
    Err(ApiError::new(StatusCode::CONFLICT, why))
}

fn access(s: &str) -> ThreadAccess {
    if s == "full" {
        ThreadAccess::Full
    } else {
        ThreadAccess::Supervised
    }
}

pub(super) fn status(s: &str) -> ThreadStatus {
    match s {
        "running" => ThreadStatus::Running,
        "waiting" => ThreadStatus::Waiting,
        "failed" => ThreadStatus::Failed,
        "archived" => ThreadStatus::Archived,
        _ => ThreadStatus::Idle,
    }
}

pub(super) fn thread(t: &db_threads::Thread, live: Option<&str>) -> Thread {
    Thread {
        id: t.id,
        project: t.project_id,
        title: t.title.clone(),
        acting_as: t.acting_as,
        created_by: t.created_by,
        access: access(&t.access),
        model: t.model.clone(),
        effort: t.effort.as_deref().and_then(effort),
        fast: t.fast.unwrap_or(false),
        status: if t.archived_at.is_some() {
            ThreadStatus::Archived
        } else {
            live.or(t.status.as_deref())
                .map_or(ThreadStatus::Starting, status)
        },
        forked_from: t.forked_from,
        forked_at_entry: t.forked_at_entry,
        side_of: t.side_of,
        spawned_by: t.spawned_by,
        kind: match t.kind.as_str() {
            "assistant_home" => ThreadKind::AssistantHome,
            "assistant_run" => ThreadKind::AssistantRun,
            _ => ThreadKind::Thread,
        },
        created_at: t.created_at,
        archived_at: t.archived_at,
        waiting_on: match t.waiting_on.as_deref() {
            Some("approval") => Some(WaitingOn::Approval),
            Some("question") => Some(WaitingOn::Question),
            _ => None,
        },
        subagent_waiting_on: match t.subagent_waiting_on.as_deref() {
            Some("approval") => Some(WaitingOn::Approval),
            Some("question") => Some(WaitingOn::Question),
            _ => None,
        },
        last_activity_at: t.last_activity_at,
        latest_entry: t.latest_entry,
        pinned: false,
        pin_order: None,
        active_order: None,
        settled_at: None,
        unsettled_at: None,
        snoozed_until: None,
        auto_settle: true,
        unread: false,
        usage_limit: t
            .usage_limit
            .clone()
            .and_then(|v| serde_json::from_value(v).ok()),
    }
}

/// The thread as the person with this state of it sees it (§14.13): a
/// settle or un-settle holds until the thread's next activity.
pub(super) fn with_state(t: Thread, s: &db_threads::UserState) -> Thread {
    let since = |at: Option<OffsetDateTime>| at.filter(|at| *at >= t.last_activity_at);
    Thread {
        pinned: s.pinned_at.is_some(),
        pin_order: s.pin_order.filter(|_| s.pinned_at.is_some()),
        active_order: s.active_order,
        settled_at: since(s.settled_at),
        unsettled_at: since(s.unsettled_at),
        snoozed_until: s.snoozed_until,
        auto_settle: s.auto_settle,
        unread: s
            .last_seen_entry
            .is_some_and(|seen| t.latest_entry.is_some_and(|l| l > seen)),
        ..t
    }
}

/// `user`'s state of the thread, or the default.
async fn state_of(
    state: &AppState,
    user: Uuid,
    thread: Uuid,
) -> Result<db_threads::UserState, ApiError> {
    Ok(db_threads::user_states(db(state)?, user, &[thread])
        .await?
        .pop()
        .unwrap_or_else(|| db_threads::UserState::none(thread)))
}

fn approval(a: agents::Approval) -> Approval {
    Approval {
        id: a.id,
        tool: a.tool,
        summary: a.summary,
        args: serde_json::Value::Object(a.args),
        status: match a.status {
            agents::ApprovalStatus::Pending => ApprovalStatus::Pending,
            agents::ApprovalStatus::Approved => ApprovalStatus::Approved,
            agents::ApprovalStatus::Denied => ApprovalStatus::Denied,
        },
        requested_at: a.requested_at,
        decided_by: a.decided_by,
    }
}

fn question(q: agents::Question) -> Question {
    Question {
        id: q.id,
        questions: q
            .questions
            .into_iter()
            .map(|i| QuestionItem {
                header: i.header,
                question: i.question,
                options: i
                    .options
                    .into_iter()
                    .map(|o| QuestionOption {
                        label: o.label,
                        description: o.description,
                    })
                    .collect(),
                multi_select: i.multi_select,
            })
            .collect(),
        status: match q.status {
            agents::QuestionStatus::Pending => QuestionStatus::Pending,
            agents::QuestionStatus::Answered => QuestionStatus::Answered,
            agents::QuestionStatus::Dismissed => QuestionStatus::Dismissed,
        },
        answers: q.answers,
        requested_at: q.requested_at,
        answered_by: q.answered_by,
    }
}

pub(super) fn live_status(s: agents::ThreadStateStatus) -> &'static str {
    match s {
        agents::ThreadStateStatus::Idle => "idle",
        agents::ThreadStateStatus::Running => "running",
        agents::ThreadStateStatus::Waiting => "waiting",
        agents::ThreadStateStatus::Failed => "failed",
        agents::ThreadStateStatus::Archived => "archived",
    }
}

pub(super) fn detail(t: &db_threads::Thread, s: Option<agents::ThreadState>) -> ThreadDetail {
    match s {
        Some(s) => ThreadDetail {
            thread: Thread {
                waiting_on: if !s.pending_approvals.is_empty() {
                    Some(WaitingOn::Approval)
                } else if !s.pending_questions.is_empty() {
                    Some(WaitingOn::Question)
                } else {
                    None
                },
                ..thread(t, Some(live_status(s.status)))
            },
            todos: s.todos.map(|d| Todos {
                explanation: d.explanation,
                steps: d
                    .steps
                    .into_iter()
                    .map(|s| TodoStep {
                        step: s.step,
                        status: match s.status {
                            agents::TodoStepStatus::Pending => TodoStatus::Pending,
                            agents::TodoStepStatus::InProgress => TodoStatus::InProgress,
                            agents::TodoStepStatus::Completed => TodoStatus::Completed,
                        },
                    })
                    .collect(),
                updated_at: d.updated_at,
            }),
            conversation_id: Some(s.conversation_id),
            pending_approvals: s.pending_approvals.into_iter().map(approval).collect(),
            pending_questions: s.pending_questions.into_iter().map(question).collect(),
            branches: s
                .branches
                .into_iter()
                .map(|b| Branch {
                    conversation_id: b.conversation_id,
                    left_at_entry: b.left_at_entry,
                })
                .collect(),
            run_failure: s.run_failure,
            queued: s.queued.into_iter().map(queued).collect(),
            usage: None,
            clear_pending: s.clear_pending.unwrap_or(false),
        },
        None => ThreadDetail {
            thread: thread(t, None),
            conversation_id: t.conversation_id,
            pending_approvals: Vec::new(),
            pending_questions: Vec::new(),
            branches: Vec::new(),
            run_failure: None,
            queued: Vec::new(),
            usage: None,
            todos: None,
            clear_pending: t.clear_pending.unwrap_or(false),
        },
    }
}

fn queued(q: agents::QueuedMessage) -> QueuedMessage {
    QueuedMessage {
        id: q.id,
        message: q.message,
        attachments: q
            .attachments
            .into_iter()
            .map(|a| AttachmentName {
                name: a.name,
                media_type: a.media_type,
            })
            .collect(),
        created_at: OffsetDateTime::parse(&q.created_at, &Rfc3339)
            .unwrap_or(OffsetDateTime::UNIX_EPOCH),
    }
}

fn outcome(
    at: &db_threads::MachineAt,
    done: Result<(MachineAction, Uuid), ApiError>,
) -> MachineAtEntry {
    let (action, current, error) = match done {
        Ok((action, current)) => (action, Some(current), None),
        Err(e) => {
            let why = e
                .detail
                .unwrap_or_else(|| e.status.canonical_reason().unwrap_or("failed").into());
            tracing::warn!(machine = %at.machine_id, error = %why, "bringing a machine back");
            (MachineAction::Failed, None, Some(why))
        }
    };
    MachineAtEntry {
        machine: at.machine_id,
        snapshot: at.snapshot_id.clone(),
        entry: at.entry_id,
        action,
        current,
        error,
    }
}

fn snapshot_id(at: &db_threads::MachineAt) -> Result<SnapshotId, ApiError> {
    at.snapshot_id
        .parse()
        .map_err(|e| ApiError::new(StatusCode::CONFLICT, format!("linked snapshot: {e}")))
}

/// Bring the thread's machines back to `at`, their snapshots as of the entry
/// it rolled back to (§14.7). Machines attached with nothing linked there
/// are detached and spun down first; each linked one is remounted from its
/// snapshot if it's still attached, attached again and remounted if it's
/// free, and otherwise replaced by a new machine from the snapshot.
async fn restore_machines(
    state: &AppState,
    t: &db_threads::Thread,
    at: &[db_threads::MachineAt],
    actor: &str,
) -> Result<(Vec<MachineAtEntry>, Vec<Uuid>), ApiError> {
    let db = db(state)?;
    let attached = db_machines::list(
        db,
        &db_machines::Filter {
            projects: vec![t.project_id],
            thread: Some(t.id),
            ..Default::default()
        },
    )
    .await?;
    let mut stopped = Vec::new();
    for m in attached
        .iter()
        .filter(|m| m.desired_state != "destroyed" && !at.iter().any(|a| a.machine_id == m.id))
    {
        if m.desired_state == "running" {
            machines::final_checkpoint(state, m, None).await;
        }
        db_machines::request(db, m.id, db_machines::Request::SpinDown, actor).await?;
        db_machines::detach(db, m.id, actor).await?;
        stopped.push(m.id);
    }
    let mut out = Vec::new();
    for a in at {
        let done = async {
            let snapshot = snapshot_id(a)?;
            let m = db_machines::get(db, a.machine_id)
                .await?
                .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "the machine is gone"))?;
            let live = m.desired_state != "destroyed";
            if live && m.thread_id == Some(t.id) {
                if m.head.as_deref() == Some(a.snapshot_id.as_str()) {
                    return Ok((MachineAction::Unchanged, m.id));
                }
                machines::restore_onto(state, &m, &snapshot, None, actor).await?;
                return Ok((MachineAction::Restored, m.id));
            }
            if live && m.thread_id.is_none() {
                if let db_machines::Transition::Conflict(why) =
                    db_machines::attach(db, m.id, t.id, false, actor).await?
                {
                    return Err(ApiError::new(StatusCode::CONFLICT, why));
                }
                if m.head.as_deref() != Some(a.snapshot_id.as_str()) {
                    machines::restore_onto(state, &m, &snapshot, None, actor).await?;
                }
                return Ok((MachineAction::Reattached, m.id));
            }
            let copy = machines::copy_machine(state, &m, &snapshot, t.id, t.acting_as, true, actor)
                .await?;
            Ok((MachineAction::Recreated, copy.id))
        };
        out.push(outcome(a, done.await));
    }
    Ok((out, stopped))
}

/// Start a thread in a project. It has no machines until it (or you) makes or attaches one (§14.1).
#[utoipa::path(
    post,
    path = "/v1/threads",
    tag = "threads",
    operation_id = "create_thread",
    extensions(
        ("x-mcp" = json!(true)),
        ("x-roles" = json!(["project:editor"])),
        ("x-resource" = json!({ "kind": "project", "body": "project" })),
    ),
    request_body = CreateThread,
    responses(
        (status = 201, body = ThreadDetail),
        (status = 403, body = Problem),
        (status = 404, description = "No such project", body = Problem),
        (status = 413, description = "An attachment, or all of them, too large", body = Problem),
        (status = 422, description = "Too many attachments, or one of a type the model can't take", body = Problem),
        (status = 503, body = Problem),
    )
)]
async fn create_thread(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Json(mut req): Json<CreateThread>,
) -> Result<(StatusCode, Json<ThreadDetail>), ApiError> {
    let user = person(&principal)?;
    let attached = attachments(std::mem::take(&mut req.attachments))?;
    Ok((
        StatusCode::CREATED,
        Json(start(&state, user, req, attached).await?),
    ))
}

/// Create a thread and hand it to the sidecar, its attachments already checked.
pub(super) async fn start(
    state: &AppState,
    user: Uuid,
    req: CreateThread,
    attached: Option<Vec<agents::Attachment>>,
) -> Result<ThreadDetail, ApiError> {
    start_kind(state, user, req, attached, "thread", None).await
}

/// [`start`] for a thread of another kind, linked to its parent by `spawned_by`
/// (a parent thread and the call that started it) before the sidecar has it.
pub(super) async fn start_kind(
    state: &AppState,
    user: Uuid,
    req: CreateThread,
    attached: Option<Vec<agents::Attachment>>,
    kind: &str,
    spawned_by: Option<(Uuid, &str)>,
) -> Result<ThreadDetail, ApiError> {
    let db = db(state)?;
    let sidecar = sidecar(state)?;
    let access = req.access.unwrap_or(sidecar.default_access);
    let model = model_name(req.model)?;
    let pin = match (kind, spawned_by) {
        ("assistant_run", Some((home, _))) => super::assistant::pin_of_home(db, home).await?,
        ("assistant_home", _) => super::assistant::pin_of_person(db, user, req.project).await?,
        _ => None,
    };
    // Without a model, the org's default account's first.
    let serves = serving(state, req.project, model.as_deref(), pin).await;
    if pin.is_some() && serves.is_none() && state.inference.is_some() {
        return Err(unpinned(model.as_deref()));
    }
    let model = model.or_else(|| serves.as_ref().map(|s| s.model.clone()));
    let t = db_threads::create(
        db,
        NewThread {
            project_id: req.project,
            title: req.title.trim(),
            user,
            access: access_name(access),
            model: model.as_deref(),
            forked_from: None,
            side_of: None,
        },
    )
    .await?;
    if kind != "thread" || spawned_by.is_some() {
        db_threads::set_kind(db, t.id, kind, spawned_by).await?;
    }
    let created = sidecar
        .client
        .create_thread(&agents::CreateThread {
            handoff: None,
            thread_id: t.id,
            project_id: t.project_id,
            access: match access {
                ThreadAccess::Full => agents::CreateThreadAccess::Full,
                ThreadAccess::Supervised => agents::CreateThreadAccess::Supervised,
            },
            context_window: context_window(model.as_deref()),
            dialect: serves.as_ref().map(|s| agents_dialect(s.dialect)),
            account: serves.map(|s| s.account),
            model,
            effort: req.effort.map(agents_effort),
            fast: req.fast,
            message: req.message,
            attachments: attached,
            request_id: Some(format!("create:{}", t.id)),
        })
        .await;
    match created {
        Ok(s) => {
            // With what the sidecar configured it with.
            let t = db_threads::get(db, t.id).await?.unwrap_or(t);
            Ok(detail(&t, Some(s)))
        }
        Err(e) => {
            db_threads::forget(db, t.id).await?;
            Err(from_agents(e))
        }
    }
}

#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
struct ListQuery {
    project: Uuid,
    /// Include archived threads.
    #[serde(default)]
    archived: bool,
    /// Only archived threads.
    #[serde(default)]
    archived_only: bool,
    /// At most this many, newest first (default 100, at most 500).
    limit: Option<i64>,
}

/// A project's threads, newest first, each with your state of it (§14.13).
#[utoipa::path(
    get,
    path = "/v1/threads",
    tag = "threads",
    operation_id = "list_threads",
    extensions(
        ("x-mcp" = json!(true)),
        ("x-roles" = json!(["project:viewer"])),
        ("x-resource" = json!({ "kind": "project", "query": "project" })),
    ),
    params(ListQuery),
    responses((status = 200, body = Vec<Thread>), (status = 404, body = Problem))
)]
async fn list_threads(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Query(q): Query<ListQuery>,
) -> Result<Json<Vec<Thread>>, ApiError> {
    let user = person(&principal)?;
    let db = db(&state)?;
    let limit = q.limit.unwrap_or(100).clamp(1, 500);
    let listed = match (q.archived_only, q.archived) {
        (true, _) => db_threads::Listed::Archived,
        (false, true) => db_threads::Listed::All,
        (false, false) => db_threads::Listed::Active,
    };
    let list = db_threads::list(db, q.project, listed, limit).await?;
    let ids: Vec<Uuid> = list.iter().map(|t| t.id).collect();
    let states: HashMap<Uuid, db_threads::UserState> = db_threads::user_states(db, user, &ids)
        .await?
        .into_iter()
        .map(|s| (s.thread_id, s))
        .collect();
    Ok(Json(
        list.iter()
            .map(|t| match states.get(&t.id) {
                Some(s) => with_state(thread(t, None), s),
                None => thread(t, None),
            })
            .collect(),
    ))
}

#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
struct SearchQuery {
    project: Uuid,
    /// The words, as they're written; case doesn't matter. 2 to 200 characters.
    q: String,
    /// At most this many threads (default 50, at most 100).
    limit: Option<usize>,
}

/// How much of a message an excerpt shows before and after the words.
const EXCERPT_BEFORE: usize = 40;
const EXCERPT_AFTER: usize = 100;

/// A message entry's text and who said it: what you wrote, or the agent's
/// answer without its thinking and tool calls.
pub(super) fn spoken(record: &str) -> Option<(SpeakerRole, String)> {
    let e: serde_json::Value = serde_json::from_str(record).ok()?;
    let role = match e["kind"].as_str()? {
        "pi.user" => SpeakerRole::User,
        "pi.assistant" => SpeakerRole::Assistant,
        _ => return None,
    };
    let mut text = String::new();
    for m in e["model"].as_array()? {
        match &m["content"] {
            serde_json::Value::String(s) => text.push_str(s),
            serde_json::Value::Array(parts) => {
                for p in parts.iter().filter(|p| p["type"] == "text") {
                    text.push_str(p["text"].as_str().unwrap_or(""));
                }
            }
            _ => {}
        }
    }
    Some((role, text))
}

/// Where `q` first occurs in `text`, ignoring case, as a byte range of `text`.
fn find_folded(text: &str, q: &str) -> Option<(usize, usize)> {
    let needle: Vec<char> = q.chars().flat_map(char::to_lowercase).collect();
    // Each lowercased char, with the byte range of the char it came from.
    let folded: Vec<(char, usize, usize)> = text
        .char_indices()
        .flat_map(|(i, c)| c.to_lowercase().map(move |l| (l, i, i + c.len_utf8())))
        .collect();
    if needle.is_empty() || needle.len() > folded.len() {
        return None;
    }
    (0..=folded.len() - needle.len()).find_map(|at| {
        let window = &folded[at..at + needle.len()];
        window
            .iter()
            .map(|w| w.0)
            .eq(needle.iter().copied())
            .then(|| (window[0].1, window[needle.len() - 1].2))
    })
}

/// Some of `text` around `q`, on one line, or `None` if it isn't there.
fn excerpt(text: &str, q: &str) -> Option<String> {
    let (start, end) = find_folded(text, q)?;
    let head: Vec<char> = text[..start].chars().collect();
    let tail: Vec<char> = text[end..].chars().collect();
    let from = head.len().saturating_sub(EXCERPT_BEFORE);
    let to = tail.len().min(EXCERPT_AFTER);
    let mut out = String::new();
    if from > 0 {
        out.push('…');
    }
    out.extend(&head[from..]);
    out.push_str(&text[start..end]);
    out.extend(&tail[..to]);
    if to < tail.len() {
        out.push('…');
    }
    Some(out.split_whitespace().collect::<Vec<_>>().join(" "))
}

/// Search a project's threads that aren't archived (§15.5): titles, and the
/// messages on each thread's current branch, yours and the agent's. One
/// match a thread: the title first, else its newest message with the words.
/// Bounded: the newest few hundred messages that might match are read.
#[utoipa::path(
    get,
    path = "/v1/threads/search",
    tag = "threads",
    operation_id = "search_threads",
    extensions(
        ("x-mcp" = json!(true)),
        ("x-roles" = json!(["project:viewer"])),
        ("x-resource" = json!({ "kind": "project", "query": "project" })),
    ),
    params(SearchQuery),
    responses(
        (status = 200, body = Vec<ThreadMatch>),
        (status = 404, body = Problem),
        (status = 422, description = "Too short or too long", body = Problem),
    )
)]
async fn search_threads(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Query(q): Query<SearchQuery>,
) -> Result<Json<Vec<ThreadMatch>>, ApiError> {
    person(&principal)?;
    let words = q.q.trim();
    let n = words.chars().count();
    if !(2..=200).contains(&n) {
        return Err(unprocessable("search for 2 to 200 characters"));
    }
    let limit = q.limit.unwrap_or(50).clamp(1, 100);
    let mut out: Vec<ThreadMatch> = Vec::new();
    let mut at: HashMap<Uuid, usize> = HashMap::new();
    for found in db_threads::search(db(&state)?, q.project, words).await? {
        let message = found.entry.as_ref().and_then(|(id, record)| {
            let (role, text) = spoken(record)?;
            Some((*id, role, excerpt(&text, words)?))
        });
        match (at.get(&found.thread), found.entry.is_none(), message) {
            (None, true, _) => {
                at.insert(found.thread, out.len());
                out.push(ThreadMatch {
                    thread: found.thread,
                    title: true,
                    entry: None,
                    role: None,
                    excerpt: None,
                });
            }
            (Some(&i), false, Some((entry, role, text))) if out[i].entry.is_none() => {
                out[i].entry = Some(entry);
                out[i].role = Some(role);
                out[i].excerpt = Some(text);
            }
            (None, false, Some((entry, role, text))) => {
                at.insert(found.thread, out.len());
                out.push(ThreadMatch {
                    thread: found.thread,
                    title: false,
                    entry: Some(entry),
                    role: Some(role),
                    excerpt: Some(text),
                });
            }
            _ => {}
        }
    }
    out.truncate(limit);
    Ok(Json(out))
}

/// A thread with its live state: status, pending approvals, side branches.
#[utoipa::path(
    get,
    path = "/v1/threads/{id}",
    tag = "threads",
    operation_id = "get_thread",
    extensions(
        ("x-mcp" = json!(true)),
        ("x-roles" = json!(["project:viewer"])),
        ("x-resource" = json!({ "kind": "thread", "path": "id" })),
    ),
    params(("id" = Uuid, Path)),
    responses((status = 200, body = ThreadDetail), (status = 404, body = Problem))
)]
async fn get_thread(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Path(id): Path<Uuid>,
) -> Result<Json<ThreadDetail>, ApiError> {
    let (t, user) = thread_for(&state, &principal, id).await?;
    // Without the sidecar, what Postgres last heard from it.
    let live = match &state.agents {
        Some(a) => a.client.thread_state(&id).await.ok(),
        None => None,
    };
    let (requests, input_tokens, output_tokens, cached_tokens) =
        anastro_db::inference::thread_usage(db(&state)?, id).await?;
    let mine = state_of(&state, user, id).await?;
    let d = detail(&t, live);
    Ok(Json(ThreadDetail {
        thread: with_state(d.thread, &mine),
        usage: Some(ThreadUsage {
            requests,
            input_tokens,
            output_tokens,
            cached_tokens,
        }),
        ..d
    }))
}

/// A thread's title: one line of at most 200 characters, not blank.
fn title(t: &str) -> Result<&str, ApiError> {
    let t = t.trim();
    if t.is_empty() || t.chars().count() > 200 || t.contains(['\n', '\r']) {
        return Err(unprocessable(
            "a title is one line of at most 200 characters",
        ));
    }
    Ok(t)
}

fn access_name(a: ThreadAccess) -> &'static str {
    match a {
        ThreadAccess::Full => "full",
        ThreadAccess::Supervised => "supervised",
    }
}

/// What a new thread gets unless it asks otherwise: `[threads] default_access`.
#[utoipa::path(
    get,
    path = "/v1/threads/defaults",
    tag = "threads",
    operation_id = "thread_defaults",
    extensions(("x-roles" = json!(["authenticated"]))),
    responses((status = 200, body = ThreadDefaults), (status = 503, body = Problem))
)]
async fn thread_defaults(State(state): State<AppState>) -> Result<Json<ThreadDefaults>, ApiError> {
    Ok(Json(ThreadDefaults {
        access: sidecar(&state)?.default_access,
    }))
}

/// Rename a thread, or switch its access mode (§15.3): its next tool call
/// goes by the new mode, and one waiting on an approval still waits.
#[utoipa::path(
    patch,
    path = "/v1/threads/{id}",
    tag = "threads",
    operation_id = "update_thread",
    extensions(
        ("x-roles" = json!(["project:editor"])),
        ("x-resource" = json!({ "kind": "thread", "path": "id" })),
    ),
    params(("id" = Uuid, Path)),
    request_body = UpdateThread,
    responses(
        (status = 200, body = ThreadDetail),
        (status = 404, body = Problem),
        (status = 409, description = "Archived", body = Problem),
        (status = 422, description = "A blank or overlong title", body = Problem),
        (status = 503, body = Problem),
    )
)]
async fn update_thread(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Path(id): Path<Uuid>,
    Json(req): Json<UpdateThread>,
) -> Result<Json<ThreadDetail>, ApiError> {
    let (t, user) = thread_for(&state, &principal, id).await?;
    let db = db(&state)?;
    let archived = || ApiError::new(StatusCode::CONFLICT, "the thread is archived");
    if t.archived_at.is_some() {
        return Err(archived());
    }
    let new_title = req.title.as_deref().map(title).transpose()?;
    let mut live = None;
    if let Some(access) = req.access {
        // The sidecar first: the mode is what its tool calls go by.
        let s = sidecar(&state)?
            .client
            .set_access(
                &id,
                &agents::SetAccess {
                    access: match access {
                        ThreadAccess::Full => agents::SetAccessAccess::Full,
                        ThreadAccess::Supervised => agents::SetAccessAccess::Supervised,
                    },
                },
            )
            .await
            .map_err(from_agents)?;
        live = Some(s);
        if !db_threads::set_access(db, id, access_name(access), user).await? {
            return Err(archived());
        }
    }
    if let Some(new) = new_title
        && !db_threads::rename(db, id, new, user).await?
    {
        return Err(archived());
    }
    let t = db_threads::get(db, id).await?.expect("still there");
    if live.is_none()
        && let Some(a) = &state.agents
    {
        live = a.client.thread_state(&id).await.ok();
    }
    Ok(Json(detail(&t, live)))
}

/// The messages a title is made from, and how much of each.
const TITLE_MESSAGES: i64 = 6;
const TITLE_MESSAGE_CHARS: usize = 2_000;
const TITLE_CHARS: usize = 80;

const TITLE_PROMPT: &str = "You write concise titles for coding conversations. \
    Answer with the title only: at most 6 words, plain text, no quotes, no trailing period.";

/// What a model answered as a title, as one: its first line, without the
/// quotes, label or period it may have added; none if that leaves nothing.
fn title_from(answer: &str) -> Option<String> {
    let line = answer.lines().map(str::trim).find(|l| !l.is_empty())?;
    let line = line
        .strip_prefix("Title:")
        .or_else(|| line.strip_prefix("title:"))
        .unwrap_or(line)
        .trim()
        .trim_matches(|c| matches!(c, '"' | '\'' | '`' | '*' | '#'))
        .trim()
        .trim_end_matches('.')
        .trim();
    let t: String = line.chars().take(TITLE_CHARS).collect();
    let t = t.trim();
    (!t.is_empty()).then(|| t.to_owned())
}

/// Name a thread from its first messages with the org's default model (T3
/// Code's regenerate title), as a rename by the caller.
#[utoipa::path(
    post,
    path = "/v1/threads/{id}/regenerate-title",
    tag = "threads",
    operation_id = "regenerate_thread_title",
    extensions(
        ("x-roles" = json!(["project:editor"])),
        ("x-resource" = json!({ "kind": "thread", "path": "id" })),
    ),
    params(("id" = Uuid, Path)),
    responses(
        (status = 200, body = ThreadDetail),
        (status = 404, description = "No such thread, or no inference account to ask", body = Problem),
        (status = 409, description = "Archived", body = Problem),
        (status = 422, description = "No messages to name it from", body = Problem),
        (status = 502, description = "The model call failed, or answered nothing usable", body = Problem),
        (status = 503, body = Problem),
    )
)]
async fn regenerate_thread_title(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Path(id): Path<Uuid>,
) -> Result<Json<ThreadDetail>, ApiError> {
    let (t, user) = thread_for(&state, &principal, id).await?;
    let db = db(&state)?;
    let archived = || ApiError::new(StatusCode::CONFLICT, "the thread is archived");
    if t.archived_at.is_some() {
        return Err(archived());
    }
    let mut transcript = String::new();
    for record in db_threads::first_messages(db, id, TITLE_MESSAGES).await? {
        let Some((role, text)) = spoken(&record) else {
            continue;
        };
        let text = text.trim();
        if text.is_empty() {
            continue;
        }
        let who = match role {
            SpeakerRole::User => "User",
            SpeakerRole::Assistant => "Assistant",
        };
        let text: String = text.chars().take(TITLE_MESSAGE_CHARS).collect();
        transcript.push_str(&format!("{who}: {text}\n\n"));
    }
    if transcript.is_empty() {
        return Err(unprocessable(
            "the thread has no messages to make a title from",
        ));
    }
    let inf = state.inference.as_ref().ok_or_else(|| {
        ApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "inference isn't enabled on this cluster",
        )
    })?;
    let org = anastro_db::orgs::get_project(db, t.project_id)
        .await?
        .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "no such project"))?
        .org_id;
    let on = super::inference::OnBehalf {
        org,
        user,
        project: Some(t.project_id),
        thread: Some(id),
    };
    let prompt = format!("Write a title for this conversation.\n\n{transcript}");
    let answer = super::inference::complete(inf, db, on, TITLE_PROMPT, &prompt).await?;
    let new = title_from(&answer).ok_or_else(|| {
        ApiError::new(
            StatusCode::BAD_GATEWAY,
            "the model answered without a title",
        )
    })?;
    if !db_threads::rename(db, id, &new, user).await? {
        return Err(archived());
    }
    let t = db_threads::get(db, id).await?.expect("still there");
    let live = match &state.agents {
        Some(a) => a.client.thread_state(&id).await.ok(),
        None => None,
    };
    Ok(Json(detail(&t, live)))
}

/// Change your own state of a thread (§14.13): pin it, settle it, snooze it,
/// mark it seen or unread. Anyone who may see the thread keeps their own;
/// no one else's changes.
#[utoipa::path(
    patch,
    path = "/v1/threads/{id}/state",
    tag = "threads",
    operation_id = "update_thread_state",
    extensions(
        ("x-roles" = json!(["project:viewer"])),
        ("x-resource" = json!({ "kind": "thread", "path": "id" })),
    ),
    params(("id" = Uuid, Path)),
    request_body = UpdateThreadState,
    responses((status = 200, body = Thread), (status = 404, body = Problem))
)]
async fn update_thread_state(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Path(id): Path<Uuid>,
    Json(req): Json<UpdateThreadState>,
) -> Result<Json<Thread>, ApiError> {
    let (_, user) = thread_for(&state, &principal, id).await?;
    let db = db(&state)?;
    let mine = db_threads::set_user_state(
        db,
        user,
        id,
        &db_threads::StateChange {
            pinned: req.pinned,
            pin_order: req.pin_order,
            active_order: req.active_order,
            settled: req.settled,
            snoozed_until: req.snoozed_until,
            auto_settle: req.auto_settle,
            seen: req.seen,
        },
    )
    .await?;
    // Read after the change, so a settle compares with the activity it saw.
    let t = db_threads::get(db, id).await?.expect("still there");
    Ok(Json(with_state(thread(&t, None), &mine)))
}

/// Archive a thread: its work stops and its tokens are revoked (§14.2).
#[utoipa::path(
    post,
    path = "/v1/threads/{id}/archive",
    tag = "threads",
    operation_id = "archive_thread",
    extensions(
        ("x-roles" = json!(["project:editor"])),
        ("x-resource" = json!({ "kind": "thread", "path": "id" })),
    ),
    params(("id" = Uuid, Path)),
    responses((status = 200, body = ThreadDetail), (status = 404, body = Problem), (status = 409, description = "An assistant's chat", body = Problem))
)]
async fn archive_thread(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Path(id): Path<Uuid>,
) -> Result<Json<ThreadDetail>, ApiError> {
    let (t, user) = thread_for(&state, &principal, id).await?;
    refuse(&t, "archive")?;
    let live = archive_as(&state, id, user).await?;
    let t = db_threads::get(db(&state)?, id)
        .await?
        .expect("archived, not deleted");
    Ok(Json(detail(&t, Some(live))))
}

/// Archive a thread as `user`: its work stops and its tokens are revoked.
pub(super) async fn archive_as(
    state: &AppState,
    id: Uuid,
    user: Uuid,
) -> Result<agents::ThreadState, ApiError> {
    let db = db(state)?;
    anastro_db::limit_recovery::cancel(db, id).await?;
    db_threads::archive(db, id, user).await?;
    sidecar(state)?
        .client
        .archive(&id)
        .await
        .map_err(from_agents)
}

/// Archive the threads everyone has had settled `[threads]
/// archive_after_settled` (§14.13), as `archive_thread` would.
pub async fn archive_settled(state: &AppState, after: std::time::Duration) -> Result<(), ApiError> {
    let db = db(state)?;
    for _ in 0..32 {
        let Some(id) = db_threads::archive_settled(db, after).await? else {
            break;
        };
        anastro_db::limit_recovery::cancel(db, id).await?;
        tracing::info!(thread = %id, "archived a settled thread");
        // Only idle and failed threads are due, so there's no work to stop;
        // the sidecar still has to refuse new messages.
        if let Err(e) = sidecar(state)?.client.archive(&id).await {
            tracing::warn!(thread = %id, error = %e, "telling the sidecar a settled thread is archived");
        }
    }
    Ok(())
}

pub fn spawn_archive_settled(state: AppState) {
    let Some(after) = state.archive_after_settled else {
        return;
    };
    if state.db.is_none() || state.agents.is_none() {
        return;
    }
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(std::time::Duration::from_secs(5 * 60));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tick.tick().await;
            if let Err(e) = archive_settled(&state, after).await {
                tracing::warn!(error = %e, "archiving settled threads");
            }
        }
    });
}

/// Take a thread out of the archive (§14.2): it's idle, and its next message
/// starts work again.
#[utoipa::path(
    post,
    path = "/v1/threads/{id}/unarchive",
    tag = "threads",
    operation_id = "unarchive_thread",
    extensions(
        ("x-roles" = json!(["project:editor"])),
        ("x-resource" = json!({ "kind": "thread", "path": "id" })),
    ),
    params(("id" = Uuid, Path)),
    responses(
        (status = 200, body = ThreadDetail),
        (status = 404, body = Problem),
        (status = 409, description = "Not archived", body = Problem),
        (status = 503, body = Problem),
    )
)]
async fn unarchive_thread(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Path(id): Path<Uuid>,
) -> Result<Json<ThreadDetail>, ApiError> {
    let (t, user) = thread_for(&state, &principal, id).await?;
    if t.archived_at.is_none() {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "the thread isn't archived",
        ));
    }
    let db = db(&state)?;
    // The sidecar first: until it's idle there, the thread stays archived here.
    let live = sidecar(&state)?
        .client
        .unarchive(&id)
        .await
        .map_err(from_agents)?;
    db_threads::unarchive(db, id, user).await?;
    let t = db_threads::get(db, id).await?.expect("still there");
    Ok(Json(detail(&t, Some(live))))
}

#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
struct DeleteQuery {
    /// Destroy the machines attached to it rather than detach them.
    #[serde(default)]
    destroy_machines: bool,
}

/// Delete a thread (§14.12): its work stops and its tokens are revoked; the
/// machines attached to it are detached and keep running, or with
/// `destroy_machines` destroyed; it leaves every list, its log and
/// checkpoint links go, and threads forked from it go on as they were.
#[utoipa::path(
    delete,
    path = "/v1/threads/{id}",
    tag = "threads",
    operation_id = "delete_thread",
    extensions(
        ("x-roles" = json!(["project:editor"])),
        ("x-resource" = json!({ "kind": "thread", "path": "id" })),
    ),
    params(("id" = Uuid, Path), DeleteQuery),
    responses(
        (status = 200, body = DeletedThread),
        (status = 404, body = Problem),
        (status = 409, description = "A machine requires workstation recovery", body = Problem),
        (status = 503, body = Problem),
    )
)]
async fn delete_thread(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Path(id): Path<Uuid>,
    Query(q): Query<DeleteQuery>,
) -> Result<Json<DeletedThread>, ApiError> {
    let (t, user) = thread_for(&state, &principal, id).await?;
    refuse(&t, "delete")?;
    let mut deleted = DeletedThread {
        id,
        detached: Vec::new(),
        destroyed: Vec::new(),
        side_chats: Vec::new(),
    };
    // Its side chats live inside it, so they go with it (§14.14).
    for side in db_threads::side_chats(db(&state)?, id).await? {
        remove(
            &state,
            &principal,
            &side,
            user,
            q.destroy_machines,
            &mut deleted,
        )
        .await?;
        deleted.side_chats.push(side.id);
    }
    remove(
        &state,
        &principal,
        &t,
        user,
        q.destroy_machines,
        &mut deleted,
    )
    .await?;
    Ok(Json(deleted))
}

/// Stop work before touching machines. Keep the sidecar log until machine
/// transitions succeed, so a reserved workstation cannot cause a partial deletion.
async fn remove(
    state: &AppState,
    principal: &Principal,
    t: &db_threads::Thread,
    user: Uuid,
    destroy_machines: bool,
    out: &mut DeletedThread,
) -> Result<(), ApiError> {
    let db = db(state)?;
    let actor = principal.subject();
    match sidecar(state)?.client.abort(&t.id).await {
        Ok(_) | Err(agents::Error::Status { status: 404, .. }) => {}
        Err(e) => return Err(from_agents(e)),
    }
    let attached = db_machines::list(
        db,
        &db_machines::Filter {
            projects: vec![t.project_id],
            thread: Some(t.id),
            ..Default::default()
        },
    )
    .await?;
    for m in attached.iter().filter(|m| m.desired_state != "destroyed") {
        if destroy_machines {
            if m.desired_state == "running" {
                machines::final_checkpoint(state, m, None).await;
            }
            if let db_machines::Transition::Conflict(why) =
                db_machines::request(db, m.id, db_machines::Request::Destroy, &actor).await?
            {
                return Err(ApiError::new(StatusCode::CONFLICT, why));
            }
            out.destroyed.push(m.id);
        } else {
            db_machines::detach(db, m.id, &actor).await?;
            out.detached.push(m.id);
        }
    }
    sidecar(state)?
        .client
        .delete_thread(&t.id)
        .await
        .map_err(from_agents)?;
    db_threads::delete(db, t.id, user).await?;
    Ok(())
}

/// Send a message. It starts work if the thread is idle, and otherwise
/// waits in the thread's `queued` until the current work finishes.
#[utoipa::path(
    post,
    path = "/v1/threads/{id}/messages",
    tag = "threads",
    operation_id = "send_message",
    extensions(
        ("x-mcp" = json!(true)),
        ("x-roles" = json!(["project:editor"])),
        ("x-resource" = json!({ "kind": "thread", "path": "id" })),
    ),
    params(("id" = Uuid, Path)),
    request_body = SendMessage,
    responses(
        (status = 200, body = Submitted),
        (status = 404, body = Problem),
        (status = 409, body = Problem),
        (status = 413, description = "An attachment, or all of them, too large", body = Problem),
        (status = 422, description = "Too many attachments, or one of a type the model can't take", body = Problem),
    )
)]
async fn send_message(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Path(id): Path<Uuid>,
    Json(req): Json<SendMessage>,
) -> Result<Json<Submitted>, ApiError> {
    let (t, user) = thread_for(&state, &principal, id).await?;
    refuse(&t, "message")?;
    let mut message = Message {
        text: req.message,
        attachments: attachments(req.attachments)?,
        model: model_name(req.model)?,
        effort: req.effort,
        fast: req.fast,
        compact: req.compact,
        request_id: req.request_id,
        sent_by: format!("user:{user}"),
    };
    if t.kind == "assistant_home" {
        super::assistant::home_message(&state, id, &mut message).await?;
    }
    submit(&state, id, message, SteerMode::Queue).await
}

/// Steer the running work (§14.6): after the current tool round, interrupting it, or queued.
#[utoipa::path(
    post,
    path = "/v1/threads/{id}/steer",
    tag = "threads",
    operation_id = "steer_thread",
    extensions(
        ("x-mcp" = json!(true)),
        ("x-roles" = json!(["project:editor"])),
        ("x-resource" = json!({ "kind": "thread", "path": "id" })),
    ),
    params(("id" = Uuid, Path)),
    request_body = Steer,
    responses(
        (status = 200, body = Submitted),
        (status = 404, body = Problem),
        (status = 409, body = Problem),
        (status = 413, description = "An attachment, or all of them, too large", body = Problem),
        (status = 422, description = "Too many attachments, or one of a type the model can't take", body = Problem),
    )
)]
async fn steer_thread(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Path(id): Path<Uuid>,
    Json(req): Json<Steer>,
) -> Result<Json<Submitted>, ApiError> {
    let (t, user) = thread_for(&state, &principal, id).await?;
    refuse(&t, "message")?;
    let mut message = Message {
        text: req.message,
        attachments: attachments(req.attachments)?,
        model: model_name(req.model)?,
        effort: req.effort,
        fast: req.fast,
        compact: false,
        request_id: req.request_id,
        sent_by: format!("user:{user}"),
    };
    if t.kind == "assistant_home" {
        super::assistant::home_message(&state, id, &mut message).await?;
    }
    submit(&state, id, message, req.mode).await
}

/// The model a thread switches to (or, without one, the org's default it
/// takes), and where its calls go for the model it switches to or has.
async fn settings(
    state: &AppState,
    id: Uuid,
    mut model: Option<String>,
) -> Result<(Option<String>, Option<Serving>), ApiError> {
    let mut serves = None;
    if state.inference.is_some()
        && let Some(t) = db_threads::get(db(state)?, id).await?
    {
        let current = model.clone().or(t.model);
        let pin = if t.kind.starts_with("assistant_") {
            super::assistant::pin_of_thread(db(state)?, id).await?
        } else {
            None
        };
        serves = serving(state, t.project_id, current.as_deref(), pin).await;
        if pin.is_some() && serves.is_none() {
            return Err(unpinned(current.as_deref()));
        }
        if current.is_none() {
            model = serves.as_ref().map(|s| s.model.clone());
        }
    }
    Ok((model, serves))
}

/// An assistant's thread whose pinned account doesn't serve its model; it
/// never moves to another account on its own (§6.8).
fn unpinned(model: Option<&str>) -> ApiError {
    ApiError::new(
        StatusCode::CONFLICT,
        format!(
            "the inference account your assistant is pinned to doesn't serve {}: pick another account or model in its settings",
            model.unwrap_or("a model")
        ),
    )
}

/// A message as checked for the sidecar.
pub(super) struct Message {
    pub text: String,
    pub attachments: Option<Vec<agents::Attachment>>,
    pub model: Option<String>,
    pub effort: Option<Effort>,
    pub fast: Option<bool>,
    pub compact: bool,
    pub request_id: Option<String>,
    /// A steer declines the pending approvals in this name.
    pub sent_by: String,
}

pub(super) async fn submit(
    state: &AppState,
    id: Uuid,
    message: Message,
    mode: SteerMode,
) -> Result<Json<Submitted>, ApiError> {
    submit_inner(state, id, message, mode, true).await
}

/// Board prompts already chose their destination; they must not trigger another move.
pub(super) async fn submit_board(
    state: &AppState,
    id: Uuid,
    message: Message,
    mode: SteerMode,
) -> Result<Json<Submitted>, ApiError> {
    submit_inner(state, id, message, mode, false).await
}

async fn submit_inner(
    state: &AppState,
    id: Uuid,
    mut message: Message,
    mode: SteerMode,
    events: bool,
) -> Result<Json<Submitted>, ApiError> {
    if events && matches!(mode, SteerMode::Queue) {
        super::boards::before_message(state, id, &mut message).await?;
    }
    let controls = if matches!(mode, SteerMode::Queue) {
        anastro_db::boards::workflow_controls(db(state)?, id).await?
    } else {
        vec![]
    };
    let mut workflow = serde_json::Map::new();
    for (_, _, control) in &controls {
        if let Some(fields) = control.as_object() {
            workflow.extend(fields.clone());
        }
    }
    if !controls.is_empty() {
        workflow.insert(
            "key".into(),
            serde_json::json!(
                controls
                    .iter()
                    .map(|(id, revision, _)| format!("{id}:{revision}"))
                    .collect::<Vec<_>>()
                    .join(",")
            ),
        );
        workflow.insert(
            "cards".into(),
            serde_json::json!(
                controls
                    .iter()
                    .map(|(id, revision, _)| serde_json::json!({"id":id,"revision":revision}))
                    .collect::<Vec<_>>()
            ),
        );
    }
    let workflow = if workflow.is_empty() {
        None
    } else {
        Some(
            serde_json::from_value(serde_json::Value::Object(workflow))
                .map_err(|e| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?,
        )
    };
    let (model, serves) = settings(state, id, message.model).await?;
    let handoff = needs_handoff(state, id, model.as_deref(), serves.as_ref()).await?;
    let recovery = anastro_db::limit_recovery::disarm(db(state)?, id).await?;
    let r = sidecar(state)?
        .client
        .submit(
            &id,
            &agents::Submit {
                // A queued selection may run after another queued model. Let
                // the sidecar apply the handoff at that message's boundary.
                handoff: (handoff || matches!(mode, SteerMode::Queue)).then_some(true),
                workflow,
                message: message.text,
                mode: match mode {
                    SteerMode::NextRound => agents::SubmitMode::NextRound,
                    SteerMode::Interrupt => agents::SubmitMode::Interrupt,
                    SteerMode::Queue => agents::SubmitMode::Queue,
                },
                request_id: message.request_id,
                context_window: context_window(model.as_deref()),
                dialect: serves.as_ref().map(|s| agents_dialect(s.dialect)),
                account: serves.map(|s| s.account),
                model: model.clone(),
                effort: message.effort.map(agents_effort),
                fast: message.fast,
                compact: message.compact.then_some(true),
                attachments: message.attachments,
                sent_by: Some(message.sent_by),
            },
        )
        .await
        .map_err(from_agents)?;
    // The sidecar has switched; the thread's record follows.
    anastro_db::limit_recovery::dismiss(db(state)?, id, recovery).await?;
    if let Some(model) = &model {
        db_threads::set_model(db(state)?, id, model).await?;
    }
    Ok(Json(Submitted {
        submission_id: r.submission_id,
    }))
}

/// Edit a queued message (§14.6) before it starts: its text, its
/// attachments, or its place in the queue.
#[utoipa::path(
    patch,
    path = "/v1/threads/{id}/queue/{queued}",
    tag = "threads",
    operation_id = "edit_queued",
    extensions(
        ("x-roles" = json!(["project:editor"])),
        ("x-resource" = json!({ "kind": "thread", "path": "id" })),
    ),
    params(("id" = Uuid, Path), ("queued" = i64, Path, description = "`queued[].id`")),
    request_body = EditQueued,
    responses(
        (status = 200, body = ThreadDetail),
        (status = 400, description = "`keep_attachments` names one it hasn't, or it would have too many", body = Problem),
        (status = 404, body = Problem),
        (status = 409, description = "It has started", body = Problem),
        (status = 413, description = "An attachment, or all of them, too large", body = Problem),
        (status = 422, description = "An attachment of a type the model can't take", body = Problem),
    )
)]
async fn edit_queued(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Path((id, queued)): Path<(Uuid, i64)>,
    Json(req): Json<EditQueued>,
) -> Result<Json<ThreadDetail>, ApiError> {
    let (t, ..) = thread_for(&state, &principal, id).await?;
    let s = sidecar(&state)?
        .client
        .edit_queued(
            &id,
            &queued,
            &agents::EditQueued {
                message: req.message,
                attachments: attachments(req.attachments)?,
                keep_attachments: req
                    .keep_attachments
                    .map(|k| k.into_iter().map(i64::from).collect()),
                position: req.position.map(i64::from),
            },
        )
        .await
        .map_err(from_agents)?;
    Ok(Json(detail(&t, Some(s))))
}

/// Withdraw a queued message (§14.6) before it starts.
#[utoipa::path(
    delete,
    path = "/v1/threads/{id}/queue/{queued}",
    tag = "threads",
    operation_id = "withdraw_queued",
    extensions(
        ("x-roles" = json!(["project:editor"])),
        ("x-resource" = json!({ "kind": "thread", "path": "id" })),
    ),
    params(("id" = Uuid, Path), ("queued" = i64, Path, description = "`queued[].id`")),
    responses(
        (status = 200, body = ThreadDetail),
        (status = 404, body = Problem),
        (status = 409, description = "It has started", body = Problem),
    )
)]
async fn withdraw_queued(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Path((id, queued)): Path<(Uuid, i64)>,
) -> Result<Json<ThreadDetail>, ApiError> {
    let (t, ..) = thread_for(&state, &principal, id).await?;
    let s = sidecar(&state)?
        .client
        .withdraw(&id, &queued)
        .await
        .map_err(from_agents)?;
    Ok(Json(detail(&t, Some(s))))
}

/// Send a queued message now, as a steer (`next_round`, §14.6), rather than
/// after the current work.
#[utoipa::path(
    post,
    path = "/v1/threads/{id}/queue/{queued}/steer",
    tag = "threads",
    operation_id = "steer_queued",
    extensions(
        ("x-roles" = json!(["project:editor"])),
        ("x-resource" = json!({ "kind": "thread", "path": "id" })),
    ),
    params(("id" = Uuid, Path), ("queued" = i64, Path, description = "`queued[].id`")),
    responses(
        (status = 200, body = Submitted),
        (status = 404, body = Problem),
        (status = 409, description = "It has started", body = Problem),
    )
)]
async fn steer_queued(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Path((id, queued)): Path<(Uuid, i64)>,
) -> Result<Json<Submitted>, ApiError> {
    thread_for(&state, &principal, id).await?;
    let r = sidecar(&state)?
        .client
        .steer_queued(&id, &queued)
        .await
        .map_err(from_agents)?;
    Ok(Json(Submitted {
        submission_id: r.submission_id,
    }))
}

/// Decide on a pending approval (§14.6). A person with at least `editor` on
/// the project decides, never a thread (§18.6); `remember` adds a project
/// "always allow" rule for the command, or for an MCP tool (§19.9), which
/// takes `owner`.
#[utoipa::path(
    post,
    path = "/v1/threads/{id}/approvals/{approval}",
    tag = "threads",
    operation_id = "decide_approval",
    extensions(
        ("x-roles" = json!(["project:editor"])),
        ("x-resource" = json!({ "kind": "thread", "path": "id" })),
    ),
    params(("id" = Uuid, Path), ("approval" = String, Path)),
    request_body = DecideApproval,
    responses(
        (status = 200, body = Approval),
        (status = 400, description = "`remember` applies to bash commands and MCP tools", body = Problem),
        (status = 403, body = Problem),
        (status = 404, body = Problem),
        (status = 409, description = "Already decided, or no longer waiting", body = Problem),
    )
)]
async fn decide_approval(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Extension(access): Extension<Access>,
    Path((id, approval_id)): Path<(Uuid, String)>,
    Json(req): Json<DecideApproval>,
) -> Result<Json<Approval>, ApiError> {
    let (t, user) = thread_for(&state, &principal, id).await?;
    let sidecar = sidecar(&state)?;
    // The assistant's threads go by its own rules (docs/assistant.md §6.3):
    // "always allow" sets the tool to act, and an approved escalation
    // overrules its reviewer.
    if t.kind != "thread" {
        let tool = sidecar
            .client
            .thread_state(&id)
            .await
            .ok()
            .and_then(|live| {
                live.pending_approvals
                    .into_iter()
                    .find(|a| a.id == approval_id)
                    .map(|a| a.tool)
            });
        super::assistant_gate::decided(
            &state,
            id,
            tool.as_deref(),
            matches!(req.decision, Decision::Approve),
            req.remember,
        )
        .await?;
    }
    if req.remember && t.kind == "thread" {
        if !access.has("project:owner") {
            return Err(ApiError::new(
                StatusCode::FORBIDDEN,
                "allow rules are project settings: needs owner",
            ));
        }
        let live = sidecar
            .client
            .thread_state(&id)
            .await
            .map_err(from_agents)?;
        let pending = live
            .pending_approvals
            .iter()
            .find(|a| a.id == approval_id)
            .ok_or_else(|| ApiError::new(StatusCode::CONFLICT, "that approval isn't pending"))?;
        let (tool, pattern, match_kind) = match (pending.tool.as_str(), pending.args.get("command"))
        {
            ("bash", Some(serde_json::Value::String(c))) => {
                ("bash", c.clone(), db_threads::AllowRuleMatch::Exact)
            }
            (tool, _) if tool.starts_with("mcp__") => {
                (tool, String::new(), db_threads::AllowRuleMatch::Tool)
            }
            _ => {
                return Err(ApiError::new(
                    StatusCode::BAD_REQUEST,
                    "remember applies to bash commands and MCP tools",
                ));
            }
        };
        db_threads::add_allow_rule(db(&state)?, t.project_id, tool, &pattern, match_kind, user)
            .await?;
    }
    let a = sidecar
        .client
        .decide(
            &id,
            &approval_id,
            &agents::Decision {
                decision: match req.decision {
                    Decision::Approve => agents::DecisionDecision::Approved,
                    Decision::Deny => agents::DecisionDecision::Denied,
                },
                decided_by: format!("user:{user}"),
            },
        )
        .await
        .map_err(from_agents)?;
    Ok(Json(approval(a)))
}

/// Answer the agent's pending question (§14.6): an answer per question, or
/// `dismiss` to answer it with `dismissed`. A person with at least `editor`
/// on the project answers, never a thread (§18.6); the agent goes on with
/// the answers.
#[utoipa::path(
    post,
    path = "/v1/threads/{id}/questions/{question}",
    tag = "threads",
    operation_id = "answer_question",
    extensions(
        ("x-roles" = json!(["project:editor"])),
        ("x-resource" = json!({ "kind": "thread", "path": "id" })),
    ),
    params(("id" = Uuid, Path), ("question" = String, Path)),
    request_body = AnswerQuestion,
    responses(
        (status = 200, body = Question),
        (status = 400, description = "An answer is missing, or a question that takes one has more", body = Problem),
        (status = 403, body = Problem),
        (status = 404, body = Problem),
        (status = 409, description = "Already answered or dismissed, or no longer waiting", body = Problem),
    )
)]
async fn answer_question(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Path((id, question_id)): Path<(Uuid, String)>,
    Json(req): Json<AnswerQuestion>,
) -> Result<Json<Question>, ApiError> {
    let (_, user) = thread_for(&state, &principal, id).await?;
    if !req.dismiss && req.answers.is_empty() {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "answers, or dismiss",
        ));
    }
    let q = sidecar(&state)?
        .client
        .answer(
            &id,
            &question_id,
            &agents::AnswerQuestion {
                answers: (!req.dismiss).then_some(req.answers),
                dismiss: req.dismiss.then_some(true),
                answered_by: format!("user:{user}"),
            },
        )
        .await
        .map_err(from_agents)?;
    Ok(Json(question(q)))
}

/// Roll the conversation back to an entry (§14.7), and its machines with it.
/// The entries after it stay a side branch, which `branch` rolls forward
/// onto. Each machine linked at the entry gets its files back from the
/// snapshot linked there: remounted on a new branch if it's still attached,
/// attached again if it's free, made anew if it went to another thread or
/// was destroyed. Machines attached since are detached and spun down.
#[utoipa::path(
    post,
    path = "/v1/threads/{id}/rollback",
    tag = "threads",
    operation_id = "rollback_thread",
    extensions(
        ("x-roles" = json!(["project:editor"])),
        ("x-resource" = json!({ "kind": "thread", "path": "id" })),
    ),
    params(("id" = Uuid, Path)),
    request_body = Rollback,
    responses((status = 200, body = RolledBack), (status = 400, body = Problem), (status = 404, body = Problem))
)]
async fn rollback_thread(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Path(id): Path<Uuid>,
    Json(req): Json<Rollback>,
) -> Result<Json<RolledBack>, ApiError> {
    let (t, ..) = thread_for(&state, &principal, id).await?;
    anastro_db::limit_recovery::cancel(db(&state)?, id).await?;
    let r = sidecar(&state)?
        .client
        .rollback(
            &id,
            &agents::Rollback {
                to_entry: req.to_entry,
                conversation_id: req.branch,
            },
        )
        .await
        .map_err(from_agents)?;
    let at = db_threads::machines_at(
        db(&state)?,
        id,
        r.session_id,
        r.conversation_id,
        req.to_entry,
    )
    .await?;
    let (machines, stopped) = restore_machines(&state, &t, &at, &principal.subject()).await?;
    let state = agents::ThreadState {
        thread_id: r.thread_id,
        session_id: r.session_id,
        conversation_id: r.conversation_id,
        status: match r.status {
            agents::RollbackStateStatus::Idle => agents::ThreadStateStatus::Idle,
            agents::RollbackStateStatus::Running => agents::ThreadStateStatus::Running,
            agents::RollbackStateStatus::Waiting => agents::ThreadStateStatus::Waiting,
            agents::RollbackStateStatus::Failed => agents::ThreadStateStatus::Failed,
            agents::RollbackStateStatus::Archived => agents::ThreadStateStatus::Archived,
        },
        run_failure: r.run_failure,
        pending_approvals: r.pending_approvals,
        pending_questions: r.pending_questions,
        branches: r.branches,
        queued: r.queued,
        todos: r.todos,
        clear_pending: r.clear_pending,
    };
    Ok(Json(RolledBack {
        thread: detail(&t, Some(state)),
        previous_conversation_id: r.previous_conversation_id,
        machines,
        stopped,
    }))
}

/// A new thread from this one's log up to an entry (§14.7), acting as you,
/// or up to its latest stable point without one. Each machine linked at the
/// entry is copied for it from the snapshot linked there, as a new, stopped
/// machine attached to it, which starts when the new thread uses it. This
/// thread and its machines are untouched. A side chat (§14.14) is listed
/// under this thread instead of the project's and deleted with it; with a
/// `message`, the new thread starts on it.
#[utoipa::path(
    post,
    path = "/v1/threads/{id}/fork",
    tag = "threads",
    operation_id = "fork_thread",
    extensions(
        ("x-roles" = json!(["project:editor"])),
        ("x-resource" = json!({ "kind": "thread", "path": "id" })),
    ),
    params(("id" = Uuid, Path)),
    request_body = Fork,
    responses(
        (status = 201, body = Forked),
        (status = 400, body = Problem),
        (status = 404, body = Problem),
        (status = 409, description = "A side chat of a side chat or an archived thread, or nothing to fork yet", body = Problem),
        (status = 422, body = Problem),
    )
)]
async fn fork_thread(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Path(id): Path<Uuid>,
    Json(req): Json<Fork>,
) -> Result<(StatusCode, Json<Forked>), ApiError> {
    let (source, user) = thread_for(&state, &principal, id).await?;
    let db = db(&state)?;
    if req.side_chat && source.side_of.is_some() {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "side chats can't start side chats",
        ));
    }
    if req.side_chat && source.archived_at.is_some() {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "the thread is archived",
        ));
    }
    let message = req.message.filter(|m| !m.trim().is_empty());
    let title = match req.title {
        Some(t) => title(&t)?.to_owned(),
        None if req.side_chat => side_chat_title(message.as_deref()),
        None => source.title.clone(),
    };
    let t = db_threads::create(
        db,
        NewThread {
            project_id: source.project_id,
            title: &title,
            user,
            access: &source.access,
            model: source.model.as_deref(),
            forked_from: Some((id, req.at_entry)),
            side_of: req.side_chat.then_some(id),
        },
    )
    .await?;
    let forked = sidecar(&state)?
        .client
        .fork(
            &id,
            &agents::Fork {
                at_entry: req.at_entry,
                thread_id: t.id,
                model: source.model.clone(),
            },
        )
        .await;
    let s = match forked {
        Ok(s) => s,
        Err(e) => {
            db_threads::forget(db, t.id).await?;
            return Err(from_agents(e));
        }
    };
    let at_entry = s.at_entry.or(req.at_entry).unwrap_or_default();
    if req.at_entry.is_none() {
        db_threads::set_forked_at(db, t.id, at_entry).await?;
    }
    let s = fork_state(s);
    let at = match source.conversation_id {
        Some(conversation) => {
            db_threads::machines_at(db, id, s.session_id, conversation, at_entry).await?
        }
        None => Vec::new(),
    };
    let actor = principal.subject();
    let mut machines = Vec::new();
    let mut copies = Vec::new();
    for a in &at {
        let done = async {
            let snapshot = snapshot_id(a)?;
            let m = db_machines::get(db, a.machine_id)
                .await?
                .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "the machine is gone"))?;
            let copy =
                machines::copy_machine(&state, &m, &snapshot, t.id, user, false, &actor).await?;
            Ok((MachineAction::Copied, copy.id))
        };
        let o = outcome(a, done.await);
        if let Some(copy) = o.current {
            copies.push((a.machine_id, copy));
        }
        machines.push(o);
    }
    if let (Some(conversation), false) = (source.conversation_id, copies.is_empty()) {
        db_threads::copy_links(
            db,
            id,
            s.session_id,
            conversation,
            at_entry,
            t.id,
            s.conversation_id,
            &copies,
        )
        .await?;
    }
    let t = db_threads::get(db, t.id).await?.unwrap_or(t);
    let mut detail = detail(&t, Some(s));
    if let Some(text) = message {
        let sent = submit(
            &state,
            t.id,
            Message {
                text,
                attachments: None,
                model: None,
                effort: None,
                fast: None,
                compact: false,
                request_id: Some(format!("fork:{}", t.id)),
                sent_by: format!("user:{user}"),
            },
            SteerMode::Queue,
        )
        .await;
        if let Err(e) = sent {
            // A side chat that didn't get its question is nobody's: it goes, with the copies made for it.
            if req.side_chat {
                let mut gone = DeletedThread {
                    id: t.id,
                    detached: Vec::new(),
                    destroyed: Vec::new(),
                    side_chats: Vec::new(),
                };
                remove(&state, &principal, &t, user, true, &mut gone).await?;
            }
            return Err(e);
        }
        if let Ok(now) = sidecar(&state)?.client.thread_state(&t.id).await {
            detail = self::detail(&t, Some(now));
        }
    }
    Ok((
        StatusCode::CREATED,
        Json(Forked {
            thread: detail,
            machines,
        }),
    ))
}

/// A side chat's title: its question's first line, or "Side chat".
fn side_chat_title(message: Option<&str>) -> String {
    let line = message
        .and_then(|m| m.lines().map(str::trim).find(|l| !l.is_empty()))
        .unwrap_or("");
    if line.is_empty() {
        return "Side chat".into();
    }
    let mut t: String = line.chars().take(80).collect();
    if line.chars().count() > 80 {
        t.push('…');
    }
    t
}

fn fork_state(r: agents::ForkState) -> agents::ThreadState {
    agents::ThreadState {
        thread_id: r.thread_id,
        session_id: r.session_id,
        conversation_id: r.conversation_id,
        status: match r.status {
            agents::ForkStateStatus::Idle => agents::ThreadStateStatus::Idle,
            agents::ForkStateStatus::Running => agents::ThreadStateStatus::Running,
            agents::ForkStateStatus::Waiting => agents::ThreadStateStatus::Waiting,
            agents::ForkStateStatus::Failed => agents::ThreadStateStatus::Failed,
            agents::ForkStateStatus::Archived => agents::ThreadStateStatus::Archived,
        },
        run_failure: r.run_failure,
        pending_approvals: r.pending_approvals,
        pending_questions: r.pending_questions,
        branches: r.branches,
        queued: r.queued,
        todos: r.todos,
        clear_pending: r.clear_pending,
    }
}

/// A thread's side chats (§14.14), newest first.
#[utoipa::path(
    get,
    path = "/v1/threads/{id}/side-chats",
    tag = "threads",
    operation_id = "list_side_chats",
    extensions(
        ("x-roles" = json!(["project:viewer"])),
        ("x-resource" = json!({ "kind": "thread", "path": "id" })),
    ),
    params(("id" = Uuid, Path)),
    responses((status = 200, body = Vec<Thread>), (status = 404, body = Problem))
)]
async fn side_chats(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Path(id): Path<Uuid>,
) -> Result<Json<Vec<Thread>>, ApiError> {
    thread_for(&state, &principal, id).await?;
    let list = db_threads::side_chats(db(&state)?, id).await?;
    Ok(Json(list.iter().map(|t| thread(t, None)).collect()))
}

/// `/clear` (§14.13): the thread's next message starts a new context. It
/// keeps its ID, title, settings and machines, and its log: the agent no
/// longer sees what came before. Only while it's idle; until the next
/// message, `/clear/undo` withdraws it.
#[utoipa::path(
    post,
    path = "/v1/threads/{id}/clear",
    tag = "threads",
    operation_id = "clear_thread",
    extensions(
        ("x-roles" = json!(["project:editor"])),
        ("x-resource" = json!({ "kind": "thread", "path": "id" })),
    ),
    params(("id" = Uuid, Path)),
    responses(
        (status = 200, body = ThreadDetail),
        (status = 404, body = Problem),
        (status = 409, description = "Working, archived, or with nothing to clear yet", body = Problem),
    )
)]
async fn clear_thread(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Path(id): Path<Uuid>,
) -> Result<Json<ThreadDetail>, ApiError> {
    let (t, ..) = thread_for(&state, &principal, id).await?;
    anastro_db::limit_recovery::cancel(db(&state)?, id).await?;
    let s = sidecar(&state)?
        .client
        .clear(&id)
        .await
        .map_err(from_agents)?;
    Ok(Json(detail(&t, Some(s))))
}

/// Withdraw a pending `/clear` (§14.13): the next message goes on in the
/// context the thread has. A conflict once a message has started the new one.
#[utoipa::path(
    post,
    path = "/v1/threads/{id}/clear/undo",
    tag = "threads",
    operation_id = "undo_clear",
    extensions(
        ("x-roles" = json!(["project:editor"])),
        ("x-resource" = json!({ "kind": "thread", "path": "id" })),
    ),
    params(("id" = Uuid, Path)),
    responses(
        (status = 200, body = ThreadDetail),
        (status = 404, body = Problem),
        (status = 409, description = "No clear is pending", body = Problem),
    )
)]
async fn undo_clear(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Path(id): Path<Uuid>,
) -> Result<Json<ThreadDetail>, ApiError> {
    let (t, ..) = thread_for(&state, &principal, id).await?;
    let s = sidecar(&state)?
        .client
        .undo_clear(&id)
        .await
        .map_err(from_agents)?;
    Ok(Json(detail(&t, Some(s))))
}

/// Stop the thread's current work and withdraw what was queued.
#[utoipa::path(
    post,
    path = "/v1/threads/{id}/abort",
    tag = "threads",
    operation_id = "abort_thread",
    extensions(
        ("x-roles" = json!(["project:editor"])),
        ("x-resource" = json!({ "kind": "thread", "path": "id" })),
    ),
    params(("id" = Uuid, Path)),
    responses((status = 200, body = ThreadDetail), (status = 404, body = Problem))
)]
async fn abort_thread(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Path(id): Path<Uuid>,
) -> Result<Json<ThreadDetail>, ApiError> {
    let (t, ..) = thread_for(&state, &principal, id).await?;
    anastro_db::limit_recovery::cancel(db(&state)?, id).await?;
    // Stopping an agent never moves its card on (docs/boards.md §3).
    anastro_db::boards::clear_thread_steps(db(&state)?, id).await?;
    let s = sidecar(&state)?
        .client
        .abort(&id)
        .await
        .map_err(from_agents)?;
    Ok(Json(detail(&t, Some(s))))
}

/// Compact the thread's context (§14.6): the older entries are summarized
/// while the thread goes on, and the summary takes their place at once when
/// it's idle, else at the next turn boundary. The log keeps them.
#[utoipa::path(
    post,
    path = "/v1/threads/{id}/compact",
    tag = "threads",
    operation_id = "compact_thread",
    extensions(
        ("x-roles" = json!(["project:editor"])),
        ("x-resource" = json!({ "kind": "thread", "path": "id" })),
    ),
    params(("id" = Uuid, Path)),
    request_body = CompactThread,
    responses(
        (status = 200, body = ThreadDetail),
        (status = 404, body = Problem),
        (status = 409, description = "The thread is archived", body = Problem),
    )
)]
async fn compact_thread(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Path(id): Path<Uuid>,
    Json(req): Json<CompactThread>,
) -> Result<Json<ThreadDetail>, ApiError> {
    let (t, ..) = thread_for(&state, &principal, id).await?;
    let s = sidecar(&state)?
        .client
        .compact(
            &id,
            &agents::Compact {
                instructions: req.instructions,
            },
        )
        .await
        .map_err(from_agents)?;
    Ok(Json(detail(&t, Some(s))))
}

/// Continue a run that ended without an answer (a model error, a crash, a turn limit).
#[utoipa::path(
    post,
    path = "/v1/threads/{id}/retry",
    tag = "threads",
    operation_id = "retry_thread",
    extensions(
        ("x-roles" = json!(["project:editor"])),
        ("x-resource" = json!({ "kind": "thread", "path": "id" })),
    ),
    params(("id" = Uuid, Path)),
    responses((status = 200, body = Submitted), (status = 404, body = Problem), (status = 409, description = "The thread is busy", body = Problem))
)]
async fn retry_thread(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Path(id): Path<Uuid>,
) -> Result<Json<Submitted>, ApiError> {
    let (t, _) = thread_for(&state, &principal, id).await?;
    refuse(&t, "retry")?;
    // With what a message would configure it with: a thread that failed for
    // its account or dialect takes the current ones.
    let (model, serves) = settings(&state, id, None).await?;
    let handoff = needs_handoff(&state, id, model.as_deref(), serves.as_ref()).await?;
    let recovery = anastro_db::limit_recovery::disarm(db(&state)?, id).await?;
    let r = sidecar(&state)?
        .client
        .retry(
            &id,
            &agents::Retry {
                handoff: handoff.then_some(true),
                request_id: None,
                expected_entry: None,
                expected_conversation: None,
                context_window: context_window(model.as_deref()),
                dialect: serves.as_ref().map(|s| agents_dialect(s.dialect)),
                account: serves.map(|s| s.account),
                model: model.clone(),
            },
        )
        .await
        .map_err(from_agents)?;
    anastro_db::limit_recovery::dismiss(db(&state)?, id, recovery).await?;
    if let Some(model) = &model {
        db_threads::set_model(db(&state)?, id, model).await?;
    }
    Ok(Json(Submitted {
        submission_id: r.submission_id,
    }))
}

/// Take the thread over: from now on it, and its machines, act as you (§18.6).
#[utoipa::path(
    post,
    path = "/v1/threads/{id}/takeover",
    tag = "threads",
    operation_id = "take_over_thread",
    extensions(
        ("x-roles" = json!(["project:editor"])),
        ("x-resource" = json!({ "kind": "thread", "path": "id" })),
    ),
    params(("id" = Uuid, Path)),
    responses((status = 200, body = Thread), (status = 404, body = Problem), (status = 409, description = "Archived", body = Problem))
)]
async fn take_over_thread(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Path(id): Path<Uuid>,
) -> Result<Json<Thread>, ApiError> {
    let (_, user) = thread_for(&state, &principal, id).await?;
    let db = db(&state)?;
    if !db_threads::take_over(db, id, user).await? {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "the thread is archived",
        ));
    }
    let t = db_threads::get(db, id).await?.expect("still there");
    Ok(Json(thread(&t, None)))
}

#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
struct EntriesQuery {
    /// Entries before this one, newest first.
    before: Option<i64>,
    /// Entries after this one, oldest first.
    after: Option<i64>,
    /// Default 50, at most 500.
    limit: Option<i64>,
    /// A side branch (`branches[].conversation_id`) instead of the current one.
    branch: Option<i64>,
}

/// A page of the thread's log, including side branches by `branch` (§15.5).
#[utoipa::path(
    get,
    path = "/v1/threads/{id}/entries",
    tag = "threads",
    operation_id = "thread_entries",
    extensions(
        ("x-mcp" = json!(true)),
        ("x-roles" = json!(["project:viewer"])),
        ("x-resource" = json!({ "kind": "thread", "path": "id" })),
    ),
    params(("id" = Uuid, Path), EntriesQuery),
    responses((status = 200, body = ThreadEntries), (status = 404, body = Problem))
)]
async fn thread_entries(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Path(id): Path<Uuid>,
    Query(q): Query<EntriesQuery>,
) -> Result<Json<ThreadEntries>, ApiError> {
    thread_for(&state, &principal, id).await?;
    let page = sidecar(&state)?
        .client
        .entries(
            &id,
            q.before,
            q.after,
            Some(q.limit.unwrap_or(50).clamp(1, 500)),
            q.branch,
        )
        .await
        .map_err(from_agents)?;
    Ok(Json(ThreadEntries {
        entries: page
            .entries
            .into_iter()
            .map(|e| ThreadEntry {
                conversation_id: e.conversation_id,
                entry: serde_json::Value::Object(e.entry),
            })
            .collect(),
        next_before: page.next_before,
        next_after: page.next_after,
    }))
}

#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
struct EventsQuery {
    /// Send the log's entries after this one first.
    after: Option<i64>,
}

/// The thread's events as Server-Sent Events: `entry` (a new log entry:
/// `{conversation_id, entry}`), `live` (streaming model output and running
/// tool output), `queue` (the queued messages changed: `{conversation_id,
/// queued}`) and `status` (the `AgentsThreadState` the sidecar reports).
#[utoipa::path(
    get,
    path = "/v1/threads/{id}/events",
    tag = "threads",
    operation_id = "thread_events",
    extensions(
        ("x-roles" = json!(["project:viewer"])),
        ("x-resource" = json!({ "kind": "thread", "path": "id" })),
    ),
    params(("id" = Uuid, Path), EventsQuery),
    responses(
        (status = 200, content_type = "text/event-stream", body = String),
        (status = 404, body = Problem),
    )
)]
async fn thread_events(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Extension(resource): Extension<Resource>,
    Path(id): Path<Uuid>,
    Query(q): Query<EventsQuery>,
) -> Result<Response, ApiError> {
    thread_for(&state, &principal, id).await?;
    let upstream = sidecar(&state)?
        .client
        .events(&id, q.after)
        .await
        .map_err(from_agents)?;
    let authorization = LiveAuthorization::new(&state, &principal, resource);
    let stream = upstream.bytes_stream().take_until(async move {
        authorization.cancelled("project:viewer").await;
    });
    Ok(Response::builder()
        .header(header::CONTENT_TYPE, "text/event-stream")
        .header(header::CACHE_CONTROL, "no-cache")
        .body(Body::from_stream(stream))
        .expect("valid response"))
}

/// A thread token (§17.4) for the agents sidecar, which calls the cluster API
/// and the inference gateway with it while it drives the thread. Only the
/// sidecar's socket reaches this.
#[utoipa::path(
    post,
    path = "/v1/threads/{id}/token",
    tag = "threads",
    operation_id = "mint_thread_token",
    extensions(("x-roles" = json!(["agents"]))),
    params(("id" = Uuid, Path)),
    responses((status = 200, body = ThreadToken), (status = 404, description = "No such thread, or archived", body = Problem))
)]
async fn mint_thread_token(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
) -> Result<Json<ThreadToken>, ApiError> {
    let (token, expires_at) = db_threads::mint_token(db(&state)?, id)
        .await?
        .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "no such thread"))?;
    Ok(Json(ThreadToken { token, expires_at }))
}

/// apid owns the trigger; the sidecar only performs the requested reset.
async fn needs_handoff(
    state: &AppState,
    id: Uuid,
    model: Option<&str>,
    serves: Option<&Serving>,
) -> Result<bool, ApiError> {
    let mut conn = db(state)?.read().await?;
    let current: Option<(Option<String>, Option<String>, Option<Uuid>)> =
        sqlx::query_as("select model, dialect, account from pi.threads where thread_id = $1")
            .bind(id)
            .fetch_optional(&mut *conn)
            .await?;
    let Some((old_model, old_dialect, old_account)) = current else {
        return Ok(false);
    };
    Ok(serves.map_or_else(
        || model.is_some_and(|m| old_model.as_deref() != Some(m)),
        |s| {
            old_dialect.as_deref().unwrap_or("chat_completions")
                != match s.dialect {
                    Dialect::Responses => "responses",
                    Dialect::ChatCompletions => "chat_completions",
                    Dialect::Messages => "messages",
                }
                || old_account != Some(s.account)
        },
    ))
}

pub(super) async fn resume_limit(
    state: &AppState,
    id: Uuid,
    recovery: Uuid,
    conversation: i64,
    entry: i64,
) -> Result<(), ApiError> {
    let (model, serves) = settings(state, id, None).await?;
    let handoff = needs_handoff(state, id, model.as_deref(), serves.as_ref()).await?;
    sidecar(state)?
        .client
        .retry(
            &id,
            &agents::Retry {
                model: model.clone(),
                context_window: context_window(model.as_deref()),
                dialect: serves.as_ref().map(|s| agents_dialect(s.dialect)),
                account: serves.map(|s| s.account),
                handoff: handoff.then_some(true),
                request_id: Some(format!("limit-resume:{recovery}")),
                expected_entry: Some(entry),
                expected_conversation: Some(conversation),
            },
        )
        .await
        .map_err(from_agents)?;
    Ok(())
}
