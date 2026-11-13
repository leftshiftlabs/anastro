//! Bringing a cluster up from the config repo (§9.1), and a lost one back from
//! its backups (§7.4, §9.5).

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use anastro_api_types::{BackupStatus, NodeHealth, SecretsStatus};
use anastro_config::{Config, Repo};
use anastro_iroh_transport::{EndpointId, Method, NODE_ALPN, SecretKey};
use anyhow::{Context as _, bail};
use time::OffsetDateTime;

use crate::remote::{NodeRef, Session, problem};
use crate::secrets::{self, Bundle};
use crate::{config, node};

/// How long the cluster may take to get healthy, each time it's waited for.
const WAIT: Duration = Duration::from_secs(900);

/// What `--restore-from` asks for.
pub struct Restore {
    pub store: String,
    /// The node that restores, and leads the restored cluster.
    pub node: Option<String>,
    pub target_time: Option<OffsetDateTime>,
}

/// Bring every node in the context up on its config from the repo: send it
/// the secrets the config needs and apply the config (a sealed node takes its
/// config first, so it starts with it), then wait until every node is healthy.
/// With `restore`, then replace the new cluster's database with one restored
/// from the store's backups, wait for every node again, and take a base backup.
pub async fn run(
    session: &Session,
    repo: &Repo,
    key: &SecretKey,
    bundle: &Bundle,
    restore: Option<Restore>,
    device: EndpointId,
) -> anyhow::Result<()> {
    if let Some(r) = &restore {
        check_store(&repo.cluster_config()?, &r.store)?;
    }
    let nodes = session.nodes(&[])?;
    let restorer = match restore.as_ref().and_then(|r| r.node.clone()) {
        Some(n) => session.nodes(&[n])?.remove(0).name,
        None => nodes
            .first()
            .map(|n| n.name.clone())
            .context("context has no nodes")?,
    };
    // Every node's secrets are in the bundle before anything changes.
    for n in &nodes {
        secrets::values(repo, bundle, &n.name)?;
    }

    let mut sealed = Vec::new();
    let mut unsealed = Vec::new();
    for n in &nodes {
        let s: SecretsStatus = session
            .call_node(Some(&n.name), Method::GET, "/v1/secrets", None)
            .await?;
        if s.sealed {
            sealed.push(n.name.clone());
        } else {
            unsealed.push(n.name.clone());
        }
    }
    // A running node refuses a config that needs secrets it lacks.
    if !unsealed.is_empty() {
        secrets::unseal(session, repo, bundle, &unsealed).await?;
    }
    if !config::apply(session, repo, key, &[], false, false, false).await? {
        bail!("a node refused its config, so none was applied");
    }
    for name in &sealed {
        unseal(session, repo, bundle, name).await?;
    }
    wait_healthy(session, &nodes).await?;
    first_admin(session, &nodes, device).await?;

    let Some(r) = restore else {
        println!("the cluster is up");
        return Ok(());
    };
    let status: BackupStatus = session
        .call_node(Some(&restorer), Method::GET, "/v1/backups", None)
        .await?;
    if status.backups.is_empty() {
        bail!("store {} holds no base backups to restore", r.store);
    }
    if status.other_database == Some(false) {
        bail!(
            "the cluster's database is the one whose backups are in store {}: there's nothing to restore it from; `anastroctl cluster backup restore` takes it back to a moment",
            r.store
        );
    }
    node::restore(session, &restorer, r.target_time).await?;
    wait_healthy(session, &nodes).await?;
    node::backup_now(session).await?;
    println!("the cluster is back, from store {}", r.store);
    Ok(())
}

/// A cluster restores from the store it backs up to.
fn check_store(cfg: &Config, store: &str) -> anyhow::Result<()> {
    if !cfg.storage.contains_key(store) {
        bail!("--restore-from {store}: anastro.toml has no [storage.{store}]");
    }
    if !cfg.backup.enabled {
        bail!(
            "--restore-from {store}: backups are off in anastro.toml; turn them on (backup.enabled), with backup.store = \"{store}\""
        );
    }
    match cfg.backup.store.as_deref() {
        Some(s) if s == store => Ok(()),
        other => bail!(
            "--restore-from {store}: anastro.toml's backup.store is {}; a cluster restores from the store it backs up to, so set backup.store = \"{store}\"",
            other.unwrap_or("unset")
        ),
    }
}

/// Send a sealed node its secrets. One whose config names its peers may be
/// unsealed by one of them meanwhile (§8.4), and restart its node API as it
/// is: then there's nothing to send.
async fn unseal(session: &Session, repo: &Repo, bundle: &Bundle, name: &str) -> anyhow::Result<()> {
    let names = [name.to_owned()];
    let mut tries = 0;
    loop {
        match secrets::unseal(session, repo, bundle, &names).await {
            Ok(()) => return Ok(()),
            Err(e) if tries >= 10 => return Err(e),
            Err(e) => eprintln!("{name}: {e:#}; trying again"),
        }
        tries += 1;
        tokio::time::sleep(Duration::from_secs(3)).await;
        if let Ok(s) = session
            .call_node::<SecretsStatus>(Some(name), Method::GET, "/v1/secrets", None)
            .await
            && !s.sealed
        {
            println!("{name}: unsealed by a peer");
            return Ok(());
        }
    }
}

/// Make this device the cluster's first admin (§18.3): every control-plane
/// node's `apid` takes it while the cluster has no users, and ignores it once
/// it has any, so bootstrapping again changes nothing. An installed node has
/// no shell to write the file from.
async fn first_admin(
    session: &Session,
    nodes: &[NodeRef],
    device: EndpointId,
) -> anyhow::Result<()> {
    let body = serde_json::json!({ "endpoint_id": device.to_string() });
    let mut failed = None;
    let mut named = false;
    for n in nodes {
        match session
            .call_node::<()>(
                Some(&n.name),
                Method::PUT,
                "/v1/bootstrap-admin",
                Some(&body),
            )
            .await
        {
            Ok(()) => named = true,
            // A worker-only node runs no apid; an older node has no such call.
            Err(e) => failed = Some(format!("{}: {e:#}", n.name)),
        }
    }
    match (named, failed) {
        (true, _) => println!(
            "this device ({device}) is the first admin if the cluster has no users yet: `anastroctl ui` signs it in"
        ),
        (false, Some(e)) => eprintln!("couldn't name this device the first admin: {e}"),
        (false, None) => {}
    }
    Ok(())
}

/// Wait until every node reports itself healthy: its services up, and in HA
/// mode its etcd member healthy and its Postgres leading or replicating.
async fn wait_healthy(session: &Session, nodes: &[NodeRef]) -> anyhow::Result<()> {
    let deadline = Instant::now() + WAIT;
    let mut shown: BTreeMap<String, String> = BTreeMap::new();
    loop {
        let mut waiting = Vec::new();
        for n in nodes {
            let state = match health(session, n).await {
                Ok(h) if h.failing.is_empty() => "healthy".to_owned(),
                Ok(h) => format!("waiting for {}", h.failing.join(", ")),
                Err(e) => format!("not answering: {e:#}"),
            };
            if state != "healthy" {
                waiting.push(format!("{}: {state}", n.name));
            }
            if shown.get(&n.name) != Some(&state) {
                println!("{}: {state}", n.name);
                shown.insert(n.name.clone(), state);
            }
        }
        if waiting.is_empty() {
            return Ok(());
        }
        if Instant::now() > deadline {
            bail!("not every node got healthy: {}", waiting.join("; "));
        }
        tokio::time::sleep(Duration::from_secs(3)).await;
    }
}

/// `GET /v1/health`, which answers 503 with the same body when degraded.
async fn health(session: &Session, node: &NodeRef) -> anyhow::Result<NodeHealth> {
    let resp = session
        .client(node, NODE_ALPN)
        .await?
        .get("/v1/health")
        .await?;
    serde_json::from_slice(resp.body())
        .with_context(|| problem(resp.status().as_u16(), resp.body()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg(backup: &str) -> Config {
        toml::from_str(&format!(
            r#"
            [cluster]
            name = "t"
            id = "c_1"
            control_plane = ["a"]
            [storage.backups]
            provider = "local"
            path = "/var/lib/anastro-objects/backups"
            [storage.old]
            provider = "local"
            path = "/var/lib/anastro-objects/old"
            {backup}
            "#
        ))
        .unwrap()
    }

    #[test]
    fn restores_from_the_store_it_backs_up_to() {
        let on = cfg("[backup]\nenabled = true\nstore = \"backups\"");
        check_store(&on, "backups").unwrap();
        let e = check_store(&on, "old").unwrap_err().to_string();
        assert!(e.contains("backup.store is backups"), "{e}");
        let e = check_store(&on, "r2").unwrap_err().to_string();
        assert!(e.contains("no [storage.r2]"), "{e}");
        let off = cfg("[backup]\nenabled = false\nstore = \"backups\"");
        let e = check_store(&off, "backups").unwrap_err().to_string();
        assert!(e.contains("backups are off"), "{e}");
    }
}
