//! Complete ciphertext objects over iroh. Every request is authorized online;
//! revoked RO grants and fenced RW writers cannot reuse a signed token.
use crate::{control::Upstream, runner::Runner, store::LeaseCell};
use anastro_api_types::dwfs::PeerAuthorization;
use anastro_dwfs_engine::remote::{ObjectKey, PeerObjects};
use anastro_dwfs_engine::{Error, Result};
use axum::{
    Extension, Json, Router,
    extract::State,
    http::{Method, StatusCode},
    response::{IntoResponse, Response},
    routing::post,
};
use bytes::Bytes;
use serde::{Deserialize, Serialize};
use std::{path::Path, sync::Arc};
use uuid::Uuid;

pub struct PeerClient {
    up: Upstream,
}
impl PeerClient {
    pub fn new(socket: &Path) -> Self {
        Self {
            up: Upstream::new(socket),
        }
    }
    async fn authorize(&self, req: &PeerAuthorization) -> anyhow::Result<()> {
        self.up
            .call(
                Method::POST,
                "/dwfs/1/v1/leases/authorize-peer".into(),
                Some(serde_json::to_vec(req)?),
            )
            .await?;
        Ok(())
    }
}
#[derive(Serialize, Deserialize)]
struct Fetch {
    token: String,
    org: Uuid,
    kind: String,
    id: String,
}

pub struct Sources {
    pub client: Arc<PeerClient>,
    pub lease: LeaseCell,
    pub providers: Vec<String>,
    routes: tokio::sync::OnceCell<Vec<anastro_api_types::dwfs::PeerRoute>>,
}
impl Sources {
    pub fn new(client: Arc<PeerClient>, lease: LeaseCell, providers: Vec<String>) -> Self {
        Self {
            client,
            lease,
            providers,
            routes: tokio::sync::OnceCell::new(),
        }
    }
}
#[async_trait::async_trait]
impl PeerObjects for Sources {
    async fn get(&self, key: ObjectKey, lan: bool) -> Result<Bytes> {
        let lease = self.lease.read().expect("lease").clone();
        let (kind, id) = match key {
            ObjectKey::Pack(p) => ("pack", p.to_string()),
            ObjectKey::Snapshot(s) => ("snapshot", s.to_string()),
        };
        let mut last = Error::Missing(id.clone());
        let routes = self
            .routes
            .get_or_try_init(|| async {
                let request = anastro_api_types::dwfs::PeerRoutes {
                    lease: lease.id,
                    providers: self.providers.iter().take(16).cloned().collect(),
                };
                let b = self
                    .client
                    .up
                    .call(
                        Method::POST,
                        "/dwfs/1/v1/peers".into(),
                        Some(serde_json::to_vec(&request)?),
                    )
                    .await?;
                Ok::<Vec<anastro_api_types::dwfs::PeerRoute>, anyhow::Error>(
                    serde_json::from_slice(&b)?,
                )
            })
            .await
            .map_err(|e| Error::Other(e.to_string()))?;
        for route in routes.iter().filter(|r| r.lan == lan) {
            let provider = &route.ticket;
            let req = Fetch {
                token: lease.token.clone(),
                org: lease.org,
                kind: kind.into(),
                id: id.clone(),
            };
            match self
                .client
                .up
                .call(
                    Method::POST,
                    format!("/dwfs-peer/1/{provider}/v1/object"),
                    Some(serde_json::to_vec(&req).map_err(|e| Error::Other(e.to_string()))?),
                )
                .await
            {
                Ok(b) => {
                    let checked = match key {
                        ObjectKey::Pack(p) => {
                            anastro_dwfs_engine::pack::Pack::parse(p, &b).map(|_| ())
                        }
                        ObjectKey::Snapshot(s) => {
                            anastro_dwfs_engine::snapshot::SnapshotObject::parse(&b).and_then(|o| {
                                if o.id() == s {
                                    Ok(())
                                } else {
                                    Err(Error::corrupt("snapshot hash mismatch"))
                                }
                            })
                        }
                    };
                    match checked {
                        Ok(()) => return Ok(b),
                        Err(e) => last = e,
                    }
                }
                Err(e) => last = Error::Other(e.to_string()),
            }
        }
        Err(last)
    }
}

pub fn router(runner: Arc<Runner>, client: Arc<PeerClient>) -> Router {
    Router::new()
        .route("/v1/object", post(fetch))
        .route("/v1/handoff", post(handoff))
        .with_state((runner, client))
}
async fn fetch(
    State((runner, client)): State<(Arc<Runner>, Arc<PeerClient>)>,
    Extension(anastro_iroh_transport::Peer(peer)): Extension<anastro_iroh_transport::Peer>,
    Json(req): Json<Fetch>,
) -> Response {
    let auth = PeerAuthorization {
        token: req.token,
        peer: peer.to_string(),
        org: req.org,
    };
    if client.authorize(&auth).await.is_err() {
        return StatusCode::FORBIDDEN.into_response();
    }
    // IDs are parsed before any path construction; only this org's object directory is reachable.
    let key = match req.kind.as_str() {
        "pack" => req.id.parse().map(ObjectKey::Pack),
        "snapshot" => req.id.parse().map(ObjectKey::Snapshot),
        _ => return StatusCode::BAD_REQUEST.into_response(),
    };
    let key = match key {
        Ok(k) => k,
        Err(_) => return StatusCode::BAD_REQUEST.into_response(),
    };
    let path = runner
        .settings
        .state_dir
        .join("orgs")
        .join(req.org.to_string())
        .join(match key {
            ObjectKey::Pack(_) => "packs",
            _ => "snap",
        })
        .join(&req.id);
    let read = tokio::task::spawn_blocking(move || {
        use std::io::Read;
        let mut bytes = Vec::new();
        std::fs::File::open(path)?
            .take((32 << 20) + 1)
            .read_to_end(&mut bytes)?;
        Ok::<_, std::io::Error>(bytes)
    })
    .await;
    match read {
        Ok(Ok(b)) if b.len() <= 32 << 20 => {
            ([("content-type", "application/octet-stream")], b).into_response()
        }
        _ => StatusCode::NOT_FOUND.into_response(),
    }
}

#[derive(Serialize, Deserialize)]
struct Handoff {
    token: String,
    snapshot: String,
    // Routing hints for a physical Mac with one runner per VM. Authorization
    // still comes from the source token and the catalog's scheduled target.
    #[serde(default)]
    org: Uuid,
    #[serde(default)]
    branch: Uuid,
}
impl PeerClient {
    pub async fn stage(
        &self,
        lease: &crate::control::Lease,
        snapshot: &str,
    ) -> anyhow::Result<bool> {
        let bytes = self
            .up
            .call(
                Method::GET,
                format!("/dwfs/1/v1/leases/{}/handoff-target", lease.id),
                None,
            )
            .await?;
        let target: Option<String> = serde_json::from_slice(&bytes)?;
        let Some(target) = target else {
            return Ok(false);
        };
        self.up
            .call(
                Method::POST,
                format!("/dwfs-peer/1/{target}/v1/handoff"),
                Some(serde_json::to_vec(&Handoff {
                    token: lease.token.clone(),
                    snapshot: snapshot.into(),
                    org: lease.org,
                    branch: lease
                        .branch
                        .ok_or_else(|| anyhow::anyhow!("handoff needs a branch lease"))?,
                })?),
            )
            .await?;
        Ok(true)
    }
}
async fn handoff(
    State((runner, client)): State<(Arc<Runner>, Arc<PeerClient>)>,
    Extension(anastro_iroh_transport::Peer(peer)): Extension<anastro_iroh_transport::Peer>,
    Json(req): Json<Handoff>,
) -> Response {
    let result = async {
        let req = anastro_api_types::dwfs::TransferLease {
            source_token: req.token,
            source_peer: peer.to_string(),
            snapshot: req.snapshot,
        };
        let bytes = client
            .up
            .call(
                Method::POST,
                "/dwfs/1/v1/leases/transfer".into(),
                Some(serde_json::to_vec(&req)?),
            )
            .await?;
        let lease: crate::control::Lease = serde_json::from_slice(&bytes)?;
        let staged = async {
            let head = req.snapshot.parse().map_err(anyhow::Error::msg)?;
            let vol = runner
                .open_ro(std::slice::from_ref(&lease), head)
                .await
                .map_err(|e| anyhow::anyhow!("{e}"))?;
            let volume = vol.clone();
            tokio::task::spawn_blocking(move || volume.materialize_snapshot(&head)).await??;
            // Copy every unuploaded manifest and all packs it will need to replicate, oldest first.
            let mut current = Some(req.snapshot.clone());
            while let Some(id) = current {
                let snap = runner.cp.snapshot(&id).await?;
                if snap.portable {
                    break;
                }
                let snapshot = id.parse().map_err(anyhow::Error::msg)?;
                let v = vol.clone();
                let object =
                    tokio::task::spawn_blocking(move || v.store().read_snapshot(&snapshot))
                        .await??;
                if let Some(remote) = vol.store().remote() {
                    for pack in &object.manifest.packs {
                        remote.get(&ObjectKey::Pack(*pack)).await?;
                    }
                }
                current = snap.parent;
            }
            client
                .up
                .call(
                    Method::POST,
                    format!("/dwfs/1/v1/snapshots/{}/providers", req.snapshot),
                    Some(serde_json::to_vec(&anastro_api_types::dwfs::WithLease {
                        lease: lease.id,
                    })?),
                )
                .await?;
            // An acknowledgement is sent only after all objects are fsynced locally.
            Ok::<_, anyhow::Error>(())
        }
        .await;
        let release = runner.cp.release(lease.id).await;
        staged?;
        release?;
        Ok::<_, anyhow::Error>(())
    }
    .await;
    match result {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(e) => (StatusCode::CONFLICT, e.to_string()).into_response(),
    }
}
