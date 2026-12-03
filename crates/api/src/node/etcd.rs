//! The control plane's etcd membership (§9.4). A node whose etcd data is gone
//! (a new disk, or new hardware under its name) joins the running cluster as a
//! new member, in place of the one it was. A node that won't come back has its
//! member removed with `anastroctl cluster etcd remove-member`, so it no longer counts
//! towards quorum.

use std::time::Duration;

use anastro_api_types::{EtcdMember, Problem};
use anastro_config::Config;
use anyhow::Context as _;
use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use serde_json::{Value, json};
use utoipa_axum::{router::OpenApiRouter, routes};

use super::NodeState;
use super::services::{self, Layout, Plan};
use crate::ApiError;

/// `ETCD_DATA_DIR`: a member that has started keeps its state in `member/`.
const DATA: &str = "/var/lib/etcd";
pub(super) const LOCAL: &str = "http://127.0.0.1:2379";

pub fn router() -> OpenApiRouter<NodeState> {
    OpenApiRouter::new()
        .routes(routes!(etcd_members))
        .routes(routes!(etcd_remove_member))
}

/// The etcd cluster's members, as this node's etcd sees them.
#[utoipa::path(
    get,
    path = "/v1/etcd/members",
    tag = "postgres",
    operation_id = "etcd_members",
    extensions(("x-roles" = json!(["cluster:viewer"]))),
    responses(
        (status = 200, body = Vec<EtcdMember>),
        (status = 409, description = "Single mode: there's no etcd", body = Problem),
        (status = 503, description = "etcd isn't answering", body = Problem),
    )
)]
async fn etcd_members(State(state): State<NodeState>) -> Result<Json<Vec<EtcdMember>>, ApiError> {
    let cfg = ha_config(&state)?;
    let members = list(&http(), LOCAL).await.map_err(unavailable)?;
    Ok(Json(named(&members, &peers(&cfg))))
}

/// Remove `name`'s member from the etcd cluster, for a node that won't come
/// back: it no longer counts towards quorum. Refused while its etcd answers.
/// If the node does come back, with its data gone, it joins as a new member.
#[utoipa::path(
    delete,
    path = "/v1/etcd/members/{name}",
    tag = "postgres",
    operation_id = "etcd_remove_member",
    extensions(("x-roles" = json!(["cluster:admin"]))),
    params(("name" = String, Path, description = "The node whose member to remove")),
    responses(
        (status = 200, description = "The member removed", body = EtcdMember),
        (status = 404, description = "No member by that name", body = Problem),
        (status = 409, description = "Single mode, the member is this node's, or its etcd answers", body = Problem),
        (status = 503, description = "etcd isn't answering", body = Problem),
    )
)]
async fn etcd_remove_member(
    State(state): State<NodeState>,
    Path(name): Path<String>,
) -> Result<Json<EtcdMember>, ApiError> {
    let cfg = ha_config(&state)?;
    if name == state.node {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            format!("{name} is this node: ask another to remove it"),
        ));
    }
    let http = http();
    let members = list(&http, LOCAL).await.map_err(unavailable)?;
    let peers = peers(&cfg);
    let (raw, member) = members
        .iter()
        .zip(named(&members, &peers))
        .find(|(_, m)| m.name == name)
        .ok_or_else(|| {
            ApiError::new(
                StatusCode::NOT_FOUND,
                format!("the etcd cluster has no member {name}"),
            )
        })?;
    for url in &member.client_urls {
        if http.get(format!("{url}/health")).send().await.is_ok() {
            return Err(ApiError::new(
                StatusCode::CONFLICT,
                format!(
                    "{name}'s etcd answers at {url}: remove only a member that won't come back"
                ),
            ));
        }
    }
    call(&http, LOCAL, "remove", &json!({ "ID": raw["ID"] }))
        .await
        .map_err(unavailable)?;
    tracing::warn!(member = name, id = member.id, "removed an etcd member");
    Ok(Json(member))
}

/// Before etcd first starts on a node with no etcd data: if the cluster runs
/// (a peer's member is healthy, so it has quorum), join it. A member that
/// started under this node's address before is gone with its data, so it's
/// replaced; one added but never started is joined as it is. A cluster that
/// has formed but lost quorum is waited for, not bootstrapped beside: only
/// when no peer belongs to a formed cluster is it the cluster's first start,
/// and etcd bootstraps it.
pub(super) async fn join(plan: &Plan, layout: &Layout) -> anyhow::Result<()> {
    let file = layout.run_dir.join("etcd-join.env");
    if std::path::Path::new(DATA).join("member").exists() {
        return Ok(());
    }
    std::fs::create_dir_all(DATA)?;
    mark_tls_only()?;
    let ip = plan.ip.context("no private address")?;
    let mine = format!("https://{ip}:2381");
    let http = http();
    let tls = peer_tls(layout)
        .inspect_err(|e| tracing::warn!(error = format!("{e:#}"), "no etcd peer TLS identity"))
        .ok();
    let peers: Vec<_> = plan.peers.iter().filter(|(n, _)| *n != plan.node).collect();
    let mut waiting = false;
    let (peer, url) = 'running: loop {
        for (name, addr) in &peers {
            let url = format!("http://{addr}:2379");
            if healthy(&http, &url).await {
                break 'running (name, url);
            }
        }
        let mut formed = None;
        for (name, addr) in &peers {
            if member_of_formed_cluster(&http, tls.as_ref(), addr).await {
                formed = Some(name);
                break;
            }
        }
        let Some(member) = formed else {
            std::fs::remove_file(&file).ok();
            tracing::info!("no etcd cluster runs yet: bootstrapping it");
            return Ok(());
        };
        if !std::mem::replace(&mut waiting, true) {
            tracing::warn!(
                member,
                "the etcd cluster has formed but has no quorum: waiting for it to join"
            );
        }
        tokio::time::sleep(Duration::from_secs(5)).await;
    };
    let mut members = list(&http, &url).await?;
    let ours = members
        .iter()
        .find(|m| {
            urls(m, "peerURLs").contains(&mine) || m["name"].as_str() == Some(plan.node.as_str())
        })
        .cloned();
    match ours {
        // It has run (it published its client URLs), so this is the member
        // whose data is gone. Members of the initial cluster have names
        // before they start, so a name doesn't tell.
        Some(m) if !urls(&m, "clientURLs").is_empty() => {
            tracing::warn!(
                id = hex(&m),
                "this node's etcd data is gone: replacing its member in the cluster"
            );
            let id = json!({ "ID": m["ID"] });
            retrying(|| call(&http, &url, "remove", &id)).await;
            members = retrying(|| add(&http, &url, &mine)).await;
        }
        Some(_) => {}
        None => members = retrying(|| add(&http, &url, &mine)).await,
    }
    let initial: Vec<String> = named(&members, &plan.peers)
        .iter()
        .flat_map(|m| {
            let name = if m.peer_urls.contains(&mine) {
                plan.node.clone()
            } else {
                m.name.clone()
            };
            m.peer_urls.iter().map(move |u| format!("{name}={u}"))
        })
        .collect();
    std::fs::write(
        &file,
        format!(
            "ETCD_INITIAL_CLUSTER=\"{}\"\nETCD_INITIAL_CLUSTER_STATE=\"existing\"\n",
            initial.join(",")
        ),
    )?;
    tracing::info!(
        via = peer,
        cluster = initial.join(","),
        "joining the running etcd cluster"
    );
    Ok(())
}

/// Whether the etcd at `addr` is a member of a cluster that has formed. Its
/// peer listener answers without quorum, and a cluster that never formed
/// hasn't decided its version. Members listen on TLS, or on the legacy
/// plaintext listener during a rolling upgrade from before it.
async fn member_of_formed_cluster(
    http: &reqwest::Client,
    tls: Option<&reqwest::Client>,
    addr: &str,
) -> bool {
    let tls = tls.map(|c| (c, format!("https://{addr}:2381/version")));
    let plain = (http, format!("http://{addr}:2380/version"));
    for (client, url) in tls.into_iter().chain([plain]) {
        if let Ok(resp) = client.get(&url).send().await
            && let Ok(version) = resp.json::<Value>().await
            && formed(&version)
        {
            return true;
        }
    }
    false
}

/// A peer's `/version`: `etcdcluster` is `not_decided` until the cluster
/// first has quorum, and kept from then on.
fn formed(version: &Value) -> bool {
    version["etcdcluster"]
        .as_str()
        .is_some_and(|v| !v.is_empty() && v != "not_decided")
}

/// The member at client URL `url` is healthy: it sees a leader.
pub(super) async fn healthy(http: &reqwest::Client, url: &str) -> bool {
    let health = async {
        let h: Value = http
            .get(format!("{url}/health"))
            .send()
            .await
            .ok()?
            .json()
            .await
            .ok()?;
        (h["health"] == "true").then_some(())
    };
    health.await.is_some()
}

/// etcd refuses a membership change for a while after the last one, and while
/// a member that just went down still counts as connected: try until it takes.
async fn retrying<T, F: Future<Output = anyhow::Result<T>>>(f: impl Fn() -> F) -> T {
    let mut last = String::new();
    loop {
        match f().await {
            Ok(v) => return v,
            Err(e) => {
                let e = format!("{e:#}");
                if e != last {
                    tracing::warn!(error = e, "etcd refused a membership change; trying again");
                }
                last = e;
            }
        }
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
}

async fn add(http: &reqwest::Client, url: &str, peer_url: &str) -> anyhow::Result<Vec<Value>> {
    let resp = call(http, url, "add", &json!({ "peerURLs": [peer_url] })).await?;
    Ok(resp["members"].as_array().cloned().unwrap_or_default())
}

pub(super) async fn list(http: &reqwest::Client, url: &str) -> anyhow::Result<Vec<Value>> {
    let resp = call(http, url, "list", &json!({})).await?;
    Ok(resp["members"].as_array().cloned().unwrap_or_default())
}

/// etcd's v3 JSON gateway: `/v3/cluster/member/<op>`.
async fn call(http: &reqwest::Client, url: &str, op: &str, body: &Value) -> anyhow::Result<Value> {
    let resp = http
        .post(format!("{url}/v3/cluster/member/{op}"))
        .json(body)
        .send()
        .await?;
    let status = resp.status();
    let body: Value = resp.json().await.unwrap_or_default();
    if !status.is_success() {
        anyhow::bail!(
            "etcd member {op}: {}",
            body["message"].as_str().unwrap_or(status.as_str())
        );
    }
    Ok(body)
}

/// Members by the names the config gives their addresses, where they have none.
pub(super) fn named(members: &[Value], peers: &[(String, String)]) -> Vec<EtcdMember> {
    members
        .iter()
        .map(|m| {
            let peer_urls = urls(m, "peerURLs");
            let own = m["name"].as_str().unwrap_or_default();
            let name = if own.is_empty() {
                peers
                    .iter()
                    .find(|(_, a)| {
                        peer_urls.contains(&format!("https://{a}:2381"))
                            || peer_urls.contains(&format!("http://{a}:2380"))
                    })
                    .map(|(n, _)| n.clone())
                    .unwrap_or_default()
            } else {
                own.to_owned()
            };
            let client_urls = urls(m, "clientURLs");
            EtcdMember {
                name,
                id: hex(m),
                peer_urls,
                started: !client_urls.is_empty(),
                client_urls,
            }
        })
        .collect()
}

fn urls(m: &Value, key: &str) -> Vec<String> {
    m[key]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|u| u.as_str().map(str::to_owned))
        .collect()
}

/// The gateway writes uint64 IDs as decimal strings; etcdctl shows them in hex.
fn hex(m: &Value) -> String {
    let id = match &m["ID"] {
        Value::String(s) => s.parse::<u64>().ok(),
        v => v.as_u64(),
    };
    id.map(|id| format!("{id:x}")).unwrap_or_default()
}

pub(super) fn peers(cfg: &Config) -> Vec<(String, String)> {
    let Some(members) = cfg.network.private.as_ref().map(|p| &p.members) else {
        return Vec::new();
    };
    cfg.cluster
        .control_plane
        .iter()
        .filter_map(|n| Some((n.clone(), members.get(n)?.clone())))
        .collect()
}

/// The other etcd members keep quorum without this node's: enough of them
/// are healthy. Asks this node's etcd for the members, or a peer's.
pub(super) async fn quorum_without(cfg: &Config, node: &str, doing: &str) -> Result<(), String> {
    quorum_for_peers(&peers(cfg), node, doing).await
}

pub(super) async fn quorum_for_peers(
    peers: &[(String, String)],
    node: &str,
    doing: &str,
) -> Result<(), String> {
    let mine = peers
        .iter()
        .find(|(n, _)| n == node)
        .map(|(_, a)| format!("https://{a}:2381"));
    let http = http();
    let urls = std::iter::once(LOCAL.to_owned()).chain(
        peers
            .iter()
            .filter(|(n, _)| n != node)
            .map(|(_, a)| format!("http://{a}:2379")),
    );
    let mut members = None;
    for url in urls {
        if let Ok(m) = list(&http, &url).await {
            members = Some(m);
            break;
        }
    }
    let members = named(
        &members.ok_or("no etcd member answers, so its quorum can't be checked")?,
        peers,
    );
    let mut up = 0;
    let others = members
        .iter()
        .filter(|m| m.name != node && !mine.as_ref().is_some_and(|u| m.peer_urls.contains(u)));
    for m in others {
        for url in &m.client_urls {
            if healthy(&http, url).await {
                up += 1;
                break;
            }
        }
    }
    keeps_quorum(members.len(), up).map_err(|need| {
        format!(
            "{doing} {node} would leave etcd without quorum: {need} of its {} members must be healthy, and without it {up} would be",
            members.len()
        )
    })
}

/// With `members` in the cluster, `healthy` others are enough for quorum, or
/// how many it takes.
fn keeps_quorum(members: usize, healthy: usize) -> Result<(), usize> {
    let need = members / 2 + 1;
    if healthy >= need { Ok(()) } else { Err(need) }
}

fn ha_config(state: &NodeState) -> Result<Config, ApiError> {
    let cfg = state.config.config().ok_or_else(super::config::no_config)?;
    if !services::ha(&cfg) {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "single mode runs no etcd",
        ));
    }
    Ok(cfg)
}

pub(super) fn http() -> reqwest::Client {
    reqwest::Client::builder()
        .timeout(Duration::from_secs(3))
        .build()
        .expect("HTTP client")
}

fn unavailable(e: anyhow::Error) -> ApiError {
    ApiError::new(StatusCode::SERVICE_UNAVAILABLE, format!("etcd: {e:#}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_decided_cluster_version_has_formed() {
        // What etcd 3.6 answers on its peer port: alone in a new cluster, and
        // alone in one that has formed, without quorum either time.
        let new = json!({"etcdserver":"3.6.14","etcdcluster":"not_decided","storage":"3.5.0"});
        let lost_quorum = json!({"etcdserver":"3.6.14","etcdcluster":"3.6.0","storage":"3.6.0"});
        assert!(!formed(&new));
        assert!(formed(&lost_quorum));
        assert!(!formed(&json!({})));
        assert!(!formed(&json!({"etcdcluster": ""})));
    }

    #[test]
    fn quorum_without_this_member() {
        assert_eq!(keeps_quorum(3, 2), Ok(()));
        assert_eq!(keeps_quorum(3, 1), Err(2));
        assert_eq!(keeps_quorum(5, 3), Ok(()));
        assert_eq!(keeps_quorum(1, 0), Err(1));
    }

    #[test]
    fn names_members_that_never_started_by_address() {
        let members = [
            json!({"ID": "11653587346566512870", "name": "cp1",
                   "peerURLs": ["http://10.0.0.1:2380"], "clientURLs": ["http://10.0.0.1:2379"]}),
            json!({"ID": "1", "peerURLs": ["http://10.0.0.3:2380"]}),
        ];
        let peers = [
            ("cp1".to_owned(), "10.0.0.1".to_owned()),
            ("cp3".to_owned(), "10.0.0.3".to_owned()),
        ];
        let named = named(&members, &peers);
        assert_eq!(named[0].name, "cp1");
        assert_eq!(named[0].id, "a1b9dbf2c71580e6");
        assert!(named[0].started);
        // In the initial cluster, but not started yet: named, with no client URLs.
        let initial = json!({"ID": "2", "name": "cp2", "peerURLs": ["http://10.0.0.2:2380"]});
        assert!(!super::named(&[initial], &peers)[0].started);
        assert_eq!(named[1].name, "cp3");
        assert!(!named[1].started && named[1].client_urls.is_empty());
    }
}

fn mark_tls_only() -> anyhow::Result<()> {
    let dir = std::path::Path::new(DATA);
    std::fs::write(dir.join("peer-tls-only"), b"1\n")?;
    std::fs::File::open(dir.join("peer-tls-only"))?.sync_all()?;
    std::fs::File::open(dir)?.sync_all()?;
    Ok(())
}

/// A client for peers' TLS listeners, holding this node's cluster-CA identity.
fn peer_tls(layout: &Layout) -> anyhow::Result<reqwest::Client> {
    let dir = layout.run_dir.join("etcd-tls");
    let cas = reqwest::Certificate::from_pem_bundle(&std::fs::read(dir.join("ca.pem"))?)?;
    let identity = [
        std::fs::read(dir.join("peer.pem"))?,
        b"\n".to_vec(),
        std::fs::read(dir.join("peer.key"))?,
    ]
    .concat();
    Ok(reqwest::Client::builder()
        .timeout(Duration::from_secs(3))
        .tls_certs_only(cas)
        .identity(reqwest::Identity::from_pem(&identity)?)
        .build()?)
}

/// Existing pre-TLS members need a second listener during a rolling upgrade.
/// Fresh clusters never open the legacy listener. The marker is persistent so
/// reboot and image rollback cannot silently reopen plaintext peers.
pub(super) fn legacy_peers() -> bool {
    std::path::Path::new(DATA).join("member").exists()
        && !std::path::Path::new(DATA).join("peer-tls-only").exists()
}

/// Wait until every peer proves possession of a cluster-CA identity on the TLS
/// listener before changing membership. Each node updates its own member only.
/// Once every member advertises TLS, retire the compatibility listener.
pub(super) async fn migrate_peer_tls(plan: &Plan, layout: &Layout) -> anyhow::Result<()> {
    if !legacy_peers() {
        return Ok(());
    }
    let tls = peer_tls(layout)?;
    for (_, addr) in &plan.peers {
        if !tls
            .get(format!("https://{addr}:2381/version"))
            .send()
            .await
            .is_ok_and(|r| r.status().is_success())
        {
            return Ok(());
        }
    }
    let http = http();
    let members = list(&http, LOCAL).await?;
    let mine = members
        .iter()
        .find(|m| m["name"].as_str() == Some(plan.node.as_str()));
    if let Some(m) = mine {
        let url = format!("https://{}:2381", plan.ip.context("no private address")?);
        if urls(m, "peerURLs") != [url.clone()] {
            call(
                &http,
                LOCAL,
                "update",
                &json!({"ID": m["ID"], "peerURLs": [url]}),
            )
            .await?;
            return Ok(());
        }
    }
    if members.is_empty()
        || members.iter().any(|m| {
            urls(m, "peerURLs")
                .iter()
                .any(|u| !u.starts_with("https://"))
        })
    {
        return Ok(());
    }
    let mut restart = lock_restart(&plan.peers, &plan.node).await?;
    // Retiring a listener restarts this member. Keep a healthy quorum outside it.
    let cfg_quorum = members.len() / 2 + 1;
    let mut up = 0;
    for m in members
        .iter()
        .filter(|m| m["name"].as_str() != Some(plan.node.as_str()))
    {
        for url in urls(m, "clientURLs") {
            if healthy(&http, &url).await {
                up += 1;
                break;
            }
        }
    }
    if up < cfg_quorum {
        return Ok(());
    }
    mark_tls_only()?;
    tracing::info!("all etcd peers use mTLS; retiring the legacy listener on next reconciliation");
    // Render the new listener settings before restarting; a crash here simply
    // leaves the compatibility listener until the next config reconciliation.
    let file = layout.run_dir.join("etcd.env");
    let text = std::fs::read_to_string(&file)?;
    let ip = plan.ip.context("no private address")?;
    std::fs::write(file, text.replace(&format!("http://{ip}:2380,"), ""))?;
    restart.pin().await?;
    let status = tokio::process::Command::new("systemctl")
        .args(["restart", services::ETCD])
        .status()
        .await?;
    anyhow::ensure!(
        status.success(),
        "restarting etcd to retire the legacy listener failed"
    );
    restart.release().await?;
    Ok(())
}

/// Cluster-wide serialization for a peer restart. Acquisition is leased, but
/// immediately before starting a job we atomically detach the lease. An etcd
/// restart can wait indefinitely, so neither lease expiry nor a network outage
/// may admit a second job. A crash during a pinned job needs operator recovery.
pub(super) struct RestartLock {
    http: reqwest::Client,
    url: String,
    lease: Value,
    value: String,
    pinned: bool,
}
const RESTART_KEY: &[u8] = b"/anastro/operations/etcd-restart";

impl RestartLock {
    /// Fence the transition into an unbounded systemd job. If acquisition has
    /// expired, the compare fails and the caller must not start the restart.
    pub(super) async fn pin(&mut self) -> anyhow::Result<()> {
        let response = gateway(&self.http, &self.url, "/v3/kv/txn", &json!({
            "compare": [{"key": data_encoding::BASE64.encode(RESTART_KEY), "target": "VALUE", "result": "EQUAL", "value": self.value}],
            "success": [{"request_put": {"key": data_encoding::BASE64.encode(RESTART_KEY), "value": self.value, "lease": "0"}}],
        })).await?;
        anyhow::ensure!(
            response["succeeded"] == true,
            "etcd restart reservation expired; no restart started"
        );
        self.pinned = true;
        Ok(())
    }

    pub(super) async fn release(self) -> anyhow::Result<()> {
        self.release_healthy(LOCAL).await
    }

    async fn release_healthy(mut self, local: &str) -> anyhow::Result<()> {
        if self.pinned {
            // A successful systemctl job must also have restored this member's
            // service before another member can take its turn.
            anyhow::ensure!(
                healthy(&self.http, local).await,
                "etcd is not healthy after restart; retaining restart lock"
            );
            self.unpin().await?;
        }
        gateway(
            &self.http,
            &self.url,
            "/v3/lease/revoke",
            &json!({"ID": self.lease}),
        )
        .await?;
        self.lease = Value::Null;
        Ok(())
    }

    async fn unpin(&mut self) -> anyhow::Result<()> {
        let response = gateway(&self.http, &self.url, "/v3/kv/txn", &json!({
            "compare": [{"key": data_encoding::BASE64.encode(RESTART_KEY), "target": "VALUE", "result": "EQUAL", "value": self.value}],
            "success": [{"request_delete_range": {"key": data_encoding::BASE64.encode(RESTART_KEY)}}],
        })).await?;
        anyhow::ensure!(
            response["succeeded"] == true,
            "etcd restart lock ownership changed"
        );
        self.pinned = false;
        Ok(())
    }
}
impl Drop for RestartLock {
    fn drop(&mut self) {
        if self.lease.is_null() {
            return;
        }
        if self.pinned {
            tracing::error!(
                "etcd restart unfinished; retaining /anastro/operations/etcd-restart until operator recovery"
            );
        }
        let (http, url, lease) = (self.http.clone(), self.url.clone(), self.lease.clone());
        tokio::spawn(async move {
            let _ = gateway(&http, &url, "/v3/lease/revoke", &json!({"ID": lease})).await;
        });
    }
}

pub(super) async fn lock_restart(
    peers: &[(String, String)],
    node: &str,
) -> anyhow::Result<RestartLock> {
    let http = http();
    for (_, addr) in peers.iter().filter(|(name, _)| name != node) {
        let url = format!("http://{addr}:2379");
        if healthy(&http, &url).await {
            return acquire_restart_lock(http, url, node).await;
        }
    }
    anyhow::bail!("no healthy etcd peer can serialize this member's restart")
}

async fn acquire_restart_lock(
    http: reqwest::Client,
    url: String,
    node: &str,
) -> anyhow::Result<RestartLock> {
    let lease = gateway(&http, &url, "/v3/lease/grant", &json!({"TTL": "120"})).await?;
    let lease = lease
        .get("ID")
        .filter(|v| !v.is_null())
        .context("etcd returned no lease ID")?
        .clone();
    let value = data_encoding::BASE64.encode(format!("{node}:{lease}").as_bytes());
    let guard = RestartLock {
        http,
        url,
        lease,
        value,
        pinned: false,
    };
    let key = data_encoding::BASE64.encode(RESTART_KEY);
    let response = gateway(
        &guard.http,
        &guard.url,
        "/v3/kv/txn",
        &json!({
            "compare": [{"key": key, "target": "VERSION", "result": "EQUAL", "version": "0"}],
            "success": [{"request_put": {"key": key, "value": guard.value, "lease": guard.lease}}],
        }),
    )
    .await?;
    anyhow::ensure!(
        response["succeeded"] == true,
        "another node is restarting etcd; retry when it is healthy"
    );
    Ok(guard)
}

async fn gateway(
    http: &reqwest::Client,
    url: &str,
    path: &str,
    body: &Value,
) -> anyhow::Result<Value> {
    let response = http.post(format!("{url}{path}")).json(body).send().await?;
    let status = response.status();
    let body: Value = response.json().await?;
    anyhow::ensure!(
        status.is_success() && body.get("error").is_none(),
        "etcd {path}: {body}"
    );
    Ok(body)
}

#[cfg(test)]
mod restart_tests {
    use super::*;
    use axum::{
        Router,
        extract::State,
        routing::{get, post},
    };
    use std::sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    };

    #[derive(Clone)]
    struct Holder {
        lease: String,
        value: String,
    }

    #[derive(Clone, Default)]
    struct Locks {
        next: Arc<AtomicU64>,
        holder: Arc<Mutex<Option<Holder>>>,
        revoked: Arc<tokio::sync::Notify>,
    }

    async fn fake_etcd() -> (Locks, String, tokio::task::JoinHandle<()>) {
        let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
        let state = Locks::default();
        let app = Router::new()
            .route("/health", get(|| async { Json(json!({"health": "true"})) }))
            .route(
                "/v3/lease/grant",
                post(
                    |State(s): State<Locks>, Json(body): Json<Value>| async move {
                        assert_eq!(body["TTL"], "120");
                        Json(
                            json!({"ID": (s.next.fetch_add(1, Ordering::Relaxed) + 1).to_string()}),
                        )
                    },
                ),
            )
            .route(
                "/v3/kv/txn",
                post(
                    |State(s): State<Locks>, Json(body): Json<Value>| async move {
                        let mut holder = s.holder.lock().unwrap();
                        let compare = &body["compare"][0];
                        let free = if compare["target"] == "VERSION" {
                            assert_eq!(compare["version"], "0");
                            holder.is_none()
                        } else {
                            assert_eq!(compare["target"], "VALUE");
                            holder.as_ref().is_some_and(|h| compare["value"] == h.value)
                        };
                        let op = &body["success"][0];
                        if free {
                            if let Some(put) = op.get("request_put") {
                                assert_eq!(compare["key"], put["key"]);
                                *holder = Some(Holder {
                                    lease: put["lease"].as_str().unwrap().into(),
                                    value: put["value"].as_str().unwrap().into(),
                                });
                            } else {
                                assert_eq!(compare["key"], op["request_delete_range"]["key"]);
                                *holder = None;
                            }
                        }
                        Json(json!({"succeeded": free}))
                    },
                ),
            )
            .route(
                "/v3/lease/revoke",
                post(
                    |State(s): State<Locks>, Json(body): Json<Value>| async move {
                        let mut holder = s.holder.lock().unwrap();
                        if holder.as_ref().is_some_and(|h| body["ID"] == h.lease) {
                            *holder = None;
                        }
                        s.revoked.notify_one();
                        Json(json!({}))
                    },
                ),
            )
            .with_state(state.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let task = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        (state, url, task)
    }

    #[tokio::test]
    async fn cluster_restart_lock_excludes_other_nodes_and_releases_its_lease() {
        let (state, url, task) = fake_etcd().await;
        let first = acquire_restart_lock(http(), url.clone(), "cp1")
            .await
            .unwrap();
        assert!(
            acquire_restart_lock(http(), url.clone(), "cp2")
                .await
                .is_err()
        );
        state.revoked.notified().await;
        assert!(state.holder.lock().unwrap().is_some());
        drop(first);
        state.revoked.notified().await;
        assert!(state.holder.lock().unwrap().is_none());
        let second = acquire_restart_lock(http(), url, "cp2").await.unwrap();
        second.release().await.unwrap();
        assert!(state.holder.lock().unwrap().is_none());
        task.abort();
    }

    #[tokio::test]
    async fn long_or_interrupted_restarts_remain_exclusive_after_lease_expiry() {
        let (state, url, task) = fake_etcd().await;
        let mut first = acquire_restart_lock(http(), url.clone(), "cp1")
            .await
            .unwrap();
        first.pin().await.unwrap();
        // Model expiration of every leased key, arbitrarily far past 120s.
        // The active restart reservation has no lease, so it survives.
        {
            let mut holder = state.holder.lock().unwrap();
            if holder.as_ref().is_some_and(|h| h.lease != "0") {
                *holder = None;
            }
        }
        assert!(
            acquire_restart_lock(http(), url.clone(), "cp2")
                .await
                .is_err()
        );
        state.revoked.notified().await;
        assert_eq!(state.holder.lock().unwrap().as_ref().unwrap().lease, "0");
        // The normal completion path removes only its own reservation.
        first.release_healthy(&url).await.unwrap();
        let mut second = acquire_restart_lock(http(), url.clone(), "cp2")
            .await
            .unwrap();
        second.pin().await.unwrap();
        drop(second); // cancelled task or failed restart must not unlock it
        state.revoked.notified().await;
        assert!(acquire_restart_lock(http(), url, "cp3").await.is_err());
        task.abort();
    }

    #[tokio::test]
    async fn an_expired_or_replaced_reservation_cannot_start_a_restart_or_delete_the_new_holder() {
        let (state, url, task) = fake_etcd().await;
        let mut first = acquire_restart_lock(http(), url.clone(), "cp1")
            .await
            .unwrap();
        *state.holder.lock().unwrap() = None; // acquisition lease expired
        let second = acquire_restart_lock(http(), url, "cp2").await.unwrap();
        assert!(first.pin().await.is_err());
        assert!(first.unpin().await.is_err());
        drop(first);
        state.revoked.notified().await;
        assert!(state.holder.lock().unwrap().is_some());
        second.release().await.unwrap();
        task.abort();
    }
    #[tokio::test]
    async fn an_unhealthy_completion_keeps_the_restart_lock() {
        let (state, url, task) = fake_etcd().await;
        let mut first = acquire_restart_lock(http(), url.clone(), "cp1")
            .await
            .unwrap();
        first.pin().await.unwrap();
        assert!(
            first
                .release_healthy(&format!("{url}/unhealthy"))
                .await
                .is_err()
        );
        state.revoked.notified().await;
        assert_eq!(state.holder.lock().unwrap().as_ref().unwrap().lease, "0");
        assert!(acquire_restart_lock(http(), url, "cp2").await.is_err());
        task.abort();
    }
}
