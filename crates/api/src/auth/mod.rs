//! Who is calling, and whether they may (§18.5). One layer in front of every
//! operation, on both transports.

pub mod policy;

use std::sync::Arc;

use anastro_db::PgPool;
use anastro_db::auth::Identity;
use anastro_iroh_transport::Peer;
use axum::extract::{MatchedPath, Request, State};
use axum::http::{Method, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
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
        }
    }
}

#[derive(Clone)]
pub(crate) struct Gate {
    pub db: Option<PgPool>,
    pub policies: Arc<Policies>,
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

    let principal = match (req.extensions().get::<Peer>(), &gate.db) {
        (Some(Peer(id)), Some(db)) => match anastro_db::auth::identify(db, &id.to_string()).await {
            Ok(identity) => identity.map_or(Principal::Anonymous, Principal::from),
            Err(e) => {
                tracing::error!(error = %e, "resolving principal");
                return ApiError::new(StatusCode::SERVICE_UNAVAILABLE, "database unavailable")
                    .into_response();
            }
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
    let Some(db) = &gate.db else { return };
    let device = match principal {
        Principal::User { device, .. } => Some(device.as_str()),
        _ => None,
    };
    let payload = serde_json::json!({
        "action": operation,
        "decision": decision,
        "status": status,
        "device": device,
    });
    if let Err(e) = anastro_db::emit_event(db, "audit.request", &principal.subject(), payload).await
    {
        tracing::warn!(error = %e, operation, "writing audit event");
    }
}
