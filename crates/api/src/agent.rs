//! Host agents and `apid` (§2.3, §5.2, §11.4).
//!
//! - `anastro/agent/1`, which `machined` forwards here like `anastro/api/1`:
//!   a host agent registers with a proof from its node's key, which enrolls
//!   its endpoint, and then heartbeats (`anastro-agent-proto`). Unenrolled
//!   peers get as far as registering and no further; registered ones are
//!   [`Principal::Host`](crate::auth::Principal::Host), and every operation
//!   but registering takes the `agent` role (`api/openapi/host-agent.json`).
//! - `anastro/host/1`, the other way: [`HostLink`] opens a stream to a host
//!   agent, through `machined`'s endpoint in production ([`ViaMachined`]).

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;

use anastro_agent_proto::{
    Heartbeat, HeartbeatResponse, RegisterRequest, RegisterResponse, node_proof_message,
};
use anastro_api_types::{Problem, SignedConfig};
use anastro_db::machines::{self, Beat};
use anastro_iroh_transport::{EndpointAddr, EndpointId, Peer, RelayUrl, Signature, TransportAddr};
use axum::extract::State;
use axum::http::StatusCode;
use axum::{Extension, Json, Router};
use futures::future::BoxFuture;
use tokio::io::{AsyncRead, AsyncWrite};
use utoipa::OpenApi;
use utoipa_axum::{router::OpenApiRouter, routes};

use crate::{ApiError, AppState};

/// How often host agents heartbeat: how long a host may take to see a machine
/// placed on it. They also heartbeat whenever a machine's state changes.
/// `schedd` calls a host unreachable after 15 s without one.
pub const HEARTBEAT_INTERVAL_SECS: u64 = 1;

/// A byte stream to a host agent's `anastro/host/1`, carrying one HTTP/1.1
/// connection.
pub trait Io: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> Io for T {}

/// Opens streams to host agents.
pub trait HostLink: Send + Sync + 'static {
    fn open<'a>(
        &'a self,
        endpoint_id: &'a str,
        addrs: &'a [String],
    ) -> BoxFuture<'a, anyhow::Result<Box<dyn Io>>>;
}

/// Through `machined`, which owns the node's only endpoint (§5.2).
pub struct ViaMachined {
    pub socket: PathBuf,
}

impl HostLink for ViaMachined {
    fn open<'a>(
        &'a self,
        endpoint_id: &'a str,
        addrs: &'a [String],
    ) -> BoxFuture<'a, anyhow::Result<Box<dyn Io>>> {
        Box::pin(async move {
            let id: EndpointId = endpoint_id.parse()?;
            // Direct addresses, and the relay a host behind NAT is reached at.
            let hints = addrs.iter().filter_map(|a| match a.parse::<SocketAddr>() {
                Ok(ip) => Some(TransportAddr::Ip(ip)),
                Err(_) => a.parse::<RelayUrl>().ok().map(TransportAddr::Relay),
            });
            let addr = EndpointAddr::new(id).with_addrs(hints);
            let stream = anastro_iroh_transport::dial_addr(&self.socket, &addr).await?;
            Ok(Box::new(stream) as Box<dyn Io>)
        })
    }
}

#[derive(OpenApi)]
#[openapi(
    info(
        title = "Anastro anastro/agent/1",
        description = "What host agents call on apid (anastro/agent/1, §5.2, §11.4). The bodies are agent-proto's Rust types; this document is here for the roles."
    ),
    components(schemas(Problem))
)]
struct AgentDoc;

/// Every operation on `anastro/agent/1`.
pub fn router() -> OpenApiRouter<AppState> {
    OpenApiRouter::with_openapi(AgentDoc::openapi())
        .routes(routes!(register))
        .routes(routes!(heartbeat))
        .merge(crate::cluster::integrations::agent_router())
        .merge(crate::cluster::inference::agent::router())
        .merge(crate::cluster::firewall::agent_router())
}

/// What `apid` serves on `anastro/agent/1`. `machined` admits any endpoint
/// to it, since a new host agent's key isn't known until it registers: the
/// gate lets anyone register, and nothing but a registered host (the
/// `agent` role) any further, before a body is read (the machine routes'
/// run to 64 MiB). Each machine handler still checks the machine is on the
/// caller's host.
pub fn app(state: AppState) -> Router {
    let (router, spec) = router().split_for_parts();
    let policies =
        Arc::new(crate::auth::Policies::from_spec(&spec).expect("x-roles compile to policies"));
    let gate = crate::auth::Gate {
        identities: state
            .db
            .clone()
            .map_or(crate::auth::Identities::None, crate::auth::Identities::Db),
        audit: state.db.clone(),
        policies,
        operators: None,
        deployers: None,
        planners: None,
        ml_dsa: None,
        settings: Default::default(),
    };
    router
        .route_layer(axum::middleware::from_fn_with_state(
            gate,
            crate::auth::gate,
        ))
        .with_state(state)
        .layer(tower_http::trace::TraceLayer::new_for_http())
}

/// The `anastro/agent/1` operations for each method a catch-all route
/// takes, all served by `$handler`: OpenAPI gives each method an operation
/// of its own.
#[rustfmt::skip]
macro_rules! agent_operation {
    ($name:ident, $method:ident, $path:tt, $id:tt, $handler:path) => {
        #[utoipa::path(
            $method,
            path = $path,
            tag = "agent",
            operation_id = $id,
            extensions(("x-roles" = json!(["agent"]))),
            responses((status = 200, description = "Passed on"))
        )]
        async fn $name(
            axum::extract::State(state): axum::extract::State<crate::AppState>,
            req: axum::extract::Request,
        ) -> axum::response::Response {
            axum::handler::Handler::call($handler, req, state).await
        }
    };
}
pub(crate) use agent_operation;

fn peer(peer: Option<Extension<Peer>>) -> Result<EndpointId, ApiError> {
    peer.map(|Extension(Peer(id))| id)
        .ok_or_else(|| ApiError::new(StatusCode::UNAUTHORIZED, "host agents connect over iroh"))
}

/// Register a host agent. The node it runs on vouches for its endpoint with
/// a signature by the node's key, the endpoint the control plane knows the
/// node by: registered in `auth.nodes` (control-plane nodes), or named in
/// this node's signed config (§4.4). Open to endpoints that aren't
/// enrolled: registering is what enrolls one.
#[utoipa::path(
    post,
    path = "/v1/agent/register",
    tag = "agent",
    operation_id = "agent_register",
    request_body(content_type = "application/json", description = "agent-proto's `RegisterRequest`"),
    extensions(("x-roles" = json!(["public"]))),
    responses((status = 200, description = "Registered"), (status = 403, body = Problem))
)]
async fn register(
    State(state): State<AppState>,
    caller: Option<Extension<Peer>>,
    Json(req): Json<RegisterRequest>,
) -> Result<Json<RegisterResponse>, ApiError> {
    let caller = peer(caller)?;
    let db = crate::cluster::db(&state)?;
    if machines::enrollment_revoked(db, &req.node, &caller.to_string()).await? {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "host enrollment revoked; a cluster admin must admit the worker again",
        ));
    }
    let node_key = match machines::node_endpoint(db, &req.node).await? {
        Some(id) => Some(id),
        None => configured_endpoint(&state, &req.node),
    };
    let Some(node_key) = node_key else {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            format!("no endpoint is known for node {:?}", req.node),
        ));
    };
    if !proof_holds(&node_key, &caller, &req.node_proof) {
        tracing::warn!(node = req.node, peer = %caller.fmt_short(), "host agent with a bad node proof");
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "node_proof isn't the node's signature of this endpoint",
        ));
    }
    let host_id = machines::register_host(
        db,
        &req.node,
        &caller.to_string(),
        &req.inventory,
        &req.taints,
    )
    .await?;
    tracing::info!(node = req.node, host = %host_id, peer = %caller.fmt_short(), "host agent registered");
    Ok(Json(RegisterResponse {
        host_id,
        heartbeat_interval_secs: HEARTBEAT_INTERVAL_SECS,
    }))
}

/// `proof` (hex) is `node_key`'s signature of `host`'s node proof message.
pub fn proof_holds(node_key: &str, host: &EndpointId, proof: &str) -> bool {
    let Ok(key) = node_key.parse::<EndpointId>() else {
        return false;
    };
    let Some(sig) = data_encoding::HEXLOWER_PERMISSIVE
        .decode(proof.as_bytes())
        .ok()
        .and_then(|b| <[u8; Signature::LENGTH]>::try_from(b).ok())
        .map(|b| Signature::from_bytes(&b))
    else {
        return false;
    };
    key.verify(&node_proof_message(&host.to_string()), &sig)
        .is_ok()
}

/// The endpoint this node's signed config names for `node`, if `apid` was
/// told where `machined` keeps it.
fn configured_endpoint(state: &AppState, node: &str) -> Option<String> {
    let path = state.node_config.as_ref()?;
    let text = std::fs::read_to_string(path)
        .inspect_err(
            |e| tracing::warn!(path = %path.display(), error = %e, "reading the node's config"),
        )
        .ok()?;
    let signed: SignedConfig = serde_json::from_str(&text).ok()?;
    signed.endpoints.get(node).cloned()
}

/// What the host runs, and back what it should (level-triggered).
#[utoipa::path(
    post,
    path = "/v1/agent/heartbeat",
    tag = "agent",
    operation_id = "agent_heartbeat",
    request_body(content_type = "application/json", description = "agent-proto's `Heartbeat`"),
    extensions(("x-roles" = json!(["agent"]))),
    responses((status = 200, description = "The host's desired set"), (status = 403, body = Problem))
)]
async fn heartbeat(
    State(state): State<AppState>,
    caller: Option<Extension<Peer>>,
    Json(hb): Json<Heartbeat>,
) -> Result<Json<HeartbeatResponse>, ApiError> {
    let caller = peer(caller)?;
    let db = crate::cluster::db(&state)?;
    match machines::heartbeat(db, &caller.to_string(), &hb, HEARTBEAT_INTERVAL_SECS).await? {
        Beat::Ok(mut resp) => {
            if let Err(e) = hardware_beat(db, &hb, &mut resp).await {
                tracing::warn!(host = %hb.host_id, error = %e, "the host's hardware report");
            }
            Ok(Json(resp))
        }
        Beat::Unknown => Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "not a registered host agent; register again",
        )),
    }
}

/// Publish the node's hardware report the host agent passed on, and pass
/// back a benchmark asked of the node (§2.4). Only for the host's own node.
async fn hardware_beat(
    db: &anastro_db::Db,
    hb: &Heartbeat,
    resp: &mut HeartbeatResponse,
) -> Result<(), sqlx::Error> {
    let Some((node, requested, force)) = anastro_db::hardware::for_host(db, hb.host_id).await?
    else {
        return Ok(());
    };
    if let Some(report) = &hb.hardware {
        anastro_db::hardware::publish(db, &node, report).await?;
    }
    resp.benchmark = requested.map(|requested_at| anastro_agent_proto::BenchmarkAsk {
        requested_at,
        force,
    });
    Ok(())
}
