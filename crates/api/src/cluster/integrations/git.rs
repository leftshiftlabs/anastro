//! Brokered Git writes. Credentials stay in the control plane and are scoped
//! with the same machine, project and acting-user checks as the helper.
use super::{github, github_error, integrations};
use crate::{ApiError, AppState};
use anastro_agent_proto::git::{CommitRequest, branch_allowed, check_push};
use anastro_db::integrations as store;
use anastro_iroh_transport::Peer;
use axum::{
    Extension, Json,
    body::Bytes,
    extract::{Path, Query, State},
    http::{HeaderMap, Method, StatusCode},
    response::{IntoResponse, Response},
};
use serde_json::json;
use uuid::Uuid;

fn bad(message: &str) -> ApiError {
    ApiError::new(StatusCode::BAD_REQUEST, message)
}

pub(super) async fn proxy(
    State(state): State<AppState>,
    peer: Option<Extension<Peer>>,
    Path((id, owner, repo, operation)): Path<(Uuid, String, String, String)>,
    Query(query): Query<std::collections::HashMap<String, String>>,
    method: Method,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, ApiError> {
    let m = super::placed(&state, peer, id).await?;
    let (i, db) = integrations(&state)?;
    let advertisement = method == Method::GET
        && operation == "info/refs"
        && query.get("service").map(String::as_str) == Some("git-receive-pack");
    let push = method == Method::POST && operation == "git-receive-pack" && query.is_empty();
    if !advertisement && !push {
        return Err(bad("only receive-pack smart HTTP is served here"));
    }
    if headers.contains_key("content-encoding") {
        return Err(bad("compressed push commands are not supported"));
    }
    if body.len() > 64 << 20 {
        return Err(bad("push exceeds 64 MiB"));
    }
    let settings = store::git_settings(db, m.org_id).await?;
    if push && i.enforce_branch_prefix {
        check_push(&body, &settings.branch_prefix).map_err(bad)?;
    }
    if store::project_rank(db, m.acting_as, m.project_id).await? < 2 {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "the acting-as user cannot write this project",
        ));
    }
    let full = format!("{owner}/{repo}");
    let credential =
        github::mint(i, db, &m, "github.com", Some(&full), github::Holder::Broker).await?;
    let (owner, repo) =
        anastro_integrations::github::parse_repo(&full).ok_or_else(|| bad("invalid repository"))?;
    let suffix = if advertisement {
        "info/refs?service=git-receive-pack"
    } else {
        "git-receive-pack"
    };
    let url = format!("{}/{owner}/{repo}.git/{suffix}", i.github()?.api.web_url);
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(std::time::Duration::from_secs(120))
        .build()
        .map_err(|e| bad(&e.to_string()))?;
    let mut request = client
        .request(method, url)
        .basic_auth(&credential.username, Some(&credential.password));
    if push {
        request = request
            .header("content-type", "application/x-git-receive-pack-request")
            .body(body);
    }
    let upstream = request
        .send()
        .await
        .map_err(|e| ApiError::new(StatusCode::BAD_GATEWAY, e.to_string()))?;
    let status = upstream.status();
    let content_type = upstream.headers().get("content-type").cloned();
    let mut response = Response::builder().status(status);
    if let Some(ct) = content_type {
        response = response.header("content-type", ct);
    }
    let stream = axum::body::Body::from_stream(upstream.bytes_stream());
    Ok(response.body(stream).expect("valid git response"))
}

pub(super) async fn commit(
    State(state): State<AppState>,
    peer: Option<Extension<Peer>>,
    Path(id): Path<Uuid>,
    Json(mut req): Json<CommitRequest>,
) -> Result<impl IntoResponse, ApiError> {
    let m = super::placed(&state, peer, id).await?;
    let (i, db) = integrations(&state)?;
    let settings = store::git_settings(db, m.org_id).await?;
    if settings.signing != "verified" {
        return Err(bad("this org uses unsigned commits: use git commit"));
    }
    if !branch_allowed(&req.branch, &settings.branch_prefix) {
        return Err(bad(
            "commit branch is outside the organization's branch prefix",
        ));
    }
    if req.message.trim().is_empty()
        || req.message.len() > 65536
        || req.additions.len() + req.deletions.len() == 0
        || req.additions.len() + req.deletions.len() > 1000
    {
        return Err(bad("a commit needs a message and 1 to 1000 changed files"));
    }
    if req.expected_head.len() != 40 || !req.expected_head.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(bad("expected_head must be a commit SHA"));
    }
    let mut paths = std::collections::HashSet::new();
    for path in req
        .additions
        .iter()
        .map(|a| &a.path)
        .chain(req.deletions.iter())
    {
        if path.is_empty()
            || path.starts_with('/')
            || path
                .split('/')
                .any(|p| p.is_empty() || p == "." || p == ".." || p.eq_ignore_ascii_case(".git"))
            || path.contains(['\0', '\n', '\r'])
            || !paths.insert(path)
        {
            return Err(bad(
                "commit paths must be distinct repository-relative file paths",
            ));
        }
    }
    let repo = store::usable_repo(db, m.project_id, &req.repo.to_ascii_lowercase())
        .await?
        .filter(|r| r.write)
        .ok_or_else(|| {
            ApiError::new(
                StatusCode::FORBIDDEN,
                "repository is not writable in this project",
            )
        })?;
    if store::project_rank(db, m.acting_as, m.project_id).await? < 2 {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "the acting-as user cannot write this project",
        ));
    }
    let env = github::git_env(i, db, &m).await?;
    req.message = anastro_agent_proto::git::with_trailers(
        &req.message,
        env.get("ANASTRO_GIT_TRAILERS")
            .map(String::as_str)
            .unwrap_or(""),
    );
    // The mutation signs as the authenticated identity. Never expose the app key
    // or a user's OAuth token to the machine to produce a verified commit.
    let credential = github::mint(
        i,
        db,
        &m,
        "github.com",
        Some(&repo.repo),
        github::Holder::Broker,
    )
    .await?;
    let app = i.app(db).await?;
    let api = &i.github()?.api;
    let (token, login) = match github::user_token_and_login(i, db, &app, m.acting_as).await? {
        Some(linked) => linked,
        None => (credential.password, app.bot()),
    };
    let (headline, body) = req.message.split_once('\n').unwrap_or((&req.message, ""));
    let additions: Vec<_> = req
        .additions
        .iter()
        .map(|a| json!({"path":a.path,"contents":a.contents}))
        .collect();
    let deletions: Vec<_> = req
        .deletions
        .iter()
        .map(|path| json!({"path":path}))
        .collect();
    let result = api.graphql(&token,
        "mutation Commit($input: CreateCommitOnBranchInput!) { createCommitOnBranch(input: $input) { commit { oid url signature { isValid } } } }",
        json!({"input":{"branch":{"repositoryNameWithOwner":repo.repo,"branchName":req.branch},"expectedHeadOid":req.expected_head,
            "message":{"headline":headline,"body":body},"fileChanges":{"additions":additions,"deletions":deletions}}})).await.map_err(github_error)?;
    let commit = &result["createCommitOnBranch"]["commit"];
    let oid = commit["oid"]
        .as_str()
        .ok_or_else(|| ApiError::new(StatusCode::BAD_GATEWAY, "GitHub returned no commit"))?;
    let mut conn = db.write().await?;
    anastro_db::emit_event(&mut *conn,"github.commit_created", &format!("machine:{}",m.id),json!({"org":m.org_id,"machine":m.id,"thread":m.thread_id,"by":m.acting_as,"github_as":login,"repo":repo.repo,"branch":req.branch,"sha":oid})).await?;
    Ok(Json(
        json!({"sha":oid,"url":commit["url"],"verified":commit["signature"]["isValid"],"acting_as":login}),
    ))
}
