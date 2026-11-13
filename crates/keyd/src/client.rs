//! `apid`'s side of `keyd`'s local socket: new wrapped keys for the catalog,
//! and org shreds (§13.13).

use std::path::PathBuf;

use anastro_agent_proto::dwfs_key::{GenerateKey, KeyKind, WrappedKey};
use anyhow::{Context, bail};
use bytes::Bytes;
use http_body_util::{BodyExt, Full};
use hyper::{Method, Request};
use hyper_util::rt::TokioIo;
use uuid::Uuid;

#[derive(Debug, Clone)]
pub struct Admin {
    socket: PathBuf,
}

impl Admin {
    pub fn new(socket: impl Into<PathBuf>) -> Self {
        Self {
            socket: socket.into(),
        }
    }

    /// A new OCK for the org, or LMK for one of its lineages, wrapped with
    /// the org's KEK. Store it in the catalog; only runners with a lease get
    /// it unwrapped.
    pub async fn generate(
        &self,
        org: Uuid,
        kind: KeyKind,
        lineage: Option<Uuid>,
    ) -> anyhow::Result<WrappedKey> {
        let body = serde_json::to_vec(&GenerateKey { kind, lineage })?;
        let (status, body) = self
            .call(Method::POST, &format!("/v1/orgs/{org}/keys"), Some(body))
            .await?;
        if !status.is_success() {
            bail!("keyd: {status}: {}", String::from_utf8_lossy(&body));
        }
        Ok(serde_json::from_slice(&body)?)
    }

    /// Destroy the org's KEK: every key it wrapped is gone with it.
    pub async fn shred(&self, org: Uuid) -> anyhow::Result<()> {
        let (status, body) = self
            .call(Method::DELETE, &format!("/v1/orgs/{org}/kek"), None)
            .await?;
        if !status.is_success() {
            bail!("keyd: {status}: {}", String::from_utf8_lossy(&body));
        }
        Ok(())
    }

    pub async fn rekey(&self) -> anyhow::Result<anastro_api_types::secrets::RekeyStatus> {
        let (status, body) = self.call(Method::POST, "/v1/rekey", None).await?;
        if !status.is_success() {
            bail!("keyd: {status}: {}", String::from_utf8_lossy(&body));
        }
        Ok(serde_json::from_slice(&body)?)
    }

    async fn call(
        &self,
        method: Method,
        path: &str,
        json: Option<Vec<u8>>,
    ) -> anyhow::Result<(hyper::StatusCode, Bytes)> {
        let stream = tokio::net::UnixStream::connect(&self.socket)
            .await
            .with_context(|| format!("connecting to keyd at {}", self.socket.display()))?;
        let (mut sender, conn) =
            hyper::client::conn::http1::handshake(TokioIo::new(stream)).await?;
        tokio::spawn(conn);
        let mut req = Request::builder()
            .method(method)
            .uri(path)
            .header(hyper::header::HOST, "keyd");
        if json.is_some() {
            req = req.header(hyper::header::CONTENT_TYPE, "application/json");
        }
        let resp = sender
            .send_request(req.body(Full::new(Bytes::from(json.unwrap_or_default())))?)
            .await?;
        let status = resp.status();
        Ok((status, resp.into_body().collect().await?.to_bytes()))
    }
}
