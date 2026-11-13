//! Fresh, primary-backed revocations for relay admission. Unlike enrollment,
//! missing, unreadable or expired denial state must fail closed, including
//! after a relay restarts while its API/database is offline.

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::{Arc, RwLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::EndpointId;

/// The API refreshes every two seconds. Bound stale admission during a node's
/// database outage without requiring the relay to connect to Postgres.
pub const DENIAL_TTL: Duration = Duration::from_secs(30);

#[derive(Debug)]
struct Snapshot {
    expires: SystemTime,
    ids: HashSet<EndpointId>,
    issuers: HashSet<EndpointId>,
}

#[derive(Clone, Debug)]
pub struct Denied(Arc<RwLock<Option<Snapshot>>>);

impl Denied {
    /// Read and refresh a root-controlled snapshot. Every error invalidates
    /// admission; retaining an old empty set would resurrect removed hosts.
    pub fn watch_file(path: PathBuf) -> Self {
        let state = Self(Arc::new(RwLock::new(read(&path).ok())));
        let weak = Arc::downgrade(&state.0);
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_secs(1)).await;
                let Some(state) = weak.upgrade() else { return };
                let next = read(&path).inspect_err(|e| {
                    tracing::warn!(path = %path.display(), error = %e, "relay denial snapshot unavailable; denying admission");
                });
                let mut current = state.write().unwrap();
                match next {
                    Ok(next) => *current = Some(next),
                    Err(_) => {
                        // Keep known denials even for recovery keys, while
                        // invalidating all enrollment/proof admission.
                        if let Some(last) = current.as_mut() {
                            last.expires = UNIX_EPOCH;
                        }
                    }
                }
            }
        });
        state
    }

    pub fn allows(&self, id: &EndpointId) -> bool {
        self.allows_with_recovery(id, false)
    }

    /// Configured operator/node keys remain reachable for sealed-node recovery.
    /// A fresh explicit endpoint denial still takes precedence over that trust.
    pub(crate) fn allows_with_recovery(&self, id: &EndpointId, recovery: bool) -> bool {
        match self.0.read().unwrap().as_ref() {
            Some(s) => !s.ids.contains(id) && (s.expires > SystemTime::now() || recovery),
            None => recovery,
        }
    }

    /// Revoking a worker's proofs must not revoke its control-plane node key
    /// when the same node also runs a host agent.
    pub fn allows_proof_by(&self, node: &EndpointId) -> bool {
        self.0
            .read()
            .unwrap()
            .as_ref()
            .is_some_and(|s| s.expires > SystemTime::now() && !s.issuers.contains(node))
    }
}

fn read(path: &std::path::Path) -> anyhow::Result<Snapshot> {
    parse(&std::fs::read_to_string(path)?)
}

fn parse(text: &str) -> anyhow::Result<Snapshot> {
    let (expires, ids) = text
        .split_once('\n')
        .ok_or_else(|| anyhow::anyhow!("missing denial expiry"))?;
    let expires = UNIX_EPOCH
        .checked_add(Duration::from_secs(expires.parse()?))
        .ok_or_else(|| anyhow::anyhow!("denial expiry overflows"))?;
    // Expired snapshots retain known denials for recovery keys but never
    // authorize enrollment or proofs. Refuse implausibly future deadlines.
    let remaining = expires
        .duration_since(SystemTime::now())
        .unwrap_or_default();
    anyhow::ensure!(
        remaining <= DENIAL_TTL,
        "denial expiry is too far in the future"
    );
    let (ids, issuers) = ids
        .split_once("!issuers\n")
        .ok_or_else(|| anyhow::anyhow!("missing proof issuers"))?;
    Ok(Snapshot {
        expires,
        ids: crate::enrolled::parse(ids)?,
        issuers: crate::enrolled::parse(issuers)?,
    })
}

pub fn render_denied(ids: &HashSet<EndpointId>, issuers: &HashSet<EndpointId>) -> String {
    let expires = (SystemTime::now() + DENIAL_TTL)
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs();
    format!(
        "{expires}\n{}!issuers\n{}",
        crate::render_enrolled(ids),
        crate::render_enrolled(issuers)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn denial_state_fails_closed_and_recovers_only_from_a_fresh_valid_snapshot() {
        let path = std::env::temp_dir().join(format!(
            "anastro-denied-{}",
            crate::SecretKey::generate().public()
        ));
        let host = crate::SecretKey::generate().public();
        let denied = Denied::watch_file(path.clone());
        assert!(!denied.allows(&host), "missing state");
        assert!(
            denied.allows_with_recovery(&host, true),
            "signed-config recovery before database bootstrap"
        );
        let check = |text: String, expected| {
            let denied = denied.clone();
            let path = path.clone();
            async move {
                crate::write_atomic(&path, text.as_bytes(), 0o600).unwrap();
                tokio::time::sleep(Duration::from_millis(1150)).await;
                assert_eq!(denied.allows(&host), expected);
            }
        };
        check(render_denied(&HashSet::new(), &HashSet::new()), true).await;
        check(
            render_denied(&HashSet::from([host]), &HashSet::new()),
            false,
        )
        .await;
        assert!(
            !denied.allows_with_recovery(&host, true),
            "known denial precedes recovery trust"
        );
        check("malformed".into(), false).await;
        assert!(
            !denied.allows_with_recovery(&host, true),
            "unreadable state keeps known denials"
        );
        check("0\n".into(), false).await;
        check(render_denied(&HashSet::new(), &HashSet::new()), true).await;
        std::fs::remove_file(&path).unwrap();
        tokio::time::sleep(Duration::from_millis(1150)).await;
        assert!(
            !denied.allows(&host),
            "deleted state cannot restore admission"
        );
        std::fs::create_dir(&path).unwrap();
        tokio::time::sleep(Duration::from_millis(1150)).await;
        assert!(!denied.allows(&host), "unreadable state fails closed");
        std::fs::remove_dir(&path).unwrap();
        check(render_denied(&HashSet::new(), &HashSet::new()), true).await;
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn expiry_is_checked_even_without_a_file_change() {
        let id = crate::SecretKey::generate().public();
        let denied = Denied(Arc::new(RwLock::new(Some(Snapshot {
            expires: UNIX_EPOCH,
            ids: HashSet::new(),
            issuers: HashSet::new(),
        }))));
        assert!(!denied.allows(&id));
        assert!(parse(&format!("{}\n", u64::MAX / 2)).is_err());
    }
}
