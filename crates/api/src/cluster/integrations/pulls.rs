//! A thread's pull requests (§19.1, §15.3): the ones that belong to it, each
//! read from GitHub with an installation token for its repository, and
//! reviews, merges and the rest done as the person (by their linked GitHub
//! account) or, without one, as the app.

use std::collections::HashMap;
use std::sync::Mutex;

use anastro_api_types::Problem;
use anastro_api_types::pull_requests::{
    ActingKind, CheckState, ChecksState, CreateReviewComment, DiffSide, GithubActingAs, GuideStop,
    LinkPullRequest, LinkSource, MergeMethod, OpenPullRequest, PullRequestActed, PullRequestAction,
    PullRequestActionRequest, PullRequestActor, PullRequestCheck, PullRequestDetail,
    PullRequestFile, PullRequestFiles, PullRequestGuide, PullRequestState, PullRequestSummary,
    ReviewVerdict, SetFileViewed, SetPullRequestStack, SubmitReview, ThreadPullRequest,
    ThreadPullRequests, TimelineItem, TimelineKind, ViewedState,
};
use anastro_db::Db;
use anastro_db::integrations::{self as store, Repo};
use anastro_db::pull_requests as links;
use anastro_integrations::github::pulls::{self as gh, parse_pull_ref};
use anastro_integrations::github::{GithubError, InstallationToken};
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::{Extension, Json};
use futures::StreamExt;
use serde_json::json;
use time::OffsetDateTime;
use utoipa_axum::{router::OpenApiRouter, routes};
use uuid::Uuid;

use super::{Integrations, LoadedApp, github, github_error, integrations, now};
use crate::auth::live::LiveAuthorization;
use crate::auth::{Access, Principal, Resource};
use crate::{ApiError, AppState};

pub fn router() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(list_thread_pull_requests, link_thread_pull_request))
        .routes(routes!(open_thread_pull_request))
        .routes(routes!(get_thread_pull_request, unlink_thread_pull_request))
        .routes(routes!(list_pull_request_files))
        .routes(routes!(submit_pull_request_review))
        .routes(routes!(act_on_pull_request))
        .routes(routes!(set_pull_request_file_viewed))
        .routes(routes!(put_pull_request_guide))
        .routes(routes!(create_pull_request_comment))
        .routes(routes!(set_pull_request_stack))
        .routes(routes!(pull_request_events))
}

/// Installation tokens by installation, repository name and write, until
/// five minutes before they expire.
pub type TokenCache = Mutex<HashMap<(i64, String, bool), InstallationToken>>;

fn bad(m: impl Into<String>) -> ApiError {
    ApiError::new(StatusCode::BAD_REQUEST, m)
}

/// A repository of the thread's project, by `owner/name`.
pub(super) struct Target {
    pub(super) owner: String,
    pub(super) name: String,
    pub(super) full: String,
    pub(super) repo: Repo,
}

pub(super) async fn target(
    db: &Db,
    project: Uuid,
    owner: &str,
    name: &str,
) -> Result<Target, ApiError> {
    let (owner, name) = anastro_integrations::github::parse_repo(&format!("{owner}/{name}"))
        .ok_or_else(|| bad("not a repository"))?;
    let full = format!("{owner}/{name}");
    let repo = store::usable_repo(db, project, &full)
        .await?
        .ok_or_else(|| {
            ApiError::new(
                StatusCode::NOT_FOUND,
                format!(
                    "{full} isn't one of the project's repositories (`anastroctl project repos`)"
                ),
            )
        })?;
    Ok(Target {
        owner,
        name,
        full,
        repo,
    })
}

/// The project's only repository, for references without one.
async fn only_repo(db: &Db, project: Uuid) -> Result<(String, String), ApiError> {
    let repos = store::repos(db, project).await?;
    match repos.as_slice() {
        [r] => anastro_integrations::github::parse_repo(&r.repo)
            .ok_or_else(|| bad("the project's repository has no owner/name")),
        [] => Err(bad("the project has no repositories")),
        _ => Err(bad(
            "the project has several repositories: say which, as owner/name#12 or a URL",
        )),
    }
}

fn project_of(r: &Resource) -> Result<Uuid, ApiError> {
    r.project
        .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "no such thread"))
}

impl Integrations {
    /// An installation token for the repository: pull requests at `write`,
    /// contents at `write` for merges, checks and statuses read (checks and
    /// statuses left out for an app without them).
    async fn repo_token(
        &self,
        app: &LoadedApp,
        t: &Target,
        write: bool,
    ) -> Result<String, ApiError> {
        let key = (t.repo.installation_id, t.name.clone(), write);
        if let Some(tok) = self.pr_tokens.lock().expect("token cache").get(&key)
            && tok.expires_at > now() + time::Duration::minutes(5)
        {
            return Ok(tok.token.clone());
        }
        let api = &self.github()?.api;
        let pr = if write { "write" } else { "read" };
        let mut permissions = json!({
            "contents": pr, "pull_requests": pr, "metadata": "read",
            "checks": "read", "statuses": "read",
        });
        let inst = t.repo.installation_id as u64;
        let tok = match api
            .installation_token_with(&app.key, inst, &t.name, permissions.clone())
            .await
        {
            Err(GithubError::Status { status: 422, .. }) => {
                let p = permissions.as_object_mut().expect("an object");
                p.remove("checks");
                p.remove("statuses");
                api.installation_token_with(&app.key, inst, &t.name, permissions)
                    .await
            }
            other => other,
        }
        .map_err(github_error)?;
        self.pr_tokens
            .lock()
            .expect("token cache")
            .insert(key, tok.clone());
        Ok(tok.token)
    }
}

/// Who acts on GitHub for this caller: the person (a user, or a thread's
/// acting-as user) by their linked account, else the app where the project
/// grants write and the cluster doesn't insist on users' own access.
struct Acting {
    view: GithubActingAs,
    token: Option<String>,
    user: Option<Uuid>,
}

async fn acting(
    i: &Integrations,
    db: &Db,
    app: &LoadedApp,
    principal: &Principal,
    access: &Access,
    t: &Target,
) -> Result<Acting, ApiError> {
    let person = match principal {
        Principal::User { id, .. } => Some(*id),
        Principal::Thread { acting_as, .. } => Some(*acting_as),
        _ => None,
    };
    let editor = matches!(access.project.as_deref(), Some("owner" | "editor"));
    let linked = match person {
        Some(u) => github::user_token_and_login(i, db, app, u).await?,
        None => None,
    };
    let no = |kind, login: String, reason: &str| Acting {
        view: GithubActingAs {
            kind,
            login,
            can_act: false,
            reason: Some(reason.into()),
        },
        token: None,
        user: person,
    };
    if !editor {
        return Ok(no(
            if linked.is_some() {
                ActingKind::User
            } else {
                ActingKind::App
            },
            linked.map_or_else(|| app.bot(), |l| l.1),
            "viewers of the project can't act on its pull requests",
        ));
    }
    if let Some((token, login)) = linked {
        return Ok(Acting {
            view: GithubActingAs {
                kind: ActingKind::User,
                login,
                can_act: true,
                reason: None,
            },
            token: Some(token),
            user: person,
        });
    }
    if i.github()?.require_user_access {
        return Ok(no(
            ActingKind::App,
            app.bot(),
            "this cluster acts on GitHub only as you: link your GitHub account (Settings → Account)",
        ));
    }
    if !t.repo.write {
        return Ok(no(
            ActingKind::App,
            app.bot(),
            "the project has this repository read-only; link your GitHub account to act as yourself",
        ));
    }
    Ok(Acting {
        view: GithubActingAs {
            kind: ActingKind::App,
            login: app.bot(),
            can_act: true,
            reason: None,
        },
        token: Some(i.repo_token(app, t, true).await?),
        user: person,
    })
}

fn actor(a: Option<&gh::Actor>) -> Option<PullRequestActor> {
    a.map(|a| PullRequestActor {
        login: a.login.clone(),
        avatar_url: a.avatar_url.clone(),
        bot: a.kind == "Bot" || a.login.ends_with("[bot]"),
    })
}

fn pr_state(pr: &gh::PullRequest) -> PullRequestState {
    if pr.merged || pr.merged_at.is_some() {
        PullRequestState::Merged
    } else if pr.state == "open" {
        PullRequestState::Open
    } else {
        PullRequestState::Closed
    }
}

fn checks(runs: &[gh::CheckRun], statuses: &[gh::Status]) -> Vec<PullRequestCheck> {
    let mut out: Vec<PullRequestCheck> = runs
        .iter()
        .map(|r| PullRequestCheck {
            name: r.name.clone(),
            state: match (r.status.as_str(), r.conclusion.as_deref()) {
                ("completed", Some("success")) => CheckState::Success,
                ("completed", Some("neutral")) => CheckState::Neutral,
                ("completed", Some("skipped")) => CheckState::Skipped,
                ("completed", _) => CheckState::Failure,
                _ => CheckState::Pending,
            },
            url: r.html_url.clone(),
            description: None,
        })
        .collect();
    out.extend(statuses.iter().map(|s| PullRequestCheck {
        name: s.context.clone(),
        state: match s.state.as_str() {
            "success" => CheckState::Success,
            "pending" => CheckState::Pending,
            _ => CheckState::Failure,
        },
        url: s.target_url.clone(),
        description: s.description.clone(),
    }));
    out
}

fn checks_state(checks: &[PullRequestCheck]) -> Option<ChecksState> {
    if checks.iter().any(|c| c.state == CheckState::Failure) {
        Some(ChecksState::Failure)
    } else if checks.iter().any(|c| c.state == CheckState::Pending) {
        Some(ChecksState::Pending)
    } else if checks.is_empty() {
        None
    } else {
        Some(ChecksState::Success)
    }
}

/// Its checks; none when the token can't read them.
async fn read_checks(
    api: &anastro_integrations::github::Github,
    token: &str,
    t: &Target,
    sha: &str,
) -> Vec<PullRequestCheck> {
    let (runs, statuses) = tokio::join!(
        api.check_runs(token, &t.owner, &t.name, sha),
        api.statuses(token, &t.owner, &t.name, sha)
    );
    checks(&runs.unwrap_or_default(), &statuses.unwrap_or_default())
}

fn not_found(t: &Target, number: u64) -> ApiError {
    ApiError::new(
        StatusCode::NOT_FOUND,
        format!("{}#{number} isn't a pull request", t.full),
    )
}

async fn summary(
    i: &Integrations,
    app: &LoadedApp,
    t: &Target,
    number: u64,
) -> Result<PullRequestSummary, ApiError> {
    let api = &i.github()?.api;
    let token = i.repo_token(app, t, false).await?;
    let pr = api
        .pull(&token, &t.owner, &t.name, number)
        .await
        .map_err(github_error)?
        .ok_or_else(|| not_found(t, number))?;
    let checks = read_checks(api, &token, t, &pr.head.sha).await;
    Ok(PullRequestSummary {
        title: pr.title.clone(),
        state: pr_state(&pr),
        draft: pr.draft,
        author: actor(pr.user.as_ref()),
        head_branch: pr.head.name.clone(),
        base_branch: pr.base.name.clone(),
        additions: pr.additions,
        deletions: pr.deletions,
        changed_files: pr.changed_files,
        checks: checks_state(&checks),
        updated_at: pr.updated_at,
    })
}

fn url(i: &Integrations, repo: &str, number: u64) -> Result<String, ApiError> {
    Ok(format!("{}/{repo}/pull/{number}", i.github()?.api.web_url))
}

fn source(s: &str) -> LinkSource {
    match s {
        "agent" => LinkSource::Agent,
        "created" => LinkSource::Created,
        _ => LinkSource::Manual,
    }
}

async fn row(
    i: &Integrations,
    db: &Db,
    app: &LoadedApp,
    project: Uuid,
    l: links::Link,
) -> Result<ThreadPullRequest, ApiError> {
    let number = l.number as u64;
    let (owner, name) = l.repo.split_once('/').unwrap_or((&l.repo, ""));
    let read = match target(db, project, owner, name).await {
        Ok(t) => summary(i, app, &t, number).await,
        Err(e) => Err(e),
    };
    let (summary, error) = match read {
        Ok(s) => (Some(s), None),
        Err(e) => (None, Some(e.detail.unwrap_or_default())),
    };
    Ok(ThreadPullRequest {
        depends_on: l.depends_on.map(|n| n as u64),
        url: url(i, &l.repo, number)?,
        repo: l.repo,
        number,
        source: source(&l.source),
        linked_by: l.linked_by,
        linked_at: l.linked_at,
        summary,
        error,
    })
}

/// The thread's pull requests, newest link first, each as GitHub has it now.
#[utoipa::path(
    get,
    path = "/v1/threads/{id}/pull-requests",
    tag = "pull_requests",
    operation_id = "list_thread_pull_requests",
    extensions(
        ("x-roles" = json!(["project:viewer", "thread"])),
        ("x-resource" = json!({ "kind": "thread", "path": "id" })),
    ),
    params(("id" = Uuid, Path)),
    responses(
        (status = 200, body = ThreadPullRequests),
        (status = 409, description = "The cluster has no GitHub App", body = Problem),
        (status = 503, description = "GitHub isn't enabled", body = Problem),
    )
)]
async fn list_thread_pull_requests(
    State(state): State<AppState>,
    Extension(thread): Extension<Resource>,
) -> Result<Json<ThreadPullRequests>, ApiError> {
    let (i, db) = integrations(&state)?;
    i.github()?;
    let app = i.app(db).await?;
    let project = project_of(&thread)?;
    let rows = futures::future::join_all(
        links::list(db, thread.id)
            .await?
            .into_iter()
            .map(|l| row(i, db, &app, project, l)),
    )
    .await;
    Ok(Json(ThreadPullRequests {
        pull_requests: rows.into_iter().collect::<Result<_, _>>()?,
        synced_at: now(),
    }))
}

/// Link a pull request to the thread by its URL (or `owner/name#12`, or
/// `#12` when the project has one repository). It must be in one of the
/// project's repositories. A thread's own token links it as the agent's.
#[utoipa::path(
    post,
    path = "/v1/threads/{id}/pull-requests",
    tag = "pull_requests",
    operation_id = "link_thread_pull_request",
    extensions(
        ("x-roles" = json!(["project:editor", "thread"])),
        ("x-resource" = json!({ "kind": "thread", "path": "id" })),
    ),
    params(("id" = Uuid, Path)),
    request_body = LinkPullRequest,
    responses(
        (status = 200, body = ThreadPullRequest),
        (status = 400, body = Problem),
        (status = 404, body = Problem),
    )
)]
async fn link_thread_pull_request(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Extension(thread): Extension<Resource>,
    Json(req): Json<LinkPullRequest>,
) -> Result<Json<ThreadPullRequest>, ApiError> {
    let (i, db) = integrations(&state)?;
    let api = &i.github()?.api;
    let app = i.app(db).await?;
    let project = project_of(&thread)?;
    let web_host = api.web_url.split("://").nth(1).unwrap_or("github.com");
    let (repo, number) = parse_pull_ref(&req.url, web_host)
        .ok_or_else(|| bad("not a pull request: its URL, owner/name#12, or #12"))?;
    let (owner, name) = match repo {
        Some(r) => r,
        None => only_repo(db, project).await?,
    };
    let t = target(db, project, &owner, &name).await?;
    let summary = summary(i, &app, &t, number).await?;
    let (source, by) = match &principal {
        Principal::Thread { acting_as, .. } => ("agent", Some(*acting_as)),
        p => ("manual", p.user()),
    };
    links::link(
        db,
        thread.org,
        thread.id,
        &t.full,
        number as i64,
        source,
        by,
    )
    .await?;
    let l = links::get(db, thread.id, &t.full, number as i64)
        .await?
        .expect("just linked");
    Ok(Json(ThreadPullRequest {
        depends_on: l.depends_on.map(|n| n as u64),
        url: url(i, &t.full, number)?,
        repo: t.full,
        number,
        source: self::source(&l.source),
        linked_by: l.linked_by,
        linked_at: l.linked_at,
        summary: Some(summary),
        error: None,
    }))
}

/// Open a pull request from a pushed branch, as the acting-as user by their
/// linked account or as the app, and link it to the thread as opened from it.
#[utoipa::path(
    post,
    path = "/v1/threads/{id}/pull-requests/open",
    tag = "pull_requests",
    operation_id = "open_thread_pull_request",
    extensions(
        ("x-roles" = json!(["project:editor", "thread"])),
        ("x-resource" = json!({ "kind": "thread", "path": "id" })),
    ),
    params(("id" = Uuid, Path)),
    request_body = OpenPullRequest,
    responses(
        (status = 200, body = ThreadPullRequest),
        (status = 400, body = Problem),
        (status = 403, body = Problem),
        (status = 404, body = Problem),
    )
)]
async fn open_thread_pull_request(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Extension(access): Extension<Access>,
    Extension(thread): Extension<Resource>,
    Json(req): Json<OpenPullRequest>,
) -> Result<Json<ThreadPullRequest>, ApiError> {
    let (i, db) = integrations(&state)?;
    let api = &i.github()?.api;
    let app = i.app(db).await?;
    let project = project_of(&thread)?;
    if req.title.trim().is_empty() || req.head.trim().is_empty() {
        return Err(bad("a pull request needs a title and a head branch"));
    }
    let (owner, name) = match req.repo.as_deref() {
        Some(r) => anastro_integrations::github::parse_repo(r)
            .filter(|_| r.trim_matches('/').split('/').count() == 2)
            .ok_or_else(|| bad("repo must be owner/name"))?,
        None => only_repo(db, project).await?,
    };
    let t = target(db, project, &owner, &name).await?;
    let a = acting(i, db, &app, &principal, &access, &t).await?;
    let token = a.token.clone().ok_or_else(|| {
        ApiError::new(
            StatusCode::FORBIDDEN,
            a.view.reason.clone().unwrap_or_default(),
        )
    })?;
    let base = match req.base {
        Some(b) => b,
        None => {
            let read = i.repo_token(&app, &t, false).await?;
            api.repo_settings(&read, &t.owner, &t.name)
                .await
                .ok()
                .and_then(|s| s.default_branch)
                .unwrap_or_else(|| "main".into())
        }
    };
    let pr = api
        .create_pull(
            &token, &t.owner, &t.name, &req.title, &req.head, &base, &req.body, req.draft,
        )
        .await
        .map_err(github_error)?;
    let by = a.user;
    links::link(
        db,
        thread.org,
        thread.id,
        &t.full,
        pr.number as i64,
        "created",
        by,
    )
    .await?;
    if let Some(u) = by {
        links::record_action(
            db,
            thread.org,
            thread.id,
            &t.full,
            pr.number as i64,
            "open",
            u,
            &a.view.login,
        )
        .await?;
    }
    let l = links::get(db, thread.id, &t.full, pr.number as i64)
        .await?
        .expect("just linked");
    Ok(Json(ThreadPullRequest {
        depends_on: l.depends_on.map(|n| n as u64),
        url: pr.html_url.clone(),
        repo: t.full,
        number: pr.number,
        source: source(&l.source),
        linked_by: l.linked_by,
        linked_at: l.linked_at,
        summary: Some(PullRequestSummary {
            title: pr.title.clone(),
            state: pr_state(&pr),
            draft: pr.draft,
            author: actor(pr.user.as_ref()),
            head_branch: pr.head.name.clone(),
            base_branch: pr.base.name.clone(),
            additions: pr.additions,
            deletions: pr.deletions,
            changed_files: pr.changed_files,
            checks: None,
            updated_at: pr.updated_at,
        }),
        error: None,
    }))
}

fn timeline(
    commits: Vec<gh::Commit>,
    reviews: Vec<gh::Review>,
    comments: Vec<gh::Comment>,
    review_comments: Vec<gh::Comment>,
    opened: OffsetDateTime,
) -> Vec<TimelineItem> {
    let mut out = Vec::new();
    for c in commits {
        out.push(TimelineItem {
            kind: TimelineKind::Commit,
            id: c.sha,
            author: actor(c.author.as_ref()),
            at: c.commit.author.and_then(|a| a.date).unwrap_or(opened),
            body: c.commit.message,
            state: None,
            path: None,
            line: None,
            diff_hunk: None,
            side: None,
            outdated: false,
            in_reply_to: None,
            url: c.html_url,
        });
    }
    for r in reviews.into_iter().filter(|r| r.state != "PENDING") {
        out.push(TimelineItem {
            kind: TimelineKind::Review,
            id: r.id.to_string(),
            author: actor(r.user.as_ref()),
            at: r.submitted_at.unwrap_or(opened),
            body: r.body.unwrap_or_default(),
            state: Some(r.state.to_ascii_lowercase()),
            path: None,
            line: None,
            diff_hunk: None,
            side: None,
            outdated: false,
            in_reply_to: None,
            url: r.html_url,
        });
    }
    for (kind, list) in [
        (TimelineKind::Comment, comments),
        (TimelineKind::ReviewComment, review_comments),
    ] {
        for c in list {
            out.push(TimelineItem {
                kind,
                id: c.id.to_string(),
                author: actor(c.user.as_ref()),
                at: c.created_at,
                body: c.body,
                state: None,
                line: c.line.or(c.original_line),
                path: c.path,
                diff_hunk: c.diff_hunk,
                side: c.side.as_deref().map(|s| {
                    if s == "LEFT" {
                        DiffSide::Left
                    } else {
                        DiffSide::Right
                    }
                }),
                outdated: kind == TimelineKind::ReviewComment && c.line.is_none(),
                in_reply_to: c.in_reply_to_id.map(|id| id.to_string()),
                url: c.html_url,
            });
        }
    }
    out.sort_by_key(|t| t.at);
    out
}

/// A pull request in one of the thread's project's repositories: summary,
/// checks and timeline (commits, reviews, comments), and who acting on it
/// from here would be on GitHub.
#[utoipa::path(
    get,
    path = "/v1/threads/{id}/pull-requests/{owner}/{name}/{number}",
    tag = "pull_requests",
    operation_id = "get_thread_pull_request",
    extensions(
        ("x-roles" = json!(["project:viewer", "thread"])),
        ("x-resource" = json!({ "kind": "thread", "path": "id" })),
    ),
    params(("id" = Uuid, Path), ("owner" = String, Path), ("name" = String, Path), ("number" = u64, Path)),
    responses((status = 200, body = PullRequestDetail), (status = 404, body = Problem))
)]
async fn get_thread_pull_request(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Extension(access): Extension<Access>,
    Extension(thread): Extension<Resource>,
    Path((_thread, owner, name, number)): Path<(Uuid, String, String, u64)>,
) -> Result<Json<PullRequestDetail>, ApiError> {
    let (i, db) = integrations(&state)?;
    let api = &i.github()?.api;
    let app = i.app(db).await?;
    let t = target(db, project_of(&thread)?, &owner, &name).await?;
    let token = i.repo_token(&app, &t, false).await?;
    let (o, n, tok) = (&t.owner, &t.name, token.as_str());
    let pr = api
        .pull(tok, o, n, number)
        .await
        .map_err(github_error)?
        .ok_or_else(|| not_found(&t, number))?;
    let (commits, reviews, comments, review_comments, settings, checks) = tokio::join!(
        api.pull_commits(tok, o, n, number),
        api.pull_reviews(tok, o, n, number),
        api.issue_comments(tok, o, n, number),
        api.review_comments(tok, o, n, number),
        api.repo_settings(tok, o, n),
        read_checks(api, tok, &t, &pr.head.sha),
    );
    let settings = settings.unwrap_or_default();
    let merge_methods = [
        (settings.allow_merge_commit, MergeMethod::Merge),
        (settings.allow_squash_merge, MergeMethod::Squash),
        (settings.allow_rebase_merge, MergeMethod::Rebase),
    ]
    .into_iter()
    .filter(|(allowed, _)| allowed.unwrap_or(true))
    .map(|(_, m)| m)
    .collect();
    let link = links::get(db, thread.id, &t.full, number as i64).await?;
    let a = acting(i, db, &app, &principal, &access, &t).await?;
    Ok(Json(PullRequestDetail {
        url: pr.html_url.clone(),
        repo: t.full.clone(),
        number,
        title: pr.title.clone(),
        body: pr.body.clone().unwrap_or_default(),
        state: pr_state(&pr),
        draft: pr.draft,
        author: actor(pr.user.as_ref()),
        head_branch: pr.head.name.clone(),
        head_sha: pr.head.sha.clone(),
        base_branch: pr.base.name.clone(),
        additions: pr.additions,
        deletions: pr.deletions,
        changed_files: pr.changed_files,
        commits: pr.commits,
        comments: pr.comments + pr.review_comments,
        mergeable: pr.mergeable,
        mergeable_state: pr.mergeable_state.clone(),
        merged_by: actor(pr.merged_by.as_ref()),
        created_at: pr.created_at,
        updated_at: pr.updated_at,
        merged_at: pr.merged_at,
        closed_at: pr.closed_at,
        merge_methods,
        checks_state: checks_state(&checks),
        checks,
        timeline: timeline(
            commits.map_err(github_error)?,
            reviews.map_err(github_error)?,
            comments.map_err(github_error)?,
            review_comments.map_err(github_error)?,
            pr.created_at,
        ),
        source: link.as_ref().map(|l| source(&l.source)),
        guide: link
            .and_then(|l| l.guide)
            .and_then(|g| serde_json::from_value(g).ok()),
        acting_as: a.view,
    }))
}

/// Take a pull request off the thread; it stays as it is on GitHub.
#[utoipa::path(
    delete,
    path = "/v1/threads/{id}/pull-requests/{owner}/{name}/{number}",
    tag = "pull_requests",
    operation_id = "unlink_thread_pull_request",
    extensions(
        ("x-roles" = json!(["project:editor"])),
        ("x-resource" = json!({ "kind": "thread", "path": "id" })),
    ),
    params(("id" = Uuid, Path), ("owner" = String, Path), ("name" = String, Path), ("number" = u64, Path)),
    responses((status = 204), (status = 404, body = Problem))
)]
async fn unlink_thread_pull_request(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Extension(thread): Extension<Resource>,
    Path((_thread, owner, name, number)): Path<(Uuid, String, String, u64)>,
) -> Result<StatusCode, ApiError> {
    let db = crate::cluster::db(&state)?;
    let repo = format!("{owner}/{name}").to_ascii_lowercase();
    if links::unlink(
        db,
        thread.org,
        thread.id,
        &repo,
        number as i64,
        principal.user(),
    )
    .await?
    {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(ApiError::new(
            StatusCode::NOT_FOUND,
            "the thread has no such pull request",
        ))
    }
}

/// Its files with their patches, and, with your linked GitHub account,
/// which you've viewed.
#[utoipa::path(
    get,
    path = "/v1/threads/{id}/pull-requests/{owner}/{name}/{number}/files",
    tag = "pull_requests",
    operation_id = "list_pull_request_files",
    extensions(
        ("x-roles" = json!(["project:viewer"])),
        ("x-resource" = json!({ "kind": "thread", "path": "id" })),
    ),
    params(("id" = Uuid, Path), ("owner" = String, Path), ("name" = String, Path), ("number" = u64, Path)),
    responses((status = 200, body = PullRequestFiles), (status = 404, body = Problem))
)]
async fn list_pull_request_files(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Extension(thread): Extension<Resource>,
    Path((_thread, owner, name, number)): Path<(Uuid, String, String, u64)>,
) -> Result<Json<PullRequestFiles>, ApiError> {
    let (i, db) = integrations(&state)?;
    let api = &i.github()?.api;
    let app = i.app(db).await?;
    let t = target(db, project_of(&thread)?, &owner, &name).await?;
    let token = i.repo_token(&app, &t, false).await?;
    let files = api
        .pull_files(&token, &t.owner, &t.name, number)
        .await
        .map_err(|e| {
            if e.not_found() {
                not_found(&t, number)
            } else {
                github_error(e)
            }
        })?;
    let mine = match principal.user() {
        Some(u) => github::user_token_and_login(i, db, &app, u).await?,
        None => None,
    };
    let viewed: Option<HashMap<String, ViewedState>> = match &mine {
        Some((tok, _)) => api
            .files_viewed(tok, &t.owner, &t.name, number)
            .await
            .ok()
            .map(|v| {
                v.into_iter()
                    .map(|(p, s)| {
                        let s = match s {
                            gh::ViewedState::Viewed => ViewedState::Viewed,
                            gh::ViewedState::Dismissed => ViewedState::Dismissed,
                            gh::ViewedState::Unviewed => ViewedState::Unviewed,
                        };
                        (p, s)
                    })
                    .collect()
            }),
        None => None,
    };
    Ok(Json(PullRequestFiles {
        viewed_available: viewed.is_some(),
        files: files
            .into_iter()
            .map(|f| PullRequestFile {
                viewed: viewed
                    .as_ref()
                    .map(|v| v.get(&f.filename).copied().unwrap_or(ViewedState::Unviewed)),
                path: f.filename,
                previous_path: f.previous_filename,
                status: f.status,
                additions: f.additions,
                deletions: f.deletions,
                patch: f.patch,
            })
            .collect(),
    }))
}

async fn acting_on(
    state: &AppState,
    principal: &Principal,
    access: &Access,
    thread: &Resource,
    owner: &str,
    name: &str,
) -> Result<(Target, Acting, String), ApiError> {
    let (i, db) = integrations(state)?;
    let app = i.app(db).await?;
    let t = target(db, project_of(thread)?, owner, name).await?;
    let a = acting(i, db, &app, principal, access, &t).await?;
    let token = a.token.clone().ok_or_else(|| {
        ApiError::new(
            StatusCode::FORBIDDEN,
            a.view.reason.clone().unwrap_or_default(),
        )
    })?;
    Ok((t, a, token))
}

async fn audit(
    state: &AppState,
    thread: &Resource,
    t: &Target,
    number: u64,
    action: &str,
    a: &Acting,
) -> Result<(), ApiError> {
    if let Some(u) = a.user {
        links::record_action(
            crate::cluster::db(state)?,
            thread.org,
            thread.id,
            &t.full,
            number as i64,
            action,
            u,
            &a.view.login,
        )
        .await?;
    }
    Ok(())
}

/// Review it: comment, approve or request changes, as you on GitHub (or the
/// app, which can't approve its own pull requests).
#[utoipa::path(
    post,
    path = "/v1/threads/{id}/pull-requests/{owner}/{name}/{number}/reviews",
    tag = "pull_requests",
    operation_id = "submit_pull_request_review",
    extensions(
        ("x-roles" = json!(["project:editor"])),
        ("x-resource" = json!({ "kind": "thread", "path": "id" })),
    ),
    params(("id" = Uuid, Path), ("owner" = String, Path), ("name" = String, Path), ("number" = u64, Path)),
    request_body = SubmitReview,
    responses(
        (status = 200, body = PullRequestActed),
        (status = 400, body = Problem),
        (status = 403, body = Problem),
    )
)]
async fn submit_pull_request_review(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Extension(access): Extension<Access>,
    Extension(thread): Extension<Resource>,
    Path((_thread, owner, name, number)): Path<(Uuid, String, String, u64)>,
    Json(req): Json<SubmitReview>,
) -> Result<Json<PullRequestActed>, ApiError> {
    if req.verdict != ReviewVerdict::Approve && req.body.trim().is_empty() {
        return Err(bad("say something in a comment or a request for changes"));
    }
    let (t, a, token) = acting_on(&state, &principal, &access, &thread, &owner, &name).await?;
    let (i, _) = integrations(&state)?;
    let event = match req.verdict {
        ReviewVerdict::Comment => gh::ReviewEvent::Comment,
        ReviewVerdict::Approve => gh::ReviewEvent::Approve,
        ReviewVerdict::RequestChanges => gh::ReviewEvent::RequestChanges,
    };
    i.github()?
        .api
        .submit_review(&token, &t.owner, &t.name, number, event, req.body.trim())
        .await
        .map_err(github_error)?;
    let action = match req.verdict {
        ReviewVerdict::Comment => "review_comment",
        ReviewVerdict::Approve => "review_approve",
        ReviewVerdict::RequestChanges => "review_request_changes",
    };
    audit(&state, &thread, &t, number, action, &a).await?;
    Ok(Json(PullRequestActed { acting_as: a.view }))
}

/// Merge, close, reopen, or mark ready for review.
#[utoipa::path(
    post,
    path = "/v1/threads/{id}/pull-requests/{owner}/{name}/{number}/actions",
    tag = "pull_requests",
    operation_id = "act_on_pull_request",
    extensions(
        ("x-roles" = json!(["project:editor"])),
        ("x-resource" = json!({ "kind": "thread", "path": "id" })),
    ),
    params(("id" = Uuid, Path), ("owner" = String, Path), ("name" = String, Path), ("number" = u64, Path)),
    request_body = PullRequestActionRequest,
    responses(
        (status = 200, body = PullRequestActed),
        (status = 400, body = Problem),
        (status = 403, body = Problem),
        (status = 409, description = "Its head moved", body = Problem),
    )
)]
async fn act_on_pull_request(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Extension(access): Extension<Access>,
    Extension(thread): Extension<Resource>,
    Path((_thread, owner, name, number)): Path<(Uuid, String, String, u64)>,
    Json(req): Json<PullRequestActionRequest>,
) -> Result<Json<PullRequestActed>, ApiError> {
    let (t, a, token) = acting_on(&state, &principal, &access, &thread, &owner, &name).await?;
    let (i, db) = integrations(&state)?;
    let api = &i.github()?.api;
    let app = i.app(db).await?;
    let read = i.repo_token(&app, &t, false).await?;
    let pr = api
        .pull(&read, &t.owner, &t.name, number)
        .await
        .map_err(github_error)?
        .ok_or_else(|| not_found(&t, number))?;
    let conflict = |m: &str| ApiError::new(StatusCode::CONFLICT, m);
    let action = match req.action {
        PullRequestAction::Merge => {
            let mut retargeted = None;
            if let Some(sha) = &req.head_sha
                && *sha != pr.head.sha
            {
                return Err(conflict(
                    "its head moved since you looked: look again before merging",
                ));
            }
            if let Some(parent) = links::get(db, thread.id, &t.full, number as i64)
                .await?
                .and_then(|l| l.depends_on)
            {
                let dependency = api
                    .pull(&read, &t.owner, &t.name, parent as u64)
                    .await
                    .map_err(github_error)?
                    .ok_or_else(|| not_found(&t, parent as u64))?;
                if !dependency.merged {
                    return Err(conflict(
                        "merge the preceding pull request in the stack first",
                    ));
                }
                if pr.base.name == dependency.head.name {
                    api.retarget_pull(&token, &t.owner, &t.name, number, &dependency.base.name)
                        .await
                        .map_err(github_error)?;
                    retargeted = Some(dependency.base.name);
                }
            }
            let method = match req.merge_method.unwrap_or(MergeMethod::Squash) {
                MergeMethod::Merge => gh::MergeMethod::Merge,
                MergeMethod::Squash => gh::MergeMethod::Squash,
                MergeMethod::Rebase => gh::MergeMethod::Rebase,
            };
            api.merge_pull(&token, &t.owner, &t.name, number, method, &pr.head.sha)
                .await
                .map_err(|e| match e {
                    GithubError::Status {
                        status: 405 | 409,
                        message,
                    } => conflict(&message),
                    e => github_error(e),
                }).map_err(|mut error| {
                    if let Some(base) = retargeted {
                        error.detail = Some(format!("{} Its base was already moved to {base}; that change remains on GitHub.", error.detail.unwrap_or_default()));
                    }
                    error
                })?;
            "merge"
        }
        PullRequestAction::Close | PullRequestAction::Reopen => {
            let open = req.action == PullRequestAction::Reopen;
            api.set_pull_open(&token, &t.owner, &t.name, number, open)
                .await
                .map_err(github_error)?;
            if open { "reopen" } else { "close" }
        }
        PullRequestAction::Ready => {
            if !pr.draft {
                return Err(conflict("it isn't a draft"));
            }
            api.mark_ready(&token, &pr.node_id)
                .await
                .map_err(github_error)?;
            "ready"
        }
    };
    audit(&state, &thread, &t, number, action, &a).await?;
    Ok(Json(PullRequestActed { acting_as: a.view }))
}

/// Tick a file viewed, or not: GitHub keeps that per person, so it takes
/// your linked GitHub account.
#[utoipa::path(
    put,
    path = "/v1/threads/{id}/pull-requests/{owner}/{name}/{number}/viewed",
    tag = "pull_requests",
    operation_id = "set_pull_request_file_viewed",
    extensions(
        ("x-roles" = json!(["project:viewer"])),
        ("x-resource" = json!({ "kind": "thread", "path": "id" })),
    ),
    params(("id" = Uuid, Path), ("owner" = String, Path), ("name" = String, Path), ("number" = u64, Path)),
    request_body = SetFileViewed,
    responses((status = 204), (status = 409, description = "No linked GitHub account", body = Problem))
)]
async fn set_pull_request_file_viewed(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Extension(thread): Extension<Resource>,
    Path((_thread, owner, name, number)): Path<(Uuid, String, String, u64)>,
    Json(req): Json<SetFileViewed>,
) -> Result<StatusCode, ApiError> {
    let (i, db) = integrations(&state)?;
    let api = &i.github()?.api;
    let app = i.app(db).await?;
    let t = target(db, project_of(&thread)?, &owner, &name).await?;
    let unlinked = || {
        ApiError::new(
            StatusCode::CONFLICT,
            "GitHub keeps files viewed per person: link your GitHub account (Settings → Account)",
        )
    };
    let user = principal.user().ok_or_else(unlinked)?;
    let (token, _) = github::user_token_and_login(i, db, &app, user)
        .await?
        .ok_or_else(unlinked)?;
    let read = i.repo_token(&app, &t, false).await?;
    let pr = api
        .pull(&read, &t.owner, &t.name, number)
        .await
        .map_err(github_error)?
        .ok_or_else(|| not_found(&t, number))?;
    api.set_file_viewed(&token, &pr.node_id, &req.path, req.viewed)
        .await
        .map_err(github_error)?;
    Ok(StatusCode::NO_CONTENT)
}

/// The agent's review guide for one of the thread's pull requests (the Guide
/// tab), replacing any it wrote before; the pull request is linked as the
/// agent's if it wasn't.
#[utoipa::path(
    put,
    path = "/v1/threads/{id}/pull-requests/{owner}/{name}/{number}/guide",
    tag = "pull_requests",
    operation_id = "put_pull_request_guide",
    extensions(
        ("x-roles" = json!(["project:editor", "thread"])),
        ("x-resource" = json!({ "kind": "thread", "path": "id" })),
    ),
    params(("id" = Uuid, Path), ("owner" = String, Path), ("name" = String, Path), ("number" = u64, Path)),
    request_body = PullRequestGuide,
    responses((status = 200, body = PullRequestGuide), (status = 400, body = Problem), (status = 404, body = Problem))
)]
async fn put_pull_request_guide(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Extension(thread): Extension<Resource>,
    Path((_thread, owner, name, number)): Path<(Uuid, String, String, u64)>,
    Json(mut req): Json<PullRequestGuide>,
) -> Result<Json<PullRequestGuide>, ApiError> {
    let (i, db) = integrations(&state)?;
    let api = &i.github()?.api;
    let app = i.app(db).await?;
    if req.stops.is_empty() || req.stops.len() > 50 {
        return Err(bad("a guide has 1 to 50 stops"));
    }
    if req
        .stops
        .iter()
        .any(|s: &GuideStop| s.title.trim().is_empty())
    {
        return Err(bad("every stop needs a title"));
    }
    let t = target(db, project_of(&thread)?, &owner, &name).await?;
    if req.head_sha.is_none() {
        let read = i.repo_token(&app, &t, false).await?;
        req.head_sha = api
            .pull(&read, &t.owner, &t.name, number)
            .await
            .map_err(github_error)?
            .ok_or_else(|| not_found(&t, number))?
            .head
            .sha
            .into();
    }
    req.written_at = Some(now());
    let by = match &principal {
        Principal::Thread { acting_as, .. } => Some(*acting_as),
        p => p.user(),
    };
    links::link(
        db,
        thread.org,
        thread.id,
        &t.full,
        number as i64,
        "agent",
        by,
    )
    .await?;
    links::set_guide(
        db,
        thread.id,
        &t.full,
        number as i64,
        &serde_json::to_value(&req).expect("a guide serializes"),
    )
    .await?;
    Ok(Json(req))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn check(state: CheckState) -> PullRequestCheck {
        PullRequestCheck {
            name: "x".into(),
            state,
            url: None,
            description: None,
        }
    }

    #[test]
    fn checks_add_up() {
        assert_eq!(checks_state(&[]), None);
        assert_eq!(
            checks_state(&[check(CheckState::Success), check(CheckState::Skipped)]),
            Some(ChecksState::Success)
        );
        assert_eq!(
            checks_state(&[check(CheckState::Success), check(CheckState::Pending)]),
            Some(ChecksState::Pending)
        );
        assert_eq!(
            checks_state(&[check(CheckState::Pending), check(CheckState::Failure)]),
            Some(ChecksState::Failure)
        );
    }
}

/// Post a line comment or reply, preserving the same acting identity as reviews.
#[utoipa::path(post, path = "/v1/threads/{id}/pull-requests/{owner}/{name}/{number}/comments",
    tag = "pull_requests", operation_id = "create_pull_request_comment",
    extensions(("x-roles" = json!(["project:editor", "thread"])), ("x-resource" = json!({"kind":"thread", "path":"id"}))),
    params(("id" = Uuid, Path), ("owner" = String, Path), ("name" = String, Path), ("number" = u64, Path)),
    request_body = CreateReviewComment, responses((status = 200, body = PullRequestActed), (status = 400, body = Problem), (status = 409, body = Problem)))]
async fn create_pull_request_comment(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Extension(access): Extension<Access>,
    Extension(thread): Extension<Resource>,
    Path((_thread, owner, name, number)): Path<(Uuid, String, String, u64)>,
    Json(req): Json<CreateReviewComment>,
) -> Result<Json<PullRequestActed>, ApiError> {
    if req.body.trim().is_empty() || req.body.len() > 65536 {
        return Err(bad("a comment needs 1 to 65536 bytes"));
    }
    let (t, a, token) = acting_on(&state, &principal, &access, &thread, &owner, &name).await?;
    let (i, _) = integrations(&state)?;
    let api = &i.github()?.api;
    let payload = if let Some(reply) = req.in_reply_to {
        if reply == 0
            || req.path.is_some()
            || req.line.is_some()
            || req.start_line.is_some()
            || req.start_side.is_some()
            || req.side.is_some()
            || req.head_sha.is_some()
        {
            return Err(bad("a reply takes only body and in_reply_to"));
        }
        // GitHub checks the reply belongs to this pull request.
        json!({"body":req.body.trim(),"in_reply_to":reply})
    } else {
        let path = req
            .path
            .filter(|p| !p.is_empty())
            .ok_or_else(|| bad("a line comment needs a path"))?;
        let line = req
            .line
            .filter(|n| *n > 0)
            .ok_or_else(|| bad("a line comment needs a positive line"))?;
        let sha = req
            .head_sha
            .ok_or_else(|| bad("a line comment needs the head_sha you read"))?;
        let pr = api
            .pull(&token, &t.owner, &t.name, number)
            .await
            .map_err(github_error)?
            .ok_or_else(|| not_found(&t, number))?;
        if pr.head.sha != sha {
            return Err(ApiError::new(
                StatusCode::CONFLICT,
                "its head moved: reload the diff before commenting",
            ));
        }
        let side = req.side.unwrap_or(DiffSide::Right);
        let mut payload =
            json!({"body":req.body.trim(),"path":path,"line":line,"side":side,"commit_id":sha});
        if req.start_line.is_some() != req.start_side.is_some() {
            return Err(bad("a range needs both start_line and start_side"));
        }
        if let Some(start) = req.start_line {
            if start == 0 || (req.start_side == Some(side) && start > line) {
                return Err(bad("invalid comment range"));
            }
            payload["start_line"] = json!(start);
            payload["start_side"] = json!(req.start_side);
        }
        payload
    };
    api.create_review_comment(&token, &t.owner, &t.name, number, payload)
        .await
        .map_err(github_error)?;
    audit(&state, &thread, &t, number, "inline_comment", &a).await?;
    Ok(Json(PullRequestActed { acting_as: a.view }))
}

#[utoipa::path(put, path = "/v1/threads/{id}/pull-requests/{owner}/{name}/stack",
    tag = "pull_requests", operation_id = "set_pull_request_stack",
    extensions(("x-roles" = json!(["project:editor", "thread"])), ("x-resource" = json!({"kind":"thread","path":"id"}))),
    params(("id" = Uuid, Path), ("owner" = String, Path), ("name" = String, Path)), request_body = SetPullRequestStack,
    responses((status = 204), (status = 400, body = Problem), (status = 409, body = Problem)))]
async fn set_pull_request_stack(
    State(state): State<AppState>,
    Extension(thread): Extension<Resource>,
    Path((_thread, owner, name)): Path<(Uuid, String, String)>,
    Json(req): Json<SetPullRequestStack>,
) -> Result<StatusCode, ApiError> {
    let (i, db) = integrations(&state)?;
    let t = target(db, project_of(&thread)?, &owner, &name).await?;
    let mut unique = std::collections::HashSet::new();
    if req.numbers.len() > 50
        || req
            .numbers
            .iter()
            .any(|n| *n == 0 || *n > i64::MAX as u64 || !unique.insert(*n))
    {
        return Err(bad(
            "a stack takes at most 50 distinct positive pull request numbers",
        ));
    }
    let app = i.app(db).await?;
    let token = i.repo_token(&app, &t, false).await?;
    let mut previous: Option<gh::PullRequest> = None;
    for n in &req.numbers {
        let pr = i
            .github()?
            .api
            .pull(&token, &t.owner, &t.name, *n)
            .await
            .map_err(github_error)?
            .ok_or_else(|| not_found(&t, *n))?;
        if let Some(parent) = previous
            && (pr.base.name != parent.head.name
                || parent
                    .head
                    .repo
                    .as_ref()
                    .map(|r| r.full_name.to_ascii_lowercase())
                    .as_deref()
                    != Some(t.full.as_str()))
        {
            return Err(bad(
                "each stack layer must target the preceding layer's branch in this repository",
            ));
        }
        previous = Some(pr);
    }
    if !links::set_stack(
        db,
        thread.id,
        &t.full,
        &req.numbers.iter().map(|n| *n as i64).collect::<Vec<_>>(),
    )
    .await?
    {
        return Err(bad(
            "link every layer to this thread before setting its stack",
        ));
    }
    Ok(StatusCode::NO_CONTENT)
}

/// Database revisions change on signed webhooks. The initial event also repairs reconnects.
#[utoipa::path(get, path = "/v1/threads/{id}/pull-requests/events", tag = "pull_requests", operation_id = "pull_request_events",
    extensions(("x-roles" = json!(["project:viewer"])), ("x-resource" = json!({"kind":"thread","path":"id"}))),
    params(("id" = Uuid, Path)), responses((status = 200, description = "Pull request invalidations as SSE")))]
async fn pull_request_events(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Extension(thread): Extension<Resource>,
) -> Result<
    axum::response::Sse<
        impl futures::Stream<Item = Result<axum::response::sse::Event, std::convert::Infallible>>,
    >,
    ApiError,
> {
    let authorization = LiveAuthorization::new(&state, &principal, thread);
    let db = crate::cluster::db(&state)?.clone();
    let stream = futures::stream::unfold(
        (db, thread.id, None::<String>),
        |(db, thread, mut last)| async move {
            loop {
                match links::revision(&db, thread).await {
                    Ok(revision) if last.as_ref() != Some(&revision) => {
                        last = Some(revision);
                        return Some((
                            Ok(axum::response::sse::Event::default()
                                .event("pull-requests")
                                .data("{}")),
                            (db, thread, last),
                        ));
                    }
                    Err(_) => return None,
                    _ => tokio::time::sleep(std::time::Duration::from_secs(2)).await,
                }
            }
        },
    )
    .take_until(async move {
        authorization.cancelled("project:viewer").await;
    });
    Ok(axum::response::Sse::new(stream).keep_alive(axum::response::sse::KeepAlive::default()))
}

/// What GitHub says of a pull request of a project's repository now, for a
/// board card (docs/board-automation.md §6.2): `draft`, `open`, `merged` or
/// `closed`, and its checks (`passing`, `failing`, `pending`), as the app.
pub(crate) async fn card_pull_state(
    state: &AppState,
    project: Uuid,
    repo: &str,
    number: u64,
) -> Result<(&'static str, Option<&'static str>), ApiError> {
    let (i, db) = integrations(state)?;
    let app = i.app(db).await?;
    let (owner, name) =
        anastro_integrations::github::parse_repo(repo).ok_or_else(|| bad("not a repository"))?;
    let t = target(db, project, &owner, &name).await?;
    let s = summary(i, &app, &t, number).await?;
    let st = match s.state {
        PullRequestState::Merged => "merged",
        PullRequestState::Closed => "closed",
        PullRequestState::Open if s.draft => "draft",
        PullRequestState::Open => "open",
    };
    let checks = s.checks.map(|c| match c {
        ChecksState::Success => "passing",
        ChecksState::Failure => "failing",
        ChecksState::Pending => "pending",
    });
    Ok((st, checks))
}

/// A project's repository's open pull requests, newest first, as the app,
/// and the app's own login (`<slug>[bot]`), for triggers' polling (§9.2).
pub(crate) async fn repo_pulls(
    state: &AppState,
    project: Uuid,
    repo: &str,
) -> Result<(Vec<gh::PullRequest>, String), ApiError> {
    let (i, db) = integrations(state)?;
    let app = i.app(db).await?;
    let (owner, name) =
        anastro_integrations::github::parse_repo(repo).ok_or_else(|| bad("not a repository"))?;
    let t = target(db, project, &owner, &name).await?;
    let token = i.repo_token(&app, &t, false).await?;
    let pulls = i
        .github()?
        .api
        .open_pulls(&token, &t.owner, &t.name)
        .await
        .map_err(github_error)?;
    Ok((pulls, app.bot()))
}

/// Review comments on a project's repository's pull requests since `since`, as the app.
pub(crate) async fn repo_review_comments(
    state: &AppState,
    project: Uuid,
    repo: &str,
    since: OffsetDateTime,
) -> Result<(Vec<gh::Comment>, String), ApiError> {
    let (i, db) = integrations(state)?;
    let app = i.app(db).await?;
    let (owner, name) =
        anastro_integrations::github::parse_repo(repo).ok_or_else(|| bad("not a repository"))?;
    let t = target(db, project, &owner, &name).await?;
    let token = i.repo_token(&app, &t, false).await?;
    let comments = i
        .github()?
        .api
        .review_comments_since(&token, &t.owner, &t.name, since)
        .await
        .map_err(github_error)?;
    Ok((comments, app.bot()))
}

/// A commit's failing checks' names and links, as the app.
pub(crate) async fn failing_checks(
    state: &AppState,
    project: Uuid,
    repo: &str,
    sha: &str,
) -> Result<Vec<(String, Option<String>)>, ApiError> {
    let (i, db) = integrations(state)?;
    let app = i.app(db).await?;
    let (owner, name) =
        anastro_integrations::github::parse_repo(repo).ok_or_else(|| bad("not a repository"))?;
    let t = target(db, project, &owner, &name).await?;
    let token = i.repo_token(&app, &t, false).await?;
    Ok(read_checks(&i.github()?.api, &token, &t, sha)
        .await
        .into_iter()
        .filter(|c| c.state == CheckState::Failure)
        .map(|c| (c.name, c.url))
        .collect())
}

/// A pull request's reviews, as the app.
pub(crate) async fn reviews_of(
    state: &AppState,
    project: Uuid,
    repo: &str,
    number: u64,
) -> Result<Vec<gh::Review>, ApiError> {
    let (i, db) = integrations(state)?;
    let app = i.app(db).await?;
    let (owner, name) =
        anastro_integrations::github::parse_repo(repo).ok_or_else(|| bad("not a repository"))?;
    let t = target(db, project, &owner, &name).await?;
    let token = i.repo_token(&app, &t, false).await?;
    i.github()?
        .api
        .pull_reviews(&token, &t.owner, &t.name, number)
        .await
        .map_err(github_error)
}
