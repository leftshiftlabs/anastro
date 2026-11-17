//! The assistant (docs/assistant.md): a per-person, per-org agent that wakes
//! on events and timers, remembers, and tells its person what matters.

use serde::{Deserialize, Serialize};
use time::OffsetDateTime;
use utoipa::{IntoParams, ToSchema};
use uuid::Uuid;

use crate::threads::ThreadStatus;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum AssistantStatus {
    /// Asleep: nothing to do.
    Idle,
    /// A run is at work.
    Working,
    /// Its person paused it.
    Paused,
    /// It used its daily budget: background runs wait for tomorrow (§6.7).
    OverBudget,
    /// Its model is no longer served: background runs wait for another (§6.8).
    ModelUnavailable,
}

/// What an action class's calls do (§6.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum Rule {
    /// Go ahead.
    Act,
    /// Go ahead once the reviewer model approves.
    Review,
    /// Ask the person first.
    Ask,
}

/// The classes of what the assistant's tools do (§6.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ActionClass {
    Read,
    #[serde(rename = "self")]
    Own,
    Delegate,
    Outward,
    Destructive,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct Assistant {
    pub id: Uuid,
    pub org: Uuid,
    pub user: Uuid,
    pub status: AssistantStatus,
    /// An IANA name, such as `Europe/Berlin`: timers and hours are in it.
    pub timezone: String,
    /// The projects it reads and acts in; its home thread's first.
    pub projects: Vec<Uuid>,
    /// The home thread's model; the project's default when unset.
    pub model: Option<String>,
    /// Background runs' model; `model` when unset.
    pub run_model: Option<String>,
    /// How long a thread waits on you before it tells you, in seconds.
    pub nudge_after_secs: i64,
    /// How long it waits for related events to arrive together, in seconds.
    pub batch_window_secs: i64,
    #[serde(with = "time::serde::rfc3339::option")]
    pub paused_until: Option<OffsetDateTime>,
    /// The conversation with it.
    pub home_thread: Option<Uuid>,
    /// The run at work, if any.
    pub active_run: Option<Uuid>,
    pub effort: Option<String>,
    pub fast: bool,
    pub run_effort: Option<String>,
    pub run_fast: bool,
    /// Auto-review's model; the org's default when unset.
    pub review_model: Option<String>,
    /// The inference account its chat, runs and reviews use, when several of
    /// the org's serve their models; the org's choice when unset.
    pub account: Option<Uuid>,
    /// `HH:MM-HH:MM` in its timezone: when connector check-ins run.
    pub working_hours: String,
    /// `weekdays` or `daily`.
    pub working_days: String,
    /// `HH:MM-HH:MM`: timers and notices wait them out, but for `high` ones.
    pub quiet_hours: Option<String>,
    /// Whether `high` notices break quiet hours.
    pub quiet_high: bool,
    /// Model tokens a day across its chat and runs.
    pub daily_budget: i64,
    /// Of which used today, in its timezone.
    pub used_today: i64,
    /// Your rules by class, over the defaults; and by tool, over those.
    pub class_rules: std::collections::BTreeMap<String, Rule>,
    pub tool_rules: std::collections::BTreeMap<String, Rule>,
    /// Notices you haven't read.
    pub unread: i64,
    /// Of those, the ones that need you: approvals, questions and `high` ones.
    pub urgent: i64,
    /// When its next timer fires, if one is on.
    #[serde(with = "time::serde::rfc3339::option")]
    pub next_timer_at: Option<OffsetDateTime>,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
}

#[derive(Debug, Clone, Default, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct OrgQuery {
    /// Your assistant in this org; a thread token's own assistant without it.
    pub org: Option<Uuid>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, ToSchema)]
pub struct EnableAssistant {
    pub timezone: Option<String>,
    pub model: Option<String>,
    /// Weekday morning brief at this local time (`HH:MM`); none without it.
    pub morning_brief: Option<String>,
}

/// What `PATCH /v1/assistant` changes; what's left out stays as it is.
#[derive(Debug, Clone, Default, Serialize, Deserialize, ToSchema)]
pub struct UpdateAssistant {
    pub timezone: Option<String>,
    /// The whole list; your one-off project stays in it.
    pub projects: Option<Vec<Uuid>>,
    /// Empty to clear.
    pub model: Option<String>,
    /// Empty to clear.
    pub run_model: Option<String>,
    pub nudge_after_secs: Option<i64>,
    pub batch_window_secs: Option<i64>,
    /// Pause background runs until then; null resumes them.
    #[serde(default, with = "time::serde::rfc3339::option")]
    pub paused_until: Option<OffsetDateTime>,
    #[serde(default)]
    pub resume: bool,
    /// Empty to clear.
    pub effort: Option<String>,
    pub fast: Option<bool>,
    /// Empty to clear.
    pub run_effort: Option<String>,
    pub run_fast: Option<bool>,
    /// Empty to clear.
    pub review_model: Option<String>,
    /// An account ID; empty to clear.
    pub account: Option<String>,
    pub working_hours: Option<String>,
    pub working_days: Option<String>,
    /// Empty to clear.
    pub quiet_hours: Option<String>,
    pub quiet_high: Option<bool>,
    pub daily_budget: Option<i64>,
    /// The whole map: a class's rule, `destructive` never `act`.
    pub class_rules: Option<std::collections::BTreeMap<String, Rule>>,
    pub tool_rules: Option<std::collections::BTreeMap<String, Rule>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum Urgency {
    Low,
    Normal,
    High,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum NoticeKind {
    Message,
    /// A run waits on your approval.
    Approval,
    /// A run waits on your answer.
    Question,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct NoticeLink {
    /// `thread`, `run` or `pull_request`.
    pub kind: String,
    pub id: String,
    pub title: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct Notice {
    pub id: Uuid,
    pub kind: NoticeKind,
    pub urgency: Urgency,
    pub title: String,
    pub body: String,
    pub links: Vec<NoticeLink>,
    /// The memory files it relied on.
    pub memory: Vec<String>,
    /// The run that sent it.
    pub run: Option<Uuid>,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339::option")]
    pub read_at: Option<OffsetDateTime>,
    pub feedback: Option<Feedback>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum Feedback {
    Useful,
    NotUseful,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct NoticeFeedback {
    pub feedback: Feedback,
    pub note: Option<String>,
}

/// What a run sends its person (`notify`).
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct Notify {
    /// One line.
    pub title: String,
    #[serde(default)]
    pub body: String,
    pub urgency: Urgency,
    #[serde(default)]
    pub links: Vec<NoticeLink>,
    /// The memory files it relies on, so its person can check them.
    #[serde(default)]
    pub memory: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct Run {
    pub thread: Uuid,
    pub title: String,
    pub status: ThreadStatus,
    /// What woke it, oldest first.
    pub woke_on: Vec<InboxItem>,
    pub notices: i64,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct InboxItem {
    pub id: i64,
    /// `thread`, `timer` or `feedback`.
    pub source: String,
    pub subject: String,
    pub summary: String,
    /// `pending`, `claimed`, `done` or `dropped`.
    pub status: String,
    pub reason: Option<String>,
    #[serde(with = "time::serde::rfc3339")]
    pub available_at: OffsetDateTime,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct MemoryFile {
    pub path: String,
    pub content: String,
    pub version: i32,
    /// `user`, or the thread that wrote it.
    pub updated_by: String,
    #[serde(with = "time::serde::rfc3339")]
    pub updated_at: OffsetDateTime,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct MemoryEntry {
    pub path: String,
    /// Its first line.
    pub summary: String,
    pub bytes: i64,
    pub version: i32,
    #[serde(with = "time::serde::rfc3339")]
    pub updated_at: OffsetDateTime,
}

#[derive(Debug, Clone, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct MemoryQuery {
    pub org: Option<Uuid>,
    /// `instructions.md`, `user.md`, `tasks/<slug>.md` or `notes/<slug>.md`.
    pub path: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct WriteMemory {
    pub content: String,
    /// Refused unless the file is at this version (0: doesn't exist yet).
    pub expected_version: Option<i32>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct EditMemory {
    /// Exact text to replace; it must appear once.
    pub old: String,
    pub new: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct MemoryRevision {
    pub id: i64,
    pub version: i32,
    pub previous: Option<String>,
    pub changed_by: String,
    #[serde(with = "time::serde::rfc3339")]
    pub changed_at: OffsetDateTime,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct Timer {
    pub id: Uuid,
    /// `follow_up` (once) or `schedule`.
    pub kind: String,
    pub name: Option<String>,
    /// A schedule's: `every 4h`, `daily 08:00`, `weekdays 08:00`.
    pub every: Option<String>,
    pub note: String,
    #[serde(with = "time::serde::rfc3339")]
    pub next_fire_at: OffsetDateTime,
    pub created_by: String,
    pub enabled: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, ToSchema)]
pub struct SetTimer {
    /// Once, at this time.
    #[serde(default, with = "time::serde::rfc3339::option")]
    pub at: Option<OffsetDateTime>,
    /// Once, this many seconds from now.
    pub in_secs: Option<i64>,
    /// Recurring: `every 4h`, `every 30m`, `daily 08:00`, `weekdays 08:00`.
    pub every: Option<String>,
    /// What to do when it fires.
    pub note: String,
    /// A schedule's name, unique; setting one that exists replaces it.
    pub name: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, ToSchema)]
pub struct UpdateTimer {
    pub enabled: Option<bool>,
    pub every: Option<String>,
    pub note: Option<String>,
}

/// One of its person's threads, as the assistant sees it.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct WatchedThread {
    pub id: Uuid,
    pub project: Uuid,
    pub project_name: String,
    pub title: String,
    pub status: ThreadStatus,
    /// `approval` or `question`, when waiting.
    pub waiting_on: Option<String>,
    #[serde(with = "time::serde::rfc3339")]
    pub last_activity_at: OffsetDateTime,
    /// Started by the assistant.
    pub by_assistant: bool,
}

#[derive(Debug, Clone, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct ThreadsQuery {
    /// Only these statuses, comma-separated: `waiting,failed`.
    pub status: Option<String>,
    /// Only those active since this many hours ago.
    pub since_hours: Option<i64>,
    pub limit: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct ThreadTranscript {
    pub id: Uuid,
    pub title: String,
    pub status: ThreadStatus,
    /// The last messages, oldest first: `user:` or `assistant:` and the text.
    pub messages: Vec<String>,
}

/// What the assistant knows at the start of a conversation (§5.2).
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct AssistantContext {
    /// `home` or `run`.
    pub role: String,
    pub person: String,
    pub timezone: String,
    #[serde(with = "time::serde::rfc3339")]
    pub now: OffsetDateTime,
    pub instructions: String,
    pub user: String,
    /// The other files: path, first line, last updated.
    pub index: Vec<MemoryEntry>,
    /// The last notices sent, newest first.
    pub notices: Vec<Notice>,
    pub projects: Vec<ProjectRef>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct ProjectRef {
    pub id: Uuid,
    pub name: String,
}

/// A thread the assistant starts for its person (home thread only).
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct DelegateThread {
    pub project: Uuid,
    pub title: String,
    pub message: String,
    pub model: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct DelegateMessage {
    pub message: String,
    /// `queue` (the default) waits for its current work; `next_round` and
    /// `interrupt` steer it.
    pub mode: Option<crate::threads::SteerMode>,
}

/// A pre-approval its person confirmed for a follow-up (§6.4).
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct Grant {
    pub id: Uuid,
    /// `create_thread`, `send_message`, `steer_thread`.
    pub actions: Vec<String>,
    /// `thread:<id>`, `pr:<repo>#<n>`, `project:<id>`.
    pub subjects: Vec<String>,
    /// What the person asked, quoted.
    pub request: String,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339::option")]
    pub confirmed_at: Option<OffsetDateTime>,
    #[serde(with = "time::serde::rfc3339")]
    pub expires_at: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339::option")]
    pub revoked_at: Option<OffsetDateTime>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct RequestGrant {
    pub actions: Vec<String>,
    pub subjects: Vec<String>,
    /// The person's words, quoted.
    pub request: String,
    /// How long it lasts, at most 14.
    pub days: Option<i64>,
}

/// A follow-up on an event rather than a time (§4.4).
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct Watch {
    pub id: Uuid,
    /// `thread:<id>` or `pr:<repo>#<n>`.
    pub subject: String,
    /// `finished`, `failed`, `waiting`, `review`, `comment`, `checks`, `merged`, `closed`; any when empty.
    pub events: Vec<String>,
    pub note: String,
    pub grant: Option<Uuid>,
    /// Its deadline timer, if it has one.
    pub deadline: Option<Uuid>,
    pub created_by: String,
    #[serde(with = "time::serde::rfc3339")]
    pub until: OffsetDateTime,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct SetWatch {
    pub subject: String,
    #[serde(default)]
    pub events: Vec<String>,
    pub note: String,
    /// At most 14.
    pub days: Option<i64>,
    /// A confirmed grant the runs it wakes may act on.
    pub grant: Option<Uuid>,
    /// If nothing happens by then, a follow-up fires with this note.
    #[serde(default, with = "time::serde::rfc3339::option")]
    pub deadline: Option<OffsetDateTime>,
    pub deadline_note: Option<String>,
}

/// A change the assistant proposes to what only its person writes (D4).
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct Proposal {
    pub id: Uuid,
    pub path: String,
    pub content: String,
    /// What it has now.
    pub current: String,
    pub reason: String,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
    /// `accepted` or `rejected`, once decided.
    pub decision: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct Propose {
    pub content: String,
    pub reason: String,
}

/// What a tool call of the assistant's may do, and why (§6.3, §6.4).
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct GateRequest {
    pub tool: String,
    /// What it does, in a line.
    pub summary: String,
    #[schema(value_type = Object)]
    pub args: serde_json::Value,
    /// Its description, for the reviewer.
    #[serde(default)]
    pub description: String,
    /// `thread:<id>` it acts on, if any.
    pub subject: Option<String>,
    /// An MCP tool's annotations.
    #[serde(default)]
    pub read_only: bool,
    #[serde(default)]
    pub destructive: bool,
    /// Not an MCP tool but one of the assistant's own: its class.
    pub class: Option<ActionClass>,
    /// The call (`<thread>/<task>`), as its idempotency key names it.
    #[serde(default)]
    pub call: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum GateVerdict {
    /// Go ahead.
    Act,
    /// Ask the person.
    Ask,
    /// Don't: `reason` says why.
    Deny,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct Gate {
    pub verdict: GateVerdict,
    pub class: ActionClass,
    /// The reviewer's, or why it asks.
    pub reason: Option<String>,
    /// Whether the reviewer approved it.
    pub reviewed: bool,
    /// The reviewer's verdict, when it gave one.
    pub review: Option<Uuid>,
    pub model: Option<String>,
}

/// One of auto-review's verdicts.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct Review {
    pub id: Uuid,
    pub thread: Option<Uuid>,
    pub tool: String,
    pub summary: String,
    /// `approve`, `deny` or `escalate`.
    pub verdict: String,
    pub reason: String,
    pub model: Option<String>,
    /// `overruled` or `flagged`, if the person disagreed.
    pub outcome: Option<String>,
    /// Whether what it let through can be undone (a thread it started).
    pub undoable: bool,
    #[serde(with = "time::serde::rfc3339::option")]
    pub undone_at: Option<OffsetDateTime>,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
}

/// What auto-review has done lately, to tune it by.
#[derive(Debug, Clone, Default, Serialize, Deserialize, ToSchema)]
pub struct ReviewCounts {
    pub approved: i64,
    pub denied: i64,
    pub escalated: i64,
    /// Escalations the person approved anyway.
    pub overruled: i64,
    /// Approvals the person said it shouldn't have made.
    pub flagged: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct Reviews {
    pub counts: ReviewCounts,
    pub recent: Vec<Review>,
}

/// What the assistant's event stream sends.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum AssistantEvent {
    /// A notice that may go out now: OS notifications show it.
    Notice { notice: Notice },
    /// Its status changed.
    Status { assistant: Box<Assistant> },
}
