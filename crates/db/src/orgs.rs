//! Orgs, projects, their members, and service accounts (`auth` schema, §18.1,
//! §18.8). Every change is an event (§6.7) carrying the org it happened in, so
//! an org's audit log is a filter on `payload->>'org'` (§18.7).

use serde_json::json;
use sqlx::{Postgres, Transaction};
use time::OffsetDateTime;
use uuid::Uuid;

use crate::{Db, emit_event};

pub const ORG_ROLES: [&str; 4] = ["owner", "admin", "member", "viewer"];
pub const PROJECT_ROLES: [&str; 3] = ["owner", "editor", "viewer"];

/// How much an org role can do, for "no granting above your own role".
pub fn org_rank(role: &str) -> usize {
    ORG_ROLES.len()
        - ORG_ROLES
            .iter()
            .position(|r| *r == role)
            .unwrap_or(ORG_ROLES.len())
}

pub fn project_rank(role: &str) -> usize {
    PROJECT_ROLES.len()
        - PROJECT_ROLES
            .iter()
            .position(|r| *r == role)
            .unwrap_or(PROJECT_ROLES.len())
}

#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct Org {
    pub id: Uuid,
    pub name: String,
    /// The user whose personal org this is.
    pub personal_of: Option<Uuid>,
    pub created_at: OffsetDateTime,
}

#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct Project {
    pub id: Uuid,
    pub org_id: Uuid,
    pub name: String,
    pub display_name: Option<String>,
    pub one_off_for: Option<Uuid>,
    pub created_at: OffsetDateTime,
    /// Boards are on (docs/boards.md §2).
    pub boards: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct Member {
    pub user_id: Uuid,
    pub name: String,
    pub role: String,
    pub created_at: OffsetDateTime,
}

#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct ServiceAccount {
    pub id: Uuid,
    pub org_id: Uuid,
    pub project_id: Option<Uuid>,
    pub name: String,
    pub role: String,
    pub created_at: OffsetDateTime,
    pub disabled_at: Option<OffsetDateTime>,
}

/// A user's personal org, named after them, created with their account (§18.8).
pub async fn create_personal_org(
    tx: &mut Transaction<'_, Postgres>,
    user_id: Uuid,
    user_name: &str,
) -> Result<Uuid, sqlx::Error> {
    let slug = slug(user_name);
    let suffixed = format!("{slug}-{}", &user_id.simple().to_string()[..6]);
    for name in [slug.as_str(), suffixed.as_str()] {
        let id = Uuid::now_v7();
        let inserted = sqlx::query(
            "insert into auth.orgs (id, name, personal_of) values ($1, $2, $3) \
             on conflict (name) do nothing",
        )
        .bind(id)
        .bind(name)
        .bind(user_id)
        .execute(&mut **tx)
        .await?
        .rows_affected();
        if inserted == 1 {
            add_org_member(tx, id, user_id, "owner").await?;
            emit_event(
                &mut **tx,
                "org.created",
                &format!("org:{id}"),
                json!({ "org": id, "name": name, "personal_of": user_id }),
            )
            .await?;
            return Ok(id);
        }
    }
    Err(sqlx::Error::Protocol(format!(
        "no free personal org name for {user_name:?}"
    )))
}

/// An org name from anything: lowercase letters, digits and single dashes.
pub fn slug(name: &str) -> String {
    let mut out = String::new();
    for c in name.chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c.to_ascii_lowercase());
        } else if !out.is_empty() && !out.ends_with('-') {
            out.push('-');
        }
    }
    let mut out: String = out.trim_end_matches('-').chars().take(32).collect();
    while out.ends_with('-') {
        out.pop();
    }
    if out.is_empty() { "user".into() } else { out }
}

pub(crate) async fn add_org_member(
    tx: &mut Transaction<'_, Postgres>,
    org: Uuid,
    user: Uuid,
    role: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query("insert into auth.org_members (org_id, user_id, role) values ($1, $2, $3)")
        .bind(org)
        .bind(user)
        .bind(role)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Created<T> {
    Created(T),
    NameTaken,
}

/// A shared org, owned by `owner`.
pub async fn create_org(db: &Db, name: &str, owner: Uuid) -> Result<Created<Org>, sqlx::Error> {
    let mut conn = db.write().await?;
    let mut tx = conn.begin().await?;
    let org: Option<Org> = sqlx::query_as(
        "insert into auth.orgs (id, name) values ($1, $2) on conflict (name) do nothing \
         returning id, name, personal_of, created_at",
    )
    .bind(Uuid::now_v7())
    .bind(name)
    .fetch_optional(&mut *tx)
    .await?;
    let Some(org) = org else {
        return Ok(Created::NameTaken);
    };
    add_org_member(&mut tx, org.id, owner, "owner").await?;
    emit_event(
        &mut *tx,
        "org.created",
        &format!("org:{}", org.id),
        json!({ "org": org.id, "name": name, "by": format!("user:{owner}") }),
    )
    .await?;
    tx.commit().await?;
    Ok(Created::Created(org))
}

/// An org by ID, or by name.
pub async fn find_org(db: &Db, key: &str) -> Result<Option<Org>, sqlx::Error> {
    let mut conn = db.read().await?;
    match key.parse::<Uuid>() {
        Ok(id) => {
            sqlx::query_as("select id, name, personal_of, created_at from auth.orgs where id = $1")
                .bind(id)
                .fetch_optional(&mut *conn)
                .await
        }
        Err(_) => {
            sqlx::query_as(
                "select id, name, personal_of, created_at from auth.orgs where name = $1",
            )
            .bind(key)
            .fetch_optional(&mut *conn)
            .await
        }
    }
}

/// Every org, for cluster admins: metadata only (§18.8).
pub async fn list_orgs(db: &Db) -> Result<Vec<Org>, sqlx::Error> {
    let mut conn = db.read().await?;
    sqlx::query_as("select id, name, personal_of, created_at from auth.orgs order by name")
        .fetch_all(&mut *conn)
        .await
}

/// The orgs a user belongs to, with their role in each.
pub async fn user_orgs(db: &Db, user: Uuid) -> Result<Vec<(Org, String)>, sqlx::Error> {
    let mut conn = db.read().await?;
    let rows: Vec<(Uuid, String, Option<Uuid>, OffsetDateTime, String)> = sqlx::query_as(
        "select o.id, o.name, o.personal_of, o.created_at, m.role from auth.orgs o \
         join auth.org_members m on m.org_id = o.id where m.user_id = $1 \
         order by o.personal_of is null, o.name",
    )
    .bind(user)
    .fetch_all(&mut *conn)
    .await?;
    Ok(rows
        .into_iter()
        .map(|(id, name, personal_of, created_at, role)| {
            (
                Org {
                    id,
                    name,
                    personal_of,
                    created_at,
                },
                role,
            )
        })
        .collect())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Rename {
    Renamed,
    NameTaken,
    NotFound,
}

pub async fn rename_org(db: &Db, org: Uuid, name: &str, by: &str) -> Result<Rename, sqlx::Error> {
    let mut conn = db.write().await?;
    let mut tx = conn.begin().await?;
    match sqlx::query("update auth.orgs set name = $2 where id = $1")
        .bind(org)
        .bind(name)
        .execute(&mut *tx)
        .await
    {
        Ok(r) if r.rows_affected() == 1 => {}
        Ok(_) => return Ok(Rename::NotFound),
        Err(e) if unique_violation(&e) => return Ok(Rename::NameTaken),
        Err(e) => return Err(e),
    }
    emit_event(
        &mut *tx,
        "org.renamed",
        &format!("org:{org}"),
        json!({ "org": org, "name": name, "by": by }),
    )
    .await?;
    tx.commit().await?;
    Ok(Rename::Renamed)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Delete {
    Deleted,
    NotFound,
    /// Personal orgs go with their user.
    Personal,
    /// Something outside the `auth` schema still belongs to it (machines not
    /// yet destroyed, ...), and holds it with a foreign key.
    InUse,
    /// Something of the org's appeared, or another transaction held what it
    /// took, while it was being deleted: try again.
    Changed,
}

/// Delete a shared org with its projects, members and DWFS state (§18.8).
/// Its KEK is shredded in the same transaction, so `keyd` unwraps nothing of
/// its workspaces from then on (a reader already holding keys or temporary
/// store credentials keeps them until they expire, and a point-in-time
/// restore to before it brings the KEK back); GC deletes its objects
/// (`o/<org>/`) once `delete_after` has passed (`dwfs.deleted_orgs`).
/// Machines not yet destroyed refuse it.
pub async fn delete_org(db: &Db, org: Uuid, by: &str) -> Result<Delete, sqlx::Error> {
    match try_delete_org(db, org, by).await {
        Err(e) if foreign_key_violation(&e) || retryable(&e) => {
            let mut conn = db.read().await?;
            let machines: bool = sqlx::query_scalar(
                "select exists (select from machines.machines m join auth.projects p \
                   on p.id = m.project_id where p.org_id = $1 and m.state <> 'destroyed')",
            )
            .bind(org)
            .fetch_one(&mut *conn)
            .await?;
            Ok(if machines {
                Delete::InUse
            } else {
                Delete::Changed
            })
        }
        other => other,
    }
}

async fn try_delete_org(db: &Db, org: Uuid, by: &str) -> Result<Delete, sqlx::Error> {
    let mut conn = db.write().await?;
    let mut tx = conn.begin().await?;
    let row: Option<(Option<Uuid>, String)> =
        sqlx::query_as("select personal_of, name from auth.orgs where id = $1 for update")
            .bind(org)
            .fetch_optional(&mut *tx)
            .await?;
    let Some((personal_of, name)) = row else {
        return Ok(Delete::NotFound);
    };
    if personal_of.is_some() {
        return Ok(Delete::Personal);
    }
    forget_org(&mut tx, org).await?;
    let shredded = sqlx::query(
        "update keyd.org_keks set sealed = null, shredded_at = now() \
          where org_id = $1 and shredded_at is null",
    )
    .bind(org)
    .execute(&mut *tx)
    .await?
    .rows_affected()
        == 1;
    if shredded {
        emit_event(
            &mut *tx,
            "key.kek_shredded",
            &format!("org:{org}"),
            json!({ "by": by, "org_deleted": true }),
        )
        .await?;
    }
    sqlx::query("delete from auth.orgs where id = $1")
        .bind(org)
        .execute(&mut *tx)
        .await?;
    sqlx::query("insert into dwfs.deleted_orgs (org_id) values ($1) on conflict do nothing")
        .bind(org)
        .execute(&mut *tx)
        .await?;
    emit_event(
        &mut *tx,
        "org.deleted",
        &format!("org:{org}"),
        json!({ "org": org, "name": name, "by": by }),
    )
    .await?;
    tx.commit().await?;
    Ok(Delete::Deleted)
}

/// What holds a deleted org: its projects (a machine not yet destroyed
/// refuses them, with a foreign key; destroyed ones stay as history and
/// would hold it forever), then its DWFS catalog, children first.
async fn forget_org(tx: &mut sqlx::PgConnection, org: Uuid) -> Result<(), sqlx::Error> {
    sqlx::query(
        "delete from dwfs.workstation_mounts w using machines.machines m, auth.projects p \
         where w.machine_id = m.id and m.project_id = p.id and p.org_id = $1 \
           and m.state = 'destroyed'",
    )
    .bind(org)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "delete from machines.machines m using auth.projects p \
         where m.project_id = p.id and p.org_id = $1 and m.state = 'destroyed'",
    )
    .bind(org)
    .execute(&mut *tx)
    .await?;
    sqlx::query("delete from auth.projects where org_id = $1")
        .bind(org)
        .execute(&mut *tx)
        .await?;
    for sql in [
        "delete from dwfs.leases where org_id = $1",
        "delete from dwfs.retain_sets r using dwfs.workspaces w \
          where r.workspace_id = w.id and w.org_id = $1",
        "delete from dwfs.usage where org_id = $1",
        // Their locations go with them.
        "delete from dwfs.packs where org_id = $1",
        // Their pins, manifest entries and hints go with them; branches'
        // heads become null.
        "delete from dwfs.snapshots where org_id = $1",
        "delete from dwfs.branches b using dwfs.workspaces w \
          where b.workspace_id = w.id and w.org_id = $1",
        // Their grants go with them.
        "delete from dwfs.workspaces where org_id = $1",
        "delete from dwfs.lineages where org_id = $1",
        "delete from dwfs.orgs where org_id = $1",
    ] {
        sqlx::query(sql).bind(org).execute(&mut *tx).await?;
    }
    Ok(())
}

pub async fn org_members(db: &Db, org: Uuid) -> Result<Vec<Member>, sqlx::Error> {
    let mut conn = db.read().await?;
    sqlx::query_as(
        "select m.user_id, u.name, m.role, m.created_at from auth.org_members m \
         join auth.users u on u.id = m.user_id where m.org_id = $1 order by u.name",
    )
    .bind(org)
    .fetch_all(&mut *conn)
    .await
}

pub async fn org_role(db: &Db, org: Uuid, user: Uuid) -> Result<Option<String>, sqlx::Error> {
    let mut conn = db.read().await?;
    sqlx::query_scalar("select role from auth.org_members where org_id = $1 and user_id = $2")
        .bind(org)
        .bind(user)
        .fetch_optional(&mut *conn)
        .await
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SetMember {
    Added,
    Changed {
        from: String,
    },
    Unchanged,
    NotFound,
    /// A personal org has its owner as its only member.
    Personal,
    /// The change would leave the org without an owner.
    LastOwner,
    /// Project members must be in the project's org.
    NotInOrg,
}

/// Add `user` to an org with `role`, or change their role.
pub async fn set_org_member(
    db: &Db,
    org: Uuid,
    user: Uuid,
    role: &str,
    by: &str,
) -> Result<SetMember, sqlx::Error> {
    let mut conn = db.write().await?;
    let mut tx = conn.begin().await?;
    let Some(personal) = lock_org(&mut tx, org).await? else {
        return Ok(SetMember::NotFound);
    };
    let current: Option<String> =
        sqlx::query_scalar("select role from auth.org_members where org_id = $1 and user_id = $2")
            .bind(org)
            .bind(user)
            .fetch_optional(&mut *tx)
            .await?;
    if personal && current.is_none() {
        return Ok(SetMember::Personal);
    }
    let outcome = match current {
        Some(from) if from == role => return Ok(SetMember::Unchanged),
        Some(from) => {
            if from == "owner" && owners(&mut tx, org).await? <= 1 {
                return Ok(SetMember::LastOwner);
            }
            sqlx::query("update auth.org_members set role = $3 where org_id = $1 and user_id = $2")
                .bind(org)
                .bind(user)
                .bind(role)
                .execute(&mut *tx)
                .await?;
            SetMember::Changed { from }
        }
        None => {
            let (exists,): (bool,) =
                sqlx::query_as("select exists (select 1 from auth.users where id = $1)")
                    .bind(user)
                    .fetch_one(&mut *tx)
                    .await?;
            if !exists {
                return Ok(SetMember::NotFound);
            }
            add_org_member(&mut tx, org, user, role).await?;
            SetMember::Added
        }
    };
    let (type_, from) = match &outcome {
        SetMember::Changed { from } => ("org.member.role_changed", Some(from.clone())),
        _ => ("org.member.added", None),
    };
    emit_event(
        &mut *tx,
        type_,
        &format!("org:{org}"),
        json!({ "org": org, "user": user, "role": role, "from": from, "by": by }),
    )
    .await?;
    tx.commit().await?;
    Ok(outcome)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Remove {
    Removed,
    NotMember,
    LastOwner,
}

/// Remove `user` from an org, and from every project in it.
pub async fn remove_org_member(
    db: &Db,
    org: Uuid,
    user: Uuid,
    by: &str,
) -> Result<Remove, sqlx::Error> {
    let mut conn = db.write().await?;
    let mut tx = conn.begin().await?;
    if lock_org(&mut tx, org).await?.is_none() {
        return Ok(Remove::NotMember);
    }
    let current: Option<String> =
        sqlx::query_scalar("select role from auth.org_members where org_id = $1 and user_id = $2")
            .bind(org)
            .bind(user)
            .fetch_optional(&mut *tx)
            .await?;
    let Some(role) = current else {
        return Ok(Remove::NotMember);
    };
    if role == "owner" && owners(&mut tx, org).await? <= 1 {
        return Ok(Remove::LastOwner);
    }
    sqlx::query(
        "delete from auth.project_members where user_id = $2 \
         and project_id in (select id from auth.projects where org_id = $1)",
    )
    .bind(org)
    .bind(user)
    .execute(&mut *tx)
    .await?;
    sqlx::query("delete from auth.org_members where org_id = $1 and user_id = $2")
        .bind(org)
        .bind(user)
        .execute(&mut *tx)
        .await?;
    emit_event(
        &mut *tx,
        "org.member.removed",
        &format!("org:{org}"),
        json!({ "org": org, "user": user, "role": role, "by": by }),
    )
    .await?;
    tx.commit().await?;
    Ok(Remove::Removed)
}

/// Lock an org's row for a membership change, so two changes can't each
/// remove a different last owner. Returns whether it's personal.
async fn lock_org(
    tx: &mut Transaction<'_, Postgres>,
    org: Uuid,
) -> Result<Option<bool>, sqlx::Error> {
    sqlx::query_scalar("select personal_of is not null from auth.orgs where id = $1 for update")
        .bind(org)
        .fetch_optional(&mut **tx)
        .await
}

async fn owners(tx: &mut Transaction<'_, Postgres>, org: Uuid) -> Result<i64, sqlx::Error> {
    sqlx::query_scalar("select count(*) from auth.org_members where org_id = $1 and role = 'owner'")
        .bind(org)
        .fetch_one(&mut **tx)
        .await
}

/// A user by ID, or by name.
pub async fn find_user(db: &Db, key: &str) -> Result<Option<(Uuid, String)>, sqlx::Error> {
    let mut conn = db.read().await?;
    match key.parse::<Uuid>() {
        Ok(id) => {
            sqlx::query_as("select id, name from auth.users where id = $1")
                .bind(id)
                .fetch_optional(&mut *conn)
                .await
        }
        Err(_) => {
            sqlx::query_as("select id, name from auth.users where name = $1")
                .bind(key)
                .fetch_optional(&mut *conn)
                .await
        }
    }
}

/// A project in `org`. A user who creates it becomes its owner.
pub async fn create_project(
    db: &Db,
    org: Uuid,
    name: &str,
    display_name: Option<&str>,
    creator: Option<Uuid>,
    by: &str,
) -> Result<Created<Project>, sqlx::Error> {
    let mut conn = db.write().await?;
    let mut tx = conn.begin().await?;
    let project: Option<Project> = sqlx::query_as(
        "insert into auth.projects (id, org_id, name, display_name) values ($1, $2, $3, $4) \
         on conflict (org_id, name) do nothing \
         returning id, org_id, name, display_name, one_off_for, created_at, boards",
    )
    .bind(Uuid::now_v7())
    .bind(org)
    .bind(name)
    .bind(display_name)
    .fetch_optional(&mut *tx)
    .await?;
    let Some(project) = project else {
        return Ok(Created::NameTaken);
    };
    if let Some(user) = creator {
        sqlx::query(
            "insert into auth.project_members (project_id, user_id, role) values ($1, $2, 'owner')",
        )
        .bind(project.id)
        .bind(user)
        .execute(&mut *tx)
        .await?;
    }
    emit_event(
        &mut *tx,
        "project.created",
        &format!("project:{}", project.id),
        json!({ "org": org, "project": project.id, "name": name, "display_name": display_name, "by": by }),
    )
    .await?;
    tx.commit().await?;
    Ok(Created::Created(project))
}

/// Get or create a person's one-off scope in this org. Concurrent starts
/// share one scope and commit its owner membership with it.
pub async fn one_off_project(
    db: &Db,
    org: Uuid,
    user: Uuid,
    by: &str,
) -> Result<Project, sqlx::Error> {
    let mut conn = db.write().await?;
    let mut tx = conn.begin().await?;
    let id = Uuid::now_v7();
    let created: Option<Project> = sqlx::query_as(
        "insert into auth.projects (id, org_id, name, one_off_for) values ($1, $2, $3, $4) \
         on conflict (org_id, one_off_for) do nothing \
         returning id, org_id, name, display_name, one_off_for, created_at, boards",
    )
    .bind(id)
    .bind(org)
    .bind(format!("one-off-{id}"))
    .bind(user)
    .fetch_optional(&mut *tx)
    .await?;
    let project = match created {
        Some(project) => {
            emit_event(
                &mut *tx,
                "project.created",
                &format!("project:{}", project.id),
                json!({ "org": org, "project": project.id, "one_off_for": user, "by": by }),
            )
            .await?;
            project
        }
        None => {
            sqlx::query_as(
                "select id, org_id, name, display_name, one_off_for, created_at, boards \
                 from auth.projects where org_id = $1 and one_off_for = $2",
            )
            .bind(org)
            .bind(user)
            .fetch_one(&mut *tx)
            .await?
        }
    };
    sqlx::query(
        "insert into auth.project_members (project_id, user_id, role) values ($1, $2, 'owner') \
         on conflict (project_id, user_id) do update set role = 'owner'",
    )
    .bind(project.id)
    .bind(user)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(project)
}

pub async fn get_project(db: &Db, id: Uuid) -> Result<Option<Project>, sqlx::Error> {
    let mut conn = db.read().await?;
    sqlx::query_as(
        "select id, org_id, name, display_name, one_off_for, created_at, boards from auth.projects \
         where id = $1",
    )
    .bind(id)
    .fetch_optional(&mut *conn)
    .await
}

/// Who is asking for a list of projects.
#[derive(Debug, Clone, Copy)]
pub enum Viewer<'a> {
    User(Uuid),
    ServiceAccount {
        org: Uuid,
        project: Option<Uuid>,
        role: &'a str,
    },
}

/// The projects `viewer` can see (§18.5): those they're a member of, and every
/// project of an org they own or administer. With `org`, only that org's.
pub async fn visible_projects(
    db: &Db,
    viewer: Viewer<'_>,
    org: Option<Uuid>,
) -> Result<Vec<Project>, sqlx::Error> {
    let mut conn = db.read().await?;
    match viewer {
        Viewer::User(user) => {
            sqlx::query_as(
                "select p.id, p.org_id, p.name, p.display_name, p.one_off_for, p.created_at, p.boards from auth.projects p \
                 where ($2::uuid is null or p.org_id = $2) and (\
                   exists (select 1 from auth.project_members pm where pm.project_id = p.id and pm.user_id = $1) \
                   or exists (select 1 from auth.org_members om where om.org_id = p.org_id and om.user_id = $1 \
                              and om.role in ('owner', 'admin'))) \
                 order by p.name",
            )
            .bind(user)
            .bind(org)
            .fetch_all(&mut *conn)
            .await
        }
        Viewer::ServiceAccount {
            org: sa_org,
            project,
            role,
        } => {
            if org.is_some_and(|o| o != sa_org) {
                return Ok(Vec::new());
            }
            let all = project.is_none() && matches!(role, "owner" | "admin");
            sqlx::query_as(
                "select p.id, p.org_id, p.name, p.display_name, p.one_off_for, p.created_at, p.boards from auth.projects p \
                 where p.org_id = $1 and ($2 or p.id = $3) order by p.name",
            )
            .bind(sa_org)
            .bind(all)
            .bind(project)
            .fetch_all(&mut *conn)
            .await
        }
    }
}

/// Rename a project. Without a display name it shows its name again, so
/// the two never drift apart.
pub async fn rename_project(
    db: &Db,
    project: Uuid,
    name: &str,
    display_name: Option<&str>,
    by: &str,
) -> Result<Rename, sqlx::Error> {
    let mut conn = db.write().await?;
    let mut tx = conn.begin().await?;
    let org: Option<Uuid> = match sqlx::query_scalar(
        "update auth.projects set name = $2, display_name = $3 where id = $1 returning org_id",
    )
    .bind(project)
    .bind(name)
    .bind(display_name)
    .fetch_optional(&mut *tx)
    .await
    {
        Ok(org) => org,
        Err(e) if unique_violation(&e) => return Ok(Rename::NameTaken),
        Err(e) => return Err(e),
    };
    let Some(org) = org else {
        return Ok(Rename::NotFound);
    };
    emit_event(
        &mut *tx,
        "project.renamed",
        &format!("project:{project}"),
        json!({ "org": org, "project": project, "name": name, "display_name": display_name, "by": by }),
    )
    .await?;
    tx.commit().await?;
    Ok(Rename::Renamed)
}

/// Turn a project's boards on or off (docs/boards.md §2). False if there's no such project.
pub async fn set_project_boards(
    db: &Db,
    project: Uuid,
    on: bool,
    by: &str,
) -> Result<bool, sqlx::Error> {
    let mut conn = db.write().await?;
    let mut tx = conn.begin().await?;
    let org: Option<Uuid> =
        sqlx::query_scalar("update auth.projects set boards = $2 where id = $1 returning org_id")
            .bind(project)
            .bind(on)
            .fetch_optional(&mut *tx)
            .await?;
    let Some(org) = org else {
        return Ok(false);
    };
    emit_event(
        &mut *tx,
        "project.boards",
        &format!("project:{project}"),
        json!({ "org": org, "project": project, "on": on, "by": by }),
    )
    .await?;
    tx.commit().await?;
    Ok(true)
}

/// Whether a project's boards are on.
pub async fn project_boards(db: &Db, project: Uuid) -> Result<bool, sqlx::Error> {
    let mut conn = db.read().await?;
    Ok(
        sqlx::query_scalar::<_, bool>("select boards from auth.projects where id = $1")
            .bind(project)
            .fetch_optional(&mut *conn)
            .await?
            .unwrap_or(false),
    )
}

/// Refuse every token about `project` issued until now (§18.4): its
/// threads' and machines' tokens, and gateway tokens made for it. Running
/// threads and machines get new ones.
pub async fn revoke_project_tokens(db: &Db, project: Uuid, by: &str) -> Result<bool, sqlx::Error> {
    let mut conn = db.write().await?;
    let mut tx = conn.begin().await?;
    let org: Option<Uuid> = sqlx::query_scalar(
        "update auth.projects set revoked_before = greatest(revoked_before, now()) \
         where id = $1 returning org_id",
    )
    .bind(project)
    .fetch_optional(&mut *tx)
    .await?;
    let Some(org) = org else {
        return Ok(false);
    };
    emit_event(
        &mut *tx,
        "project.tokens_revoked",
        &format!("project:{project}"),
        json!({ "org": org, "project": project, "by": by }),
    )
    .await?;
    tx.commit().await?;
    Ok(true)
}

pub async fn delete_project(db: &Db, project: Uuid, by: &str) -> Result<Delete, sqlx::Error> {
    let mut conn = db.write().await?;
    let mut tx = conn.begin().await?;
    let row: Option<(Uuid, String)> =
        sqlx::query_as("select org_id, name from auth.projects where id = $1 for update")
            .bind(project)
            .fetch_optional(&mut *tx)
            .await?;
    let Some((org, name)) = row else {
        return Ok(Delete::NotFound);
    };
    // Destroyed machines stay as history and would hold the project forever;
    // the ones not yet destroyed still refuse it.
    sqlx::query(
        "delete from dwfs.workstation_mounts w using machines.machines m \
         where w.machine_id = m.id and m.project_id = $1 and m.state = 'destroyed'",
    )
    .bind(project)
    .execute(&mut *tx)
    .await?;
    sqlx::query("delete from machines.machines where project_id = $1 and state = 'destroyed'")
        .bind(project)
        .execute(&mut *tx)
        .await?;
    match sqlx::query("delete from auth.projects where id = $1")
        .bind(project)
        .execute(&mut *tx)
        .await
    {
        Ok(_) => {}
        Err(e) if foreign_key_violation(&e) => return Ok(Delete::InUse),
        Err(e) => return Err(e),
    }
    emit_event(
        &mut *tx,
        "project.deleted",
        &format!("project:{project}"),
        json!({ "org": org, "project": project, "name": name, "by": by }),
    )
    .await?;
    tx.commit().await?;
    Ok(Delete::Deleted)
}

pub async fn project_members(db: &Db, project: Uuid) -> Result<Vec<Member>, sqlx::Error> {
    let mut conn = db.read().await?;
    sqlx::query_as(
        "select m.user_id, u.name, m.role, m.created_at from auth.project_members m \
         join auth.users u on u.id = m.user_id where m.project_id = $1 order by u.name",
    )
    .bind(project)
    .fetch_all(&mut *conn)
    .await
}

pub async fn project_role(
    db: &Db,
    project: Uuid,
    user: Uuid,
) -> Result<Option<String>, sqlx::Error> {
    let mut conn = db.read().await?;
    sqlx::query_scalar(
        "select role from auth.project_members where project_id = $1 and user_id = $2",
    )
    .bind(project)
    .bind(user)
    .fetch_optional(&mut *conn)
    .await
}

/// Add an org member to a project with `role`, or change their role.
pub async fn set_project_member(
    db: &Db,
    project: Uuid,
    user: Uuid,
    role: &str,
    by: &str,
) -> Result<SetMember, sqlx::Error> {
    let mut conn = db.write().await?;
    let mut tx = conn.begin().await?;
    let org: Option<Uuid> =
        sqlx::query_scalar("select org_id from auth.projects where id = $1 for update")
            .bind(project)
            .fetch_optional(&mut *tx)
            .await?;
    let Some(org) = org else {
        return Ok(SetMember::NotFound);
    };
    let (in_org,): (bool,) = sqlx::query_as(
        "select exists (select 1 from auth.org_members where org_id = $1 and user_id = $2)",
    )
    .bind(org)
    .bind(user)
    .fetch_one(&mut *tx)
    .await?;
    if !in_org {
        return Ok(SetMember::NotInOrg);
    }
    let current: Option<String> = sqlx::query_scalar(
        "select role from auth.project_members where project_id = $1 and user_id = $2",
    )
    .bind(project)
    .bind(user)
    .fetch_optional(&mut *tx)
    .await?;
    let outcome = match current {
        Some(from) if from == role => return Ok(SetMember::Unchanged),
        Some(from) => SetMember::Changed { from },
        None => SetMember::Added,
    };
    sqlx::query(
        "insert into auth.project_members (project_id, user_id, role) values ($1, $2, $3) \
         on conflict (project_id, user_id) do update set role = excluded.role",
    )
    .bind(project)
    .bind(user)
    .bind(role)
    .execute(&mut *tx)
    .await?;
    let (type_, from) = match &outcome {
        SetMember::Changed { from } => ("project.member.role_changed", Some(from.clone())),
        _ => ("project.member.added", None),
    };
    emit_event(
        &mut *tx,
        type_,
        &format!("project:{project}"),
        json!({ "org": org, "project": project, "user": user, "role": role, "from": from, "by": by }),
    )
    .await?;
    tx.commit().await?;
    Ok(outcome)
}

pub async fn remove_project_member(
    db: &Db,
    project: Uuid,
    user: Uuid,
    by: &str,
) -> Result<Remove, sqlx::Error> {
    let mut conn = db.write().await?;
    let mut tx = conn.begin().await?;
    let row: Option<(Uuid, String)> = sqlx::query_as(
        "delete from auth.project_members m using auth.projects p \
         where m.project_id = $1 and m.user_id = $2 and p.id = m.project_id \
         returning p.org_id, m.role",
    )
    .bind(project)
    .bind(user)
    .fetch_optional(&mut *tx)
    .await?;
    let Some((org, role)) = row else {
        return Ok(Remove::NotMember);
    };
    emit_event(
        &mut *tx,
        "project.member.removed",
        &format!("project:{project}"),
        json!({ "org": org, "project": project, "user": user, "role": role, "by": by }),
    )
    .await?;
    tx.commit().await?;
    Ok(Remove::Removed)
}

macro_rules! sa_cols {
    () => {
        "id, org_id, project_id, name, role, created_at, disabled_at"
    };
}

/// A service account of `org`, or of one of its projects (§18.1).
pub async fn create_service_account(
    db: &Db,
    org: Uuid,
    project: Option<Uuid>,
    name: &str,
    role: &str,
    creator: Option<Uuid>,
    by: &str,
) -> Result<Created<ServiceAccount>, sqlx::Error> {
    let mut conn = db.write().await?;
    let mut tx = conn.begin().await?;
    let inserted = sqlx::query_as(concat!(
        "insert into auth.service_accounts (id, org_id, project_id, name, role, created_by) \
         values ($1, $2, $3, $4, $5, $6) returning ",
        sa_cols!()
    ))
    .bind(Uuid::now_v7())
    .bind(org)
    .bind(project)
    .bind(name)
    .bind(role)
    .bind(creator)
    .fetch_one(&mut *tx)
    .await;
    let sa: ServiceAccount = match inserted {
        Ok(sa) => sa,
        Err(e) if unique_violation(&e) => return Ok(Created::NameTaken),
        Err(e) => return Err(e),
    };
    emit_event(
        &mut *tx,
        "service_account.created",
        &format!("service_account:{}", sa.id),
        json!({ "org": org, "project": project, "service_account": sa.id, "name": name, "role": role, "by": by }),
    )
    .await?;
    tx.commit().await?;
    Ok(Created::Created(sa))
}

pub async fn get_service_account(db: &Db, id: Uuid) -> Result<Option<ServiceAccount>, sqlx::Error> {
    let mut conn = db.read().await?;
    sqlx::query_as(concat!(
        "select ",
        sa_cols!(),
        " from auth.service_accounts where id = $1"
    ))
    .bind(id)
    .fetch_optional(&mut *conn)
    .await
}

/// An org's service accounts, its projects' included; or one project's.
pub async fn list_service_accounts(
    db: &Db,
    org: Uuid,
    project: Option<Uuid>,
) -> Result<Vec<ServiceAccount>, sqlx::Error> {
    let mut conn = db.read().await?;
    sqlx::query_as(concat!(
        "select ",
        sa_cols!(),
        " from auth.service_accounts where org_id = $1 \
         and ($2::uuid is null or project_id = $2) order by project_id nulls first, name"
    ))
    .bind(org)
    .bind(project)
    .fetch_all(&mut *conn)
    .await
}

pub async fn delete_service_account(db: &Db, id: Uuid, by: &str) -> Result<bool, sqlx::Error> {
    let mut conn = db.write().await?;
    let mut tx = conn.begin().await?;
    let row: Option<(Uuid, Option<Uuid>, String)> = sqlx::query_as(
        "delete from auth.service_accounts where id = $1 returning org_id, project_id, name",
    )
    .bind(id)
    .fetch_optional(&mut *tx)
    .await?;
    let Some((org, project, name)) = row else {
        return Ok(false);
    };
    emit_event(
        &mut *tx,
        "service_account.deleted",
        &format!("service_account:{id}"),
        json!({ "org": org, "project": project, "service_account": id, "name": name, "by": by }),
    )
    .await?;
    tx.commit().await?;
    Ok(true)
}

/// Reject every API key a service account was given until now.
pub async fn revoke_service_account_keys(db: &Db, id: Uuid, by: &str) -> Result<bool, sqlx::Error> {
    let mut conn = db.write().await?;
    let mut tx = conn.begin().await?;
    let row: Option<(Uuid, Option<Uuid>)> = sqlx::query_as(
        "update auth.service_accounts set revoked_before = now() where id = $1 \
         returning org_id, project_id",
    )
    .bind(id)
    .fetch_optional(&mut *tx)
    .await?;
    let Some((org, project)) = row else {
        return Ok(false);
    };
    emit_event(
        &mut *tx,
        "service_account.keys_revoked",
        &format!("service_account:{id}"),
        json!({ "org": org, "project": project, "service_account": id, "by": by }),
    )
    .await?;
    tx.commit().await?;
    Ok(true)
}

/// What to list from the audit log (§18.7).
#[derive(Debug, Clone, Default)]
pub struct AuditFilter {
    /// Only records about this org: its changes, and requests on its resources.
    pub org: Option<Uuid>,
    pub project: Option<Uuid>,
    /// Who acted: `user:<id>`, `service_account:<id>`, ...
    pub actor: Option<String>,
    /// An operation ID (`create_project`) or an event type (`org.member.added`).
    pub action: Option<String>,
    /// Only what was done on this user's behalf (§18.7): by their threads,
    /// or by a model through `/mcp`.
    pub acting_as: Option<Uuid>,
    /// `allow` or `deny`, for requests.
    pub decision: Option<String>,
    pub since: Option<OffsetDateTime>,
    /// Only records before this moment.
    pub until: Option<OffsetDateTime>,
    /// Only records before this ID, for paging back.
    pub before: Option<i64>,
    pub limit: i64,
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct Event {
    pub id: i64,
    #[sqlx(rename = "type")]
    pub type_: String,
    pub subject: String,
    pub payload: serde_json::Value,
    pub created_at: OffsetDateTime,
}

/// Audit records and the identity and membership changes they cover, newest
/// first.
pub async fn audit_events(db: &Db, f: &AuditFilter) -> Result<Vec<Event>, sqlx::Error> {
    let mut conn = db.read().await?;
    sqlx::query_as(
        "select id, type, subject, payload, created_at from core.events \
         where (type in ('audit.request', 'machine.token_minted', 'machine.secrets_delivered') \
                or split_part(type, '.', 1) in \
                ('org', 'project', 'service_account', 'device', 'user', 'secret', 'mcp', 'board')) \
         and ($1::uuid is null or payload->>'org' = $1::text) \
         and ($2::uuid is null or payload->>'project' = $2::text) \
         and ($3::text is null or subject = $3 or payload->>'by' = $3) \
         and ($4::text is null or type = $4 or payload->>'action' = $4) \
         and ($5::timestamptz is null or created_at >= $5) \
         and ($6::bigint is null or id < $6) \
         and ($8::uuid is null or payload->>'acting_as' = $8::text) \
         and ($9::text is null or payload->>'decision' = $9) \
         and ($10::timestamptz is null or created_at < $10) \
         order by id desc limit $7",
    )
    .bind(f.org)
    .bind(f.project)
    .bind(&f.actor)
    .bind(&f.action)
    .bind(f.since)
    .bind(f.before)
    .bind(f.limit)
    .bind(f.acting_as)
    .bind(&f.decision)
    .bind(f.until)
    .fetch_all(&mut *conn)
    .await
}

fn unique_violation(e: &sqlx::Error) -> bool {
    matches!(e, sqlx::Error::Database(d) if d.code().as_deref() == Some("23505"))
}

fn foreign_key_violation(e: &sqlx::Error) -> bool {
    matches!(e, sqlx::Error::Database(d) if d.code().as_deref() == Some("23503"))
}

/// A serialization failure or a deadlock: the transaction may succeed again.
fn retryable(e: &sqlx::Error) -> bool {
    matches!(e, sqlx::Error::Database(d) if matches!(d.code().as_deref(), Some("40001" | "40P01")))
}

pub async fn machine_defaults(db: &Db, project: Uuid) -> Result<serde_json::Value, sqlx::Error> {
    let mut conn = db.read().await?;
    sqlx::query_scalar("select machine_defaults from auth.projects where id = $1")
        .bind(project)
        .fetch_one(&mut *conn)
        .await
}

pub async fn set_machine_defaults(
    db: &Db,
    project: Uuid,
    defaults: &serde_json::Value,
    actor: &str,
) -> Result<(), sqlx::Error> {
    let mut conn = db.write().await?;
    let mut tx = conn.begin().await?;
    sqlx::query("update auth.projects set machine_defaults = $2 where id = $1")
        .bind(project)
        .bind(defaults)
        .execute(&mut *tx)
        .await?;
    crate::emit_event(
        &mut *tx,
        "project.machine_defaults",
        &format!("project:{project}"),
        serde_json::json!({"actor": actor, "defaults": defaults}),
    )
    .await?;
    tx.commit().await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slugs() {
        assert_eq!(slug("admin"), "admin");
        assert_eq!(slug("Frank Chiarulli Jr."), "frank-chiarulli-jr");
        assert_eq!(slug("--"), "user");
        assert_eq!(slug(&"a".repeat(50)).len(), 32);
    }

    #[test]
    fn ranks() {
        assert!(org_rank("owner") > org_rank("admin"));
        assert!(org_rank("viewer") > org_rank("nope"));
        assert!(project_rank("editor") > project_rank("viewer"));
    }
}
