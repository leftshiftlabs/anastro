//! `apid`'s side of `opd`: one HTTP/1.1 request per connection on its socket.

use std::path::PathBuf;

use axum::body::Body;
use http_body_util::BodyExt;
use hyper::Request;
use hyper_util::rt::TokioIo;
use serde::Serialize;
use serde::de::DeserializeOwned;
use tower::ServiceExt;

use super::{
    Connect, Connected, GetItem, ItemFields, ItemSummary, Keys, ListItems, OpError, Rekey, Resolve,
    Resolved, Rewrapped, Save, Saved, Token, Vault,
};

#[derive(Clone)]
pub enum OpdClient {
    Socket(PathBuf),
    /// `opd`'s router in this process (tests).
    InProcess(axum::Router),
}

impl std::fmt::Debug for OpdClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Socket(p) => write!(f, "OpdClient({})", p.display()),
            Self::InProcess(_) => f.write_str("OpdClient(in process)"),
        }
    }
}

impl OpdClient {
    async fn call<Req: Serialize, Resp: DeserializeOwned>(
        &self,
        path: &str,
        body: &Req,
    ) -> Result<Resp, OpError> {
        let req = Request::post(path)
            .header("host", "opd")
            .header("content-type", "application/json")
            .body(Body::from(serde_json::to_vec(body).expect("serializes")))
            .expect("request builds");
        let unreachable = |e: &dyn std::fmt::Display| OpError::failed(format!("reaching opd: {e}"));
        let (status, bytes) = match self {
            Self::InProcess(router) => {
                let resp = router
                    .clone()
                    .oneshot(req)
                    .await
                    .map_err(|e| unreachable(&e))?;
                let status = resp.status();
                let body = resp
                    .into_body()
                    .collect()
                    .await
                    .map_err(|e| unreachable(&e))?;
                (status, body.to_bytes())
            }
            Self::Socket(path) => {
                let stream = tokio::net::UnixStream::connect(path)
                    .await
                    .map_err(|e| unreachable(&e))?;
                let (mut send, conn) = hyper::client::conn::http1::handshake(TokioIo::new(stream))
                    .await
                    .map_err(|e| unreachable(&e))?;
                tokio::spawn(conn);
                let resp = send.send_request(req).await.map_err(|e| unreachable(&e))?;
                let status = resp.status();
                let body = resp
                    .into_body()
                    .collect()
                    .await
                    .map_err(|e| unreachable(&e))?;
                (status, body.to_bytes())
            }
        };
        if status.is_success() {
            serde_json::from_slice(&bytes).map_err(|e| unreachable(&e))
        } else {
            Err(serde_json::from_slice(&bytes)
                .unwrap_or_else(|_| OpError::failed(format!("opd answered {status}"))))
        }
    }

    pub async fn connect(&self, req: &Connect) -> Result<Connected, OpError> {
        self.call("/v1/connect", req).await
    }

    pub async fn vaults(&self, token: &Token) -> Result<Vec<Vault>, OpError> {
        self.call("/v1/vaults", token).await
    }

    pub async fn items(&self, req: &ListItems) -> Result<Vec<ItemSummary>, OpError> {
        self.call("/v1/items", req).await
    }

    pub async fn item(&self, req: &GetItem) -> Result<ItemFields, OpError> {
        self.call("/v1/item", req).await
    }

    pub async fn resolve(&self, req: &Resolve) -> Result<Resolved, OpError> {
        self.call("/v1/resolve", req).await
    }

    pub async fn save(&self, req: &Save) -> Result<Saved, OpError> {
        self.call("/v1/save", req).await
    }

    pub async fn rewrap(&self, token: &Token) -> Result<Rewrapped, OpError> {
        self.call("/v1/rewrap", token).await
    }

    /// Wrap a token's data key again with `opd`'s current key.
    pub async fn rekey(&self, req: &Rekey) -> Result<Rewrapped, OpError> {
        self.call("/v1/rekey", req).await
    }

    pub async fn keys(&self) -> Result<Keys, OpError> {
        self.call("/v1/keys", &serde_json::json!({})).await
    }
}
