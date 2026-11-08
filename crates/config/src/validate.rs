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

    for (i, key) in cfg.cluster.operator_keys.iter().enumerate() {
        if key.len() != 64 || !key.bytes().all(|b| b.is_ascii_hexdigit()) {
            err(
                &format!("cluster.operator_keys[{i}]"),
                format!("{key:?} is not a public key (64 hex characters)"),
            );
        }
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
                match store.path.as_deref() {
                    None => err(&path, "provider = \"local\" requires path".into()),
                    Some(p) if !p.starts_with(crate::LOCAL_STORE_ROOT) => err(
                        &format!("{path}.path"),
                        format!("local stores live under {}", crate::LOCAL_STORE_ROOT),
                    ),
                    _ => {}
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

    let otlp = &cfg.observability;
    match &otlp.otlp_endpoint {
        Some(url) if !(url.starts_with("https://") || url.starts_with("http://")) => err(
            "observability.otlp_endpoint",
            format!("{url:?} must be an http(s) URL, e.g. https://otel.example.com:4318"),
        ),
        None if !otlp.otlp_headers.is_empty() => err(
            "observability.otlp_headers",
            "set without observability.otlp_endpoint".into(),
        ),
        _ => {}
    }
    for name in otlp.otlp_headers.keys() {
        if name.is_empty()
            || !name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        {
            err(
                &format!("observability.otlp_headers.{name}"),
                format!("{name:?} is not an HTTP header name"),
            );
        }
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

    for (path, value) in [
        (
            "postgres.upgrade.max_write_pause",
            &cfg.postgres.upgrade.max_write_pause,
        ),
        (
            "postgres.upgrade.rollback_window",
            &cfg.postgres.upgrade.rollback_window,
        ),
    ] {
        duration(path, value, &mut err);
    }

    if let Some(max) = cfg.inference.token_ttl.get("personal_max") {
        duration("inference.token_ttl.personal_max", max, &mut err);
    }
    for kind in &cfg.inference.account_kinds {
        if !crate::INFERENCE_KINDS.contains(&kind.as_str()) {
            err(
                "inference.account_kinds",
                format!(
                    "unknown account kind {kind:?}: one of {}",
                    crate::INFERENCE_KINDS.join(", ")
                ),
            );
        }
    }

    let schedules = [
        (
            "backup.policy.base_backup",
            Some(&cfg.backup.policy.base_backup),
        ),
        (
            "backup.verify.schedule",
            cfg.backup.verify.schedule.as_ref(),
        ),
        ("filesystem.gc.schedule", Some(&cfg.filesystem.gc.schedule)),
    ];
    for (path, schedule) in schedules {
        if let Some(Err(e)) = schedule.map(|s| s.parse::<crate::Schedule>()) {
            err(path, e);
        }
    }

    if let Some(store) = cfg.backup.store.as_deref().and_then(|n| cfg.storage.get(n))
        && cfg.backup.enabled
        && store.provider != StoreProvider::Local
        && (store.access_key_id.is_none() || store.secret_access_key.is_none())
    {
        err(
            "backup.store",
            "the backups store needs access_key_id and secret_access_key".into(),
        );
    }

    if cfg.cloudflare.enabled && cfg.cloudflare.tunnel_token.is_none() {
        err(
            "cloudflare.tunnel_token",
            "required when cloudflare.enabled".into(),
        );
    }

    if cfg.node.is_some() && cp.len() > 1 {
        let members = cfg.network.private.as_ref().map(|p| &p.members);
        for name in cp {
            if !members.is_some_and(|m| m.contains_key(name)) {
                err(
                    "network.private.members",
                    format!(
                        "no private address for {name}: give its first interface a static address"
                    ),
                );
            }
        }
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
        match (&node.iroh.relay_url, cfg.iroh.run_relay) {
            (None, true) if is_cp => err(
                "node.iroh.relay_url",
                "required on control-plane nodes when iroh.run_relay = true".into(),
            ),
            (Some(url), false) if !cfg.iroh.relays.contains(url) => err(
                "node.iroh.relay_url",
                format!(
                    "{url:?} is not run by this node (iroh.run_relay = false) nor listed in iroh.relays"
                ),
            ),
            _ => {}
        }
        if let Some(url) = &node.iroh.relay_url
            && !(url.starts_with("https://") || url.starts_with("http://"))
        {
            err(
                "node.iroh.relay_url",
                format!("{url:?} must be an http(s) URL"),
            );
        }
        if node.worker.is_some() && !is_worker {
            err(
                "node.worker",
                "set but node does not have the worker role".into(),
            );
        }
        for (i, iface) in node.network.interfaces.iter().enumerate() {
            let path = format!("node.network.interfaces[{i}].match");
            if iface.match_.is_empty() {
                err(&path, "needs mac or name".into());
            }
            for key in iface.match_.keys().filter(|k| *k != "mac" && *k != "name") {
                err(&path, format!("unknown key {key:?}: mac or name"));
            }
        }
    }

    issues
}

/// Rules spanning several node files. Each control-plane relay is a separate
/// stateful server, so every node needs its own relay URL (§11.3).
pub fn validate_nodes<'a>(nodes: impl IntoIterator<Item = (&'a str, &'a Config)>) -> Vec<Issue> {
    let mut seen: std::collections::BTreeMap<&str, &str> = Default::default();
    let mut issues = Vec::new();
    for (name, cfg) in nodes {
        let Some(node) = &cfg.node else { continue };
        if !cfg.iroh.run_relay {
            continue;
        }
        if let Some(url) = &node.iroh.relay_url
            && let Some(other) = seen.insert(url, name)
        {
            issues.push(Issue {
                path: format!("nodes/{name}.toml: node.iroh.relay_url"),
                message: format!("{url:?} is also used by {other}; each relay needs its own URL"),
            });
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
