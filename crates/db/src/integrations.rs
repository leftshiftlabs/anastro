//! Org integrations (`integrations` schema, §19): the GitHub App and its
//! installations, project repositories, git settings, minted git tokens,
//! 1Password connections, secret bindings, approvals and saves. Credentials
//! arrive here sealed; this crate never sees a key or a plaintext value.
//! Every change people make is an event (§6.7) carrying its org.

use serde_json::json;
use sqlx::PgConnection;
use time::OffsetDateTime;
use uuid::Uuid;

use crate::{Db, emit_event};

/// A sealed value (`anastro_integrations::seal::Sealed`, as bytes).
#[derive(Debug, Clone, PartialEq, Eq, Default, sqlx::FromRow)]
pub struct SealedRow {
    pub wrapped_dek: Vec<u8>,
    pub ciphertext: Vec<u8>,
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct App {
    pub app_id: i64,
    pub slug: String,
    pub name: String,
    pub owner: Option<String>,
    pub client_id: Option<String>,
    pub html_url: String,
    pub bot_user_id: Option<i64>,
    pub wrapped_dek: Vec<u8>,
    pub ciphertext: Vec<u8>,
    pub created_at: OffsetDateTime,
}

pub async fn app(db: &Db) -> Result<Option<App>, sqlx::Error> {
    let mut conn = db.read().await?;
    sqlx::query_as(
        "select app_id, slug, name, owner, client_id, html_url, bot_user_id, wrapped_dek, \
         ciphertext, created_at from integrations.github_app",
    )
    .fetch_optional(&mut *conn)
    .await
}

/// What only the cluster's app can use: its installations (and so the
/// repositories projects have through them), linked accounts, the tokens it
/// minted and the flows it started.
async fn forget_app_data(tx: &mut PgConnection) -> Result<(), sqlx::Error> {
    for delete in [
        "delete from integrations.git_tokens",
        "delete from integrations.github_installations",
        "delete from integrations.github_users",
        "delete from integrations.github_states",
    ] {
        sqlx::query(delete).execute(&mut *tx).await?;
    }
    Ok(())
}

/// Register (or replace) the cluster's app. Another app replacing it takes
/// none of the old one's installations, accounts or tokens.
pub async fn save_app(db: &Db, app: &App, by: Option<Uuid>) -> Result<(), sqlx::Error> {
    let mut conn = db.write().await?;
    let mut tx = conn.begin().await?;
    let old: Option<i64> =
        sqlx::query_scalar("select app_id from integrations.github_app for update")
            .fetch_optional(&mut *tx)
            .await?;
    if old.is_some_and(|id| id != app.app_id) {
        forget_app_data(&mut tx).await?;
    }
    sqlx::query(
        "insert into integrations.github_app (singleton, app_id, slug, name, owner, client_id, \
         html_url, bot_user_id, wrapped_dek, ciphertext, created_by) \
         values (true, $1, $2, $3, $4, $5, $6, $7, $8, $9, $10) \
         on conflict (singleton) do update set app_id = $1, slug = $2, name = $3, owner = $4, \
         client_id = $5, html_url = $6, bot_user_id = $7, wrapped_dek = $8, ciphertext = $9, \
         created_by = $10, created_at = now()",
    )
    .bind(app.app_id)
    .bind(&app.slug)
    .bind(&app.name)
    .bind(&app.owner)
    .bind(&app.client_id)
    .bind(&app.html_url)
    .bind(app.bot_user_id)
    .bind(&app.wrapped_dek)
    .bind(&app.ciphertext)
    .bind(by)
    .execute(&mut *tx)
    .await?;
    emit_event(
        &mut *tx,
        "github.app_registered",
        "github:app",
        json!({ "app_id": app.app_id, "slug": app.slug, "by": by }),
    )
    .await?;
    tx.commit().await
}

/// Forget the cluster's app and everything that came from it; false when
/// there's none.
pub async fn remove_app(db: &Db, by: Option<Uuid>) -> Result<bool, sqlx::Error> {
    let mut conn = db.write().await?;
    let mut tx = conn.begin().await?;
    let Some((app_id, slug)): Option<(i64, String)> =
        sqlx::query_as("delete from integrations.github_app returning app_id, slug")
            .fetch_optional(&mut *tx)
            .await?
    else {
        return Ok(false);
    };
    forget_app_data(&mut tx).await?;
    emit_event(
        &mut *tx,
        "github.app_removed",
        "github:app",
        json!({ "app_id": app_id, "slug": slug, "by": by }),
    )
    .await?;
    tx.commit().await?;
    Ok(true)
}

/// What a one-time state was issued for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Purpose {
    App,
    Install,
    User,
}

impl Purpose {
    fn as_str(self) -> &'static str {
        match self {
            Self::App => "app",
            Self::Install => "install",
            Self::User => "user",
        }
    }
}

pub async fn create_state(
    db: &Db,
    hash: &[u8],
    purpose: Purpose,
    user: Uuid,
    org: Option<Uuid>,
    ttl: time::Duration,
) -> Result<(), sqlx::Error> {
    let mut conn = db.write().await?;
    sqlx::query("delete from integrations.github_states where expires_at < now()")
        .execute(&mut *conn)
        .await?;
    sqlx::query(
        "insert into integrations.github_states (state_hash, purpose, user_id, org_id, expires_at) \
         values ($1, $2, $3, $4, now() + $5)",
    )
    .bind(hash)
    .bind(purpose.as_str())
    .bind(user)
    .bind(org)
    .bind(ttl)
    .execute(&mut *conn)
    .await?;
    Ok(())
}

/// Use up a state: who it was issued to, and for which org.
pub async fn take_state(
    db: &Db,
    hash: &[u8],
    purpose: Purpose,
) -> Result<Option<(Uuid, Option<Uuid>)>, sqlx::Error> {
    let mut conn = db.write().await?;
    sqlx::query_as(
        "delete from integrations.github_states where state_hash = $1 and purpose = $2 \
         and expires_at > now() returning user_id, org_id",
    )
    .bind(hash)
    .bind(purpose.as_str())
    .fetch_optional(&mut *conn)
    .await
}

/// A state's user, org and when it was made, leaving it to be taken.
pub async fn peek_state(
    db: &Db,
    hash: &[u8],
    purpose: Purpose,
) -> Result<Option<(Uuid, Option<Uuid>, OffsetDateTime)>, sqlx::Error> {
    let mut conn = db.read().await?;
    sqlx::query_as(
        "select user_id, org_id, created_at from integrations.github_states \
         where state_hash = $1 and purpose = $2 and expires_at > now()",
    )
    .bind(hash)
    .bind(purpose.as_str())
    .fetch_optional(&mut *conn)
    .await
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct Installation {
    pub id: i64,
    pub org_id: Option<Uuid>,
    pub account_login: String,
    pub account_type: String,
    pub repository_selection: String,
    pub suspended_at: Option<OffsetDateTime>,
    pub removed_at: Option<OffsetDateTime>,
}

macro_rules! installation {
    () => {
        "select id, org_id, account_login, account_type, repository_selection, \
     suspended_at, removed_at from integrations.github_installations"
    };
}

pub async fn installation(db: &Db, id: i64) -> Result<Option<Installation>, sqlx::Error> {
    let mut conn = db.read().await?;
    sqlx::query_as(concat!(installation!(), " where id = $1"))
        .bind(id)
        .fetch_optional(&mut *conn)
        .await
}

/// What GitHub says of an installation: recorded, keeping its org.
pub async fn upsert_installation(
    db: &Db,
    id: i64,
    login: &str,
    kind: &str,
    selection: &str,
    permissions: &serde_json::Value,
    suspended_at: Option<OffsetDateTime>,
) -> Result<(), sqlx::Error> {
    let mut conn = db.write().await?;
    sqlx::query(
        "insert into integrations.github_installations (id, account_login, account_type, \
         repository_selection, permissions, suspended_at) values ($1, $2, $3, $4, $5, $6) \
         on conflict (id) do update set account_login = $2, account_type = $3, \
         repository_selection = $4, permissions = $5, suspended_at = $6, removed_at = null, \
         updated_at = now()",
    )
    .bind(id)
    .bind(login)
    .bind(kind)
    .bind(selection)
    .bind(permissions)
    .bind(suspended_at)
    .execute(&mut *conn)
    .await?;
    Ok(())
}

/// What an installation has been granted of `permission` (`read` or
/// `write`), as GitHub last told us.
pub async fn installation_permission(
    db: &Db,
    id: i64,
    permission: &str,
) -> Result<Option<String>, sqlx::Error> {
    let mut conn = db.read().await?;
    sqlx::query_scalar(
        "select permissions->>$2 from integrations.github_installations \
         where id = $1 and permissions->>$2 in ('read', 'write')",
    )
    .bind(id)
    .bind(permission)
    .fetch_optional(&mut *conn)
    .await
    .map(Option::flatten)
}

/// Whether a webhook with this event and body was handled in the last week.
pub async fn delivery_seen(db: &Db, body_hash: &[u8]) -> Result<bool, sqlx::Error> {
    let mut conn = db.read().await?;
    sqlx::query_scalar(
        "select exists(select from integrations.github_deliveries where body_hash = $1 \
         and received_at > now() - interval '7 days')",
    )
    .bind(body_hash)
    .fetch_one(&mut *conn)
    .await
}

/// A webhook handled: its body is ignored for a week, and older ones go.
pub async fn record_delivery(db: &Db, body_hash: &[u8]) -> Result<(), sqlx::Error> {
    let mut conn = db.write().await?;
    sqlx::query(
        "delete from integrations.github_deliveries where received_at <= now() - interval '7 days'",
    )
    .execute(&mut *conn)
    .await?;
    sqlx::query(
        "insert into integrations.github_deliveries (body_hash) values ($1) \
         on conflict (body_hash) do update set received_at = now()",
    )
    .bind(body_hash)
    .execute(&mut *conn)
    .await?;
    Ok(())
}

/// GitHub says the installation is gone (uninstalled): it leaves its org.
pub async fn remove_installation(db: &Db, id: i64) -> Result<(), sqlx::Error> {
    let mut conn = db.write().await?;
    let mut tx = conn.begin().await?;
    let org: Option<Option<Uuid>> = sqlx::query_scalar(
        "update integrations.github_installations set removed_at = now(), updated_at = now() \
         where id = $1 returning org_id",
    )
    .bind(id)
    .fetch_optional(&mut *tx)
    .await?;
    if let Some(org) = org {
        emit_event(
            &mut *tx,
            "github.installation_removed",
            &format!("github_installation:{id}"),
            json!({ "installation": id, "org": org }),
        )
        .await?;
    }
    tx.commit().await
}

/// Installations of `org`, or every one the cluster knows.
pub async fn installations(db: &Db, org: Option<Uuid>) -> Result<Vec<Installation>, sqlx::Error> {
    let mut conn = db.read().await?;
    sqlx::query_as(concat!(
        installation!(),
        " where $1::uuid is null or org_id = $1 order by id"
    ))
    .bind(org)
    .fetch_all(&mut *conn)
    .await
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Link {
    Linked,
    /// Another org has it.
    Taken,
}

pub async fn link_installation(
    db: &Db,
    id: i64,
    org: Uuid,
    by: Option<Uuid>,
) -> Result<Link, sqlx::Error> {
    let mut conn = db.write().await?;
    let mut tx = conn.begin().await?;
    let done = sqlx::query(
        "update integrations.github_installations set org_id = $2, linked_by = $3, \
         linked_at = now(), updated_at = now() where id = $1 and (org_id is null or org_id = $2)",
    )
    .bind(id)
    .bind(org)
    .bind(by)
    .execute(&mut *tx)
    .await?
    .rows_affected()
        == 1;
    if !done {
        return Ok(Link::Taken);
    }
    emit_event(
        &mut *tx,
        "github.installation_linked",
        &format!("github_installation:{id}"),
        json!({ "installation": id, "org": org, "by": by }),
    )
    .await?;
    tx.commit().await?;
    Ok(Link::Linked)
}

/// The installation leaves the org, and with it the repositories its
/// projects took from it.
pub async fn unlink_installation(
    db: &Db,
    id: i64,
    org: Uuid,
    by: Option<Uuid>,
) -> Result<bool, sqlx::Error> {
    let mut conn = db.write().await?;
    let mut tx = conn.begin().await?;
    let done = sqlx::query(
        "update integrations.github_installations set org_id = null, linked_by = null, \
         linked_at = null, updated_at = now() where id = $1 and org_id = $2",
    )
    .bind(id)
    .bind(org)
    .execute(&mut *tx)
    .await?
    .rows_affected()
        == 1;
    if done {
        sqlx::query("delete from integrations.project_repos where installation_id = $1")
            .bind(id)
            .execute(&mut *tx)
            .await?;
        emit_event(
            &mut *tx,
            "github.installation_unlinked",
            &format!("github_installation:{id}"),
            json!({ "installation": id, "org": org, "by": by }),
        )
        .await?;
    }
    tx.commit().await?;
    Ok(done)
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct Repo {
    pub repo: String,
    pub installation_id: i64,
    pub write: bool,
    pub added_at: OffsetDateTime,
}

pub async fn repos(db: &Db, project: Uuid) -> Result<Vec<Repo>, sqlx::Error> {
    let mut conn = db.read().await?;
    sqlx::query_as(
        "select repo, installation_id, write, added_at from integrations.project_repos \
         where project_id = $1 order by repo",
    )
    .bind(project)
    .fetch_all(&mut *conn)
    .await
}

/// A repository of the project, if its installation is still the org's,
/// installed and not suspended.
pub async fn usable_repo(db: &Db, project: Uuid, repo: &str) -> Result<Option<Repo>, sqlx::Error> {
    let mut conn = db.read().await?;
    sqlx::query_as(
        "select r.repo, r.installation_id, r.write, r.added_at from integrations.project_repos r \
         join auth.projects p on p.id = r.project_id \
         join integrations.github_installations i on i.id = r.installation_id \
         where r.project_id = $1 and r.repo = $2 and i.org_id = p.org_id \
         and i.removed_at is null and i.suspended_at is null",
    )
    .bind(project)
    .bind(repo)
    .fetch_optional(&mut *conn)
    .await
}

pub async fn add_repo(
    db: &Db,
    org: Uuid,
    project: Uuid,
    repo: &str,
    installation: i64,
    write: bool,
    by: Option<Uuid>,
) -> Result<Repo, sqlx::Error> {
    let mut conn = db.write().await?;
    let mut tx = conn.begin().await?;
    let row: Repo = sqlx::query_as(
        "insert into integrations.project_repos (project_id, repo, installation_id, write, added_by) \
         values ($1, $2, $3, $4, $5) on conflict (project_id, repo) do update \
         set installation_id = $3, write = $4 returning repo, installation_id, write, added_at",
    )
    .bind(project)
    .bind(repo)
    .bind(installation)
    .bind(write)
    .bind(by)
    .fetch_one(&mut *tx)
    .await?;
    emit_event(
        &mut *tx,
        "project.repo_added",
        &format!("project:{project}"),
        json!({ "org": org, "project": project, "repo": repo, "write": write, "by": by }),
    )
    .await?;
    tx.commit().await?;
    Ok(row)
}

pub async fn remove_repo(
    db: &Db,
    org: Uuid,
    project: Uuid,
    repo: &str,
    by: Option<Uuid>,
) -> Result<bool, sqlx::Error> {
    let mut conn = db.write().await?;
    let mut tx = conn.begin().await?;
    let done =
        sqlx::query("delete from integrations.project_repos where project_id = $1 and repo = $2")
            .bind(project)
            .bind(repo)
            .execute(&mut *tx)
            .await?
            .rows_affected()
            == 1;
    if done {
        emit_event(
            &mut *tx,
            "project.repo_removed",
            &format!("project:{project}"),
            json!({ "org": org, "project": project, "repo": repo, "by": by }),
        )
        .await?;
    }
    tx.commit().await?;
    Ok(done)
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct GithubUser {
    pub user_id: Uuid,
    pub github_id: i64,
    pub login: String,
    pub name: Option<String>,
    /// The account's no-reply address.
    pub email: String,
    /// The address commits use instead, one of the account's verified
    /// emails; None for the no-reply address.
    pub commit_email: Option<String>,
    /// The name commits use instead of the profile's; None for the profile's.
    pub commit_name: Option<String>,
    pub wrapped_dek: Vec<u8>,
    pub ciphertext: Vec<u8>,
    pub linked_at: OffsetDateTime,
}

impl GithubUser {
    /// The address commits use: the chosen one, else the no-reply address.
    pub fn commit_email(&self) -> &str {
        self.commit_email.as_deref().unwrap_or(&self.email)
    }

    /// The profile's name, else the login: what commits use by default.
    pub fn profile_name(&self) -> &str {
        self.name.as_deref().unwrap_or(&self.login)
    }

    /// The name commits use: the chosen one, else the profile's.
    pub fn commit_name(&self) -> &str {
        self.commit_name.as_deref().unwrap_or(self.profile_name())
    }
}

pub async fn github_user(db: &Db, user: Uuid) -> Result<Option<GithubUser>, sqlx::Error> {
    let mut conn = db.read().await?;
    sqlx::query_as(
        "select user_id, github_id, login, name, email, commit_email, commit_name, wrapped_dek, \
         ciphertext, linked_at from integrations.github_users where user_id = $1",
    )
    .bind(user)
    .fetch_optional(&mut *conn)
    .await
}

/// Link (or relink) a user's GitHub account. Another user holding the same
/// account loses it. Relinking the same account keeps its commit email;
/// linking another clears it. Any relink keeps the commit name. Returns the
/// commit email and name kept (`u.commit_email` and `u.commit_name` are
/// ignored).
pub async fn save_github_user(
    db: &Db,
    u: &GithubUser,
) -> Result<(Option<String>, Option<String>), sqlx::Error> {
    let mut conn = db.write().await?;
    let mut tx = conn.begin().await?;
    sqlx::query("delete from integrations.github_users where github_id = $1 and user_id <> $2")
        .bind(u.github_id)
        .bind(u.user_id)
        .execute(&mut *tx)
        .await?;
    let kept: (Option<String>, Option<String>) = sqlx::query_as(
        "insert into integrations.github_users as g (user_id, github_id, login, name, email, \
         wrapped_dek, ciphertext) values ($1, $2, $3, $4, $5, $6, $7) on conflict (user_id) do \
         update set github_id = $2, login = $3, name = $4, email = $5, wrapped_dek = $6, \
         ciphertext = $7, linked_at = now(), \
         commit_email = case when g.github_id = $2 then g.commit_email end \
         returning commit_email, commit_name",
    )
    .bind(u.user_id)
    .bind(u.github_id)
    .bind(&u.login)
    .bind(&u.name)
    .bind(&u.email)
    .bind(&u.wrapped_dek)
    .bind(&u.ciphertext)
    .fetch_one(&mut *tx)
    .await?;
    emit_event(
        &mut *tx,
        "user.github_linked",
        &format!("user:{}", u.user_id),
        json!({ "user": u.user_id, "login": u.login }),
    )
    .await?;
    tx.commit().await?;
    Ok(kept)
}

/// Set what a linked account's commits use, leaving out what's `None`: the
/// address (`Some(None)`: the no-reply one) and the name (`Some(None)`: the
/// profile's). False when the user has no linked account.
pub async fn set_github_commit(
    db: &Db,
    user: Uuid,
    email: Option<Option<&str>>,
    name: Option<Option<&str>>,
) -> Result<bool, sqlx::Error> {
    let mut conn = db.write().await?;
    let mut tx = conn.begin().await?;
    let done = sqlx::query(
        "update integrations.github_users set \
         commit_email = case when $2 then $3 else commit_email end, \
         commit_name = case when $4 then $5 else commit_name end \
         where user_id = $1",
    )
    .bind(user)
    .bind(email.is_some())
    .bind(email.flatten())
    .bind(name.is_some())
    .bind(name.flatten())
    .execute(&mut *tx)
    .await?
    .rows_affected()
        == 1;
    if done {
        let subject = format!("user:{user}");
        if let Some(email) = email {
            emit_event(
                &mut *tx,
                "user.github_commit_email_set",
                &subject,
                json!({ "user": user, "email": email }),
            )
            .await?;
        }
        if let Some(name) = name {
            emit_event(
                &mut *tx,
                "user.github_commit_name_set",
                &subject,
                json!({ "user": user, "name": name }),
            )
            .await?;
        }
    }
    tx.commit().await?;
    Ok(done)
}

/// Replace a linked account's sealed token after a refresh.
pub async fn update_github_token(
    db: &Db,
    user: Uuid,
    sealed: &SealedRow,
) -> Result<(), sqlx::Error> {
    let mut conn = db.write().await?;
    sqlx::query(
        "update integrations.github_users set wrapped_dek = $2, ciphertext = $3 where user_id = $1",
    )
    .bind(user)
    .bind(&sealed.wrapped_dek)
    .bind(&sealed.ciphertext)
    .execute(&mut *conn)
    .await?;
    Ok(())
}

pub async fn unlink_github_user(db: &Db, user: Uuid) -> Result<bool, sqlx::Error> {
    let mut conn = db.write().await?;
    Ok(
        sqlx::query("delete from integrations.github_users where user_id = $1")
            .bind(user)
            .execute(&mut *conn)
            .await?
            .rows_affected()
            == 1,
    )
}

#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct GitSettings {
    pub author: String,
    pub author_name: Option<String>,
    pub author_email: Option<String>,
    pub committer: String,
    pub trailers: Vec<String>,
    pub branch_prefix: String,
    pub signing: String,
}

impl Default for GitSettings {
    fn default() -> Self {
        Self {
            author: "user".into(),
            author_name: None,
            author_email: None,
            committer: "bot".into(),
            trailers: Vec::new(),
            branch_prefix: "anastro/".into(),
            signing: "verified".into(),
        }
    }
}

pub async fn git_settings(db: &Db, org: Uuid) -> Result<GitSettings, sqlx::Error> {
    let mut conn = db.read().await?;
    Ok(sqlx::query_as(
        "select author, author_name, author_email, committer, trailers, branch_prefix, signing \
         from integrations.git_settings where org_id = $1",
    )
    .bind(org)
    .fetch_optional(&mut *conn)
    .await?
    .unwrap_or_default())
}

pub async fn put_git_settings(
    db: &Db,
    org: Uuid,
    s: &GitSettings,
    by: Option<Uuid>,
) -> Result<(), sqlx::Error> {
    let mut conn = db.write().await?;
    let mut tx = conn.begin().await?;
    sqlx::query(
        "insert into integrations.git_settings (org_id, author, author_name, author_email, \
         committer, trailers, branch_prefix, signing, updated_by) \
         values ($1, $2, $3, $4, $5, $6, $7, $8, $9) on conflict (org_id) do update set \
         author = $2, author_name = $3, author_email = $4, committer = $5, trailers = $6, \
         branch_prefix = $7, signing = $8, updated_by = $9, updated_at = now()",
    )
    .bind(org)
    .bind(&s.author)
    .bind(&s.author_name)
    .bind(&s.author_email)
    .bind(&s.committer)
    .bind(&s.trailers)
    .bind(&s.branch_prefix)
    .bind(&s.signing)
    .bind(by)
    .execute(&mut *tx)
    .await?;
    emit_event(
        &mut *tx,
        "org.git_settings_changed",
        &format!("org:{org}"),
        json!({ "org": org, "by": by, "author": s.author, "branch_prefix": s.branch_prefix }),
    )
    .await?;
    tx.commit().await
}

/// A machine, as git credentials and secrets see it: whose access it acts
/// with (§18.6) and the host it runs on.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct MachineContext {
    pub id: Uuid,
    pub name: String,
    pub project_id: Uuid,
    pub project_name: String,
    pub org_id: Uuid,
    pub state: String,
    pub thread_id: Option<Uuid>,
    /// The attached thread's acting-as user, else the machine's owner (a
    /// user or a service account).
    pub acting_as: Uuid,
    pub host_endpoint: Option<String>,
}

pub async fn machine_context(
    db: &Db,
    machine: Uuid,
) -> Result<Option<MachineContext>, sqlx::Error> {
    let mut conn = db.read().await?;
    sqlx::query_as(
        "select m.id, m.name, m.project_id, p.name as project_name, p.org_id, m.state, m.thread_id, \
         coalesce(t.acting_as, m.owner_id) as acting_as, h.endpoint_id as host_endpoint \
         from machines.machines m join auth.projects p on p.id = m.project_id \
         left join threads.threads t on t.id = m.thread_id \
         left join machines.hosts h on h.id = m.host_id where m.id = $1",
    )
    .bind(machine)
    .fetch_optional(&mut *conn)
    .await
}

/// The project role `principal` (a user or a service account) holds, org
/// owners and admins counting as owners (§18.5): 3 owner, 2 editor, 1 viewer,
/// 0 none. A disabled user holds none.
pub async fn project_rank(db: &Db, principal: Uuid, project: Uuid) -> Result<usize, sqlx::Error> {
    let mut conn = db.read().await?;
    rank_in(&mut conn, principal, project).await
}

async fn rank_in(
    conn: &mut PgConnection,
    principal: Uuid,
    project: Uuid,
) -> Result<usize, sqlx::Error> {
    let row: Option<(Option<String>, Option<String>, Option<String>)> = sqlx::query_as(
        "select pm.role, om.role, \
           (select case when sa.project_id = p.id then sa.role \
                        when sa.project_id is null and sa.org_id = p.org_id \
                             and sa.role in ('owner', 'admin') then 'owner' end \
            from auth.service_accounts sa where sa.id = $1) \
         from auth.projects p \
         left join auth.users u on u.id = $1 and u.disabled_at is null \
         left join auth.project_members pm on pm.project_id = p.id and pm.user_id = u.id \
         left join auth.org_members om on om.org_id = p.org_id and om.user_id = u.id \
         where p.id = $2",
    )
    .bind(principal)
    .bind(project)
    .fetch_optional(conn)
    .await?;
    let Some((project_role, org_role, sa_role)) = row else {
        return Ok(0);
    };
    if matches!(org_role.as_deref(), Some("owner" | "admin")) {
        return Ok(3);
    }
    Ok(crate::orgs::project_rank(
        project_role.or(sa_role).as_deref().unwrap_or(""),
    ))
}

/// A minted installation token, kept sealed so it can be revoked.
#[derive(Debug, Clone)]
pub struct NewToken {
    pub id: Uuid,
    pub machine: Uuid,
    pub project: Uuid,
    pub org: Uuid,
    pub thread: Option<Uuid>,
    pub acting_as: Uuid,
    pub repo: String,
    pub write: bool,
    pub guest_write: bool,
    pub installation: i64,
    pub sealed: SealedRow,
    pub expires_at: OffsetDateTime,
}

/// Record a mint, with its audit event (§19.3).
pub async fn record_token(db: &Db, t: &NewToken) -> Result<(), sqlx::Error> {
    let mut conn = db.write().await?;
    let mut tx = conn.begin().await?;
    sqlx::query(
        "insert into integrations.git_tokens (id, machine_id, project_id, acting_as, repo, write, \
         installation_id, wrapped_dek, ciphertext, expires_at, guest_write) \
         values ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11)",
    )
    .bind(t.id)
    .bind(t.machine)
    .bind(t.project)
    .bind(t.acting_as)
    .bind(&t.repo)
    .bind(t.write)
    .bind(t.installation)
    .bind(&t.sealed.wrapped_dek)
    .bind(&t.sealed.ciphertext)
    .bind(t.expires_at)
    .bind(t.guest_write)
    .execute(&mut *tx)
    .await?;
    sqlx::query("delete from integrations.git_tokens where expires_at < now() - interval '1 hour'")
        .execute(&mut *tx)
        .await?;
    emit_event(
        &mut *tx,
        "git.credential_minted",
        &format!("machine:{}", t.machine),
        json!({
            "org": t.org, "project": t.project, "machine": t.machine, "thread": t.thread,
            "acting_as": t.acting_as, "repo": t.repo, "write": t.write,
            "installation": t.installation, "expires_at": t.expires_at.unix_timestamp(),
        }),
    )
    .await?;
    tx.commit().await
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct LiveToken {
    pub id: Uuid,
    pub org_id: Uuid,
    pub machine_id: Uuid,
    pub repo: String,
    pub wrapped_dek: Vec<u8>,
    pub ciphertext: Vec<u8>,
}

/// Unexpired tokens whose access is gone: the machine destroyed, the
/// repository out of the project, or the acting-as user no longer a member.
pub async fn tokens_to_revoke(db: &Db) -> Result<Vec<LiveToken>, sqlx::Error> {
    let mut conn = db.read().await?;
    let rows: Vec<(LiveToken, Uuid, Uuid, bool, bool)> = sqlx::query_as::<_, (Uuid, Uuid, Uuid, String, Vec<u8>, Vec<u8>, Uuid, Uuid, bool, bool)>(
        "select t.id, p.org_id, t.machine_id, t.repo, t.wrapped_dek, t.ciphertext, t.acting_as, t.project_id, \
           m.state = 'destroyed' or m.desired_state = 'destroyed', \
           r.repo is null or (t.write and not r.write) \
         from integrations.git_tokens t join machines.machines m on m.id = t.machine_id \
         join auth.projects p on p.id = t.project_id \
         left join integrations.project_repos r on r.project_id = t.project_id and r.repo = t.repo \
         where t.revoked_at is null and t.expires_at > now()",
    )
    .fetch_all(&mut *conn)
    .await?
    .into_iter()
    .map(|(id, org_id, machine_id, repo, wrapped_dek, ciphertext, acting_as, project, gone, repo_gone)| {
        (
            LiveToken {
                id,
                org_id,
                machine_id,
                repo,
                wrapped_dek,
                ciphertext,
            },
            acting_as,
            project,
            gone,
            repo_gone,
        )
    })
    .collect();
    let mut out = Vec::new();
    for (token, acting_as, project, gone, repo_gone) in rows {
        if gone || repo_gone || rank_in(&mut conn, acting_as, project).await? == 0 {
            out.push(token);
        }
    }
    Ok(out)
}

pub async fn mark_revoked(db: &Db, id: Uuid) -> Result<(), sqlx::Error> {
    let mut conn = db.write().await?;
    sqlx::query("update integrations.git_tokens set revoked_at = now() where id = $1")
        .bind(id)
        .execute(&mut *conn)
        .await?;
    Ok(())
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct Connection {
    pub id: Uuid,
    pub org_id: Uuid,
    pub user_id: Option<Uuid>,
    pub label: String,
    pub sealed: String,
    pub vaults: serde_json::Value,
    pub write_vault: Option<String>,
    pub status: String,
    pub status_detail: Option<String>,
    pub created_at: OffsetDateTime,
    pub updated_at: OffsetDateTime,
}

macro_rules! connection {
    () => {
        "select id, org_id, user_id, label, sealed, vaults, write_vault, status, \
     status_detail, created_at, updated_at from integrations.op_connections"
    };
}

pub async fn connection(db: &Db, id: Uuid) -> Result<Option<Connection>, sqlx::Error> {
    let mut conn = db.read().await?;
    sqlx::query_as(concat!(connection!(), " where id = $1"))
        .bind(id)
        .fetch_optional(&mut *conn)
        .await
}

pub async fn add_connection(db: &Db, c: &Connection, by: Option<Uuid>) -> Result<(), sqlx::Error> {
    let mut conn = db.write().await?;
    let mut tx = conn.begin().await?;
    sqlx::query(
        "insert into integrations.op_connections (id, org_id, user_id, label, sealed, vaults, \
         write_vault, created_by) values ($1, $2, $3, $4, $5, $6, $7, $8)",
    )
    .bind(c.id)
    .bind(c.org_id)
    .bind(c.user_id)
    .bind(&c.label)
    .bind(&c.sealed)
    .bind(&c.vaults)
    .bind(&c.write_vault)
    .bind(by)
    .execute(&mut *tx)
    .await?;
    emit_event(
        &mut *tx,
        "secrets.connection_added",
        &format!("op_connection:{}", c.id),
        json!({ "org": c.org_id, "connection": c.id, "personal": c.user_id.is_some(), "label": c.label, "by": by }),
    )
    .await?;
    tx.commit().await
}

/// The org's connections, and the user's own personal ones.
pub async fn connections(
    db: &Db,
    org: Uuid,
    user: Option<Uuid>,
) -> Result<Vec<Connection>, sqlx::Error> {
    let mut conn = db.read().await?;
    sqlx::query_as(concat!(
        connection!(),
        " where org_id = $1 and (user_id is null or user_id = $2) order by created_at"
    ))
    .bind(org)
    .bind(user)
    .fetch_all(&mut *conn)
    .await
}

pub async fn update_connection(
    db: &Db,
    c: &Connection,
    by: Option<Uuid>,
) -> Result<(), sqlx::Error> {
    let mut conn = db.write().await?;
    let mut tx = conn.begin().await?;
    sqlx::query(
        "update integrations.op_connections set label = $2, vaults = $3, write_vault = $4, \
         updated_at = now() where id = $1",
    )
    .bind(c.id)
    .bind(&c.label)
    .bind(&c.vaults)
    .bind(&c.write_vault)
    .execute(&mut *tx)
    .await?;
    emit_event(
        &mut *tx,
        "secrets.connection_changed",
        &format!("op_connection:{}", c.id),
        json!({ "org": c.org_id, "connection": c.id, "write_vault": c.write_vault, "by": by }),
    )
    .await?;
    tx.commit().await
}

/// 1Password refused the token (or took it again).
pub async fn set_connection_status(
    db: &Db,
    id: Uuid,
    broken: Option<&str>,
) -> Result<(), sqlx::Error> {
    let mut conn = db.write().await?;
    let mut tx = conn.begin().await?;
    let changed: Option<Uuid> = sqlx::query_scalar(
        "update integrations.op_connections set status = $2, status_detail = $3, updated_at = now() \
         where id = $1 and status <> $2 returning org_id",
    )
    .bind(id)
    .bind(if broken.is_some() { "broken" } else { "active" })
    .bind(broken)
    .fetch_optional(&mut *tx)
    .await?;
    if let Some(org) = changed {
        emit_event(
            &mut *tx,
            if broken.is_some() {
                "secrets.connection_broken"
            } else {
                "secrets.connection_restored"
            },
            &format!("op_connection:{id}"),
            json!({ "org": org, "connection": id, "detail": broken }),
        )
        .await?;
    }
    tx.commit().await
}

/// Delete a connection, its bindings and queued saves with it.
pub async fn remove_connection(db: &Db, id: Uuid, by: Option<Uuid>) -> Result<bool, sqlx::Error> {
    let mut conn = db.write().await?;
    let mut tx = conn.begin().await?;
    let org: Option<Uuid> = sqlx::query_scalar(
        "delete from integrations.op_connections where id = $1 returning org_id",
    )
    .bind(id)
    .fetch_optional(&mut *tx)
    .await?;
    if let Some(org) = org {
        emit_event(
            &mut *tx,
            "secrets.connection_removed",
            &format!("op_connection:{id}"),
            json!({ "org": org, "connection": id, "by": by }),
        )
        .await?;
    }
    tx.commit().await?;
    Ok(org.is_some())
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct Binding {
    pub name: String,
    pub connection_id: Uuid,
    pub reference: String,
    pub approval: String,
    pub created_item: bool,
    pub last_resolved_at: Option<OffsetDateTime>,
    pub updated_at: OffsetDateTime,
}

pub async fn bindings(db: &Db, project: Uuid) -> Result<Vec<Binding>, sqlx::Error> {
    let mut conn = db.read().await?;
    sqlx::query_as(
        "select name, connection_id, reference, approval, created_item, last_resolved_at, updated_at \
         from integrations.secret_bindings where project_id = $1 order by name",
    )
    .bind(project)
    .fetch_all(&mut *conn)
    .await
}

pub struct NewBinding<'a> {
    pub org: Uuid,
    pub project: Uuid,
    pub name: &'a str,
    pub connection: Uuid,
    pub reference: &'a str,
    pub approval: &'a str,
    pub created_item: bool,
    pub by: Option<Uuid>,
}

pub async fn bind(db: &Db, b: &NewBinding<'_>) -> Result<Binding, sqlx::Error> {
    let mut conn = db.write().await?;
    let mut tx = conn.begin().await?;
    let row = bind_in(&mut tx, b).await?;
    tx.commit().await?;
    Ok(row)
}

async fn bind_in(conn: &mut PgConnection, b: &NewBinding<'_>) -> Result<Binding, sqlx::Error> {
    let row: Binding = sqlx::query_as(
        "insert into integrations.secret_bindings (project_id, name, connection_id, reference, \
         approval, created_item, created_by) values ($1, $2, $3, $4, $5, $6, $7) \
         on conflict (project_id, name) do update set connection_id = $3, reference = $4, \
         approval = $5, created_item = $6, updated_at = now() \
         returning name, connection_id, reference, approval, created_item, last_resolved_at, updated_at",
    )
    .bind(b.project)
    .bind(b.name)
    .bind(b.connection)
    .bind(b.reference)
    .bind(b.approval)
    .bind(b.created_item)
    .bind(b.by)
    .fetch_one(&mut *conn)
    .await?;
    sqlx::query("delete from integrations.secret_needs where project_id = $1 and name = $2")
        .bind(b.project)
        .bind(b.name)
        .execute(&mut *conn)
        .await?;
    // Approvals were for the old source.
    sqlx::query("delete from integrations.secret_approvals where project_id = $1 and name = $2")
        .bind(b.project)
        .bind(b.name)
        .execute(&mut *conn)
        .await?;
    emit_event(
        &mut *conn,
        "secrets.bound",
        &format!("project:{}", b.project),
        json!({ "org": b.org, "project": b.project, "name": b.name, "reference": b.reference,
                "approval": b.approval, "by": b.by }),
    )
    .await?;
    Ok(row)
}

pub async fn unbind(
    db: &Db,
    org: Uuid,
    project: Uuid,
    name: &str,
    by: Option<Uuid>,
) -> Result<bool, sqlx::Error> {
    let mut conn = db.write().await?;
    let mut tx = conn.begin().await?;
    let done =
        sqlx::query("delete from integrations.secret_bindings where project_id = $1 and name = $2")
            .bind(project)
            .bind(name)
            .execute(&mut *tx)
            .await?
            .rows_affected()
            == 1;
    if done {
        emit_event(
            &mut *tx,
            "secrets.unbound",
            &format!("project:{project}"),
            json!({ "org": org, "project": project, "name": name, "by": by }),
        )
        .await?;
    }
    tx.commit().await?;
    Ok(done)
}

pub async fn touch_resolved(db: &Db, project: Uuid, names: &[String]) -> Result<(), sqlx::Error> {
    let mut conn = db.write().await?;
    sqlx::query(
        "update integrations.secret_bindings set last_resolved_at = now() \
         where project_id = $1 and name = any($2)",
    )
    .bind(project)
    .bind(names)
    .execute(&mut *conn)
    .await?;
    Ok(())
}

/// Names a machine declared that nothing is bound to.
pub async fn note_needs(
    db: &Db,
    project: Uuid,
    machine: Uuid,
    names: &[String],
) -> Result<(), sqlx::Error> {
    if names.is_empty() {
        return Ok(());
    }
    let mut conn = db.write().await?;
    sqlx::query(
        "insert into integrations.secret_needs (project_id, name, machine_id) \
         select $1, n, $2 from unnest($3::text[]) n \
         on conflict (project_id, name) do update set machine_id = $2, last_seen = now()",
    )
    .bind(project)
    .bind(machine)
    .bind(names)
    .execute(&mut *conn)
    .await?;
    Ok(())
}

pub async fn needs(db: &Db, project: Uuid) -> Result<Vec<(String, OffsetDateTime)>, sqlx::Error> {
    let mut conn = db.read().await?;
    sqlx::query_as(
        "select name, last_seen from integrations.secret_needs where project_id = $1 order by name",
    )
    .bind(project)
    .fetch_all(&mut *conn)
    .await
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct ApprovalRow {
    pub id: Uuid,
    pub name: String,
    pub machine_id: Uuid,
    pub boot: Option<Uuid>,
    pub status: String,
    pub created_at: OffsetDateTime,
}

/// The approval of `name` for this machine (and boot, under `every-use`),
/// asked for if there's none yet.
pub async fn approval(
    db: &Db,
    project: Uuid,
    name: &str,
    machine: Uuid,
    boot: Option<Uuid>,
) -> Result<ApprovalRow, sqlx::Error> {
    let mut conn = db.write().await?;
    let mut tx = conn.begin().await?;
    let created: Option<ApprovalRow> = sqlx::query_as(
        "insert into integrations.secret_approvals (id, project_id, name, machine_id, boot) \
         values ($1, $2, $3, $4, $5) on conflict do nothing \
         returning id, name, machine_id, boot, status, created_at",
    )
    .bind(Uuid::now_v7())
    .bind(project)
    .bind(name)
    .bind(machine)
    .bind(boot)
    .fetch_optional(&mut *tx)
    .await?;
    let row = match created {
        Some(row) => {
            emit_event(
                &mut *tx,
                "secrets.approval_requested",
                &format!("project:{project}"),
                json!({ "project": project, "name": name, "machine": machine, "approval": row.id }),
            )
            .await?;
            row
        }
        None => {
            sqlx::query_as(
                "select id, name, machine_id, boot, status, created_at from integrations.secret_approvals \
                 where project_id = $1 and name = $2 and machine_id = $3 and boot is not distinct from $4",
            )
            .bind(project)
            .bind(name)
            .bind(machine)
            .bind(boot)
            .fetch_one(&mut *tx)
            .await?
        }
    };
    tx.commit().await?;
    Ok(row)
}

pub async fn approvals(
    db: &Db,
    project: Uuid,
    pending_only: bool,
) -> Result<Vec<ApprovalRow>, sqlx::Error> {
    let mut conn = db.read().await?;
    sqlx::query_as(
        "select id, name, machine_id, boot, status, created_at from integrations.secret_approvals \
         where project_id = $1 and (not $2 or status = 'pending') order by created_at",
    )
    .bind(project)
    .bind(pending_only)
    .fetch_all(&mut *conn)
    .await
}

pub async fn decide_approval(
    db: &Db,
    org: Uuid,
    project: Uuid,
    id: Uuid,
    approve: bool,
    by: Uuid,
) -> Result<Option<ApprovalRow>, sqlx::Error> {
    let mut conn = db.write().await?;
    let mut tx = conn.begin().await?;
    let row: Option<ApprovalRow> = sqlx::query_as(
        "update integrations.secret_approvals set status = $3, decided_by = $4, decided_at = now() \
         where id = $1 and project_id = $2 returning id, name, machine_id, boot, status, created_at",
    )
    .bind(id)
    .bind(project)
    .bind(if approve { "approved" } else { "denied" })
    .bind(by)
    .fetch_optional(&mut *tx)
    .await?;
    if let Some(r) = &row {
        emit_event(
            &mut *tx,
            if approve { "secrets.approved" } else { "secrets.denied" },
            &format!("project:{project}"),
            json!({ "org": org, "project": project, "name": r.name, "machine": r.machine_id, "by": by }),
        )
        .await?;
    }
    tx.commit().await?;
    Ok(row)
}

/// The state the secrets a machine gets depend on, short of 1Password's
/// values: a change here changes `MachineSecrets.version`.
pub async fn secrets_state(db: &Db, project: Uuid, machine: Uuid) -> Result<String, sqlx::Error> {
    let mut conn = db.read().await?;
    sqlx::query_scalar(
        "select coalesce((select string_agg(b.name || ':' || b.reference || ':' || b.approval || ':' \
           || b.updated_at::text || ':' || c.status || ':' || c.updated_at::text, ',' order by b.name) \
           from integrations.secret_bindings b join integrations.op_connections c on c.id = b.connection_id \
           where b.project_id = $1), '') || '|' || \
         coalesce((select string_agg(a.name || ':' || a.status || ':' || coalesce(a.boot::text, ''), ',' \
           order by a.id) from integrations.secret_approvals a where a.project_id = $1 and a.machine_id = $2), '')",
    )
    .bind(project)
    .bind(machine)
    .fetch_one(&mut *conn)
    .await
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct SecretSettings {
    pub allow_save: bool,
    pub save_approval: String,
}

impl Default for SecretSettings {
    fn default() -> Self {
        Self {
            allow_save: true,
            save_approval: "always".into(),
        }
    }
}

pub async fn secret_settings(db: &Db, project: Uuid) -> Result<SecretSettings, sqlx::Error> {
    let mut conn = db.read().await?;
    Ok(sqlx::query_as(
        "select allow_save, save_approval from integrations.project_secret_settings where project_id = $1",
    )
    .bind(project)
    .fetch_optional(&mut *conn)
    .await?
    .unwrap_or_default())
}

pub async fn put_secret_settings(
    db: &Db,
    org: Uuid,
    project: Uuid,
    s: &SecretSettings,
    by: Option<Uuid>,
) -> Result<(), sqlx::Error> {
    let mut conn = db.write().await?;
    let mut tx = conn.begin().await?;
    sqlx::query(
        "insert into integrations.project_secret_settings (project_id, allow_save, save_approval) \
         values ($1, $2, $3) on conflict (project_id) do update set allow_save = $2, \
         save_approval = $3, updated_at = now()",
    )
    .bind(project)
    .bind(s.allow_save)
    .bind(&s.save_approval)
    .execute(&mut *tx)
    .await?;
    emit_event(
        &mut *tx,
        "project.secret_settings_changed",
        &format!("project:{project}"),
        json!({ "org": org, "project": project, "allow_save": s.allow_save,
                "save_approval": s.save_approval, "by": by }),
    )
    .await?;
    tx.commit().await
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct Save {
    pub id: Uuid,
    pub project_id: Uuid,
    pub machine_id: Option<Uuid>,
    pub thread_id: Option<Uuid>,
    pub acting_as: Uuid,
    pub name: String,
    pub kind: String,
    pub host: Option<String>,
    pub command: Option<String>,
    pub connection_id: Uuid,
    pub vault: String,
    pub title: String,
    pub replace: bool,
    pub bind: bool,
    pub wrapped_dek: Option<Vec<u8>>,
    pub ciphertext: Option<Vec<u8>>,
    pub status: String,
    pub item_id: Option<String>,
    pub reference: Option<String>,
    pub attempts: i32,
    pub error: Option<String>,
    pub created_at: OffsetDateTime,
    pub saved_at: Option<OffsetDateTime>,
}

macro_rules! save {
    () => {
        "select id, project_id, machine_id, thread_id, acting_as, name, kind, host, command, \
     connection_id, vault, title, replace, bind, wrapped_dek, ciphertext, status, item_id, reference, \
     attempts, error, created_at, saved_at from integrations.secret_saves"
    };
}

/// Queue a save: waiting for approval, or for the writer.
pub async fn add_save(db: &Db, org: Uuid, s: &Save) -> Result<(), sqlx::Error> {
    let mut conn = db.write().await?;
    let mut tx = conn.begin().await?;
    sqlx::query(
        "insert into integrations.secret_saves (id, project_id, machine_id, thread_id, acting_as, \
         name, kind, host, command, connection_id, vault, title, replace, bind, wrapped_dek, \
         ciphertext, status, reference) \
         values ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16, $17, $18)",
    )
    .bind(s.id)
    .bind(s.project_id)
    .bind(s.machine_id)
    .bind(s.thread_id)
    .bind(s.acting_as)
    .bind(&s.name)
    .bind(&s.kind)
    .bind(&s.host)
    .bind(&s.command)
    .bind(s.connection_id)
    .bind(&s.vault)
    .bind(&s.title)
    .bind(s.replace)
    .bind(s.bind)
    .bind(&s.wrapped_dek)
    .bind(&s.ciphertext)
    .bind(&s.status)
    .bind(&s.reference)
    .execute(&mut *tx)
    .await?;
    emit_event(
        &mut *tx,
        "secrets.save_requested",
        &format!("project:{}", s.project_id),
        json!({ "org": org, "project": s.project_id, "save": s.id, "name": s.name, "kind": s.kind,
                "machine": s.machine_id, "thread": s.thread_id, "acting_as": s.acting_as,
                "status": s.status }),
    )
    .await?;
    tx.commit().await
}

pub async fn saves(db: &Db, project: Uuid) -> Result<Vec<Save>, sqlx::Error> {
    let mut conn = db.read().await?;
    sqlx::query_as(concat!(
        save!(),
        " where project_id = $1 order by created_at desc"
    ))
    .bind(project)
    .fetch_all(&mut *conn)
    .await
}

pub async fn get_save(db: &Db, id: Uuid) -> Result<Option<Save>, sqlx::Error> {
    let mut conn = db.read().await?;
    sqlx::query_as(concat!(save!(), " where id = $1"))
        .bind(id)
        .fetch_optional(&mut *conn)
        .await
}

/// An approver's decision on a pending save, possibly renaming it or
/// sending it to another vault.
pub struct SaveDecision<'a> {
    pub approve: bool,
    pub name: &'a str,
    pub title: &'a str,
    pub vault: &'a str,
    pub by: Uuid,
}

pub async fn decide_save(
    db: &Db,
    org: Uuid,
    id: Uuid,
    d: &SaveDecision<'_>,
) -> Result<bool, sqlx::Error> {
    let SaveDecision {
        approve,
        name,
        title,
        vault,
        by,
    } = *d;
    let mut conn = db.write().await?;
    let mut tx = conn.begin().await?;
    let project: Option<Uuid> = sqlx::query_scalar(
        "update integrations.secret_saves set status = case when $2 then 'queued' else 'rejected' end, \
         wrapped_dek = case when $2 then wrapped_dek end, ciphertext = case when $2 then ciphertext end, \
         name = $3, title = $4, vault = $5, decided_by = $6, next_attempt_at = now() \
         where id = $1 and status = 'pending_approval' returning project_id",
    )
    .bind(id)
    .bind(approve)
    .bind(name)
    .bind(title)
    .bind(vault)
    .bind(by)
    .fetch_optional(&mut *tx)
    .await?;
    if let Some(project) = project {
        emit_event(
            &mut *tx,
            if approve {
                "secrets.save_approved"
            } else {
                "secrets.save_rejected"
            },
            &format!("project:{project}"),
            json!({ "org": org, "project": project, "save": id, "name": name, "by": by }),
        )
        .await?;
    }
    tx.commit().await?;
    Ok(project.is_some())
}

/// Claim the next queued save that's due, for the writer, pushing its next
/// attempt out so another node doesn't take it meanwhile.
pub async fn claim_save(db: &Db) -> Result<Option<Save>, sqlx::Error> {
    let mut conn = db.write().await?;
    let mut tx = conn.begin().await?;
    let id: Option<Uuid> = sqlx::query_scalar(
        "select id from integrations.secret_saves where status = 'queued' and next_attempt_at <= now() \
         order by next_attempt_at limit 1 for update skip locked",
    )
    .fetch_optional(&mut *tx)
    .await?;
    let Some(id) = id else {
        return Ok(None);
    };
    sqlx::query(
        "update integrations.secret_saves set attempts = attempts + 1, \
         next_attempt_at = now() + interval '5 minutes' where id = $1",
    )
    .bind(id)
    .execute(&mut *tx)
    .await?;
    let save = sqlx::query_as(concat!(save!(), " where id = $1"))
        .bind(id)
        .fetch_one(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(Some(save))
}

/// A save was written: the value goes, and `bind` binds the name.
pub async fn saved(
    db: &Db,
    org: Uuid,
    s: &Save,
    item: &str,
    reference: &str,
) -> Result<(), sqlx::Error> {
    let mut conn = db.write().await?;
    let mut tx = conn.begin().await?;
    sqlx::query(
        "update integrations.secret_saves set status = 'saved', wrapped_dek = null, ciphertext = null, \
         item_id = $2, reference = $3, error = null, saved_at = now() where id = $1",
    )
    .bind(s.id)
    .bind(item)
    .bind(reference)
    .execute(&mut *tx)
    .await?;
    emit_event(
        &mut *tx,
        "secrets.saved",
        &format!("project:{}", s.project_id),
        json!({ "org": org, "project": s.project_id, "save": s.id, "name": s.name,
                "reference": reference, "machine": s.machine_id, "thread": s.thread_id,
                "acting_as": s.acting_as }),
    )
    .await?;
    if s.bind {
        bind_in(
            &mut tx,
            &NewBinding {
                org,
                project: s.project_id,
                name: &s.name,
                connection: s.connection_id,
                reference,
                approval: "none",
                created_item: true,
                by: None,
            },
        )
        .await?;
    }
    tx.commit().await
}

/// A save failed: try again at `retry_at`, or give up (`retry_at` None).
pub async fn save_failed(
    db: &Db,
    id: Uuid,
    error: &str,
    retry_at: Option<OffsetDateTime>,
) -> Result<(), sqlx::Error> {
    let mut conn = db.write().await?;
    sqlx::query(
        "update integrations.secret_saves set error = $2, \
         status = case when $3::timestamptz is null then 'failed' else status end, \
         next_attempt_at = coalesce($3, next_attempt_at), \
         wrapped_dek = case when $3::timestamptz is null then null else wrapped_dek end, \
         ciphertext = case when $3::timestamptz is null then null else ciphertext end \
         where id = $1",
    )
    .bind(id)
    .bind(error)
    .bind(retry_at)
    .execute(&mut *conn)
    .await?;
    Ok(())
}

/// Items Anastro created for the project, by item ID: the only ones a save
/// may replace (§19.7).
pub async fn created_items(
    db: &Db,
    project: Uuid,
) -> Result<Vec<(String, String, String)>, sqlx::Error> {
    let mut conn = db.read().await?;
    sqlx::query_as(
        "select name, item_id, vault from integrations.secret_saves \
         where project_id = $1 and status = 'saved' and item_id is not null order by saved_at",
    )
    .bind(project)
    .fetch_all(&mut *conn)
    .await
}

/// Raw guest contents-write credentials minted before prefix enforcement was enabled.
pub async fn guest_write_tokens(db: &Db) -> Result<Vec<LiveToken>, sqlx::Error> {
    let mut conn = db.read().await?;
    sqlx::query_as("select t.id, p.org_id, t.machine_id, t.repo, t.wrapped_dek, t.ciphertext from integrations.git_tokens t join auth.projects p on p.id = t.project_id where t.guest_write and t.revoked_at is null and t.expires_at > now()")
        .fetch_all(&mut *conn).await
}

/// A flow waiting on its provider's redirect (§11.5).
pub struct NewRedirect<'a> {
    pub state_hash: &'a [u8],
    pub flow: &'a str,
    pub client: &'a str,
    pub user: Uuid,
    pub claim_hash: &'a [u8],
    pub ttl: time::Duration,
}

/// Keep a flow's place in the redirect store, and drop expired ones.
pub async fn create_redirect(db: &Db, r: &NewRedirect<'_>) -> Result<(), sqlx::Error> {
    let mut conn = db.write().await?;
    sqlx::query("delete from integrations.redirects where expires_at < now()")
        .execute(&mut *conn)
        .await?;
    sqlx::query(
        "insert into integrations.redirects (state_hash, flow, client, user_id, claim_hash, expires_at) \
         values ($1, $2, $3, $4, $5, now() + $6)",
    )
    .bind(r.state_hash)
    .bind(r.flow)
    .bind(r.client)
    .bind(r.user)
    .bind(r.claim_hash)
    .bind(r.ttl)
    .execute(&mut *conn)
    .await?;
    Ok(())
}

/// The provider's redirect, kept for the flow's client: the first one wins.
/// Returns the client kind the flow recorded, or `None` for a state that
/// isn't waiting (unknown, expired, already landed).
pub async fn land_redirect(
    db: &Db,
    state_hash: &[u8],
    flow: &str,
    params: &serde_json::Value,
    verifier_hash: &[u8],
) -> Result<Option<String>, sqlx::Error> {
    let mut conn = db.write().await?;
    sqlx::query_scalar(
        "update integrations.redirects set params = $3, verifier_hash = $4 \
         where state_hash = $1 and flow = $2 and params is null and expires_at > now() \
         returning client",
    )
    .bind(state_hash)
    .bind(flow)
    .bind(params)
    .bind(verifier_hash)
    .fetch_optional(&mut *conn)
    .await
}

/// What claiming a redirect found.
#[derive(Debug, PartialEq, Eq)]
pub enum Claim {
    /// Taken, once: the provider's parameters.
    Landed(serde_json::Value),
    /// The flow is the caller's, but the redirect hasn't come back yet.
    Waiting,
    /// It landed, and the claim needs the code the landing gave the browser.
    NeedsVerifier,
    /// Another code: the redirect is spent, and the flow starts again.
    WrongVerifier,
    Unknown,
}

/// The parameters of a redirect `user` started, for the holder of its claim
/// secret with the code its landing gave the browser, once.
pub async fn claim_redirect(
    db: &Db,
    state_hash: &[u8],
    user: Uuid,
    claim_hash: &[u8],
    verifier_hash: Option<&[u8]>,
) -> Result<Claim, sqlx::Error> {
    let mut conn = db.write().await?;
    let row: Option<(Option<serde_json::Value>, Option<Vec<u8>>)> = sqlx::query_as(
        "select params, verifier_hash from integrations.redirects \
         where state_hash = $1 and user_id = $2 and claim_hash = $3 and expires_at > now()",
    )
    .bind(state_hash)
    .bind(user)
    .bind(claim_hash)
    .fetch_optional(&mut *conn)
    .await?;
    Ok(match row {
        None => Claim::Unknown,
        Some((None, _)) => Claim::Waiting,
        Some((Some(_), _)) if verifier_hash.is_none() => Claim::NeedsVerifier,
        Some((Some(_), stored)) if stored.as_deref() != verifier_hash => {
            sqlx::query("delete from integrations.redirects where state_hash = $1")
                .bind(state_hash)
                .execute(&mut *conn)
                .await?;
            Claim::WrongVerifier
        }
        Some((Some(_), _)) => {
            let taken: Option<serde_json::Value> = sqlx::query_scalar(
                "delete from integrations.redirects where state_hash = $1 and params is not null \
                 returning params",
            )
            .bind(state_hash)
            .fetch_optional(&mut *conn)
            .await?;
            taken.map_or(Claim::Unknown, Claim::Landed)
        }
    })
}

/// Record that `node`, registered with `endpoint_id`, runs a release that
/// reads org-sealed values up to `format` (§18.8). False until `auth.nodes`
/// holds the node with that endpoint: a reinstalled node's old row (whose
/// record its registration drops) doesn't count.
pub async fn record_seal_reader(
    db: &Db,
    node: &str,
    endpoint_id: &str,
    format: i32,
) -> Result<bool, sqlx::Error> {
    let mut conn = db.write().await?;
    let done = sqlx::query(
        "insert into integrations.seal_readers (node, endpoint_id, format) \
         select name, endpoint_id, $3 from auth.nodes where name = $1 and endpoint_id = $2 \
         on conflict (node) do update set endpoint_id = excluded.endpoint_id, \
             format = excluded.format, recorded_at = now()",
    )
    .bind(node)
    .bind(endpoint_id)
    .bind(format)
    .execute(&mut *conn)
    .await?;
    Ok(done.rows_affected() > 0)
}

/// Whether every control-plane node (`auth.nodes`) reads `format`, as
/// recorded for the endpoint it's registered with: only then may values be
/// sealed in it.
pub async fn every_node_reads(db: &Db, format: i32) -> Result<bool, sqlx::Error> {
    let mut conn = db.read().await?;
    sqlx::query_scalar(
        "select not exists (select from auth.nodes n where not exists \
           (select from integrations.seal_readers r \
             where r.node = n.name and r.endpoint_id = n.endpoint_id and r.format >= $1))",
    )
    .bind(format)
    .fetch_one(&mut *conn)
    .await
}
