//! Enrollment follows Postgres (§11.4): nodes register themselves, users approve
//! devices, and every node's `apid` hands the result to the processes that can't
//! read the database: `machined`, which owns the node's iroh endpoint, and the relay.

use std::collections::{BTreeMap, HashSet};
use std::path::PathBuf;
use std::time::Duration;

use anastro_db::Db;
use anastro_db::auth::Identity;
use anastro_iroh_transport::{EndpointId, render_denied, render_enrolled, write_atomic};

/// How quickly approvals and revocations reach every node.
const POLL: Duration = Duration::from_secs(2);

pub struct Follow {
    pub db: Db,
    /// Who each enrolled endpoint is, for `machined` (`--identities`).
    pub identities_file: Option<PathBuf>,
    /// Where the local relay reads the set (`anastrod relay --enrolled`).
    pub relay_file: Option<PathBuf>,
    pub denied_file: Option<PathBuf>,
    pub node_config: Option<PathBuf>,
    /// An endpoint ID that becomes the first cluster admin while no user exists (§18.3).
    pub bootstrap_admin_file: Option<PathBuf>,
}

/// Keep the files in step with Postgres, in the background.
pub fn follow(f: Follow) {
    tokio::spawn(async move {
        let mut bootstrapped = false;
        let mut last = None;
        loop {
            if !bootstrapped {
                bootstrapped = bootstrap(&f).await;
            }
            match anastro_db::auth::identities(&f.db).await {
                Ok(current) if last.as_ref() != Some(&current) => {
                    tracing::info!(count = current.len(), "enrolled endpoints changed");
                    publish(&f, &current);
                    last = Some(current);
                }
                Ok(_) => {}
                Err(e) => {
                    tracing::warn!(error = %e, "reading enrolled endpoints; keeping the previous set")
                }
            }
            if let Err(e) = publish_denials(&f).await {
                tracing::warn!(error = %e, "relay denials not refreshed; relay will fail closed on expiry");
            }
            tokio::time::sleep(POLL).await;
        }
    });
}

async fn publish_denials(f: &Follow) -> anyhow::Result<()> {
    let Some(path) = &f.denied_file else {
        return Ok(());
    };
    // The freshness deadline must include query time: a stalled query must not
    // turn an old result into a newly valid snapshot.
    let started = std::time::Instant::now();
    let removed = anastro_db::machines::removed_host_endpoints(&f.db).await?;
    let mut ids = HashSet::new();
    let mut issuers = HashSet::new();
    let config = match &f.node_config {
        Some(path) => Some(serde_json::from_str::<anastro_api_types::SignedConfig>(
            &std::fs::read_to_string(path)?,
        )?),
        None if removed.is_empty() => None,
        None => anyhow::bail!("no signed config for removed-host node denials"),
    };
    for (node, endpoint) in removed {
        ids.insert(endpoint.parse::<EndpointId>()?);
        // Also revoke bootstrap proofs issued by this worker's node key,
        // including older or freshly generated host-agent keys.
        if let Some(endpoint) = config.as_ref().and_then(|s| s.endpoints.get(&node)) {
            issuers.insert(endpoint.parse::<EndpointId>()?);
        }
    }
    anyhow::ensure!(
        started.elapsed() < POLL,
        "revocation query exceeded refresh interval"
    );
    write_atomic(path, render_denied(&ids, &issuers).as_bytes(), 0o644)?;
    Ok(())
}

fn publish(f: &Follow, identities: &BTreeMap<String, Identity>) {
    if let Some(path) = &f.identities_file
        && let Err(e) = write_atomic(
            path,
            anastro_api::auth::render_snapshot(identities).as_bytes(),
            0o600,
        )
    {
        tracing::error!(path = %path.display(), error = %e, "writing identities");
    }
    if let Some(path) = &f.relay_file {
        let ids: HashSet<EndpointId> = identities
            .keys()
            .filter_map(|id| match id.parse() {
                Ok(id) => Some(id),
                Err(e) => {
                    tracing::error!(endpoint = id, error = %e, "ignoring malformed enrolled endpoint");
                    None
                }
            })
            .collect();
        if let Err(e) = write_atomic(path, render_enrolled(&ids).as_bytes(), 0o644) {
            tracing::error!(path = %path.display(), error = %e, "writing the relay's enrolled endpoints");
        }
    }
}

/// Register this node's endpoint ID once `machined` has written it.
pub fn register_node(db: Db, name: String, id_file: PathBuf) {
    tokio::spawn(async move {
        let mut waiting_logged = false;
        loop {
            match std::fs::read_to_string(&id_file) {
                Ok(text) => match text.trim().parse::<EndpointId>() {
                    Ok(id) => {
                        match anastro_db::auth::register_node(&db, &name, &id.to_string()).await {
                            Ok(()) => {
                                tracing::info!(node = name, endpoint_id = %id, "registered this node");
                                return;
                            }
                            Err(e) => tracing::warn!(error = %e, "registering this node"),
                        }
                    }
                    Err(e) => {
                        tracing::error!(path = %id_file.display(), error = %e, "node ID is not an endpoint ID")
                    }
                },
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    if !waiting_logged {
                        tracing::info!(path = %id_file.display(), "waiting for machined to write the node ID");
                        waiting_logged = true;
                    }
                }
                Err(e) => {
                    tracing::warn!(path = %id_file.display(), error = %e, "reading node ID")
                }
            }
            tokio::time::sleep(POLL).await;
        }
    });
}

/// Apply the bootstrap-admin file if there is one. True once there's nothing
/// left to do: no file configured, or the cluster has a user.
async fn bootstrap(f: &Follow) -> bool {
    let Some(path) = &f.bootstrap_admin_file else {
        return true;
    };
    let text = match std::fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return false,
        Err(e) => {
            tracing::warn!(path = %path.display(), error = %e, "reading bootstrap admin");
            return false;
        }
    };
    let id: EndpointId = match text.trim().parse() {
        Ok(id) => id,
        Err(e) => {
            tracing::error!(path = %path.display(), error = %e, "bootstrap admin is not an endpoint ID");
            return false;
        }
    };
    match anastro_db::auth::bootstrap_admin(&f.db, "admin", &id.to_string()).await {
        Ok(true) => {
            tracing::info!(device = %id.fmt_short(), "created the first cluster admin");
            true
        }
        Ok(false) => true,
        Err(e) => {
            tracing::warn!(error = %e, "bootstrapping admin");
            false
        }
    }
}
