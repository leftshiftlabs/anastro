//! The host's `dwfsd` (§13.2), on [`anastro_agent_proto::dwfsd::SOCKET`]:
//! the host agent says which machine's workspace to mount where, and when
//! to checkpoint and unmount it. `dwfsd` holds the leases and keys.

use std::path::PathBuf;

use anastro_agent_proto::Checkpointed;
use anastro_agent_proto::dwfsd::{
    CheckpointMount, DiffRequest, HandedOver, Handover, Mount, MountRequest, ReadRequest,
};
use anyhow::Context;
use bytes::Bytes;
use http_body_util::{BodyExt, Full};
use hyper::{Method, Request, StatusCode};
use hyper_util::rt::TokioIo;
use uuid::Uuid;

#[derive(Debug, Clone)]
pub struct Dwfsd {
    socket: PathBuf,
}

/// `dwfsd` refused (its problem's detail), or didn't answer (no status).
#[derive(Debug)]
pub struct Refused {
    pub status: Option<StatusCode>,
    pub detail: String,
}

impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.status {
            Some(s) => write!(f, "dwfsd: {s}: {}", self.detail),
            None => write!(f, "dwfsd: {}", self.detail),
        }
    }
}

impl std::error::Error for Refused {}

impl Dwfsd {
    pub fn new(socket: impl Into<PathBuf>) -> Self {
        Self {
            socket: socket.into(),
        }
    }

    async fn call(
        &self,
        method: Method,
        path: &str,
        json: Option<Vec<u8>>,
    ) -> Result<(StatusCode, Bytes), Refused> {
        let unreachable = |e: anyhow::Error| Refused {
            status: None,
            detail: format!("{e:#}"),
        };
        let stream = tokio::net::UnixStream::connect(&self.socket)
            .await
            .with_context(|| format!("connecting to {}", self.socket.display()))
            .map_err(unreachable)?;
        let (mut sender, conn) = hyper::client::conn::http1::handshake(TokioIo::new(stream))
            .await
            .map_err(|e| unreachable(e.into()))?;
        tokio::spawn(conn);
        let mut req = Request::builder()
            .method(method)
            .uri(path)
            .header(hyper::header::HOST, "dwfsd");
        if json.is_some() {
            req = req.header(hyper::header::CONTENT_TYPE, "application/json");
        }
        let req = req
            .body(Full::new(Bytes::from(json.unwrap_or_default())))
            .map_err(|e| unreachable(e.into()))?;
        let resp = sender
            .send_request(req)
            .await
            .map_err(|e| unreachable(e.into()))?;
        let status = resp.status();
        let body = resp
            .into_body()
            .collect()
            .await
            .map_err(|e| unreachable(e.into()))?
            .to_bytes();
        if !status.is_success() {
            let detail = serde_json::from_slice::<serde_json::Value>(&body)
                .ok()
                .and_then(|v| v.get("detail")?.as_str().map(str::to_owned))
                .unwrap_or_else(|| String::from_utf8_lossy(&body).into_owned());
            return Err(Refused {
                status: Some(status),
                detail,
            });
        }
        Ok((status, body))
    }

    fn parse<T: serde::de::DeserializeOwned>(body: &[u8]) -> Result<T, Refused> {
        serde_json::from_slice(body).map_err(|e| Refused {
            status: None,
            detail: format!("an answer that doesn't parse: {e}"),
        })
    }

    /// Lease and mount the workspace; idempotent.
    pub async fn mount(&self, machine: Uuid, req: &MountRequest) -> Result<Mount, Refused> {
        let body = serde_json::to_vec(req).expect("serializes");
        let (_, b) = self
            .call(Method::PUT, &format!("/v1/mounts/{machine}"), Some(body))
            .await?;
        Self::parse(&b)
    }

    pub async fn get(&self, machine: Uuid) -> Result<Option<Mount>, Refused> {
        match self
            .call(Method::GET, &format!("/v1/mounts/{machine}"), None)
            .await
        {
            Ok((_, b)) => Self::parse(&b).map(Some),
            Err(Refused {
                status: Some(StatusCode::NOT_FOUND),
                ..
            }) => Ok(None),
            Err(e) => Err(e),
        }
    }

    pub async fn list(&self) -> Result<Vec<Mount>, Refused> {
        let (_, b) = self.call(Method::GET, "/v1/mounts", None).await?;
        Self::parse(&b)
    }

    /// After the guest's flush: seal, and commit with the link.
    pub async fn checkpoint(
        &self,
        machine: Uuid,
        req: &CheckpointMount,
    ) -> Result<Checkpointed, Refused> {
        let body = serde_json::to_vec(req).expect("serializes");
        let (_, b) = self
            .call(
                Method::POST,
                &format!("/v1/mounts/{machine}/checkpoint"),
                Some(body),
            )
            .await?;
        Self::parse(&b)
    }

    /// `Fs.Diff` (§13.11): the answer as `dwfsd` gave it, for `apid`.
    pub async fn diff(&self, req: &DiffRequest) -> Result<Bytes, Refused> {
        let body = serde_json::to_vec(req).expect("serializes");
        Ok(self.call(Method::POST, "/v1/diff", Some(body)).await?.1)
    }

    /// A file or directory at a snapshot, as `dwfsd` answered.
    pub async fn read(&self, req: &ReadRequest) -> Result<Bytes, Refused> {
        let body = serde_json::to_vec(req).expect("serializes");
        Ok(self.call(Method::POST, "/v1/read", Some(body)).await?.1)
    }

    /// Hand the workspace over for a live move (§9.6): without `release`,
    /// everything Portable while the machine runs; with it, in the pause,
    /// the rest too and the lease released.
    pub async fn handover(&self, machine: Uuid, release: bool) -> Result<HandedOver, Refused> {
        let body = serde_json::to_vec(&Handover { release }).expect("serializes");
        let (_, b) = self
            .call(
                Method::POST,
                &format!("/v1/mounts/{machine}/handover"),
                Some(body),
            )
            .await?;
        Self::parse(&b)
    }

    /// Unmount (checkpointing first, with `checkpoint`); `dwfsd` lets the
    /// lease go once its uploads are done.
    pub async fn unmount(
        &self,
        machine: Uuid,
        checkpoint: bool,
    ) -> Result<Option<Checkpointed>, Refused> {
        let (status, b) = self
            .call(
                Method::DELETE,
                &format!("/v1/mounts/{machine}?checkpoint={checkpoint}"),
                None,
            )
            .await?;
        if status == StatusCode::NO_CONTENT {
            return Ok(None);
        }
        Self::parse(&b).map(Some)
    }
}

/// A `dwfsd` stand-in for tests: mounts are records, and every call is
/// logged.
#[cfg(test)]
pub mod fake {
    use std::collections::HashMap;
    use std::path::Path;
    use std::sync::{Arc, Mutex};

    use anastro_agent_proto::Checkpointed;
    use anastro_agent_proto::dwfsd::{CheckpointMount, Mount, MountRequest};
    use axum::extract::{Path as UrlPath, Query, State};
    use axum::http::StatusCode;
    use axum::response::{IntoResponse, Response};
    use axum::routing::{get, post};
    use axum::{Json, Router};
    use uuid::Uuid;

    #[derive(Default)]
    pub struct Fake {
        pub mounts: Mutex<HashMap<Uuid, (Mount, String)>>,
        pub calls: Mutex<Vec<String>>,
        pub checkpoints: Mutex<u32>,
        pub fail_handover: std::sync::atomic::AtomicBool,
    }

    impl Fake {
        pub fn calls(&self) -> Vec<String> {
            self.calls.lock().unwrap().clone()
        }

        /// What a lease that can't be renewed does to a mount.
        pub fn pause(&self, machine: Uuid, paused: bool) {
            if let Some(m) = self.mounts.lock().unwrap().get_mut(&machine) {
                m.0.paused = paused;
            }
        }

        /// What a lease another one fenced does to a mount.
        pub fn fence(&self, machine: Uuid) {
            if let Some(m) = self.mounts.lock().unwrap().get_mut(&machine) {
                m.0.fenced = true;
            }
        }

        /// What a `dwfsd` restart does to its mounts.
        pub fn forget(&self) {
            self.mounts.lock().unwrap().clear();
        }
    }

    pub fn serve(socket: &Path) -> Arc<Fake> {
        let fake = Arc::new(Fake::default());
        let _ = std::fs::remove_file(socket);
        let listener = tokio::net::UnixListener::bind(socket).unwrap();
        let app = Router::new()
            .route("/v1/mounts", get(list))
            .route("/v1/mounts/{m}", get(one).put(mount).delete(unmount))
            .route("/v1/mounts/{m}/checkpoint", post(checkpoint))
            .route("/v1/mounts/{m}/handover", post(handover))
            .route("/v1/diff", post(diff))
            .with_state(fake.clone());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        fake
    }

    async fn list(State(f): State<Arc<Fake>>) -> Json<Vec<Mount>> {
        Json(
            f.mounts
                .lock()
                .unwrap()
                .values()
                .map(|m| m.0.clone())
                .collect(),
        )
    }

    async fn one(State(f): State<Arc<Fake>>, UrlPath(m): UrlPath<Uuid>) -> Response {
        match f.mounts.lock().unwrap().get(&m) {
            Some(x) => Json(x.0.clone()).into_response(),
            None => StatusCode::NOT_FOUND.into_response(),
        }
    }

    async fn mount(
        State(f): State<Arc<Fake>>,
        UrlPath(m): UrlPath<Uuid>,
        Json(req): Json<MountRequest>,
    ) -> Json<Mount> {
        f.calls
            .lock()
            .unwrap()
            .push(format!("mount {}", req.workspace.branch));
        let mut mounts = f.mounts.lock().unwrap();
        let entry = mounts.entry(m).or_insert_with(|| {
            (
                Mount {
                    machine: m,
                    branch: req.workspace.branch,
                    epoch: 1,
                    head: None,
                    session: Uuid::new_v4(),
                    paused: false,
                    fenced: false,
                    handed_over: false,
                },
                req.path.clone(),
            )
        });
        if req.path != crate::tart::WORKSPACE {
            std::fs::create_dir_all(&req.path).unwrap();
        }
        Json(entry.0.clone())
    }

    async fn handover(
        State(f): State<Arc<Fake>>,
        UrlPath(m): UrlPath<Uuid>,
        Json(req): Json<anastro_agent_proto::dwfsd::Handover>,
    ) -> Response {
        f.calls
            .lock()
            .unwrap()
            .push(format!("handover release={}", req.release));
        if f.fail_handover.load(std::sync::atomic::Ordering::Relaxed) {
            return StatusCode::SERVICE_UNAVAILABLE.into_response();
        }
        let mut mounts = f.mounts.lock().unwrap();
        let Some(mount) = mounts.get_mut(&m) else {
            return StatusCode::NOT_FOUND.into_response();
        };
        if req.release {
            mount.0.handed_over = true;
            mount.0.paused = true;
        }
        Json(anastro_agent_proto::dwfsd::HandedOver {
            head: Some("s-moved".into()),
            ms: 1,
        })
        .into_response()
    }

    async fn checkpoint(
        State(f): State<Arc<Fake>>,
        UrlPath(m): UrlPath<Uuid>,
        Json(req): Json<CheckpointMount>,
    ) -> Response {
        f.calls.lock().unwrap().push(format!(
            "checkpoint {}",
            req.link.map(|l| l.entry).unwrap_or_default()
        ));
        if !f.mounts.lock().unwrap().contains_key(&m) {
            return StatusCode::NOT_FOUND.into_response();
        }
        let mut n = f.checkpoints.lock().unwrap();
        *n += 1;
        Json(Checkpointed {
            parent: (*n > 1).then(|| format!("s{}", *n - 1)),
            snapshot: format!("s{n}"),
        })
        .into_response()
    }

    /// Echoes the request; a snapshot named `busy` isn't Portable yet.
    async fn diff(
        State(f): State<Arc<Fake>>,
        Json(req): Json<anastro_agent_proto::dwfsd::DiffRequest>,
    ) -> Response {
        f.calls
            .lock()
            .unwrap()
            .push(format!("diff {} {} {:?}", req.from, req.to, req.machine));
        if req.from == "busy" {
            return (
                StatusCode::CONFLICT,
                Json(serde_json::json!({"status": 409, "detail": "not portable"})),
            )
                .into_response();
        }
        Json(serde_json::json!({"from": req.from, "to": req.to, "changes": [], "diff": "d"}))
            .into_response()
    }

    #[derive(serde::Deserialize)]
    struct Q {
        checkpoint: bool,
    }

    async fn unmount(
        State(f): State<Arc<Fake>>,
        UrlPath(m): UrlPath<Uuid>,
        Query(q): Query<Q>,
    ) -> StatusCode {
        f.calls
            .lock()
            .unwrap()
            .push(format!("unmount checkpoint={}", q.checkpoint));
        f.mounts.lock().unwrap().remove(&m);
        StatusCode::NO_CONTENT
    }
}
