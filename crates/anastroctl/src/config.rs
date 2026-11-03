//! Signed config delivery over the node API (§4.4, §4.5).

use std::path::Path;

use anastro_api_types::{
    ActiveConfig, ConfigApplied, ConfigChange, ConfigPlan, PostgresMode, PostgresStatus,
    SignedConfig,
};
use anastro_config::Repo;
use anastro_config::apply::signed_message;
use anastro_iroh_transport::{Method, SecretKey};
use anyhow::{Context as _, bail};

use crate::remote::{NodeRef, Session};

/// The operator key. Unlike the device key it isn't created on use: a new key
/// isn't in anyone's `cluster.operator_keys`.
pub fn operator_key(path: &Path) -> anyhow::Result<SecretKey> {
    if !path.exists() {
        bail!(
            "no operator key at {}; create one with `anastroctl operator-key id` and add it to cluster.operator_keys",
            path.display()
        );
    }
    anastro_iroh_transport::load_or_create_key(path)
}

/// A node's config from the repo, validated and signed: what `ANASTROCFG`
/// disks carry and `apply` sends.
pub fn sign_node(
    repo: &Repo,
    key: &SecretKey,
    node: &str,
    issued_at: i64,
) -> anyhow::Result<SignedConfig> {
    let cfg = repo.node_config(node)?;
    let issues = anastro_config::validate(&cfg);
    if !issues.is_empty() {
        for issue in issues {
            eprintln!("error nodes/{node}.toml: {issue}");
        }
        bail!("the config repo isn't valid");
    }
    Ok(sign(key, toml::to_string(&cfg)?, issued_at))
}

fn sign(key: &SecretKey, config: String, issued_at: i64) -> SignedConfig {
    let signature = key.sign(&signed_message(issued_at, &config));
    SignedConfig {
        config,
        issued_at,
        signer: key.public().to_string(),
        signature: data_encoding::HEXLOWER.encode(&signature.to_bytes()),
    }
}

pub async fn get(session: &Session, node: &str) -> anyhow::Result<()> {
    let a: ActiveConfig = session
        .call_node(Some(node), Method::GET, "/v1/config", None)
        .await?;
    match (a.issued_at, a.signer) {
        (Some(at), Some(signer)) => eprintln!("# {node}: issued at {at}, signed by {signer}"),
        _ => eprintln!("# {node}: the config its image was built with"),
    }
    print!("{}", a.config);
    Ok(())
}

/// Sign each node's config from the repo, check it against every node, then
/// apply it one node at a time, the Postgres leader last (§4.5). Nothing is
/// applied unless every node accepts its config; the rollout stops at the first
/// node that fails.
pub async fn apply(
    session: &Session,
    repo: &Repo,
    key: &SecretKey,
    names: &[String],
    dry_run: bool,
) -> anyhow::Result<bool> {
    let nodes = leader_last(session, session.nodes(names)?).await;
    let issued_at = time::OffsetDateTime::now_utc().unix_timestamp();
    let signed = nodes
        .iter()
        .map(|node| sign_node(repo, key, &node.name, issued_at))
        .collect::<anyhow::Result<Vec<_>>>()?;

    let mut ok = true;
    for (node, s) in nodes.iter().zip(&signed) {
        let plan: ConfigPlan = session
            .call_node(
                Some(&node.name),
                Method::POST,
                "/v1/config/diff",
                Some(&serde_json::to_value(s)?),
            )
            .await?;
        print_changes(&node.name, &plan.changes);
        if let Some(why) = &plan.refused {
            ok = false;
            println!("  refused: {why}");
        }
    }
    if dry_run || !ok {
        return Ok(ok);
    }

    for (i, (node, s)) in nodes.iter().zip(&signed).enumerate() {
        let applied: ConfigApplied = session
            .call_node(
                Some(&node.name),
                Method::PUT,
                "/v1/config",
                Some(&serde_json::to_value(s)?),
            )
            .await
            .with_context(|| {
                let rest: Vec<&str> = nodes[i + 1..].iter().map(|n| n.name.as_str()).collect();
                if rest.is_empty() {
                    format!("applying to {}", node.name)
                } else {
                    format!(
                        "applying to {}; not applied to {}",
                        node.name,
                        rest.join(", ")
                    )
                }
            })?;
        if applied.changes.is_empty() {
            continue;
        }
        println!("{}: applied", applied.node);
        for action in &applied.actions {
            println!("  {action}");
        }
    }
    Ok(true)
}

/// In HA mode, the leader goes last, so a restart-mode change restarts every
/// replica before the leader hands off (§4.5).
async fn leader_last(session: &Session, mut nodes: Vec<NodeRef>) -> Vec<NodeRef> {
    if let Ok(status) = session
        .call_node::<PostgresStatus>(None, Method::GET, "/v1/postgres", None)
        .await
        && status.mode == PostgresMode::Ha
        && let Some(leader) = status.members.iter().find(|m| m.role == "leader")
    {
        nodes.sort_by_key(|n| n.name == leader.name);
    }
    nodes
}

fn print_changes(node: &str, changes: &[ConfigChange]) {
    if changes.is_empty() {
        println!("{node}: no changes");
        return;
    }
    println!("{node}:");
    let width = changes.iter().map(|c| c.path.len()).max().unwrap_or(0);
    for c in changes {
        let mode = serde_json::to_value(c.mode).ok();
        println!(
            "  {:<width$}  {:<9}  {} -> {}",
            c.path,
            mode.as_ref().and_then(|m| m.as_str()).unwrap_or("?"),
            c.old.as_deref().unwrap_or("(unset)"),
            c.new.as_deref().unwrap_or("(unset)"),
        );
    }
}
