//! Issues (docs/board-automation.md §8): what a board's GitHub sources read,
//! and what they write back, as the app. A pull request is an issue to
//! GitHub's issues API; the lists here leave them out.

use serde::Deserialize;
use serde_json::json;
use time::OffsetDateTime;

use super::pulls::{Actor, pr_path};
use super::{Auth, Github, Result, decode, optional};

#[derive(Debug, Clone, Deserialize)]
pub struct Label {
    pub name: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Milestone {
    pub number: u64,
    #[serde(default)]
    pub title: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Issue {
    pub number: u64,
    pub title: String,
    #[serde(default)]
    pub body: Option<String>,
    /// `open` or `closed`.
    pub state: String,
    pub html_url: String,
    #[serde(default)]
    pub labels: Vec<Label>,
    #[serde(default)]
    pub assignee: Option<Actor>,
    #[serde(default)]
    pub milestone: Option<Milestone>,
    #[serde(with = "time::serde::rfc3339")]
    pub updated_at: OffsetDateTime,
    /// Set when it's a pull request.
    #[serde(default)]
    pub pull_request: Option<serde_json::Value>,
}

impl Issue {
    pub fn is_pull_request(&self) -> bool {
        self.pull_request.is_some()
    }
}

/// What a list of a repository's issues asks for.
#[derive(Debug, Clone, Default)]
pub struct IssueFilter<'a> {
    /// All of them.
    pub labels: &'a [String],
    pub assignee: Option<&'a str>,
    /// Its number.
    pub milestone: Option<u64>,
    /// Updated at or after this.
    pub since: Option<OffsetDateTime>,
}

fn query_value(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                (b as char).to_string()
            }
            _ => format!("%{b:02X}"),
        })
        .collect()
}

impl Github {
    /// A repository's issues (open and closed, not pull requests), oldest
    /// update first, every page up to `max_pages` of 100.
    pub async fn issues(
        &self,
        token: &str,
        owner: &str,
        repo: &str,
        f: &IssueFilter<'_>,
        max_pages: u32,
    ) -> Result<Vec<Issue>> {
        let mut path = format!(
            "{}/issues?state=all&sort=updated&direction=asc",
            pr_path(owner, repo)?
        );
        if !f.labels.is_empty() {
            path.push_str(&format!("&labels={}", query_value(&f.labels.join(","))));
        }
        if let Some(a) = f.assignee {
            path.push_str(&format!("&assignee={}", query_value(a)));
        }
        if let Some(m) = f.milestone {
            path.push_str(&format!("&milestone={m}"));
        }
        if let Some(since) = f.since {
            let at = since
                .format(&time::format_description::well_known::Rfc3339)
                .unwrap_or_default();
            path.push_str(&format!("&since={}", query_value(&at)));
        }
        let all: Vec<Issue> = self.list(&path, token, max_pages).await?;
        Ok(all.into_iter().filter(|i| !i.is_pull_request()).collect())
    }

    pub async fn issue(
        &self,
        token: &str,
        owner: &str,
        repo: &str,
        number: u64,
    ) -> Result<Option<Issue>> {
        let path = format!("{}/issues/{number}", pr_path(owner, repo)?);
        optional(self.get(&path, Auth::Token(token)).await)
    }

    /// Comment on an issue (or a pull request's conversation): its ID.
    pub async fn comment_issue(
        &self,
        token: &str,
        owner: &str,
        repo: &str,
        number: u64,
        body: &str,
    ) -> Result<u64> {
        #[derive(Deserialize)]
        struct Made {
            id: u64,
        }
        let path = format!("{}/issues/{number}/comments", pr_path(owner, repo)?);
        let v = self
            .call(
                reqwest::Method::POST,
                &path,
                Auth::Token(token),
                Some(json!({ "body": body })),
            )
            .await?
            .unwrap_or_default();
        Ok(decode::<Made>(&path, v)?.id)
    }

    /// Close or reopen an issue.
    pub async fn set_issue_open(
        &self,
        token: &str,
        owner: &str,
        repo: &str,
        number: u64,
        open: bool,
    ) -> Result<Issue> {
        let path = format!("{}/issues/{number}", pr_path(owner, repo)?);
        let state = if open { "open" } else { "closed" };
        let v = self
            .call(
                reqwest::Method::PATCH,
                &path,
                Auth::Token(token),
                Some(json!({ "state": state })),
            )
            .await?
            .unwrap_or_default();
        decode(&path, v)
    }

    /// Open issues of a repository matching `text`, best first.
    pub async fn search_issues(
        &self,
        token: &str,
        owner: &str,
        repo: &str,
        text: &str,
    ) -> Result<Vec<Issue>> {
        #[derive(Deserialize)]
        struct Found {
            #[serde(default)]
            items: Vec<Issue>,
        }
        let q = format!("repo:{owner}/{repo} is:issue is:open {}", text.trim());
        let path = format!("/search/issues?per_page=20&q={}", query_value(&q));
        Ok(self
            .get::<Found>(&path, Auth::Token(token))
            .await?
            .items
            .into_iter()
            .filter(|i| !i.is_pull_request())
            .collect())
    }
}
