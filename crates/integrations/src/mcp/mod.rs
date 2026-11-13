//! A small MCP client (§19.9): JSON-RPC over the Streamable HTTP transport
//! (MCP 2025-06-18), enough to initialize, list tools and call them, and the
//! OAuth side of the MCP authorization spec (`oauth`).
//!
//! Every operation opens its own session: `initialize`, the request, and a
//! `DELETE` of the session if the server gave one.

#[cfg(feature = "fake")]
pub mod fake;
pub mod oauth;
pub mod reach;

use std::error::Error as StdError;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use reqwest::header::{ACCEPT, CONTENT_TYPE, HeaderMap, HeaderName, HeaderValue, WWW_AUTHENTICATE};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use reach::{Blocked, Reach};

/// Server requests are handled only inside the user interaction boundary supplied by the host.
/// No handler means no sampling or elicitation capability is advertised.
pub type RequestHandler =
    Arc<dyn Fn(String, Value) -> Pin<Box<dyn Future<Output = Result<Value>> + Send>> + Send + Sync>;

pub const PROTOCOL_VERSION: &str = "2025-06-18";
const SUPPORTED_VERSIONS: &[&str] = &["2025-06-18", "2025-03-26", "2024-11-05"];
const SESSION_HEADER: &str = "mcp-session-id";
const VERSION_HEADER: &str = "mcp-protocol-version";

/// Resource bounds for every MCP and OAuth exchange.
#[derive(Debug, Clone, Copy)]
pub struct TransportLimits {
    pub response_bytes: usize,
    pub error_bytes: usize,
    pub event_bytes: usize,
    pub events_per_response: usize,
    pub connect_timeout: Duration,
    pub request_timeout: Duration,
    pub idle_timeout: Duration,
    pub redirects: usize,
}

impl Default for TransportLimits {
    fn default() -> Self {
        Self {
            response_bytes: 8 * 1024 * 1024,
            error_bytes: 64 * 1024,
            event_bytes: 1024 * 1024,
            events_per_response: 1024,
            connect_timeout: Duration::from_secs(10),
            request_timeout: Duration::from_secs(120),
            idle_timeout: Duration::from_secs(15),
            redirects: 3,
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum McpError {
    /// 401: the server wants (other) credentials. From its
    /// `WWW-Authenticate`, where its authorization is described (RFC 9728)
    /// and the scopes it asks for.
    #[error("the server wants authorization")]
    Unauthorized {
        resource_metadata: Option<String>,
        scope: Option<String>,
    },
    #[error("couldn't reach the server: {0}")]
    Unreachable(String),
    #[error("the server answered {status}: {body}")]
    Status { status: u16, body: String },
    #[error("the server's error {code}: {message}")]
    Rpc { code: i64, message: String },
    #[error("the server's answer: {0}")]
    Invalid(String),
}

pub type Result<T, E = McpError> = std::result::Result<T, E>;

/// What `initialize` says about the server.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServerInfo {
    pub name: Option<String>,
    pub version: Option<String>,
    pub protocol_version: String,
}

/// A tool, as `tools/list` describes it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Tool {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default = "empty_schema")]
    pub input_schema: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub annotations: Option<Value>,
}

fn empty_schema() -> Value {
    json!({ "type": "object" })
}

/// An HTTP client for MCP servers and their authorization servers, which
/// reaches only what `reach` allows.
#[derive(Clone)]
pub struct McpClient {
    pub(crate) http: reqwest::Client,
    interactive_http: reqwest::Client,
    pub(crate) reach: Arc<Reach>,
    pub(crate) limits: TransportLimits,
}

impl McpClient {
    pub fn new(reach: Reach) -> Self {
        Self::with_limits(reach, TransportLimits::default())
    }

    /// Build a client with explicit limits. Production uses `new`; this is
    /// also useful to keep timeout and oversized-body tests fast.
    pub fn with_limits(reach: Reach, limits: TransportLimits) -> Self {
        assert!(limits.response_bytes > 0);
        assert!(limits.error_bytes > 0);
        assert!(limits.event_bytes > 0);
        assert!(limits.events_per_response > 0);
        let reach = Arc::new(reach);
        let make_http = |timeout, idle| {
            reqwest::Client::builder()
                .connect_timeout(limits.connect_timeout)
                .timeout(timeout)
                .read_timeout(idle)
                .redirect(reach.redirects(limits.redirects))
                .dns_resolver(reach.resolver())
                // A proxy would resolve names where they aren't checked.
                .no_proxy()
                .user_agent(concat!("anastro/", env!("CARGO_PKG_VERSION")))
                .build()
                .expect("http client builds")
        };
        // A separate GET stream can carry the question while a tool POST waits
        // for human review. Its ordinary idle timeout must not cancel that POST.
        let review_timeout = limits.request_timeout.max(Duration::from_secs(600));
        Self {
            http: make_http(limits.request_timeout, limits.idle_timeout),
            interactive_http: make_http(review_timeout, review_timeout),
            reach,
            limits,
        }
    }

    /// Initialize a session with the server at `url`, sending `auth` (a
    /// header name and value) with every request.
    pub async fn connect(&self, url: &str, auth: Option<(&str, &str)>) -> Result<Session> {
        self.connect_with_handler(url, auth, None).await
    }

    pub async fn connect_with_handler(
        &self,
        url: &str,
        auth: Option<(&str, &str)>,
        handler: Option<RequestHandler>,
    ) -> Result<Session> {
        self.reach
            .check_url(url)
            .map_err(|e| McpError::Unreachable(e.to_string()))?;
        let auth = auth
            .map(|(name, value)| {
                Ok::<_, McpError>((
                    HeaderName::from_bytes(name.as_bytes())
                        .map_err(|_| McpError::Invalid(format!("bad header name {name:?}")))?,
                    HeaderValue::from_str(value)
                        .map_err(|_| McpError::Invalid("bad header value".into()))?,
                ))
            })
            .transpose()?;
        let mut session = Session {
            limits: self.limits,
            http: if handler.is_some() {
                self.interactive_http.clone()
            } else {
                self.http.clone()
            },
            url: url.to_owned(),
            auth,
            id: None,
            version: None,
            next: 0,
            info: ServerInfo::default(),
            legacy: None,
            handler,
            tools_changed: false,
            inbound: None,
            background_changed: Arc::default(),
        };
        let params = json!({
            "protocolVersion": PROTOCOL_VERSION,
            "capabilities": if session.handler.is_some() { json!({"sampling": {}, "elicitation": {"form": {}}}) } else { json!({}) },
            "clientInfo": { "name": "anastro", "version": env!("CARGO_PKG_VERSION") },
        });
        let init = match session.request("initialize", params.clone()).await {
            Err(McpError::Status {
                status: 404 | 405, ..
            }) => {
                // Only retry initialization, never a tool call. The legacy endpoint is
                // untrusted server input and must stay on the credential's origin.
                let mut req = self.http.get(url).header(ACCEPT, "text/event-stream");
                if let Some((k, v)) = &session.auth {
                    req = req.header(k.clone(), v.clone());
                }
                let res = req
                    .send()
                    .await
                    .map_err(|e| McpError::Unreachable(without_url(e)))?;
                if res.status() == reqwest::StatusCode::UNAUTHORIZED {
                    return Err(unauthorized(res.headers()));
                }
                if !res.status().is_success() {
                    return Err(McpError::Status {
                        status: res.status().as_u16(),
                        body: "legacy SSE connection failed".into(),
                    });
                }
                let mut reader = SseReader::new(res, self.limits);
                loop {
                    let (event, data) = reader.event().await?;
                    if event != "endpoint" {
                        continue;
                    }
                    let base =
                        reqwest::Url::parse(url).map_err(|e| McpError::Invalid(e.to_string()))?;
                    let endpoint = base
                        .join(&data)
                        .map_err(|e| McpError::Invalid(e.to_string()))?;
                    if endpoint.origin() != base.origin()
                        || !endpoint.username().is_empty()
                        || endpoint.password().is_some()
                        || endpoint.fragment().is_some()
                    {
                        return Err(McpError::Invalid(
                            "legacy endpoint must have the server's origin".into(),
                        ));
                    }
                    self.reach
                        .check_url(endpoint.as_str())
                        .map_err(|e| McpError::Unreachable(e.to_string()))?;
                    session.url = endpoint.to_string();
                    session.legacy = Some(reader);
                    break;
                }
                session.request("initialize", params).await?
            }
            other => other?,
        };
        let version = init["protocolVersion"]
            .as_str()
            .filter(|v| SUPPORTED_VERSIONS.contains(v))
            .ok_or_else(|| McpError::Invalid("unsupported or missing protocol version".into()))?
            .to_owned();
        session.info = ServerInfo {
            name: init["serverInfo"]["name"].as_str().map(str::to_owned),
            version: init["serverInfo"]["version"].as_str().map(str::to_owned),
            protocol_version: version.clone(),
        };
        session.version = Some(version);
        session
            .notify("notifications/initialized", json!({}))
            .await?;
        session.listen_for_requests();
        Ok(session)
    }
}

/// One session with a server.
pub struct Session {
    http: reqwest::Client,
    limits: TransportLimits,
    url: String,
    auth: Option<(HeaderName, HeaderValue)>,
    id: Option<String>,
    version: Option<String>,
    next: i64,
    pub info: ServerInfo,
    legacy: Option<SseReader>,
    handler: Option<RequestHandler>,
    pub tools_changed: bool,
    inbound: Option<tokio::task::AbortHandle>,
    background_changed: Arc<std::sync::atomic::AtomicBool>,
}

impl Session {
    fn operation_timeout(&self) -> Duration {
        if self.handler.is_some() {
            self.limits.request_timeout.max(Duration::from_secs(600))
        } else {
            self.limits.request_timeout
        }
    }
    fn listen_for_requests(&mut self) {
        if self.handler.is_none() || self.legacy.is_some() {
            return;
        }
        let mut reader_session = Session {
            http: self.http.clone(),
            limits: self.limits,
            url: self.url.clone(),
            auth: self.auth.clone(),
            id: self.id.clone(),
            version: self.version.clone(),
            next: 0,
            info: self.info.clone(),
            legacy: None,
            handler: self.handler.clone(),
            tools_changed: false,
            inbound: None,
            background_changed: self.background_changed.clone(),
        };
        let task = tokio::spawn(async move {
            let mut req = reader_session
                .http
                .get(&reader_session.url)
                .timeout(reader_session.operation_timeout())
                .header(ACCEPT, "text/event-stream");
            if let Some((k, v)) = &reader_session.auth {
                req = req.header(k.clone(), v.clone());
            }
            if let Some(id) = &reader_session.id {
                req = req.header(SESSION_HEADER, id);
            }
            if let Some(version) = &reader_session.version {
                req = req.header(VERSION_HEADER, version);
            }
            let Ok(res) = req.send().await else {
                return;
            };
            if !res.status().is_success() {
                return;
            }
            let mut events = SseReader::new(res, reader_session.limits);
            while let Ok((_, data)) = events.event().await {
                let Ok(message) = serde_json::from_str::<Value>(&data) else {
                    break;
                };
                if message.get("method").is_some()
                    && reader_session.message(message, -1).await.is_err()
                {
                    break;
                }
            }
        });
        self.inbound = Some(task.abort_handle());
    }
    fn post(&self, body: &Value) -> reqwest::RequestBuilder {
        let mut req = self
            .http
            .post(&self.url)
            .timeout(self.operation_timeout())
            .header(ACCEPT, "application/json, text/event-stream")
            .json(body);
        if let Some((k, v)) = &self.auth {
            req = req.header(k.clone(), v.clone());
        }
        if let Some(id) = &self.id {
            req = req.header(SESSION_HEADER, id);
        }
        if let Some(v) = &self.version {
            req = req.header(VERSION_HEADER, v);
        }
        req
    }

    async fn send(&mut self, body: &Value) -> Result<reqwest::Response> {
        let res = self
            .post(body)
            .send()
            .await
            .map_err(|e| McpError::Unreachable(without_url(e)))?;
        let status = res.status();
        if status == reqwest::StatusCode::UNAUTHORIZED {
            return Err(unauthorized(res.headers()));
        }
        if !status.is_success() {
            let body = read_text(res, self.limits.error_bytes)
                .await
                .unwrap_or_else(|e| e);
            return Err(McpError::Status {
                status: status.as_u16(),
                body: body.chars().take(300).collect(),
            });
        }
        if let Some(id) = res
            .headers()
            .get(SESSION_HEADER)
            .and_then(|v| v.to_str().ok())
        {
            self.id = Some(id.to_owned());
        }
        Ok(res)
    }

    /// Make a protocol request. Host callers restrict the allowed methods and resources.
    pub async fn request(&mut self, method: &str, params: Value) -> Result<Value> {
        self.next += 1;
        let id = self.next;
        let res = self
            .send(&json!({"jsonrpc":"2.0", "id":id, "method":method, "params":params}))
            .await?;
        let sse = res
            .headers()
            .get(CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| v.starts_with("text/event-stream"));
        let mut stream = if self.legacy.is_none() && sse {
            Some(SseReader::new(res, self.limits))
        } else {
            if self.legacy.is_none() {
                let bytes = read_bytes(res, self.limits.response_bytes)
                    .await
                    .map_err(mcp_body_error)?;
                let value: Value =
                    serde_json::from_slice(&bytes).map_err(|e| McpError::Invalid(e.to_string()))?;
                let messages = match value {
                    Value::Array(a) => a,
                    v => vec![v],
                };
                for message in messages {
                    if let Some(answer) = self.message(message, id).await? {
                        return answer;
                    }
                }
                return Err(McpError::Invalid(format!("no answer to {method}")));
            }
            None
        };
        tokio::time::timeout(self.operation_timeout(), async {
            loop {
                let reader = match &mut stream {
                    Some(r) => r,
                    None => self.legacy.as_mut().expect("legacy stream"),
                };
                let (_, data) = reader.event().await?;
                let message =
                    serde_json::from_str(&data).map_err(|e| McpError::Invalid(e.to_string()))?;
                if let Some(answer) = self.message(message, id).await? {
                    return answer;
                }
            }
        })
        .await
        .map_err(|_| McpError::Unreachable("MCP request timed out".into()))?
    }

    async fn message(&mut self, m: Value, id: i64) -> Result<Option<Result<Value>>> {
        if m["jsonrpc"] != "2.0" {
            return Ok(None);
        }
        if let Some(method) = m["method"].as_str() {
            if let Some(request_id) = m.get("id") {
                let result = match (&self.handler, method) {
                    (Some(h), "sampling/createMessage" | "elicitation/create") => {
                        h(method.to_owned(), m["params"].clone()).await
                    }
                    _ => Err(McpError::Rpc {
                        code: -32601,
                        message: "client method not supported".into(),
                    }),
                };
                let response = match result {
                    Ok(result) => json!({"jsonrpc":"2.0", "id":request_id, "result":result}),
                    Err(e) => {
                        json!({"jsonrpc":"2.0", "id":request_id, "error":{"code":-32603,"message":e.to_string()}})
                    }
                };
                self.send(&response).await?;
            } else if method == "notifications/tools/list_changed" {
                self.tools_changed = true;
                self.background_changed
                    .store(true, std::sync::atomic::Ordering::Relaxed);
            }
            return Ok(None);
        }
        if m["id"] != id {
            return Ok(None);
        }
        if let Some(e) = m.get("error") {
            return Ok(Some(Err(McpError::Rpc {
                code: e["code"].as_i64().unwrap_or(-32603),
                message: e["message"].as_str().unwrap_or("error").into(),
            })));
        }
        Ok(m.get("result").cloned().map(Ok))
    }

    /// Follow every page or fail rather than silently returning a truncated catalog.
    pub async fn list(&mut self, method: &str, field: &str) -> Result<Vec<Value>> {
        let mut all = Vec::new();
        let mut retained_bytes = 0usize;
        let mut cursor = None;
        let mut seen = std::collections::HashSet::new();
        for _ in 0..50 {
            let page = self
                .request(
                    method,
                    cursor
                        .as_ref()
                        .map_or(json!({}), |c: &String| json!({"cursor":c})),
                )
                .await?;
            let list = page[field]
                .as_array()
                .ok_or_else(|| McpError::Invalid(format!("missing {field}")))?;
            let retained = serde_json::to_vec(list)
                .map_err(|e| McpError::Invalid(e.to_string()))?
                .len();
            retained_bytes = retained_bytes
                .checked_add(retained)
                .filter(|n| *n <= self.limits.response_bytes)
                .ok_or_else(|| {
                    McpError::Invalid(format!(
                        "catalog exceeds the {}-byte retained-data limit",
                        self.limits.response_bytes
                    ))
                })?;
            if all.len().saturating_add(list.len()) > 4096 {
                return Err(McpError::Invalid(
                    "catalog exceeds the 4096-item limit".into(),
                ));
            }
            all.extend(list.iter().cloned());
            match page["nextCursor"].as_str().filter(|c| !c.is_empty()) {
                Some(c) if seen.insert(c.to_owned()) => cursor = Some(c.to_owned()),
                Some(_) => return Err(McpError::Invalid("repeated catalog cursor".into())),
                None => return Ok(all),
            }
        }
        Err(McpError::Invalid("catalog exceeds 50 pages".into()))
    }

    async fn notify(&mut self, method: &str, params: Value) -> Result<()> {
        self.send(&json!({ "jsonrpc": "2.0", "method": method, "params": params }))
            .await
            .map(drop)
    }

    /// Every tool, following `nextCursor`.
    pub async fn list_tools(&mut self) -> Result<Vec<Tool>> {
        let list = match self.list("tools/list", "tools").await {
            Ok(list) => list,
            // A resource- or prompt-only server is still a usable integration.
            Err(McpError::Rpc { code: -32601, .. }) => return Ok(Vec::new()),
            Err(e) => return Err(e),
        };
        serde_json::from_value(Value::Array(list))
            .map_err(|e| McpError::Invalid(format!("tools: {e}")))
    }

    /// Call a tool: its `CallToolResult` (`content`, `structuredContent`,
    /// `isError`) as the server sent it.
    pub async fn call_tool(&mut self, name: &str, arguments: Value) -> Result<Value> {
        self.request(
            "tools/call",
            json!({ "name": name, "arguments": arguments }),
        )
        .await
    }

    /// Listen for tool catalog invalidation during the cache lifetime. The session
    /// stays alive until the listener ends; legacy uses its already-open stream.
    pub async fn watch_tools(mut self, changed: impl Fn() + Send) {
        let listen = async {
            if self.legacy.is_none() {
                let mut req = self.http.get(&self.url).header(ACCEPT, "text/event-stream");
                if let Some((k, v)) = &self.auth {
                    req = req.header(k.clone(), v.clone());
                }
                if let Some(id) = &self.id {
                    req = req.header(SESSION_HEADER, id);
                }
                if let Some(version) = &self.version {
                    req = req.header(VERSION_HEADER, version);
                }
                let res = req
                    .send()
                    .await
                    .map_err(|e| McpError::Unreachable(without_url(e)))?;
                if !res.status().is_success() {
                    return Ok::<_, McpError>(());
                }
                self.legacy = Some(SseReader::new(res, self.limits));
            }
            loop {
                let (_, data) = self
                    .legacy
                    .as_mut()
                    .expect("notification stream")
                    .event()
                    .await?;
                if let Ok(v) = serde_json::from_str::<Value>(&data)
                    && v["method"] == "notifications/tools/list_changed"
                {
                    changed();
                    break;
                }
            }
            Ok(())
        };
        let _ = tokio::time::timeout(Duration::from_secs(60), listen).await;
        self.close().await;
    }

    pub fn catalog_changed(&self) -> bool {
        self.tools_changed
            || self
                .background_changed
                .load(std::sync::atomic::Ordering::Relaxed)
    }

    /// End the session on the server, if it keeps one.
    pub async fn close(mut self) {
        if let Some(task) = self.inbound.take() {
            task.abort();
        }
        let Some(id) = &self.id else { return };
        let mut req = self.http.delete(&self.url).header(SESSION_HEADER, id);
        if let Some((k, v)) = &self.auth {
            req = req.header(k.clone(), v.clone());
        }
        if let Some(version) = &self.version {
            req = req.header(VERSION_HEADER, version);
        }
        let _ = req.send().await;
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        if let Some(task) = &self.inbound {
            task.abort();
        }
    }
}

/// An error's text without its URL, which may carry a query string; or
/// why the address was refused.
fn without_url(e: reqwest::Error) -> String {
    match Blocked::of(&e) {
        Some(b) => b.to_string(),
        None => {
            let mut detail = None;
            let mut source = e.source();
            while let Some(error) = source {
                detail = Some(error.to_string());
                source = error.source();
            }
            detail.unwrap_or_else(|| e.without_url().to_string())
        }
    }
}

#[derive(Debug)]
pub(crate) enum BodyError {
    Limit(String),
    Transport(String),
}

impl std::fmt::Display for BodyError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Limit(message) | Self::Transport(message) => f.write_str(message),
        }
    }
}

fn mcp_body_error(error: BodyError) -> McpError {
    match error {
        BodyError::Limit(message) => McpError::Invalid(message),
        BodyError::Transport(message) => McpError::Unreachable(message),
    }
}

fn declared_too_large(res: &reqwest::Response, limit: usize) -> bool {
    res.content_length().is_some_and(|n| n > limit as u64)
}

/// Read one response without ever retaining more than `limit` bytes. Dropping
/// the response and buffer on an error cancels the remaining body.
pub(crate) async fn read_bytes(
    mut res: reqwest::Response,
    limit: usize,
) -> std::result::Result<Vec<u8>, BodyError> {
    if declared_too_large(&res, limit) {
        return Err(BodyError::Limit(format!(
            "response exceeds the {limit}-byte limit"
        )));
    }
    let capacity = res.content_length().unwrap_or(0).min(limit as u64) as usize;
    let mut body = Vec::with_capacity(capacity);
    while let Some(chunk) = res
        .chunk()
        .await
        .map_err(|e| BodyError::Transport(without_url(e)))?
    {
        let next = body
            .len()
            .checked_add(chunk.len())
            .filter(|n| *n <= limit)
            .ok_or_else(|| BodyError::Limit(format!("response exceeds the {limit}-byte limit")))?;
        body.reserve_exact(next - body.len());
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

pub(crate) async fn read_text(
    res: reqwest::Response,
    limit: usize,
) -> std::result::Result<String, String> {
    let body = read_bytes(res, limit).await.map_err(|e| e.to_string())?;
    Ok(String::from_utf8_lossy(&body).into_owned())
}

/// An incremental SSE parser with one bounded line and one bounded event.
#[cfg(test)]
struct SseParser {
    line: Vec<u8>,
    data: Vec<u8>,
    event_bytes: usize,
    limit: usize,
    saw_data: bool,
}

#[cfg(test)]
impl SseParser {
    fn new(limit: usize) -> Self {
        Self {
            line: Vec::new(),
            data: Vec::new(),
            event_bytes: 0,
            limit,
            saw_data: false,
        }
    }

    fn push(&mut self, byte: u8) -> std::result::Result<Option<Vec<u8>>, String> {
        self.event_bytes = self
            .event_bytes
            .checked_add(1)
            .filter(|n| *n <= self.limit)
            .ok_or_else(|| format!("SSE event exceeds the {}-byte limit", self.limit))?;
        if byte != b'\n' {
            self.line.push(byte);
            return Ok(None);
        }
        if self.line.last() == Some(&b'\r') {
            self.line.pop();
        }
        if self.line.is_empty() {
            self.event_bytes = 0;
            if !self.saw_data {
                return Ok(None);
            }
            self.saw_data = false;
            return Ok(Some(std::mem::take(&mut self.data)));
        }
        if let Some(value) = self.line.strip_prefix(b"data:") {
            let value = value.strip_prefix(b" ").unwrap_or(value);
            if self.saw_data {
                self.data.push(b'\n');
            }
            self.data.extend_from_slice(value);
            self.saw_data = true;
        }
        self.line.clear();
        Ok(None)
    }
}

fn unauthorized(headers: &HeaderMap) -> McpError {
    let params = headers
        .get_all(WWW_AUTHENTICATE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .find(|v| v.trim_start().to_ascii_lowercase().starts_with("bearer"))
        .map(|v| auth_params(v.trim_start()[6..].trim()))
        .unwrap_or_default();
    let get = |k: &str| {
        params
            .iter()
            .find(|(n, _)| n.eq_ignore_ascii_case(k))
            .map(|(_, v)| v.clone())
    };
    McpError::Unauthorized {
        resource_metadata: get("resource_metadata"),
        scope: get("scope"),
    }
}

/// `k1="v1", k2=v2` (RFC 9110's auth-params).
fn auth_params(s: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut rest = s;
    while !rest.is_empty() {
        rest = rest.trim_start_matches([' ', ',']);
        let Some(eq) = rest.find('=') else { break };
        let key = rest[..eq].trim().to_owned();
        rest = rest[eq + 1..].trim_start();
        let value;
        if let Some(r) = rest.strip_prefix('"') {
            let mut v = String::new();
            let mut chars = r.char_indices();
            let mut end = r.len();
            while let Some((i, c)) = chars.next() {
                match c {
                    '\\' => {
                        if let Some((_, n)) = chars.next() {
                            v.push(n);
                        }
                    }
                    '"' => {
                        end = i + 1;
                        break;
                    }
                    c => v.push(c),
                }
            }
            value = v;
            rest = &r[end.min(r.len())..];
        } else {
            let end = rest.find(',').unwrap_or(rest.len());
            value = rest[..end].trim().to_owned();
            rest = &rest[end..];
        }
        out.push((key, value));
    }
    out
}

struct SseReader {
    response: reqwest::Response,
    pending: Vec<u8>,
    limits: TransportLimits,
    total: usize,
    events: usize,
}
impl SseReader {
    fn new(response: reqwest::Response, limits: TransportLimits) -> Self {
        Self {
            response,
            pending: Vec::new(),
            limits,
            total: 0,
            events: 0,
        }
    }
    async fn event(&mut self) -> Result<(String, String)> {
        if declared_too_large(&self.response, self.limits.response_bytes) {
            return Err(McpError::Invalid(format!(
                "response exceeds the {}-byte limit",
                self.limits.response_bytes
            )));
        }
        loop {
            if let Some((end, delimiter)) = [
                self.pending
                    .windows(2)
                    .position(|w| w == b"\n\n")
                    .map(|n| (n, 2)),
                self.pending
                    .windows(4)
                    .position(|w| w == b"\r\n\r\n")
                    .map(|n| (n, 4)),
            ]
            .into_iter()
            .flatten()
            .min_by_key(|(end, _)| *end)
            {
                if end + delimiter > self.limits.event_bytes {
                    return Err(McpError::Invalid(format!(
                        "SSE event exceeds the {}-byte limit",
                        self.limits.event_bytes
                    )));
                }
                let frame: Vec<_> = self.pending.drain(..end + delimiter).collect();
                let frame =
                    std::str::from_utf8(&frame).map_err(|e| McpError::Invalid(e.to_string()))?;
                let mut event = "message".to_owned();
                let mut data = Vec::new();
                for line in frame.lines() {
                    if let Some(v) = line.strip_prefix("event:") {
                        event = v.trim_start().into();
                    }
                    if let Some(v) = line.strip_prefix("data:") {
                        data.push(v.strip_prefix(' ').unwrap_or(v));
                    }
                }
                if !data.is_empty() {
                    self.events += 1;
                    if self.events > self.limits.events_per_response {
                        return Err(McpError::Invalid(format!(
                            "SSE response exceeds the {}-event limit",
                            self.limits.events_per_response
                        )));
                    }
                    return Ok((event, data.join("\n")));
                }
                continue;
            }
            if self.pending.len() > self.limits.event_bytes {
                return Err(McpError::Invalid(format!(
                    "SSE event exceeds the {}-byte limit",
                    self.limits.event_bytes
                )));
            }
            let chunk = self
                .response
                .chunk()
                .await
                .map_err(|e| McpError::Unreachable(without_url(e)))?
                .ok_or_else(|| McpError::Invalid("SSE stream ended before the response".into()))?;
            self.total = self
                .total
                .checked_add(chunk.len())
                .filter(|n| *n <= self.limits.response_bytes)
                .ok_or_else(|| {
                    McpError::Invalid(format!(
                        "response exceeds the {}-byte limit",
                        self.limits.response_bytes
                    ))
                })?;
            self.pending.extend_from_slice(&chunk);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_www_authenticate() {
        let p = auth_params(
            r#"resource_metadata="https://x.example/.well-known/oauth-protected-resource", scope="read write", error=invalid_token"#,
        );
        assert_eq!(
            p,
            vec![
                (
                    "resource_metadata".into(),
                    "https://x.example/.well-known/oauth-protected-resource".into()
                ),
                ("scope".into(), "read write".into()),
                ("error".into(), "invalid_token".into()),
            ]
        );
        let mut h = HeaderMap::new();
        h.append(WWW_AUTHENTICATE, HeaderValue::from_static("Basic realm=x"));
        h.append(
            WWW_AUTHENTICATE,
            HeaderValue::from_static(r#"Bearer realm="a\"b", scope=read"#),
        );
        assert!(matches!(
            unauthorized(&h),
            McpError::Unauthorized { resource_metadata: None, scope: Some(s) } if s == "read"
        ));
    }

    #[test]
    fn reads_sse_events() {
        let body =
            "event: message\ndata: {\"a\":1}\n\n: comment\n\ndata: {\"b\":\ndata: 2}\r\n\r\n";
        let mut parser = SseParser::new(1024);
        let events: Vec<String> = body
            .bytes()
            .filter_map(|byte| parser.push(byte).unwrap())
            .map(|event| String::from_utf8(event).unwrap())
            .collect();
        assert_eq!(events, vec!["{\"a\":1}", "{\"b\":\n2}"]);
    }
}
