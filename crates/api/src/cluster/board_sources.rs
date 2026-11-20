//! Issue sources (docs/board-automation.md §8): a board's GitHub sources
//! turn issues into cards and keep them in sync; a card from an issue
//! comments on it as its work goes, as the app.
//!
//! The board worker syncs each due source (every five minutes, or thirty
//! with webhooks, which make it due at once): it reads every page of issues
//! updated since its cursor, files new ones as cards (started, in a column
//! with a step, while fewer than `max_in_flight` of the source's are at
//! work, else queued), keeps drafts' text in step with their issue, drops
//! drafts whose issue closed and marks started cards of closed issues.

use std::collections::HashSet;

use anastro_api_types::Problem;
use anastro_api_types::boards::{
    Card, IssueHit, IssueRef, NewSource, SetIssueState, Source, SourceFilter, UpdateSource,
};
use anastro_api_types::threads::ThreadAccess;
use anastro_db::boards::{self as db_boards, Added};
use anastro_db::sources::{self as db_sources, IssueNow};
use anastro_db::threads::{self as db_threads, ProjectRole};
use anastro_integrations::github::issues::{Issue, IssueFilter};
use anastro_integrations::linear::Issue as LinearIssue;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::{Extension, Json};
use serde::Deserialize;
use time::OffsetDateTime;
use utoipa::IntoParams;
use utoipa_axum::{router::OpenApiRouter, routes};
use uuid::Uuid;

use super::boards::{bad, boards_on, card_body, entered, not_found, run_step};
use super::db;
use super::integrations::issues as gh_issues;
use super::integrations::linear;
use super::threads;
use crate::auth::{Principal, Resource};
use crate::{ApiError, AppState};

pub fn router() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(list_sources, create_source))
        .routes(routes!(update_source, delete_source))
        .routes(routes!(sync_source))
        .routes(routes!(search_issues))
        .routes(routes!(set_card_issue_state))
}

/// How often a source syncs: often without webhooks, rarely with them, to
/// catch what they missed.
const EVERY: time::Duration = time::Duration::minutes(5);
const WITH_WEBHOOKS: time::Duration = time::Duration::minutes(30);
/// How long a taken source stays taken while it syncs.
const HOLD: time::Duration = time::Duration::minutes(2);

fn access_name(a: ThreadAccess) -> &'static str {
    match a {
        ThreadAccess::Full => "full",
        ThreadAccess::Supervised => "supervised",
    }
}

fn filter_of(s: &db_sources::Source) -> Option<SourceFilter> {
    serde_json::from_value(s.filter.clone()).ok()
}

async fn source_body(state: &AppState, s: &db_sources::Source) -> Result<Source, ApiError> {
    let filter = filter_of(s).ok_or_else(|| bad("the source's filter can't be read"))?;
    let created_by = match s.created_by {
        Some(u) => db_boards::user_name(db(state)?, u).await?,
        None => None,
    };
    Ok(Source {
        id: s.id,
        filter,
        column: s.column_id,
        max_in_flight: s.max_in_flight,
        access: if s.access == "full" {
            ThreadAccess::Full
        } else {
            ThreadAccess::Supervised
        },
        enabled: s.enabled,
        created_by,
        synced_at: s.synced_at,
        error: s.error.clone(),
    })
}

/// The project's board named by the path, once boards are on.
async fn board_of(
    state: &AppState,
    project: Uuid,
    board: &str,
) -> Result<db_boards::Board, ApiError> {
    boards_on(state, project).await?;
    db_boards::find(db(state)?, project, board)
        .await?
        .ok_or_else(|| not_found("board"))
}

/// Check a filter names one of the project's repositories or Linear
/// teams; a team named by its key is kept by its ID.
async fn validate(state: &AppState, project: Uuid, f: &mut SourceFilter) -> Result<(), ApiError> {
    match f {
        SourceFilter::Linear { team, .. } => {
            let t = anastro_db::linear::project_team(db(state)?, project, team)
                .await?
                .ok_or_else(|| {
                    bad(format!(
                        "{team} isn't one of the project's Linear teams (`anastroctl project linear-team add`)"
                    ))
                })?;
            *team = t.team_id;
        }
        SourceFilter::Github { repo, .. } => {
            if anastro_db::integrations::usable_repo(
                db(state)?,
                project,
                &repo.to_ascii_lowercase(),
            )
            .await?
            .is_none()
            {
                return Err(bad(format!(
                    "{repo} isn't one of the project's repositories (`anastroctl project repo add`)"
                )));
            }
        }
    }
    Ok(())
}

fn in_flight_ok(n: i32) -> Result<i32, ApiError> {
    if (1..=50).contains(&n) {
        Ok(n)
    } else {
        Err(bad("max_in_flight is 1 to 50"))
    }
}

/// A board's sources.
#[utoipa::path(
    get,
    path = "/v1/projects/{project}/boards/{board}/sources",
    tag = "boards",
    operation_id = "list_board_sources",
    extensions(
        ("x-mcp" = json!(true)),
        ("x-roles" = json!(["project:viewer"])),
        ("x-resource" = json!({ "kind": "project", "path": "project" })),
    ),
    params(("project" = Uuid, Path), ("board" = String, Path, description = "Its ID or name")),
    responses((status = 200, body = Vec<Source>), (status = 404, body = Problem), (status = 409, body = Problem))
)]
async fn list_sources(
    State(state): State<AppState>,
    Extension(resource): Extension<Resource>,
    Path((_project, board)): Path<(Uuid, String)>,
) -> Result<Json<Vec<Source>>, ApiError> {
    let b = board_of(&state, resource.id, &board).await?;
    let mut out = Vec::new();
    for s in db_sources::list(db(&state)?, b.id).await? {
        out.push(source_body(&state, &s).await?);
    }
    Ok(Json(out))
}

/// Add a source: its issues become the board's cards, acting as you.
#[utoipa::path(
    post,
    path = "/v1/projects/{project}/boards/{board}/sources",
    tag = "boards",
    operation_id = "create_board_source",
    extensions(
        ("x-mcp" = json!(true)),
        ("x-roles" = json!(["project:editor"])),
        ("x-resource" = json!({ "kind": "project", "path": "project" })),
    ),
    params(("project" = Uuid, Path), ("board" = String, Path, description = "Its ID or name")),
    request_body = NewSource,
    responses(
        (status = 201, body = Source),
        (status = 400, body = Problem),
        (status = 404, body = Problem),
        (status = 409, body = Problem),
    )
)]
async fn create_source(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Extension(resource): Extension<Resource>,
    Path((_project, board)): Path<(Uuid, String)>,
    Json(req): Json<NewSource>,
) -> Result<(StatusCode, Json<Source>), ApiError> {
    let user = threads::person(&principal)?;
    let b = board_of(&state, resource.id, &board).await?;
    let mut req = req;
    validate(&state, resource.id, &mut req.filter).await?;
    if let Some(c) = req.column
        && db_boards::column(db(&state)?, b.id, c).await?.is_none()
    {
        return Err(not_found("column"));
    }
    let filter = serde_json::to_value(&req.filter).map_err(|e| bad(e.to_string()))?;
    let kind = match req.filter {
        SourceFilter::Github { .. } => "github",
        SourceFilter::Linear { .. } => "linear",
    };
    let s = db_sources::create(
        db(&state)?,
        db_sources::NewSource {
            board: b.id,
            kind,
            filter: &filter,
            column: req.column,
            max_in_flight: in_flight_ok(req.max_in_flight.unwrap_or(3))?,
            access: access_name(req.access.unwrap_or(ThreadAccess::Supervised)),
            by: user,
        },
    )
    .await?;
    db_sources::sync_soon(db(&state)?, s.id).await?;
    Ok((StatusCode::CREATED, Json(source_body(&state, &s).await?)))
}

/// Change a source; a new filter reads every issue again.
#[utoipa::path(
    patch,
    path = "/v1/projects/{project}/boards/{board}/sources/{source}",
    tag = "boards",
    operation_id = "update_board_source",
    extensions(
        ("x-mcp" = json!(true)),
        ("x-roles" = json!(["project:editor"])),
        ("x-resource" = json!({ "kind": "project", "path": "project" })),
    ),
    params(("project" = Uuid, Path), ("board" = String, Path, description = "Its ID or name"), ("source" = Uuid, Path)),
    request_body = UpdateSource,
    responses((status = 200, body = Source), (status = 400, body = Problem), (status = 404, body = Problem))
)]
async fn update_source(
    State(state): State<AppState>,
    Extension(resource): Extension<Resource>,
    Path((_project, board, source)): Path<(Uuid, String, Uuid)>,
    Json(req): Json<UpdateSource>,
) -> Result<Json<Source>, ApiError> {
    let b = board_of(&state, resource.id, &board).await?;
    let db = db(&state)?;
    let mut req = req;
    if let Some(f) = &mut req.filter {
        validate(&state, resource.id, f).await?;
        let was = db_sources::get(db, b.id, source)
            .await?
            .ok_or_else(|| not_found("source"))?;
        let same_kind = matches!(
            (f, was.kind.as_str()),
            (SourceFilter::Github { .. }, "github") | (SourceFilter::Linear { .. }, "linear")
        );
        if !same_kind {
            return Err(bad(
                "a source stays GitHub or Linear: add another for the other",
            ));
        }
    }
    if let Some(Some(c)) = req.column
        && db_boards::column(db, b.id, c).await?.is_none()
    {
        return Err(not_found("column"));
    }
    let change = db_sources::SourceChange {
        filter: req
            .filter
            .map(|f| serde_json::to_value(&f).map_err(|e| bad(e.to_string())))
            .transpose()?,
        column: req.column,
        max_in_flight: req.max_in_flight.map(in_flight_ok).transpose()?,
        access: req.access.map(|a| access_name(a).to_owned()),
        enabled: req.enabled,
    };
    if !db_sources::update(db, b.id, source, &change).await? {
        return Err(not_found("source"));
    }
    let s = db_sources::get(db, b.id, source)
        .await?
        .ok_or_else(|| not_found("source"))?;
    Ok(Json(source_body(&state, &s).await?))
}

/// Remove a source; its cards stay.
#[utoipa::path(
    delete,
    path = "/v1/projects/{project}/boards/{board}/sources/{source}",
    tag = "boards",
    operation_id = "delete_board_source",
    extensions(
        ("x-roles" = json!(["project:editor"])),
        ("x-resource" = json!({ "kind": "project", "path": "project" })),
    ),
    params(("project" = Uuid, Path), ("board" = String, Path, description = "Its ID or name"), ("source" = Uuid, Path)),
    responses((status = 204), (status = 404, body = Problem))
)]
async fn delete_source(
    State(state): State<AppState>,
    Extension(resource): Extension<Resource>,
    Path((_project, board, source)): Path<(Uuid, String, Uuid)>,
) -> Result<StatusCode, ApiError> {
    let b = board_of(&state, resource.id, &board).await?;
    if !db_sources::delete(db(&state)?, b.id, source).await? {
        return Err(not_found("source"));
    }
    Ok(StatusCode::NO_CONTENT)
}

/// Sync a source now.
#[utoipa::path(
    post,
    path = "/v1/projects/{project}/boards/{board}/sources/{source}/sync",
    tag = "boards",
    operation_id = "sync_board_source",
    extensions(
        ("x-mcp" = json!(true)),
        ("x-roles" = json!(["project:editor"])),
        ("x-resource" = json!({ "kind": "project", "path": "project" })),
    ),
    params(("project" = Uuid, Path), ("board" = String, Path, description = "Its ID or name"), ("source" = Uuid, Path)),
    responses((status = 202), (status = 404, body = Problem))
)]
async fn sync_source(
    State(state): State<AppState>,
    Extension(resource): Extension<Resource>,
    Path((_project, board, source)): Path<(Uuid, String, Uuid)>,
) -> Result<StatusCode, ApiError> {
    let b = board_of(&state, resource.id, &board).await?;
    let db = db(&state)?;
    db_sources::get(db, b.id, source)
        .await?
        .ok_or_else(|| not_found("source"))?;
    db_sources::sync_soon(db, source).await?;
    Ok(StatusCode::ACCEPTED)
}

#[derive(Debug, Deserialize, IntoParams)]
struct SearchQuery {
    /// Words of the title.
    q: String,
}

/// Open issues of the project's repositories, to add one as a card.
#[utoipa::path(
    get,
    path = "/v1/projects/{project}/issues",
    tag = "boards",
    operation_id = "search_project_issues",
    extensions(
        ("x-mcp" = json!(true)),
        ("x-roles" = json!(["project:viewer"])),
        ("x-resource" = json!({ "kind": "project", "path": "project" })),
    ),
    params(("project" = Uuid, Path), SearchQuery),
    responses((status = 200, body = Vec<IssueHit>), (status = 409, body = Problem))
)]
async fn search_issues(
    State(state): State<AppState>,
    Extension(resource): Extension<Resource>,
    Path(_project): Path<Uuid>,
    Query(q): Query<SearchQuery>,
) -> Result<Json<Vec<IssueHit>>, ApiError> {
    boards_on(&state, resource.id).await?;
    let project = resource.id;
    let has_repos = !anastro_db::integrations::repos(db(&state)?, project)
        .await?
        .is_empty();
    let has_teams = !anastro_db::linear::project_teams(db(&state)?, project)
        .await?
        .is_empty();
    let mut out: Vec<IssueHit> = Vec::new();
    if has_repos || !has_teams {
        out.extend(
            gh_issues::search(&state, project, &q.q)
                .await?
                .into_iter()
                .map(|(repo, i)| IssueHit {
                    key: format!("{repo}#{}", i.number),
                    title: i.title,
                    url: i.html_url,
                    issue: IssueRef::Github {
                        repo,
                        number: i.number,
                    },
                }),
        );
    }
    if has_teams {
        out.extend(
            linear::search(&state, project, &q.q)
                .await?
                .into_iter()
                .map(|i| IssueHit {
                    key: i.identifier.clone(),
                    title: i.title,
                    url: i.url,
                    issue: IssueRef::Linear {
                        issue: i.identifier,
                    },
                }),
        );
    }
    Ok(Json(out))
}

/// Close or reopen a card's GitHub issue, as the app.
#[utoipa::path(
    post,
    path = "/v1/projects/{project}/boards/{board}/cards/{card}/issue",
    tag = "boards",
    operation_id = "set_board_card_issue_state",
    extensions(
        ("x-mcp" = json!(true)),
        ("x-roles" = json!(["project:editor"])),
        ("x-resource" = json!({ "kind": "project", "path": "project" })),
    ),
    params(("project" = Uuid, Path), ("board" = String, Path, description = "Its ID or name"), ("card" = Uuid, Path)),
    request_body = SetIssueState,
    responses((status = 200, body = Card), (status = 404, body = Problem), (status = 409, body = Problem))
)]
async fn set_card_issue_state(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Extension(resource): Extension<Resource>,
    Path((_project, board, card)): Path<(Uuid, String, Uuid)>,
    Json(req): Json<SetIssueState>,
) -> Result<Json<Card>, ApiError> {
    let user = threads::person(&principal)?;
    let b = board_of(&state, resource.id, &board).await?;
    let db = db(&state)?;
    let issue = db_sources::card_issues(db, &[card])
        .await?
        .pop()
        .filter(|i| i.board_id == b.id)
        .ok_or_else(|| not_found("card with an issue"))?;
    if issue.kind == "linear" {
        let to = req
            .state
            .as_deref()
            .ok_or_else(|| bad("a Linear issue takes a `state`: one of its team's"))?;
        let i = linear::set_state(
            &state,
            resource.id,
            team_key(&issue.key),
            &issue.external_id,
            to,
        )
        .await?;
        db_sources::refresh(db, card, &linear_now(&i)).await?;
        return Ok(Json(card_body(&state, user, b.id, card).await?));
    }
    let open = req
        .open
        .ok_or_else(|| bad("a GitHub issue takes `open`: true or false"))?;
    let (repo, number) =
        split_external(&issue.external_id).ok_or_else(|| bad("not a GitHub issue"))?;
    let i = gh_issues::set_open(&state, resource.id, repo, number, open).await?;
    db_sources::refresh(db, card, &github_now(&i)).await?;
    Ok(Json(card_body(&state, user, b.id, card).await?))
}

/// `owner/name#12`.
fn split_external(e: &str) -> Option<(&str, u64)> {
    let (repo, n) = e.rsplit_once('#')?;
    Some((repo, n.parse().ok()?))
}

/// What an issue says now, for its card (`refresh` reads no more).
fn github_now(i: &Issue) -> IssueNow<'_> {
    IssueNow {
        kind: "github",
        external_id: "",
        key: "",
        url: &i.html_url,
        title: &i.title,
        state: &i.state,
        closed: i.state == "closed",
        updated_at: i.updated_at,
    }
}

/// `ENG` of `ENG-42`.
fn team_key(key: &str) -> &str {
    key.rsplit_once('-').map_or(key, |(k, _)| k)
}

/// What a Linear issue says now.
fn linear_now(i: &LinearIssue) -> IssueNow<'_> {
    IssueNow {
        kind: "linear",
        external_id: &i.id,
        key: &i.identifier,
        url: &i.url,
        title: &i.title,
        state: &i.state.name,
        closed: i.closed(),
        updated_at: i.updated_at,
    }
}

/// A card's description from its issue: the body, then a link.
fn issue_description(key: &str, url: &str, body: Option<&str>) -> String {
    let body = body.unwrap_or("").trim();
    let link = format!("[{key}]({url})");
    let text = if body.is_empty() {
        link
    } else {
        format!("{body}\n\n{link}")
    };
    text.chars().take(60 << 10).collect()
}

/// What an issue a person names makes of a card: its title, description
/// and link, for `add_card`.
pub(super) async fn issue_for_card(
    state: &AppState,
    project: Uuid,
    r: &IssueRef,
) -> Result<(String, String, OwnedIssue), ApiError> {
    let (repo, number) = match r {
        IssueRef::Github { repo, number } => (repo, number),
        IssueRef::Linear { issue } => {
            let i = linear::issue(state, project, issue)
                .await?
                .ok_or_else(|| not_found("issue of the project's Linear teams"))?;
            return Ok((
                i.title.chars().take(200).collect(),
                issue_description(&i.identifier, &i.url, i.description.as_deref()),
                OwnedIssue {
                    kind: "linear",
                    external_id: i.id.clone(),
                    key: i.identifier.clone(),
                    url: i.url.clone(),
                    title: i.title.clone(),
                    state: i.state.name.clone(),
                    closed: i.closed(),
                    updated_at: i.updated_at,
                },
            ));
        }
    };
    let repo = repo.to_ascii_lowercase();
    let i = gh_issues::get(state, project, &repo, *number)
        .await?
        .filter(|i| !i.is_pull_request())
        .ok_or_else(|| not_found("issue"))?;
    let key = format!("{repo}#{number}");
    Ok((
        i.title.chars().take(200).collect(),
        issue_description(&key, &i.html_url, i.body.as_deref()),
        OwnedIssue {
            kind: "github",
            external_id: key.clone(),
            key,
            url: i.html_url.clone(),
            title: i.title.clone(),
            state: i.state.clone(),
            closed: i.state == "closed",
            updated_at: i.updated_at,
        },
    ))
}

/// An issue as read, owned, to link to a card.
pub(super) struct OwnedIssue {
    pub kind: &'static str,
    pub external_id: String,
    pub key: String,
    pub url: String,
    pub title: String,
    pub state: String,
    pub closed: bool,
    pub updated_at: OffsetDateTime,
}

impl OwnedIssue {
    pub(super) fn now(&self) -> IssueNow<'_> {
        IssueNow {
            kind: self.kind,
            external_id: &self.external_id,
            key: &self.key,
            url: &self.url,
            title: &self.title,
            state: &self.state,
            closed: self.closed,
            updated_at: self.updated_at,
        }
    }
}

/// The board worker's issue work: due syncs, queued cards, comments.
pub async fn run(state: &AppState) -> Result<(), ApiError> {
    if state.integrations.is_none() {
        return Ok(());
    }
    let db = db(state)?;
    for s in db_sources::take_due(db, "github", HOLD, 5).await? {
        if let Err(e) = sync_github(state, &s).await {
            let msg = e.detail.clone().unwrap_or_else(|| e.status.to_string());
            tracing::debug!(source = %s.id, error = msg, "syncing a GitHub source");
            if db_sources::failed(db, s.id, &msg).await? {
                super::board_notices::source_failed(state, &s, &msg).await;
            }
        }
    }
    for s in db_sources::take_due(db, "linear", HOLD, 5).await? {
        if let Err(e) = sync_linear(state, &s).await {
            let msg = e.detail.clone().unwrap_or_else(|| e.status.to_string());
            tracing::debug!(source = %s.id, error = msg, "syncing a Linear source");
            if db_sources::failed(db, s.id, &msg).await? {
                super::board_notices::source_failed(state, &s, &msg).await;
            }
        }
    }
    start_queued(state).await?;
    write_back(state, "github").await?;
    write_back(state, "linear").await
}

/// The source's creator, while they may still start threads in the project.
async fn acting(
    state: &AppState,
    project: Uuid,
    s: &db_sources::Source,
) -> Result<Option<Uuid>, ApiError> {
    let Some(by) = s.created_by else {
        return Ok(None);
    };
    let ok = db_threads::project_role(db(state)?, by, project)
        .await?
        .is_some_and(|r| r >= ProjectRole::Editor);
    Ok(ok.then_some(by))
}

/// The column a source's cards go to, with its access for the threads it starts.
async fn target_column(
    state: &AppState,
    s: &db_sources::Source,
) -> Result<Option<db_boards::Column>, ApiError> {
    let columns = db_boards::columns(db(state)?, &[s.board_id]).await?;
    let mut c = match s.column_id {
        Some(id) => columns.into_iter().find(|c| c.id == id),
        None => columns.into_iter().next(),
    };
    if let Some(c) = c.as_mut() {
        c.access = Some(s.access.clone());
    }
    Ok(c)
}

async fn sync_github(state: &AppState, s: &db_sources::Source) -> Result<(), ApiError> {
    let db = db(state)?;
    let Some(SourceFilter::Github {
        repo,
        labels,
        assignee,
        milestone,
    }) = filter_of(s)
    else {
        return Err(bad("the source's filter can't be read"));
    };
    let repo = repo.to_ascii_lowercase();
    let project = db_boards::project_of(db, s.board_id)
        .await?
        .ok_or_else(|| not_found("board"))?;
    let f = IssueFilter {
        labels: &labels,
        assignee: assignee.as_deref(),
        milestone,
        since: s.cursor.map(|c| c - time::Duration::seconds(1)),
    };
    let issues = gh_issues::list(state, project, &repo, &f).await?;
    let mut newest = s.cursor;
    let column = target_column(state, s).await?;
    let by = acting(state, project, s).await?;
    for i in &issues {
        newest = newest.max(Some(i.updated_at));
        let key = format!("{repo}#{}", i.number);
        let now = IssueNow {
            kind: "github",
            external_id: &key,
            key: &key,
            url: &i.html_url,
            title: &i.title,
            state: &i.state,
            closed: i.state == "closed",
            updated_at: i.updated_at,
        };
        let description = issue_description(&key, &i.html_url, i.body.as_deref());
        let title: String = i.title.chars().take(200).collect();
        track(
            state,
            s,
            project,
            column.as_ref(),
            by,
            &now,
            &title,
            &description,
        )
        .await?;
    }
    let next = if state.integrations.as_ref().is_some_and(|i| i.webhooks()) {
        WITH_WEBHOOKS
    } else {
        EVERY
    };
    db_sources::synced(db, s.id, newest, next).await?;
    Ok(())
}

async fn sync_linear(state: &AppState, s: &db_sources::Source) -> Result<(), ApiError> {
    let db = db(state)?;
    let Some(SourceFilter::Linear {
        team,
        labels,
        assignee,
    }) = filter_of(s)
    else {
        return Err(bad("the source's filter can't be read"));
    };
    let project = db_boards::project_of(db, s.board_id)
        .await?
        .ok_or_else(|| not_found("board"))?;
    let issues = linear::issues(
        state,
        project,
        &team,
        s.cursor.map(|c| c - time::Duration::seconds(1)),
    )
    .await?;
    let mut newest = s.cursor;
    let column = target_column(state, s).await?;
    let by = acting(state, project, s).await?;
    for i in &issues {
        newest = newest.max(Some(i.updated_at));
        let labelled = labels.iter().all(|l| {
            i.labels
                .nodes
                .iter()
                .any(|x| x.name.eq_ignore_ascii_case(l))
        });
        let assigned = assignee.as_ref().is_none_or(|a| {
            i.assignee
                .as_ref()
                .and_then(|u| u.email.as_deref())
                .is_some_and(|e| e.eq_ignore_ascii_case(a))
        });
        if !labelled || !assigned {
            continue;
        }
        let description = issue_description(&i.identifier, &i.url, i.description.as_deref());
        let title: String = i.title.chars().take(200).collect();
        track(
            state,
            s,
            project,
            column.as_ref(),
            by,
            &linear_now(i),
            &title,
            &description,
        )
        .await?;
    }
    let webhooks = state.integrations.as_ref().is_some_and(|i| i.webhooks());
    db_sources::synced(
        db,
        s.id,
        newest,
        if webhooks { WITH_WEBHOOKS } else { EVERY },
    )
    .await?;
    Ok(())
}

/// A column's Linear states, checked: each team one of the project's (kept
/// by ID), each state one of its team's.
pub(super) async fn linear_states(
    state: &AppState,
    project: Uuid,
    map: &std::collections::BTreeMap<String, String>,
) -> Result<serde_json::Value, ApiError> {
    let mut out = serde_json::Map::new();
    for (team, to) in map {
        let (t, _) = linear::team_token(state, project, team).await?;
        let states = linear::states(state, project, &t.team_id).await?;
        let st = states
            .iter()
            .find(|x| x.id == *to || x.name.eq_ignore_ascii_case(to))
            .ok_or_else(|| bad(format!("{} has no state {to:?}", t.key)))?;
        out.insert(t.team_id.clone(), serde_json::Value::String(st.id.clone()));
    }
    Ok(serde_json::Value::Object(out))
}

/// A Linear card entering a column with a Linear state for its team: its
/// issue moves there, as the app, off the caller's path.
pub(super) fn linear_on_enter(
    state: &AppState,
    project: Uuid,
    card: &db_boards::Card,
    column: &db_boards::Column,
) {
    let Some(map) = column
        .linear_states
        .as_object()
        .filter(|m| !m.is_empty())
        .cloned()
    else {
        return;
    };
    let (state, card) = (state.clone(), card.id);
    tokio::spawn(async move {
        let Ok(db) = db(&state) else {
            return;
        };
        let Ok(Some(issue)) = db_sources::card_issues(db, &[card])
            .await
            .map(|mut v| v.pop())
        else {
            return;
        };
        if issue.kind != "linear" {
            return;
        }
        let Ok(Some(team)) =
            anastro_db::linear::project_team(db, project, team_key(&issue.key)).await
        else {
            return;
        };
        let Some(to) = map.get(&team.team_id).and_then(|v| v.as_str()) else {
            return;
        };
        match linear::set_state(&state, project, &team.team_id, &issue.external_id, to).await {
            Ok(i) => {
                if let Err(e) = db_sources::refresh(db, card, &linear_now(&i)).await {
                    tracing::warn!(card = %card, error = %e, "noting a Linear issue's state");
                }
            }
            Err(e) => {
                tracing::info!(card = %card, error = ?e.detail, "moving a card's Linear issue")
            }
        }
    });
}

/// One issue a source read: a new card, an edit, or its close or reopen.
#[allow(clippy::too_many_arguments)]
async fn track(
    state: &AppState,
    s: &db_sources::Source,
    project: Uuid,
    column: Option<&db_boards::Column>,
    by: Option<Uuid>,
    now: &IssueNow<'_>,
    title: &str,
    description: &str,
) -> Result<(), ApiError> {
    let db = db(state)?;
    if let Some(known) =
        db_sources::issue_on_board(db, s.board_id, now.kind, now.external_id).await?
    {
        let Some(card) = db_boards::card(db, s.board_id, known.card_id).await? else {
            return Ok(());
        };
        // A draft that never started goes with its closed issue; a started card stays, marked.
        if now.closed && db_sources::drop_draft(db, &card).await? {
            return Ok(());
        }
        db_sources::refresh(db, card.id, now).await?;
        if card.thread_id.is_none() && (card.title != title || card.description != description) {
            db_boards::edit_card(db, s.board_id, card.id, Some(title), Some(description)).await?;
        }
        return Ok(());
    }
    if now.closed {
        return Ok(());
    }
    let (Some(column), Some(by)) = (column, by) else {
        return Ok(());
    };
    let card = match db_boards::add_card(
        db,
        s.board_id,
        db_boards::NewCard {
            column: column.id,
            position: None,
            title,
            description,
            thread: None,
            by,
        },
    )
    .await?
    {
        Added::Added(c) => *c,
        _ => return Ok(()),
    };
    if !db_sources::link(db, &card, Some(s.id), now).await? {
        // Another sync filed it meanwhile.
        db_boards::delete_card(db, s.board_id, card.id).await?;
        return Ok(());
    }
    if super::boards::auto_starts(column) {
        if db_sources::in_flight(db, s.id).await? < i64::from(s.max_in_flight) {
            if let Err(e) = run_step(state, project, &card, column, by).await {
                tracing::warn!(card = %card.id, error = ?e.detail, "starting a source's card");
            }
        } else {
            db_sources::set_queued(db, card.id, true).await?;
        }
    } else if let Some(e) = entered(state, project, &card, column, by).await {
        tracing::warn!(card = %card.id, error = e, "a source's card entering its column");
    }
    Ok(())
}

/// Start queued cards as their sources' slots free.
async fn start_queued(state: &AppState) -> Result<(), ApiError> {
    let db = db(state)?;
    for s in db_sources::with_queue(db).await? {
        let free = i64::from(s.max_in_flight) - db_sources::in_flight(db, s.id).await?;
        if free <= 0 {
            continue;
        }
        let Some(project) = db_boards::project_of(db, s.board_id).await? else {
            continue;
        };
        let Some(by) = acting(state, project, &s).await? else {
            continue;
        };
        for id in db_sources::queued(db, s.id, free).await? {
            db_sources::set_queued(db, id, false).await?;
            let Some(card) = db_boards::card(db, s.board_id, id).await? else {
                continue;
            };
            let Some(mut column) = db_boards::column(db, s.board_id, card.column_id).await? else {
                continue;
            };
            column.access = Some(s.access.clone());
            if let Err(e) = run_step(state, project, &card, &column, by).await {
                tracing::warn!(card = %card.id, error = ?e.detail, "starting a queued card");
            }
        }
    }
    Ok(())
}

/// Comment on cards' issues once per event: started, each linked pull
/// request, approved at a gate, done.
async fn write_back(state: &AppState, kind: &str) -> Result<(), ApiError> {
    let db = db(state)?;
    let cards = db_sources::write_backs(db, kind).await?;
    if cards.is_empty() {
        return Ok(());
    }
    let ids: Vec<Uuid> = cards.iter().map(|c| c.card_id).collect();
    let made: HashSet<(Uuid, String)> = db_sources::comments_made(db, &ids)
        .await?
        .into_iter()
        .collect();
    let web = gh_issues::web_url(state);
    for c in cards {
        let github = if kind == "github" {
            match split_external(&c.external_id) {
                Some(g) => Some(g),
                None => continue,
            }
        } else {
            None
        };
        let mut say: Vec<(String, String)> = Vec::new();
        if let Some(t) = c.thread_id {
            say.push((
                "started".into(),
                format!(
                    "Anastro is working on this: **{}** ([open in Anastro](anastro://projects/{}/threads/{t})).",
                    c.thread_title.as_deref().filter(|t| !t.is_empty()).unwrap_or("a thread"),
                    c.project_id
                ),
            ));
        }
        for p in &c.pulls {
            let (r, n) = p.rsplit_once('#').unwrap_or((p, ""));
            say.push((
                format!("pull:{p}"),
                format!("Pull request: {web}/{r}/pull/{n}"),
            ));
        }
        if c.review.as_deref() == Some("approved") {
            say.push((
                format!("approved:{}:{}", c.column_name, c.review_round),
                format!("Approved at {}.", c.column_name),
            ));
        }
        if c.last_column {
            say.push(("done".into(), format!("Done: moved to {}.", c.column_name)));
        }
        for (event, body) in say {
            if made.contains(&(c.card_id, event.clone())) {
                continue;
            }
            if !db_sources::claim_comment(db, c.card_id, &event).await? {
                continue;
            }
            let made = match github {
                Some((repo, number)) => {
                    gh_issues::comment(state, c.project_id, repo, number, &body)
                        .await
                        .map(|id| id.to_string())
                }
                None => {
                    linear::comment(state, c.project_id, team_key(&c.key), &c.external_id, &body)
                        .await
                }
            };
            match made {
                Ok(id) => db_sources::commented(db, c.card_id, &event, &id).await?,
                Err(e) => {
                    tracing::debug!(card = %c.card_id, error = ?e.detail, "commenting on a card's issue");
                    db_sources::unclaim_comment(db, c.card_id, &event).await?;
                    break;
                }
            }
        }
    }
    Ok(())
}
