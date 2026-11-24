//! Orgs, projects, members, service accounts, the cluster's users and audit
//! records (§18).

use serde::{Deserialize, Serialize};
use time::OffsetDateTime;
use utoipa::ToSchema;
use uuid::Uuid;

/// A role in an org (§18.5).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum OrgRole {
    Owner,
    Admin,
    Member,
    Viewer,
}

/// A role in a project (§18.5).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ProjectRole {
    Owner,
    Editor,
    Viewer,
}

impl OrgRole {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Owner => "owner",
            Self::Admin => "admin",
            Self::Member => "member",
            Self::Viewer => "viewer",
        }
    }
}

impl ProjectRole {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Owner => "owner",
            Self::Editor => "editor",
            Self::Viewer => "viewer",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct Org {
    pub id: Uuid,
    pub name: String,
    /// Every user has one personal org, which only they belong to (§18.8).
    pub personal: bool,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
    /// The caller's role in it, when they have one.
    pub role: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct CreateOrg {
    /// Lowercase letters, digits and dashes; unique in the cluster.
    pub name: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct RenameOrg {
    pub name: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct Member {
    pub user_id: Uuid,
    pub name: String,
    pub role: String,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct SetOrgRole {
    pub role: OrgRole,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct SetProjectRole {
    pub role: ProjectRole,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct Project {
    pub id: Uuid,
    pub org_id: Uuid,
    pub name: String,
    /// What the UI shows: as people typed it, or `name` when they didn't.
    #[serde(default)]
    #[schema(required = true)]
    pub display_name: String,
    /// Present for the automatic scope holding this user's one-off threads.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub one_off_for: Option<Uuid>,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
    /// Boards are on (docs/boards.md §2); off by default.
    #[serde(default)]
    pub boards: bool,
}

/// What `PATCH /v1/projects/{project}/settings` changes; what's left out stays.
#[derive(Debug, Clone, Default, Serialize, Deserialize, ToSchema)]
pub struct ProjectSettings {
    /// Turn boards on or off (docs/boards.md §2).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub boards: Option<bool>,
}

/// A project's shared notes (§15.3), as Markdown: what the project's agents
/// read when it lets them. People edit them live (`…/notes/live`).
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct ProjectNotes {
    pub text: String,
    /// The project's agents may read them (off until someone turns it on).
    pub agent_access: bool,
    /// The caller may edit them, and decide `agent_access`: a project editor.
    #[serde(default)]
    pub can_edit: bool,
    /// Who edited last, by name.
    pub updated_by: Option<String>,
    #[serde(with = "time::serde::rfc3339::option")]
    #[schema(value_type = Option<String>, format = DateTime)]
    pub updated_at: Option<OffsetDateTime>,
}

/// `PATCH /v1/projects/{project}/notes`.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct NotesSettings {
    pub agent_access: bool,
}

/// Whether agents inside the project's machines may call the inference
/// gateway with a machine token (§17.4): `OPENAI_API_KEY` and
/// `ANTHROPIC_API_KEY` in their environment, and the base URLs beside them.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct ProjectInference {
    /// The project lets its machines have machine tokens (off until an
    /// owner turns it on).
    pub machine_tokens: bool,
    /// The cluster allows machine tokens at all
    /// (`inference.policy.allow_machine_tokens`); without it the project's
    /// setting does nothing.
    pub cluster_allows: bool,
    /// The caller may change `machine_tokens`: a project owner.
    #[serde(default)]
    pub can_edit: bool,
}

/// `PATCH /v1/projects/{project}/inference`.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct ProjectInferenceSettings {
    pub machine_tokens: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct CreateProject {
    /// The org's ID or name.
    pub org: String,
    /// Lowercase letters, digits and dashes; unique in the org.
    pub name: String,
    /// Capitals and spaces allowed, up to 80 characters; `name` when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct RenameProject {
    pub name: String,
    /// Absent, the project shows `name` again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct ServiceAccount {
    pub id: Uuid,
    pub org_id: Uuid,
    /// Set when it belongs to one project rather than the org.
    pub project_id: Option<Uuid>,
    pub name: String,
    /// An org role, or a project role when it belongs to a project.
    pub role: String,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct CreateOrgServiceAccount {
    pub name: String,
    pub role: OrgRole,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct CreateProjectServiceAccount {
    pub name: String,
    pub role: ProjectRole,
}

/// An audit record (§18.7), or a change it records: an event (§6.7).
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct AuditEvent {
    pub id: i64,
    /// `audit.request` for a request; `org.member.added`, ... for a change.
    #[serde(rename = "type")]
    pub type_: String,
    /// Who acted (`user:<id>`), or what changed (`org:<id>`).
    pub subject: String,
    #[schema(value_type = Object)]
    pub payload: serde_json::Value,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
}

/// A role in the whole cluster (§18.5).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub enum ClusterRole {
    #[serde(rename = "cluster:admin")]
    Admin,
    #[serde(rename = "cluster:operator")]
    Operator,
    #[serde(rename = "cluster:viewer")]
    Viewer,
}

impl ClusterRole {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Admin => "cluster:admin",
            Self::Operator => "cluster:operator",
            Self::Viewer => "cluster:viewer",
        }
    }
}

/// A user, as cluster admins see them (§18.1).
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct User {
    pub id: Uuid,
    pub name: String,
    /// The email they were invited at.
    pub email: Option<String>,
    pub cluster_role: Option<String>,
    /// Set while they're disabled: they keep their history but can't
    /// authenticate.
    #[serde(with = "time::serde::rfc3339::option")]
    pub disabled_at: Option<OffsetDateTime>,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct SetClusterRole {
    /// None takes their cluster role away.
    pub cluster_role: Option<ClusterRole>,
}
