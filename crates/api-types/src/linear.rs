//! Linear (docs/board-automation.md §10.2): an org's Linear workspaces,
//! each connected through a Linear app of its own, and the teams a project
//! uses. Nothing here carries a secret, except what an admin sends in.

use serde::{Deserialize, Serialize};
use time::OffsetDateTime;
use utoipa::ToSchema;
use uuid::Uuid;

/// How a workspace's issue changes reach the cluster.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum LinearWebhook {
    /// The app registered its webhook (it has `admin`).
    Registered,
    /// One added in Linear by hand, its signing secret pasted.
    Manual,
    /// None: sources poll.
    None,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct LinearWorkspace {
    pub id: Uuid,
    pub name: String,
    pub url_key: String,
    pub client_id: String,
    pub webhook: LinearWebhook,
    /// Where Linear sends webhooks, with the tunnel on: to add by hand
    /// when the app couldn't register one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub webhook_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub connected_by: Option<String>,
    #[serde(with = "time::serde::rfc3339")]
    #[schema(value_type = String, format = DateTime)]
    pub connected_at: OffsetDateTime,
}

/// Connect a workspace through a Linear OAuth app made for it, with client
/// credentials turned on: the app acts as itself, never as a person.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct ConnectLinear {
    pub client_id: String,
    pub client_secret: String,
}

/// A webhook added in Linear by hand: its signing secret.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct LinearWebhookSecret {
    pub secret: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct LinearTeam {
    pub id: String,
    /// `ENG`.
    pub key: String,
    pub name: String,
    pub workspace: Uuid,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct AddLinearTeam {
    pub workspace: Uuid,
    /// Its ID or key.
    pub team: String,
}

/// A team's workflow state.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct LinearState {
    pub id: String,
    pub name: String,
    /// `triage`, `backlog`, `unstarted`, `started`, `completed` or `canceled`.
    pub kind: String,
}
