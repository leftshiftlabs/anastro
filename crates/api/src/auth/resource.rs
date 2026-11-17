//! Steps 2 and 3 of every decision (§18.5): resolve the resource a request
//! names to the project and org it belongs to, and find the roles the caller
//! holds there.
//!
//! Operations say which resource they act on with `x-resource` next to their
//! `x-roles` (§5.3), and the gate does both steps before Cedar decides:
//!
//! ```text
//! extensions(
//!     ("x-roles" = json!(["project:editor"])),
//!     ("x-resource" = json!({ "kind": "machine", "path": "id" })),
//! )
//! ```
//!
//! The key comes from a path parameter (`path`), a query parameter (`query`)
//! or a top-level field of the JSON body (`body`). The handler then finds the
//! [`Resource`] and the caller's [`Access`] in its request extensions. Handlers
//! that touch a second resource (attaching a machine to a thread) check it with
//! [`require`]; list endpoints with an optional scope filter with
//! [`visible_projects`].

use std::fmt;
use std::str::FromStr;

use anastro_db::Db;
use anastro_db::orgs::{self, Project, Viewer};
use axum::http::StatusCode;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::Principal;
use crate::ApiError;

/// What an `x-resource` can name. Every kind belongs to an org; all but `Org`
/// can belong to a project, whose roles then apply too.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Org,
    Project,
    /// Belongs to its org, or to one of its projects.
    ServiceAccount,
    /// `machines.machines (id uuid, project_id uuid)` (§6.6).
    Machine,
    /// `threads.threads (id uuid, project_id uuid)` (§6.6).
    Thread,
}

impl Kind {
    pub const ALL: [Kind; 5] = [
        Kind::Org,
        Kind::Project,
        Kind::ServiceAccount,
        Kind::Machine,
        Kind::Thread,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Kind::Org => "org",
            Kind::Project => "project",
            Kind::ServiceAccount => "service_account",
            Kind::Machine => "machine",
            Kind::Thread => "thread",
        }
    }

    /// The Cedar entity type of resources of this kind.
    pub fn entity_type(self) -> &'static str {
        match self {
            Kind::Org => "Org",
            Kind::Project => "Project",
            Kind::ServiceAccount => "ServiceAccount",
            Kind::Machine => "Machine",
            Kind::Thread => "Thread",
        }
    }

    /// Whether project roles can apply to it.
    pub fn in_project(self) -> bool {
        self != Kind::Org
    }

    /// `(id, org, project, assistant_of)` of the resource with ID `$1`.
    /// Adding a kind is a variant and a query here.
    fn lookup(self) -> &'static str {
        match self {
            Kind::Org => "select id, id, null::uuid, null::uuid from auth.orgs where id = $1",
            Kind::Project => "select id, org_id, id, null::uuid from auth.projects where id = $1",
            Kind::ServiceAccount => {
                "select id, org_id, project_id, null::uuid from auth.service_accounts where id = $1"
            }
            Kind::Machine => {
                "select m.id, p.org_id, m.project_id, null::uuid from machines.machines m \
                 join auth.projects p on p.id = m.project_id where m.id = $1"
            }
            Kind::Thread => {
                "select t.id, p.org_id, t.project_id, \
                   case when t.kind <> 'thread' then t.acting_as end from threads.threads t \
                 join auth.projects p on p.id = t.project_id where t.id = $1"
            }
        }
    }
}

impl fmt::Display for Kind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

impl FromStr for Kind {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Kind::ALL
            .into_iter()
            .find(|k| k.name() == s)
            .ok_or_else(|| format!("unknown resource kind {s:?}"))
    }
}

/// A resource, and the org and project it belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Resource {
    pub kind: Kind,
    pub id: Uuid,
    pub org: Uuid,
    pub project: Option<Uuid>,
    /// For an assistant's thread, its person: no one else may reach it
    /// (docs/assistant.md §6.9).
    pub assistant_of: Option<Uuid>,
}

impl Resource {
    /// `machine:<id>`, as audit events name it.
    pub fn subject(&self) -> String {
        format!("{}:{}", self.kind, self.id)
    }
}

/// Find a resource by its ID (orgs also by name). `None` if there's no such
/// resource, including when `key` isn't an ID.
pub async fn resolve(db: &Db, kind: Kind, key: &str) -> Result<Option<Resource>, sqlx::Error> {
    let id = match (kind, key.parse::<Uuid>()) {
        (_, Ok(id)) => id,
        (Kind::Org, Err(_)) => match orgs::find_org(db, key).await? {
            Some(org) => org.id,
            None => return Ok(None),
        },
        (_, Err(_)) => return Ok(None),
    };
    let mut conn = db.read().await?;
    let row: Option<(Uuid, Uuid, Option<Uuid>, Option<Uuid>)> = sqlx::query_as(kind.lookup())
        .bind(id)
        .fetch_optional(&mut *conn)
        .await?;
    Ok(row.map(|(id, org, project, assistant_of)| Resource {
        kind,
        id,
        org,
        project,
        assistant_of,
    }))
}

/// The roles a principal holds at a resource: its role in the resource's org,
/// and in its project when it has one. Org owners and admins act as owners
/// of every project in their org (§18.5); cluster roles grant nothing here
/// (§18.8). A thread holds its acting-as user's project role, as `owner`
/// for an org owner or admin, in its own project only, and no org role
/// (§18.6).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Access {
    /// `owner`, `admin`, `member` or `viewer`.
    pub org: Option<String>,
    /// `owner`, `editor` or `viewer`.
    pub project: Option<String>,
    /// Whether the resource is in a project, so project roles apply.
    pub in_project: bool,
}

/// Each scoped role with the role it implies, as `x-roles` names them.
pub const SCOPED_ROLES: &[(&str, Option<&str>)] = &[
    ("org:owner", Some("org:admin")),
    ("org:admin", Some("org:member")),
    ("org:member", Some("org:viewer")),
    ("org:viewer", None),
    ("project:owner", Some("project:editor")),
    ("project:editor", Some("project:viewer")),
    ("project:viewer", None),
];

/// The org role that makes its holder an owner of the org's projects.
pub const ORG_ROLE_OWNING_PROJECTS: &str = "org:admin";

impl Access {
    /// Every scoped role this grants, following implications.
    pub fn roles(&self) -> Vec<&'static str> {
        let mut out = Vec::new();
        let held = [
            self.org.as_deref().map(|r| format!("org:{r}")),
            self.project
                .as_deref()
                .filter(|_| self.in_project)
                .map(|r| format!("project:{r}")),
        ];
        let mut next: Vec<&'static str> = held
            .iter()
            .flatten()
            .filter_map(|r| SCOPED_ROLES.iter().find(|(s, _)| s == r).map(|(s, _)| *s))
            .collect();
        while let Some(role) = next.pop() {
            if out.contains(&role) {
                continue;
            }
            out.push(role);
            if let Some((_, Some(implied))) = SCOPED_ROLES.iter().find(|(s, _)| *s == role) {
                next.push(implied);
            }
            if role == ORG_ROLE_OWNING_PROJECTS && self.in_project {
                next.push("project:owner");
            }
        }
        out
    }

    /// Whether this grants `role` (`project:editor`), directly or by implication.
    pub fn has(&self, role: &str) -> bool {
        self.roles().contains(&role)
    }
}

/// The roles `principal` holds at `resource`.
pub async fn access(
    db: &Db,
    principal: &Principal,
    resource: &Resource,
) -> Result<Access, sqlx::Error> {
    let in_project = resource.project.is_some();
    if principal
        .api_key()
        .is_some_and(|t| !t.reaches(resource.project))
    {
        return Ok(Access {
            in_project,
            ..Access::default()
        });
    }
    match principal {
        Principal::User { id, .. } => {
            let org = orgs::org_role(db, resource.org, *id).await?;
            let project = match resource.project {
                Some(p) => orgs::project_role(db, p, *id).await?,
                None => None,
            };
            Ok(Access {
                org,
                project,
                in_project,
            })
        }
        Principal::ServiceAccount {
            org, project, role, ..
        } => Ok(match project {
            None if *org == resource.org => Access {
                org: Some(role.clone()),
                project: None,
                in_project,
            },
            Some(p) if resource.project == Some(*p) => Access {
                org: None,
                project: Some(role.clone()),
                in_project,
            },
            _ => Access {
                in_project,
                ..Access::default()
            },
        }),
        Principal::Thread {
            project, acting_as, ..
        } if resource.project == Some(*project) => {
            let owns = matches!(
                orgs::org_role(db, resource.org, *acting_as)
                    .await?
                    .as_deref(),
                Some("owner" | "admin")
            );
            let project = if owns {
                Some("owner".to_owned())
            } else {
                orgs::project_role(db, *project, *acting_as).await?
            };
            Ok(Access {
                org: None,
                project,
                in_project,
            })
        }
        _ => Ok(Access {
            in_project,
            ..Access::default()
        }),
    }
}

/// Resolve `key` as a `kind` and require `role` (`project:editor`) there, for
/// a resource the gate didn't check: a second one, or one named where
/// `x-resource` can't reach. 404 if it doesn't exist, 403 without the role.
pub async fn require(
    db: &Db,
    principal: &Principal,
    kind: Kind,
    key: &str,
    role: &str,
) -> Result<(Resource, Access), ApiError> {
    let resource = resolve(db, kind, key)
        .await?
        .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, format!("no such {kind}")))?;
    let access = access(db, principal, &resource).await?;
    if !access.has(role) {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            format!("this needs {role} on {}", resource.subject()),
        ));
    }
    Ok((resource, access))
}

/// The projects `principal` can see, for list endpoints: those they're a
/// member of, and all of an org they own or administer. With `org`, that
/// org's only. A thread sees its own project, while its acting-as user
/// does; other machine principals see none.
pub async fn visible_projects(
    db: &Db,
    principal: &Principal,
    org: Option<Uuid>,
) -> Result<Vec<Project>, sqlx::Error> {
    let viewer = match principal {
        Principal::User { id, .. } => Viewer::User(*id),
        Principal::ServiceAccount {
            org, project, role, ..
        } => Viewer::ServiceAccount {
            org: *org,
            project: *project,
            role,
        },
        Principal::Thread {
            project, acting_as, ..
        } => {
            let mut seen = orgs::visible_projects(db, Viewer::User(*acting_as), org).await?;
            seen.retain(|p| p.id == *project);
            return Ok(seen);
        }
        _ => return Ok(Vec::new()),
    };
    let mut seen = orgs::visible_projects(db, viewer, org).await?;
    if let Some(t) = principal.api_key() {
        seen.retain(|p| t.reaches(Some(p.id)));
    }
    Ok(seen)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn access(org: Option<&str>, project: Option<&str>, in_project: bool) -> Access {
        Access {
            org: org.map(Into::into),
            project: project.map(Into::into),
            in_project,
        }
    }

    #[test]
    fn roles_imply_lesser_roles() {
        let a = access(Some("member"), Some("editor"), true);
        assert!(a.has("org:viewer") && a.has("org:member") && !a.has("org:admin"));
        assert!(a.has("project:viewer") && a.has("project:editor") && !a.has("project:owner"));
    }

    #[test]
    fn org_admins_own_the_orgs_projects() {
        let a = access(Some("admin"), None, true);
        assert!(a.has("project:owner") && a.has("project:viewer"));
        assert!(!access(Some("admin"), None, false).has("project:owner"));
        assert!(!access(Some("member"), None, true).has("project:viewer"));
    }

    #[test]
    fn project_roles_need_a_project() {
        assert!(access(None, Some("owner"), false).roles().is_empty());
    }
}
