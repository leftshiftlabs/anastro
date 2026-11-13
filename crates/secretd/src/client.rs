//! A local consumer's side of `secretd`'s socket: `apid` for the cluster
//! API (§8.3), passing who it acts for as `x-anastro-by`.

use std::path::PathBuf;

use anastro_api_types::secrets::{
    RekeyStatus, RevealSecret, RotateSecret, SecretValue, SetSecret, StoredSecret,
};
use bytes::Bytes;
use http_body_util::{BodyExt, Full};
use hyper::{Method, Request, StatusCode};
use hyper_util::rt::TokioIo;
use serde::de::DeserializeOwned;

#[derive(Debug, Clone)]
pub struct Client {
    socket: PathBuf,
}

/// What went wrong, as `secretd` put it: a status and problem detail.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Error {
    pub status: StatusCode,
    pub detail: String,
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "secretd: {}: {}", self.status, self.detail)
    }
}

impl std::error::Error for Error {}

impl Client {
    pub fn new(socket: impl Into<PathBuf>) -> Self {
        Self {
            socket: socket.into(),
        }
    }

    pub async fn list(&self) -> Result<Vec<StoredSecret>, Error> {
        self.call(Method::GET, "/v1/secrets", None, None).await
    }

    pub async fn set(&self, by: &str, req: &SetSecret) -> Result<StoredSecret, Error> {
        self.call(Method::PUT, "/v1/secrets", Some(by), Some(json(req)))
            .await
    }

    pub async fn rotate(&self, by: &str, req: &RotateSecret) -> Result<StoredSecret, Error> {
        self.call(
            Method::POST,
            "/v1/secrets/rotate",
            Some(by),
            Some(json(req)),
        )
        .await
    }

    pub async fn reveal(&self, by: &str, req: &RevealSecret) -> Result<SecretValue, Error> {
        self.call(
            Method::POST,
            "/v1/secrets/reveal",
            Some(by),
            Some(json(req)),
        )
        .await
    }

    /// A value this process runs with, recorded as read by its uid.
    pub async fn read(&self, path: &str) -> Result<SecretValue, Error> {
        self.call(
            Method::GET,
            &format!("/v1/secrets/value?path={path}"),
            None,
            None,
        )
        .await
    }

    pub async fn remove(&self, by: &str, path: &str) -> Result<(), Error> {
        let _: serde_json::Value = self
            .call(
                Method::DELETE,
                &format!("/v1/secrets?path={path}"),
                Some(by),
                None,
            )
            .await?;
        Ok(())
    }

    pub async fn rekey(&self, by: &str) -> Result<RekeyStatus, Error> {
        self.call(Method::POST, "/v1/rekey", Some(by), None).await
    }

    pub async fn claim_consumer_rollout(&self, node: &str) -> Result<bool, Error> {
        self.call(
            Method::POST,
            "/v1/consumer-rollout",
            None,
            Some(json(&node)),
        )
        .await
    }
    pub async fn pin_consumer_rollout(&self, node: &str) -> Result<bool, Error> {
        self.call(
            Method::POST,
            "/v1/consumer-rollout/pin",
            None,
            Some(json(&node)),
        )
        .await
    }
    pub async fn release_consumer_rollout(&self, node: &str) -> Result<(), Error> {
        self.call(
            Method::DELETE,
            "/v1/consumer-rollout",
            None,
            Some(json(&node)),
        )
        .await
    }

    async fn call<T: DeserializeOwned>(
        &self,
        method: Method,
        path: &str,
        by: Option<&str>,
        body: Option<Vec<u8>>,
    ) -> Result<T, Error> {
        let unavailable = |e: &dyn std::fmt::Display| Error {
            status: StatusCode::SERVICE_UNAVAILABLE,
            detail: format!("secretd isn't reachable on this node: {e}"),
        };
        let stream = tokio::net::UnixStream::connect(&self.socket)
            .await
            .map_err(|e| unavailable(&e))?;
        let (mut sender, conn) = hyper::client::conn::http1::handshake(TokioIo::new(stream))
            .await
            .map_err(|e| unavailable(&e))?;
        tokio::spawn(conn);
        let mut req = Request::builder()
            .method(method)
            .uri(path)
            .header(hyper::header::HOST, "secretd");
        if let Some(by) = by {
            req = req.header("x-anastro-by", by);
        }
        if body.is_some() {
            req = req.header(hyper::header::CONTENT_TYPE, "application/json");
        }
        let req = req
            .body(Full::new(Bytes::from(body.unwrap_or_default())))
            .expect("a valid request");
        let resp = sender
            .send_request(req)
            .await
            .map_err(|e| unavailable(&e))?;
        let status = resp.status();
        let bytes = resp
            .into_body()
            .collect()
            .await
            .map_err(|e| unavailable(&e))?
            .to_bytes();
        if !status.is_success() {
            let detail = serde_json::from_slice::<serde_json::Value>(&bytes)
                .ok()
                .and_then(|v| v["detail"].as_str().map(str::to_owned))
                .unwrap_or_else(|| String::from_utf8_lossy(&bytes).into_owned());
            return Err(Error { status, detail });
        }
        let bytes = if bytes.is_empty() {
            Bytes::from_static(b"null")
        } else {
            bytes
        };
        serde_json::from_slice(&bytes).map_err(|e| Error {
            status: StatusCode::BAD_GATEWAY,
            detail: format!("secretd answered with something else: {e}"),
        })
    }
}

fn json(v: &impl serde::Serialize) -> Vec<u8> {
    serde_json::to_vec(v).expect("serializes")
}
