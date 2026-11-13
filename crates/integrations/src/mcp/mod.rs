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
use std::sync::Arc;
use std::time::Duration;

use reqwest::header::{ACCEPT, CONTENT_TYPE, HeaderMap, HeaderName, HeaderValue, WWW_AUTHENTICATE};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use reach::{Blocked, Reach};

pub const PROTOCOL_VERSION: &str = "2025-06-18";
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
        Self {
            http: reqwest::Client::builder()
                .connect_timeout(limits.connect_timeout)
                .timeout(limits.request_timeout)
                .read_timeout(limits.idle_timeout)
                .redirect(reach.redirects(limits.redirects))
                .dns_resolver(reach.resolver())
                // A proxy would resolve names where they aren't checked.
                .no_proxy()
                .user_agent(concat!("anastro/", env!("CARGO_PKG_VERSION")))
                .build()
                .expect("http client builds"),
            reach,
            limits,
        }
    }

    /// Initialize a session with the server at `url`, sending `auth` (a
    /// header name and value) with every request.
    pub async fn connect(&self, url: &str, auth: Option<(&str, &str)>) -> Result<Session> {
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
            http: self.http.clone(),
            url: url.to_owned(),
            auth,
            id: None,
            version: None,
            next: 0,
            info: ServerInfo::default(),
            limits: self.limits,
        };
        let init = session
            .request(
                "initialize",
                json!({
                    "protocolVersion": PROTOCOL_VERSION,
                    "capabilities": {},
                    "clientInfo": { "name": "anastro", "version": env!("CARGO_PKG_VERSION") },
                }),
            )
            .await?;
        let version = init["protocolVersion"]
            .as_str()
            .unwrap_or(PROTOCOL_VERSION)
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
        Ok(session)
    }
}

/// One session with a server.
pub struct Session {
    http: reqwest::Client,
    url: String,
    auth: Option<(HeaderName, HeaderValue)>,
    id: Option<String>,
    version: Option<String>,
    next: i64,
    pub info: ServerInfo,
    limits: TransportLimits,
}

impl Session {
    fn post(&self, body: &Value) -> reqwest::RequestBuilder {
        let mut req = self
            .http
            .post(&self.url)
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

    async fn request(&mut self, method: &str, params: Value) -> Result<Value> {
        self.next += 1;
        let id = self.next;
        let mut res = self
            .send(&json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }))
            .await?;
        let sse = res
            .headers()
            .get(CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| v.starts_with("text/event-stream"));
        let answer = if sse {
            read_sse_answer(&mut res, id, method, self.limits).await?
        } else {
            let bytes = read_bytes(res, self.limits.response_bytes)
                .await
                .map_err(mcp_body_error)?;
            let value: Value =
                serde_json::from_slice(&bytes).map_err(|e| McpError::Invalid(e.to_string()))?;
            let mut messages = match value {
                Value::Array(batch) => batch,
                value => vec![value],
            };
            messages
                .drain(..)
                .find(|m| is_answer(m, id))
                .ok_or_else(|| McpError::Invalid(format!("no answer to {method}")))?
        };
        if let Some(e) = answer.get("error") {
            return Err(McpError::Rpc {
                code: e["code"].as_i64().unwrap_or(0),
                message: e["message"].as_str().unwrap_or("error").to_owned(),
            });
        }
        Ok(answer["result"].clone())
    }

    async fn notify(&mut self, method: &str, params: Value) -> Result<()> {
        self.send(&json!({ "jsonrpc": "2.0", "method": method, "params": params }))
            .await
            .map(drop)
    }

    /// Every tool, following `nextCursor`.
    pub async fn list_tools(&mut self) -> Result<Vec<Tool>> {
        const MAX_TOOLS: usize = 4096;
        let mut tools = Vec::new();
        let mut retained_bytes = 0usize;
        let mut cursor: Option<String> = None;
        for _ in 0..50 {
            let params = match &cursor {
                Some(c) => json!({ "cursor": c }),
                None => json!({}),
            };
            let page = self.request("tools/list", params).await?;
            let list: Vec<Tool> = serde_json::from_value(page["tools"].clone())
                .map_err(|e| McpError::Invalid(format!("tools: {e}")))?;
            retained_bytes = retained_bytes
                .checked_add(serde_json::to_vec(&list).map_or(usize::MAX, |v| v.len()))
                .filter(|bytes| *bytes <= self.limits.response_bytes)
                .ok_or_else(|| {
                    McpError::Invalid(format!(
                        "tool list exceeds the {}-byte retained-data limit",
                        self.limits.response_bytes
                    ))
                })?;
            if tools.len().saturating_add(list.len()) > MAX_TOOLS {
                return Err(McpError::Invalid(format!(
                    "tool list exceeds the {MAX_TOOLS}-tool limit"
                )));
            }
            tools.extend(list);
            match page["nextCursor"].as_str() {
                Some(c) if !c.is_empty() => cursor = Some(c.to_owned()),
                _ => break,
            }
        }
        Ok(tools)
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

    /// End the session on the server, if it keeps one.
    pub async fn close(self) {
        let Some(id) = &self.id else { return };
        let mut req = self.http.delete(&self.url).header(SESSION_HEADER, id);
        if let Some((k, v)) = &self.auth {
            req = req.header(k.clone(), v.clone());
        }
        let _ = req.send().await;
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

fn is_answer(message: &Value, id: i64) -> bool {
    message["id"] == json!(id)
        && (message.get("result").is_some() || message.get("error").is_some())
}

async fn read_sse_answer(
    res: &mut reqwest::Response,
    id: i64,
    method: &str,
    limits: TransportLimits,
) -> Result<Value> {
    if declared_too_large(res, limits.response_bytes) {
        return Err(McpError::Invalid(format!(
            "response exceeds the {}-byte limit",
            limits.response_bytes
        )));
    }
    let mut total = 0usize;
    let mut events = 0usize;
    let mut parser = SseParser::new(limits.event_bytes);
    while let Some(chunk) = res
        .chunk()
        .await
        .map_err(|e| McpError::Unreachable(without_url(e)))?
    {
        total = total
            .checked_add(chunk.len())
            .filter(|n| *n <= limits.response_bytes)
            .ok_or_else(|| {
                McpError::Invalid(format!(
                    "response exceeds the {}-byte limit",
                    limits.response_bytes
                ))
            })?;
        for byte in chunk {
            if let Some(data) = parser.push(byte).map_err(McpError::Invalid)? {
                events += 1;
                if events > limits.events_per_response {
                    return Err(McpError::Invalid(format!(
                        "SSE response exceeds the {}-event limit",
                        limits.events_per_response
                    )));
                }
                if let Ok(message) = serde_json::from_slice::<Value>(&data)
                    && is_answer(&message, id)
                {
                    return Ok(message);
                }
            }
        }
    }
    Err(McpError::Invalid(format!("no answer to {method}")))
}

/// An incremental SSE parser with one bounded line and one bounded event.
struct SseParser {
    line: Vec<u8>,
    data: Vec<u8>,
    event_bytes: usize,
    limit: usize,
    saw_data: bool,
}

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
