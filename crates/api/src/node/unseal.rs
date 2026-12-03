//! Quorum unseal (§8.4). A sealed control-plane node whose config is pinned
//! to its endpoint (signed with the cluster's endpoint IDs) asks its peers for
//! the secrets that config needs, over `anastro/unseal/1`. A peer answers only
//! an operator-signed config of its own cluster, for another control-plane
//! node, pinned to the endpoint asking: the operator vouched for that key.
//! The ALPN is open to endpoints that aren't enrolled, since a replaced node's
//! new key isn't yet.

use std::collections::BTreeMap;
use std::net::{IpAddr, SocketAddr};
use std::time::Duration;

use anastro_api_types::{SecretValues, SignedConfig};
use anastro_config::{UnsealMethod, required_secrets, wanted_secrets};
use anastro_iroh_transport::{
    Client, Endpoint, EndpointAddr, EndpointId, Method, Peer, TransportAddr, UNSEAL_ALPN,
};
use axum::extract::State;
use axum::http::StatusCode;
use axum::routing::post;
use axum::{Extension, Json, Router};

use super::NodeState;
use super::config::{ConfigStore, peer_config};
use super::secrets::Secrets;
use crate::ApiError;

pub fn app(state: NodeState) -> Router {
    Router::new()
        .route("/v1/unseal", post(share))
        .with_state(state)
}

fn forbidden(msg: impl Into<String>) -> ApiError {
    ApiError::new(StatusCode::FORBIDDEN, msg)
}

/// The secrets the caller's config needs that this node holds.
async fn share(
    State(state): State<NodeState>,
    Extension(Peer(peer)): Extension<Peer>,
    Json(signed): Json<SignedConfig>,
) -> Result<Json<SecretValues>, ApiError> {
    let result = check(&state, &signed, &peer);
    let (name, cfg) = match result {
        Ok(ok) => ok,
        Err(e) => {
            tracing::warn!(peer = %peer, why = ?e.detail, "refused a sealed peer its secrets");
            return Err(e);
        }
    };
    let secrets = state
        .secrets
        .as_ref()
        .ok_or_else(|| ApiError::new(StatusCode::SERVICE_UNAVAILABLE, "no secrets here"))?;
    let values: BTreeMap<String, String> = required_secrets(&cfg)
        .into_iter()
        .chain(wanted_secrets(&cfg))
        .filter_map(|p| {
            let source = match p.as_str() {
                "etcd/peer_certificate" => format!("etcd/nodes/{name}/certificate"),
                "etcd/peer_key" => format!("etcd/nodes/{name}/key"),
                _ => p.clone(),
            };
            Some((p, secrets.read(&source)?))
        })
        .collect();
    tracing::warn!(
        node = name,
        peer = %peer,
        paths = ?values.keys().collect::<Vec<_>>(),
        "sent a sealed peer its secrets"
    );
    Ok(Json(SecretValues {
        values,
        remove: Vec::new(),
    }))
}

fn check(
    state: &NodeState,
    signed: &SignedConfig,
    peer: &EndpointId,
) -> Result<(String, anastro_config::Config), ApiError> {
    let own = state.config.config().ok_or_else(super::config::no_config)?;
    let cfg = peer_config(&own, signed)?;
    let name = cfg
        .node
        .as_ref()
        .map(|n| n.name.clone())
        .ok_or_else(|| forbidden("that config has no [node]"))?;
    if name == state.node {
        return Err(forbidden(format!("{name} is this node")));
    }
    if !own.cluster.control_plane.contains(&name) {
        return Err(forbidden(format!("{name} isn't in cluster.control_plane")));
    }
    if signed.endpoints.get(&name) != Some(&peer.to_string()) {
        return Err(forbidden(format!(
            "that config isn't pinned to the endpoint asking ({peer}): apply one with `anastroctl cluster apply -n {name}`"
        )));
    }
    if let Some(mine) = state.config.operator_signed() {
        not_superseded(&mine, signed, &name, peer)?;
    }
    Ok((name, cfg))
}

/// A config pinning `name` to a key this node's own config doesn't must be
/// newer than ours: an older one may be from before the operator replaced
/// that key, and its holder is no longer `name`.
fn not_superseded(
    mine: &SignedConfig,
    signed: &SignedConfig,
    name: &str,
    peer: &EndpointId,
) -> Result<(), ApiError> {
    match mine.endpoints.get(name) {
        Some(pinned) if *pinned != peer.to_string() && signed.issued_at <= mine.issued_at => {
            Err(forbidden(format!(
                "this node's config, newer than that one, pins {name} to another endpoint"
            )))
        }
        _ => Ok(()),
    }
}

/// While the node is sealed: every few seconds, ask each peer its config
/// names for the secrets it needs, until it has them all.
pub async fn ask_peers(endpoint: Endpoint, store: &ConfigStore, secrets: &Secrets, port: u16) {
    let mut last = BTreeMap::new();
    loop {
        // Peers trust only operator keys, so they're shown the config as one
        // signed it, under any deploy changes (§4.4).
        if let (Some(signed), Some(cfg)) = (store.operator_signed(), store.config())
            && cfg.secrets.unseals(UnsealMethod::Quorum)
            && let Some(me) = cfg.node.as_ref().map(|n| n.name.clone())
            && !signed.endpoints.is_empty()
        {
            let members = cfg.network.private.as_ref().map(|p| &p.members);
            for (name, id) in signed.endpoints.iter().filter(|(n, _)| **n != me) {
                let Some(ip) = members.and_then(|m| m.get(name)?.parse::<IpAddr>().ok()) else {
                    continue;
                };
                let outcome = ask(&endpoint, &signed, id, SocketAddr::new(ip, port)).await;
                match outcome {
                    Ok(values) => match secrets.put(&values, &cfg).await {
                        Ok(true) => {
                            tracing::info!(peer = name, count = values.len(), "unsealed by a peer");
                            return;
                        }
                        Ok(false) => {
                            let missing = secrets.missing(&cfg).join(", ");
                            if last.insert(name.clone(), missing.clone()).as_ref() != Some(&missing)
                            {
                                tracing::warn!(
                                    peer = name,
                                    missing,
                                    "a peer doesn't hold every secret this node needs"
                                );
                            }
                        }
                        Err(e) => tracing::error!(
                            peer = name,
                            error = format!("{e:#}"),
                            "storing a peer's secrets"
                        ),
                    },
                    Err(e) => {
                        let e = format!("{e:#}");
                        if last.insert(name.clone(), e.clone()).as_ref() != Some(&e) {
                            tracing::info!(
                                peer = name,
                                error = e,
                                "asking a peer to unseal this node"
                            );
                        }
                    }
                }
            }
        }
        tokio::time::sleep(Duration::from_secs(5)).await;
    }
}

async fn ask(
    endpoint: &Endpoint,
    signed: &SignedConfig,
    id: &str,
    addr: SocketAddr,
) -> anyhow::Result<BTreeMap<String, String>> {
    let id: EndpointId = id.parse()?;
    let addr = EndpointAddr::new(id).with_addrs([TransportAddr::Ip(addr)]);
    let client = tokio::time::timeout(
        Duration::from_secs(5),
        Client::connect(endpoint, addr, UNSEAL_ALPN),
    )
    .await
    .map_err(|_| anyhow::anyhow!("timed out connecting"))??;
    let resp = client
        .request(
            Method::POST,
            "/v1/unseal",
            Some(serde_json::to_vec(signed)?),
        )
        .await?;
    if !resp.status().is_success() {
        let detail = serde_json::from_slice::<serde_json::Value>(resp.body())
            .ok()
            .and_then(|v| v["detail"].as_str().map(str::to_owned))
            .unwrap_or_default();
        anyhow::bail!("{}: {detail}", resp.status());
    }
    Ok(serde_json::from_slice::<SecretValues>(resp.body())?.values)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn signed(issued_at: i64, endpoints: &[(&str, String)]) -> SignedConfig {
        SignedConfig {
            pq: None,
            issued_at,
            endpoints: endpoints
                .iter()
                .map(|(n, e)| (n.to_string(), e.clone()))
                .collect(),
            config: String::new(),
            signer: String::new(),
            signature: String::new(),
            wellknown: None,
        }
    }

    #[test]
    fn refuses_configs_for_replaced_keys() {
        let old = anastro_iroh_transport::SecretKey::from_bytes(&[1; 32]).public();
        let new = anastro_iroh_transport::SecretKey::from_bytes(&[2; 32]).public();
        let mine = signed(10, &[("cp3", new.to_string())]);
        // The old key's config, from before the operator replaced it.
        assert!(
            not_superseded(&mine, &signed(5, &[("cp3", old.to_string())]), "cp3", &old).is_err()
        );
        assert!(
            not_superseded(&mine, &signed(10, &[("cp3", old.to_string())]), "cp3", &old).is_err()
        );
        // The key ours pins, and a newer config this node hasn't had yet.
        assert!(
            not_superseded(&mine, &signed(5, &[("cp3", new.to_string())]), "cp3", &new).is_ok()
        );
        assert!(
            not_superseded(&mine, &signed(11, &[("cp3", old.to_string())]), "cp3", &old).is_ok()
        );
        // A node ours doesn't name.
        assert!(
            not_superseded(&mine, &signed(5, &[("cp4", old.to_string())]), "cp4", &old).is_ok()
        );
    }
}
