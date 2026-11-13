//! `dwfsd`'s side of `dwfs/1` and `dwfs-key/1` (§13.10, §13.13), as a
//! trait so the runner can be tested against a control plane in memory.
//! [`Upstream`] is the real one: HTTP on the host agent's upstream socket,
//! which forwards each request over the host agent's iroh endpoint, so the
//! runner is the host agent's endpoint, the one the scheduler granted.

use std::collections::BTreeMap;
use std::path::PathBuf;

use anastro_agent_proto::dwfs_key::{UnwrapRequest, UnwrapResponse};
use anastro_agent_proto::dwfsd::{UPSTREAM_DWFS, UPSTREAM_KEY};
use anastro_api_types::dwfs::{
    AcquireLease, CommitResult, CommitSnapshot, LeaseMode, Locations, LookupLocations, PresignPuts,
    RegisterLocations, Snapshot, WithLease,
};
use anyhow::Context;
use axum::http::{Method, Request, StatusCode, header};
use bytes::Bytes;
use http_body_util::{BodyExt, Full};
use hyper_util::rt::TokioIo;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use time::OffsetDateTime;
use uuid::Uuid;

/// A lease as `dwfs/1` answers it. Credentials stay JSON: the store's
/// provider decides their shape ([`crate::store::access`]).
#[derive(Debug, Clone, Deserialize)]
pub struct Lease {
    pub id: Uuid,
    pub mode: LeaseMode,
    pub epoch: i64,
    pub org: Uuid,
    pub workspace: Uuid,
    pub lineage: Uuid,
    #[serde(default)]
    pub branch: Option<Uuid>,
    /// RW: the branch head when granted.
    #[serde(default)]
    pub snapshot: Option<String>,
    #[serde(with = "time::serde::rfc3339")]
    pub expires_at: OffsetDateTime,
    pub token: String,
    #[serde(default)]
    pub credentials: Option<serde_json::Value>,
    pub renew_every_secs: u64,
    pub pause_after_secs: u64,
    /// The lineage's LMK and the org's OCK, wrapped (base64), for `keyd`.
    #[serde(default)]
    pub wrapped_lmk: Option<String>,
    #[serde(default)]
    pub wrapped_ock: Option<String>,
}

/// One presigned PUT (§12.3): `file://` for a `local` store.
#[derive(Debug, Clone, Deserialize)]
pub struct Put {
    pub url: String,
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
}

/// A refusal from the control plane (as opposed to not reaching it).
#[derive(Debug)]
pub struct Status {
    pub code: StatusCode,
    pub detail: String,
}

impl std::fmt::Display for Status {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.code, self.detail)
    }
}

impl std::error::Error for Status {}

/// The control plane's answer's status, if it answered.
pub fn status(e: &anyhow::Error) -> Option<StatusCode> {
    e.chain()
        .find_map(|c| c.downcast_ref::<Status>())
        .map(|s| s.code)
}

#[async_trait::async_trait]
pub trait ControlPlane: Send + Sync {
    async fn acquire(&self, branch: Uuid) -> anyhow::Result<Lease>;
    /// A read-only lease on a Portable snapshot, for reading it (§13.11).
    async fn acquire_ro(&self, snapshot: &str) -> anyhow::Result<Lease>;
    async fn renew(&self, lease: Uuid) -> anyhow::Result<Lease>;
    async fn release(&self, lease: Uuid) -> anyhow::Result<()>;
    async fn presign(&self, lease: Uuid, req: &PresignPuts) -> anyhow::Result<Vec<Put>>;
    async fn commit(&self, branch: Uuid, req: &CommitSnapshot) -> anyhow::Result<CommitResult>;
    async fn register(&self, req: &RegisterLocations) -> anyhow::Result<()>;
    async fn lookup(&self, req: &LookupLocations) -> anyhow::Result<Locations>;
    async fn snapshot(&self, id: &str) -> anyhow::Result<Snapshot>;
    async fn mark_portable(&self, id: &str, lease: Uuid) -> anyhow::Result<()>;
    async fn unwrap(&self, req: &UnwrapRequest) -> anyhow::Result<UnwrapResponse>;
}

/// Through the host agent ([`anastro_agent_proto::dwfsd::UPSTREAM_SOCKET`]).
#[derive(Debug, Clone)]
pub struct Upstream {
    socket: PathBuf,
}

impl Upstream {
    pub fn new(socket: impl Into<PathBuf>) -> Self {
        Self {
            socket: socket.into(),
        }
    }

    pub(crate) async fn call(
        &self,
        method: Method,
        path: String,
        body: Option<Vec<u8>>,
    ) -> anyhow::Result<Bytes> {
        let stream = tokio::net::UnixStream::connect(&self.socket)
            .await
            .with_context(|| {
                format!("connecting to the host agent at {}", self.socket.display())
            })?;
        let (mut sender, conn) =
            hyper::client::conn::http1::handshake(TokioIo::new(stream)).await?;
        tokio::spawn(conn);
        let mut req = Request::builder()
            .method(method)
            .uri(&path)
            .header(header::HOST, "anastro");
        if body.is_some() {
            req = req.header(header::CONTENT_TYPE, "application/json");
        }
        let resp = tokio::time::timeout(
            std::time::Duration::from_secs(60),
            sender.send_request(req.body(Full::new(Bytes::from(body.unwrap_or_default())))?),
        )
        .await
        .with_context(|| format!("{path}: timed out"))??;
        let code = resp.status();
        let bytes = resp.into_body().collect().await?.to_bytes();
        if !code.is_success() {
            let detail = serde_json::from_slice::<serde_json::Value>(&bytes)
                .ok()
                .and_then(|v| v.get("detail")?.as_str().map(str::to_owned))
                .unwrap_or_else(|| String::from_utf8_lossy(&bytes).trim().to_owned());
            return Err(Status { code, detail }).with_context(|| path.clone());
        }
        Ok(bytes)
    }

    async fn json<T: DeserializeOwned>(
        &self,
        method: Method,
        path: String,
        body: Option<Vec<u8>>,
    ) -> anyhow::Result<T> {
        let bytes = self.call(method, path.clone(), body).await?;
        serde_json::from_slice(&bytes).with_context(|| format!("{path}: response"))
    }

    fn dwfs(path: &str) -> String {
        format!("{UPSTREAM_DWFS}{path}")
    }
}

fn body(v: &impl serde::Serialize) -> Option<Vec<u8>> {
    Some(serde_json::to_vec(v).expect("serializes"))
}

#[async_trait::async_trait]
impl ControlPlane for Upstream {
    async fn acquire(&self, branch: Uuid) -> anyhow::Result<Lease> {
        let req = AcquireLease {
            mode: LeaseMode::Rw,
            branch: Some(branch),
            snapshot: None,
        };
        self.json(Method::POST, Self::dwfs("/v1/leases"), body(&req))
            .await
    }

    async fn acquire_ro(&self, snapshot: &str) -> anyhow::Result<Lease> {
        let req = AcquireLease {
            mode: LeaseMode::Ro,
            branch: None,
            snapshot: Some(snapshot.to_owned()),
        };
        self.json(Method::POST, Self::dwfs("/v1/leases"), body(&req))
            .await
    }

    async fn renew(&self, lease: Uuid) -> anyhow::Result<Lease> {
        self.json(
            Method::POST,
            Self::dwfs(&format!("/v1/leases/{lease}/renew")),
            None,
        )
        .await
    }

    async fn release(&self, lease: Uuid) -> anyhow::Result<()> {
        self.call(
            Method::DELETE,
            Self::dwfs(&format!("/v1/leases/{lease}")),
            None,
        )
        .await
        .map(drop)
    }

    async fn presign(&self, lease: Uuid, req: &PresignPuts) -> anyhow::Result<Vec<Put>> {
        self.json(
            Method::POST,
            Self::dwfs(&format!("/v1/leases/{lease}/presign")),
            body(req),
        )
        .await
    }

    async fn commit(&self, branch: Uuid, req: &CommitSnapshot) -> anyhow::Result<CommitResult> {
        self.json(
            Method::POST,
            Self::dwfs(&format!("/v1/branches/{branch}/commit")),
            body(req),
        )
        .await
    }

    async fn register(&self, req: &RegisterLocations) -> anyhow::Result<()> {
        self.call(Method::POST, Self::dwfs("/v1/locations"), body(req))
            .await
            .map(drop)
    }

    async fn lookup(&self, req: &LookupLocations) -> anyhow::Result<Locations> {
        self.json(Method::POST, Self::dwfs("/v1/locations/lookup"), body(req))
            .await
    }

    async fn snapshot(&self, id: &str) -> anyhow::Result<Snapshot> {
        self.json(
            Method::GET,
            Self::dwfs(&format!("/v1/snapshots/{id}")),
            None,
        )
        .await
    }

    async fn mark_portable(&self, id: &str, lease: Uuid) -> anyhow::Result<()> {
        self.call(
            Method::POST,
            Self::dwfs(&format!("/v1/snapshots/{id}/portable")),
            body(&WithLease { lease }),
        )
        .await
        .map(drop)
    }

    async fn unwrap(&self, req: &UnwrapRequest) -> anyhow::Result<UnwrapResponse> {
        self.json(Method::POST, format!("{UPSTREAM_KEY}/v1/unwrap"), body(req))
            .await
    }
}
