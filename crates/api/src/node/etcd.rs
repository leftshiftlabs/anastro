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
/// replaced; one added but never started is joined as it is. With no cluster
/// running, it's the cluster's first start, and etcd bootstraps it.
pub(super) async fn join(plan: &Plan, layout: &Layout) -> anyhow::Result<()> {
    let file = layout.run_dir.join("etcd-join.env");
    if std::path::Path::new(DATA).join("member").exists() {
        return Ok(());
    }
    let ip = plan.ip.context("no private address")?;
    let mine = format!("http://{ip}:2380");
    let http = http();
    let mut running = None;
    for (name, addr) in plan.peers.iter().filter(|(n, _)| *n != plan.node) {
        let url = format!("http://{addr}:2379");
        if healthy(&http, &url).await {
            running = Some((name, url));
            break;
        }
    }
    let Some((peer, url)) = running else {
        std::fs::remove_file(&file).ok();
        tracing::info!("no etcd cluster runs yet: bootstrapping it");
        return Ok(());
    };
    let mut members = list(&http, &url).await?;
    let ours = members
        .iter()
        .find(|m| urls(m, "peerURLs").contains(&mine))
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
                    .find(|(_, a)| peer_urls.contains(&format!("http://{a}:2380")))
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
    let peers = peers(cfg);
    let mine = peers
        .iter()
        .find(|(n, _)| n == node)
        .map(|(_, a)| format!("http://{a}:2380"));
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
        &peers,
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
