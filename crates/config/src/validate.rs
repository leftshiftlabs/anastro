use std::fmt;
use std::time::Duration;

use crate::{Config, Role, StoreProvider};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Issue {
    pub path: String,
    pub message: String,
}

impl fmt::Display for Issue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.path, self.message)
    }
}

/// Cross-field rules that the type system can't express (§2.2, §2.3, §4.1).
pub fn validate(cfg: &Config) -> Vec<Issue> {
    let mut issues = Vec::new();
    let mut err = |path: &str, message: String| {
        issues.push(Issue {
            path: path.into(),
            message,
        })
    };

    let cp = &cfg.cluster.control_plane;
    if cp.is_empty() {
        err(
            "cluster.control_plane",
            "at least one control-plane node is required".into(),
        );
    } else if cp.len().is_multiple_of(2) {
        err(
            "cluster.control_plane",
            format!(
                "{} nodes: control-plane size must be odd (1, 3 or 5)",
                cp.len()
            ),
        );
    }

    let store_refs = [
        (
            "backup.store",
            cfg.backup.enabled,
            cfg.backup.store.as_deref(),
        ),
        (
            "filesystem.store",
            cfg.filesystem.enabled,
            cfg.filesystem.store.as_deref(),
        ),
        (
            "pidurable.payload_store",
            cfg.pidurable.enabled,
            cfg.pidurable.payload_store.as_deref(),
        ),
    ];
    for (path, enabled, name) in store_refs {
        match name {
            Some(name) if !cfg.storage.contains_key(name) => {
                err(path, format!("no [storage.{name}] defined"));
            }
            None if enabled && path != "pidurable.payload_store" => {
                err(path, "required when enabled".into());
            }
            _ => {}
        }
    }

    for (name, store) in &cfg.storage {
        let path = format!("storage.{name}");
        match store.provider {
            StoreProvider::Local => {
                if cp.len() > 1 {
                    err(
                        &path,
                        "provider = \"local\" is only allowed on single-node clusters".into(),
                    );
                }
                if store.path.is_none() {
                    err(&path, "provider = \"local\" requires path".into());
                }
            }
            StoreProvider::R2 | StoreProvider::S3 => {
                if store.bucket.is_none() {
                    err(&path, "bucket is required".into());
                }
                if store.provider == StoreProvider::R2 && store.account_id.is_none() {
                    err(&path, "account_id is required for R2".into());
                }
            }
        }
    }

    if let (Some(b), Some(w)) = (
        cfg.backup.store.as_deref().and_then(|n| cfg.storage.get(n)),
        cfg.filesystem
            .store
            .as_deref()
            .and_then(|n| cfg.storage.get(n)),
    ) && b.bucket.is_some()
        && b.bucket == w.bucket
        && b.account_id == w.account_id
    {
        err(
            "filesystem.store",
            "backups and workspaces must use different buckets (§12.1)".into(),
        );
    }

    if cfg.backup.enabled && cfg.filesystem.enabled {
        match (
            duration(
                "backup.policy.pitr_window",
                &cfg.backup.policy.pitr_window,
                &mut err,
            ),
            duration(
                "filesystem.gc.delete_after",
                &cfg.filesystem.gc.delete_after,
                &mut err,
            ),
        ) {
            (Some(pitr), Some(delete_after)) if pitr > delete_after => err(
                "backup.policy.pitr_window",
                "must be <= filesystem.gc.delete_after".into(),
            ),
            _ => {}
        }
    }

    if cfg.cloudflare.enabled && cfg.cloudflare.tunnel_token.is_none() {
        err(
            "cloudflare.tunnel_token",
            "required when cloudflare.enabled".into(),
        );
    }

    if let Some(node) = &cfg.node {
        let is_cp = node.roles.contains(&Role::Controlplane);
        let is_worker = node.roles.contains(&Role::Worker);
        if is_cp && !cp.contains(&node.name) {
            err(
                "node.name",
                format!(
                    "{:?} has the controlplane role but is not in cluster.control_plane",
                    node.name
                ),
            );
        }
        if is_worker
            && is_cp
            && cp.len() > 1
            && node
                .worker
                .as_ref()
                .and_then(|w| w.vm_disk.as_ref())
                .is_none()
        {
            err(
                "node.worker.vm_disk",
                "required for converged nodes in multi-node clusters (§2.3)".into(),
            );
        }
        if node.worker.is_some() && !is_worker {
            err(
                "node.worker",
                "set but node does not have the worker role".into(),
            );
        }
    }

    issues
}

fn duration(path: &str, value: &str, err: &mut impl FnMut(&str, String)) -> Option<Duration> {
    match humantime::parse_duration(value) {
        Ok(d) => Some(d),
        Err(e) => {
            err(path, format!("invalid duration {value:?}: {e}"));
            None
        }
    }
}
