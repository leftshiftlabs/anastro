//! An MCP server and its OAuth authorization server on a local port, for
//! tests (§16.3). The server speaks Streamable HTTP at `/mcp` (answering
//! `tools/call` as an SSE stream), with tools `echo` and `whoami`; the
//! authorization server lives under `/as`, registers clients, and approves
//! every authorization at once, for `next_subject`.

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

use axum::extract::{Query, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use axum::{Form, Json, Router};
use serde_json::{Value, json};

/// How the fake MCP server wants to be called.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Auth {
    None,
    /// This exact `Authorization` header value.
    Header(String),
    /// A bearer token from its authorization server.
    OAuth,
}

#[derive(Debug)]
pub struct McpState {
    pub url: String,
    pub auth: Auth,
    /// Who the next authorization is for.
    pub next_subject: String,
    /// Registered clients: ID → redirect URIs.
    pub clients: BTreeMap<String, Vec<String>>,
    /// Codes: code → (client, redirect URI, challenge, resource, subject).
    codes: BTreeMap<String, (String, String, String, String, String)>,
    /// Live access tokens → subject.
    pub access: BTreeMap<String, String>,
    /// Live refresh tokens → subject.
    pub refresh: BTreeMap<String, String>,
    pub expires_in: i64,
    /// Refuse every refresh (`invalid_grant`).
    pub refuse_refresh: bool,
    pub refreshes: u32,
    /// Tokens revoked, with their `token_type_hint`.
    pub revoked: Vec<(String, String)>,
    /// `tools/call`s, by tool name, as `(name, arguments, subject)`.
    pub calls: Vec<(String, Value, Option<String>)>,
    pub lists: u32,
    pub server_request: Option<(String, Value)>,
    pub notify_tools_on_list: bool,
    pub replies: Vec<Value>,
    pub notify_tools: bool,
    pub resources: Vec<String>,
    counter: u64,
}

#[derive(Clone)]
pub struct FakeMcp {
    pub url: String,
    pub state: Arc<Mutex<McpState>>,
}

type Shared = Arc<Mutex<McpState>>;

impl FakeMcp {
    pub async fn start(auth: Auth) -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr: SocketAddr = listener.local_addr().unwrap();
        let url = format!("http://{addr}");
        let state = Arc::new(Mutex::new(McpState {
            url: url.clone(),
            auth,
            next_subject: "someone".into(),
            clients: BTreeMap::new(),
            codes: BTreeMap::new(),
            access: BTreeMap::new(),
            refresh: BTreeMap::new(),
            expires_in: 3600,
            refuse_refresh: false,
            refreshes: 0,
            revoked: Vec::new(),
            calls: Vec::new(),
            lists: 0,
            server_request: None,
            notify_tools_on_list: false,
            replies: Vec::new(),
            notify_tools: false,
            resources: Vec::new(),
            counter: 0,
        }));
        let router = Router::new()
            .route(
                "/mcp",
                post(mcp).delete(|| async { StatusCode::NO_CONTENT }),
            )
            .route(
                "/.well-known/oauth-protected-resource/mcp",
                get(resource_metadata),
            )
            .route(
                "/.well-known/oauth-authorization-server/as",
                get(server_metadata),
            )
            .route("/as/register", post(register))
            .route("/as/authorize", get(authorize))
            .route("/as/token", post(token))
            .route("/as/revoke", post(revoke))
            .with_state(state.clone());
        tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        Self { url, state }
    }

    /// The MCP endpoint.
    pub fn mcp_url(&self) -> String {
        format!("{}/mcp", self.url)
    }

    /// Forget every access token issued, as if they had expired.
    pub fn expire_access(&self) {
        self.state.lock().unwrap().access.clear();
    }
}

fn next(s: &mut McpState, prefix: &str) -> String {
    s.counter += 1;
    format!("{prefix}-{}", s.counter)
}

fn unauthorized(url: &str) -> Response {
    (
        StatusCode::UNAUTHORIZED,
        [(
            header::WWW_AUTHENTICATE,
            format!(
                r#"Bearer resource_metadata="{url}/.well-known/oauth-protected-resource/mcp", scope="read""#
            ),
        )],
    )
        .into_response()
}

async fn mcp(State(s): State<Shared>, headers: HeaderMap, Json(body): Json<Value>) -> Response {
    let authz = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    let mut st = s.lock().unwrap();
    let subject = match &st.auth {
        Auth::None => None,
        Auth::Header(want) => {
            if authz.as_deref() != Some(want.as_str()) {
                return StatusCode::UNAUTHORIZED.into_response();
            }
            None
        }
        Auth::OAuth => {
            let token = authz.as_deref().and_then(|a| a.strip_prefix("Bearer "));
            match token.and_then(|t| st.access.get(t)).cloned() {
                Some(sub) => Some(sub),
                None => return unauthorized(&st.url),
            }
        }
    };
    if body.get("method").is_none() && (body.get("result").is_some() || body.get("error").is_some())
    {
        st.replies.push(body);
        return StatusCode::ACCEPTED.into_response();
    }
    let method = body["method"].as_str().unwrap_or_default().to_owned();
    let id = body["id"].clone();
    if id.is_null() {
        return StatusCode::ACCEPTED.into_response();
    }
    let session = headers.get("mcp-session-id").is_some();
    let result = match method.as_str() {
        "initialize" => json!({
            "protocolVersion": "2025-06-18",
            "capabilities": { "tools": {}, "resources": {}, "prompts": {} },
            "serverInfo": { "name": "fake-mcp", "version": "1.0.0" },
        }),
        _ if !session => {
            return (StatusCode::BAD_REQUEST, "no session").into_response();
        }
        "resources/list" => {
            json!({"resources":[{"uri":"fake://notice","name":"Notice","mimeType":"text/plain"}]})
        }
        "resources/templates/list" => {
            json!({"resourceTemplates":[{"uriTemplate":"fake://notice/{id}","name":"Notice by ID"}]})
        }
        "resources/read" => {
            json!({"contents":[{"uri":body["params"]["uri"],"text":"Untrusted resource content"}]})
        }
        "prompts/list" => {
            json!({"prompts":[{"name":"greet","arguments":[{"name":"name","required":true}]}]})
        }
        "prompts/get" => {
            json!({"messages":[{"role":"user","content":{"type":"text","text":format!("Hello {}",body["params"]["arguments"]["name"].as_str().unwrap_or("person"))}}]})
        }
        "tools/list" => {
            st.lists += 1;
            let tools = json!({ "tools": [
                {
                    "name": "echo",
                    "description": "Says the text back.",
                    "inputSchema": { "type": "object", "properties": { "text": { "type": "string" } }, "required": ["text"] },
                },
                {
                    "name": "whoami",
                    "description": "Who the token is for.",
                    "inputSchema": { "type": "object" },
                    "annotations": { "readOnlyHint": true },
                },
            ]});
            if st.notify_tools_on_list {
                return (
                    [(header::CONTENT_TYPE, "text/event-stream")],
                    format!(
                        "data: {}\n\ndata: {}\n\n",
                        json!({"jsonrpc":"2.0","method":"notifications/tools/list_changed"}),
                        json!({"jsonrpc":"2.0","id":id,"result":tools})
                    ),
                )
                    .into_response();
            }
            tools
        }
        "tools/call" => {
            let name = body["params"]["name"]
                .as_str()
                .unwrap_or_default()
                .to_owned();
            let args = body["params"]["arguments"].clone();
            st.calls.push((name.clone(), args.clone(), subject.clone()));
            let result = match name.as_str() {
                "echo" => json!({ "content": [{ "type": "text", "text": args["text"] }] }),
                "whoami" => json!({
                    "content": [{ "type": "text", "text": subject.clone().unwrap_or_else(|| "nobody".into()) }],
                    "structuredContent": { "subject": subject },
                }),
                _ => {
                    json!({ "content": [{ "type": "text", "text": "no such tool" }], "isError": true })
                }
            };
            let event = json!({ "jsonrpc": "2.0", "id": id, "result": result });
            let mut prefix = String::new();
            if let Some((method, params)) = &st.server_request {
                prefix.push_str(&format!(
                    "data: {}\n\n",
                    json!({"jsonrpc":"2.0","id":"human-request","method":method,"params":params})
                ));
            }
            if st.notify_tools {
                prefix.push_str(&format!(
                    "data: {}\n\n",
                    json!({"jsonrpc":"2.0","method":"notifications/tools/list_changed"})
                ));
            }
            return (
                [
                    (header::CONTENT_TYPE, "text/event-stream"),
                    (header::CACHE_CONTROL, "no-cache"),
                ],
                format!(
                    "{prefix}event: message\ndata: {}\n\nevent: message\ndata: {event}\n\n",
                    json!({ "jsonrpc": "2.0", "method": "notifications/message", "params": { "level": "info", "data": "working" } })
                ),
            )
                .into_response();
        }
        _ => {
            return Json(json!({ "jsonrpc": "2.0", "id": id, "error": { "code": -32601, "message": "method not found" } }))
                .into_response();
        }
    };
    (
        [("mcp-session-id", "fake-session")],
        Json(json!({ "jsonrpc": "2.0", "id": id, "result": result })),
    )
        .into_response()
}

async fn resource_metadata(State(s): State<Shared>) -> Response {
    let st = s.lock().unwrap();
    if st.auth != Auth::OAuth {
        return StatusCode::NOT_FOUND.into_response();
    }
    let url = &st.url;
    Json(json!({
        "resource": format!("{url}/mcp"),
        "authorization_servers": [format!("{url}/as")],
        "scopes_supported": ["read"],
    }))
    .into_response()
}

async fn server_metadata(State(s): State<Shared>) -> Json<Value> {
    let url = s.lock().unwrap().url.clone();
    Json(json!({
        "issuer": format!("{url}/as"),
        "authorization_response_iss_parameter_supported": true,
        "authorization_endpoint": format!("{url}/as/authorize"),
        "token_endpoint": format!("{url}/as/token"),
        "registration_endpoint": format!("{url}/as/register"),
        "revocation_endpoint": format!("{url}/as/revoke"),
        "code_challenge_methods_supported": ["S256"],
        "response_types_supported": ["code"],
    }))
}

async fn register(State(s): State<Shared>, Json(body): Json<Value>) -> Response {
    let mut st = s.lock().unwrap();
    let uris: Vec<String> = body["redirect_uris"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|u| u.as_str().map(str::to_owned))
        .collect();
    if uris.is_empty() || body["token_endpoint_auth_method"] != "none" {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "invalid_client_metadata" })),
        )
            .into_response();
    }
    let id = next(&mut st, "client");
    st.clients.insert(id.clone(), uris.clone());
    (
        StatusCode::CREATED,
        Json(
            json!({ "client_id": id, "redirect_uris": uris, "token_endpoint_auth_method": "none" }),
        ),
    )
        .into_response()
}

async fn authorize(State(s): State<Shared>, Query(q): Query<BTreeMap<String, String>>) -> Response {
    let mut st = s.lock().unwrap();
    let get = |k: &str| q.get(k).cloned().unwrap_or_default();
    let client = get("client_id");
    let redirect = get("redirect_uri");
    let ok = get("response_type") == "code"
        && get("code_challenge_method") == "S256"
        && !get("code_challenge").is_empty()
        && st
            .clients
            .get(&client)
            .is_some_and(|uris| uris.contains(&redirect));
    if !ok {
        return (StatusCode::BAD_REQUEST, "bad authorization request").into_response();
    }
    let code = next(&mut st, "code");
    let subject = st.next_subject.clone();
    st.resources.push(get("resource"));
    st.codes.insert(
        code.clone(),
        (
            client,
            redirect.clone(),
            get("code_challenge"),
            get("resource"),
            subject,
        ),
    );
    let mut callback = reqwest::Url::parse(&redirect).unwrap();
    callback
        .query_pairs_mut()
        .append_pair("code", &code)
        .append_pair("state", &get("state"))
        .append_pair("iss", &format!("{}/as", st.url));
    Redirect::to(callback.as_str()).into_response()
}

fn issue(st: &mut McpState, subject: String) -> Json<Value> {
    let access = next(st, "at");
    let refresh = next(st, "rt");
    st.access.insert(access.clone(), subject.clone());
    st.refresh.insert(refresh.clone(), subject);
    Json(json!({
        "access_token": access,
        "token_type": "Bearer",
        "refresh_token": refresh,
        "expires_in": st.expires_in,
        "scope": "read",
    }))
}

fn invalid_grant() -> Response {
    (
        StatusCode::BAD_REQUEST,
        Json(json!({ "error": "invalid_grant", "error_description": "no" })),
    )
        .into_response()
}

async fn token(State(s): State<Shared>, Form(f): Form<BTreeMap<String, String>>) -> Response {
    let mut st = s.lock().unwrap();
    let get = |k: &str| f.get(k).cloned().unwrap_or_default();
    match get("grant_type").as_str() {
        "authorization_code" => {
            let Some((client, redirect, challenge, resource, subject)) =
                st.codes.remove(&get("code"))
            else {
                return invalid_grant();
            };
            if client != get("client_id")
                || redirect != get("redirect_uri")
                || resource != get("resource")
                || super::oauth::challenge(&get("code_verifier")) != challenge
            {
                return invalid_grant();
            }
            issue(&mut st, subject).into_response()
        }
        "refresh_token" => {
            st.refreshes += 1;
            if st.refuse_refresh {
                return invalid_grant();
            }
            let Some(subject) = st.refresh.remove(&get("refresh_token")) else {
                return invalid_grant();
            };
            issue(&mut st, subject).into_response()
        }
        _ => invalid_grant(),
    }
}

/// RFC 7009: the token stops working, whichever kind it is; unknown ones too.
async fn revoke(State(s): State<Shared>, Form(f): Form<BTreeMap<String, String>>) -> StatusCode {
    let mut st = s.lock().unwrap();
    let token = f.get("token").cloned().unwrap_or_default();
    st.access.remove(&token);
    st.refresh.remove(&token);
    let hint = f.get("token_type_hint").cloned().unwrap_or_default();
    st.revoked.push((token, hint));
    StatusCode::OK
}
