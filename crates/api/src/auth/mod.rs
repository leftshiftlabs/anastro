//! Who is calling, and whether they may (§18.5). One layer in front of every
//! operation, on both transports.

pub mod key;
pub(crate) mod live;
pub mod policy;
pub mod resource;
pub mod settings;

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

/// What an API key narrows its owner to (§18.2): some projects (None:
/// wherever the owner reaches) and some operations (empty: all of them).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyGrant {
    pub id: Uuid,
    pub projects: Option<Vec<Uuid>>,
    pub scopes: Vec<String>,
}

impl KeyGrant {
    /// Whether the key reaches `project` (None: something outside every
    /// project, which a project-scoped key doesn't).
    pub fn reaches(&self, project: Option<Uuid>) -> bool {
        match (&self.projects, project) {
            (None, _) => true,
            (Some(ps), Some(p)) => ps.contains(&p),
            (Some(_), None) => false,
        }
    }

    /// Whether the key's scopes include `operation` (`read`: any `GET`
    /// that isn't a WebSocket upgrade, which a terminal is).
    pub fn allows(&self, operation: &str, method: &Method, upgrade: bool) -> bool {
        let read = matches!(*method, Method::GET | Method::HEAD) && !upgrade;
        self.scopes.is_empty()
            || self
                .scopes
                .iter()
                .any(|s| s == operation || (s == key::READ_SCOPE && read))
    }
}

/// The authenticated caller, available to handlers as `Extension<Principal>`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Principal {
    /// No credential: plain HTTP without a token, or an iroh peer that isn't
    /// enrolled (only reachable with `--iroh-allow-any`).
    Anonymous,
    User {
        id: Uuid,
        name: String,
        cluster_role: Option<String>,
        /// The device key this request came from, or `key:<endpoint ID>`
        /// for an API key (§18.2).
        device: String,
        /// The API key it came from, which narrows what it reaches.
        key: Option<Arc<KeyGrant>>,
    },
    /// A service account, by one of its API keys (§18.4). Belongs to `org`,
    /// or to `project` in it, with `role` there.
    ServiceAccount {
        id: Uuid,
        name: String,
        org: Uuid,
        project: Option<Uuid>,
        role: String,
        key: Option<Arc<KeyGrant>>,
    },
    Node {
        name: String,
    },
    /// A key in the node's `cluster.operator_keys` (§4.4), admitted to the node
    /// API as an admin from the config alone, with no cluster database involved.
    Operator {
        key: String,
    },
    /// A key in `cluster.deploy_keys` (§4.4): CI applying configs within the
    /// deploy allowlist, and rolling them out. Only `DEPLOY_OPERATIONS`.
    Deploy {
        key: String,
    },
    /// A key in `cluster.plan_keys` (§4.4): reads nodes' running configs and
    /// status for a plan. Only `PLAN_OPERATIONS`.
    Plan {
        key: String,
    },
    /// Any enrolled iroh peer on `dwfs/1`: what it may touch is decided per
    /// lease and grant (§13.10).
    Runner {
        endpoint: String,
    },
    /// A registered host agent (§11.4), by its row in `machines.hosts`: the
    /// `agent` role on `anastro/agent/1`, and nothing else.
    Host {
        id: Uuid,
        node: String,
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
                key: None,
            },
            Identity::Node { name } => Self::Node { name },
            Identity::Host { id, node } => Self::Host { id, node },
            Identity::Enrollment { id } => Self::Enrollment { id },
            // Who a key acts as is looked up by `apid`; nodes give it nothing.
            Identity::ApiKey { .. } => Self::Anonymous,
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
            key: None,
        }
    }
}

impl Principal {
    /// Whether this request came from an enrolled device that may front a
    /// randomized local UI origin. API keys never grant this trust.
    pub(crate) fn trusted_local_ui(&self) -> Option<settings::TrustedLocalUi> {
        matches!(
            self,
            Self::User {
                device,
                key: None,
                ..
            } if device.parse::<EndpointId>().is_ok()
        )
        .then(settings::TrustedLocalUi::enrolled_device)
    }

    /// `user:<id>`, `service_account:<id>`, ...: how events name who acted.
    pub fn subject(&self) -> String {
        match self {
            Self::Anonymous => "anonymous".into(),
            Self::User { id, .. } => format!("user:{id}"),
            Self::ServiceAccount { id, .. } => format!("service_account:{id}"),
            Self::Node { name } => format!("node:{name}"),
            Self::Operator { key } => format!("operator:{key}"),
            Self::Deploy { key } => format!("deploy:{key}"),
            Self::Plan { key } => format!("plan:{key}"),
            Self::Runner { endpoint } => format!("runner:{endpoint}"),
            Self::Host { id, .. } => format!("host:{id}"),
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

    /// The API key this request came from.
    pub fn api_key(&self) -> Option<&KeyGrant> {
        match self {
            Self::User { key, .. } | Self::ServiceAccount { key, .. } => key.as_deref(),
            _ => None,
        }
    }

    /// What proved who it is (§18.7).
    pub(crate) fn credential(&self) -> Option<&'static str> {
        if self.api_key().is_some() {
            return Some("api_key");
        }
        match self {
            Self::Anonymous => None,
            Self::User { device, .. } if device.starts_with(anastro_db::auth::PAIRING) => {
                Some("pairing_key")
            }
            Self::User { .. } => Some("device_key"),
            // Service accounts have no credential but their API keys.
            Self::ServiceAccount { .. } => Some("api_key"),
            Self::Node { .. } => Some("node_key"),
            Self::Operator { .. } => Some("operator_key"),
            Self::Deploy { .. } => Some("deploy_key"),
            Self::Plan { .. } => Some("plan_key"),
            Self::Runner { .. } => Some("runner_key"),
            Self::Host { .. } => Some("host_key"),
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
    /// Its deploy and plan keys (§4.4).
    pub deployers: Option<watch::Receiver<EndpointSet>>,
    pub planners: Option<watch::Receiver<EndpointSet>>,
    /// The ML-DSA keys pinned for operator and deploy keys, whose sessions
    /// must prove them (§4.4). None where those keys aren't admitted.
    pub ml_dsa: Option<watch::Receiver<Arc<anastro_config::MlDsaPins>>>,
    /// `[auth]`: the recovery key's endpoint (§18.3).
    pub settings: Arc<settings::AuthSettings>,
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
    let session = SessionProof {
        binding: req
            .extensions()
            .get::<anastro_iroh_transport::Binding>()
            .copied(),
        proof: req
            .headers()
            .get(anastro_iroh_transport::PROOF_HEADER)
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned),
    };
    let principal = if req.extensions().get::<AgentsSocket>().is_some() {
        Principal::Agents
    } else {
        identify(gate, bearer, peer, &session).await?
    };
    // What proved who is calling, as Cedar sees it (§18.5). A model calling
    // tools through `/mcp` is not its device, though the device's key proves
    // itself: it makes no credentials and takes no sensitive action.
    let auth_method = if req
        .extensions()
        .get::<crate::mcp_server::McpDispatch>()
        .is_some()
    {
        "mcp"
    } else {
        principal.credential().unwrap_or("none")
    };
    let on_behalf = OnBehalf::of(&principal, auth_method, req.uri().path());
    let public = op.roles.iter().any(|r| r == policy::PUBLIC);
    if principal == Principal::Anonymous && !public {
        tracing::info!(operation = op.id, "denied anonymous");
        return Err(ApiError::new(
            StatusCode::UNAUTHORIZED,
            "sign in to use this operation",
        ));
    }
    if let Some(t) = principal.api_key().filter(|_| !public) {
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
            audit(
                gate, &principal, &on_behalf, &op.id, None, "deny", None, request_id,
            )
            .await;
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
    let recovery_key = peer.is_some() && peer == gate.settings.recovery_key;
    let allowed = if (principal.credential() == Some("pairing_key")
        && !PAIRING_OPERATIONS.contains(&op.id.as_str()))
        || (matches!(principal, Principal::Enrollment { .. })
            && !ENROLLMENT_OPERATIONS.contains(&op.id.as_str()))
        || (recovery_key && !RECOVERY_OPERATIONS.contains(&op.id.as_str()))
        || (matches!(principal, Principal::Deploy { .. })
            && !DEPLOY_OPERATIONS.contains(&op.id.as_str()))
        || (matches!(principal, Principal::Plan { .. })
            && !PLAN_OPERATIONS.contains(&op.id.as_str()))
    {
        false
    } else {
        gate.policies.decide_as(
            &principal,
            &op.id,
            scope
                .as_ref()
                .map(|(resource, access)| Scope { resource, access }),
            auth_method,
        )
    };
    let resource = scope.as_ref().map(|(r, _)| r);
    if !allowed {
        tracing::info!(principal = %principal.subject(), operation = op.id, auth_method, "denied");
        audit(
            gate, &principal, &on_behalf, &op.id, resource, "deny", None, request_id,
        )
        .await;
        return Err(ApiError::new(StatusCode::FORBIDDEN, "not allowed"));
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
    if mutating
        && principal != Principal::Anonymous
        && !UNAUDITED_OPERATIONS.contains(&op.id.as_str())
    {
        let status = Some(response.status().as_u16());
        audit(
            gate, &principal, &on_behalf, &op.id, resource, "allow", status, request_id,
        )
        .await;
    }
    Ok(response)
}

/// Allowed requests that write no audit event of their own. A host polls
/// these every few seconds or minutes, which would flood the log: its
/// heartbeat (`machines.hosts` records it), each model call a machine makes
/// (the gateway's usage does), and its asks for a machine's token and
/// secrets, whose handlers record `machine.token_minted` and
/// `machine.secrets_delivered` when they hand something over (§18.7).
const UNAUDITED_OPERATIONS: &[&str] = &[
    "agent_heartbeat",
    "agent_inference_post",
    "agent_inference_token",
    "agent_machine_secrets",
];

/// What a pairing key may do.
const PAIRING_OPERATIONS: &[&str] = &["whoami", "replace_device"];
const ENROLLMENT_OPERATIONS: &[&str] = &["whoami", "redeem_enrollment"];
const RECOVERY_OPERATIONS: &[&str] = &["whoami", "operator_recovery"];
/// What a deploy key may do (§4.4): on the node API, read status and apply a
/// config (the node checks it against the deploy allowlist) or an
/// operator-signed release; on the cluster API, its health and what rollouts
/// drain with.
pub const DEPLOY_OPERATIONS: &[&str] = &[
    "get_config",
    "config_diff",
    "apply_config",
    "node_version",
    "node_health",
    "postgres_status",
    "upgrade",
    "health",
    "list_nodes",
    "list_hosts",
    "get_host",
    "cordon_host",
    "uncordon_host",
    "drain_host",
    "rebalance_hosts",
    "get_rebalance",
];
/// What a plan key may do (§4.4): read nodes' running configs and status, and
/// the cluster API's health.
pub const PLAN_OPERATIONS: &[&str] = &[
    "get_config",
    "node_version",
    "node_health",
    "postgres_status",
    "health",
];

/// What a request carries to prove its iroh session with ML-DSA-65 (§4.4):
/// the connection's binding, and the caller's proof of it.
struct SessionProof {
    binding: Option<anastro_iroh_transport::Binding>,
    proof: Option<String>,
}

impl SessionProof {
    /// That operator or deploy key `id` proved this session with its pinned
    /// ML-DSA key, when the cluster pins one or requires them. Its Ed25519
    /// key alone, which a quantum computer could derive from the public
    /// half, isn't enough then.
    fn check(&self, gate: &Gate, id: &EndpointId) -> Result<(), ApiError> {
        let Some(pins) = &gate.ml_dsa else {
            return Ok(());
        };
        let pins = pins.borrow().clone();
        let message = self.binding.map(|b| b.message());
        let proof = self
            .proof
            .as_deref()
            .and_then(anastro_iroh_transport::proof_parts)
            .filter(|_| message.is_some());
        pins.policy()
            .check(&id.to_string(), proof, message.as_deref().unwrap_or_default())
            .map_err(|e| {
                tracing::info!(key = %id.fmt_short(), error = %e, "denied a session without its ML-DSA proof");
                ApiError::new(
                    StatusCode::UNAUTHORIZED,
                    format!("this session's ML-DSA proof: {e}"),
                )
            })
    }
}

/// Who is calling: a thread's bearer token if there is one, else the iroh
/// peer (a device, a node, an API key, ...). Other bearer tokens (the
/// inference gateway's, §17.4) are left to the operation that takes them.
async fn identify(
    gate: &Gate,
    bearer: Option<String>,
    peer: Option<EndpointId>,
    session: &SessionProof,
) -> Result<Principal, ApiError> {
    if let (Some(token), Identities::Db(db)) = (
        bearer
            .as_deref()
            .filter(|b| b.starts_with(anastro_db::threads::TOKEN_PREFIX)),
        &gate.identities,
    ) {
        return match anastro_db::threads::identify_token(db, token).await {
            Ok(Some(t)) => Ok(Principal::Thread {
                id: t.thread,
                project: t.project,
                acting_as: t.acting_as,
                token_hash: Arc::new(t.token_hash),
            }),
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
    let held = |set: &Option<watch::Receiver<EndpointSet>>, id: &EndpointId| {
        set.as_ref().is_some_and(|keys| keys.borrow().contains(id))
    };
    Ok(match (peer, &gate.identities) {
        (Some(id), _) if held(&gate.operators, &id) => {
            session.check(gate, &id)?;
            Principal::Operator {
                key: id.to_string(),
            }
        }
        (Some(id), _) if held(&gate.deployers, &id) => {
            session.check(gate, &id)?;
            Principal::Deploy {
                key: id.to_string(),
            }
        }
        (Some(id), _) if held(&gate.planners, &id) => Principal::Plan {
            key: id.to_string(),
        },
        (Some(id), Identities::Db(db)) => {
            match anastro_db::auth::identify(db, &id.to_string()).await {
                Ok(Some(Identity::ApiKey { id })) => key::principal(db, id)
                    .await?
                    .unwrap_or(Principal::Anonymous),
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
        _ => Principal::Anonymous,
    })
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
/// Who a request is on behalf of, for its audit record (§18.7), when the
/// caller isn't simply acting for itself.
#[derive(Debug, Default, PartialEq)]
pub(crate) struct OnBehalf {
    /// The user the caller acts for: a thread's acting-as user, or the
    /// device's own user when a model calls tools through `/mcp`.
    pub acting_as: Option<Uuid>,
    /// The thread it acts in, when there is one.
    pub thread: Option<Uuid>,
    /// How it came: `mcp` for a tool call through `/mcp`.
    pub via: Option<&'static str>,
    /// The machine a host agent called for (`/v1/agent/machines/{id}/…`).
    pub machine: Option<Uuid>,
}

impl OnBehalf {
    pub(crate) fn of(principal: &Principal, auth_method: &str, path: &str) -> Self {
        match principal {
            Principal::Thread { id, acting_as, .. } => Self {
                acting_as: Some(*acting_as),
                thread: Some(*id),
                ..Self::default()
            },
            // The sidecar's own socket acts for the thread its path names;
            // the thread's acting-as user is looked up when it's recorded.
            Principal::Agents => Self {
                thread: path
                    .strip_prefix("/v1/threads/")
                    .and_then(|rest| rest.split('/').next())
                    .and_then(|id| id.parse().ok()),
                ..Self::default()
            },
            Principal::User { id, .. } if auth_method == "mcp" => Self {
                acting_as: Some(*id),
                thread: None,
                via: Some("mcp"),
                machine: None,
            },
            Principal::Host { .. } => Self {
                machine: path
                    .strip_prefix("/v1/agent/machines/")
                    .and_then(|rest| rest.split('/').next())
                    .and_then(|id| id.parse().ok()),
                ..Self::default()
            },
            _ => Self::default(),
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn audit(
    gate: &Gate,
    principal: &Principal,
    on_behalf: &OnBehalf,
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
    let key = principal.api_key().map(|t| t.id);
    let mut acting_as = on_behalf.acting_as;
    if acting_as.is_none()
        && let (Some(thread), Some(db)) = (on_behalf.thread, &gate.audit)
    {
        acting_as = async {
            let mut conn = db.read().await.ok()?;
            sqlx::query_scalar::<_, Uuid>("select acting_as from threads.threads where id = $1")
                .bind(thread)
                .fetch_optional(&mut *conn)
                .await
                .ok()
                .flatten()
        }
        .await;
    }
    // A host agent's request is about a machine, and so its org and project.
    let mut place = resource.map(|r| (r.org, r.project));
    if place.is_none()
        && let (Some(machine), Some(db)) = (on_behalf.machine, &gate.audit)
    {
        place = async {
            let mut conn = db.read().await.ok()?;
            sqlx::query_as::<_, (Uuid, Uuid)>(
                "select p.org_id, p.id from machines.machines m \
                 join auth.projects p on p.id = m.project_id where m.id = $1",
            )
            .bind(machine)
            .fetch_optional(&mut *conn)
            .await
            .ok()
            .flatten()
            .map(|(org, project)| (org, Some(project)))
        }
        .await;
    }
    let payload = serde_json::json!({
        "action": operation,
        "decision": decision,
        "status": status,
        "credential": principal.credential(),
        "key": key,
        "device": device,
        "resource": resource.map(Resource::subject),
        "org": place.map(|(org, _)| org),
        "project": place.and_then(|(_, project)| project),
        "machine": on_behalf.machine,
        "request_id": request_id,
        "acting_as": acting_as,
        "thread": on_behalf.thread,
        "via": on_behalf.via,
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
    fn audit_records_who_a_caller_acts_for() {
        let (thread, user) = (Uuid::now_v7(), Uuid::now_v7());
        let t = Principal::Thread {
            id: thread,
            project: Uuid::now_v7(),
            acting_as: user,
            token_hash: Arc::new(vec![]),
        };
        assert_eq!(
            OnBehalf::of(&t, "thread_token", "/v1/projects/x"),
            OnBehalf {
                acting_as: Some(user),
                thread: Some(thread),
                ..OnBehalf::default()
            }
        );
        let path = format!("/v1/threads/{thread}/token");
        let sidecar = OnBehalf::of(&Principal::Agents, "agents_socket", &path);
        assert_eq!((sidecar.thread, sidecar.acting_as), (Some(thread), None));
        let bad = OnBehalf::of(
            &Principal::Agents,
            "agents_socket",
            "/v1/threads/nope/token",
        );
        assert_eq!(bad.thread, None);
        let device = Principal::User {
            id: user,
            name: "a".into(),
            cluster_role: None,
            device: "d".into(),
            key: None,
        };
        assert_eq!(
            OnBehalf::of(&device, "mcp", "/v1/projects/x"),
            OnBehalf {
                acting_as: Some(user),
                via: Some("mcp"),
                ..OnBehalf::default()
            }
        );
        assert_eq!(
            OnBehalf::of(&device, "device_key", "/v1/projects/x"),
            OnBehalf::default()
        );
    }

    #[test]
    fn token_grants_narrow() {
        let p = Uuid::now_v7();
        let read = KeyGrant {
            id: Uuid::now_v7(),
            projects: Some(vec![p]),
            scopes: vec![key::READ_SCOPE.into()],
        };
        assert!(read.allows("get_machine", &Method::GET, false));
        assert!(!read.allows("machine_terminal", &Method::GET, true));
        assert!(!read.allows("bash", &Method::POST, false));
        assert!(
            read.reaches(Some(p)) && !read.reaches(Some(Uuid::now_v7())) && !read.reaches(None)
        );
        let all = KeyGrant {
            projects: None,
            scopes: Vec::new(),
            ..read
        };
        assert!(all.allows("bash", &Method::POST, false) && all.reaches(None));
    }
}
