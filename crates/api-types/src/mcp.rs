//! Remote MCP servers (§19.9): the org's servers, users' connections to
//! them, their tools, and the calls threads make. Nothing here carries a
//! credential, but a header value or client secret on its way in.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use time::OffsetDateTime;
use utoipa::ToSchema;
use uuid::Uuid;

/// A server, and where the caller stands with it.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct McpServer {
    pub id: Uuid,
    pub org: Uuid,
    /// Tools are `mcp__<name>__<tool>`.
    pub name: String,
    pub url: String,
    /// `none`, `header`, `user_header` or `oauth`.
    pub auth: String,
    /// The projects that may use it; empty for all of the org's.
    pub projects: Vec<Uuid>,
    /// What the server calls itself.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server_version: Option<String>,
    /// `ready` (no user credential needed), `connected`, `needs_auth` (your
    /// tokens stopped working: connect again) or `not_connected`.
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status_detail: Option<String>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "time::serde::rfc3339::option"
    )]
    pub connected_at: Option<OffsetDateTime>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_by: Option<Uuid>,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
}

/// A static header sent with every request to the server.
#[derive(Clone, Serialize, Deserialize, ToSchema)]
pub struct McpHeader {
    /// `Authorization`, `X-API-Key`, …
    pub name: String,
    pub value: String,
}

impl std::fmt::Debug for McpHeader {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("McpHeader")
            .field("name", &self.name)
            .finish_non_exhaustive()
    }
}

/// `POST /v1/orgs/{org}/mcp-servers`.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct AddMcpServer {
    /// 1–32 lowercase letters, digits and inner dashes.
    pub name: String,
    /// The server's Streamable HTTP or legacy HTTP+SSE endpoint (`https://…`).
    pub url: String,
    /// `none`, `header`, `user_header` or `oauth`; default: `header` with a header, `oauth`
    /// with a client ID or when the server asks for authorization, else
    /// `none`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub header: Option<McpHeader>,
    /// An OAuth client registered by hand; without one `apid` registers
    /// itself (RFC 7591).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_secret: Option<String>,
    /// Projects (IDs or names) that may use it; empty for all.
    #[serde(default)]
    pub projects: Vec<String>,
}

/// `POST /v1/orgs/{org}/mcp-servers/probe`.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct ProbeMcpServer {
    pub url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub header: Option<McpHeader>,
}

/// What a server said to an `initialize`.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct McpProbe {
    /// It answered `initialize` (with the header, if one was given).
    pub reachable: bool,
    /// It answered 401.
    pub auth_required: bool,
    /// Its authorization server was found (§19.9).
    pub oauth: bool,
    /// The authorization server takes dynamic client registration.
    pub registration: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub issuer: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server_version: Option<String>,
    /// A name for it, from what it calls itself or its host.
    pub suggested_name: String,
    /// `none`, `header` or `oauth`: what adding it would use.
    pub suggested_auth: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// `POST /v1/mcp-servers/{id}/connect`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, ToSchema)]
pub struct ConnectMcpServer {
    /// A path on the UI to come back to; default `/settings/mcp`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub return_to: Option<String>,
    /// What started the flow. With the tunnel on (§11.5), the authorization
    /// server redirects to the hooks hostname, which sends this kind of
    /// client back, and the response carries `state` and a `claim` secret for
    /// `POST /v1/mcp/oauth/claim`. Without it, the browser comes back to the
    /// local UI proxy the request came through.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client: Option<crate::integrations::ClientKind>,
}

/// Open this in a browser; the authorization server sends it back to `apid`.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct McpAuthorization {
    pub authorization_url: String,
    /// The redirect URI the authorization server sends the browser to.
    pub redirect_uri: String,
    /// The flow's state, when it comes back through the redirect store.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<String>,
    /// The redirect store's claim secret, likewise.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub claim: Option<String>,
}

/// A connection finished from the redirect store (`POST /v1/mcp/oauth/claim`).
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct McpConnected {
    /// The server's name.
    pub server: String,
}

/// A tool of a server.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct McpTool {
    /// What the model calls it: `mcp__<server>__<tool>`, in
    /// `[a-zA-Z0-9_-]`, at most 64 characters.
    pub name: String,
    pub server: String,
    /// The tool's own name on the server.
    pub tool: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// JSON Schema of its arguments.
    pub input_schema: Value,
    /// MCP's tool annotations (`readOnlyHint`, `destructiveHint`, …).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub annotations: Option<Value>,
}

/// A server whose tools a thread can't use now, and why.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct McpUnavailable {
    pub server: String,
    pub reason: String,
}

/// `GET /v1/threads/{id}/mcp/tools`.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct ThreadMcpTools {
    /// Server names, including servers which offer only resources or prompts.
    #[serde(default)]
    pub servers: Vec<String>,
    pub tools: Vec<McpTool>,
    pub unavailable: Vec<McpUnavailable>,
}

/// `POST /v1/threads/{id}/mcp/call`.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct CallMcpTool {
    pub server: String,
    pub tool: String,
    #[serde(default = "empty_object")]
    pub arguments: Value,
}

fn empty_object() -> Value {
    Value::Object(Default::default())
}

/// A tool's result, as the server sent it (MCP's `CallToolResult`).
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct McpCallResult {
    /// Content blocks: `{type: "text", text}`, `{type: "image", data,
    /// mimeType}`, `{type: "resource", …}`, …
    pub content: Vec<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub structured_content: Option<Value>,
    pub is_error: bool,
}

/// Change a server without replacing its identity. Credentials are kept when omitted.
/// Changing its URL, authentication or OAuth client invalidates existing connections.
#[derive(Debug, Clone, Default, Serialize, Deserialize, ToSchema)]
pub struct UpdateMcpServer {
    pub name: Option<String>,
    pub url: Option<String>,
    pub auth: Option<String>,
    pub header: Option<McpHeader>,
    pub client_id: Option<String>,
    pub client_secret: Option<String>,
    pub projects: Option<Vec<String>>,
}

/// A remote server's human interaction. Only its acting-as user may answer.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct McpInteraction {
    pub id: Uuid,
    pub server: String,
    pub method: String,
    pub params: Value,
}
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct McpInteractionReply {
    /// accept, decline or cancel. Sampling accepts only after reviewing its output.
    pub action: String,
    #[serde(default)]
    pub content: Option<Value>,
}
/// A bounded set of MCP operations, called with the thread's acting-as credential.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct McpRequest {
    pub server: String,
    pub method: String,
    #[serde(default = "empty_object")]
    pub params: Value,
}
