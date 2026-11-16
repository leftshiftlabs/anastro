//! Who is calling, and whether they may (§18.5). One layer in front of every
//! operation, on both transports.

pub mod access;
pub mod admission;
pub(crate) mod live;
pub mod oidc;
pub mod policy;
pub mod resource;
pub mod session;
pub mod token;
pub mod web;

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use anastro_db::Db;
use anastro_db::auth::Identity;
use anastro_iroh_transport::{EndpointId, EndpointSet, Peer};
use axum::body::Body;
use axum::extract::{FromRequestParts, MatchedPath, RawPathParams, Request, State};
use axum::http::{HeaderValue, Method, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use tokio::sync::watch;
use uuid::Uuid;

use crate::ApiError;
pub use policy::Policies;
use policy::{ResourceSpec, Scope, Source};
pub use resource::{Access, Kind, Resource};

/// What an API token narrows its owner to (§18.2): some projects (None:
/// wherever the owner reaches) and some operations (empty: all of them).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TokenGrant {
    pub id: Uuid,
    pub projects: Option<Vec<Uuid>>,
    pub scopes: Vec<String>,
}

impl TokenGrant {
    /// Whether the token reaches `project` (None: something outside every
    /// project, which a project-scoped token doesn't).
    pub fn reaches(&self, project: Option<Uuid>) -> bool {
        match (&self.projects, project) {
            (None, _) => true,
            (Some(ps), Some(p)) => ps.contains(&p),
            (Some(_), None) => false,
        }
    }

    /// Whether the token's scopes include `operation` (`read`: any `GET`
    /// that isn't a WebSocket upgrade, which a terminal is).
    pub fn allows(&self, operation: &str, method: &Method, upgrade: bool) -> bool {
        let read = matches!(*method, Method::GET | Method::HEAD) && !upgrade;
        self.scopes.is_empty()
            || self
                .scopes
                .iter()
                .any(|s| s == operation || (s == token::READ_SCOPE && read))
    }
}

/// The authenticated caller, available to handlers as `Extension<Principal>`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Principal {
    /// No credential: plain HTTP without a session or token, or an iroh peer
    /// that isn't enrolled (only reachable with `--iroh-allow-any`).
    Anonymous,
    User {
        id: Uuid,
        name: String,
        cluster_role: Option<String>,
        /// The device key this request came from, `session:<id>` for a
        /// web session, or `token:<id>` for an API token (§18.2).
        device: String,
        /// The API token it came with, which narrows what it reaches.
        token: Option<Arc<TokenGrant>>,
    },
    /// A service account, by one of its short-lived tokens or an API token
    /// (§18.4). Belongs to `org`, or to `project` in it, with `role` there.
    ServiceAccount {
        id: Uuid,
        name: String,
        org: Uuid,
        project: Option<Uuid>,
        role: String,
        token: Option<Arc<TokenGrant>>,
        /// Digest of the short-lived service-account token, when it was the
        /// credential. API tokens use `token` instead.
        service_token: Option<String>,
    },
    Node {
        name: String,
    },
    /// A key in the node's `cluster.operator_keys` (§4.4), admitted to the node
    /// API as an admin from the config alone, with no cluster database involved.
    Operator {
        key: String,
    },
    /// Any enrolled iroh peer on `dwfs/1`: what it may touch is decided per
    /// lease and grant (§13.10).
    Runner {
        endpoint: String,
    },
    /// A thread token (§17.4, §18.6): the agents sidecar calling for a thread,
    /// with no more than its acting-as user's access. Only operations whose
    /// `x-roles` list `thread` admit it.
    Thread {
        id: Uuid,
        project: Uuid,
        acting_as: Uuid,
        /// Digest of the exact short-lived token used for this request.
        token_hash: Arc<Vec<u8>>,
    },
    /// The agents sidecar on this node, over the socket only it can reach (§14.9).
    Agents,
    /// An invite's or recovery link's key (§18.3): it says what it's for and
    /// redeems itself, and nothing else.
    Enrollment {
        id: Uuid,
    },
}

impl From<Identity> for Principal {
    fn from(identity: Identity) -> Self {
        match identity {
            Identity::User {
                id,
                name,
                cluster_role,
                device,
            } => Self::User {
                id,
                name,
                cluster_role,
                device,
                token: None,
            },
            Identity::Node { name } => Self::Node { name },
            // Enrolled so it gets past the handshake to `anastro/agent/1`
            // and `dwfs/1`, which check it themselves; it holds no role on
            // these APIs.
            Identity::Host { .. } => Self::Anonymous,
            Identity::Enrollment { id } => Self::Enrollment { id },
        }
    }
}

impl From<anastro_db::orgs::ServiceAccount> for Principal {
    fn from(sa: anastro_db::orgs::ServiceAccount) -> Self {
        Self::ServiceAccount {
            id: sa.id,
            name: sa.name,
            org: sa.org_id,
            project: sa.project_id,
            role: sa.role,
            token: None,
            service_token: None,
        }
    }
}

impl Principal {
    /// Whether this request came from an enrolled device that may front a
    /// randomized local UI origin. Web sessions and bearer tokens never grant
    /// this trust.
    pub(crate) fn trusted_local_ui(&self) -> Option<web::TrustedLocalUi> {
        matches!(
            self,
            Self::User {
                device,
                token: None,
                ..
            } if device.parse::<EndpointId>().is_ok()
        )
        .then(web::TrustedLocalUi::enrolled_device)
    }

    /// `user:<id>`, `service_account:<id>`, ...: how events name who acted.
    pub fn subject(&self) -> String {
        match self {
            Self::Anonymous => "anonymous".into(),
            Self::User { id, .. } => format!("user:{id}"),
            Self::ServiceAccount { id, .. } => format!("service_account:{id}"),
            Self::Node { name } => format!("node:{name}"),
            Self::Operator { key } => format!("operator:{key}"),
            Self::Runner { endpoint } => format!("runner:{endpoint}"),
            Self::Thread { id, .. } => format!("thread:{id}"),
            Self::Agents => "agents".into(),
            Self::Enrollment { id } => format!("enrollment:{id}"),
        }
    }

    /// The user, if a user is calling.
    pub fn user(&self) -> Option<Uuid> {
        match self {
            Self::User { id, .. } => Some(*id),
            _ => None,
        }
    }

    /// The web session this request came with, if a browser is calling.
    pub fn web_session(&self) -> Option<Uuid> {
        match self {
            Self::User { device, .. } => device.strip_prefix("session:")?.parse().ok(),
            _ => None,
        }
    }

    /// The API token this request came with.
    pub fn api_token(&self) -> Option<&TokenGrant> {
        match self {
            Self::User { token, .. } | Self::ServiceAccount { token, .. } => token.as_deref(),
            _ => None,
        }
    }

    /// What proved who it is (§18.7).
    pub(crate) fn credential(&self) -> Option<&'static str> {
        if self.api_token().is_some() {
            return Some("api_token");
        }
        match self {
            Self::Anonymous => None,
            Self::User { .. } if self.web_session().is_some() => Some("web_session"),
            Self::User { device, .. } if device.starts_with(anastro_db::auth::PAIRING) => {
                Some("pairing_key")
            }
            Self::User { .. } => Some("device_key"),
            Self::ServiceAccount { .. } => Some("service_account_token"),
            Self::Node { .. } => Some("node_key"),
            Self::Operator { .. } => Some("operator_key"),
            Self::Runner { .. } => Some("runner_key"),
            Self::Thread { .. } => Some("thread_token"),
            Self::Agents => Some("agents_socket"),
            Self::Enrollment { .. } => Some("enrollment_key"),
        }
    }
}

/// Every enrolled endpoint and who it is, as `apid` last read it from Postgres.
pub type Snapshot = HashMap<EndpointId, Identity>;

/// Where the gate finds out who a peer is.
#[derive(Clone)]
pub enum Identities {
    /// Look each caller up in Postgres (`apid`).
    Db(Db),
    /// Follow the snapshot `apid` writes (`machined`), so node operations keep
    /// working while Postgres or `apid` is down.
    Snapshot(watch::Receiver<Arc<Snapshot>>),
    /// Everyone is anonymous.
    None,
}

/// The snapshot file: endpoint ID → identity, as JSON, sorted.
pub fn render_snapshot(identities: &BTreeMap<String, Identity>) -> String {
    serde_json::to_string_pretty(identities).expect("identities serialize") + "\n"
}

pub fn parse_snapshot(text: &str) -> anyhow::Result<Snapshot> {
    let raw: HashMap<String, Identity> = serde_json::from_str(text)?;
    raw.into_iter()
        .map(|(id, identity)| {
            let id = id
                .parse()
                .map_err(|e| anyhow::anyhow!("{id:?} is not an endpoint ID: {e}"))?;
            Ok((id, identity))
        })
        .collect()
}

/// Marks requests that came in on apid's agents socket (§14.9).
#[derive(Debug, Clone, Copy)]
pub struct AgentsSocket;

#[derive(Clone)]
pub(crate) struct Gate {
    pub identities: Identities,
    /// Where audit events go; without a database they are logged (§18.7).
    pub audit: Option<Db>,
    pub policies: Arc<Policies>,
    /// The node's operator keys (`machined` only).
    pub operators: Option<watch::Receiver<EndpointSet>>,
    /// Session lifetimes and step-up (§18.2).
    pub web: Arc<web::WebAuth>,
}

/// Largest JSON body the gate reads for a `body` x-resource: a thread's
/// first message comes with its attachments (§14.6). Only callers who
/// signed in get this far.
const MAX_SCOPED_BODY: usize = 32 << 20;

/// Authenticate the caller, resolve the resource, decide with Cedar, and
/// audit (§18.5, §18.7). Installed with `route_layer`, so it only sees
/// requests that matched an operation.
pub(crate) async fn gate(
    State(gate): State<Gate>,
    matched: Option<MatchedPath>,
    req: Request,
    next: Next,
) -> Response {
    let method = req.method().clone();
    let Some(op) = matched
        .as_ref()
        .and_then(|p| gate.policies.operation(&method, p.as_str()))
        .and_then(|id| gate.policies.get(id))
        .cloned()
    else {
        tracing::error!(%method, path = ?matched.map(|p| p.as_str().to_owned()), "route without an operation");
        return ApiError::new(StatusCode::FORBIDDEN, "no such operation").into_response();
    };
    let request_id = req
        .headers()
        .get("x-request-id")
        .and_then(|v| v.to_str().ok())
        .filter(|v| v.len() <= 64)
        .map_or_else(|| Uuid::now_v7().to_string(), str::to_owned);
    let mut response = match authorize(&gate, &op, &request_id, req, next).await {
        Ok(response) => response,
        Err(e) => e.into_response(),
    };
    if let Ok(v) = HeaderValue::from_str(&request_id) {
        response.headers_mut().insert("x-request-id", v);
    }
    response
}

async fn authorize(
    gate: &Gate,
    op: &policy::Operation,
    request_id: &str,
    req: Request,
    next: Next,
) -> Result<Response, ApiError> {
    let bearer = req
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| {
            v.split_once(' ')
                .filter(|(scheme, _)| scheme.eq_ignore_ascii_case("bearer"))
                .map(|(_, token)| token)
        })
        // Anthropic SDKs send a thread's token as `x-api-key` (§17.4).
        .or_else(|| {
            req.headers()
                .get("x-api-key")
                .and_then(|v| v.to_str().ok())
                .filter(|v| v.starts_with(anastro_db::threads::TOKEN_PREFIX))
        })
        .map(|v| v.trim().to_owned());
    let peer = req.extensions().get::<Peer>().map(|p| p.0);
    // A browser's cookie counts only when nothing stronger came with it.
    let cookie = (bearer.is_none() && peer.is_none())
        .then(|| session::token(req.headers()))
        .flatten();
    if cookie.is_some() && !gate.web.accepts_session(req.headers()) {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "a web session works only at the configured HTTPS UI origin",
        ));
    }
    let web_cookie = cookie.is_some();
    let (principal, mut freshness) = if req.extensions().get::<AgentsSocket>().is_some() {
        (Principal::Agents, policy::Freshness::now("agents_socket"))
    } else {
        authenticate(gate, bearer, peer, cookie).await?
    };
    // A model calling tools through `/mcp` is never a fresh sign-in, though
    // its device's key proves itself: no step-up, and no new credentials.
    if req
        .extensions()
        .get::<crate::mcp_server::McpDispatch>()
        .is_some()
    {
        freshness.method = "mcp".into();
    }
    let public = op.roles.iter().any(|r| r == policy::PUBLIC);
    if principal == Principal::Anonymous && !public {
        tracing::info!(operation = op.id, "denied anonymous");
        return Err(ApiError::new(
            StatusCode::UNAUTHORIZED,
            "sign in to use this operation",
        ));
    }
    // `whoami` is the one bootstrap request that has to discover the binding.
    // Every other use of a live web session must name that exact session once,
    // independent of fetch metadata. Bearer and peer credentials take
    // precedence over cookies and never enter this branch.
    if web_cookie && principal.web_session().is_some() && op.id != "whoami" {
        let expected = match &principal {
            Principal::User { device, .. } => device.as_str(),
            _ => return Err(ApiError::account_changed()),
        };
        let mut count = 0;
        let mut exact = true;
        for value in req.headers().get_all("x-anastro-account-binding") {
            count += 1;
            exact &= value.to_str().ok() == Some(expected);
        }
        if let Some(query) = req.uri().query() {
            for pair in query.split('&') {
                let (raw_key, raw_value) = pair.split_once('=').unwrap_or((pair, ""));
                if raw_key == "anastro_account_binding"
                    || decode(raw_key).as_deref() == Some("anastro_account_binding")
                {
                    count += 1;
                    exact &= decode(raw_value).as_deref() == Some(expected);
                }
            }
        }
        if count != 1 || !exact {
            tracing::info!(operation = op.id, "denied stale browser session");
            return Err(ApiError::account_changed());
        }
    }
    if let Some(t) = principal.api_token().filter(|_| !public) {
        let upgrade = req.headers().contains_key(header::UPGRADE);
        let refused = if !t.allows(&op.id, req.method(), upgrade) {
            Some(format!("this token's scopes don't include {}", op.id))
        } else if t.projects.is_some() && op.resource.is_none() {
            Some(format!(
                "this token is limited to projects, and {} isn't in one",
                op.id
            ))
        } else {
            None
        };
        if let Some(why) = refused {
            tracing::info!(principal = %principal.subject(), operation = op.id, "denied by token scope");
            audit(gate, &principal, &op.id, None, "deny", None, request_id).await;
            return Err(ApiError::new(StatusCode::FORBIDDEN, why));
        }
    }

    let (mut req, scope) = match &op.resource {
        None => (req, None),
        Some(spec) => {
            let (req, key) = resource_key(spec, req).await?;
            let db = match &gate.identities {
                Identities::Db(db) => db,
                _ => {
                    return Err(ApiError::new(
                        StatusCode::SERVICE_UNAVAILABLE,
                        "no database to resolve resources in",
                    ));
                }
            };
            let resource = resource::resolve(db, spec.kind, &key)
                .await?
                .ok_or_else(|| {
                    ApiError::new(StatusCode::NOT_FOUND, format!("no such {}", spec.kind))
                })?;
            let access = resource::access(db, &principal, &resource).await?;
            (req, Some((resource, access)))
        }
    };

    // A pairing key (a phone's QR code, §15.7) only says who it is and
    // replaces itself with the phone's own key, on every API. An invite's or
    // recovery link's key only says what it's for and redeems itself, and
    // the bundle's recovery key only recovers an admin (§18.3).
    let recovery_key = peer.is_some() && peer == gate.web.recovery_key;
    let verdict = if (principal.credential() == Some("pairing_key")
        && !PAIRING_OPERATIONS.contains(&op.id.as_str()))
        || (matches!(principal, Principal::Enrollment { .. })
            && !ENROLLMENT_OPERATIONS.contains(&op.id.as_str()))
        || (recovery_key && !RECOVERY_OPERATIONS.contains(&op.id.as_str()))
    {
        policy::Verdict::Deny
    } else {
        gate.policies.verdict(
            &principal,
            &op.id,
            scope
                .as_ref()
                .map(|(resource, access)| Scope { resource, access }),
            &freshness,
        )
    };
    let resource = scope.as_ref().map(|(r, _)| r);
    if verdict != policy::Verdict::Allow {
        tracing::info!(principal = %principal.subject(), operation = op.id, ?verdict, "denied");
        audit(gate, &principal, &op.id, resource, "deny", None, request_id).await;
        return Err(
            if verdict == policy::Verdict::StepUp && principal.api_token().is_none() {
                ApiError::step_up(freshness.step_up)
            } else {
                ApiError::new(StatusCode::FORBIDDEN, "not allowed")
            },
        );
    }

    let mutating = !matches!(
        req.method(),
        &Method::GET | &Method::HEAD | &Method::OPTIONS
    );
    req.extensions_mut().insert(principal.clone());
    if let Some((resource, access)) = scope.clone() {
        req.extensions_mut().insert(resource);
        req.extensions_mut().insert(access);
    }
    let response = next.run(req).await;
    if mutating && principal != Principal::Anonymous {
        let status = Some(response.status().as_u16());
        audit(
            gate, &principal, &op.id, resource, "allow", status, request_id,
        )
        .await;
    }
    Ok(response)
}

/// What a pairing key may do.
const PAIRING_OPERATIONS: &[&str] = &["whoami", "replace_device"];
const ENROLLMENT_OPERATIONS: &[&str] = &["whoami", "redeem_enrollment"];
const RECOVERY_OPERATIONS: &[&str] = &["whoami", "operator_recovery"];

/// Who is calling: a thread's or a service account's bearer token if there is
/// one, else the iroh peer, else a web session's cookie. Other bearer tokens
/// (the inference gateway's, §17.4) are left to the operation that takes them.
async fn authenticate(
    gate: &Gate,
    bearer: Option<String>,
    peer: Option<EndpointId>,
    cookie: Option<String>,
) -> Result<(Principal, policy::Freshness), ApiError> {
    let principal = identify(gate, bearer, peer, cookie).await?;
    let mut freshness = match principal.1 {
        Some((method, at)) => policy::Freshness {
            method: method.to_owned(),
            age: (time::OffsetDateTime::now_utc() - at)
                .try_into()
                .unwrap_or_default(),
            step_up: gate.web.step_up,
        },
        None => policy::Freshness::now(principal.0.credential().unwrap_or("none")),
    };
    freshness.step_up = gate.web.step_up;
    Ok((principal.0, freshness))
}

/// How and when the caller last proved who they are: a web session's
/// sign-in, or an API token's issue.
type SessionAuth = Option<(&'static str, time::OffsetDateTime)>;

/// The principal, and for a web session or API token how and when it last
/// signed in.
async fn identify(
    gate: &Gate,
    bearer: Option<String>,
    peer: Option<EndpointId>,
    cookie: Option<String>,
) -> Result<(Principal, SessionAuth), ApiError> {
    if let (Some(token), Identities::Db(db)) = (
        bearer
            .as_deref()
            .filter(|b| b.starts_with(anastro_db::threads::TOKEN_PREFIX)),
        &gate.identities,
    ) {
        return match anastro_db::threads::identify_token(db, token).await {
            Ok(Some(t)) => Ok((
                Principal::Thread {
                    id: t.thread,
                    project: t.project,
                    acting_as: t.acting_as,
                    token_hash: Arc::new(t.token_hash),
                },
                None,
            )),
            Ok(None) => Err(ApiError::new(
                StatusCode::UNAUTHORIZED,
                "invalid or expired token",
            )),
            Err(e) => {
                tracing::error!(error = %e, "resolving a thread token");
                Err(ApiError::new(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "database unavailable",
                ))
            }
        };
    }
    if let Some(bearer) = bearer
        .as_deref()
        .filter(|b| b.starts_with(anastro_db::api_tokens::PREFIX))
    {
        let Identities::Db(db) = &gate.identities else {
            return Err(ApiError::new(
                StatusCode::UNAUTHORIZED,
                "tokens aren't accepted here",
            ));
        };
        return match token::api_token(db, bearer).await? {
            Some(identified) => Ok(identified),
            None => Err(ApiError::new(
                StatusCode::UNAUTHORIZED,
                "invalid or expired token",
            )),
        };
    }
    if let Some(bearer) = bearer.filter(|b| b.starts_with(token::PREFIX)) {
        let Identities::Db(db) = &gate.identities else {
            return Err(ApiError::new(
                StatusCode::UNAUTHORIZED,
                "tokens aren't accepted here",
            ));
        };
        return match token::service_account(db, &bearer).await? {
            Some(sa) => {
                let mut principal: Principal = sa.into();
                let Principal::ServiceAccount { service_token, .. } = &mut principal else {
                    unreachable!()
                };
                *service_token = Some(token::hash(&bearer));
                Ok((principal, None))
            }
            None => Err(ApiError::new(
                StatusCode::UNAUTHORIZED,
                "invalid or expired token",
            )),
        };
    }

    let operator = |id: &EndpointId| {
        gate.operators
            .as_ref()
            .is_some_and(|ops| ops.borrow().contains(id))
    };
    let mut session = None;
    let principal = match (peer, &gate.identities) {
        (Some(id), _) if operator(&id) => Principal::Operator {
            key: id.to_string(),
        },
        (Some(id), Identities::Db(db)) => {
            match anastro_db::auth::identify(db, &id.to_string()).await {
                Ok(identity) => identity.map_or(Principal::Anonymous, Principal::from),
                Err(e) => {
                    tracing::error!(error = %e, "resolving principal");
                    return Err(ApiError::new(
                        StatusCode::SERVICE_UNAVAILABLE,
                        "database unavailable",
                    ));
                }
            }
        }
        (Some(id), Identities::Snapshot(rx)) => rx
            .borrow()
            .get(&id)
            .cloned()
            .map_or(Principal::Anonymous, Principal::from),
        (None, Identities::Db(db)) => match cookie {
            None => Principal::Anonymous,
            Some(token) => {
                match anastro_db::sessions::identify(db, &token, gate.web.lifetimes).await {
                    Ok(Some(s)) => {
                        session = Some((s.auth_method.as_str(), s.auth_at));
                        Principal::User {
                            id: s.user,
                            name: s.name,
                            cluster_role: s.cluster_role,
                            device: format!("session:{}", s.session),
                            token: None,
                        }
                    }
                    // An expired session is no session: the UI asks to sign in again.
                    Ok(None) => Principal::Anonymous,
                    Err(e) => {
                        tracing::error!(error = %e, "resolving a web session");
                        return Err(ApiError::new(
                            StatusCode::SERVICE_UNAVAILABLE,
                            "database unavailable",
                        ));
                    }
                }
            }
        },
        _ => Principal::Anonymous,
    };
    Ok((principal, session))
}

/// The key `spec` names in the request. A `body` key means reading the body,
/// which is put back for the handler.
async fn resource_key(spec: &ResourceSpec, req: Request) -> Result<(Request, String), ApiError> {
    let missing = |what: &str| {
        ApiError::new(
            StatusCode::BAD_REQUEST,
            format!("missing {what}, the {} this acts on", spec.kind),
        )
    };
    match &spec.from {
        Source::Path(name) => {
            let (mut parts, body) = req.into_parts();
            let params = RawPathParams::from_request_parts(&mut parts, &())
                .await
                .map_err(|_| missing(name))?;
            let key = params
                .iter()
                .find(|(k, _)| k == name)
                .map(|(_, v)| v.to_owned())
                .ok_or_else(|| missing(name))?;
            Ok((Request::from_parts(parts, body), key))
        }
        Source::Query(name) => {
            let key = req
                .uri()
                .query()
                .and_then(|q| url_pairs(q).find(|(k, _)| k == name).map(|(_, v)| v))
                .ok_or_else(|| missing(name))?;
            Ok((req, key))
        }
        Source::Body(field) => {
            let (parts, body) = req.into_parts();
            let bytes = axum::body::to_bytes(body, MAX_SCOPED_BODY)
                .await
                .map_err(|_| ApiError::new(StatusCode::PAYLOAD_TOO_LARGE, "body too large"))?;
            let key = serde_json::from_slice::<serde_json::Value>(&bytes)
                .ok()
                .and_then(|v| v[field.as_str()].as_str().map(str::to_owned))
                .ok_or_else(|| missing(field))?;
            Ok((Request::from_parts(parts, Body::from(bytes)), key))
        }
    }
}

/// `a=1&b=x%20y` → `(a, 1), (b, x y)`.
fn url_pairs(query: &str) -> impl Iterator<Item = (String, String)> + '_ {
    query.split('&').filter_map(|kv| {
        let (k, v) = kv.split_once('=').unwrap_or((kv, ""));
        Some((decode(k)?, decode(v)?))
    })
}

fn decode(s: &str) -> Option<String> {
    let s = s.replace('+', " ");
    let mut out = Vec::with_capacity(s.len());
    let mut bytes = s.bytes();
    while let Some(b) = bytes.next() {
        if b == b'%' {
            let hex = [bytes.next()?, bytes.next()?];
            out.push(u8::from_str_radix(std::str::from_utf8(&hex).ok()?, 16).ok()?);
        } else {
            out.push(b);
        }
    }
    String::from_utf8(out).ok()
}

/// One audit record (§18.7): who, by what credential, did what to which
/// resource, and what was decided. Records carry the resource's org and
/// project, so an org's audit log is a filter.
async fn audit(
    gate: &Gate,
    principal: &Principal,
    operation: &str,
    resource: Option<&Resource>,
    decision: &str,
    status: Option<u16>,
    request_id: &str,
) {
    let device = match principal {
        Principal::User { device, .. } => Some(device.as_str()),
        _ => None,
    };
    let acting_as = match principal {
        Principal::Thread { acting_as, .. } => Some(*acting_as),
        _ => None,
    };
    let token = principal.api_token().map(|t| t.id);
    let payload = serde_json::json!({
        "action": operation,
        "decision": decision,
        "status": status,
        "credential": principal.credential(),
        "token": token,
        "device": device,
        "resource": resource.map(Resource::subject),
        "org": resource.map(|r| r.org),
        "project": resource.and_then(|r| r.project),
        "request_id": request_id,
        "acting_as": acting_as,
    });
    let Some(db) = &gate.audit else {
        tracing::info!(subject = %principal.subject(), %payload, "audit");
        return;
    };
    let written = async {
        let mut conn = db.write().await?;
        anastro_db::emit_event(&mut *conn, "audit.request", &principal.subject(), payload).await
    };
    if let Err(e) = written.await {
        tracing::warn!(error = %e, operation, "writing audit event");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn token_grants_narrow() {
        let p = Uuid::now_v7();
        let read = TokenGrant {
            id: Uuid::now_v7(),
            projects: Some(vec![p]),
            scopes: vec![token::READ_SCOPE.into()],
        };
        assert!(read.allows("get_machine", &Method::GET, false));
        assert!(!read.allows("machine_terminal", &Method::GET, true));
        assert!(!read.allows("bash", &Method::POST, false));
        assert!(
            read.reaches(Some(p)) && !read.reaches(Some(Uuid::now_v7())) && !read.reaches(None)
        );
        let all = TokenGrant {
            projects: None,
            scopes: Vec::new(),
            ..read
        };
        assert!(all.allows("bash", &Method::POST, false) && all.reaches(None));
    }
}
