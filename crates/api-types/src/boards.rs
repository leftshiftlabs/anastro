//! A project's boards (docs/boards.md): shared columns of cards, each card a
//! thread or a draft of one, and columns with steps that hand each card
//! entering them to its thread's agent.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use time::OffsetDateTime;
use utoipa::ToSchema;
use uuid::Uuid;

use crate::inference::Effort;
use crate::threads::{Thread, ThreadAccess};

/// What a step does once its turn ends.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum Advance {
    /// The card stays until someone moves it.
    #[default]
    Manual,
    /// The card moves to the next column, running its step.
    WhenDone,
}

/// Controls apply in list order before a run or transition. Moves respect dependencies and review gates.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum WorkflowAction {
    AutoStartAgent,
    /// Queue the column's prompt, optionally replaced by this prompt.
    QueueRun {
        #[serde(default)]
        prompt: Option<String>,
    },
    EnablePlanMode,
    DisablePlanMode,
    ResetAgentContext,
    /// Anastro's permission modes, applied to existing threads too.
    SetSessionMode {
        mode: ThreadAccess,
    },
    MoveToNext,
    MoveToPrevious,
    MoveToStep {
        column: Uuid,
    },
}

/// Explicit events replace the legacy prompt-on-entry and advance behavior.
/// An empty object disables automatic actions while retaining the step prompt.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct WorkflowEvents {
    #[serde(default)]
    pub on_enter: Vec<WorkflowAction>,
    #[serde(default)]
    pub on_exit: Vec<WorkflowAction>,
    #[serde(default)]
    pub on_turn_start: Vec<WorkflowAction>,
    #[serde(default)]
    pub on_turn_complete: Vec<WorkflowAction>,
}

/// A column's step: a prompt each card entering it gets in its thread.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct Step {
    /// At most 16 KiB.
    pub prompt: String,
    /// The model the step's message asks for; the thread's otherwise.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<Effort>,
    /// For a thread the step starts; the cluster's default otherwise.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub access: Option<ThreadAccess>,
    #[serde(default)]
    pub advance: Advance,
}

/// Where the turn a card's step started stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum StepState {
    /// Sent; the thread hasn't started on it.
    Sent,
    /// The thread is working on it, or waiting on a person in it.
    Running,
    /// The turn ended; the card moves on shortly.
    Done,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct BoardColumn {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub events: Option<WorkflowEvents>,
    pub id: Uuid,
    pub name: String,
    /// 0 first.
    pub position: i32,
    /// How many cards it has.
    pub cards: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub step: Option<Step>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gate: Option<ColumnGate>,
    /// Where its cards go when their thread's pull requests merge.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on_merged: Option<Uuid>,
    /// Where they go when they close unmerged.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on_closed: Option<Uuid>,
    /// The Linear state a Linear card's issue moves to as it enters, by team ID.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub linear_states: BTreeMap<String, String>,
}

/// A column's gate (docs/board-automation.md §5): its cards stay until
/// enough of the right people approve, after an optional agent review.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct ColumnGate {
    /// Who may approve: these people, who must be the project's editors; any
    /// editor without them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approvers: Option<Vec<Uuid>>,
    /// How many distinct approvals it takes: 1 by default, at most the
    /// number of named approvers.
    #[serde(default = "one")]
    pub required: u32,
    /// An agent review that runs first; its approval counts as one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<AgentReview>,
}

fn one() -> u32 {
    1
}

/// A gate's agent reviewer: a sub-agent of the card's thread.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct AgentReview {
    /// What it reviews for, at most 16 KiB.
    pub prompt: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<Effort>,
}

/// Where a card's gate stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ReviewState {
    /// Its agent reviewer is at work.
    Agent,
    /// Waiting on people.
    Pending,
    Approved,
    ChangesRequested,
}

/// One decision of a card's current review.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct ReviewDecision {
    /// Who: a person's name, or `agent reviewer`.
    pub by: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user: Option<Uuid>,
    /// `approve`, `request_changes` or `force`.
    pub decision: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub comment: String,
    #[serde(with = "time::serde::rfc3339")]
    #[schema(value_type = String, format = DateTime)]
    pub at: OffsetDateTime,
}

/// A card's review at its column's gate.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct CardReview {
    pub state: ReviewState,
    /// Approvals so far in this round.
    pub approvals: u32,
    pub required: u32,
    /// Who it waits on: names, or `any editor`.
    #[serde(default)]
    pub waiting_on: Vec<String>,
    /// Whether you may approve or ask for changes now.
    #[serde(default)]
    pub can_decide: bool,
    /// Whether you may force it past the gate (project owners and org admins).
    #[serde(default)]
    pub can_force: bool,
    /// Its agent reviewer's thread, while it reviews.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reviewer_thread: Option<Uuid>,
    /// This round's decisions, oldest first.
    #[serde(default)]
    pub decisions: Vec<ReviewDecision>,
    /// Who forced it past the gate.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub forced_by: Option<String>,
}

/// What a person decides at a card's gate.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ReviewChoice {
    Approve,
    RequestChanges,
}

/// `POST …/cards/{card}/review`.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct ReviewCard {
    pub decision: ReviewChoice,
    /// Required to request changes: it goes to the card's thread.
    #[serde(default)]
    pub comment: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct Board {
    pub id: Uuid,
    pub project: Uuid,
    pub name: String,
    /// In order.
    pub columns: Vec<BoardColumn>,
    #[serde(with = "time::serde::rfc3339")]
    #[schema(value_type = String, format = DateTime)]
    pub created_at: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339")]
    #[schema(value_type = String, format = DateTime)]
    pub updated_at: OffsetDateTime,
}

/// A pull request linked to a card's thread (§19.1).
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct CardPullRequest {
    /// `owner/name`.
    pub repo: String,
    pub number: i64,
    /// As GitHub last said; none until it's read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<CardPullState>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checks: Option<CardChecks>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum CardPullState {
    Draft,
    Open,
    Merged,
    Closed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum CardChecks {
    Passing,
    Failing,
    Pending,
}

/// A card another waits for.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct CardDependency {
    pub card: Uuid,
    pub board: Uuid,
    pub title: String,
    /// In its board's last column.
    pub done: bool,
}

/// `POST …/cards/{card}/dependencies`.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct AddDependency {
    /// The card it waits for, on any of the project's boards.
    pub on: Uuid,
}

/// `board_depend`.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct AgentDepend {
    /// The card it waits for: its ID, or the end of it.
    pub on: String,
    /// Remove the dependency instead.
    #[serde(default)]
    pub remove: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct Card {
    pub id: Uuid,
    pub column: Uuid,
    /// 0 first, in its column.
    pub position: i32,
    pub title: String,
    /// Markdown.
    pub description: String,
    /// Its thread, as the thread list has it for you; none for a draft.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread: Option<Thread>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub step: Option<StepState>,
    #[serde(default)]
    pub pull_requests: Vec<CardPullRequest>,
    /// The cards it waits for; it's blocked while one isn't done.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub depends_on: Vec<CardDependency>,
    /// The issue it is, from a source or added by hand.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub issue: Option<CardIssue>,
    /// A source's card waiting for a slot under its `max_in_flight`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub queued: bool,
    /// Its review at its column's gate.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review: Option<CardReview>,
    /// What its agent said when it finished the last step.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub step_summary: Option<String>,
    /// Why its agent said it can't finish its step.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blocked: Option<String>,
    #[serde(with = "time::serde::rfc3339")]
    #[schema(value_type = String, format = DateTime)]
    pub created_at: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339")]
    #[schema(value_type = String, format = DateTime)]
    pub updated_at: OffsetDateTime,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct BoardDetail {
    pub board: Board,
    /// Each column's in order.
    pub cards: Vec<Card>,
}

/// The columns a new board starts with.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum BoardTemplate {
    /// Backlog, In progress, Review, Done; no steps.
    #[default]
    Simple,
    /// Backlog, Plan, Build, Review, Done: Plan and Build hand cards on when done.
    Pipeline,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct NewColumn {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub events: Option<WorkflowEvents>,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub step: Option<Step>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct CreateBoard {
    /// One line, at most 80 characters, unique in the project.
    pub name: String,
    /// Ignored with `columns`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub template: Option<BoardTemplate>,
    /// The columns, in order, in place of a template's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub columns: Option<Vec<NewColumn>>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct RenameBoard {
    pub name: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct AddColumn {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub events: Option<WorkflowEvents>,
    /// At most 40 characters, unique on the board.
    pub name: String,
    /// 0-based; the end without one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub position: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub step: Option<Step>,
}

/// What a column change sets; what's left out stays.
#[derive(Debug, Clone, Default, Serialize, Deserialize, ToSchema)]
pub struct UpdateColumn {
    /// `null` restores legacy step behavior; `{}` disables automatic actions.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    #[schema(value_type = Option<WorkflowEvents>)]
    pub events: Option<Option<WorkflowEvents>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub position: Option<i32>,
    /// `null` removes the step.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    #[schema(value_type = Option<Step>)]
    pub step: Option<Option<Step>>,
    /// `null` removes the gate.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    #[schema(value_type = Option<ColumnGate>)]
    pub gate: Option<Option<ColumnGate>>,
    /// A column of the board; `null` removes the rule.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    #[schema(value_type = Option<Uuid>)]
    pub on_merged: Option<Option<Uuid>>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    #[schema(value_type = Option<Uuid>)]
    pub on_closed: Option<Option<Uuid>>,
    /// Replaces the column's Linear states: {team ID: state ID}; `{}` clears them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub linear_states: Option<BTreeMap<String, String>>,
}

fn present<'de, D: serde::Deserializer<'de>, T: Deserialize<'de>>(
    d: D,
) -> Result<Option<Option<T>>, D::Error> {
    Ok(Some(Option::deserialize(d)?))
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, ToSchema)]
pub struct AddCard {
    /// One line, at most 200 characters; the thread's title by default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// Markdown, at most 64 KiB.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// The first column without one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub column: Option<Uuid>,
    /// A thread of the project to put on the board; a draft without one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread: Option<Uuid>,
    /// Cards of the project's it waits for.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub depends_on: Vec<Uuid>,
    /// An issue to make it from: linked, as a source's are, with its title
    /// and body unless given.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub issue: Option<IssueRef>,
}

/// What a card change sets; what's left out stays. A new `column` is a move.
#[derive(Debug, Clone, Default, Serialize, Deserialize, ToSchema)]
pub struct UpdateCard {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub column: Option<Uuid>,
    /// 0-based, in the column it ends up in; the end without one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub position: Option<i32>,
    /// Move it out of a gated column it isn't approved in: project owners
    /// and org admins only, and recorded.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub force: bool,
}

/// A card after a change that may have run its column's step.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct CardChanged {
    pub card: Card,
    /// Why the column's step couldn't be sent; the card moved all the same.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub step_error: Option<String>,
}

/// A card a thread is, as its agent's board tools see it.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct ThreadCard {
    pub board: Uuid,
    pub board_name: String,
    pub card: Uuid,
    pub title: String,
    pub column: Uuid,
    pub column_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub step: Option<StepState>,
}

/// The project's boards, for a thread's agent (`board_list`).
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct AgentBoards {
    pub boards: Vec<Board>,
    /// The cards this thread is.
    pub cards: Vec<ThreadCard>,
}

/// `board_add`: a card on one of the project's boards.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct AgentAddCard {
    /// The board's ID or name.
    pub board: String,
    pub title: String,
    #[serde(default)]
    pub description: Option<String>,
    /// A column's ID or name; the first column by default.
    #[serde(default)]
    pub column: Option<String>,
    /// Start it at once, rather than leave a draft.
    #[serde(default)]
    pub start: bool,
    /// Cards it waits for, by ID or the end of it.
    #[serde(default)]
    pub depends_on: Vec<String>,
}

/// `board_update`.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct AgentEditCard {
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
}

/// `board_move`.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct AgentMoveCard {
    /// A column's ID or name on the card's board.
    pub column: String,
    /// 0 first; the end by default.
    #[serde(default)]
    pub position: Option<i32>,
}

/// `board_message`.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct AgentMessage {
    pub message: String,
    /// Interrupt its run rather than queue after it.
    #[serde(default)]
    pub interrupt: bool,
}

/// One message of a card's thread, as `board_read` gives it.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct CardMessage {
    /// `user` or `assistant`.
    pub role: String,
    pub text: String,
}

/// `board_read`: a card and what its thread said last.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct CardRead {
    pub card: Card,
    /// Its thread's latest answer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answer: Option<String>,
    /// The last messages, oldest first.
    pub messages: Vec<CardMessage>,
}

/// What `board_step_done` says of a step.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum StepVerdict {
    /// The step is done: the card moves on, or its gate asks for review.
    #[default]
    Done,
    /// The agent can't finish: the step is cleared and the card marked blocked.
    Blocked,
    /// A gate's agent reviewer approves.
    Approve,
    /// A gate's agent reviewer asks for changes.
    RequestChanges,
}

/// `board_step_done`.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct StepDone {
    /// At most 4 KiB.
    pub summary: String,
    #[serde(default)]
    pub verdict: StepVerdict,
}

/// The cards a `board_step_done` acted on.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct StepDoneResult {
    pub cards: Vec<Card>,
}

/// A card a thread is, for people: its board and the card as they see it.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct ThreadBoardCard {
    pub board: Uuid,
    pub board_name: String,
    pub column_name: String,
    pub card: Card,
}

/// What a source reads (docs/board-automation.md §8.1).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SourceFilter {
    /// One of the project's repositories' open issues with all these labels.
    Github {
        /// `owner/name`.
        repo: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        labels: Vec<String>,
        /// A GitHub login.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        assignee: Option<String>,
        /// Its number.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        milestone: Option<u64>,
    },
    /// One of the project's Linear teams' open issues with all these labels.
    Linear {
        /// The team's ID.
        team: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        labels: Vec<String>,
        /// An assignee's email.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        assignee: Option<String>,
    },
}

/// A board's source of cards.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct Source {
    pub id: Uuid,
    pub filter: SourceFilter,
    /// Where new cards go; the board's first column without one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub column: Option<Uuid>,
    pub max_in_flight: i32,
    pub access: ThreadAccess,
    pub enabled: bool,
    /// Whom its threads act as.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_by: Option<String>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "time::serde::rfc3339::option"
    )]
    #[schema(value_type = Option<String>, format = DateTime)]
    pub synced_at: Option<OffsetDateTime>,
    /// Why its last sync failed; it keeps its last good state meanwhile.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct NewSource {
    pub filter: SourceFilter,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub column: Option<Uuid>,
    /// 3 by default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_in_flight: Option<i32>,
    /// Supervised by default, since issue text comes from outside.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub access: Option<ThreadAccess>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, ToSchema)]
pub struct UpdateSource {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub filter: Option<SourceFilter>,
    /// `null`: the board's first column.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    #[schema(value_type = Option<Uuid>)]
    pub column: Option<Option<Uuid>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_in_flight: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub access: Option<ThreadAccess>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
}

/// An issue, by where it lives.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum IssueRef {
    Github {
        repo: String,
        number: u64,
    },
    /// Its ID or identifier (`ENG-42`).
    Linear {
        issue: String,
    },
}

/// A card's issue, as last read.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct CardIssue {
    /// `github` or `linear`.
    pub kind: String,
    /// `acme/api#12`, `ENG-42`.
    pub key: String,
    pub url: String,
    /// Its title now: a started card keeps its own.
    pub title: String,
    /// `open` or `closed` on GitHub; the state's name on Linear.
    pub state: String,
    /// Closed upstream while the card was at work.
    pub closed: bool,
    /// From a source, rather than added by hand.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<Uuid>,
}

/// An issue a search found, to add as a card.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct IssueHit {
    pub issue: IssueRef,
    pub key: String,
    pub title: String,
    pub url: String,
}

/// `POST …/cards/{card}/issue`: close or reopen its issue.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct SetIssueState {
    /// A GitHub issue: open or closed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub open: Option<bool>,
    /// A Linear issue: its team's workflow state's ID.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<String>,
}

/// Something about a board for you (docs/board-automation.md §7).
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct BoardNotice {
    pub id: Uuid,
    /// `review`, `changes`, `step_failed`, `blocked`, `trigger_failed`,
    /// `trigger_skipped`, `trigger_disabled` or `source_failed`.
    pub kind: String,
    pub title: String,
    pub body: String,
    /// A path in the app.
    pub link: String,
    pub project: Uuid,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub card: Option<Uuid>,
    #[serde(with = "time::serde::rfc3339")]
    #[schema(value_type = String, format = DateTime)]
    pub created_at: OffsetDateTime,
}

/// Which board notices you hear; what's left out of a change stays.
#[derive(Debug, Clone, Default, Serialize, Deserialize, ToSchema)]
pub struct BoardNoticeSettings {
    /// Reviews waiting on you at gates that name you.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review: Option<bool>,
    /// Reviews waiting at gates any editor may pass (off by default).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review_any: Option<bool>,
    /// Changes requested on cards you moved in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub changes: Option<bool>,
    /// Steps of cards you moved in failing, or their agents saying they're blocked.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub step: Option<bool>,
    /// Your triggers failing, skipped five times, or turned off.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trigger: Option<bool>,
    /// Your sources failing to sync.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<bool>,
}
