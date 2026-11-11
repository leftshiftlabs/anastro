//! Orgs, projects, members, service accounts and audit records (§18).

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
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
}

/// A project's shared notes (§15.3): one rich-text document, TipTap's
/// (ProseMirror's) JSON, that its members keep in the Notes tab.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct ProjectNotes {
    /// The document; an empty one before the first save.
    #[schema(value_type = Object)]
    pub content: serde_json::Value,
    /// Counts saves: 0 before the first.
    pub version: i64,
    /// Who saved last, by name.
    pub updated_by: Option<String>,
    #[serde(with = "time::serde::rfc3339::option")]
    #[schema(value_type = Option<String>, format = DateTime)]
    pub updated_at: Option<OffsetDateTime>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct SaveProjectNotes {
    #[schema(value_type = Object)]
    pub content: serde_json::Value,
    /// The version it was edited from; a save over a later one is a 409.
    pub version: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct CreateProject {
    /// The org's ID or name.
    pub org: String,
    /// Lowercase letters, digits and dashes; unique in the org.
    pub name: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct RenameProject {
    pub name: String,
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

#[derive(Debug, Clone, Default, Serialize, Deserialize, ToSchema)]
pub struct CreateServiceAccountToken {
    /// How long the token lasts: default an hour, at most a day.
    pub ttl_seconds: Option<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct ServiceAccountToken {
    /// A bearer token (`Authorization: Bearer …`). Shown once; only its hash
    /// is kept.
    pub token: String,
    #[serde(with = "time::serde::rfc3339")]
    pub expires_at: OffsetDateTime,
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
