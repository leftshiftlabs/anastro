//! Pull requests (§19.1): what the right panel's Pull request tabs read and
//! do, through an installation token or a user's own token. Shapes are
//! GitHub's REST answers, trimmed to the fields Anastro reads; GraphQL only
//! where REST has no equivalent (ready for review, files viewed).

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use time::OffsetDateTime;

use super::{Auth, Github, GithubError, Result, decode, optional, segment};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Actor {
    pub login: String,
    #[serde(default)]
    pub avatar_url: Option<String>,
    #[serde(rename = "type", default)]
    pub kind: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct RepoRef {
    pub full_name: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Branch {
    #[serde(rename = "ref")]
    pub name: String,
    pub sha: String,
    #[serde(default)]
    pub repo: Option<RepoRef>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct PullRequest {
    pub node_id: String,
    pub number: u64,
    pub html_url: String,
    pub title: String,
    #[serde(default)]
    pub body: Option<String>,
    /// `open` or `closed`; a merged one is closed with `merged`.
    pub state: String,
    #[serde(default)]
    pub draft: bool,
    #[serde(default)]
    pub merged: bool,
    #[serde(default)]
    pub labels: Vec<super::issues::Label>,
    #[serde(default)]
    pub user: Option<Actor>,
    pub head: Branch,
    pub base: Branch,
    #[serde(default)]
    pub additions: u64,
    #[serde(default)]
    pub deletions: u64,
    #[serde(default)]
    pub changed_files: u64,
    #[serde(default)]
    pub commits: u64,
    #[serde(default)]
    pub comments: u64,
    #[serde(default)]
    pub review_comments: u64,
    #[serde(default)]
    pub mergeable: Option<bool>,
    #[serde(default)]
    pub mergeable_state: Option<String>,
    #[serde(default)]
    pub merged_by: Option<Actor>,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339")]
    pub updated_at: OffsetDateTime,
    #[serde(default, with = "time::serde::rfc3339::option")]
    pub merged_at: Option<OffsetDateTime>,
    #[serde(default, with = "time::serde::rfc3339::option")]
    pub closed_at: Option<OffsetDateTime>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct PullFile {
    pub filename: String,
    #[serde(default)]
    pub previous_filename: Option<String>,
    /// `added`, `removed`, `modified`, `renamed`, `copied`, `changed`, `unchanged`.
    pub status: String,
    #[serde(default)]
    pub additions: u64,
    #[serde(default)]
    pub deletions: u64,
    /// The file's hunks; absent for binary files and very large diffs.
    #[serde(default)]
    pub patch: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct GitActor {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default, with = "time::serde::rfc3339::option")]
    pub date: Option<OffsetDateTime>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct CommitInfo {
    pub message: String,
    #[serde(default)]
    pub author: Option<GitActor>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Commit {
    pub sha: String,
    pub commit: CommitInfo,
    #[serde(default)]
    pub author: Option<Actor>,
    #[serde(default)]
    pub html_url: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Review {
    pub id: u64,
    #[serde(default)]
    pub user: Option<Actor>,
    #[serde(default)]
    pub body: Option<String>,
    /// `APPROVED`, `CHANGES_REQUESTED`, `COMMENTED`, `DISMISSED`, `PENDING`.
    pub state: String,
    #[serde(default, with = "time::serde::rfc3339::option")]
    pub submitted_at: Option<OffsetDateTime>,
    #[serde(default)]
    pub html_url: Option<String>,
    #[serde(default)]
    pub commit_id: Option<String>,
}

/// A conversation comment (on the issue) or a review comment (on a line).
#[derive(Debug, Clone, Deserialize)]
pub struct Comment {
    pub id: u64,
    /// On repository-wide lists: the pull request's API URL, ending in its number.
    #[serde(default)]
    pub pull_request_url: Option<String>,
    #[serde(default)]
    pub user: Option<Actor>,
    #[serde(default)]
    pub body: String,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
    #[serde(default)]
    pub html_url: Option<String>,
    #[serde(default)]
    pub path: Option<String>,
    #[serde(default)]
    pub line: Option<u64>,
    #[serde(default)]
    pub original_line: Option<u64>,
    #[serde(default)]
    pub side: Option<String>,
    #[serde(default)]
    pub diff_hunk: Option<String>,
    #[serde(default)]
    pub in_reply_to_id: Option<u64>,
    #[serde(default)]
    pub pull_request_review_id: Option<u64>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct CheckRun {
    pub name: String,
    /// `queued`, `in_progress`, `completed`, …
    pub status: String,
    #[serde(default)]
    pub conclusion: Option<String>,
    #[serde(default)]
    pub html_url: Option<String>,
}

/// A commit status (the older API some CI still reports through).
#[derive(Debug, Clone, Deserialize)]
pub struct Status {
    pub context: String,
    /// `pending`, `success`, `failure`, `error`.
    pub state: String,
    #[serde(default)]
    pub target_url: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
}

/// The repository's merge settings; GitHub leaves them out for tokens that
/// can't push, which then means every method.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct RepoSettings {
    #[serde(default)]
    pub allow_merge_commit: Option<bool>,
    #[serde(default)]
    pub allow_squash_merge: Option<bool>,
    #[serde(default)]
    pub allow_rebase_merge: Option<bool>,
    #[serde(default)]
    pub default_branch: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReviewEvent {
    Comment,
    Approve,
    RequestChanges,
}

impl ReviewEvent {
    fn as_str(self) -> &'static str {
        match self {
            Self::Comment => "COMMENT",
            Self::Approve => "APPROVE",
            Self::RequestChanges => "REQUEST_CHANGES",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MergeMethod {
    Merge,
    Squash,
    Rebase,
}

impl MergeMethod {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Merge => "merge",
            Self::Squash => "squash",
            Self::Rebase => "rebase",
        }
    }
}

/// Whether you've viewed a file (GitHub's `FileViewedState`): `dismissed`
/// is viewed before its latest change.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ViewedState {
    Viewed,
    Unviewed,
    Dismissed,
}

/// `owner/repo#number` as a URL path under `/repos`.
pub(super) fn pr_path(owner: &str, repo: &str) -> Result<String> {
    Ok(format!("/repos/{}/{}", segment(owner)?, segment(repo)?))
}

fn paged(path: &str, page: u32) -> String {
    let sep = if path.contains('?') { '&' } else { '?' };
    format!("{path}{sep}per_page=100&page={page}")
}

impl Github {
    pub(super) async fn list<T: serde::de::DeserializeOwned>(
        &self,
        path: &str,
        token: &str,
        max_pages: u32,
    ) -> Result<Vec<T>> {
        let mut out = Vec::new();
        for page in 1..=max_pages {
            let batch: Vec<T> = self.get(&paged(path, page), Auth::Token(token)).await?;
            let last = batch.len() < 100;
            out.extend(batch);
            if last {
                break;
            }
        }
        Ok(out)
    }

    async fn send(
        &self,
        method: reqwest::Method,
        path: &str,
        token: &str,
        body: Value,
    ) -> Result<Value> {
        Ok(self
            .call(method, path, Auth::Token(token), Some(body))
            .await?
            .unwrap_or_default())
    }

    /// An installation token for one repository with exactly `permissions`.
    pub async fn installation_token_with(
        &self,
        key: &super::AppKey,
        installation: u64,
        repo: &str,
        permissions: Value,
    ) -> Result<super::InstallationToken> {
        let path = format!("/app/installations/{installation}/access_tokens");
        let body = json!({ "repositories": [repo], "permissions": permissions });
        let v = self
            .call(reqwest::Method::POST, &path, Auth::App(key), Some(body))
            .await?
            .unwrap_or_default();
        decode(&path, v)
    }

    pub async fn pull(
        &self,
        token: &str,
        owner: &str,
        repo: &str,
        number: u64,
    ) -> Result<Option<PullRequest>> {
        let path = format!("{}/pulls/{number}", pr_path(owner, repo)?);
        optional(self.get(&path, Auth::Token(token)).await)
    }

    /// Its files with their patches: GitHub lists at most 3,000.
    pub async fn pull_files(
        &self,
        token: &str,
        owner: &str,
        repo: &str,
        number: u64,
    ) -> Result<Vec<PullFile>> {
        let path = format!("{}/pulls/{number}/files", pr_path(owner, repo)?);
        self.list(&path, token, 30).await
    }

    pub async fn pull_commits(
        &self,
        token: &str,
        owner: &str,
        repo: &str,
        number: u64,
    ) -> Result<Vec<Commit>> {
        let path = format!("{}/pulls/{number}/commits", pr_path(owner, repo)?);
        self.list(&path, token, 3).await
    }

    pub async fn pull_reviews(
        &self,
        token: &str,
        owner: &str,
        repo: &str,
        number: u64,
    ) -> Result<Vec<Review>> {
        let path = format!("{}/pulls/{number}/reviews", pr_path(owner, repo)?);
        self.list(&path, token, 5).await
    }

    /// Comments on its lines.
    pub async fn review_comments(
        &self,
        token: &str,
        owner: &str,
        repo: &str,
        number: u64,
    ) -> Result<Vec<Comment>> {
        let path = format!("{}/pulls/{number}/comments", pr_path(owner, repo)?);
        self.list(&path, token, 5).await
    }

    /// Its conversation's comments.
    pub async fn issue_comments(
        &self,
        token: &str,
        owner: &str,
        repo: &str,
        number: u64,
    ) -> Result<Vec<Comment>> {
        let path = format!("{}/issues/{number}/comments", pr_path(owner, repo)?);
        self.list(&path, token, 5).await
    }

    /// A repository's open pull requests, newest first (one page of 50).
    pub async fn open_pulls(
        &self,
        token: &str,
        owner: &str,
        repo: &str,
    ) -> Result<Vec<PullRequest>> {
        let path = format!(
            "{}/pulls?state=open&sort=created&direction=desc&per_page=50",
            pr_path(owner, repo)?
        );
        self.get(&path, Auth::Token(token)).await
    }

    /// Review comments across a repository's pull requests since `since`, oldest first.
    pub async fn review_comments_since(
        &self,
        token: &str,
        owner: &str,
        repo: &str,
        since: OffsetDateTime,
    ) -> Result<Vec<Comment>> {
        let at = since
            .format(&time::format_description::well_known::Rfc3339)
            .unwrap_or_default()
            .replace(':', "%3A")
            .replace('+', "%2B");
        let path = format!(
            "{}/pulls/comments?sort=created&direction=asc&since={at}",
            pr_path(owner, repo)?
        );
        self.list(&path, token, 3).await
    }

    pub async fn check_runs(
        &self,
        token: &str,
        owner: &str,
        repo: &str,
        sha: &str,
    ) -> Result<Vec<CheckRun>> {
        #[derive(Deserialize)]
        struct Runs {
            #[serde(default)]
            check_runs: Vec<CheckRun>,
        }
        let path = format!(
            "{}/commits/{}/check-runs?per_page=100",
            pr_path(owner, repo)?,
            segment(sha)?
        );
        Ok(self
            .get::<Runs>(&path, Auth::Token(token))
            .await?
            .check_runs)
    }

    pub async fn statuses(
        &self,
        token: &str,
        owner: &str,
        repo: &str,
        sha: &str,
    ) -> Result<Vec<Status>> {
        #[derive(Deserialize)]
        struct Combined {
            #[serde(default)]
            statuses: Vec<Status>,
        }
        let path = format!(
            "{}/commits/{}/status?per_page=100",
            pr_path(owner, repo)?,
            segment(sha)?
        );
        Ok(self
            .get::<Combined>(&path, Auth::Token(token))
            .await?
            .statuses)
    }

    pub async fn repo_settings(
        &self,
        token: &str,
        owner: &str,
        repo: &str,
    ) -> Result<RepoSettings> {
        self.get(&pr_path(owner, repo)?, Auth::Token(token)).await
    }

    pub async fn submit_review(
        &self,
        token: &str,
        owner: &str,
        repo: &str,
        number: u64,
        event: ReviewEvent,
        body: &str,
    ) -> Result<Review> {
        let path = format!("{}/pulls/{number}/reviews", pr_path(owner, repo)?);
        let mut req = json!({ "event": event.as_str() });
        if !body.is_empty() {
            req["body"] = json!(body);
        }
        let v = self.send(reqwest::Method::POST, &path, token, req).await?;
        decode(&path, v)
    }

    pub async fn create_review_comment(
        &self,
        token: &str,
        owner: &str,
        repo: &str,
        number: u64,
        body: Value,
    ) -> Result<Comment> {
        let path = format!("{}/pulls/{number}/comments", pr_path(owner, repo)?);
        let value = self.send(reqwest::Method::POST, &path, token, body).await?;
        decode(&path, value)
    }

    pub async fn retarget_pull(
        &self,
        token: &str,
        owner: &str,
        repo: &str,
        number: u64,
        base: &str,
    ) -> Result<PullRequest> {
        let path = format!("{}/pulls/{number}", pr_path(owner, repo)?);
        let value = self
            .send(reqwest::Method::PATCH, &path, token, json!({"base":base}))
            .await?;
        decode(&path, value)
    }

    /// Merge it, as long as its head is still `sha`.
    pub async fn merge_pull(
        &self,
        token: &str,
        owner: &str,
        repo: &str,
        number: u64,
        method: MergeMethod,
        sha: &str,
    ) -> Result<()> {
        let path = format!("{}/pulls/{number}/merge", pr_path(owner, repo)?);
        self.send(
            reqwest::Method::PUT,
            &path,
            token,
            json!({ "merge_method": method.as_str(), "sha": sha }),
        )
        .await
        .map(drop)
    }

    /// Close it, or reopen it.
    pub async fn set_pull_open(
        &self,
        token: &str,
        owner: &str,
        repo: &str,
        number: u64,
        open: bool,
    ) -> Result<PullRequest> {
        let path = format!("{}/pulls/{number}", pr_path(owner, repo)?);
        let state = if open { "open" } else { "closed" };
        let v = self
            .send(
                reqwest::Method::PATCH,
                &path,
                token,
                json!({ "state": state }),
            )
            .await?;
        decode(&path, v)
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn create_pull(
        &self,
        token: &str,
        owner: &str,
        repo: &str,
        title: &str,
        head: &str,
        base: &str,
        body: &str,
        draft: bool,
    ) -> Result<PullRequest> {
        let path = format!("{}/pulls", pr_path(owner, repo)?);
        let v = self
            .send(
                reqwest::Method::POST,
                &path,
                token,
                json!({ "title": title, "head": head, "base": base, "body": body, "draft": draft }),
            )
            .await?;
        decode(&path, v)
    }

    /// A GraphQL request; GitHub's `errors` become a 422.
    pub async fn graphql(&self, token: &str, query: &str, variables: Value) -> Result<Value> {
        let v = self
            .send(
                reqwest::Method::POST,
                "/graphql",
                token,
                json!({ "query": query, "variables": variables }),
            )
            .await?;
        if let Some(errors) = v["errors"].as_array().filter(|e| !e.is_empty()) {
            let message = errors
                .iter()
                .filter_map(|e| e["message"].as_str())
                .collect::<Vec<_>>()
                .join("; ");
            return Err(GithubError::Status {
                status: 422,
                message,
            });
        }
        Ok(v["data"].clone())
    }

    /// Take a draft out of draft (REST can't).
    pub async fn mark_ready(&self, token: &str, node_id: &str) -> Result<()> {
        self.graphql(
            token,
            "mutation MarkReady($id: ID!) { markPullRequestReadyForReview(input: {pullRequestId: $id}) { pullRequest { isDraft } } }",
            json!({ "id": node_id }),
        )
        .await
        .map(drop)
    }

    /// Which of its files the token's user has viewed: a user's token only.
    pub async fn files_viewed(
        &self,
        token: &str,
        owner: &str,
        repo: &str,
        number: u64,
    ) -> Result<Vec<(String, ViewedState)>> {
        let mut out = Vec::new();
        let mut after: Option<String> = None;
        for _ in 0..30 {
            let data = self
                .graphql(
                    token,
                    "query FilesViewed($owner: String!, $repo: String!, $number: Int!, $after: String) { repository(owner: $owner, name: $repo) { pullRequest(number: $number) { files(first: 100, after: $after) { nodes { path viewerViewedState } pageInfo { hasNextPage endCursor } } } } }",
                    json!({ "owner": owner, "repo": repo, "number": number, "after": after }),
                )
                .await?;
            let files = &data["repository"]["pullRequest"]["files"];
            for n in files["nodes"].as_array().into_iter().flatten() {
                if let (Some(path), Ok(state)) = (
                    n["path"].as_str(),
                    serde_json::from_value::<ViewedState>(n["viewerViewedState"].clone()),
                ) {
                    out.push((path.to_owned(), state));
                }
            }
            if files["pageInfo"]["hasNextPage"] != json!(true) {
                break;
            }
            after = files["pageInfo"]["endCursor"].as_str().map(str::to_owned);
        }
        Ok(out)
    }

    pub async fn set_file_viewed(
        &self,
        token: &str,
        node_id: &str,
        path: &str,
        viewed: bool,
    ) -> Result<()> {
        let query = if viewed {
            "mutation Viewed($id: ID!, $path: String!) { markFileAsViewed(input: {pullRequestId: $id, path: $path}) { clientMutationId } }"
        } else {
            "mutation Unviewed($id: ID!, $path: String!) { unmarkFileAsViewed(input: {pullRequestId: $id, path: $path}) { clientMutationId } }"
        };
        self.graphql(token, query, json!({ "id": node_id, "path": path }))
            .await
            .map(drop)
    }
}

/// `owner/repo` and the number of a pull request named by its URL
/// (`https://github.com/o/r/pull/12`, with or without the scheme or a
/// trailing path), `o/r#12`, or `#12` and `12` when the repository is known.
pub fn parse_pull_ref(s: &str, web_host: &str) -> Option<(Option<(String, String)>, u64)> {
    let s = s.trim();
    let number = |n: &str| {
        n.trim_start_matches('#')
            .parse::<u64>()
            .ok()
            .filter(|n| *n > 0)
    };
    if let Some(n) = number(s) {
        return Some((None, n));
    }
    let rest = s
        .strip_prefix("https://")
        .or_else(|| s.strip_prefix("http://"))
        .unwrap_or(s);
    let rest = rest.split(['?', '#']).next().unwrap_or(rest);
    for host in [web_host, "github.com", "www.github.com"] {
        if let Some(path) = rest.strip_prefix(host).and_then(|p| p.strip_prefix('/')) {
            let parts: Vec<&str> = path.split('/').collect();
            if parts.len() >= 4 && parts[2] == "pull" {
                let (owner, name) = super::parse_repo(&format!("{}/{}", parts[0], parts[1]))?;
                return Some((Some((owner, name)), number(parts[3])?));
            }
            return None;
        }
    }
    let (repo, n) = s.split_once('#')?;
    let (owner, name) = super::parse_repo(repo).filter(|_| repo.split('/').count() == 2)?;
    Some((Some((owner, name)), number(n)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pull_request_references() {
        let r = |s| parse_pull_ref(s, "github.com");
        let acme = Some(("acme".to_owned(), "api".to_owned()));
        assert_eq!(
            r("https://github.com/Acme/api/pull/12"),
            Some((acme.clone(), 12))
        );
        assert_eq!(
            r("github.com/acme/api/pull/12/files"),
            Some((acme.clone(), 12))
        );
        assert_eq!(
            r("https://github.com/acme/api/pull/12#discussion"),
            Some((acme.clone(), 12))
        );
        assert_eq!(r("acme/api#7"), Some((acme, 7)));
        assert_eq!(r("#7"), Some((None, 7)));
        assert_eq!(r("7"), Some((None, 7)));
        assert_eq!(r("https://github.com/acme/api/issues/12"), None);
        assert_eq!(r("https://example.com/acme/api/pull/12"), None);
        assert_eq!(r("acme#1"), None);
        assert_eq!(r("#0"), None);
    }
}
