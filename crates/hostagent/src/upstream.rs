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
    if let Some(target) = target.strip_prefix("/dwfs-peer/1/") {
        let Some((endpoint, path)) = target.split_once('/') else {
            return StatusCode::BAD_REQUEST.into_response();
        };
        let peer = match anastro_iroh_transport::parse_ticket(endpoint).or_else(|_| {
            endpoint
                .parse::<anastro_iroh_transport::EndpointId>()
                .map(EndpointAddr::new)
                .map_err(|e| anyhow::anyhow!("peer endpoint: {e}"))
        }) {
            Ok(p) => p,
            Err(_) => return StatusCode::BAD_REQUEST.into_response(),
        };
        let method = req.method().clone();
        let body = match axum::body::to_bytes(req.into_body(), MAX_BODY).await {
            Ok(b) => b,
            Err(_) => return StatusCode::BAD_REQUEST.into_response(),
        };
        let result = async {
            let c = tokio::time::timeout(
                CONNECT,
                Client::connect(&up.endpoint, peer, anastro_iroh_transport::PEER_ALPN),
            )
            .await??;
            let response = tokio::time::timeout(
                REQUEST,
                c.request_streaming(method, &format!("/{path}"), Some(body.to_vec())),
            )
            .await??;
            let (parts, body) = response.into_parts();
            let body =
                tokio::time::timeout(REQUEST, axum::body::to_bytes(Body::new(body), 32 << 20))
                    .await??;
            Ok::<_, anyhow::Error>(axum::http::Response::from_parts(parts, body))
        }
        .await;
        return match result {
            Ok(r) => {
                let (parts, body) = r.into_parts();
                let mut r = Response::new(Body::from(body));
                *r.status_mut() = parts.status;
                r
            }
            Err(e) => (StatusCode::BAD_GATEWAY, e.to_string()).into_response(),
        };
    }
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::proof::ControlPlaneNode;
    use anastro_iroh_transport::{self as iroh, Peer, SecretKey};
    use axum::Extension;
    use axum::http::Method;
    use tower::ServiceExt;

    fn echo(alpn: &'static str) -> Router {
        Router::new().fallback(
            move |Extension(Peer(p)): Extension<Peer>, req: Request| async move {
                let path = req.uri().to_string();
                let body = axum::body::to_bytes(req.into_body(), 1 << 20)
                    .await
                    .unwrap();
                axum::Json(serde_json::json!({
                    "alpn": alpn, "peer": p.to_string(), "path": path,
                    "body": String::from_utf8_lossy(&body),
                }))
            },
        )
    }

    async fn call(app: &Router, method: Method, path: &str, body: &str) -> serde_json::Value {
        let req = Request::builder()
            .method(method)
            .uri(path)
            .body(Body::from(body.to_owned()))
            .unwrap();
        let resp = app.clone().oneshot(req).await.unwrap();
        assert!(resp.status().is_success(), "{}", resp.status());
        let bytes = axum::body::to_bytes(resp.into_body(), 1 << 20)
            .await
            .unwrap();
        serde_json::from_slice(&bytes).unwrap()
    }

    /// `dwfsd`'s requests reach `dwfs/1` and `dwfs-key/1` as this host
    /// agent's endpoint, on the first control-plane node that answers.
    #[tokio::test]
    async fn forwards_as_the_host_agent() {
        let opts = iroh::Options {
            listen: Some("127.0.0.1:0".parse().unwrap()),
            ..Default::default()
        };
        let cp = iroh::bind(SecretKey::generate(), &opts).await.unwrap();
        let addr = cp.addr();
        let _router = iroh::serve(
            cp,
            vec![
                (DWFS_ALPN, iroh::Handler::Router(echo("dwfs"))),
                (KEY_ALPN, iroh::Handler::Router(echo("key"))),
            ],
            None,
        );
        let host = iroh::bind(SecretKey::generate(), &opts).await.unwrap();
        let dir = tempfile::tempdir().unwrap();
        let proof = dir.path().join("proof.json");
        let control_plane = vec![
            ControlPlaneNode {
                name: "gone".into(),
                endpoint_id: "not an endpoint".into(),
                addrs: vec![],
                relay_url: None,
            },
            ControlPlaneNode {
                name: "cp1".into(),
                endpoint_id: addr.id.to_string(),
                addrs: addr.ip_addrs().copied().collect(),
                relay_url: None,
            },
        ];
        let p = NodeProof::sign(&SecretKey::generate(), "w1", host.id(), control_plane, None);
        std::fs::write(&proof, serde_json::to_vec(&p).unwrap()).unwrap();
        let app = router(Upstream::new(host.clone(), proof));

        let v = call(&app, Method::POST, "/dwfs/1/v1/leases?x=1", "{\"a\":1}").await;
        assert_eq!(
            (v["alpn"].as_str(), v["path"].as_str(), v["body"].as_str()),
            (Some("dwfs"), Some("/v1/leases?x=1"), Some("{\"a\":1}"))
        );
        assert_eq!(v["peer"], host.id().to_string());
        let v = call(&app, Method::POST, "/dwfs-key/1/v1/unwrap", "{}").await;
        assert_eq!(
            (v["alpn"].as_str(), v["path"].as_str()),
            (Some("key"), Some("/v1/unwrap"))
        );
        assert_eq!(v["peer"], host.id().to_string());

        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/v1/else")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::NOT_FOUND);
    }
}
