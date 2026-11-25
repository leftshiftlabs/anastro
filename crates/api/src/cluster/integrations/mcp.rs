//! Remote MCP servers (§19.9): the org's servers, users' OAuth connections
//! to them, and the tools threads call through `apid`, which attaches the
//! credential: the org's header, or the acting-as user's token, refreshed
//! here. Credentials are sealed with `integrations/kek` and never leave
//! `apid`.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anastro_api_types::Problem;
use anastro_api_types::integrations::ClaimRedirect;
use anastro_api_types::mcp::{
    AddMcpServer, CallMcpTool, ConnectMcpServer, McpAuthorization, McpCallResult, McpConnected,
    McpHeader, McpProbe, McpServer, McpTool, McpUnavailable, ProbeMcpServer, ThreadMcpTools,
    UpdateMcpServer,
};
use anastro_api_types::redirect::SameOriginPath;
use anastro_db::Db;
use anastro_db::integrations::SealedRow;
use anastro_db::mcp::{self as store, Connection, Server};
use anastro_integrations::mcp::oauth::{self, Client, Discovery, OAuthError};
use anastro_integrations::mcp::reach::Reach;
use anastro_integrations::mcp::{McpClient, McpError, ServerInfo, Tool};
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::{Extension, Json};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use utoipa::IntoParams;
use utoipa_axum::{router::OpenApiRouter, routes};
use uuid::Uuid;

mod interactions;

use super::{Integrations, integrations, new_state, now, state_hash};
use crate::auth::resource::require;
use crate::auth::{Kind, Principal, Resource};
use crate::{ApiError, AppState};

pub fn router() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .merge(interactions::router())
        .routes(routes!(list_mcp_servers, add_mcp_server))
        .routes(routes!(probe_mcp_server))
        .routes(routes!(
            get_mcp_server,
            remove_mcp_server,
            update_mcp_server
        ))
        .routes(routes!(connect_mcp_server))
        .routes(routes!(disconnect_mcp_server, set_mcp_header))
        .routes(routes!(list_mcp_server_tools))
        .routes(routes!(mcp_oauth_callback))
        .routes(routes!(mcp_oauth_claim))
        .routes(routes!(list_thread_mcp_tools))
        .routes(routes!(call_thread_mcp_tool))
}

/// How long a tool list is kept, per server and user.
const TOOLS_TTL: Duration = Duration::from_secs(60);
/// Refresh tokens this close to expiring.
const REFRESH_MARGIN: time::Duration = time::Duration::seconds(60);
const STATE_TTL: time::Duration = time::Duration::minutes(10);
const SETTINGS: &str = "/settings/mcp";

/// Tool lists by server and user (none for servers without user
/// credentials), with when they were listed.
type ToolCache = HashMap<(Uuid, Option<Uuid>), (Instant, Arc<Vec<Tool>>, Arc<AtomicBool>)>;

/// `apid`'s MCP client and its tool lists.
pub struct Mcp {
    client: McpClient,
    /// Plain `http://` servers, for tests and local development.
    allow_http: bool,
    tools: Arc<Mutex<ToolCache>>,
}

impl Mcp {
    pub fn new(allow_http: bool, reach: Reach) -> Self {
        Self {
            client: McpClient::new(reach),
            allow_http,
            tools: Arc::default(),
        }
    }

    fn forget(&self, server: Uuid, user: Option<Uuid>) {
        let mut tools = self.tools.lock().expect("tool cache");
        match user {
            Some(u) => {
                tools.remove(&(server, Some(u)));
            }
            None => tools.retain(|(s, _), _| *s != server),
        }
    }
}

/// A server's sealed settings.
#[derive(Default, Serialize, Deserialize)]
struct ServerSecrets {
    #[serde(default)]
    header: Option<(String, String)>,
    #[serde(default)]
    client_id: Option<String>,
    #[serde(default)]
    client_secret: Option<String>,
}

/// A user's tokens, and what refreshing them takes.
#[derive(Serialize, Deserialize)]
struct Grant {
    access_token: String,
    refresh_token: Option<String>,
    token_endpoint: String,
    /// Where disconnecting revokes them (RFC 7009), when the server has one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    revocation_endpoint: Option<String>,
    client: Client,
    resource: String,
}

/// An authorization in progress.
#[derive(Serialize, Deserialize)]
struct Pending {
    #[serde(default)]
    issuer: Option<String>,
    #[serde(default)]
    require_iss: bool,
    #[serde(default)]
    connection_epoch: i64,
    #[serde(default)]
    server_revision: Vec<u8>,
    verifier: String,
    redirect_uri: String,
    token_endpoint: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    revocation_endpoint: Option<String>,
    client: Client,
    resource: String,
}

/// What the probe found, kept with the server.
#[derive(Default, Serialize, Deserialize)]
struct Probed {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    server_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    server_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    resource_metadata: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    scope: Option<String>,
}

fn server_context(id: Uuid) -> String {
    format!("mcp_server:{id}")
}

fn client_context(server: Uuid, redirect_uri: &str) -> String {
    format!("mcp_client:{server}:{redirect_uri}")
}

fn connection_context(server: Uuid, user: Uuid) -> String {
    format!("mcp_connection:{server}:{user}")
}

fn state_context(server: Uuid, user: Uuid) -> String {
    format!("mcp_state:{server}:{user}")
}

fn bad(detail: impl Into<String>) -> ApiError {
    ApiError::new(StatusCode::BAD_REQUEST, detail)
}

fn needs_connection(s: &Server) -> ApiError {
    ApiError::new(
        StatusCode::CONFLICT,
        format!(
            "{} needs your authorization: connect it in Settings → MCP servers",
            s.name
        ),
    )
}

fn needs_reconnect(s: &Server) -> ApiError {
    ApiError::new(
        StatusCode::CONFLICT,
        format!(
            "{}'s authorization stopped working: reconnect it in Settings → MCP servers",
            s.name
        ),
    )
}

fn upstream(s: &Server, e: impl std::fmt::Display) -> ApiError {
    ApiError::new(StatusCode::BAD_GATEWAY, format!("{}: {e}", s.name))
}

fn user_of(p: &Principal) -> Result<Uuid, ApiError> {
    p.user()
        .ok_or_else(|| ApiError::new(StatusCode::FORBIDDEN, "only users do this"))
}

fn check_name(name: &str) -> Result<(), ApiError> {
    let ok = (1..=32).contains(&name.len())
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        && !name.starts_with('-')
        && !name.ends_with('-');
    if ok {
        Ok(())
    } else {
        Err(bad(
            "name must be 1-32 lowercase letters, digits and inner dashes",
        ))
    }
}

fn check_url(mcp: &Mcp, url: &str) -> Result<String, ApiError> {
    let url = url.trim();
    let parsed = url::Url::parse(url).map_err(|_| bad("url must be an https:// URL"))?;
    let ok = parsed.scheme() == "https" || mcp.allow_http && parsed.scheme() == "http";
    if !ok || parsed.host_str().is_none() || parsed.fragment().is_some() {
        return Err(bad("url must be an https:// URL"));
    }
    Ok(url.to_owned())
}

fn check_header(h: &McpHeader) -> Result<(String, String), ApiError> {
    let name = h.name.trim();
    if axum::http::HeaderName::from_bytes(name.as_bytes()).is_err()
        || HeaderValue::from_str(&h.value).is_err()
        || h.value.is_empty()
        || [
            "host",
            "content-length",
            "content-type",
            "accept",
            "connection",
            "transfer-encoding",
            "mcp-session-id",
            "mcp-protocol-version",
        ]
        .contains(&name.to_ascii_lowercase().as_str())
    {
        return Err(bad("header needs a valid name and a value"));
    }
    Ok((name.to_owned(), h.value.clone()))
}

/// What the model calls a tool: `mcp__<server>__<tool>` in the characters
/// providers take, at most 64 of them.
pub fn tool_name(server: &str, tool: &str) -> String {
    let name: String = format!("mcp__{server}__{tool}")
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .take(64)
        .collect();
    name
}

/// A name for a server: its host's distinctive label, else what it calls
/// itself.
fn suggest_name(url: &str, info: Option<&ServerInfo>) -> String {
    let slug = |s: &str| {
        let mut out = String::new();
        for c in s.to_ascii_lowercase().chars() {
            if c.is_ascii_alphanumeric() {
                out.push(c);
            } else if !out.ends_with('-') && !out.is_empty() {
                out.push('-');
            }
        }
        let out: String = out.trim_end_matches('-').chars().take(32).collect();
        out.trim_end_matches('-').to_owned()
    };
    let host = url::Url::parse(url)
        .ok()
        .and_then(|u| u.host_str().map(str::to_owned))
        .filter(|h| h.contains(|c: char| c.is_ascii_alphabetic()) && h != "localhost");
    let from_host = host.and_then(|h| {
        let labels: Vec<&str> = h.split('.').collect();
        let skip = ["mcp", "www", "api", "app"];
        labels
            .iter()
            .take(labels.len().saturating_sub(1).max(1))
            .find(|l| !skip.contains(l))
            .map(|l| slug(l))
    });
    from_host
        .filter(|s| !s.is_empty())
        .or_else(|| info.and_then(|i| i.name.as_deref()).map(slug))
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "mcp".into())
}

impl Integrations {
    fn open_row<T: serde::de::DeserializeOwned>(
        &self,
        org: Uuid,
        context: &str,
        row: (&[u8], &[u8]),
    ) -> Result<T, ApiError> {
        self.open(org, context, row.0, row.1)
    }

    fn server_secrets(&self, s: &Server) -> Result<ServerSecrets, ApiError> {
        self.open_row(
            s.org_id,
            &server_context(s.id),
            (&s.wrapped_dek, &s.ciphertext),
        )
    }

    /// The credential to call `s` with, for `user`.
    async fn credential(
        &self,
        db: &Db,
        s: &Server,
        user: Option<Uuid>,
    ) -> Result<Credential, ApiError> {
        match s.auth.as_str() {
            "header" => {
                let (name, value) = self
                    .server_secrets(s)?
                    .header
                    .ok_or_else(|| upstream(s, "its header is missing"))?;
                Ok(Credential::Header(name, value))
            }
            "user_header" => {
                let user = user.ok_or_else(|| needs_connection(s))?;
                let c = store::connection_for_server(db, s, user)
                    .await?
                    .ok_or_else(|| needs_connection(s))?;
                if c.status != "connected" {
                    return Err(needs_reconnect(s));
                }
                let h: McpHeader = self.open_row(
                    s.org_id,
                    &connection_context(s.id, user),
                    (&c.wrapped_dek, &c.ciphertext),
                )?;
                let (n, v) = check_header(&h)?;
                Ok(Credential::Header(n, v))
            }
            "oauth" => {
                let user = user.ok_or_else(|| needs_connection(s))?;
                let c = store::connection_for_server(db, s, user)
                    .await?
                    .ok_or_else(|| needs_connection(s))?;
                if c.status != "connected" {
                    return Err(needs_reconnect(s));
                }
                if c.expires_at.is_some_and(|e| e - REFRESH_MARGIN < now()) {
                    return self.refresh(db, s, user, &c.ciphertext).await;
                }
                let g: Grant = self.open_row(
                    s.org_id,
                    &connection_context(s.id, user),
                    (&c.wrapped_dek, &c.ciphertext),
                )?;
                Ok(Credential::Bearer(g.access_token, c.ciphertext))
            }
            _ => Ok(Credential::None),
        }
    }

    /// Refresh `user`'s tokens for `s`, one node at a time; `seen` is the
    /// sealed grant the caller found, so a refresh another node made
    /// meanwhile is taken instead of made again.
    async fn refresh(
        &self,
        db: &Db,
        s: &Server,
        user: Uuid,
        seen: &[u8],
    ) -> Result<Credential, ApiError> {
        let context = connection_context(s.id, user);
        let mut conn = db.write().await?;
        let mut tx = conn.begin().await?;
        let current: Option<Vec<u8>> = sqlx::query_scalar(
            "select ciphertext from integrations.mcp_servers where id=$1 for share",
        )
        .bind(s.id)
        .fetch_optional(&mut *tx)
        .await?;
        if current.as_deref() != Some(s.ciphertext.as_slice()) {
            return Err(needs_reconnect(s));
        }
        store::lock_connection(&mut tx, s.id, user).await?;
        let c = store::connection_in(&mut tx, s.id, user)
            .await?
            .ok_or_else(|| needs_connection(s))?;
        if c.status != "connected" {
            return Err(needs_reconnect(s));
        }
        let g: Grant = self.open_row(s.org_id, &context, (&c.wrapped_dek, &c.ciphertext))?;
        if c.ciphertext != seen {
            tx.commit().await?;
            return Ok(Credential::Bearer(g.access_token, c.ciphertext));
        }
        let Some(refresh_token) = g.refresh_token.clone() else {
            store::needs_auth(&mut tx, s.id, user, s.org_id, "the token expired").await?;
            tx.commit().await?;
            self.mcp.forget(s.id, Some(user));
            return Err(needs_reconnect(s));
        };
        match self
            .mcp
            .client
            .refresh(&g.token_endpoint, &g.client, &refresh_token, &g.resource)
            .await
        {
            Ok(t) => {
                let grant = Grant {
                    access_token: t.access_token,
                    refresh_token: t.refresh_token.or(g.refresh_token),
                    ..g
                };
                let sealed = self.seal(s.org_id, &context, &grant);
                let row = Connection {
                    server_id: s.id,
                    user_id: user,
                    status: "connected".into(),
                    status_detail: None,
                    wrapped_dek: sealed.wrapped_dek,
                    ciphertext: sealed.ciphertext,
                    expires_at: t.expires_in.map(|e| now() + time::Duration::seconds(e)),
                    scope: t.scope.or(c.scope),
                    connected_at: c.connected_at,
                    updated_at: now(),
                };
                store::save_tokens(&mut tx, &row, s.org_id, false).await?;
                tx.commit().await?;
                tracing::info!(server = %s.id, %user, "refreshed MCP tokens");
                Ok(Credential::Bearer(grant.access_token, row.ciphertext))
            }
            Err(OAuthError::Rejected(e)) => {
                store::needs_auth(&mut tx, s.id, user, s.org_id, &e).await?;
                tx.commit().await?;
                self.mcp.forget(s.id, Some(user));
                tracing::info!(server = %s.id, %user, error = e, "MCP refresh refused");
                Err(needs_reconnect(s))
            }
            Err(e) => Err(upstream(s, e)),
        }
    }

    /// List or call, as `user`; a 401 gets one refresh and a second try.
    async fn run_with_handler(
        &self,
        db: &Db,
        s: &Server,
        user: Option<Uuid>,
        op: Op<'_>,
        handler: Option<anastro_integrations::mcp::RequestHandler>,
    ) -> Result<Out, ApiError> {
        let mut retried = false;
        loop {
            let cred = self.credential(db, s, user).await?;
            let bearer;
            let auth = match &cred {
                Credential::None => None,
                Credential::Header(n, v) => Some((n.as_str(), v.as_str())),
                Credential::Bearer(t, _) => {
                    bearer = format!("Bearer {t}");
                    Some(("Authorization", bearer.as_str()))
                }
            };
            let result = async {
                let mut session = self
                    .mcp
                    .client
                    .connect_with_handler(&s.url, auth, handler.clone())
                    .await?;
                let out = match &op {
                    Op::List => Out::Tools(session.list_tools().await?, Arc::default()),
                    Op::Request(method, params) => {
                        Out::Result(session.request(method, (*params).clone()).await?)
                    }
                    Op::Call(tool, args) => {
                        Out::Result(session.call_tool(tool, (*args).clone()).await?)
                    }
                };
                if session.catalog_changed() {
                    self.mcp.forget(
                        s.id,
                        if matches!(s.auth.as_str(), "oauth" | "user_header") {
                            user
                        } else {
                            None
                        },
                    );
                }
                if let Out::Tools(_, invalidated) = &out {
                    invalidated.store(session.catalog_changed(), Ordering::Relaxed);
                    let invalidated = invalidated.clone();
                    let cache = self.mcp.tools.clone();
                    let key = (
                        s.id,
                        matches!(s.auth.as_str(), "oauth" | "user_header")
                            .then_some(user)
                            .flatten(),
                    );
                    tokio::spawn(session.watch_tools(move || {
                        // The notification may arrive before tools() inserts this list.
                        invalidated.store(true, Ordering::Relaxed);
                        cache.lock().expect("tool cache").remove(&key);
                    }));
                } else {
                    session.close().await;
                }
                Ok::<_, McpError>(out)
            }
            .await;
            match (result, &cred, user) {
                (Ok(out), _, _) => return Ok(out),
                (Err(McpError::Unauthorized { .. }), Credential::Bearer(_, seen), Some(u)) => {
                    if !retried {
                        retried = true;
                        self.refresh(db, s, u, seen).await?;
                        continue;
                    }
                    let mut conn = db.write().await?;
                    store::needs_auth(&mut conn, s.id, u, s.org_id, "the server refused the token")
                        .await?;
                    self.mcp.forget(s.id, Some(u));
                    return Err(needs_reconnect(s));
                }
                (Err(McpError::Unauthorized { .. }), Credential::Header(..), Some(user))
                    if s.auth == "user_header" =>
                {
                    let mut conn = db.write().await?;
                    store::needs_auth(
                        &mut conn,
                        s.id,
                        user,
                        s.org_id,
                        "the server refused your header",
                    )
                    .await?;
                    self.mcp.forget(s.id, Some(user));
                    return Err(needs_reconnect(s));
                }
                (Err(McpError::Unauthorized { .. }), Credential::Header(..), _) => {
                    return Err(upstream(s, "the server refused the org's header"));
                }
                (Err(McpError::Unauthorized { .. }), _, _) => {
                    return Err(upstream(s, "the server asks for authorization"));
                }
                (Err(e), _, _) => return Err(upstream(s, e)),
            }
        }
    }

    async fn run(
        &self,
        db: &Db,
        s: &Server,
        user: Option<Uuid>,
        op: Op<'_>,
    ) -> Result<Out, ApiError> {
        self.run_with_handler(db, s, user, op, None).await
    }

    async fn tools(
        &self,
        db: &Db,
        s: &Server,
        user: Option<Uuid>,
    ) -> Result<Arc<Vec<Tool>>, ApiError> {
        let key = (
            s.id,
            matches!(s.auth.as_str(), "oauth" | "user_header")
                .then_some(user)
                .flatten(),
        );
        if let Some((at, tools, invalidated)) = self.mcp.tools.lock().expect("tool cache").get(&key)
            && at.elapsed() < TOOLS_TTL
            && !invalidated.load(Ordering::Relaxed)
        {
            return Ok(tools.clone());
        }
        let Out::Tools(list, invalidated) = self.run(db, s, user, Op::List).await? else {
            unreachable!("a list lists");
        };
        let list = Arc::new(list);
        self.mcp
            .tools
            .lock()
            .expect("tool cache")
            .insert(key, (Instant::now(), list.clone(), invalidated));
        Ok(list)
    }

    async fn probe(&self, url: &str, header: Option<&(String, String)>) -> ProbeOutcome {
        let auth = header.map(|(n, v)| (n.as_str(), v.as_str()));
        match self.mcp.client.connect(url, auth).await {
            Ok(session) => {
                let info = session.info.clone();
                session.close().await;
                ProbeOutcome::Ok(info)
            }
            Err(McpError::Unauthorized {
                resource_metadata,
                scope,
            }) => {
                let d = self
                    .mcp
                    .client
                    .discover(url, resource_metadata.as_deref(), scope.as_deref())
                    .await;
                ProbeOutcome::Unauthorized {
                    resource_metadata,
                    scope,
                    discovery: d.map_err(|e| e.to_string()),
                }
            }
            Err(e) => ProbeOutcome::Failed(e.to_string()),
        }
    }
}

enum Credential {
    None,
    Header(String, String),
    /// The access token, and the sealed grant it came from.
    Bearer(String, Vec<u8>),
}

enum Op<'a> {
    List,
    Call(&'a str, &'a Value),
    Request(&'a str, &'a Value),
}

enum Out {
    Tools(Vec<Tool>, Arc<AtomicBool>),
    Result(Value),
}

enum ProbeOutcome {
    Ok(ServerInfo),
    Unauthorized {
        resource_metadata: Option<String>,
        scope: Option<String>,
        discovery: Result<Discovery, String>,
    },
    Failed(String),
}

fn view(s: &Server, c: Option<&Connection>) -> McpServer {
    let probed: Probed = serde_json::from_value(s.probe.clone()).unwrap_or_default();
    let (status, detail, at) = match (s.auth.as_str(), c) {
        ("oauth" | "user_header", Some(c)) => (
            c.status.clone(),
            c.status_detail.clone(),
            Some(c.connected_at),
        ),
        ("oauth" | "user_header", None) => ("not_connected".into(), None, None),
        _ => ("ready".into(), None, None),
    };
    McpServer {
        id: s.id,
        org: s.org_id,
        name: s.name.clone(),
        url: s.url.clone(),
        auth: s.auth.clone(),
        projects: s.projects.clone(),
        server_name: probed.server_name,
        server_version: probed.server_version,
        status,
        status_detail: detail,
        connected_at: at,
        created_by: s.created_by,
        created_at: s.created_at,
    }
}

fn tool_view(server: &str, t: &Tool) -> McpTool {
    McpTool {
        name: tool_name(server, &t.name),
        server: server.to_owned(),
        tool: t.name.clone(),
        title: t.title.clone(),
        description: t.description.clone(),
        input_schema: t.input_schema.clone(),
        annotations: t.annotations.clone(),
    }
}

/// A server in an org the caller has `role` in.
async fn server_for(
    db: &Db,
    principal: &Principal,
    id: Uuid,
    role: &str,
) -> Result<Server, ApiError> {
    let missing = || ApiError::new(StatusCode::NOT_FOUND, "no such MCP server");
    let s = store::server(db, id).await?.ok_or_else(missing)?;
    match require(db, principal, Kind::Org, &s.org_id.to_string(), role).await {
        Ok(_) => Ok(s),
        Err(e) if e.status == StatusCode::FORBIDDEN && role != "org:viewer" => {
            match require(
                db,
                principal,
                Kind::Org,
                &s.org_id.to_string(),
                "org:viewer",
            )
            .await
            {
                Ok(_) => Err(e),
                Err(_) => Err(missing()),
            }
        }
        Err(_) => Err(missing()),
    }
}

/// The org's MCP servers, with your status on each.
#[utoipa::path(
    get,
    path = "/v1/orgs/{org}/mcp-servers",
    tag = "mcp",
    operation_id = "list_mcp_servers",
    extensions(
        ("x-roles" = json!(["org:viewer"])),
        ("x-resource" = json!({ "kind": "org", "path": "org" })),
    ),
    params(("org" = String, Path, description = "The org's ID or name")),
    responses((status = 200, body = Vec<McpServer>), (status = 503, body = Problem))
)]
async fn list_mcp_servers(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Extension(resource): Extension<Resource>,
) -> Result<Json<Vec<McpServer>>, ApiError> {
    let (_, db) = integrations(&state)?;
    let servers = store::servers(db, resource.id).await?;
    let ids: Vec<Uuid> = servers.iter().map(|s| s.id).collect();
    let conns = match principal.user() {
        Some(u) => store::connections(db, u, &ids).await?,
        None => Vec::new(),
    };
    Ok(Json(
        servers
            .iter()
            .map(|s| view(s, conns.iter().find(|c| c.server_id == s.id)))
            .collect(),
    ))
}

/// What a server answers to an `initialize`, before adding it.
#[utoipa::path(
    post,
    path = "/v1/orgs/{org}/mcp-servers/probe",
    tag = "mcp",
    operation_id = "probe_mcp_server",
    extensions(
        ("x-roles" = json!(["org:admin"])),
        ("x-resource" = json!({ "kind": "org", "path": "org" })),
    ),
    params(("org" = String, Path, description = "The org's ID or name")),
    request_body = ProbeMcpServer,
    responses((status = 200, body = McpProbe), (status = 400, body = Problem))
)]
async fn probe_mcp_server(
    State(state): State<AppState>,
    Json(req): Json<ProbeMcpServer>,
) -> Result<Json<McpProbe>, ApiError> {
    let (i, _) = integrations(&state)?;
    let url = check_url(&i.mcp, &req.url)?;
    let header = req.header.as_ref().map(check_header).transpose()?;
    let mut p = McpProbe {
        reachable: false,
        auth_required: false,
        oauth: false,
        registration: false,
        issuer: None,
        server_name: None,
        server_version: None,
        suggested_name: suggest_name(&url, None),
        suggested_auth: if header.is_some() { "header" } else { "none" }.into(),
        error: None,
    };
    match i.probe(&url, header.as_ref()).await {
        ProbeOutcome::Ok(info) => {
            p.reachable = true;
            p.suggested_name = suggest_name(&url, Some(&info));
            p.server_name = info.name;
            p.server_version = info.version;
        }
        ProbeOutcome::Unauthorized { discovery, .. } => {
            p.auth_required = true;
            match discovery {
                Ok(d) => {
                    p.oauth = true;
                    p.registration = d.server.registration_endpoint.is_some();
                    p.issuer = Some(d.server.issuer);
                    if header.is_none() {
                        p.suggested_auth = "oauth".into();
                    }
                }
                Err(e) => p.error = Some(e),
            }
            if header.is_some() {
                p.error = Some("the server refused the header".into());
            }
        }
        ProbeOutcome::Failed(e) => p.error = Some(e),
    }
    Ok(Json(p))
}

/// Add a server to the org (§19.9). It's probed first: it must answer, with
/// the header if one is given, or describe its OAuth.
#[utoipa::path(
    post,
    path = "/v1/orgs/{org}/mcp-servers",
    tag = "mcp",
    operation_id = "add_mcp_server",
    extensions(
        ("x-roles" = json!(["org:admin"])),
        ("x-resource" = json!({ "kind": "org", "path": "org" })),
    ),
    params(("org" = String, Path, description = "The org's ID or name")),
    request_body = AddMcpServer,
    responses(
        (status = 201, body = McpServer),
        (status = 400, body = Problem),
        (status = 409, description = "The org has a server by that name", body = Problem),
    )
)]
async fn add_mcp_server(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Extension(resource): Extension<Resource>,
    Json(req): Json<AddMcpServer>,
) -> Result<(StatusCode, Json<McpServer>), ApiError> {
    let (i, db) = integrations(&state)?;
    check_name(&req.name)?;
    let url = check_url(&i.mcp, &req.url)?;
    let header = req.header.as_ref().map(check_header).transpose()?;
    let client_id = req
        .client_id
        .as_deref()
        .map(str::trim)
        .filter(|c| !c.is_empty())
        .map(str::to_owned);
    let mut projects = Vec::new();
    for p in &req.projects {
        projects.push(
            store::org_project(db, resource.id, p)
                .await?
                .ok_or_else(|| bad(format!("no project {p} in this org")))?,
        );
    }
    let probe = i.probe(&url, header.as_ref()).await;
    let auth = match req.auth.as_deref() {
        Some(a @ ("none" | "header" | "user_header" | "oauth")) => a,
        Some(_) => return Err(bad("auth is none, header, user_header or oauth")),
        None if header.is_some() => "header",
        None if client_id.is_some() => "oauth",
        None if matches!(probe, ProbeOutcome::Unauthorized { .. }) => "oauth",
        None => "none",
    };
    let mut probed = Probed::default();
    match (auth, probe) {
        ("header", _) if header.is_none() => return Err(bad("auth header needs a header")),
        ("oauth", _) if header.is_some() => return Err(bad("an OAuth server takes no header")),
        (_, ProbeOutcome::Ok(info)) => {
            if auth == "oauth" && client_id.is_none() {
                return Err(bad(
                    "the server answers without authorization: add it with auth none",
                ));
            }
            probed.server_name = info.name;
            probed.server_version = info.version;
        }
        (
            "oauth",
            ProbeOutcome::Unauthorized {
                resource_metadata,
                scope,
                discovery,
            },
        ) => {
            let d = discovery.map_err(bad)?;
            if d.server.registration_endpoint.is_none() && client_id.is_none() {
                return Err(bad(
                    "its authorization server takes no client registration: give a client_id",
                ));
            }
            probed.resource_metadata = resource_metadata;
            probed.scope = scope;
        }
        ("user_header", ProbeOutcome::Unauthorized { .. }) => {}
        ("header", ProbeOutcome::Unauthorized { .. }) => {
            return Err(bad("the server refused the header"));
        }
        (_, ProbeOutcome::Unauthorized { .. }) => {
            return Err(bad(
                "the server asks for authorization: add it with OAuth or a header",
            ));
        }
        (_, ProbeOutcome::Failed(e)) => return Err(bad(e)),
    }
    let id = Uuid::now_v7();
    let secrets = ServerSecrets {
        header: if auth == "user_header" { None } else { header },
        client_id,
        client_secret: req.client_secret.filter(|s| !s.is_empty()),
    };
    let sealed = i.seal(resource.id, &server_context(id), &secrets);
    let s = Server {
        id,
        org_id: resource.id,
        name: req.name,
        url,
        auth: auth.into(),
        projects,
        wrapped_dek: sealed.wrapped_dek,
        ciphertext: sealed.ciphertext,
        probe: serde_json::to_value(&probed).expect("probe serializes"),
        created_by: principal.user(),
        created_at: now(),
    };
    let Some(s) = store::add_server(db, &s).await? else {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            format!("the org already has an MCP server named {}", s.name),
        ));
    };
    tracing::info!(server = %s.id, name = s.name, auth = s.auth, "added an MCP server");
    Ok((StatusCode::CREATED, Json(view(&s, None))))
}

/// A server, with your status on it.
#[utoipa::path(
    get,
    path = "/v1/mcp-servers/{id}",
    tag = "mcp",
    operation_id = "get_mcp_server",
    extensions(("x-roles" = json!(["authenticated"]))),
    params(("id" = Uuid, Path)),
    responses((status = 200, body = McpServer), (status = 404, body = Problem))
)]
async fn get_mcp_server(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Path(id): Path<Uuid>,
) -> Result<Json<McpServer>, ApiError> {
    let (_, db) = integrations(&state)?;
    let s = server_for(db, &principal, id, "org:viewer").await?;
    let c = match principal.user() {
        Some(u) => store::connection(db, s.id, u).await?,
        None => None,
    };
    Ok(Json(view(&s, c.as_ref())))
}

/// Remove a server, and everyone's connection to it (org admins).
#[utoipa::path(
    delete,
    path = "/v1/mcp-servers/{id}",
    tag = "mcp",
    operation_id = "remove_mcp_server",
    extensions(("x-roles" = json!(["authenticated"]))),
    params(("id" = Uuid, Path)),
    responses((status = 204), (status = 403, body = Problem), (status = 404, body = Problem))
)]
async fn remove_mcp_server(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Path(id): Path<Uuid>,
) -> Result<StatusCode, ApiError> {
    let (i, db) = integrations(&state)?;
    let s = server_for(db, &principal, id, "org:admin").await?;
    let grants = store::remove_server(db, s.id, principal.user()).await?;
    i.revoke_connections(&s, grants).await;
    i.mcp.forget(s.id, None);
    Ok(StatusCode::NO_CONTENT)
}

/// The callback at the UI the request came through: the local UI proxy of
/// `anastroctl ui` or an app, which only an enrolled device fronts.
fn redirect_uri(headers: &HeaderMap, principal: &Principal) -> Result<String, ApiError> {
    let origin = crate::auth::settings::local_ui_origin(headers, principal.trusted_local_ui())
        .map_err(|_| bad("connect from the UI: `anastroctl ui` or the desktop app"))?;
    Ok(format!(
        "{}/v1/mcp/oauth/callback",
        origin.origin().ascii_serialization()
    ))
}

/// A path on the UI, so the callback can't redirect anywhere else.
fn return_path(to: &str) -> Result<SameOriginPath, ApiError> {
    SameOriginPath::parse(to).ok_or_else(|| bad("return_to must be a path on the UI"))
}

/// Start connecting your account (§19.9): the authorization server's page
/// to open, which sends the browser back to `apid`'s callback.
#[utoipa::path(
    post,
    path = "/v1/mcp-servers/{id}/connect",
    tag = "mcp",
    operation_id = "connect_mcp_server",
    extensions(("x-roles" = json!(["authenticated"]))),
    params(("id" = Uuid, Path)),
    request_body = ConnectMcpServer,
    responses(
        (status = 200, body = McpAuthorization),
        (status = 400, body = Problem),
        (status = 404, body = Problem),
        (status = 502, body = Problem),
    )
)]
async fn connect_mcp_server(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
    Json(req): Json<ConnectMcpServer>,
) -> Result<Response, ApiError> {
    let (i, db) = integrations(&state)?;
    let user = user_of(&principal)?;
    let s = server_for(db, &principal, id, "org:viewer").await?;
    if s.auth != "oauth" {
        return Err(bad(format!("{} needs no connection", s.name)));
    }
    let connection_epoch = store::connection_epoch(db, s.id, user).await?;
    let return_to = return_path(req.return_to.as_deref().unwrap_or(SETTINGS))?.into_string();
    let probed: Probed = serde_json::from_value(s.probe.clone()).unwrap_or_default();
    let d = i
        .mcp
        .client
        .discover(
            &s.url,
            probed.resource_metadata.as_deref(),
            probed.scope.as_deref(),
        )
        .await
        .map_err(|e| upstream(&s, e))?;
    // With the tunnel on, an app or anastroctl comes back through the
    // hooks hostname's redirect store and claims over iroh (§11.5); a
    // browser, through the local UI proxy it came from.
    let store_redirect = req.client.and_then(|c| {
        Some((
            c,
            super::redirects::redirect_uri(i.public_url.as_deref(), "connector")?,
        ))
    });
    let base = match &store_redirect {
        Some((_, uri)) => uri.clone(),
        None => redirect_uri(&headers, &principal)?,
    };
    // Distinct redirects prevent authorization-server mix-up even for issuers
    // that do not implement RFC 9207. Manual clients must register this exact URI.
    let mut redirect = url::Url::parse(&base).map_err(|_| bad("invalid redirect URI"))?;
    redirect
        .query_pairs_mut()
        .append_pair("mcp_server", &s.id.to_string())
        .append_pair(
            "mcp_issuer",
            &data_encoding::HEXLOWER.encode(&state_hash(&d.server.issuer)),
        );
    let redirect_uri = redirect.to_string();
    let secrets = i.server_secrets(&s)?;
    let client = match secrets.client_id {
        Some(id) => Client::manual(id, secrets.client_secret),
        None => {
            let context = client_context(s.id, &redirect_uri);
            let known = match store::oauth_client(db, s.id, &redirect_uri).await? {
                Some((issuer, row)) if issuer == d.server.issuer => Some(i.open_row::<Client>(
                    s.org_id,
                    &context,
                    (&row.wrapped_dek, &row.ciphertext),
                )?),
                _ => None,
            };
            match known {
                Some(c) => c,
                None => {
                    let c = i
                        .mcp
                        .client
                        .register(&d.server, &redirect_uri)
                        .await
                        .map_err(|e| upstream(&s, e))?;
                    let sealed: SealedRow = i.seal(s.org_id, &context, &c);
                    store::save_oauth_client(db, s.id, &redirect_uri, &d.server.issuer, &sealed)
                        .await?;
                    c
                }
            }
        }
    };
    let pkce = oauth::pkce();
    let (state_text, hash) = new_state();
    let pending = Pending {
        issuer: Some(d.server.issuer.clone()),
        require_iss: d.server.authorization_response_iss_parameter_supported,
        connection_epoch,
        server_revision: s.ciphertext.clone(),
        verifier: pkce.verifier,
        redirect_uri: redirect_uri.clone(),
        token_endpoint: d.server.token_endpoint.clone(),
        revocation_endpoint: d.server.revocation_endpoint.clone(),
        client: client.clone(),
        resource: d.resource.clone(),
    };
    let sealed = i.seal(s.org_id, &state_context(s.id, user), &pending);
    store::create_state(
        db,
        &hash,
        &store::State {
            server_id: s.id,
            user_id: user,
            return_to: Some(return_to),
            wrapped_dek: sealed.wrapped_dek,
            ciphertext: sealed.ciphertext,
        },
        STATE_TTL,
    )
    .await?;
    let url = oauth::authorize_url(
        &d.server,
        &client.client_id,
        &redirect_uri,
        &state_text,
        &pkce.challenge,
        &d.resource,
        d.scope.as_deref(),
    )
    .map_err(|e| upstream(&s, e))?;
    let (state, claim) = match store_redirect {
        Some((kind, _)) => (
            Some(state_text.clone()),
            Some(super::redirects::start(db, "connector", kind, user, &hash).await?),
        ),
        None => (None, None),
    };
    Ok(Json(McpAuthorization {
        authorization_url: url,
        redirect_uri,
        state,
        claim,
    })
    .into_response())
}

/// Disconnect your account: your tokens for the server are deleted, and
/// revoked at its authorization server when it takes revocations (RFC 7009).
#[utoipa::path(
    delete,
    path = "/v1/mcp-servers/{id}/connection",
    tag = "mcp",
    operation_id = "disconnect_mcp_server",
    extensions(("x-roles" = json!(["authenticated"]))),
    params(("id" = Uuid, Path)),
    responses((status = 204), (status = 404, body = Problem))
)]
async fn disconnect_mcp_server(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Path(id): Path<Uuid>,
) -> Result<StatusCode, ApiError> {
    let (i, db) = integrations(&state)?;
    let user = user_of(&principal)?;
    let s = server_for(db, &principal, id, "org:viewer").await?;
    let grant = store::remove_connection(db, s.id, user, s.org_id)
        .await?
        .and_then(|c| {
            i.open_row::<Grant>(
                s.org_id,
                &connection_context(s.id, user),
                (&c.wrapped_dek, &c.ciphertext),
            )
            .ok()
        });
    i.mcp.forget(s.id, Some(user));
    if let Some(g) = grant {
        i.revoke(&s, g).await;
    }
    Ok(StatusCode::NO_CONTENT)
}

impl Integrations {
    /// Revoke a grant's tokens, the refresh token first (which ends the
    /// access tokens issued from it at most servers). Best effort: they're
    /// already forgotten here.
    async fn revoke(&self, s: &Server, g: Grant) {
        let Some(endpoint) = &g.revocation_endpoint else {
            return;
        };
        let tokens = g
            .refresh_token
            .iter()
            .map(|t| (t, "refresh_token"))
            .chain([(&g.access_token, "access_token")]);
        for (token, hint) in tokens {
            let revoked = tokio::time::timeout(
                Duration::from_secs(10),
                self.mcp
                    .client
                    .revoke(endpoint, &g.client, token, hint, &g.resource),
            )
            .await;
            match revoked {
                Ok(Ok(())) => {}
                Ok(Err(e)) => {
                    tracing::warn!(server = %s.id, error = %e, hint, "revoking an MCP token")
                }
                Err(_) => tracing::warn!(server = %s.id, hint, "revoking an MCP token timed out"),
            }
        }
    }
}

/// The server's tools, as you see them.
#[utoipa::path(
    get,
    path = "/v1/mcp-servers/{id}/tools",
    tag = "mcp",
    operation_id = "list_mcp_server_tools",
    extensions(("x-roles" = json!(["authenticated"]))),
    params(("id" = Uuid, Path)),
    responses(
        (status = 200, body = Vec<McpTool>),
        (status = 404, body = Problem),
        (status = 409, description = "Needs your authorization", body = Problem),
        (status = 502, body = Problem),
    )
)]
async fn list_mcp_server_tools(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Path(id): Path<Uuid>,
) -> Result<Json<Vec<McpTool>>, ApiError> {
    let (i, db) = integrations(&state)?;
    let s = server_for(db, &principal, id, "org:viewer").await?;
    let tools = i.tools(db, &s, principal.user()).await?;
    Ok(Json(tools.iter().map(|t| tool_view(&s.name, t)).collect()))
}

#[derive(Debug, Deserialize, IntoParams)]
struct Callback {
    iss: Option<String>,
    mcp_server: Option<Uuid>,
    mcp_issuer: Option<String>,
    code: Option<String>,
    state: Option<String>,
    error: Option<String>,
}

fn back_to(to: &str, key: &str, value: &str) -> String {
    let to = SameOriginPath::parse(to)
        .or_else(|| SameOriginPath::parse(SETTINGS))
        .expect("static settings path is same-origin");
    let value: String = url::form_urlencoded::byte_serialize(value.as_bytes()).collect();
    to.with_encoded_query(&format!("{key}={value}"))
}

#[cfg(test)]
mod back_to_tests {
    use super::*;

    #[test]
    fn legacy_external_target_falls_back_to_settings() {
        for target in [
            "//attacker.example",
            "/\\attacker.example",
            "/%2fattacker.example",
            "/%252fattacker.example",
            "/a/..//attacker.example",
        ] {
            assert_eq!(
                back_to(target, "mcp_error", "try again"),
                "/settings/mcp?mcp_error=try+again",
                "{target}"
            );
        }
    }

    #[test]
    fn result_query_precedes_a_fragment() {
        assert_eq!(
            back_to("/settings/mcp?tab=tools#server", "mcp_connected", "one"),
            "/settings/mcp?tab=tools&mcp_connected=one#server"
        );
    }
}

/// Where the authorization server sends the browser back. Finishes the
/// connection, then redirects to the UI (with `mcp_error` if it failed).
#[utoipa::path(
    get,
    path = "/v1/mcp/oauth/callback",
    tag = "mcp",
    operation_id = "mcp_oauth_callback",
    extensions(("x-roles" = json!(["public"]))),
    params(Callback),
    responses((status = 303, description = "Back to the UI"))
)]
async fn mcp_oauth_callback(State(state): State<AppState>, Query(q): Query<Callback>) -> Response {
    let to = match finish(&state, &q, None).await {
        Ok((to, name)) => back_to(&to, "mcp_connected", &name),
        Err((to, e)) => back_to(&to, "mcp_error", &e),
    };
    let mut res = (StatusCode::SEE_OTHER, [(header::CACHE_CONTROL, "no-store")]).into_response();
    let h = res.headers_mut();
    h.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    if let Ok(v) = HeaderValue::from_str(&to) {
        h.insert(header::LOCATION, v);
    }
    res
}

/// Finish connecting from the tunnel's redirect store (§11.5): take the
/// authorization server's redirect, which landed on the hooks hostname, with
/// the claim secret `connect` gave you, and exchange its code. 202 until the
/// browser has come back.
#[utoipa::path(
    post,
    path = "/v1/mcp/oauth/claim",
    tag = "mcp",
    operation_id = "mcp_oauth_claim",
    extensions(("x-roles" = json!(["authenticated"]))),
    request_body = ClaimRedirect,
    responses(
        (status = 200, body = McpConnected),
        (status = 202, description = "The authorization server hasn't redirected yet: ask again"),
        (status = 400, body = Problem),
        (status = 404, body = Problem),
        (status = 403, description = "Not the code the browser was given: the redirect is spent", body = Problem),
        (status = 428, description = "The browser came back: send its code as `verifier`", body = Problem),
    )
)]
async fn mcp_oauth_claim(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Json(req): Json<ClaimRedirect>,
) -> Result<Response, ApiError> {
    let (_, db) = integrations(&state)?;
    let user = user_of(&principal)?;
    let landed = match super::redirects::claim(db, &req, user).await? {
        anastro_db::integrations::Claim::Landed(v) => super::redirects::claimed(&v),
        anastro_db::integrations::Claim::Waiting => {
            return Ok(StatusCode::ACCEPTED.into_response());
        }
        anastro_db::integrations::Claim::NeedsVerifier => {
            return Err(super::redirects::needs_verifier());
        }
        anastro_db::integrations::Claim::WrongVerifier => {
            return Err(super::redirects::wrong_verifier());
        }
        anastro_db::integrations::Claim::Unknown => {
            return Err(ApiError::new(
                StatusCode::NOT_FOUND,
                "no such redirect: it expired, was claimed, or isn't yours",
            ));
        }
    };
    let q = Callback {
        iss: landed.params.get("iss").cloned(),
        mcp_server: landed.params.get("mcp_server").and_then(|s| s.parse().ok()),
        mcp_issuer: landed.params.get("mcp_issuer").cloned(),
        code: landed.code,
        state: Some(req.state),
        error: landed.error,
    };
    match finish(&state, &q, Some(user)).await {
        Ok((_, server)) => Ok(Json(McpConnected { server }).into_response()),
        Err((_, e)) => Err(bad(e)),
    }
}

/// The connection's server name and where to go back to, or where to go
/// back to and what went wrong. From the redirect store, `claimant` is who
/// claimed it, who must be who started it.
async fn finish(
    state: &AppState,
    q: &Callback,
    claimant: Option<Uuid>,
) -> Result<(String, String), (String, String)> {
    let home = || SETTINGS.to_owned();
    let fail = |to: &str, e: &str| (to.to_owned(), e.to_owned());
    let (i, db) = integrations(state).map_err(|e| (home(), e.detail.unwrap_or_default()))?;
    let Some(st) = q.state.as_deref() else {
        return Err(fail(
            SETTINGS,
            "the authorization came back without its state",
        ));
    };
    let taken = store::take_state(db, &state_hash(st))
        .await
        .map_err(|_| fail(SETTINGS, "couldn't read the authorization"))?;
    let Some(p) = taken else {
        return Err(fail(
            SETTINGS,
            "that authorization expired or was already used; connect again",
        ));
    };
    let to = p
        .return_to
        .as_deref()
        .and_then(SameOriginPath::parse)
        .map(SameOriginPath::into_string)
        .unwrap_or_else(home);
    if claimant.is_some_and(|u| u != p.user_id) {
        return Err(fail(&to, "that authorization isn't yours; connect again"));
    }
    if let Some(e) = &q.error {
        let e: String = e
            .chars()
            .filter(|c| c.is_ascii_graphic())
            .take(64)
            .collect();
        return Err(fail(&to, &format!("the authorization server said: {e}")));
    }
    let s = store::server(db, p.server_id)
        .await
        .ok()
        .flatten()
        .ok_or_else(|| fail(&to, "the server was removed"))?;
    let pending: Pending = i
        .open_row(
            s.org_id,
            &state_context(s.id, p.user_id),
            (&p.wrapped_dek, &p.ciphertext),
        )
        .map_err(|_| fail(&to, "couldn't read the authorization"))?;
    if s.auth != "oauth"
        || (pending.server_revision.is_empty() && pending.resource != s.url)
        || (!pending.server_revision.is_empty() && pending.server_revision != s.ciphertext)
    {
        return Err(fail(&to, "the server changed; connect again"));
    }
    if let Some(issuer) = &pending.issuer {
        let expected = data_encoding::HEXLOWER.encode(&state_hash(issuer));
        if q.mcp_server != Some(s.id)
            || q.mcp_issuer.as_deref() != Some(expected.as_str())
            || (pending.require_iss && q.iss.is_none())
            || q.iss.as_ref().is_some_and(|actual| actual != issuer)
        {
            return Err(fail(&to, "authorization issuer mismatch; connect again"));
        }
    }
    let t = i
        .mcp
        .client
        .exchange(
            &pending.token_endpoint,
            &pending.client,
            q.code.as_deref().unwrap_or_default(),
            &pending.verifier,
            &pending.redirect_uri,
            &pending.resource,
        )
        .await
        .map_err(|e| fail(&to, &e.to_string()))?;
    let grant = Grant {
        access_token: t.access_token,
        refresh_token: t.refresh_token,
        token_endpoint: pending.token_endpoint,
        revocation_endpoint: pending.revocation_endpoint,
        client: pending.client,
        resource: pending.resource,
    };
    let sealed = i.seal(s.org_id, &connection_context(s.id, p.user_id), &grant);
    let row = Connection {
        server_id: s.id,
        user_id: p.user_id,
        status: "connected".into(),
        status_detail: None,
        wrapped_dek: sealed.wrapped_dek,
        ciphertext: sealed.ciphertext,
        expires_at: t.expires_in.map(|e| now() + time::Duration::seconds(e)),
        scope: t.scope,
        connected_at: now(),
        updated_at: now(),
    };
    if !store::save_connection(db, &s, &row, pending.connection_epoch)
        .await
        .map_err(|_| fail(&to, "couldn't save the connection"))?
    {
        i.revoke(&s, grant).await;
        return Err(fail(&to, "the server changed; connect again"));
    }
    i.mcp.forget(s.id, Some(p.user_id));
    tracing::info!(server = %s.id, user = %p.user_id, "connected an MCP server");
    Ok((to, s.name))
}

/// The thread principal calling for its own thread.
fn own_thread(principal: &Principal, id: Uuid) -> Result<(Uuid, Uuid), ApiError> {
    match principal {
        Principal::Thread {
            id: t,
            project,
            acting_as,
            ..
        } if *t == id => Ok((*project, *acting_as)),
        _ => Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "only the thread's agent uses its MCP tools",
        )),
    }
}

/// The MCP tools a thread can use (§19.9): its project's servers, as its
/// acting-as user, and the servers it can't use now with why.
#[utoipa::path(
    get,
    path = "/v1/threads/{id}/mcp/tools",
    tag = "mcp",
    operation_id = "list_thread_mcp_tools",
    extensions(
        ("x-roles" = json!(["project:editor", "thread"])),
        ("x-resource" = json!({ "kind": "thread", "path": "id" })),
    ),
    params(("id" = Uuid, Path)),
    responses((status = 200, body = ThreadMcpTools), (status = 403, body = Problem))
)]
async fn list_thread_mcp_tools(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Path(id): Path<Uuid>,
) -> Result<Json<ThreadMcpTools>, ApiError> {
    let (project, acting_as) = own_thread(&principal, id)?;
    let (i, db) = integrations(&state)?;
    let servers = store::project_servers(db, project).await?;
    let lists =
        futures::future::join_all(servers.iter().map(|s| i.tools(db, s, Some(acting_as)))).await;
    let mut out = ThreadMcpTools {
        servers: servers.iter().map(|s| s.name.clone()).collect(),
        tools: Vec::new(),
        unavailable: Vec::new(),
    };
    for (s, list) in servers.iter().zip(lists) {
        match list {
            Ok(tools) => out
                .tools
                .extend(tools.iter().map(|t| tool_view(&s.name, t))),
            Err(e) => out.unavailable.push(McpUnavailable {
                server: s.name.clone(),
                reason: e.detail.unwrap_or_default(),
            }),
        }
    }
    let mut seen = std::collections::HashSet::new();
    out.tools.retain(|t| seen.insert(t.name.clone()));
    Ok(Json(out))
}

/// Call one of the thread's MCP tools, as its acting-as user. Audited as
/// `mcp.tool_called`, without the arguments or result.
#[utoipa::path(
    post,
    path = "/v1/threads/{id}/mcp/call",
    tag = "mcp",
    operation_id = "call_thread_mcp_tool",
    extensions(
        ("x-roles" = json!(["project:editor", "thread"])),
        ("x-resource" = json!({ "kind": "thread", "path": "id" })),
    ),
    params(("id" = Uuid, Path)),
    request_body = CallMcpTool,
    responses(
        (status = 200, body = McpCallResult),
        (status = 403, body = Problem),
        (status = 404, body = Problem),
        (status = 409, description = "Needs the acting-as user's authorization", body = Problem),
        (status = 502, body = Problem),
    )
)]
async fn call_thread_mcp_tool(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Path(id): Path<Uuid>,
    Json(req): Json<CallMcpTool>,
) -> Result<Json<McpCallResult>, ApiError> {
    let (project, acting_as) = own_thread(&principal, id)?;
    let (i, db) = integrations(&state)?;
    let s = store::project_servers(db, project)
        .await?
        .into_iter()
        .find(|s| s.name == req.server)
        .ok_or_else(|| {
            ApiError::new(
                StatusCode::NOT_FOUND,
                format!("no MCP server {} in this project", req.server),
            )
        })?;
    let arguments = if req.arguments.is_null() {
        json!({})
    } else {
        req.arguments
    };
    let result = i
        .run_with_handler(
            db,
            &s,
            Some(acting_as),
            Op::Call(&req.tool, &arguments),
            Some(interactions::handler(
                state.clone(),
                s.clone(),
                id,
                acting_as,
            )),
        )
        .await;
    let outcome = match &result {
        Ok(Out::Result(r)) if r["isError"] == json!(true) => "error",
        Ok(_) => "ok",
        Err(_) => "failed",
    };
    if let Err(e) = store::record_call(db, &s, &req.tool, id, acting_as, outcome).await {
        tracing::warn!(error = %e, "recording an MCP call");
    }
    let Out::Result(r) = result? else {
        unreachable!("a call answers");
    };
    Ok(Json(McpCallResult {
        content: r["content"].as_array().cloned().unwrap_or_default(),
        structured_content: r.get("structuredContent").filter(|v| !v.is_null()).cloned(),
        is_error: r["isError"] == json!(true),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_tools_for_providers() {
        assert_eq!(
            tool_name("linear", "create_issue"),
            "mcp__linear__create_issue"
        );
        assert_eq!(
            tool_name("gh", "repo.search/all"),
            "mcp__gh__repo_search_all"
        );
        assert_eq!(tool_name("a", &"x".repeat(100)).len(), 64);
    }

    #[test]
    fn suggests_names() {
        assert_eq!(suggest_name("https://mcp.linear.app/mcp", None), "linear");
        assert_eq!(
            suggest_name("https://api.githubcopilot.com/mcp/", None),
            "githubcopilot"
        );
        assert_eq!(suggest_name("https://mcp.sentry.dev/mcp", None), "sentry");
        let info = ServerInfo {
            name: Some("Fake MCP".into()),
            ..Default::default()
        };
        assert_eq!(
            suggest_name("http://127.0.0.1:9/mcp", Some(&info)),
            "fake-mcp"
        );
        assert_eq!(suggest_name("http://127.0.0.1:9/mcp", None), "mcp");
    }
}

impl Integrations {
    async fn revoke_connections(&self, s: &Server, connections: Vec<Connection>) {
        if s.auth != "oauth" {
            return;
        }
        futures::future::join_all(connections.into_iter().map(|c| async move {
            if let Ok(g) = self.open_row::<Grant>(
                s.org_id,
                &connection_context(s.id, c.user_id),
                (&c.wrapped_dek, &c.ciphertext),
            ) {
                self.revoke(s, g).await;
            }
        }))
        .await;
    }
}

/// Edit a server, keeping its ID and creation metadata. Identity changes discard grants.
#[utoipa::path(patch, path="/v1/mcp-servers/{id}", tag="mcp", operation_id="update_mcp_server",
    extensions(("x-roles" = json!(["authenticated"]))), params(("id"=Uuid, Path)),
    request_body=UpdateMcpServer, responses((status=200, body=McpServer), (status=409, body=Problem)))]
async fn update_mcp_server(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Path(id): Path<Uuid>,
    Json(req): Json<UpdateMcpServer>,
) -> Result<Json<McpServer>, ApiError> {
    let (i, db) = integrations(&state)?;
    let old = server_for(db, &principal, id, "org:admin").await?;
    let mut s = old.clone();
    let mut secrets = if req.url.as_ref().is_some_and(|u| u != &s.url) {
        ServerSecrets::default()
    } else {
        i.server_secrets(&s)?
    };
    let reset = req.url.as_ref().is_some_and(|u| u != &s.url)
        || req.auth.as_ref().is_some_and(|a| a != &s.auth)
        || req.client_id.is_some()
        || req.client_secret.is_some();
    if let Some(name) = req.name {
        check_name(&name)?;
        s.name = name;
    }
    if let Some(url) = req.url {
        s.url = check_url(&i.mcp, &url)?;
    }
    if let Some(auth) = req.auth {
        if !["none", "header", "user_header", "oauth"].contains(&auth.as_str()) {
            return Err(bad("invalid authentication mode"));
        }
        s.auth = auth;
    }
    if let Some(h) = req.header {
        secrets.header = Some(check_header(&h)?);
    }
    if let Some(c) = req.client_id {
        secrets.client_id = (!c.is_empty()).then_some(c);
    }
    if let Some(c) = req.client_secret {
        secrets.client_secret = (!c.is_empty()).then_some(c);
    }
    if s.auth != "header" {
        secrets.header = None;
    }
    if s.auth != "oauth" {
        secrets.client_id = None;
        secrets.client_secret = None;
    }
    if s.auth == "header" && secrets.header.is_none() {
        return Err(bad("a shared header is required"));
    }
    if let Some(projects) = req.projects {
        s.projects.clear();
        for p in projects {
            s.projects.push(
                store::org_project(db, s.org_id, &p)
                    .await?
                    .ok_or_else(|| bad(format!("no project {p} in this org")))?,
            );
        }
    }
    // Probe changes before committing them; never send an old credential to a new host.
    if reset || secrets.header != i.server_secrets(&old)?.header {
        match i.probe(&s.url, secrets.header.as_ref()).await {
            ProbeOutcome::Ok(info) => {
                s.probe = json!({"server_name":info.name,"server_version":info.version});
            }
            ProbeOutcome::Unauthorized { discovery, .. } if s.auth == "oauth" => {
                let d = discovery.map_err(bad)?;
                if d.server.registration_endpoint.is_none() && secrets.client_id.is_none() {
                    return Err(bad(
                        "its authorization server requires a registered client_id",
                    ));
                }
                s.probe = json!({});
            }
            ProbeOutcome::Unauthorized { .. } if s.auth == "user_header" => {
                s.probe = json!({});
            }
            ProbeOutcome::Unauthorized { .. } => {
                return Err(bad("the server refused authentication"));
            }
            ProbeOutcome::Failed(e) => return Err(bad(e)),
        }
    }
    let sealed = i.seal(s.org_id, &server_context(s.id), &secrets);
    s.wrapped_dek = sealed.wrapped_dek;
    s.ciphertext = sealed.ciphertext;
    let grants = match store::update_server(db, &old, &s, reset, principal.user()).await {
        Ok(Some(grants)) => grants,
        Ok(None) => {
            return Err(ApiError::new(
                StatusCode::CONFLICT,
                "server changed while editing; reload it",
            ));
        }
        Err(e)
            if e.as_database_error()
                .is_some_and(|e| e.is_unique_violation()) =>
        {
            return Err(ApiError::new(
                StatusCode::CONFLICT,
                "a server has that name",
            ));
        }
        Err(e) => return Err(e.into()),
    };
    i.mcp.forget(s.id, None);
    i.revoke_connections(&old, grants).await;
    let c = match principal.user() {
        Some(u) => store::connection(db, s.id, u).await?,
        None => None,
    };
    Ok(Json(view(&s, c.as_ref())))
}

/// Store only the caller's header. A thread cannot set credentials for its acting-as user.
#[utoipa::path(put, path="/v1/mcp-servers/{id}/connection", tag="mcp", operation_id="set_mcp_header",
    extensions(("x-roles" = json!(["authenticated"]))), params(("id"=Uuid, Path)),
    request_body=McpHeader, responses((status=204), (status=400, body=Problem)))]
async fn set_mcp_header(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Path(id): Path<Uuid>,
    Json(h): Json<McpHeader>,
) -> Result<StatusCode, ApiError> {
    let (i, db) = integrations(&state)?;
    let user = user_of(&principal)?;
    let s = server_for(db, &principal, id, "org:viewer").await?;
    if s.auth != "user_header" {
        return Err(bad("this server does not take per-user headers"));
    }
    let connection_epoch = store::connection_epoch(db, s.id, user).await?;
    let header = check_header(&h)?;
    match i.probe(&s.url, Some(&header)).await {
        ProbeOutcome::Ok(_) => {}
        _ => return Err(bad("the server did not accept your header")),
    }
    let sealed = i.seal(s.org_id, &connection_context(s.id, user), &h);
    let c = Connection {
        server_id: s.id,
        user_id: user,
        status: "connected".into(),
        status_detail: None,
        wrapped_dek: sealed.wrapped_dek,
        ciphertext: sealed.ciphertext,
        expires_at: None,
        scope: None,
        connected_at: now(),
        updated_at: now(),
    };
    if !store::save_connection(db, &s, &c, connection_epoch).await? {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "server changed while checking your header; try again",
        ));
    }
    i.mcp.forget(s.id, Some(user));
    Ok(StatusCode::NO_CONTENT)
}
