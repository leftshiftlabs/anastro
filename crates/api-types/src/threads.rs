//! Threads (§14, §15.5).

use serde::{Deserialize, Serialize};
use time::OffsetDateTime;
use utoipa::ToSchema;
use uuid::Uuid;

use crate::inference::Effort;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ThreadAccess {
    /// Tool calls that need approval pause for a person (§18.6).
    #[default]
    Supervised,
    Full,
}

/// What the agent does with a message (§14.11).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum InteractionMode {
    /// Investigate and propose a plan, without changing the work.
    Plan,
    /// Do the work.
    #[default]
    Build,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ThreadStatus {
    /// Created; the sidecar hasn't reported on it yet.
    Starting,
    Idle,
    Running,
    /// Paused on an approval, or on a question for a person.
    Waiting,
    /// The last run ended without an answer; `/retry` continues it.
    Failed,
    Archived,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct Thread {
    pub id: Uuid,
    pub project: Uuid,
    pub title: String,
    /// Whose access the thread uses (§18.6).
    pub acting_as: Uuid,
    pub created_by: Uuid,
    pub access: ThreadAccess,
    pub model: Option<String>,
    /// How hard its model thinks; the model's default when unset.
    pub effort: Option<Effort>,
    /// It asks for its model's fast mode, where the model has one.
    pub fast: bool,
    /// Plan or build; a message or steer with `interaction_mode` switches it.
    pub interaction_mode: InteractionMode,
    pub status: ThreadStatus,
    pub forked_from: Option<Uuid>,
    pub forked_at_entry: Option<i64>,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339::option")]
    pub archived_at: Option<OffsetDateTime>,
}

/// A thread with its live state.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct ThreadDetail {
    pub thread: Thread,
    /// The Pi conversation that is the thread's current branch.
    pub conversation_id: Option<i64>,
    pub pending_approvals: Vec<Approval>,
    /// Questions the agent waits on a person to answer, oldest first (§14.6).
    pub pending_questions: Vec<Question>,
    /// Branches rollbacks left behind, oldest first (§14.7).
    pub branches: Vec<Branch>,
    /// Why the last run ended without an answer.
    pub run_failure: Option<String>,
    /// Messages sent with `queue` that wait for the current work, oldest
    /// first (§14.6). The `queue` event says when this changes.
    pub queued: Vec<QueuedMessage>,
    /// Its model calls in all, as the gateway counted them (§17.3); in
    /// `GET /v1/threads/{id}`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<ThreadUsage>,
    /// The latest plan the agent proposed on this branch (§14.11).
    pub plan: Option<ProposedPlan>,
    /// The agent's latest task list on this branch.
    pub todos: Option<Todos>,
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, ToSchema)]
pub struct ThreadUsage {
    pub requests: i64,
    /// All input, cached included.
    pub input_tokens: i64,
    pub output_tokens: i64,
    pub cached_tokens: i64,
}

/// A plan the agent proposed in plan mode with `plan_propose` (§14.11).
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct ProposedPlan {
    pub id: String,
    /// The plan, markdown, starting with its `# Title`.
    pub markdown: String,
    /// Milliseconds since the epoch.
    pub proposed_at: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum TodoStatus {
    Pending,
    InProgress,
    Completed,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct TodoStep {
    pub step: String,
    pub status: TodoStatus,
}

/// The task list the agent keeps with `plan_update` while it works (§14.11).
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct Todos {
    /// What changed, as the agent put it.
    pub explanation: Option<String>,
    pub steps: Vec<TodoStep>,
    /// Milliseconds since the epoch.
    pub updated_at: i64,
}

/// Implement the thread's latest plan (§14.11).
#[derive(Debug, Clone, Default, Serialize, Deserialize, ToSchema)]
pub struct ImplementPlan {
    /// In a new thread of the same project, the plan its first message,
    /// rather than in this one.
    #[serde(default)]
    pub new_thread: bool,
    /// More for the agent, after "Implement the plan."
    pub message: Option<String>,
    /// The model to implement it with; the thread's otherwise.
    pub model: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct QueuedMessage {
    /// Withdraw it with `DELETE …/queue/{id}`, edit or move it with `PATCH
    /// …/queue/{id}`, or send it now with `POST …/queue/{id}/steer`.
    pub id: i64,
    pub message: String,
    pub attachments: Vec<AttachmentName>,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
}

/// An edit of a queued message (§14.6): what's left out stays as it is.
#[derive(Debug, Clone, Default, Serialize, Deserialize, ToSchema)]
pub struct EditQueued {
    /// Its new text.
    pub message: Option<String>,
    /// New attachments, after those it keeps.
    #[serde(default)]
    pub attachments: Vec<Attachment>,
    /// Which of its `attachments` it keeps, by index; all of them by default.
    pub keep_attachments: Option<Vec<u32>>,
    /// Its place in the queue: 0 is next; past the end is last.
    pub position: Option<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct AttachmentName {
    pub name: String,
    pub media_type: String,
}

/// A file sent with a message (§14.6). Images (`image/png`, `image/jpeg`,
/// `image/gif`, `image/webp`) go to the model as images; text (`text/*`,
/// JSON, XML, YAML, TOML, scripts) is put in the message as a fenced block
/// under its name. At most 10 a message, 5 MiB an image, 512 KiB a text
/// file and 20 MiB in all.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct Attachment {
    pub name: String,
    pub media_type: String,
    /// The file, base64.
    pub data: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct Branch {
    pub conversation_id: i64,
    /// The entry the thread was rolled back to when it left this branch.
    pub left_at_entry: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalStatus {
    Pending,
    Approved,
    Denied,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct Approval {
    pub id: String,
    pub tool: String,
    /// What is being approved: the command, or the machine and action.
    pub summary: String,
    #[schema(value_type = Object)]
    pub args: serde_json::Value,
    pub status: ApprovalStatus,
    /// Milliseconds since the epoch.
    pub requested_at: i64,
    pub decided_by: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum QuestionStatus {
    Pending,
    Answered,
    /// A person closed it without answering; the agent goes on without.
    Dismissed,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct QuestionOption {
    pub label: String,
    pub description: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct QuestionItem {
    /// A short label, e.g. `Auth method`.
    pub header: String,
    pub question: String,
    pub options: Vec<QuestionOption>,
    /// More than one option may be picked.
    pub multi_select: bool,
}

/// What the agent asks a person with `user_ask` (§14.6): one to four
/// questions, each with options, answered together.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct Question {
    pub id: String,
    pub questions: Vec<QuestionItem>,
    pub status: QuestionStatus,
    /// Per question, in order: the option labels picked and the person's own
    /// answer, if any.
    pub answers: Option<Vec<Vec<String>>>,
    /// Milliseconds since the epoch.
    pub requested_at: i64,
    pub answered_by: Option<String>,
}

/// Answers to a pending question, or its dismissal.
#[derive(Debug, Clone, Default, Serialize, Deserialize, ToSchema)]
pub struct AnswerQuestion {
    /// Per question, in order: the labels of the options picked, and the
    /// person's own answer if they wrote one. At least one each; one for a
    /// question that isn't `multi_select`.
    #[serde(default)]
    pub answers: Vec<Vec<String>>,
    /// Answer it with `dismissed` instead: the agent goes on without.
    #[serde(default)]
    pub dismiss: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct CreateThread {
    pub project: Uuid,
    #[serde(default)]
    pub title: String,
    /// Start the thread on this message.
    pub message: Option<String>,
    /// Files sent with `message`.
    #[serde(default)]
    pub attachments: Vec<Attachment>,
    /// The model to ask the inference gateway for; the sidecar's default otherwise.
    pub model: Option<String>,
    /// How hard the model thinks; its default otherwise. The gateway puts it
    /// the way the model's provider takes it, or the nearest it takes.
    pub effort: Option<Effort>,
    /// Ask for the model's fast mode, where it has one.
    pub fast: Option<bool>,
    /// Defaults to `[threads] default_access`.
    pub access: Option<ThreadAccess>,
    /// `build` by default.
    pub interaction_mode: Option<InteractionMode>,
}

/// What `PATCH /v1/threads/{id}` changes; what's left out stays as it is.
#[derive(Debug, Clone, Default, Serialize, Deserialize, ToSchema)]
pub struct UpdateThread {
    /// One line, at most 200 characters.
    pub title: Option<String>,
    /// The thread's next tool call goes by it; one waiting on an approval
    /// still waits for its decision.
    pub access: Option<ThreadAccess>,
}

/// What a new thread gets unless it asks otherwise.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct ThreadDefaults {
    /// `[threads] default_access`.
    pub access: ThreadAccess,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct SendMessage {
    /// May be empty when there are attachments.
    pub message: String,
    #[serde(default)]
    pub attachments: Vec<Attachment>,
    /// Switch the thread to this model: its next model call, and each one
    /// after, asks for it, the work under way's too.
    pub model: Option<String>,
    /// Switch the thread to this effort, the same way.
    pub effort: Option<Effort>,
    /// Switch the thread's fast mode on or off, the same way.
    pub fast: Option<bool>,
    /// Compact the thread's context first (§14.6): the message waits for
    /// the summary.
    #[serde(default)]
    pub compact: bool,
    /// Switch the thread to this mode (§14.11), as `model` switches its model.
    pub interaction_mode: Option<InteractionMode>,
    /// Retries with the same ID are admitted once.
    pub request_id: Option<String>,
}

/// `POST /v1/threads/{id}/compact` (§14.6).
#[derive(Debug, Clone, Default, Serialize, Deserialize, ToSchema)]
pub struct CompactThread {
    /// What the summary should keep.
    pub instructions: Option<String>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum SteerMode {
    /// Joins the running work after the current tool round.
    #[default]
    NextRound,
    /// Interrupts running commands (SIGINT, then SIGKILL after `steer_grace`), then delivers the message.
    Interrupt,
    /// Runs after the current work finishes.
    Queue,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct Steer {
    /// May be empty when there are attachments.
    pub message: String,
    #[serde(default)]
    pub mode: SteerMode,
    #[serde(default)]
    pub attachments: Vec<Attachment>,
    /// Switch the thread to this model: its next model call, and each one
    /// after, asks for it.
    pub model: Option<String>,
    /// Switch the thread to this effort, the same way.
    pub effort: Option<Effort>,
    /// Switch the thread's fast mode on or off, the same way.
    pub fast: Option<bool>,
    /// Switch the thread to this mode (§14.11).
    pub interaction_mode: Option<InteractionMode>,
    pub request_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct Submitted {
    pub submission_id: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum Decision {
    Approve,
    Deny,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct DecideApproval {
    pub decision: Decision,
    /// Always allow this command (or action) in the project. Project owners only.
    #[serde(default)]
    pub remember: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct Rollback {
    pub to_entry: i64,
    /// A side branch to roll forward onto (`branches[].conversation_id`); the current branch by default.
    pub branch: Option<i64>,
}

/// A machine's files as of an entry: its latest checkpoint link at or before
/// it (§14.5), and what the rollback or fork did to bring them back (§14.7).
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct MachineAtEntry {
    pub machine: Uuid,
    pub snapshot: String,
    pub entry: i64,
    pub action: MachineAction,
    /// The machine with these files for the thread now: this one, or the
    /// one made from the snapshot. None when it failed.
    pub current: Option<Uuid>,
    /// Why it failed.
    pub error: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum MachineAction {
    /// Still attached: remounted on a new branch from the snapshot.
    Restored,
    /// Still attached, and its head is the snapshot.
    Unchanged,
    /// Detached since: attached again and remounted.
    Reattached,
    /// Attached to another thread, or destroyed: a new machine was made from
    /// the snapshot and attached.
    Recreated,
    /// For a fork: a new, stopped machine from the snapshot, attached to the
    /// new thread. It starts when the thread uses it.
    Copied,
    /// It couldn't be brought back (`error`).
    Failed,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct RolledBack {
    pub thread: ThreadDetail,
    /// The branch the thread left, now a side branch.
    pub previous_conversation_id: i64,
    /// Each machine's snapshot as of `to_entry`, and how it was restored (§14.7).
    pub machines: Vec<MachineAtEntry>,
    /// Machines attached with nothing linked at `to_entry` (made after it):
    /// detached and spun down, not destroyed, so rolling forward can bring
    /// them back.
    pub stopped: Vec<Uuid>,
}

/// A deleted thread, and what became of the machines attached to it.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct DeletedThread {
    pub id: Uuid,
    /// Let go and left as they were, in the project: a running one keeps
    /// running until it's idle (§14.2).
    pub detached: Vec<Uuid>,
    /// Destroyed, as `destroy_machines` asked.
    pub destroyed: Vec<Uuid>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct Fork {
    pub at_entry: i64,
    pub title: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct Forked {
    pub thread: ThreadDetail,
    /// The machines at `at_entry` and their snapshots, each copied for the
    /// new thread as a stopped machine (§14.7).
    pub machines: Vec<MachineAtEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct ThreadEntry {
    pub conversation_id: i64,
    /// Pi Durable's entry record: `id`, `kind`, `data`, `model` (messages).
    #[schema(value_type = Object)]
    pub entry: serde_json::Value,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct ThreadEntries {
    pub entries: Vec<ThreadEntry>,
    /// Pass as `before` for the next (older) page.
    pub next_before: Option<i64>,
    pub next_after: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct ThreadToken {
    pub token: String,
    #[serde(with = "time::serde::rfc3339")]
    pub expires_at: OffsetDateTime,
}
