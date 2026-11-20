//! GitHub issues for board sources (docs/board-automation.md §8): read,
//! commented on, closed and reopened as the app, with an installation
//! token for the one repository and only issues' permission.

use anastro_integrations::github::issues::{Issue, IssueFilter};
use serde_json::json;
use uuid::Uuid;

use super::pulls::{Target, target};
use super::{github_error, integrations};
use crate::{ApiError, AppState};

/// A project's repository and a token for its issues.
async fn repo_issues(
    state: &AppState,
    project: Uuid,
    repo: &str,
    write: bool,
) -> Result<(Target, String), ApiError> {
    let (i, db) = integrations(state)?;
    let app = i.app(db).await?;
    let (owner, name) = anastro_integrations::github::parse_repo(repo).ok_or_else(|| {
        ApiError::new(
            axum::http::StatusCode::BAD_REQUEST,
            format!("{repo:?} isn't owner/name"),
        )
    })?;
    let t = target(db, project, &owner, &name).await?;
    let permissions = json!({ "issues": if write { "write" } else { "read" }, "metadata": "read" });
    let tok = i
        .github()?
        .api
        .installation_token_with(
            &app.key,
            t.repo.installation_id as u64,
            &t.name,
            permissions,
        )
        .await
        .map_err(github_error)?;
    Ok((t, tok.token))
}

/// Issues of a project's repository updated since `f.since`, every page up
/// to ten of a hundred.
pub(crate) async fn list(
    state: &AppState,
    project: Uuid,
    repo: &str,
    f: &IssueFilter<'_>,
) -> Result<Vec<Issue>, ApiError> {
    let (t, token) = repo_issues(state, project, repo, false).await?;
    let (i, _) = integrations(state)?;
    i.github()?
        .api
        .issues(&token, &t.owner, &t.name, f, 10)
        .await
        .map_err(github_error)
}

pub(crate) async fn get(
    state: &AppState,
    project: Uuid,
    repo: &str,
    number: u64,
) -> Result<Option<Issue>, ApiError> {
    let (t, token) = repo_issues(state, project, repo, false).await?;
    let (i, _) = integrations(state)?;
    i.github()?
        .api
        .issue(&token, &t.owner, &t.name, number)
        .await
        .map_err(github_error)
}

pub(crate) async fn comment(
    state: &AppState,
    project: Uuid,
    repo: &str,
    number: u64,
    body: &str,
) -> Result<u64, ApiError> {
    let (t, token) = repo_issues(state, project, repo, true).await?;
    let (i, _) = integrations(state)?;
    i.github()?
        .api
        .comment_issue(&token, &t.owner, &t.name, number, body)
        .await
        .map_err(github_error)
}

pub(crate) async fn set_open(
    state: &AppState,
    project: Uuid,
    repo: &str,
    number: u64,
    open: bool,
) -> Result<Issue, ApiError> {
    let (t, token) = repo_issues(state, project, repo, true).await?;
    let (i, _) = integrations(state)?;
    i.github()?
        .api
        .set_issue_open(&token, &t.owner, &t.name, number, open)
        .await
        .map_err(github_error)
}

/// Open issues of the project's repositories matching `text`: each with
/// its repository.
pub(crate) async fn search(
    state: &AppState,
    project: Uuid,
    text: &str,
) -> Result<Vec<(String, Issue)>, ApiError> {
    let (_, db) = integrations(state)?;
    let mut out = Vec::new();
    for r in anastro_db::integrations::repos(db, project).await? {
        let Ok((t, token)) = repo_issues(state, project, &r.repo, false).await else {
            continue;
        };
        let (i, _) = integrations(state)?;
        match i
            .github()?
            .api
            .search_issues(&token, &t.owner, &t.name, text)
            .await
        {
            Ok(found) => out.extend(found.into_iter().map(|f| (t.full.clone(), f))),
            Err(e) => tracing::debug!(repo = r.repo, error = %e, "searching issues"),
        }
    }
    Ok(out)
}

/// GitHub's web address, for links: `https://github.com` but for tests.
pub(crate) fn web_url(state: &AppState) -> String {
    integrations(state)
        .ok()
        .and_then(|(i, _)| i.github().ok().map(|g| g.api.web_url.clone()))
        .unwrap_or_else(|| "https://github.com".into())
}
