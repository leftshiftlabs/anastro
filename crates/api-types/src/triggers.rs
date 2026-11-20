//! Triggers (docs/board-automation.md §9): schedules, webhooks and GitHub
//! events that make a card, message a thread, or run a thread off the
//! board, acting as their creator.

use serde::{Deserialize, Serialize};
use time::OffsetDateTime;
use utoipa::ToSchema;
use uuid::Uuid;

use crate::inference::Effort;
use crate::threads::ThreadAccess;

/// How a webhook's sender proves it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum WebhookAuth {
    /// A header holding the trigger's secret.
    #[default]
    Secret,
    /// `sha256=<hex>` of the body, keyed with the secret.
    Hmac,
}

/// A condition on a webhook's body: the value at `path` (dotted: `a.b.0`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct BodyFilter {
    pub path: String,
    pub op: FilterOp,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<serde_json::Value>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum FilterOp {
    Eq,
    Ne,
    /// One of `value`'s items.
    In,
    Exists,
    /// A string containing `value`, or an array with it.
    Contains,
}

/// A GitHub event on the project's repositories.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum GithubEvent {
    /// A pull request opened (not by Anastro).
    PullRequestOpened,
    /// A check suite on a pull request concluded `failure`.
    CheckFailed,
    /// A review or review comment on a pull request (not by the app).
    ReviewComment,
    /// A push to a branch (webhooks only).
    Push,
}

/// What fires a trigger.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TriggerOn {
    /// A five-field cron expression, or `every 15m`.
    Schedule {
        schedule: String,
        /// An IANA time zone; UTC by default.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tz: Option<String>,
    },
    /// `POST https://<hooks hostname>/hooks/triggers/{id}`.
    Webhook {
        #[serde(default)]
        auth: WebhookAuth,
        /// The header with the secret or signature: `X-Anastro-Secret` or
        /// `X-Anastro-Signature` by default.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        header: Option<String>,
        /// A body path holding a delivery ID; `X-Anastro-Delivery` otherwise.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        delivery: Option<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        filters: Vec<BodyFilter>,
    },
    Github {
        event: GithubEvent,
        /// One of the project's repositories; all of them without one.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        repo: Option<String>,
        /// Pull requests into this base branch.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        base: Option<String>,
        /// Pull requests with all these labels.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        labels: Vec<String>,
        /// By this GitHub login.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        author: Option<String>,
        /// Draft pull requests too.
        #[serde(default)]
        drafts: bool,
        /// For `check_failed`: only these checks.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        checks: Vec<String>,
        /// For `push`: branches matching this (`*` any characters).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        branch: Option<String>,
    },
}

/// What a trigger does. Titles, descriptions and prompts are templates
/// with `{{…}}` paths; values from outside go into prompts fenced as data.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TriggerAction {
    /// A card on a board: its column's step runs, or it waits as a draft.
    Card {
        /// The board's ID or name.
        board: String,
        /// A column's ID or name; the first column by default.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        column: Option<String>,
        title: String,
        #[serde(default)]
        description: String,
    },
    /// A prompt queued to one thread, or to the pull request's thread.
    Message {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        thread: Option<Uuid>,
        /// For GitHub pull request events: the thread the pull request is linked to.
        #[serde(default)]
        pull_request_thread: bool,
        prompt: String,
    },
    /// A thread of the project, off the board.
    Run {
        title: String,
        prompt: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        effort: Option<Effort>,
        /// Supervised by default, since what fires it comes from outside.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        access: Option<ThreadAccess>,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct Trigger {
    pub id: Uuid,
    pub name: String,
    pub on: TriggerOn,
    pub action: TriggerAction,
    pub max_running: i32,
    pub enabled: bool,
    /// Whom its threads act as.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_by: Option<String>,
    /// For a webhook: where to send it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// For a schedule: its next run.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "time::serde::rfc3339::option"
    )]
    #[schema(value_type = Option<String>, format = DateTime)]
    pub next_at: Option<OffsetDateTime>,
    #[serde(with = "time::serde::rfc3339")]
    #[schema(value_type = String, format = DateTime)]
    pub created_at: OffsetDateTime,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct NewTrigger {
    pub name: String,
    pub on: TriggerOn,
    pub action: TriggerAction,
    /// 1 by default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_running: Option<i32>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, ToSchema)]
pub struct UpdateTrigger {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on: Option<TriggerOn>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action: Option<TriggerAction>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_running: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    /// Make its threads act as you from now on; recorded.
    #[serde(default)]
    pub take_over: bool,
}

/// A trigger made, with a webhook's secret: shown this once.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct TriggerCreated {
    pub trigger: Trigger,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub secret: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct TriggerSecret {
    pub secret: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum RunOutcome {
    Started,
    /// `max_running` runs were at work.
    Skipped,
    /// A webhook's body didn't match its filters.
    Filtered,
    Failed,
}

/// One firing.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct TriggerRun {
    pub id: Uuid,
    #[serde(with = "time::serde::rfc3339")]
    #[schema(value_type = String, format = DateTime)]
    pub at: OffsetDateTime,
    /// `schedule`, `webhook`, `github` or `manual`.
    pub fired_by: String,
    pub outcome: RunOutcome,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub card: Option<Uuid>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread: Option<Uuid>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// `POST …/triggers/{id}/run`: fire it by hand, with a test body for a webhook.
#[derive(Debug, Clone, Default, Serialize, Deserialize, ToSchema)]
pub struct RunTrigger {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body: Option<serde_json::Value>,
}
