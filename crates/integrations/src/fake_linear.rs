//! A recorded Linear for tests: the client credentials grant and the
//! GraphQL operations `linear.rs` sends, by operation name.

use std::sync::{Arc, Mutex};

use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::{Form, Json, Router};
use serde_json::{Value, json};
use time::OffsetDateTime;

pub const CLIENT_ID: &str = "lin-client";
pub const CLIENT_SECRET: &str = "lin-secret";
pub const WEBHOOK_SECRET: &str = "lin-hook-secret";
pub const ORG_ID: &str = "lin-org-1";
pub const TEAM: &str = "team-eng";

#[derive(Debug)]
pub struct LinearState {
    /// Whether the app may have `admin` (register webhooks).
    pub grant_admin: bool,
    pub tokens: Vec<String>,
    pub teams: Vec<Value>,
    pub states: Vec<Value>,
    pub issues: Vec<Value>,
    /// (issue ID, body).
    pub comments: Vec<(String, String)>,
    /// (issue ID, state ID).
    pub state_changes: Vec<(String, String)>,
    /// URLs webhooks were registered for, and those deleted.
    pub webhooks: Vec<String>,
    pub deleted_webhooks: Vec<String>,
}

impl Default for LinearState {
    fn default() -> Self {
        let state = |id: &str, name: &str, kind: &str, position: f64| json!({ "id": id, "name": name, "type": kind, "position": position, "team": TEAM });
        Self {
            grant_admin: true,
            tokens: Vec::new(),
            teams: vec![
                json!({ "id": TEAM, "key": "ENG", "name": "Engineering" }),
                json!({ "id": "team-ops", "key": "OPS", "name": "Operations" }),
            ],
            states: vec![
                state("st-backlog", "Backlog", "backlog", 0.0),
                state("st-todo", "Todo", "unstarted", 1.0),
                state("st-progress", "In Progress", "started", 2.0),
                state("st-review", "In Review", "started", 3.0),
                state("st-done", "Done", "completed", 4.0),
                state("st-canceled", "Canceled", "canceled", 5.0),
            ],
            issues: Vec::new(),
            comments: Vec::new(),
            state_changes: Vec::new(),
            webhooks: Vec::new(),
            deleted_webhooks: Vec::new(),
        }
    }
}

#[derive(Clone)]
pub struct FakeLinear {
    pub url: String,
    pub state: Arc<Mutex<LinearState>>,
}

fn now() -> String {
    OffsetDateTime::now_utc()
        .format(&time::format_description::well_known::Rfc3339)
        .unwrap()
}

impl FakeLinear {
    pub async fn start() -> Self {
        let state = Arc::new(Mutex::new(LinearState::default()));
        let app = Router::new()
            .route("/oauth/token", post(token))
            .route("/graphql", post(graphql))
            .with_state(state.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await });
        Self {
            url: format!("http://{addr}"),
            state,
        }
    }

    /// An issue in Engineering, in Todo, with these labels.
    pub fn issue(
        &self,
        identifier: &str,
        title: &str,
        description: &str,
        labels: &[&str],
    ) -> String {
        let mut s = self.state.lock().unwrap();
        let id = format!("issue-{}", identifier.to_ascii_lowercase());
        let todo = s
            .states
            .iter()
            .find(|x| x["id"] == "st-todo")
            .unwrap()
            .clone();
        s.issues.push(json!({
            "id": id, "identifier": identifier, "title": title, "description": description,
            "url": format!("https://linear.app/acme/issue/{identifier}"),
            "state": { "id": todo["id"], "name": todo["name"], "type": todo["type"], "position": todo["position"] },
            "team": { "id": TEAM, "key": "ENG" },
            "labels": { "nodes": labels.iter().map(|l| json!({ "name": l })).collect::<Vec<_>>() },
            "assignee": null,
            "updatedAt": now(),
        }));
        id
    }

    /// Change an issue (by identifier), touching its update time.
    pub fn with_issue(&self, identifier: &str, f: impl FnOnce(&mut Value)) {
        let mut s = self.state.lock().unwrap();
        let i = s
            .issues
            .iter_mut()
            .find(|i| i["identifier"] == identifier)
            .expect("a fake Linear issue");
        f(i);
        i["updatedAt"] = json!(now());
    }

    /// Move an issue (by identifier) to a state, by its name.
    pub fn move_issue(&self, identifier: &str, state: &str) {
        let st = {
            let s = self.state.lock().unwrap();
            s.states
                .iter()
                .find(|x| x["name"] == state)
                .unwrap()
                .clone()
        };
        self.with_issue(identifier, |i| {
            i["state"] = json!({ "id": st["id"], "name": st["name"], "type": st["type"], "position": st["position"] });
        });
    }
}

type Ls = State<Arc<Mutex<LinearState>>>;

async fn token(State(s): Ls, Form(f): Form<std::collections::HashMap<String, String>>) -> Response {
    if f.get("grant_type").map(String::as_str) != Some("client_credentials")
        || f.get("client_id").map(String::as_str) != Some(CLIENT_ID)
        || f.get("client_secret").map(String::as_str) != Some(CLIENT_SECRET)
    {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "error": "invalid_client", "error_description": "Invalid client credentials" })),
        )
            .into_response();
    }
    let mut s = s.lock().unwrap();
    let wanted = f.get("scope").cloned().unwrap_or_default();
    let scope: Vec<&str> = wanted
        .split(',')
        .filter(|x| *x != "admin" || s.grant_admin)
        .collect();
    let t = format!("lin-token-{}", s.tokens.len() + 1);
    s.tokens.push(t.clone());
    Json(json!({ "access_token": t, "token_type": "Bearer", "expires_in": 2_592_000, "scope": scope.join(",") }))
        .into_response()
}

fn error(msg: &str) -> Response {
    Json(json!({ "data": null, "errors": [{ "message": msg }] })).into_response()
}

fn matches(i: &Value, f: &Value) -> bool {
    if let Some(team) = f["team"]["id"]["eq"].as_str()
        && i["team"]["id"] != team
    {
        return false;
    }
    if let Some(teams) = f["team"]["id"]["in"].as_array()
        && !teams.contains(&i["team"]["id"])
    {
        return false;
    }
    if let Some(gt) = f["updatedAt"]["gt"].as_str()
        && i["updatedAt"].as_str().unwrap_or("") <= gt
    {
        return false;
    }
    if let Some(q) = f["title"]["containsIgnoreCase"].as_str()
        && !i["title"]
            .as_str()
            .unwrap_or("")
            .to_lowercase()
            .contains(&q.to_lowercase())
    {
        return false;
    }
    if let Some(nin) = f["state"]["type"]["nin"].as_array()
        && nin.contains(&i["state"]["type"])
    {
        return false;
    }
    true
}

async fn graphql(State(s): Ls, h: HeaderMap, Json(b): Json<Value>) -> Response {
    let mut s = s.lock().unwrap();
    let bearer = h
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .unwrap_or("");
    if !s.tokens.iter().any(|t| t == bearer) {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "errors": [{ "message": "Authentication required" }] })),
        )
            .into_response();
    }
    let v = &b["variables"];
    let data = match b["operationName"].as_str().unwrap_or("") {
        "Organization" => {
            json!({ "organization": { "id": ORG_ID, "name": "Acme", "urlKey": "acme" } })
        }
        "Teams" => json!({ "teams": { "nodes": s.teams } }),
        "States" => {
            let team = v["team"].as_str().unwrap_or("");
            if !s.teams.iter().any(|t| t["id"] == team) {
                return error("Entity not found: Team");
            }
            json!({ "team": { "states": { "nodes": s.states } } })
        }
        "Issues" | "Search" => {
            let nodes: Vec<&Value> = s
                .issues
                .iter()
                .filter(|i| matches(i, &v["filter"]))
                .collect();
            json!({ "issues": { "nodes": nodes, "pageInfo": { "hasNextPage": false, "endCursor": null } } })
        }
        "Issue" => {
            let id = v["id"].as_str().unwrap_or("");
            match s
                .issues
                .iter()
                .find(|i| i["id"] == id || i["identifier"] == id)
            {
                Some(i) => json!({ "issue": i }),
                None => return error("Entity not found: Issue"),
            }
        }
        "Comment" => {
            let n = s.comments.len() + 1;
            s.comments.push((
                v["issue"].as_str().unwrap_or("").to_owned(),
                v["body"].as_str().unwrap_or("").to_owned(),
            ));
            json!({ "commentCreate": { "success": true, "comment": { "id": format!("comment-{n}") } } })
        }
        "SetState" => {
            let (issue, state) = (
                v["issue"].as_str().unwrap_or("").to_owned(),
                v["state"].as_str().unwrap_or("").to_owned(),
            );
            let Some(st) = s.states.iter().find(|x| x["id"] == state).cloned() else {
                return error("Entity not found: WorkflowState");
            };
            s.state_changes.push((issue.clone(), state));
            let Some(i) = s.issues.iter_mut().find(|i| i["id"] == issue) else {
                return error("Entity not found: Issue");
            };
            i["state"] = json!({ "id": st["id"], "name": st["name"], "type": st["type"], "position": st["position"] });
            i["updatedAt"] = json!(now());
            json!({ "issueUpdate": { "success": true, "issue": i } })
        }
        "CreateWebhook" => {
            if !s.grant_admin {
                return error("Insufficient permissions: admin required");
            }
            s.webhooks.push(v["url"].as_str().unwrap_or("").to_owned());
            json!({ "webhookCreate": { "success": true, "webhook": { "id": "hook-1", "secret": WEBHOOK_SECRET } } })
        }
        "DeleteWebhook" => {
            s.deleted_webhooks
                .push(v["id"].as_str().unwrap_or("").to_owned());
            json!({ "webhookDelete": { "success": true } })
        }
        other => return error(&format!("the fake doesn't know {other}")),
    };
    Json(json!({ "data": data })).into_response()
}
