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

use std::sync::Arc;
use std::time::Duration;

use reqwest::header::{ACCEPT, CONTENT_TYPE, HeaderMap, HeaderName, HeaderValue, WWW_AUTHENTICATE};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use reach::{Blocked, Reach};

pub const PROTOCOL_VERSION: &str = "2025-06-18";
const SESSION_HEADER: &str = "mcp-session-id";
const VERSION_HEADER: &str = "mcp-protocol-version";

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
}

impl McpClient {
    pub fn new(reach: Reach) -> Self {
        let reach = Arc::new(reach);
        Self {
            http: reqwest::Client::builder()
                .connect_timeout(Duration::from_secs(10))
                .timeout(Duration::from_secs(120))
                .redirect(reach.redirects(3))
                .dns_resolver(reach.resolver())
                // A proxy would resolve names where they aren't checked.
                .no_proxy()
                .user_agent(concat!("anastro/", env!("CARGO_PKG_VERSION")))
                .build()
                .expect("http client builds"),
            reach,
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
            let body = res.text().await.unwrap_or_default();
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
        let res = self
            .send(&json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }))
            .await?;
        let sse = res
            .headers()
            .get(CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| v.starts_with("text/event-stream"));
        let text = res
            .text()
            .await
            .map_err(|e| McpError::Unreachable(without_url(e)))?;
        let messages: Vec<Value> = if sse {
            sse_data(&text)
                .filter_map(|d| serde_json::from_str(&d).ok())
                .collect()
        } else {
            match serde_json::from_str(&text) {
                Ok(Value::Array(batch)) => batch,
                Ok(v) => vec![v],
                Err(e) => return Err(McpError::Invalid(e.to_string())),
            }
        };
        let answer = messages
            .into_iter()
            .find(|m| {
                m["id"] == json!(id) && (m.get("result").is_some() || m.get("error").is_some())
            })
            .ok_or_else(|| McpError::Invalid(format!("no answer to {method}")))?;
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
        let mut tools = Vec::new();
        let mut cursor: Option<String> = None;
        for _ in 0..50 {
            let params = match &cursor {
                Some(c) => json!({ "cursor": c }),
                None => json!({}),
            };
            let page = self.request("tools/list", params).await?;
            let list: Vec<Tool> = serde_json::from_value(page["tools"].clone())
                .map_err(|e| McpError::Invalid(format!("tools: {e}")))?;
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
        None => e.without_url().to_string(),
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

/// The `data` of each event in an SSE body.
fn sse_data(body: &str) -> impl Iterator<Item = String> + '_ {
    body.replace("\r\n", "\n")
        .split("\n\n")
        .map(|event| {
            event
                .lines()
                .filter_map(|l| l.strip_prefix("data:"))
                .map(|d| d.strip_prefix(' ').unwrap_or(d))
                .collect::<Vec<_>>()
                .join("\n")
        })
        .filter(|d| !d.is_empty())
        .collect::<Vec<_>>()
        .into_iter()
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
        let events: Vec<String> = sse_data(body).collect();
        assert_eq!(events, vec!["{\"a\":1}", "{\"b\":\n2}"]);
    }
}
