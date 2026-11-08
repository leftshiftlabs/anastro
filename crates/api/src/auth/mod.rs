//! Who is calling, and whether they may (§18.5). One layer in front of every
//! operation, on both transports.

pub mod policy;

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use anastro_db::Db;
use anastro_db::auth::Identity;
use anastro_iroh_transport::{EndpointId, EndpointSet, Peer};
use axum::extract::{MatchedPath, Request, State};
use axum::http::{Method, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use tokio::sync::watch;
use uuid::Uuid;

use crate::ApiError;
pub use policy::Policies;

/// The authenticated caller, available to handlers as `Extension<Principal>`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Principal {
    /// No credential: plain HTTP for now (sessions and tokens come later), or an
    /// iroh peer that isn't enrolled (only reachable with `--iroh-allow-any`).
    Anonymous,
    User {
        id: Uuid,
        name: String,
        cluster_role: Option<String>,
        /// The device key this request came from.
        device: String,
    },
    Node {
        name: String,
    },
    /// A key in the node's `cluster.operator_keys` (§4.4), admitted to the node
    /// API as an admin from the config alone, with no cluster database involved.
    Operator {
        key: String,
    },
    /// A thread token (§17.4, §18.6): the agents sidecar calling for a thread,
    /// with no more than its acting-as user's access. Only operations whose
    /// `x-roles` list `thread` admit it.
    Thread {
        id: Uuid,
        project: Uuid,
        acting_as: Uuid,
    },
    /// The agents sidecar on this node, over the socket only it can reach (§14.9).
    Agents,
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
            },
            Identity::Node { name } => Self::Node { name },
        }
    }
}

impl Principal {
    fn subject(&self) -> String {
        match self {
            Self::Anonymous => "anonymous".into(),
            Self::User { id, .. } => format!("user:{id}"),
            Self::Node { name } => format!("node:{name}"),
            Self::Operator { key } => format!("operator:{key}"),
            Self::Thread { id, .. } => format!("thread:{id}"),
            Self::Agents => "agents".into(),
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

fn bearer(req: &Request) -> Option<&str> {
    req.headers()
        .get(axum::http::header::AUTHORIZATION)?
        .to_str()
        .ok()?
        .strip_prefix("Bearer ")
}

#[derive(Clone)]
pub(crate) struct Gate {
    pub identities: Identities,
    /// Where audit events go; without a database they are logged (§18.7).
    pub audit: Option<Db>,
    pub policies: Arc<Policies>,
    /// The node's operator keys (`machined` only).
    pub operators: Option<watch::Receiver<EndpointSet>>,
}

/// Resolve the caller, decide with Cedar, and audit (§18.7). Installed with
/// `route_layer`, so it only sees requests that matched an operation.
pub(crate) async fn gate(
    State(gate): State<Gate>,
    matched: Option<MatchedPath>,
    mut req: Request,
    next: Next,
) -> Response {
    let method = req.method().clone();
    let Some(operation) = matched
        .as_ref()
        .and_then(|p| gate.policies.operation(&method, p.as_str()))
        .map(str::to_owned)
    else {
        tracing::error!(%method, path = ?matched.map(|p| p.as_str().to_owned()), "route without an operation");
        return ApiError::new(StatusCode::FORBIDDEN, "no such operation").into_response();
    };

    let peer = req.extensions().get::<Peer>().map(|p| p.0);
    let operator = |id: &EndpointId| {
        gate.operators
            .as_ref()
            .is_some_and(|ops| ops.borrow().contains(id))
    };
    let principal = match (peer, &gate.identities) {
        _ if req.extensions().get::<AgentsSocket>().is_some() => Principal::Agents,
        (Some(id), _) if operator(&id) => Principal::Operator {
            key: id.to_string(),
        },
        (Some(id), Identities::Db(db)) => {
            match anastro_db::auth::identify(db, &id.to_string()).await {
                Ok(identity) => identity.map_or(Principal::Anonymous, Principal::from),
                Err(e) => {
                    tracing::error!(error = %e, "resolving principal");
                    return ApiError::new(StatusCode::SERVICE_UNAVAILABLE, "database unavailable")
                        .into_response();
                }
            }
        }
        (Some(id), Identities::Snapshot(rx)) => rx
            .borrow()
            .get(&id)
            .cloned()
            .map_or(Principal::Anonymous, Principal::from),
        (None, Identities::Db(db)) => match bearer(&req) {
            Some(token) => match anastro_db::threads::identify_token(db, token).await {
                Ok(Some(t)) => Principal::Thread {
                    id: t.thread,
                    project: t.project,
                    acting_as: t.acting_as,
                },
                Ok(None) => Principal::Anonymous,
                Err(e) => {
                    tracing::error!(error = %e, "resolving a thread token");
                    return ApiError::new(StatusCode::SERVICE_UNAVAILABLE, "database unavailable")
                        .into_response();
                }
            },
            None => Principal::Anonymous,
        },
        _ => Principal::Anonymous,
    };

    if !gate.policies.allows(&principal, &operation) {
        tracing::info!(principal = %principal.subject(), operation, "denied");
        // Unauthenticated denials are logged, not stored: a flood of anonymous
        // requests must not turn into database writes.
        if principal != Principal::Anonymous {
            audit(&gate, &principal, &operation, "deny", None).await;
        }
        return if principal == Principal::Anonymous {
            ApiError::new(StatusCode::UNAUTHORIZED, "sign in to use this operation")
        } else {
            ApiError::new(StatusCode::FORBIDDEN, "not allowed")
        }
        .into_response();
    }

    let mutating = !matches!(method, Method::GET | Method::HEAD | Method::OPTIONS);
    req.extensions_mut().insert(principal.clone());
    let response = next.run(req).await;
    if mutating && principal != Principal::Anonymous {
        audit(
            &gate,
            &principal,
            &operation,
            "allow",
            Some(response.status().as_u16()),
        )
        .await;
    }
    response
}

async fn audit(
    gate: &Gate,
    principal: &Principal,
    operation: &str,
    decision: &str,
    status: Option<u16>,
) {
    let device = match principal {
        Principal::User { device, .. } => Some(device.as_str()),
        _ => None,
    };
    let acting_as = match principal {
        Principal::Thread { acting_as, .. } => Some(*acting_as),
        _ => None,
    };
    let Some(db) = &gate.audit else {
        tracing::info!(subject = %principal.subject(), operation, decision, status, device, ?acting_as, "audit");
        return;
    };
    let payload = serde_json::json!({
        "action": operation,
        "decision": decision,
        "status": status,
        "device": device,
        "acting_as": acting_as,
    });
    let written = async {
        let mut conn = db.write().await?;
        anastro_db::emit_event(&mut *conn, "audit.request", &principal.subject(), payload).await
    };
    if let Err(e) = written.await {
        tracing::warn!(error = %e, operation, "writing audit event");
    }
}
