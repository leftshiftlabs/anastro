//! Recorded GitHub and 1Password Connect APIs on a local port, and
//! `anastro-op-sdk` on a Unix socket, for tests (§16.3): the answers are the real APIs' shapes, trimmed to the fields
//! Anastro reads.

#![allow(clippy::result_large_err)]

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post, put};
use axum::{Form, Json, Router};
use serde_json::{Value, json};
use time::OffsetDateTime;

/// The fake app's private key, and its public half (PKCS#1 DER, base64).
pub const APP_KEY: &str = include_str!("../tests/fixtures/app-key.pem");
pub const APP_PUBLIC_KEY: &str = include_str!("../tests/fixtures/app-key.pub.der.b64");
pub const APP_ID: u64 = 4242;
pub const APP_SLUG: &str = "anastro-test";
pub const CLIENT_ID: &str = "Iv23liTestClient";
pub const CLIENT_SECRET: &str = "test-client-secret";
pub const WEBHOOK_SECRET: &str = "test-webhook-secret";
pub const BOT_ID: u64 = 190000001;

async fn serve(router: Router) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr: SocketAddr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    format!("http://{addr}")
}

/// A minted installation token, as the fake saw the request.
#[derive(Debug, Clone)]
pub struct Minted {
    pub installation: u64,
    pub token: String,
    pub repositories: Vec<String>,
    pub permissions: Value,
}

#[derive(Debug, Default)]
pub struct GithubState {
    /// Installation JSON by ID.
    pub installations: BTreeMap<u64, Value>,
    /// `owner/repo` (lowercase) → the installation covering it.
    pub repos: BTreeMap<String, u64>,
    /// `owner/repo` → what the linked user may do there (pull, push).
    pub user_access: BTreeMap<String, (bool, bool)>,
    pub minted: Vec<Minted>,
    pub git_heads: BTreeMap<(String, String), String>,
    pub git_commits: Vec<Value>,
    pub revoked: Vec<String>,
    /// Requests with a bad or missing app JWT.
    pub bad_jwts: u32,
    /// Pull requests by `owner/repo` (lowercase) and number.
    pub pulls: BTreeMap<(String, u64), FakePull>,
    /// Issues by repository and number, as GitHub answers them.
    pub issues: BTreeMap<(String, u64), Value>,
    /// Comments made on issues: repository, number, by whom, the body.
    pub issue_comments_made: Vec<(String, u64, String, String)>,
    /// What tokens did to pull requests, in order.
    pub acted: Vec<Acted>,
    /// The linked user's `/user` answer, if not Alice's account.
    pub user: Option<Value>,
    /// The linked user's `/user/emails` answer, if not Alice's addresses.
    pub emails: Option<Vec<Value>>,
    /// Answer `/user/emails` as GitHub does when the app lacks "Email
    /// addresses: read".
    pub emails_refused: bool,
    /// The installations `/user/installations` lists, if not every one.
    pub user_installations: Option<Vec<u64>>,
    /// Answer `/user/installations` with a server error.
    pub user_installations_fail: bool,
    /// Requests to anything else, which the fake answers `{"ok": true}`.
    pub other: Vec<Other>,
}

/// A request the fake has no route for, as it arrived.
#[derive(Debug, Clone)]
pub struct Other {
    pub method: String,
    pub path: String,
    pub authorization: String,
    pub body: Value,
}

/// A pull request and what GitHub lists of it.
#[derive(Debug, Clone, Default)]
pub struct FakePull {
    pub pr: Value,
    pub files: Vec<Value>,
    pub commits: Vec<Value>,
    pub reviews: Vec<Value>,
    pub review_comments: Vec<Value>,
    pub issue_comments: Vec<Value>,
    pub check_runs: Vec<Value>,
    pub statuses: Vec<Value>,
    /// The linked user's viewed state by path (`VIEWED`, `DISMISSED`).
    pub viewed: BTreeMap<String, String>,
}

/// A change made to a pull request: by whom (`<slug>[bot]` for an
/// installation token, the user's login for theirs), and what.
#[derive(Debug, Clone)]
pub struct Acted {
    pub by: String,
    pub repo: String,
    pub number: u64,
    pub action: String,
    pub body: Value,
}

#[derive(Clone)]
pub struct FakeGithub {
    pub url: String,
    pub state: Arc<Mutex<GithubState>>,
}

impl FakeGithub {
    pub async fn start() -> Self {
        let state = Arc::new(Mutex::new(GithubState::default()));
        let router = Router::new()
            .route("/app-manifests/{code}/conversions", post(conversion))
            .route("/app", get(app))
            .route("/app/installations", get(installations))
            .route("/app/installations/{id}", get(installation))
            .route("/app/installations/{id}/access_tokens", post(access_token))
            .route("/repos/{owner}/{repo}/installation", get(repo_installation))
            .route("/repos/{owner}/{repo}", get(user_repo))
            .route("/installation/token", delete(revoke))
            .route("/installation/repositories", get(installation_repos))
            .route("/users/{login}", get(bot))
            .route(
                "/repos/{owner}/{repo}/pulls",
                get(list_pulls).post(create_pull),
            )
            .route(
                "/repos/{owner}/{repo}/pulls/comments",
                get(repo_review_comments),
            )
            .route(
                "/repos/{owner}/{repo}/pulls/{number}",
                get(get_pull).patch(patch_pull),
            )
            .route(
                "/repos/{owner}/{repo}/pulls/{number}/files",
                get(pull_files),
            )
            .route(
                "/repos/{owner}/{repo}/pulls/{number}/commits",
                get(pull_commits),
            )
            .route(
                "/repos/{owner}/{repo}/pulls/{number}/reviews",
                get(pull_reviews).post(submit_review),
            )
            .route(
                "/repos/{owner}/{repo}/pulls/{number}/comments",
                get(review_comments).post(create_review_comment),
            )
            .route(
                "/repos/{owner}/{repo}/pulls/{number}/merge",
                put(merge_pull),
            )
            .route(
                "/repos/{owner}/{repo}/issues/{number}/comments",
                get(issue_comments).post(comment_issue),
            )
            .route("/repos/{owner}/{repo}/issues", get(list_issues).post(other))
            .route(
                "/repos/{owner}/{repo}/issues/{number}",
                get(get_issue).patch(patch_issue),
            )
            .route("/search/issues", get(search_issues))
            .route(
                "/repos/{owner}/{repo}/commits/{sha}/check-runs",
                get(check_runs),
            )
            .route("/repos/{owner}/{repo}/commits/{sha}/status", get(statuses))
            .route("/graphql", post(graphql))
            .route("/login/oauth/access_token", post(oauth))
            .route("/user", get(user))
            .route("/user/emails", get(user_emails))
            .route("/user/installations", get(user_installations))
            .fallback(other)
            .with_state(state.clone());
        Self {
            url: serve(router).await,
            state,
        }
    }

    /// An open issue, updated now: its URL.
    pub fn issue(
        &self,
        repo: &str,
        number: u64,
        title: &str,
        body: &str,
        labels: &[&str],
    ) -> String {
        let repo = repo.to_ascii_lowercase();
        let url = format!("https://github.com/{repo}/issues/{number}");
        let now = OffsetDateTime::now_utc()
            .format(&time::format_description::well_known::Rfc3339)
            .unwrap();
        let labels: Vec<Value> = labels.iter().map(|l| json!({ "name": l })).collect();
        self.state.lock().unwrap().issues.insert(
            (repo, number),
            json!({
                "number": number, "title": title, "body": body, "state": "open",
                "html_url": url, "labels": labels, "assignee": null, "milestone": null,
                "updated_at": now,
            }),
        );
        url
    }

    /// Change an issue, as someone on GitHub would: it's updated now.
    pub fn with_issue(&self, repo: &str, number: u64, f: impl FnOnce(&mut Value)) {
        let mut s = self.state.lock().unwrap();
        let issue = s
            .issues
            .get_mut(&(repo.to_ascii_lowercase(), number))
            .expect("a fake issue");
        f(issue);
        issue["updated_at"] = json!(
            OffsetDateTime::now_utc()
                .format(&time::format_description::well_known::Rfc3339)
                .unwrap()
        );
    }

    /// An installation on `account` covering `repos` (`owner/name`).
    pub fn install(&self, id: u64, account: &str, repos: &[&str]) {
        let mut s = self.state.lock().unwrap();
        s.installations.insert(
            id,
            json!({
                "id": id,
                "account": { "login": account, "id": id * 10, "type": "Organization" },
                "repository_selection": "selected",
                "permissions": { "contents": "write", "pull_requests": "write", "metadata": "read" },
                "suspended_at": null,
                "app_id": APP_ID,
                "target_type": "Organization",
                "created_at": OffsetDateTime::now_utc()
                    .format(&time::format_description::well_known::Rfc3339)
                    .unwrap(),
            }),
        );
        for r in repos {
            s.repos.insert(r.to_ascii_lowercase(), id);
        }
    }

    /// An open pull request on `repo` from `head` into `main`, by `author`,
    /// with one changed file, a commit, a review, comments and checks.
    pub fn pull(&self, repo: &str, number: u64, title: &str, head: &str, author: &str) -> String {
        let repo = repo.to_ascii_lowercase();
        let url = format!("https://github.com/{repo}/pull/{number}");
        let pull = fake_pull(&repo, number, title, head, author);
        self.state
            .lock()
            .unwrap()
            .pulls
            .insert((repo, number), pull);
        url
    }

    pub fn with_pull<T>(&self, repo: &str, number: u64, f: impl FnOnce(&mut FakePull) -> T) -> T {
        let mut s = self.state.lock().unwrap();
        f(s.pulls
            .get_mut(&(repo.to_ascii_lowercase(), number))
            .expect("a fake pull request"))
    }

    pub fn acted(&self) -> Vec<Acted> {
        self.state.lock().unwrap().acted.clone()
    }

    pub fn minted(&self) -> Vec<Minted> {
        self.state.lock().unwrap().minted.clone()
    }

    pub fn other(&self) -> Vec<Other> {
        self.state.lock().unwrap().other.clone()
    }

    pub fn revoked(&self) -> Vec<String> {
        self.state.lock().unwrap().revoked.clone()
    }
}

fn not_found() -> Response {
    (
        StatusCode::NOT_FOUND,
        Json(
            json!({ "message": "Not Found", "documentation_url": "https://docs.github.com/rest" }),
        ),
    )
        .into_response()
}

fn bearer(h: &HeaderMap) -> &str {
    h.get("authorization")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .unwrap_or("")
}

/// The app JWT checks out, or the 401 GitHub answers.
fn app_jwt(state: &Mutex<GithubState>, h: &HeaderMap) -> Result<(), Response> {
    if crate::github::verify_jwt(APP_PUBLIC_KEY, bearer(h)) {
        return Ok(());
    }
    state.lock().unwrap().bad_jwts += 1;
    Err((
        StatusCode::UNAUTHORIZED,
        Json(json!({ "message": "A JSON web token could not be decoded" })),
    )
        .into_response())
}

fn app_json() -> Value {
    json!({
        "id": APP_ID, "slug": APP_SLUG, "name": "Anastro test", "client_id": CLIENT_ID,
        "owner": { "login": "acme", "id": 9001, "type": "Organization" },
        "html_url": format!("https://github.com/apps/{APP_SLUG}"),
        "permissions": { "contents": "write", "pull_requests": "write", "metadata": "read" },
    })
}

async fn conversion(Path(code): Path<String>) -> Response {
    if code != "manifest-code" {
        return not_found();
    }
    let mut app = app_json();
    app["client_secret"] = json!(CLIENT_SECRET);
    app["webhook_secret"] = json!(WEBHOOK_SECRET);
    app["pem"] = json!(APP_KEY);
    (StatusCode::CREATED, Json(app)).into_response()
}

async fn app(State(s): State<Arc<Mutex<GithubState>>>, h: HeaderMap) -> Response {
    if let Err(r) = app_jwt(&s, &h) {
        return r;
    }
    Json(app_json()).into_response()
}

async fn installations(State(s): State<Arc<Mutex<GithubState>>>, h: HeaderMap) -> Response {
    if let Err(r) = app_jwt(&s, &h) {
        return r;
    }
    let list: Vec<Value> = s.lock().unwrap().installations.values().cloned().collect();
    Json(list).into_response()
}

async fn installation(
    State(s): State<Arc<Mutex<GithubState>>>,
    Path(id): Path<u64>,
    h: HeaderMap,
) -> Response {
    if let Err(r) = app_jwt(&s, &h) {
        return r;
    }
    match s.lock().unwrap().installations.get(&id) {
        Some(i) => Json(i.clone()).into_response(),
        None => not_found(),
    }
}

async fn repo_installation(
    State(s): State<Arc<Mutex<GithubState>>>,
    Path((owner, repo)): Path<(String, String)>,
    h: HeaderMap,
) -> Response {
    if let Err(r) = app_jwt(&s, &h) {
        return r;
    }
    let s = s.lock().unwrap();
    let key = format!("{owner}/{repo}").to_ascii_lowercase();
    match s.repos.get(&key).and_then(|id| s.installations.get(id)) {
        Some(i) => Json(i.clone()).into_response(),
        None => not_found(),
    }
}

async fn access_token(
    State(s): State<Arc<Mutex<GithubState>>>,
    Path(id): Path<u64>,
    h: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    if let Err(r) = app_jwt(&s, &h) {
        return r;
    }
    let mut s = s.lock().unwrap();
    let Some(inst) = s.installations.get(&id).cloned() else {
        return not_found();
    };
    let account = inst["account"]["login"]
        .as_str()
        .unwrap_or("")
        .to_ascii_lowercase();
    let repositories: Vec<String> = body["repositories"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|r| r.as_str().map(str::to_owned))
        .collect();
    if repositories
        .iter()
        .any(|r| s.repos.get(&format!("{account}/{r}")) != Some(&id))
    {
        return (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(json!({ "message": "There is at least one repository that does not exist or is not accessible to the parent installation." })),
        )
            .into_response();
    }
    let token = format!("ghs_fake{:04}", s.minted.len() + 1);
    s.minted.push(Minted {
        installation: id,
        token: token.clone(),
        repositories: repositories.clone(),
        permissions: body["permissions"].clone(),
    });
    let expires = OffsetDateTime::now_utc() + time::Duration::hours(1);
    (
        StatusCode::CREATED,
        Json(json!({
            "token": token,
            "expires_at": expires.format(&time::format_description::well_known::Rfc3339).unwrap(),
            "permissions": body["permissions"],
            "repository_selection": "selected",
        })),
    )
        .into_response()
}

async fn installation_repos(State(s): State<Arc<Mutex<GithubState>>>, h: HeaderMap) -> Response {
    let token = bearer(&h);
    let s = s.lock().unwrap();
    let Some(inst) = s
        .minted
        .iter()
        .find(|m| m.token == token && !s.revoked.contains(&m.token))
        .map(|m| m.installation)
    else {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "message": "Bad credentials" })),
        )
            .into_response();
    };
    let repositories: Vec<Value> = s
        .repos
        .iter()
        .filter(|(_, id)| **id == inst)
        .map(|(r, _)| json!({ "full_name": r, "private": true }))
        .collect();
    Json(json!({ "total_count": repositories.len(), "repositories": repositories })).into_response()
}

async fn revoke(State(s): State<Arc<Mutex<GithubState>>>, h: HeaderMap) -> Response {
    let token = bearer(&h).to_owned();
    let mut s = s.lock().unwrap();
    if !s.minted.iter().any(|m| m.token == token) || s.revoked.contains(&token) {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "message": "Bad credentials" })),
        )
            .into_response();
    }
    s.revoked.push(token);
    StatusCode::NO_CONTENT.into_response()
}

async fn bot(Path(login): Path<String>) -> Response {
    if login != format!("{APP_SLUG}[bot]") {
        return not_found();
    }
    Json(json!({ "login": login, "id": BOT_ID, "type": "Bot" })).into_response()
}

async fn oauth(Form(form): Form<BTreeMap<String, String>>) -> Response {
    let ok = form.get("client_id").map(String::as_str) == Some(CLIENT_ID)
        && form.get("client_secret").map(String::as_str) == Some(CLIENT_SECRET);
    if !ok {
        return Json(json!({ "error": "incorrect_client_credentials" })).into_response();
    }
    let valid = form.get("code").map(String::as_str) == Some("user-code")
        || form.get("refresh_token").map(String::as_str) == Some("ghr_refresh");
    if !valid {
        return Json(json!({ "error": "bad_verification_code", "error_description": "The code passed is incorrect or expired." })).into_response();
    }
    Json(json!({
        "access_token": "ghu_usertoken", "expires_in": 28800,
        "refresh_token": "ghr_refresh", "refresh_token_expires_in": 15897600,
        "scope": "", "token_type": "bearer",
    }))
    .into_response()
}

async fn user(State(s): State<Arc<Mutex<GithubState>>>, h: HeaderMap) -> Response {
    if bearer(&h) != "ghu_usertoken" {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "message": "Bad credentials" })),
        )
            .into_response();
    }
    let user = s.lock().unwrap().user.clone().unwrap_or_else(
        || json!({ "login": "alice-gh", "id": 583231, "name": "Alice Liddell", "type": "User" }),
    );
    Json(user).into_response()
}

async fn user_installations(State(s): State<Arc<Mutex<GithubState>>>, h: HeaderMap) -> Response {
    if bearer(&h) != "ghu_usertoken" {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "message": "Bad credentials" })),
        )
            .into_response();
    }
    let s = s.lock().unwrap();
    if s.user_installations_fail {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "message": "backend db-7 timed out" })),
        )
            .into_response();
    }
    let list: Vec<Value> = s
        .installations
        .iter()
        .filter(|(id, _)| {
            s.user_installations
                .as_ref()
                .is_none_or(|ids| ids.contains(id))
        })
        .map(|(_, i)| i.clone())
        .collect();
    Json(json!({ "total_count": list.len(), "installations": list })).into_response()
}

async fn user_emails(State(s): State<Arc<Mutex<GithubState>>>, h: HeaderMap) -> Response {
    if bearer(&h) != "ghu_usertoken" {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "message": "Bad credentials" })),
        )
            .into_response();
    }
    let s = s.lock().unwrap();
    if s.emails_refused {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({"message":"contents write required"})),
        )
            .into_response();
    }
    let emails = s.emails.clone().unwrap_or_else(|| {
        vec![
            json!({ "email": "alice@work.example", "verified": true, "primary": false, "visibility": null }),
            json!({ "email": "alice@example.com", "verified": true, "primary": true, "visibility": "public" }),
            json!({ "email": "alice@old.example", "verified": false, "primary": false, "visibility": null }),
            json!({ "email": "583231+alice-gh@users.noreply.github.com", "verified": true, "primary": false, "visibility": null }),
        ]
    });
    Json(emails).into_response()
}

async fn user_repo(
    State(s): State<Arc<Mutex<GithubState>>>,
    Path((owner, repo)): Path<(String, String)>,
    h: HeaderMap,
) -> Response {
    let key = format!("{owner}/{repo}").to_ascii_lowercase();
    if bearer(&h).starts_with("ghs_") {
        return match token_actor(&s.lock().unwrap(), &h, &key, false) {
            Ok(_) => Json(json!({
                "full_name": key, "allow_merge_commit": false,
                "allow_squash_merge": true, "allow_rebase_merge": true,
            }))
            .into_response(),
            Err(r) => r,
        };
    }
    if bearer(&h) != "ghu_usertoken" {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "message": "Bad credentials" })),
        )
            .into_response();
    }
    match s.lock().unwrap().user_access.get(&key) {
        Some((pull, push)) => Json(json!({
            "full_name": key, "private": true,
            "permissions": { "admin": false, "push": push, "pull": pull },
        }))
        .into_response(),
        None => not_found(),
    }
}

fn fake_pull(repo: &str, number: u64, title: &str, head: &str, author: &str) -> FakePull {
    let url = format!("https://github.com/{repo}/pull/{number}");
    let sha = format!("{number:040x}");
    let actor = |login: &str| json!({ "login": login, "avatar_url": null, "type": "User" });
    FakePull {
        pr: json!({
            "node_id": format!("PR_fake_{}_{number}", repo.replace('/', "_")),
            "number": number, "html_url": url, "title": title,
            "body": "Fixes the thing.\n\n- [x] tests", "state": "open", "draft": false, "merged": false,
            "user": actor(author),
            "head": { "ref": head, "sha": sha, "repo": { "full_name": repo } },
            "base": { "ref": "main", "sha": "0".repeat(40), "repo": { "full_name": repo } },
            "additions": 3, "deletions": 1, "changed_files": 1, "commits": 1,
            "comments": 1, "review_comments": 1,
            "mergeable": true, "mergeable_state": "clean", "merged_by": null,
            "created_at": "2026-01-02T03:04:05Z", "updated_at": "2026-01-02T04:04:05Z",
            "merged_at": null, "closed_at": null,
        }),
        files: vec![json!({
            "filename": "src/lib.rs", "status": "modified", "additions": 3, "deletions": 1,
            "patch": "@@ -1,2 +1,4 @@\n-fn a() {}\n+fn a() {\n+    b();\n+}\n fn b() {}",
        })],
        commits: vec![json!({
            "sha": sha, "html_url": format!("https://github.com/{repo}/commit/{sha}"),
            "commit": { "message": "Fix the thing\n\nLonger.", "author": { "name": author, "date": "2026-01-02T03:00:00Z" } },
            "author": actor(author),
        })],
        reviews: vec![json!({
            "id": 501, "user": actor("carol-gh"), "body": "Looks close.", "state": "COMMENTED",
            "submitted_at": "2026-01-02T05:00:00Z", "html_url": format!("{url}#pullrequestreview-501"),
            "commit_id": sha,
        })],
        review_comments: vec![json!({
            "id": 601, "user": actor("carol-gh"), "body": "Why call b here?",
            "created_at": "2026-01-02T05:00:00Z", "html_url": format!("{url}#discussion_r601"),
            "path": "src/lib.rs", "line": 3, "original_line": 3,
            "diff_hunk": "@@ -1,2 +1,4 @@\n-fn a() {}\n+fn a() {\n+    b();",
            "in_reply_to_id": null, "pull_request_review_id": 501,
        })],
        issue_comments: vec![json!({
            "id": 701, "user": actor("dave-gh"), "body": "Thanks!",
            "created_at": "2026-01-02T06:00:00Z", "html_url": format!("{url}#issuecomment-701"),
        })],
        check_runs: vec![json!({
            "name": "test", "status": "completed", "conclusion": "success",
            "html_url": "https://github.com/checks/1",
        })],
        statuses: vec![json!({
            "context": "lint", "state": "pending", "target_url": null, "description": "Running",
        })],
        viewed: BTreeMap::new(),
    }
}

type Gs = State<Arc<Mutex<GithubState>>>;

fn forbidden() -> Response {
    (
        StatusCode::FORBIDDEN,
        Json(json!({ "message": "Resource not accessible by integration" })),
    )
        .into_response()
}

fn unprocessable(message: &str) -> Response {
    (
        StatusCode::UNPROCESSABLE_ENTITY,
        Json(json!({ "message": message })),
    )
        .into_response()
}

/// Who a token is on `repo`, if it may read it (or, with `write`, change its
/// pull requests): an installation token minted for it, or the linked user's
/// token where they have access.
fn token_actor(
    s: &GithubState,
    h: &HeaderMap,
    repo: &str,
    write: bool,
) -> Result<String, Response> {
    token_actor_for(s, h, repo, write, "pull_requests")
}

/// As `token_actor`, writing what `permission` covers (`issues` for issues).
fn token_actor_for(
    s: &GithubState,
    h: &HeaderMap,
    repo: &str,
    write: bool,
    permission: &str,
) -> Result<String, Response> {
    let token = bearer(h);
    if token == "ghu_usertoken" {
        return match s.user_access.get(repo) {
            Some((_, true)) => Ok("alice-gh".into()),
            Some((true, false)) if !write => Ok("alice-gh".into()),
            Some(_) => Err(forbidden()),
            None => Err(not_found()),
        };
    }
    let Some(m) = s.minted.iter().find(|m| m.token == token) else {
        return Err((
            StatusCode::UNAUTHORIZED,
            Json(json!({ "message": "Bad credentials" })),
        )
            .into_response());
    };
    if s.revoked.contains(&m.token) {
        return Err(forbidden());
    }
    let name = repo.split('/').nth(1).unwrap_or("");
    if s.repos.get(repo) != Some(&m.installation) || !m.repositories.iter().any(|r| r == name) {
        return Err(not_found());
    }
    if write && m.permissions[permission] != "write" {
        return Err(forbidden());
    }
    Ok(format!("{APP_SLUG}[bot]"))
}

type PullPath = Path<(String, String, u64)>;

fn pull_key(owner: &str, repo: &str, number: u64) -> (String, u64) {
    (format!("{owner}/{repo}").to_ascii_lowercase(), number)
}

fn read_pull(
    s: &Gs,
    h: &HeaderMap,
    (owner, repo, number): (String, String, u64),
    f: impl FnOnce(&FakePull) -> Value,
) -> Response {
    let s = s.lock().unwrap();
    let key = pull_key(&owner, &repo, number);
    if let Err(r) = token_actor(&s, h, &key.0, false) {
        return r;
    }
    match s.pulls.get(&key) {
        Some(pull) => Json(f(pull)).into_response(),
        None => not_found(),
    }
}

/// Change a pull request, recorded as `action` by the token's actor.
fn act(
    s: &Gs,
    h: &HeaderMap,
    (owner, repo, number): (String, String, u64),
    action: &str,
    body: Value,
    f: impl FnOnce(&mut FakePull, &str) -> Result<Value, Response>,
) -> Response {
    let mut s = s.lock().unwrap();
    let key = pull_key(&owner, &repo, number);
    let by = match token_actor(&s, h, &key.0, true) {
        Ok(by) => by,
        Err(r) => return r,
    };
    let Some(pull) = s.pulls.get_mut(&key) else {
        return not_found();
    };
    match f(pull, &by) {
        Ok(out) => {
            s.acted.push(Acted {
                by,
                repo: key.0,
                number: key.1,
                action: action.into(),
                body,
            });
            Json(out).into_response()
        }
        Err(r) => r,
    }
}

async fn get_pull(State(s): Gs, Path(p): PullPath, h: HeaderMap) -> Response {
    read_pull(&State(s), &h, p, |pull| pull.pr.clone())
}

async fn pull_files(State(s): Gs, Path(p): PullPath, h: HeaderMap) -> Response {
    read_pull(&State(s), &h, p, |pull| json!(pull.files))
}

async fn pull_commits(State(s): Gs, Path(p): PullPath, h: HeaderMap) -> Response {
    read_pull(&State(s), &h, p, |pull| json!(pull.commits))
}

async fn pull_reviews(State(s): Gs, Path(p): PullPath, h: HeaderMap) -> Response {
    read_pull(&State(s), &h, p, |pull| json!(pull.reviews))
}

async fn review_comments(State(s): Gs, Path(p): PullPath, h: HeaderMap) -> Response {
    read_pull(&State(s), &h, p, |pull| json!(pull.review_comments))
}

async fn issue_comments(State(s): Gs, Path(p): PullPath, h: HeaderMap) -> Response {
    read_pull(&State(s), &h, p, |pull| json!(pull.issue_comments))
}

/// A repository's open pull requests, newest first.
async fn list_pulls(
    State(s): Gs,
    Path((owner, repo)): Path<(String, String)>,
    h: HeaderMap,
) -> Response {
    let s = s.lock().unwrap();
    let repo = format!("{owner}/{repo}").to_ascii_lowercase();
    if let Err(r) = token_actor(&s, &h, &repo, false) {
        return r;
    }
    let mut open: Vec<&Value> = s
        .pulls
        .iter()
        .filter(|((r, _), p)| *r == repo && p.pr["state"] == "open")
        .map(|(_, p)| &p.pr)
        .collect();
    open.sort_by_key(|p| std::cmp::Reverse(p["number"].as_u64()));
    Json(json!(open)).into_response()
}

/// Review comments across a repository's pull requests, each with its pull request's URL.
async fn repo_review_comments(
    State(s): Gs,
    Path((owner, repo)): Path<(String, String)>,
    Query(q): Query<std::collections::HashMap<String, String>>,
    h: HeaderMap,
) -> Response {
    let s = s.lock().unwrap();
    let repo = format!("{owner}/{repo}").to_ascii_lowercase();
    if let Err(r) = token_actor(&s, &h, &repo, false) {
        return r;
    }
    let since = q.get("since").cloned().unwrap_or_default();
    let page: usize = q.get("page").and_then(|p| p.parse().ok()).unwrap_or(1);
    if page > 1 {
        return Json(json!([])).into_response();
    }
    let mut out = Vec::new();
    for ((r, n), p) in &s.pulls {
        if *r != repo {
            continue;
        }
        for c in &p.review_comments {
            if c["created_at"].as_str().unwrap_or("") >= since.as_str() {
                let mut c = c.clone();
                c["pull_request_url"] =
                    json!(format!("https://api.github.com/repos/{r}/pulls/{n}"));
                out.push(c);
            }
        }
    }
    out.sort_by_key(|c| c["created_at"].as_str().unwrap_or("").to_owned());
    Json(json!(out)).into_response()
}

/// A repository's issues; a repository the fake holds none of is anyone's
/// request, recorded as `other`.
async fn list_issues(
    State(s): Gs,
    Path((owner, repo)): Path<(String, String)>,
    Query(q): Query<std::collections::HashMap<String, String>>,
    method: axum::http::Method,
    uri: axum::http::Uri,
    h: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    let repo = format!("{owner}/{repo}").to_ascii_lowercase();
    if !s.lock().unwrap().issues.keys().any(|(r, _)| *r == repo) {
        return other(State(s), method, uri, h, body).await;
    }
    let s = s.lock().unwrap();
    if let Err(r) = token_actor(&s, &h, &repo, false) {
        return r;
    }
    let labels: Vec<&str> = q
        .get("labels")
        .map(|l| l.split(',').filter(|l| !l.is_empty()).collect())
        .unwrap_or_default();
    let since = q.get("since").cloned().unwrap_or_default();
    let mut found: Vec<&Value> = s
        .issues
        .iter()
        .filter(|((r, _), _)| *r == repo)
        .map(|(_, i)| i)
        .filter(|i| {
            labels.iter().all(|l| {
                i["labels"]
                    .as_array()
                    .is_some_and(|ls| ls.iter().any(|x| x["name"] == *l))
            })
        })
        .filter(|i| i["updated_at"].as_str().unwrap_or("") >= since.as_str())
        .collect();
    found.sort_by_key(|i| i["updated_at"].as_str().unwrap_or("").to_owned());
    let per: usize = q.get("per_page").and_then(|p| p.parse().ok()).unwrap_or(30);
    let page: usize = q.get("page").and_then(|p| p.parse().ok()).unwrap_or(1);
    let out: Vec<&Value> = found.into_iter().skip((page - 1) * per).take(per).collect();
    Json(json!(out)).into_response()
}

async fn get_issue(
    State(s): Gs,
    Path((owner, repo, number)): PullPath,
    method: axum::http::Method,
    uri: axum::http::Uri,
    h: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    let key = pull_key(&owner, &repo, number);
    if !s.lock().unwrap().issues.contains_key(&key) {
        return other(State(s), method, uri, h, body).await;
    }
    let s = s.lock().unwrap();
    if let Err(r) = token_actor(&s, &h, &key.0, false) {
        return r;
    }
    match s.issues.get(&key) {
        Some(i) => Json(i.clone()).into_response(),
        None => not_found(),
    }
}

async fn patch_issue(
    State(s): Gs,
    Path((owner, repo, number)): PullPath,
    method: axum::http::Method,
    uri: axum::http::Uri,
    h: HeaderMap,
    raw: axum::body::Bytes,
) -> Response {
    let key = pull_key(&owner, &repo, number);
    if !s.lock().unwrap().issues.contains_key(&key) {
        return other(State(s), method, uri, h, raw).await;
    }
    let body: Value = serde_json::from_slice(&raw).unwrap_or_default();
    let mut s = s.lock().unwrap();
    let by = match token_actor_for(&s, &h, &key.0, true, "issues") {
        Ok(by) => by,
        Err(r) => return r,
    };
    let Some(issue) = s.issues.get_mut(&key) else {
        return not_found();
    };
    if let Some(state) = body["state"].as_str() {
        issue["state"] = json!(state);
    }
    let out = issue.clone();
    s.acted.push(Acted {
        by,
        repo: key.0,
        number,
        action: "issue_state".into(),
        body,
    });
    Json(out).into_response()
}

async fn comment_issue(
    State(s): Gs,
    Path((owner, repo, number)): PullPath,
    method: axum::http::Method,
    uri: axum::http::Uri,
    h: HeaderMap,
    raw: axum::body::Bytes,
) -> Response {
    let key = pull_key(&owner, &repo, number);
    if !s.lock().unwrap().issues.contains_key(&key) {
        return other(State(s), method, uri, h, raw).await;
    }
    let body: Value = serde_json::from_slice(&raw).unwrap_or_default();
    let mut s = s.lock().unwrap();
    let by = match token_actor_for(&s, &h, &key.0, true, "issues") {
        Ok(by) => by,
        Err(r) => return r,
    };
    let text = body["body"].as_str().unwrap_or("").to_owned();
    s.issue_comments_made.push((key.0, number, by, text));
    let id = s.issue_comments_made.len() as u64 + 9000;
    (StatusCode::CREATED, Json(json!({ "id": id }))).into_response()
}

async fn search_issues(
    State(s): Gs,
    Query(q): Query<std::collections::HashMap<String, String>>,
    h: HeaderMap,
) -> Response {
    let s = s.lock().unwrap();
    let query = q.get("q").cloned().unwrap_or_default();
    let repo = query
        .split_whitespace()
        .find_map(|w| w.strip_prefix("repo:"))
        .unwrap_or("")
        .to_ascii_lowercase();
    if let Err(r) = token_actor(&s, &h, &repo, false) {
        return r;
    }
    let words: Vec<String> = query
        .split_whitespace()
        .filter(|w| !w.contains(':'))
        .map(str::to_ascii_lowercase)
        .collect();
    let items: Vec<&Value> = s
        .issues
        .iter()
        .filter(|((r, _), i)| *r == repo && i["state"] == "open")
        .map(|(_, i)| i)
        .filter(|i| {
            let title = i["title"].as_str().unwrap_or("").to_ascii_lowercase();
            words.iter().all(|w| title.contains(w.as_str()))
        })
        .collect();
    Json(json!({ "items": items })).into_response()
}

/// What the pull request whose head is `sha` reports for it.
fn by_sha(
    s: &Gs,
    h: &HeaderMap,
    (owner, repo, sha): (String, String, String),
    f: impl FnOnce(&FakePull) -> Value,
) -> Response {
    let s = s.lock().unwrap();
    let repo = format!("{owner}/{repo}").to_ascii_lowercase();
    if let Err(r) = token_actor(&s, h, &repo, false) {
        return r;
    }
    match s
        .pulls
        .iter()
        .find(|((r, _), p)| *r == repo && p.pr["head"]["sha"] == sha.as_str())
    {
        Some((_, pull)) => Json(f(pull)).into_response(),
        None => not_found(),
    }
}

async fn check_runs(
    State(s): Gs,
    Path(p): Path<(String, String, String)>,
    h: HeaderMap,
) -> Response {
    by_sha(
        &State(s),
        &h,
        p,
        |pull| json!({ "total_count": pull.check_runs.len(), "check_runs": pull.check_runs }),
    )
}

async fn statuses(State(s): Gs, Path(p): Path<(String, String, String)>, h: HeaderMap) -> Response {
    by_sha(
        &State(s),
        &h,
        p,
        |pull| json!({ "state": "pending", "statuses": pull.statuses }),
    )
}

async fn create_review_comment(
    State(s): Gs,
    Path(p): PullPath,
    h: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    act(
        &State(s),
        &h,
        p,
        "inline_comment",
        body.clone(),
        |pull, by| {
            let mut comment = json!({"id":1000+pull.review_comments.len(),"body":body["body"],"user":{"login":by,"type":"User"},"created_at":"2026-01-04T00:00:00Z","path":body["path"],"line":body["line"],"side":body["side"],"in_reply_to_id":body["in_reply_to"]});
            if let Some(reply) = body["in_reply_to"].as_u64() {
                let Some(parent) = pull.review_comments.iter().find(|c| c["id"] == reply) else {
                    return Err(unprocessable("comment is not on this PR"));
                };
                comment["path"] = parent["path"].clone();
                comment["line"] = parent["line"].clone();
            } else if body["commit_id"] != pull.pr["head"]["sha"]
                || body["line"].as_u64().unwrap_or(0) == 0
                || !pull.files.iter().any(|f| f["filename"] == body["path"])
            {
                return Err(unprocessable("invalid line comment"));
            }
            pull.review_comments.push(comment.clone());
            Ok(comment)
        },
    )
}

async fn submit_review(
    State(s): Gs,
    Path(p): PullPath,
    h: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    let event = body["event"].as_str().unwrap_or("").to_owned();
    let text = body["body"].as_str().unwrap_or("").to_owned();
    act(&State(s), &h, p, "review", body, |pull, by| {
        let state = match event.as_str() {
            "APPROVE" => "APPROVED",
            "REQUEST_CHANGES" => "CHANGES_REQUESTED",
            "COMMENT" if !text.is_empty() => "COMMENTED",
            _ => return Err(unprocessable("Unprocessable Entity")),
        };
        if pull.pr["user"]["login"] == by && state != "COMMENTED" {
            return Err(unprocessable(
                "Review Can not approve your own pull request",
            ));
        }
        let review = json!({
            "id": 900 + pull.reviews.len(), "user": { "login": by, "type": "User" },
            "body": text, "state": state, "submitted_at": "2026-01-03T00:00:00Z",
            "html_url": null, "commit_id": pull.pr["head"]["sha"],
        });
        pull.reviews.push(review.clone());
        Ok(review)
    })
}

async fn merge_pull(
    State(s): Gs,
    Path(p): PullPath,
    h: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    {
        let state = s.lock().unwrap();
        if bearer(&h) != "ghu_usertoken"
            && !state
                .minted
                .iter()
                .any(|m| m.token == bearer(&h) && m.permissions["contents"] == "write")
        {
            return forbidden();
        }
    }
    act(&State(s), &h, p, "merge", body.clone(), |pull, by| {
        if pull.pr["state"] != "open" || pull.pr["draft"] == true {
            return Err((
                StatusCode::METHOD_NOT_ALLOWED,
                Json(json!({ "message": "Pull Request is not mergeable" })),
            )
                .into_response());
        }
        if body["sha"] != pull.pr["head"]["sha"] {
            return Err((
                StatusCode::CONFLICT,
                Json(json!({ "message": "Head branch was modified. Review and try the merge again." })),
            )
                .into_response());
        }
        pull.pr["state"] = json!("closed");
        pull.pr["merged"] = json!(true);
        pull.pr["merged_by"] = json!({ "login": by, "type": "User" });
        pull.pr["merged_at"] = json!("2026-01-03T00:00:00Z");
        pull.pr["closed_at"] = json!("2026-01-03T00:00:00Z");
        Ok(json!({ "merged": true, "message": "Pull Request successfully merged" }))
    })
}

async fn patch_pull(
    State(s): Gs,
    Path(p): PullPath,
    h: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    let action = if body["state"] == "open" {
        "reopen"
    } else {
        "close"
    };
    act(&State(s), &h, p, action, body.clone(), |pull, _| {
        if pull.pr["merged"] == true {
            return Err(unprocessable(
                "Cannot change the state of a merged pull request",
            ));
        }
        if let Some(base) = body["base"].as_str() {
            pull.pr["base"]["ref"] = json!(base);
        }
        if let Some(state) = body["state"].as_str() {
            pull.pr["state"] = json!(state);
        }
        Ok(pull.pr.clone())
    })
}

async fn create_pull(
    State(s): Gs,
    Path((owner, repo)): Path<(String, String)>,
    h: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    let key = format!("{owner}/{repo}").to_ascii_lowercase();
    let mut st = s.lock().unwrap();
    let by = match token_actor(&st, &h, &key, true) {
        Ok(by) => by,
        Err(r) => return r,
    };
    let number = st
        .pulls
        .keys()
        .filter(|(r, _)| *r == key)
        .map(|(_, n)| *n)
        .max()
        .unwrap_or(0)
        + 1;
    let mut pull = fake_pull(
        &key,
        number,
        body["title"].as_str().unwrap_or(""),
        body["head"].as_str().unwrap_or(""),
        &by,
    );
    pull.pr["draft"] = json!(body["draft"] == true);
    pull.pr["body"] = body["body"].clone();
    pull.pr["base"]["ref"] = body["base"].clone();
    let pr = pull.pr.clone();
    st.pulls.insert((key.clone(), number), pull);
    st.acted.push(Acted {
        by,
        repo: key,
        number,
        action: "create".into(),
        body,
    });
    (StatusCode::CREATED, Json(pr)).into_response()
}

async fn other(
    State(s): Gs,
    method: axum::http::Method,
    uri: axum::http::Uri,
    h: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    s.lock().unwrap().other.push(Other {
        method: method.to_string(),
        path: uri.to_string(),
        authorization: h
            .get("authorization")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_owned(),
        body: serde_json::from_slice(&body).unwrap_or(Value::Null),
    });
    Json(json!({ "ok": true })).into_response()
}

fn graphql_error(message: &str) -> Response {
    Json(json!({ "data": null, "errors": [{ "message": message }] })).into_response()
}

/// The few GraphQL requests Anastro makes, told apart by what they ask for.
async fn graphql(State(s): Gs, h: HeaderMap, Json(body): Json<Value>) -> Response {
    let query = body["query"].as_str().unwrap_or("");
    let vars = &body["variables"];
    let user = bearer(&h) == "ghu_usertoken";
    let mut st = s.lock().unwrap();
    let node = st
        .pulls
        .iter()
        .find(|(_, p)| p.pr["node_id"] == vars["id"])
        .map(|(k, _)| k.clone());
    if query.contains("createCommitOnBranch") {
        let input = &vars["input"];
        let repo = input["branch"]["repositoryNameWithOwner"]
            .as_str()
            .unwrap_or("")
            .to_owned();
        if let Err(error) = token_actor(&st, &h, &repo, false) {
            return error;
        }
        if !user
            && !st
                .minted
                .iter()
                .any(|m| m.token == bearer(&h) && m.permissions["contents"] == "write")
        {
            return (
                StatusCode::FORBIDDEN,
                Json(json!({"message":"contents write required"})),
            )
                .into_response();
        }
        let branch = input["branch"]["branchName"]
            .as_str()
            .unwrap_or("")
            .to_owned();
        if st
            .git_heads
            .get(&(repo.clone(), branch.clone()))
            .map(String::as_str)
            != input["expectedHeadOid"].as_str()
        {
            return graphql_error("expected head does not match");
        }
        st.git_commits.push(input.clone());
        let sha = format!("{:040x}", st.git_commits.len());
        st.git_heads.insert((repo, branch), sha.clone());
        return Json(json!({"data":{"createCommitOnBranch":{"commit":{"oid":sha,"url":"https://github.com/acme/api/commit/signed","signature":{"isValid":true}}}}})).into_response();
    }
    if query.contains("markPullRequestReadyForReview") {
        let Some(key) = node else {
            return graphql_error("Could not resolve to a node");
        };
        let by = match token_actor(&st, &h, &key.0, true) {
            Ok(by) => by,
            Err(r) => return r,
        };
        st.pulls.get_mut(&key).unwrap().pr["draft"] = json!(false);
        st.acted.push(Acted {
            by,
            repo: key.0,
            number: key.1,
            action: "ready".into(),
            body: vars.clone(),
        });
        return Json(json!({ "data": { "markPullRequestReadyForReview": { "pullRequest": { "isDraft": false } } } }))
            .into_response();
    }
    if query.contains("FileAsViewed") {
        if !user {
            return graphql_error("Resource not accessible by integration");
        }
        let Some(key) = node else {
            return graphql_error("Could not resolve to a node");
        };
        let path = vars["path"].as_str().unwrap_or("").to_owned();
        let viewed = &mut st.pulls.get_mut(&key).unwrap().viewed;
        if query.contains("unmarkFileAsViewed") {
            viewed.remove(&path);
        } else {
            viewed.insert(path, "VIEWED".into());
        }
        return Json(json!({ "data": { "file": { "clientMutationId": null } } })).into_response();
    }
    if query.contains("viewerViewedState") {
        if !user {
            return graphql_error("Resource not accessible by integration");
        }
        let key = pull_key(
            vars["owner"].as_str().unwrap_or(""),
            vars["repo"].as_str().unwrap_or(""),
            vars["number"].as_u64().unwrap_or(0),
        );
        let Some(pull) = st.pulls.get(&key) else {
            return graphql_error("Could not resolve to a PullRequest");
        };
        let nodes: Vec<Value> = pull
            .files
            .iter()
            .map(|f| {
                let path = f["filename"].as_str().unwrap_or("");
                let state = pull.viewed.get(path).map_or("UNVIEWED", String::as_str);
                json!({ "path": path, "viewerViewedState": state })
            })
            .collect();
        return Json(
            json!({ "data": { "repository": { "pullRequest": { "files": {
            "nodes": nodes, "pageInfo": { "hasNextPage": false, "endCursor": null },
        } } } } }),
        )
        .into_response();
    }
    graphql_error("the fake doesn't know this query")
}

/// A 1Password Connect server with the recorded vault and items.
#[derive(Debug, Default)]
pub struct ConnectState {
    pub vaults: Vec<Value>,
    /// Item JSON by vault ID.
    pub items: BTreeMap<String, Vec<Value>>,
    /// Item reads, the way 1Password meters them.
    pub reads: u32,
    pub writes: u32,
    pub rate_limited: bool,
}

pub const CONNECT_TOKEN: &str = "eyJhbGciOiJFUzI1NiJ9.connect-test-token";

#[derive(Clone)]
pub struct FakeConnect {
    pub url: String,
    pub state: Arc<Mutex<ConnectState>>,
}

impl FakeConnect {
    pub async fn start() -> Self {
        let fixture = |s: &str| -> Value { serde_json::from_str(s).unwrap() };
        let vaults = fixture(include_str!("../tests/fixtures/op/vault-list.json"));
        let vault = vaults[0]["id"].as_str().unwrap().to_owned();
        let items = vec![
            fixture(include_str!("../tests/fixtures/op/item-get-stripe.json")),
            fixture(include_str!("../tests/fixtures/op/item-get-env.json")),
        ];
        let state = Arc::new(Mutex::new(ConnectState {
            vaults: vaults.as_array().unwrap().clone(),
            items: [(vault, items)].into(),
            ..Default::default()
        }));
        let router = Router::new()
            .route("/v1/vaults", get(c_vaults))
            .route("/v1/vaults/{vault}/items", get(c_items).post(c_create))
            .route(
                "/v1/vaults/{vault}/items/{item}",
                get(c_item).put(c_replace),
            )
            .with_state(state.clone());
        Self {
            url: serve(router).await,
            state,
        }
    }
}

type Cs = State<Arc<Mutex<ConnectState>>>;

fn connect_auth(s: &ConnectState, h: &HeaderMap) -> Result<(), Response> {
    if bearer(h) != CONNECT_TOKEN {
        return Err((
            StatusCode::UNAUTHORIZED,
            Json(json!({ "status": 401, "message": "Invalid token signature" })),
        )
            .into_response());
    }
    if s.rate_limited {
        return Err((
            StatusCode::TOO_MANY_REQUESTS,
            [("retry-after", "30")],
            Json(json!({ "status": 429, "message": "Too many requests" })),
        )
            .into_response());
    }
    Ok(())
}

async fn c_vaults(State(s): Cs, h: HeaderMap) -> Response {
    let s = s.lock().unwrap();
    if let Err(r) = connect_auth(&s, &h) {
        return r;
    }
    Json(s.vaults.clone()).into_response()
}

async fn c_items(State(s): Cs, Path(vault): Path<String>, h: HeaderMap) -> Response {
    let s = s.lock().unwrap();
    if let Err(r) = connect_auth(&s, &h) {
        return r;
    }
    let list: Vec<Value> = s
        .items
        .get(&vault)
        .into_iter()
        .flatten()
        .map(|i| {
            let mut i = i.clone();
            i.as_object_mut().unwrap().remove("fields");
            i
        })
        .collect();
    Json(list).into_response()
}

async fn c_item(
    State(s): Cs,
    Path((vault, item)): Path<(String, String)>,
    h: HeaderMap,
) -> Response {
    let mut s = s.lock().unwrap();
    if let Err(r) = connect_auth(&s, &h) {
        return r;
    }
    s.reads += 1;
    match s
        .items
        .get(&vault)
        .and_then(|l| l.iter().find(|i| i["id"] == item.as_str()))
    {
        Some(i) => Json(i.clone()).into_response(),
        None => (
            StatusCode::NOT_FOUND,
            Json(json!({ "status": 404, "message": "item not found" })),
        )
            .into_response(),
    }
}

async fn c_create(
    State(s): Cs,
    Path(vault): Path<String>,
    h: HeaderMap,
    Json(mut item): Json<Value>,
) -> Response {
    let mut s = s.lock().unwrap();
    if let Err(r) = connect_auth(&s, &h) {
        return r;
    }
    s.writes += 1;
    item["id"] = json!(format!("created{:04}", s.writes));
    s.items.entry(vault).or_default().push(item.clone());
    Json(item).into_response()
}

async fn c_replace(
    State(s): Cs,
    Path((vault, id)): Path<(String, String)>,
    h: HeaderMap,
    Json(item): Json<Value>,
) -> Response {
    let mut s = s.lock().unwrap();
    if let Err(r) = connect_auth(&s, &h) {
        return r;
    }
    s.writes += 1;
    let Some(slot) = s
        .items
        .get_mut(&vault)
        .and_then(|l| l.iter_mut().find(|i| i["id"] == id.as_str()))
    else {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({ "status": 404, "message": "item not found" })),
        )
            .into_response();
    };
    *slot = item.clone();
    Json(item).into_response()
}

/// `anastro-op-sdk`, 1Password's SDK as `opd` reaches it, with the recorded
/// vaults and items: its protocol on a Unix socket, answering in its shapes.
#[derive(Debug, Default)]
pub struct SdkState {
    pub vaults: Vec<Value>,
    /// Item JSON by vault ID, as Connect records them.
    pub items: BTreeMap<String, Vec<Value>>,
    /// Each request's operation and body, without its token.
    pub requests: Vec<(String, Value)>,
    pub rate_limited: bool,
}

pub const SDK_TOKEN: &str = "ops_eyJzaWduSW5BZGRyZXNzIjoibXkuMXBhc3N3b3JkLmNvbSJ9";

#[derive(Clone)]
pub struct FakeOpSdk {
    pub state: Arc<Mutex<SdkState>>,
}

impl FakeOpSdk {
    /// Serve at `socket`.
    pub async fn start(socket: &std::path::Path) -> Self {
        let fixture = |s: &str| -> Value { serde_json::from_str(s).unwrap() };
        let vaults = fixture(include_str!("../tests/fixtures/op/vault-list.json"));
        let vault = vaults[0]["id"].as_str().unwrap().to_owned();
        let items = vec![
            fixture(include_str!("../tests/fixtures/op/item-get-stripe.json")),
            fixture(include_str!("../tests/fixtures/op/item-get-env.json")),
        ];
        let state = Arc::new(Mutex::new(SdkState {
            vaults: vaults.as_array().unwrap().clone(),
            items: [(vault, items)].into(),
            ..Default::default()
        }));
        let router = Router::new()
            .route("/v1/{op}", post(sdk_op))
            .with_state(state.clone());
        let listener = tokio::net::UnixListener::bind(socket).unwrap();
        tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        Self { state }
    }
}

fn sdk_error(status: StatusCode, body: Value) -> Response {
    (status, Json(body)).into_response()
}

/// An item in the helper's shape: each field's section by its label.
fn sdk_item(item: &Value) -> Value {
    let labels: BTreeMap<&str, &str> = item["sections"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|s| Some((s["id"].as_str()?, s["label"].as_str()?)))
        .collect();
    let fields: Vec<Value> = item["fields"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|f| f["value"].is_string())
        .map(|f| {
            let mut out = json!({ "id": f["id"], "label": f["label"], "value": f["value"] });
            if let Some(label) = f["section"]["id"].as_str().and_then(|s| labels.get(s)) {
                out["section"] = json!({ "id": f["section"]["id"], "label": label });
            }
            out
        })
        .collect();
    json!({ "id": item["id"], "title": item["title"], "category": item["category"], "fields": fields })
}

fn sdk_find<'a>(s: &'a SdkState, vault: &str, item: &str) -> Option<&'a Value> {
    let vault = s
        .vaults
        .iter()
        .find(|v| v["id"] == vault || v["name"] == vault)?;
    let items = s.items.get(vault["id"].as_str()?)?;
    items
        .iter()
        .find(|i| i["id"] == item)
        .or_else(|| items.iter().find(|i| i["title"] == item))
}

async fn sdk_op(
    State(s): State<Arc<Mutex<SdkState>>>,
    Path(op): Path<String>,
    Json(mut body): Json<Value>,
) -> Response {
    let mut s = s.lock().unwrap();
    let token = body
        .as_object_mut()
        .and_then(|b| b.remove("token"))
        .unwrap_or_default();
    s.requests.push((op.clone(), body.clone()));
    if token != SDK_TOKEN {
        return sdk_error(
            StatusCode::FORBIDDEN,
            json!({ "code": "auth", "detail": "invalid service account token, please make sure you provide a valid service account token as parameter" }),
        );
    }
    if s.rate_limited {
        return sdk_error(
            StatusCode::TOO_MANY_REQUESTS,
            json!({ "code": "rate_limited", "retry_after": 60 }),
        );
    }
    let vault_id = body["vault"]["id"].as_str().unwrap_or("").to_owned();
    match op.as_str() {
        "vaults" => Json(
            s.vaults
                .iter()
                .map(|v| json!({ "id": v["id"], "name": v["name"] }))
                .collect::<Vec<_>>(),
        )
        .into_response(),
        "items" => Json(
            s.items
                .get(&vault_id)
                .into_iter()
                .flatten()
                .map(|i| json!({ "id": i["id"], "title": i["title"], "category": i["category"], "tags": i["tags"].as_array().cloned().unwrap_or_default() }))
                .collect::<Vec<_>>(),
        )
        .into_response(),
        "item" => match sdk_find(&s, &vault_id, body["item"].as_str().unwrap_or("")) {
            Some(i) => Json(sdk_item(i)).into_response(),
            None => sdk_error(
                StatusCode::NOT_FOUND,
                json!({ "code": "not_found", "detail": format!("no item {} in vault {}", body["item"], body["vault"]["name"]) }),
            ),
        },
        "resolve" => {
            let mut values = BTreeMap::new();
            let mut errors = BTreeMap::new();
            for r in body["references"].as_array().into_iter().flatten() {
                let text = r.as_str().unwrap_or("");
                let parts: Vec<&str> = text.trim_start_matches("op://").split('/').collect();
                let (section, field) = match parts[..] {
                    [_, _, f] => (None, f),
                    [_, _, sec, f] => (Some(sec), f),
                    _ => (None, ""),
                };
                let value = sdk_find(&s, parts[0], parts.get(1).copied().unwrap_or(""))
                    .map(sdk_item)
                    .and_then(|i| {
                        i["fields"].as_array()?.iter().find_map(|f| {
                            let named = f["id"] == field || f["label"] == field;
                            let placed = section.is_none_or(|sec| f["section"]["label"] == sec);
                            (named && placed).then(|| f["value"].as_str().map(str::to_owned))?
                        })
                    });
                match value {
                    Some(v) => values.insert(text.to_owned(), v),
                    None => errors.insert(text.to_owned(), "parsing: no field matched".to_owned()),
                };
            }
            Json(json!({ "values": values, "errors": errors })).into_response()
        }
        "save" => {
            let id = body["replace"]
                .as_str()
                .map(str::to_owned)
                .unwrap_or_else(|| format!("created{:04}", s.requests.len()));
            Json(json!({
                "id": id,
                "title": body["title"],
                "category": "API_CREDENTIAL",
                "fields": [{ "id": "credential", "label": "credential", "value": body["value"] }],
            }))
            .into_response()
        }
        _ => sdk_error(
            StatusCode::NOT_FOUND,
            json!({ "code": "not_found", "detail": format!("no operation {op:?}") }),
        ),
    }
}
