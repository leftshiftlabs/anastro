//! A thread's pull requests (§19.1, §15.3): the ones that belong to it, and
//! what the right panel's Pull request tab reads and does.

use serde::{Deserialize, Serialize};
use time::OffsetDateTime;
use utoipa::ToSchema;
use uuid::Uuid;

/// How a pull request came to belong to the thread.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum LinkSource {
    /// A person linked it from the Linked pull requests tab.
    Manual,
    /// The thread's agent linked it.
    Agent,
    /// The thread's agent opened it through Anastro.
    Created,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum PullRequestState {
    Open,
    Closed,
    Merged,
}

/// All of its checks together: failing if any failed, pending if any still runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ChecksState {
    Pending,
    Success,
    Failure,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct PullRequestActor {
    pub login: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub avatar_url: Option<String>,
    #[serde(default)]
    pub bot: bool,
}

/// Who GitHub sees acting when you review, merge or close from Anastro:
/// you, by your linked account, or the app's bot.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct GithubActingAs {
    pub kind: ActingKind,
    /// Your GitHub login, or `<slug>[bot]`.
    pub login: String,
    /// Whether you may act on this repository's pull requests from here.
    pub can_act: bool,
    /// Why not, when you can't.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ActingKind {
    User,
    App,
}

/// What a list row shows of a pull request, read from GitHub now.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct PullRequestSummary {
    pub title: String,
    pub state: PullRequestState,
    pub draft: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author: Option<PullRequestActor>,
    pub head_branch: String,
    pub base_branch: String,
    pub additions: u64,
    pub deletions: u64,
    pub changed_files: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checks: Option<ChecksState>,
    #[serde(with = "time::serde::rfc3339")]
    pub updated_at: OffsetDateTime,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct ThreadPullRequest {
    /// Merge after this linked pull request in the same repository.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub depends_on: Option<u64>,
    /// `owner/name`, lowercase.
    pub repo: String,
    pub number: u64,
    pub url: String,
    pub source: LinkSource,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub linked_by: Option<Uuid>,
    #[serde(with = "time::serde::rfc3339")]
    pub linked_at: OffsetDateTime,
    /// Missing when GitHub couldn't be read; `error` says why.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<PullRequestSummary>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct ThreadPullRequests {
    pub pull_requests: Vec<ThreadPullRequest>,
    /// When they were read from GitHub.
    #[serde(with = "time::serde::rfc3339")]
    pub synced_at: OffsetDateTime,
}

/// `POST /v1/threads/{id}/pull-requests`: link one.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct LinkPullRequest {
    /// Its URL, `owner/name#12`, or `#12` when the project has one repository.
    pub url: String,
}

/// `POST /v1/threads/{id}/pull-requests/open`: the agent opens one.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct OpenPullRequest {
    /// `owner/name`; may be left out when the project has one repository.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo: Option<String>,
    /// The branch with the changes, pushed already.
    pub head: String,
    /// Where they go; default: the repository's default branch, `main`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base: Option<String>,
    pub title: String,
    #[serde(default)]
    pub body: String,
    #[serde(default)]
    pub draft: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum MergeMethod {
    Merge,
    Squash,
    Rebase,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum CheckState {
    Pending,
    Success,
    Failure,
    Neutral,
    Skipped,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct PullRequestCheck {
    pub name: String,
    pub state: CheckState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum TimelineKind {
    Commit,
    Review,
    /// A comment in its conversation.
    Comment,
    /// A comment on one of its lines.
    ReviewComment,
}

/// One thing in its timeline, oldest first.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct TimelineItem {
    pub kind: TimelineKind,
    /// GitHub's ID (a commit's SHA).
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author: Option<PullRequestActor>,
    #[serde(with = "time::serde::rfc3339")]
    pub at: OffsetDateTime,
    /// Markdown; a commit's message.
    pub body: String,
    /// A review's verdict: `approved`, `changes_requested`, `commented`, `dismissed`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub diff_hunk: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub side: Option<DiffSide>,
    #[serde(default)]
    pub outdated: bool,
    /// The comment a line comment answers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub in_reply_to: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
}

/// One stop in a review guide: a place in the change, and what to see there.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct GuideStop {
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_line: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end_line: Option<u64>,
    /// Markdown.
    pub note: String,
}

/// The agent's tour of the change, in reading order, for the head it read.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct PullRequestGuide {
    /// Markdown: what the change does, and what only a maintainer can decide.
    pub summary: String,
    pub stops: Vec<GuideStop>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub head_sha: Option<String>,
    #[serde(default, with = "time::serde::rfc3339::option")]
    pub written_at: Option<OffsetDateTime>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct PullRequestDetail {
    pub repo: String,
    pub number: u64,
    pub url: String,
    pub title: String,
    /// Markdown.
    pub body: String,
    pub state: PullRequestState,
    pub draft: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author: Option<PullRequestActor>,
    pub head_branch: String,
    pub head_sha: String,
    pub base_branch: String,
    pub additions: u64,
    pub deletions: u64,
    pub changed_files: u64,
    pub commits: u64,
    pub comments: u64,
    /// Whether it merges cleanly; unknown while GitHub works it out.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mergeable: Option<bool>,
    /// GitHub's word for it: `clean`, `blocked`, `behind`, `dirty`, `unstable`, …
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mergeable_state: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub merged_by: Option<PullRequestActor>,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339")]
    pub updated_at: OffsetDateTime,
    #[serde(default, with = "time::serde::rfc3339::option")]
    pub merged_at: Option<OffsetDateTime>,
    #[serde(default, with = "time::serde::rfc3339::option")]
    pub closed_at: Option<OffsetDateTime>,
    /// The methods the repository allows.
    pub merge_methods: Vec<MergeMethod>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checks_state: Option<ChecksState>,
    pub checks: Vec<PullRequestCheck>,
    pub timeline: Vec<TimelineItem>,
    /// How it belongs to the thread, if it does.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<LinkSource>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub guide: Option<PullRequestGuide>,
    pub acting_as: GithubActingAs,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ViewedState {
    Viewed,
    Unviewed,
    /// Viewed before its latest change.
    Dismissed,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct PullRequestFile {
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_path: Option<String>,
    /// `added`, `removed`, `modified`, `renamed`, `copied`, `changed`.
    pub status: String,
    pub additions: u64,
    pub deletions: u64,
    /// Its hunks; missing for binary files and very large diffs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub patch: Option<String>,
    /// Your viewed state, with a linked GitHub account.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub viewed: Option<ViewedState>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct PullRequestFiles {
    pub files: Vec<PullRequestFile>,
    /// Files can be marked viewed: GitHub keeps that per person, so it takes
    /// a linked GitHub account.
    pub viewed_available: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ReviewVerdict {
    Comment,
    Approve,
    RequestChanges,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct SubmitReview {
    pub verdict: ReviewVerdict,
    /// Markdown; required to comment.
    #[serde(default)]
    pub body: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum PullRequestAction {
    Merge,
    Close,
    Reopen,
    /// Take a draft out of draft.
    Ready,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct PullRequestActionRequest {
    pub action: PullRequestAction,
    /// For `merge`; default: the first the repository allows.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub merge_method: Option<MergeMethod>,
    /// For `merge`: only while the head is still this commit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub head_sha: Option<String>,
}

/// What GitHub did, and as whom.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct PullRequestActed {
    pub acting_as: GithubActingAs,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct SetFileViewed {
    pub path: String,
    pub viewed: bool,
}

/// A line comment, or a reply to an existing review comment.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct CreateReviewComment {
    pub body: String,
    #[serde(default)]
    pub in_reply_to: Option<u64>,
    #[serde(default)]
    pub path: Option<String>,
    #[serde(default)]
    pub line: Option<u64>,
    #[serde(default)]
    pub start_line: Option<u64>,
    #[serde(default)]
    pub start_side: Option<DiffSide>,
    #[serde(default)]
    pub side: Option<DiffSide>,
    /// The head that the reviewer read. Required for a new line comment.
    #[serde(default)]
    pub head_sha: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum DiffSide {
    Left,
    Right,
}

/// Bottom to top, in merge order. An empty list clears the repository's stack.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct SetPullRequestStack {
    pub numbers: Vec<u64>,
}
