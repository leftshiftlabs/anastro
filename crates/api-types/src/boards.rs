//! A project's boards (docs/boards.md): shared columns of cards, each card a
//! thread or a draft of one, and columns with steps that hand each card
//! entering them to its thread's agent.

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
    pub id: Uuid,
    pub name: String,
    /// 0 first.
    pub position: i32,
    /// How many cards it has.
    pub cards: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub step: Option<Step>,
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
}

fn present<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<Option<Step>>, D::Error> {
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
}

/// A card after a change that may have run its column's step.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct CardChanged {
    pub card: Card,
    /// Why the column's step couldn't be sent; the card moved all the same.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub step_error: Option<String>,
}
