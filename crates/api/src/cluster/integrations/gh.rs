//! GitHub's API for a machine's `gh` (§19.3). The machine never holds the
//! token: `gh` there talks to the host agent's gateway, which sends its
//! requests here, and `apid` adds an installation token for one of the
//! project's repositories, kept in its own memory, so the token can't be
//! copied out and used from anywhere else. Reads pass; changes are limited to
//! what an agent does with issues and pull requests, never merging, approving
//! or closing a pull request, which stay with people (§19.1).

use std::collections::HashMap;
use std::sync::Mutex;

use anastro_db::integrations::{self as store, MachineContext};
use anastro_iroh_transport::Peer;
use axum::{
    Extension,
    body::Bytes,
    extract::{Path, RawQuery, State},
    http::{HeaderMap, HeaderName, Method, StatusCode},
    response::{IntoResponse, Response},
};
use graphql_parser::query::{Definition, OperationDefinition, Selection, Value as Gql};
use serde_json::{Value, json};
use time::OffsetDateTime;
use uuid::Uuid;

use super::{github, integrations};
use crate::{ApiError, AppState};

pub use anastro_agent_proto::secrets::GITHUB_REPO_HEADER as REPO_HEADER;

/// Tokens by machine, acting-as user, repository and write, until five
/// minutes before they expire.
pub type TokenCache = Mutex<HashMap<(Uuid, Uuid, String, bool), (String, OffsetDateTime)>>;

/// Mutations an agent may ask for, at the top of a GraphQL mutation.
const MUTATIONS: &[&str] = &[
    "addAssigneesToAssignable",
    "addComment",
    "addLabelsToLabelable",
    "addPullRequestReview",
    "addPullRequestReviewComment",
    "addPullRequestReviewThread",
    "addPullRequestReviewThreadReply",
    "addReaction",
    "closeIssue",
    "convertPullRequestToDraft",
    "createIssue",
    "createPullRequest",
    "markPullRequestReadyForReview",
    "removeAssigneesFromAssignable",
    "removeLabelsFromLabelable",
    "removeReaction",
    "reopenIssue",
    "requestReviews",
    "resolveReviewThread",
    "submitPullRequestReview",
    "unresolveReviewThread",
    "updateIssue",
    "updateIssueComment",
    "updatePullRequest",
    "updatePullRequestReviewComment",
];

/// Request headers GitHub reads, passed on as `gh` sent them.
const REQUEST_HEADERS: &[&str] = &[
    "accept",
    "content-type",
    "graphql-features",
    "if-modified-since",
    "if-none-match",
    "user-agent",
    "x-github-api-version",
];

/// Response headers `gh` reads: pagination, caching, rate limits, redirects.
fn passed_back(name: &HeaderName) -> bool {
    let n = name.as_str();
    matches!(
        n,
        "content-type" | "etag" | "last-modified" | "link" | "location" | "retry-after"
    ) || n.starts_with("x-ratelimit-")
        || n.starts_with("x-github-")
        || n == "x-oauth-scopes"
        || n == "x-accepted-oauth-scopes"
}

/// An error as GitHub shapes them, which `gh` prints.
fn refuse(status: StatusCode, message: impl Into<String>) -> Response {
    (status, axum::Json(json!({ "message": message.into() }))).into_response()
}

fn from_api(e: ApiError) -> Response {
    let message = e.detail.unwrap_or_else(|| e.status.to_string());
    refuse(e.status, message)
}

pub(super) async fn proxy(
    State(state): State<AppState>,
    peer: Option<Extension<Peer>>,
    Path((id, path)): Path<(Uuid, String)>,
    RawQuery(query): RawQuery,
    method: Method,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    match serve(state, peer, id, path, query, method, headers, body).await {
        Ok(r) => r,
        Err(e) => from_api(e),
    }
}

#[allow(clippy::too_many_arguments)]
async fn serve(
    state: AppState,
    peer: Option<Extension<Peer>>,
    id: Uuid,
    path: String,
    query: Option<String>,
    method: Method,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, ApiError> {
    let m = super::placed(&state, peer, id).await?;
    let (i, db) = integrations(&state)?;
    // URLs resolve dot segments, `%2e` among them, so a path could name one
    // repository and reach another.
    if path
        .split('/')
        .any(|s| s.is_empty() || s == "." || s == "..")
        || path.to_ascii_lowercase().contains("%2e")
    {
        return Ok(refuse(StatusCode::BAD_REQUEST, "not a GitHub API path"));
    }
    let named = headers.get(REPO_HEADER).and_then(|v| v.to_str().ok());
    let Some(repo) = repository(&path, named) else {
        return Ok(refuse(
            StatusCode::BAD_REQUEST,
            "say which of the project's repositories: run gh inside a clone of one, or pass --repo owner/name",
        ));
    };
    let change = match allowed(&method, &path, &body) {
        Ok(change) => change,
        Err(why) => {
            tracing::info!(machine = %m.id, repo, %method, path, why, "refused a GitHub API request");
            return Ok(refuse(StatusCode::FORBIDDEN, why));
        }
    };
    let token = token(i, db, &m, &repo).await?;
    let api = &i.github()?.api;
    let mut url = format!("{}/{path}", api.api_url.trim_end_matches('/'));
    if let Some(q) = &query {
        url = format!("{url}?{q}");
    }
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(std::time::Duration::from_secs(60))
        .build()
        .map_err(|e| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let mut request = client
        .request(method.clone(), url)
        .header("authorization", format!("token {token}"));
    for name in REQUEST_HEADERS {
        if let Some(v) = headers.get(*name) {
            request = request.header(*name, v);
        }
    }
    if !headers.contains_key("user-agent") {
        request = request.header("user-agent", "anastro");
    }
    let upstream = request
        .body(body)
        .send()
        .await
        .map_err(|e| ApiError::new(StatusCode::BAD_GATEWAY, format!("reaching GitHub: {e}")))?;
    let status = upstream.status();
    if status == StatusCode::UNAUTHORIZED {
        // Revoked, as when access was lost: the next request mints again,
        // or is refused.
        i.gh_tokens
            .lock()
            .expect("token cache")
            .retain(|k, _| (k.0, k.1, k.2.as_str()) != (m.id, m.acting_as, repo.as_str()));
    }
    if let Some(change) = change {
        tracing::info!(machine = %m.id, repo, change, status = status.as_u16(), "a machine changed GitHub");
        let mut conn = db.write().await?;
        anastro_db::emit_event(
            &mut *conn,
            "github.api_write",
            &format!("machine:{}", m.id),
            json!({
                "org": m.org_id, "project": m.project_id, "machine": m.id,
                "thread": m.thread_id, "acting_as": m.acting_as, "repo": repo,
                "change": change, "status": status.as_u16(),
            }),
        )
        .await?;
    }
    let mut response = Response::builder().status(status);
    for (name, value) in upstream.headers() {
        if passed_back(name) {
            response = response.header(name, value);
        }
    }
    Ok(response
        .body(axum::body::Body::from_stream(upstream.bytes_stream()))
        .expect("a valid response"))
}

async fn token(
    i: &super::Integrations,
    db: &anastro_db::Db,
    m: &MachineContext,
    repo: &str,
) -> Result<String, ApiError> {
    // Checked each time, not only when minting, so taking a repository from
    // the project or a member's role away holds at once.
    let forbidden = |m: String| ApiError::new(StatusCode::FORBIDDEN, m);
    let Some(granted) = store::usable_repo(db, m.project_id, repo).await? else {
        return Err(forbidden(format!(
            "{repo} isn't one of project {}'s repositories",
            m.project_name
        )));
    };
    let rank = store::project_rank(db, m.acting_as, m.project_id).await?;
    if rank == 0 {
        return Err(forbidden(
            "the machine's acting-as user is no longer a member of its project".into(),
        ));
    }
    let key = (
        m.id,
        m.acting_as,
        repo.to_owned(),
        granted.write && rank >= 2,
    );
    if let Some((t, expires)) = i.gh_tokens.lock().expect("token cache").get(&key)
        && *expires > OffsetDateTime::now_utc() + time::Duration::minutes(5)
    {
        return Ok(t.clone());
    }
    let c = github::mint(i, db, m, "github.com", Some(repo), github::Holder::Api).await?;
    i.gh_tokens
        .lock()
        .expect("token cache")
        .insert(key, (c.password.clone(), c.expires_at));
    Ok(c.password)
}

/// `owner/name`, lowercase: the path's, for `repos/{owner}/{name}/...`,
/// else the one the gateway named.
fn repository(path: &str, named: Option<&str>) -> Option<String> {
    let from_path = path.strip_prefix("repos/").and_then(|rest| {
        let mut parts = rest.splitn(3, '/');
        Some(format!("{}/{}", parts.next()?, parts.next()?))
    });
    let (owner, name) =
        anastro_integrations::github::parse_repo(&from_path.or(named.map(str::to_owned))?)?;
    Some(format!("{owner}/{name}"))
}

/// Whether a request may go to GitHub: `Ok(None)` for a read, `Ok(Some(what))`
/// for a change, `Err(why)` for one it may not make.
fn allowed(method: &Method, path: &str, body: &[u8]) -> Result<Option<String>, String> {
    if matches!(*method, Method::GET | Method::HEAD) {
        return Ok(None);
    }
    if path == "graphql" && *method == Method::POST {
        return graphql(body);
    }
    let what = format!("{method} /{path}");
    let json: Value = serde_json::from_slice(body).unwrap_or(Value::Null);
    let segments: Vec<&str> = path.split('/').collect();
    let number = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    let ok = match (method.as_str(), segments.as_slice()) {
        (_, ["repos", _, _, rest @ ..]) => match (method.as_str(), rest) {
            ("POST", ["issues"]) | ("POST", ["pulls"]) => true,
            ("PATCH", ["issues", n]) => number(n),
            ("PATCH", ["pulls", n]) => {
                if json["state"] == "closed" {
                    return Err("closing a pull request is left to people".into());
                }
                number(n)
            }
            ("POST", ["issues", n, "comments"]) | ("POST", ["pulls", n, "comments"]) => number(n),
            ("PATCH", ["issues", "comments", n]) | ("PATCH", ["pulls", "comments", n]) => number(n),
            ("POST", ["pulls", n, "comments", c, "replies"]) => number(n) && number(c),
            ("POST" | "PUT" | "DELETE", ["issues", n, "labels", ..])
            | ("POST" | "DELETE", ["issues", n, "assignees"])
            | ("POST" | "DELETE", ["pulls", n, "requested_reviewers"]) => number(n),
            ("POST", ["pulls", n, "reviews"]) | ("POST", ["pulls", n, "reviews", _, "events"]) => {
                if json["event"] == "APPROVE" {
                    return Err("approving a pull request is left to people".into());
                }
                number(n)
            }
            ("PUT", ["pulls", _, "merge"]) => {
                return Err("merging is left to people, from the thread's pull requests".into());
            }
            _ => false,
        },
        _ => false,
    };
    if ok {
        Ok(Some(what))
    } else {
        Err(format!(
            "{what} isn't something an agent may change; it may read anything, and create, edit and comment on issues and pull requests"
        ))
    }
}

/// A GraphQL request: queries pass; a mutation only with the fields of
/// [`MUTATIONS`], spelled out.
fn graphql(body: &[u8]) -> Result<Option<String>, String> {
    let request: Value = serde_json::from_slice(body)
        .map_err(|_| "a GraphQL request is a JSON object".to_owned())?;
    let text = request["query"]
        .as_str()
        .ok_or("a GraphQL request needs a query")?;
    let variables = &request["variables"];
    let doc = graphql_parser::parse_query::<&str>(text)
        .map_err(|e| format!("couldn't parse the GraphQL query: {e}"))?;
    let mut changed = Vec::new();
    for definition in &doc.definitions {
        let mutation = match definition {
            Definition::Operation(OperationDefinition::Mutation(m)) => m,
            Definition::Operation(OperationDefinition::Subscription(_)) => {
                return Err("subscriptions aren't served".into());
            }
            _ => continue,
        };
        for selection in &mutation.selection_set.items {
            let Selection::Field(field) = selection else {
                return Err("spell out a mutation's fields, without fragments".into());
            };
            let name = field.name;
            if !MUTATIONS.contains(&name) {
                return Err(format!(
                    "{name} isn't something an agent may do; it may read anything, and create, edit and comment on issues and pull requests"
                ));
            }
            let says = |word: &str| {
                field
                    .arguments
                    .iter()
                    .any(|(_, v)| mentions(v, variables, word))
            };
            if matches!(name, "addPullRequestReview" | "submitPullRequestReview") && says("APPROVE")
            {
                return Err("approving a pull request is left to people".into());
            }
            if name == "updatePullRequest" && says("CLOSED") {
                return Err("closing a pull request is left to people".into());
            }
            changed.push(name);
        }
    }
    Ok((!changed.is_empty()).then(|| format!("graphql {}", changed.join(", "))))
}

/// Whether an argument is, or holds, `word`, as an enum or in a variable.
fn mentions<'a>(value: &Gql<'a, &'a str>, variables: &Value, word: &str) -> bool {
    match value {
        Gql::Enum(e) => *e == word,
        Gql::String(s) => s == word,
        Gql::Variable(name) => holds(&variables[*name], word),
        Gql::List(items) => items.iter().any(|v| mentions(v, variables, word)),
        Gql::Object(fields) => fields.values().any(|v| mentions(v, variables, word)),
        _ => false,
    }
}

fn holds(value: &Value, word: &str) -> bool {
    match value {
        Value::String(s) => s == word,
        Value::Array(items) => items.iter().any(|v| holds(v, word)),
        Value::Object(fields) => fields.values().any(|v| holds(v, word)),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn gql(query: &str, variables: Value) -> Result<Option<String>, String> {
        allowed(
            &Method::POST,
            "graphql",
            json!({ "query": query, "variables": variables })
                .to_string()
                .as_bytes(),
        )
    }

    #[test]
    fn reads_pass() {
        assert_eq!(
            allowed(&Method::GET, "repos/acme/api/issues", b""),
            Ok(None)
        );
        assert_eq!(gql("query { viewer { login } }", Value::Null), Ok(None));
        assert_eq!(
            gql(
                "{ repository(owner:\"a\", name:\"b\") { id } }",
                Value::Null
            ),
            Ok(None)
        );
    }

    #[test]
    fn issue_and_pull_request_changes_pass() {
        assert!(
            allowed(&Method::POST, "repos/acme/api/issues", b"{}")
                .unwrap()
                .is_some()
        );
        assert!(
            allowed(&Method::POST, "repos/acme/api/issues/3/comments", b"{}")
                .unwrap()
                .is_some()
        );
        assert!(
            allowed(
                &Method::PATCH,
                "repos/acme/api/issues/3",
                br#"{"state":"closed"}"#
            )
            .unwrap()
            .is_some()
        );
        assert!(
            allowed(
                &Method::POST,
                "repos/acme/api/pulls/3/reviews",
                br#"{"event":"COMMENT"}"#
            )
            .unwrap()
            .is_some()
        );
        let created = gql(
            "mutation PullRequestCreate($input: CreatePullRequestInput!) { createPullRequest(input: $input) { pullRequest { url } } }",
            json!({ "input": { "title": "t" } }),
        );
        assert_eq!(created, Ok(Some("graphql createPullRequest".into())));
        let review = gql(
            "mutation($input: AddPullRequestReviewInput!) { addPullRequestReview(input: $input) { clientMutationId } }",
            json!({ "input": { "event": "REQUEST_CHANGES", "body": "APPROVE later" } }),
        );
        assert!(review.unwrap().is_some());
    }

    #[test]
    fn merging_approving_closing_and_the_rest_are_refused() {
        assert!(allowed(&Method::PUT, "repos/acme/api/pulls/3/merge", b"{}").is_err());
        assert!(
            allowed(
                &Method::PATCH,
                "repos/acme/api/pulls/3",
                br#"{"state":"closed"}"#
            )
            .is_err()
        );
        assert!(
            allowed(
                &Method::POST,
                "repos/acme/api/pulls/3/reviews",
                br#"{"event":"APPROVE"}"#
            )
            .is_err()
        );
        assert!(allowed(&Method::DELETE, "repos/acme/api", b"").is_err());
        assert!(allowed(&Method::PUT, "repos/acme/api/contents/README.md", b"{}").is_err());
        assert!(allowed(&Method::POST, "user/repos", b"{}").is_err());
        assert!(
            gql(
                "mutation { mergePullRequest(input: {pullRequestId: \"x\"}) { clientMutationId } }",
                Value::Null
            )
            .is_err()
        );
        assert!(gql("mutation { m: mergePullRequest(input: {pullRequestId: \"x\"}) { clientMutationId } }", Value::Null).is_err());
        assert!(gql("mutation($i: AddPullRequestReviewInput!) { addPullRequestReview(input: $i) { clientMutationId } }", json!({ "i": { "event": "APPROVE" } })).is_err());
        assert!(gql("mutation { submitPullRequestReview(input: {event: APPROVE, pullRequestReviewId: \"x\"}) { clientMutationId } }", Value::Null).is_err());
        assert!(gql("mutation { updatePullRequest(input: {pullRequestId: \"x\", state: CLOSED}) { clientMutationId } }", Value::Null).is_err());
        assert!(gql("mutation { ...M } fragment M on Mutation { deleteIssue(input: {issueId: \"x\"}) { clientMutationId } }", Value::Null).is_err());
        assert!(gql("query { a } mutation { deleteIssue(input: {issueId: \"x\"}) { clientMutationId } }", Value::Null).is_err());
        assert!(gql("subscription { x }", Value::Null).is_err());
    }

    #[test]
    fn the_repository_is_the_paths_or_the_named_one() {
        assert_eq!(
            repository("repos/Acme/API/issues", Some("acme/web")),
            Some("acme/api".into())
        );
        assert_eq!(
            repository("graphql", Some("acme/web")),
            Some("acme/web".into())
        );
        assert_eq!(repository("graphql", None), None);
        assert_eq!(repository("repos/../x/issues", None), None);
    }
}
