//! The `anastro/agent/1` client (§5.2): register with a control-plane node's
//! `apid` with the node's proof, then heartbeat. Every answer is the whole
//! desired set, so a missed one costs nothing: the next brings the host up
//! to date. While no control-plane node answers, machines keep running as
//! they are.

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use anastro_agent_proto::{
    AGENT_ALPN, Heartbeat, HeartbeatResponse, Inventory, RegisterRequest, RegisterResponse,
};
use anastro_iroh_transport::{
    Client, Endpoint, EndpointAddr, EndpointId, EndpointSet, Method, StatusCode, TransportAddr,
};
use anyhow::{Context, bail};
use tokio::sync::watch;
use uuid::Uuid;

use crate::proof::NodeProof;
use crate::vm::Manager;

const CONNECT: Duration = Duration::from_secs(10);
const REQUEST: Duration = Duration::from_secs(30);
const RETRY: Duration = Duration::from_secs(5);
/// After a machine's state changes, how long to wait for others before the
/// heartbeat that reports it.
const CHANGE_SETTLES: Duration = Duration::from_millis(50);

pub struct Agent {
    pub hardware: crate::hardware::Hardware,
    pub endpoint: Endpoint,
    pub proof_path: PathBuf,
    pub inventory: Inventory,
    pub taints: Vec<String>,
    pub manager: Arc<Manager>,
    /// Who may dial `anastro/host/1`, and whom this endpoint may talk to at
    /// all: the control-plane nodes the proof names and the last heartbeat's
    /// `trusted`.
    pub trusted: watch::Sender<EndpointSet>,
    /// The current session's client, for requests on machines' behalf (§19).
    pub link: Arc<crate::secrets::ControlLink>,
}

/// Why a session with a control-plane node ended.
enum End {
    /// It no longer knows this host: register again.
    Unknown,
    Failed(anyhow::Error),
}

impl Agent {
    pub async fn run(self) -> ! {
        let mut next = 0usize;
        let mut said = None;
        loop {
            let proof = match self.proof() {
                Ok(p) => p,
                Err(e) => {
                    let e = format!("{e:#}");
                    if said.as_ref() != Some(&e) {
                        tracing::warn!(error = e, "waiting for machined's node proof");
                        said = Some(e);
                    }
                    tokio::time::sleep(RETRY).await;
                    continue;
                }
            };
            self.allow(&proof, &[]);
            let n = proof.control_plane.len();
            if n == 0 {
                tracing::warn!("the node proof names no control-plane node");
                tokio::time::sleep(RETRY).await;
                continue;
            }
            let cp = &proof.control_plane[next % n];
            next += 1;
            match self.session(&proof, cp).await {
                End::Unknown => tracing::warn!(
                    node = cp.name,
                    "apid doesn't know this host; registering again"
                ),
                End::Failed(e) => {
                    let e = format!("{e:#}");
                    if said.as_ref() != Some(&e) {
                        tracing::warn!(node = cp.name, error = e, "control plane");
                        said = Some(e);
                    }
                    tokio::time::sleep(RETRY).await;
                }
            }
        }
    }

    fn proof(&self) -> anyhow::Result<NodeProof> {
        let proof = NodeProof::read(&self.proof_path)?
            .with_context(|| format!("no {} yet", self.proof_path.display()))?;
        proof.verify(self.endpoint.id())?;
        Ok(proof)
    }

    /// Let in the control plane: the nodes the proof names, and `trusted`.
    fn allow(&self, proof: &NodeProof, trusted: &[String]) {
        let set: HashSet<EndpointId> = proof
            .control_plane
            .iter()
            .map(|c| c.endpoint_id.as_str())
            .chain(trusted.iter().map(String::as_str))
            .filter_map(|id| id.parse().ok())
            .collect();
        self.trusted.send_if_modified(|old| {
            if **old == set {
                return false;
            }
            tracing::info!(count = set.len(), "trusted control-plane endpoints");
            *old = Arc::new(set);
            true
        });
    }

    async fn session(&self, proof: &NodeProof, cp: &crate::proof::ControlPlaneNode) -> End {
        let id: EndpointId = match cp.endpoint_id.parse() {
            Ok(id) => id,
            Err(e) => return End::Failed(anyhow::anyhow!("{}: endpoint ID: {e}", cp.name)),
        };
        let relay = cp.relay_url.as_deref().and_then(|u| u.parse().ok());
        let addr = EndpointAddr::new(id).with_addrs(
            cp.addrs
                .iter()
                .copied()
                .map(TransportAddr::Ip)
                .chain(relay.map(TransportAddr::Relay)),
        );
        let client =
            match tokio::time::timeout(CONNECT, Client::connect(&self.endpoint, addr, AGENT_ALPN))
                .await
            {
                Ok(Ok(c)) => c,
                Ok(Err(e)) => return End::Failed(e),
                Err(_) => {
                    return End::Failed(anyhow::anyhow!("connecting to {}: timed out", cp.name));
                }
            };
        let register = RegisterRequest {
            node: proof.node.clone(),
            node_proof: proof.node_proof.clone(),
            inventory: self.inventory.clone(),
            taints: self.taints.clone(),
        };
        let registered: RegisterResponse =
            match call(&client, "/v1/agent/register", &register).await {
                Ok(r) => r,
                Err(e) => return End::Failed(e.context("registering")),
            };
        tracing::info!(node = cp.name, host_id = %registered.host_id, "registered");
        self.hardware.reset();
        self.link.set(Some(client.clone()));
        let changed = self.manager.changed();
        loop {
            let interval = match self.heartbeat(&client, proof, registered.host_id).await {
                Ok(next) => next,
                Err(e) if is_unknown(&e) => return End::Unknown,
                Err(e) => return End::Failed(e.context("heartbeat")),
            };
            // A machine that changed state is reported at once: whoever waits
            // for it to run (a bash call, a resume) needn't wait an interval.
            tokio::select! {
                () = tokio::time::sleep(Duration::from_secs(interval.clamp(1, 60))) => {}
                () = changed.notified() => {
                    // Let a burst (several machines starting) go in one beat.
                    tokio::time::sleep(CHANGE_SETTLES).await;
                }
            }
        }
    }

    /// One heartbeat, and converging on its answer. The next interval.
    async fn heartbeat(
        &self,
        client: &Client,
        proof: &NodeProof,
        host_id: Uuid,
    ) -> anyhow::Result<u64> {
        self.manager.refresh_lags().await;
        let beat = Heartbeat {
            host_id,
            machines: self.manager.observed(),
            free: self.manager.free(),
            hardware: self.hardware.changed(),
        };
        let resp: HeartbeatResponse = match call(client, "/v1/agent/heartbeat", &beat).await {
            Ok(r) => r,
            Err(e) => {
                if beat.hardware.is_some() {
                    self.hardware.reset();
                }
                return Err(e);
            }
        };
        self.hardware.ask(resp.benchmark);
        self.allow(proof, &resp.trusted);
        self.manager.converge(resp.desired);
        Ok(resp.heartbeat_interval_secs)
    }
}

#[derive(Debug)]
struct Status(StatusCode, String);

impl std::fmt::Display for Status {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.0, self.1)
    }
}

impl std::error::Error for Status {}

/// `apid` answers 401, 403 or 404 for a host it doesn't know (any more).
fn is_unknown(e: &anyhow::Error) -> bool {
    e.downcast_ref::<Status>().is_some_and(|s| {
        matches!(
            s.0,
            StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN | StatusCode::NOT_FOUND
        )
    })
}

pub(crate) async fn call<Req: serde::Serialize, Resp: serde::de::DeserializeOwned>(
    client: &Client,
    path: &str,
    body: &Req,
) -> anyhow::Result<Resp> {
    let resp = tokio::time::timeout(
        REQUEST,
        client.request(Method::POST, path, Some(serde_json::to_vec(body)?)),
    )
    .await
    .with_context(|| format!("{path}: timed out"))??;
    let status = resp.status();
    let body = resp.into_body();
    if !status.is_success() {
        bail!(Status(
            status,
            String::from_utf8_lossy(&body).trim().to_owned()
        ));
    }
    serde_json::from_slice(&body).with_context(|| format!("{path}: response"))
}
