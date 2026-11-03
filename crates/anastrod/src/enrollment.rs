//! Enrollment follows Postgres (§11.4): nodes register themselves, users approve
//! devices, and every node's `apid` hands the result to the processes that can't
//! read the database: `machined`, which owns the node's iroh endpoint, and the relay.

use std::collections::{BTreeMap, HashSet};
use std::path::PathBuf;
use std::time::Duration;

use anastro_db::PgPool;
use anastro_db::auth::Identity;
use anastro_iroh_transport::{EndpointId, render_enrolled, write_atomic};

/// How quickly approvals and revocations reach every node.
const POLL: Duration = Duration::from_secs(2);

pub struct Follow {
    pub pool: PgPool,
    /// Who each enrolled endpoint is, for `machined` (`--identities`).
    pub identities_file: Option<PathBuf>,
    /// Where the local relay reads the set (`anastrod relay --enrolled`).
    pub relay_file: Option<PathBuf>,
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
            match anastro_db::auth::identities(&f.pool).await {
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
            tokio::time::sleep(POLL).await;
        }
    });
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
pub fn register_node(pool: PgPool, name: String, id_file: PathBuf) {
    tokio::spawn(async move {
        let mut waiting_logged = false;
        loop {
            match std::fs::read_to_string(&id_file) {
                Ok(text) => match text.trim().parse::<EndpointId>() {
                    Ok(id) => {
                        match anastro_db::auth::register_node(&pool, &name, &id.to_string()).await {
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
    match anastro_db::auth::bootstrap_admin(&f.pool, "admin", &id.to_string()).await {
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
