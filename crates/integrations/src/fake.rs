//! Recorded GitHub and 1Password Connect APIs on a local port, for tests
//! (§16.3): the answers are the real APIs' shapes, trimmed to the fields
//! Anastro reads.

#![allow(clippy::result_large_err)]

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post};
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
    pub revoked: Vec<String>,
    /// Requests with a bad or missing app JWT.
    pub bad_jwts: u32,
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
            .route("/users/{login}", get(bot))
            .route("/login/oauth/access_token", post(oauth))
            .route("/user", get(user))
            .with_state(state.clone());
        Self {
            url: serve(router).await,
            state,
        }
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
            }),
        );
        for r in repos {
            s.repos.insert(r.to_ascii_lowercase(), id);
        }
    }

    pub fn minted(&self) -> Vec<Minted> {
        self.state.lock().unwrap().minted.clone()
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

async fn user(h: HeaderMap) -> Response {
    if bearer(&h) != "ghu_usertoken" {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "message": "Bad credentials" })),
        )
            .into_response();
    }
    Json(json!({ "login": "alice-gh", "id": 583231, "name": "Alice Liddell", "type": "User" }))
        .into_response()
}

async fn user_repo(
    State(s): State<Arc<Mutex<GithubState>>>,
    Path((owner, repo)): Path<(String, String)>,
    h: HeaderMap,
) -> Response {
    if bearer(&h) != "ghu_usertoken" {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "message": "Bad credentials" })),
        )
            .into_response();
    }
    let key = format!("{owner}/{repo}").to_ascii_lowercase();
    match s.lock().unwrap().user_access.get(&key) {
        Some((pull, push)) => Json(json!({
            "full_name": key, "private": true,
            "permissions": { "admin": false, "push": push, "pull": pull },
        }))
        .into_response(),
        None => not_found(),
    }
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
