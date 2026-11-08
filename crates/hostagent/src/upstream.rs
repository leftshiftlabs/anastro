//! `dwfsd`'s way to the control plane
//! ([`anastro_agent_proto::dwfsd::UPSTREAM_SOCKET`]): each request on the
//! socket goes out over this host agent's endpoint, so `dwfs/1` and
//! `keyd` see the runner the scheduler granted (§13.2). `/dwfs/1/...` goes
//! to `dwfs/1`, `/dwfs-key/1/...` to `dwfs-key/1`, on the control-plane
//! nodes the node proof names, the first that answers.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use anastro_agent_proto::dwfs_key::KEY_ALPN;
use anastro_agent_proto::dwfsd::{UPSTREAM_DWFS, UPSTREAM_KEY};
use anastro_iroh_transport::{Client, DWFS_ALPN, Endpoint, EndpointAddr, TransportAddr};
use anyhow::Context;
use axum::Router;
use axum::body::Body;
use axum::extract::{Request, State};
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};

use crate::proof::NodeProof;

const CONNECT: Duration = Duration::from_secs(10);
const REQUEST: Duration = Duration::from_secs(60);
/// `RegisterLocations` batches are the biggest bodies.
const MAX_BODY: usize = 64 << 20;

pub struct Upstream {
    endpoint: Endpoint,
    proof: PathBuf,
    clients: tokio::sync::Mutex<HashMap<&'static [u8], Client>>,
    next: AtomicUsize,
}

impl Upstream {
    pub fn new(endpoint: Endpoint, proof: PathBuf) -> Arc<Self> {
        Arc::new(Self {
            endpoint,
            proof,
            clients: tokio::sync::Mutex::default(),
            next: AtomicUsize::new(0),
        })
    }

    /// A connection on `alpn`: the one we have, or one to the next
    /// control-plane node that answers.
    async fn client(&self, alpn: &'static [u8]) -> anyhow::Result<Client> {
        if let Some(c) = self.clients.lock().await.get(alpn) {
            return Ok(c.clone());
        }
        let proof = NodeProof::read(&self.proof)?
            .with_context(|| format!("no node proof at {} yet", self.proof.display()))?;
        let n = proof.control_plane.len();
        anyhow::ensure!(n > 0, "the node proof names no control-plane node");
        let mut last = None;
        for _ in 0..n {
            let cp = &proof.control_plane[self.next.fetch_add(1, Ordering::Relaxed) % n];
            let addr = match cp.endpoint_id.parse() {
                Ok(id) => EndpointAddr::new(id)
                    .with_addrs(cp.addrs.iter().copied().map(TransportAddr::Ip)),
                Err(e) => {
                    last = Some(anyhow::anyhow!("{}: endpoint ID: {e}", cp.name));
                    continue;
                }
            };
            match tokio::time::timeout(CONNECT, Client::connect(&self.endpoint, addr, alpn)).await {
                Ok(Ok(c)) => {
                    self.clients.lock().await.insert(alpn, c.clone());
                    return Ok(c);
                }
                Ok(Err(e)) => last = Some(e.context(cp.name.clone())),
                Err(_) => last = Some(anyhow::anyhow!("{}: timed out", cp.name)),
            }
        }
        Err(last.expect("tried one"))
    }

    async fn forget(&self, alpn: &'static [u8]) {
        self.clients.lock().await.remove(alpn);
    }
}

pub fn router(upstream: Arc<Upstream>) -> Router {
    Router::new().fallback(forward).with_state(upstream)
}

async fn forward(State(up): State<Arc<Upstream>>, req: Request) -> Response {
    let target = req
        .uri()
        .path_and_query()
        .map(|p| p.as_str().to_owned())
        .unwrap_or_default();
    let (alpn, path) = if let Some(p) = target.strip_prefix(UPSTREAM_DWFS) {
        (DWFS_ALPN, p.to_owned())
    } else if let Some(p) = target.strip_prefix(UPSTREAM_KEY) {
        (KEY_ALPN, p.to_owned())
    } else {
        return (StatusCode::NOT_FOUND, "not /dwfs/1 or /dwfs-key/1").into_response();
    };
    let method = req.method().clone();
    let body = match axum::body::to_bytes(req.into_body(), MAX_BODY).await {
        Ok(b) => b,
        Err(e) => return (StatusCode::BAD_REQUEST, e.to_string()).into_response(),
    };
    let json = (!body.is_empty()).then(|| body.to_vec());
    let mut last = None;
    // A connection that went stale is dropped and the request tried once
    // more on a fresh one.
    for _ in 0..2 {
        let client = match up.client(alpn).await {
            Ok(c) => c,
            Err(e) => {
                last = Some(e);
                continue;
            }
        };
        match tokio::time::timeout(REQUEST, client.request(method.clone(), &path, json.clone()))
            .await
        {
            Ok(Ok(resp)) => {
                let (parts, body) = resp.into_parts();
                let mut out = Response::new(Body::from(body));
                *out.status_mut() = parts.status;
                if let Some(ct) = parts.headers.get(header::CONTENT_TYPE) {
                    out.headers_mut().insert(header::CONTENT_TYPE, ct.clone());
                }
                return out;
            }
            Ok(Err(e)) => last = Some(e),
            Err(_) => last = Some(anyhow::anyhow!("{path}: timed out")),
        }
        up.forget(alpn).await;
    }
    let e = last.expect("tried");
    tracing::warn!(
        path,
        error = format!("{e:#}"),
        "forwarding to the control plane"
    );
    (
        StatusCode::BAD_GATEWAY,
        format!("the control plane didn't answer: {e:#}"),
    )
        .into_response()
}
