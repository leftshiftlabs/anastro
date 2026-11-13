//! Route peer ciphertext reads to the root-owned runners inside Tart VMs.
//! Preserve the authenticated iroh peer, so each runner checks its live lease.
use crate::vm::Manager;
use anastro_iroh_transport::Peer;
use axum::{
    Extension, Json, Router,
    body::{Body, to_bytes},
    extract::State,
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::post,
};
use http_body_util::Full;
use hyper_util::rt::TokioIo;
use serde_json::Value;
use std::{path::Path, sync::Arc, time::Duration};
use tokio::io::AsyncWriteExt;
use uuid::Uuid;

pub fn router(manager: Arc<Manager>) -> Router {
    Router::new()
        .route("/v1/object", post(fetch))
        .route("/v1/handoff", post(handoff))
        .with_state(manager)
}

async fn call(socket: &Path, peer: Peer, path: &str, body: Vec<u8>) -> anyhow::Result<Response> {
    let mut stream = tokio::net::UnixStream::connect(socket).await?;
    stream.write_all(format!("{}\n", peer.0).as_bytes()).await?;
    let (mut sender, conn) = hyper::client::conn::http1::handshake(TokioIo::new(stream)).await?;
    tokio::spawn(conn);
    let response = sender
        .send_request(
            hyper::Request::builder()
                .method("POST")
                .uri(path)
                .header("host", "dwfsd")
                .header("content-type", "application/json")
                .body(Full::new(bytes::Bytes::from(body)))?,
        )
        .await?;
    let (parts, body) = response.into_parts();
    Ok(Response::from_parts(
        parts,
        Body::from(to_bytes(Body::new(body), 32 << 20).await?),
    ))
}

async fn fetch(
    State(manager): State<Arc<Manager>>,
    Extension(peer): Extension<Peer>,
    Json(request): Json<Value>,
) -> Response {
    let Some(org) = request["org"].as_str().and_then(|s| s.parse::<Uuid>().ok()) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let body = serde_json::to_vec(&request).expect("JSON serializes");
    for machine in manager.machines() {
        if machine.macos() && machine.boot_workspace().is_some_and(|ws| ws.org == org) {
            match tokio::time::timeout(
                Duration::from_secs(65),
                call(
                    &machine.dir().join("peer.sock"),
                    peer,
                    "/v1/object",
                    body.clone(),
                ),
            )
            .await
            {
                Ok(Ok(response)) if response.status() == StatusCode::NOT_FOUND => {}
                Ok(Ok(response)) => return response,
                _ => {}
            }
        }
    }
    StatusCode::NOT_FOUND.into_response()
}

async fn handoff(
    State(manager): State<Arc<Manager>>,
    Extension(peer): Extension<Peer>,
    Json(request): Json<Value>,
) -> Response {
    let Some((org, branch)) = request["org"]
        .as_str()
        .and_then(|s| s.parse::<Uuid>().ok())
        .zip(
            request["branch"]
                .as_str()
                .and_then(|s| s.parse::<Uuid>().ok()),
        )
    else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    for machine in manager.machines() {
        if machine.macos()
            && machine
                .boot_workspace()
                .is_some_and(|ws| ws.org == org && ws.branch == branch)
        {
            let body = serde_json::to_vec(&request).expect("JSON serializes");
            return match tokio::time::timeout(
                Duration::from_secs(65),
                call(&machine.dir().join("peer.sock"), peer, "/v1/handoff", body),
            )
            .await
            {
                Ok(Ok(response)) => response,
                _ => StatusCode::BAD_GATEWAY.into_response(),
            };
        }
    }
    StatusCode::NOT_FOUND.into_response()
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::Request;

    #[tokio::test]
    async fn forwards_ciphertext_and_the_authenticated_peer() {
        let dir = tempfile::tempdir_in("/tmp").unwrap();
        let socket = dir.path().join("peer.sock");
        let listener = tokio::net::UnixListener::bind(&socket).unwrap();
        let peer = Peer(anastro_iroh_transport::SecretKey::generate().public());
        let app = Router::new().route(
            "/v1/{action}",
            post(
                move |axum::extract::Path(action): axum::extract::Path<String>,
                      Extension(actual): Extension<Peer>,
                      req: Request<Body>| async move {
                    assert!(["object", "handoff"].contains(&action.as_str()));
                    assert_eq!(actual.0, peer.0);
                    let body = to_bytes(req.into_body(), 1024).await.unwrap();
                    assert_eq!(body.as_ref(), b"{\"org\":\"test\"}");
                    (
                        [("content-type", "application/octet-stream")],
                        vec![0u8, 1, 255],
                    )
                },
            ),
        );
        let server = tokio::spawn(anastro_iroh_transport::serve_forwarded(listener, app));
        for path in ["/v1/object", "/v1/handoff"] {
            let response = call(&socket, peer, path, br#"{"org":"test"}"#.to_vec())
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::OK);
            assert_eq!(
                response.headers()["content-type"],
                "application/octet-stream"
            );
            assert_eq!(
                to_bytes(response.into_body(), 1024).await.unwrap().as_ref(),
                &[0, 1, 255]
            );
        }
        server.abort();
    }
}
