//! Project roles for the machine API (§18.5): a machine resolves to its
//! project, and the caller's role there decides. A stand-in until the shared
//! resolver (machine → project → org, Cedar entities) replaces it: the
//! operations say `authenticated` in `x-roles` and check the project role
//! here.

use anastro_db::Db;
use axum::http::StatusCode;
use uuid::Uuid;

use crate::ApiError;
use crate::auth::Principal;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum ProjectRole {
    Viewer,
    Editor,
    Owner,
}

impl ProjectRole {
    fn parse(role: &str) -> Option<Self> {
        match role {
            "viewer" => Some(Self::Viewer),
            "editor" => Some(Self::Editor),
            "owner" => Some(Self::Owner),
            _ => None,
        }
    }
}

/// The caller's role in `project`: its project membership, or owner for the
/// org's owners and admins.
pub async fn project_role(
    db: &Db,
    principal: &Principal,
    project: Uuid,
) -> Result<Option<ProjectRole>, ApiError> {
    let Principal::User { id, .. } = principal else {
        return Ok(None);
    };
    let roles = anastro_db::machines::project_roles(db, *id, project).await?;
    Ok(roles.iter().filter_map(|r| ProjectRole::parse(r)).max())
}

/// Fail unless the caller holds at least `min` in `project`. A caller who
/// can't see the project at all gets 404, as if it didn't exist.
pub async fn require(
    db: &Db,
    principal: &Principal,
    project: Uuid,
    min: ProjectRole,
    what: &str,
) -> Result<ProjectRole, ApiError> {
    match project_role(db, principal, project).await? {
        Some(role) if role >= min => Ok(role),
        Some(_) => Err(ApiError::new(
            StatusCode::FORBIDDEN,
            format!("you need {min:?} on the project to {what}").to_lowercase(),
        )),
        None => Err(ApiError::new(
            StatusCode::NOT_FOUND,
            "no such machine or project",
        )),
    }
}

/// Projects the caller can see.
pub async fn visible_projects(db: &Db, principal: &Principal) -> Result<Vec<Uuid>, ApiError> {
    let Principal::User { id, .. } = principal else {
        return Ok(Vec::new());
    };
    Ok(anastro_db::machines::visible_projects(db, *id).await?)
}
