//! Enrollment follows Postgres (§11.4): nodes register themselves, users approve
//! devices, and every node's `apid` keeps its iroh endpoint and its relay in step.

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use anastro_db::PgPool;
use anastro_iroh_transport::{EndpointId, Enrolled, render_enrolled, write_atomic};
use tokio::sync::watch;

/// How quickly approvals and revocations reach every node.
const POLL: Duration = Duration::from_secs(2);

pub struct Follow {
    pub pool: PgPool,
    /// Where the local relay reads the set (`anastrod relay --enrolled`).
    pub relay_file: Option<PathBuf>,
    /// An endpoint ID that becomes the first cluster admin while no user exists (§18.3).
    pub bootstrap_admin_file: Option<PathBuf>,
}

/// Load the enrolled set now, then keep following it.
pub async fn follow(f: Follow) -> anyhow::Result<Enrolled> {
    bootstrap(&f).await;
    let initial = load(&f.pool).await?;
    publish(&f, &initial);
    let (tx, rx) = watch::channel(Arc::new(initial));
    tokio::spawn(async move {
        let mut bootstrapped = false;
        loop {
            tokio::time::sleep(POLL).await;
            if !bootstrapped {
                bootstrapped = bootstrap(&f).await;
            }
            match load(&f.pool).await {
                Ok(set) if set != **tx.borrow() => {
                    tracing::info!(count = set.len(), "enrolled endpoints changed");
                    publish(&f, &set);
                    tx.send_replace(Arc::new(set));
                }
                Ok(_) => {}
                Err(e) => {
                    tracing::warn!(error = %e, "reading enrolled endpoints; keeping the previous set")
                }
            }
        }
    });
    Ok(Enrolled::from_receiver(rx))
}

async fn load(pool: &PgPool) -> anyhow::Result<HashSet<EndpointId>> {
    let mut set = HashSet::new();
    for id in anastro_db::auth::enrolled_endpoints(pool).await? {
        match id.parse() {
            Ok(id) => {
                set.insert(id);
            }
            Err(e) => {
                tracing::error!(endpoint = id, error = %e, "ignoring malformed enrolled endpoint")
            }
        }
    }
    Ok(set)
}

fn publish(f: &Follow, set: &HashSet<EndpointId>) {
    if let Some(path) = &f.relay_file
        && let Err(e) = write_atomic(path, render_enrolled(set).as_bytes(), 0o644)
    {
        tracing::error!(path = %path.display(), error = %e, "writing the relay's enrolled endpoints");
    }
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
