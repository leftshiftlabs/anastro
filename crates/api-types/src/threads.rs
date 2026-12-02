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

/// What a thread is for.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ThreadKind {
    #[default]
    Thread,
    /// An assistant's conversation with its person.
    AssistantHome,
    /// One of an assistant's background runs, a child of its home thread.
    AssistantRun,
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
    pub status: ThreadStatus,
    pub forked_from: Option<Uuid>,
    pub forked_at_entry: Option<i64>,
    /// The thread it's a side chat of (§14.14), forked from it at
    /// `forked_at_entry`: listed under it, not in the project's threads.
    #[serde(default)]
    pub side_of: Option<Uuid>,
    /// The thread whose agent started it, as a sub-agent (§14.16).
    #[serde(default)]
    pub spawned_by: Option<Uuid>,
    /// An ordinary thread, or an assistant's (docs/assistant.md).
    #[serde(default)]
    pub kind: ThreadKind,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339::option")]
    pub archived_at: Option<OffsetDateTime>,
    /// What a `waiting` thread waits on.
    pub waiting_on: Option<WaitingOn>,
    /// What one of its sub-agents, at any depth, waits on a person for
    /// (§14.16): the parent's row says so.
    #[serde(default)]
    pub subagent_waiting_on: Option<WaitingOn>,
    /// When it last started or stopped working (its latest reply), or was
    /// created.
    #[serde(with = "time::serde::rfc3339")]
    pub last_activity_at: OffsetDateTime,
    /// The newest entry on its current branch.
    pub latest_entry: Option<i64>,
    /// Yours, as the rest down to `unread` (§14.13): pinned to the top of
    /// your list.
    pub pinned: bool,
    /// Where among your pins, lowest first.
    pub pin_order: Option<i64>,
    /// Where among your active threads, lowest first; none until you move
    /// it, which lists it before those you moved, newest first.
    #[serde(default)]
    pub active_order: Option<i64>,
    /// When you settled it, until its next activity.
    #[serde(with = "time::serde::rfc3339::option")]
    pub settled_at: Option<OffsetDateTime>,
    /// When you un-settled it, until its next activity: meanwhile it isn't
    /// settled for being inactive.
    #[serde(with = "time::serde::rfc3339::option")]
    pub unsettled_at: Option<OffsetDateTime>,
    /// Snoozed until then; once passed, it "woke" until you look at it.
    #[serde(with = "time::serde::rfc3339::option")]
    pub snoozed_until: Option<OffsetDateTime>,
    /// Off: being inactive never settles it.
    pub auto_settle: bool,
    /// It has entries newer than the ones you saw.
    pub unread: bool,
    /// The gateway paused this conversation for a usage limit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage_limit: Option<UsageLimit>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct UsageLimit {
    pub id: Uuid,
    /// The inference account whose limit paused it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account: Option<Uuid>,
    #[serde(with = "time::serde::rfc3339")]
    pub reset_at: OffsetDateTime,
    pub auto_resume: bool,
    /// Includes a later snooze by the person who armed auto-resume.
    #[serde(default, with = "time::serde::rfc3339::option")]
    pub resume_at: Option<OffsetDateTime>,
}

/// Changes apply only to the limit identified by `id`.
#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct UpdateLimitRecovery {
    pub id: Uuid,
    pub auto_resume: Option<bool>,
    /// Changes the caller's snooze, independently of auto-resume.
    pub snooze: Option<bool>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum WaitingOn {
    Approval,
    Question,
}

/// What `PATCH /v1/threads/{id}/state` changes of your state of a thread
/// (§14.13); what's left out stays as it is.
#[derive(Debug, Clone, Default, Serialize, Deserialize, ToSchema)]
pub struct UpdateThreadState {
    /// Pin it (after your other pins, unless `pin_order` says where), or
    /// unpin it.
    pub pinned: Option<bool>,
    pub pin_order: Option<i64>,
    /// Where among your active threads, lowest first.
    pub active_order: Option<i64>,
    /// Settle it, which wakes it; or un-settle it.
    pub settled: Option<bool>,
    /// Snooze it until then, which un-settles it; `null` wakes it.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "double_option_time"
    )]
    #[schema(value_type = Option<String>, format = DateTime)]
    pub snoozed_until: Option<Option<OffsetDateTime>>,
    /// Let being inactive settle it (the default), or not.
    pub auto_settle: Option<bool>,
    /// Seen up to its newest entry, which also ends a passed snooze's
    /// "woke"; or `false`, unread again.
    pub seen: Option<bool>,
}

/// A field that may be left out, `null`, or an RFC 3339 time.
mod double_option_time {
    use serde::{Deserialize, Deserializer, Serializer};
    use time::OffsetDateTime;

    pub fn serialize<S: Serializer>(
        v: &Option<Option<OffsetDateTime>>,
        s: S,
    ) -> Result<S::Ok, S::Error> {
        time::serde::rfc3339::option::serialize(&v.flatten(), s)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(
        d: D,
    ) -> Result<Option<Option<OffsetDateTime>>, D::Error> {
        #[derive(Deserialize)]
        struct W(#[serde(with = "time::serde::rfc3339::option")] Option<OffsetDateTime>);
        Ok(Some(W::deserialize(d)?.0))
    }
}

/// Who said what a search found.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum SpeakerRole {
    User,
    Assistant,
}

/// A thread a search found (§15.5): by its title, or by a message.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct ThreadMatch {
    pub thread: Uuid,
    /// The title has the words.
    pub title: bool,
    /// The newest message that has them, if one does.
    pub entry: Option<i64>,
    pub role: Option<SpeakerRole>,
    /// Some of its text around the words, on one line.
    pub excerpt: Option<String>,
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
    /// The agent's latest task list on this branch.
    pub todos: Option<Todos>,
    /// A `/clear` waits for the next message, which starts a new context
    /// (§14.13); `POST /v1/threads/{id}/clear/undo` withdraws it until then.
    #[serde(default)]
    pub clear_pending: bool,
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, ToSchema)]
pub struct ThreadUsage {
    pub requests: i64,
    /// All input, cached included.
    pub input_tokens: i64,
    pub output_tokens: i64,
    pub cached_tokens: i64,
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

/// The task list the agent keeps with `todo_update` while it works (§14.11).
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct Todos {
    /// What changed, as the agent put it.
    pub explanation: Option<String>,
    pub steps: Vec<TodoStep>,
    /// Milliseconds since the epoch.
    pub updated_at: i64,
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
    /// Its side chats, deleted with it (§14.14); their machines are in
    /// `detached` or `destroyed` too.
    #[serde(default)]
    pub side_chats: Vec<Uuid>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, ToSchema)]
pub struct Fork {
    /// Without one, the latest stable point: the newest entry every tool
    /// call before has answered, so a working thread can be forked.
    pub at_entry: Option<i64>,
    pub title: Option<String>,
    /// A side chat (§14.14): listed under this thread rather than in the
    /// project's, and deleted with it. Not of a side chat.
    #[serde(default)]
    pub side_chat: bool,
    /// Send this to the new thread once it's made, as `/messages` does.
    pub message: Option<String>,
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
    /// A `pi.user` that steered the running work (§14.6) also has `steer`:
    /// `steer`, or `promoted` for a queued message sent as one.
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

/// What a sub-agent starts with of its parent's machines (§14.16).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum SubagentMachines {
    /// A stopped copy of each machine attached to the parent, as it is now:
    /// the sub-agent works on its own files.
    #[default]
    Copy,
    /// None: it makes its own if it needs one.
    None,
}

/// `POST /v1/threads/{id}/subagents`: start a sub-agent of the thread.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct SpawnSubagent {
    /// What it's asked to do: its first message, in a context of its own.
    pub task: String,
    /// Its title; the task's first line otherwise.
    #[serde(default)]
    pub title: Option<String>,
    /// Its model, any the org's inference accounts serve, of any provider;
    /// the parent's otherwise.
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub effort: Option<Effort>,
    #[serde(default)]
    pub machines: SubagentMachines,
    /// Machines of the parent's to lend it, by ID or name: detached from the
    /// parent and attached to the sub-agent until it's done or cancelled,
    /// then given back.
    #[serde(default)]
    pub lend: Vec<String>,
}

/// Where a sub-agent is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum SubagentStatus {
    /// Working on it.
    Running,
    /// Waiting on a person: an approval or a question.
    Waiting,
    /// It answered and stopped.
    Done,
    /// Its last run ended without an answer.
    Failed,
    /// Stopped by its parent or a person, or archived.
    Cancelled,
}

/// A sub-agent as its parent sees it.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct Subagent {
    pub thread: Thread,
    pub status: SubagentStatus,
    /// Its latest answer: what it reported when done.
    pub answer: Option<String>,
    /// Why its last run ended without an answer, when it failed.
    pub failure: Option<String>,
    /// Its machines: the copies it started with and any it made or was lent.
    pub machines: Vec<Uuid>,
    /// Machines lent to it that went back to the parent when it finished.
    #[serde(default)]
    pub returned: Vec<Uuid>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct SubagentMessage {
    pub message: String,
}
