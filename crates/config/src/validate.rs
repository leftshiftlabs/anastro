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
        let path = format!("cluster.operator_keys[{i}]");
        if key == crate::OPERATOR_KEY_SENTINEL {
            err(
                &path,
                "replace the example placeholder with the unique key printed by `anastroctl cluster key operator`".into(),
            );
        } else if key.len() != 64 || !key.bytes().all(|b| b.is_ascii_hexdigit()) {
            err(
                &path,
                format!("{key:?} is not a public key (64 hex characters)"),
            );
        } else if crate::insecure_operator_key(key) {
            err(
                &path,
                "this publicly known test key cannot be an operator key; generate a unique key with `anastroctl cluster key operator`".into(),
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
    for (path, _, name) in store_refs {
        if path != "filesystem.store"
            && let Some(n) = name
            && cfg.storage.get(n).map(|s| s.provider) == Some(StoreProvider::Garage)
        {
            err(
                path,
                "a garage store holds workspaces only (§12.5): keep this on an external store"
                    .into(),
            );
        }
    }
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
        let unused: &[(&str, bool)] = match store.provider {
            StoreProvider::Local => &[
                ("account_id", store.account_id.is_some()),
                ("bucket", store.bucket.is_some()),
                ("prefix", store.prefix.is_some()),
                ("endpoint", store.endpoint.is_some()),
                ("region", store.region.is_some()),
                ("path_style", store.path_style.is_some()),
                ("sts_role_arn", store.sts_role_arn.is_some()),
                ("access_key_id", store.access_key_id.is_some()),
                ("secret_access_key", store.secret_access_key.is_some()),
                ("temp_credentials", store.temp_credentials.is_some()),
            ],
            StoreProvider::R2 => &[
                ("endpoint", store.endpoint.is_some()),
                ("region", store.region.is_some()),
                ("path_style", store.path_style.is_some()),
                ("sts_role_arn", store.sts_role_arn.is_some()),
                ("path", store.path.is_some()),
            ],
            StoreProvider::S3 => &[
                ("account_id", store.account_id.is_some()),
                ("path", store.path.is_some()),
            ],
            StoreProvider::Garage => &[
                ("account_id", store.account_id.is_some()),
                ("bucket", store.bucket.is_some()),
                ("prefix", store.prefix.is_some()),
                ("endpoint", store.endpoint.is_some()),
                ("region", store.region.is_some()),
                ("path_style", store.path_style.is_some()),
                ("sts_role_arn", store.sts_role_arn.is_some()),
                ("path", store.path.is_some()),
                ("access_key_id", store.access_key_id.is_some()),
                ("secret_access_key", store.secret_access_key.is_some()),
                ("temp_credentials", store.temp_credentials.is_some()),
            ],
        };
        if store.provider != StoreProvider::Garage && store.replication.is_some() {
            err(
                &format!("{path}.replication"),
                format!("not used by provider = {:?}", store.provider),
            );
        }
        if store.provider != StoreProvider::Garage && store.org_quota_bytes.is_some() {
            err(
                &format!("{path}.org_quota_bytes"),
                format!("not used by provider = {:?}", store.provider),
            );
        }
        for (field, _) in unused.iter().filter(|(_, set)| *set) {
            err(
                &format!("{path}.{field}"),
                format!("not used by provider = {:?}", store.provider),
            );
        }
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
            StoreProvider::Garage => {
                // Its bucket is `anastro-<name>` (§12.5).
                if name.is_empty()
                    || name.len() > 55
                    || !name
                        .bytes()
                        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
                {
                    err(
                        &path,
                        "a garage store's name is lowercase letters, digits and -, at most 55"
                            .into(),
                    );
                }
                if let Some(r) = store.replication
                    && !(1..=7).contains(&r)
                {
                    err(
                        &format!("{path}.replication"),
                        format!("{r}: between 1 and 7"),
                    );
                }
                if let Some(quota) = store.org_quota_bytes
                    && (quota == 0 || quota > i64::MAX as u64)
                {
                    err(
                        &format!("{path}.org_quota_bytes"),
                        format!("{quota}: between 1 and {}", i64::MAX),
                    );
                }
            }
            StoreProvider::R2 | StoreProvider::S3 => {
                if store.bucket.is_none() {
                    err(&path, "bucket is required".into());
                }
                if store.provider == StoreProvider::R2 && store.account_id.is_none() {
                    err(&path, "account_id is required for R2".into());
                }
                if let Some(p) = &store.prefix
                    && (p.starts_with('/') || !(p.is_empty() || p.ends_with('/')))
                {
                    err(
                        &format!("{path}.prefix"),
                        format!("{p:?}: a prefix ends with / and doesn't start with one"),
                    );
                }
                if let Some(e) = &store.endpoint
                    && !(e.starts_with("https://") || e.starts_with("http://"))
                {
                    err(
                        &format!("{path}.endpoint"),
                        format!("{e:?} must be an http(s) URL"),
                    );
                }
                if store.access_key_id.is_some() != store.secret_access_key.is_some() {
                    err(
                        &path,
                        "access_key_id and secret_access_key go together".into(),
                    );
                }
            }
        }
        if let Some(t) = &store.temp_credentials {
            duration(
                &format!("{path}.temp_credentials.max_ttl"),
                &t.max_ttl,
                &mut err,
            );
            if t.api_token.is_none() && store.provider == StoreProvider::R2 {
                err(
                    &format!("{path}.temp_credentials.api_token"),
                    "R2 mints runners' credentials with a Cloudflare API token (§12.3)".into(),
                );
            }
            if t.api_token.is_some() && store.provider != StoreProvider::R2 {
                err(
                    &format!("{path}.temp_credentials.api_token"),
                    "only R2 mints with an API token".into(),
                );
            }
        }
    }

    // §12.5: one Garage, for one store.
    if cfg
        .storage
        .values()
        .filter(|s| s.provider == StoreProvider::Garage && !s.read_only)
        .count()
        > 1
    {
        err(
            "storage",
            "more than one garage store: storage nodes run Garage for one".into(),
        );
    }

    // §12.1: two stores never share objects.
    let stores: Vec<_> = cfg.storage.iter().collect();
    for (i, (a_name, a)) in stores.iter().enumerate() {
        for (b_name, b) in &stores[i + 1..] {
            if overlap(a, b) {
                err(
                    &format!("storage.{b_name}"),
                    format!(
                        "its objects would overlap storage.{a_name}'s: give it another bucket, prefix or path"
                    ),
                );
            }
        }
    }

    for (path, enabled, name) in [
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
    ] {
        if let Some(store) = name.and_then(|n| cfg.storage.get(n))
            && enabled
            && store.read_only
        {
            err(
                path,
                "the store is read_only (left by `anastroctl cluster storage migrate`)".into(),
            );
        }
    }

    if let Some(store) = cfg
        .filesystem
        .store
        .as_deref()
        .and_then(|n| cfg.storage.get(n))
        && cfg.filesystem.enabled
    {
        // Runners read with credentials minted from these (§12.3), and
        // `schedd` collects garbage with them.
        let creds = store.access_key_id.is_some() && store.secret_access_key.is_some();
        match store.provider {
            StoreProvider::Local => {}
            StoreProvider::R2 if !creds || store.temp_credentials.is_none() => err(
                "filesystem.store",
                "an R2 workspaces store needs access_key_id, secret_access_key and temp_credentials (§12.3)".into(),
            ),
            StoreProvider::S3 if !creds || store.sts_role_arn.is_none() => err(
                "filesystem.store",
                "an S3 workspaces store needs access_key_id, secret_access_key and sts_role_arn (§12.3)".into(),
            ),
            _ => {}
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

    // An asynchronous failover could lose an acknowledged head CAS, and
    // fencing depends on CAS results never being rolled back (§13.9).
    if cfg.filesystem.enabled
        && crate::postgres_ha(cfg)
        && cfg.postgres.synchronous == crate::SyncMode::Off
    {
        err(
            "postgres.synchronous",
            "may not be \"off\" with filesystem.enabled in HA mode".into(),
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

    if cfg.threads.archive_after_settled != "off" {
        duration(
            "threads.archive_after_settled",
            &cfg.threads.archive_after_settled,
            &mut err,
        );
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
        ("machines.idle_spin_down", &cfg.machines.idle_spin_down),
        (
            "machines.destroy_after_archive",
            &cfg.machines.destroy_after_archive,
        ),
        ("machines.history.keep_age", &cfg.machines.history.keep_age),
        ("machines.drain.max_pause", &cfg.machines.drain.max_pause),
        ("machines.drain.timeout", &cfg.machines.drain.timeout),
    ] {
        duration(path, value, &mut err);
    }

    let download = &cfg.upgrade.download;
    for (path, value, max) in [
        (
            "upgrade.download.connect_timeout",
            &download.connect_timeout,
            Duration::from_secs(60),
        ),
        (
            "upgrade.download.first_byte_timeout",
            &download.first_byte_timeout,
            Duration::from_secs(120),
        ),
        (
            "upgrade.download.idle_timeout",
            &download.idle_timeout,
            Duration::from_secs(300),
        ),
        (
            "upgrade.download.total_timeout",
            &download.total_timeout,
            Duration::from_secs(4 * 60 * 60),
        ),
    ] {
        if let Some(value) = duration(path, value, &mut err) {
            if value.is_zero() {
                err(path, "must be greater than zero".into());
            } else if value > max {
                err(
                    path,
                    format!("must be no more than {}", humantime::format_duration(max)),
                );
            }
        }
    }
    for (path, value, min, max) in [
        (
            "upgrade.download.max_artifact_bytes",
            download.max_artifact_bytes,
            1 << 20,
            64 << 30,
        ),
        (
            "upgrade.download.max_release_bytes",
            download.max_release_bytes,
            3 << 20,
            128 << 30,
        ),
        (
            "upgrade.download.max_manifest_bytes",
            download.max_manifest_bytes,
            1 << 10,
            8 << 20,
        ),
        (
            "upgrade.download.min_free_bytes",
            download.min_free_bytes,
            64 << 20,
            1 << 40,
        ),
    ] {
        if value < min || value > max {
            err(path, format!("must be between {min} and {max}"));
        }
    }
    if download.max_release_bytes < download.max_artifact_bytes {
        err(
            "upgrade.download.max_release_bytes",
            "must be at least upgrade.download.max_artifact_bytes".into(),
        );
    }
    if download.max_redirects > 5 {
        err(
            "upgrade.download.max_redirects",
            "must be between 0 and 5".into(),
        );
    }
    for (path, value, max) in [
        (
            "upgrade.download.max_concurrent",
            download.max_concurrent,
            4,
        ),
        ("upgrade.download.max_headers", download.max_headers, 128),
        (
            "upgrade.download.max_header_bytes",
            download.max_header_bytes,
            64 << 10,
        ),
    ] {
        if value == 0 || value > max {
            err(path, format!("must be between 1 and {max}"));
        }
    }

    if let Some(grace) = &cfg.pidurable.steer_grace {
        duration("pidurable.steer_grace", grace, &mut err);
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

    auth(&cfg.auth, &mut err);

    let op = &cfg.integrations.onepassword;
    if op.cache.as_deref().is_some_and(|c| c != "machine") {
        err(
            "integrations.onepassword.cache",
            "\"machine\" is the only cache: values live for the machine's current start".into(),
        );
    }
    if !op.connect_url.is_empty() && !op.connect_url.starts_with("https://") {
        err(
            "integrations.onepassword.connect_url",
            "a 1Password Connect server is reached over https://".into(),
        );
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
        && !matches!(store.provider, StoreProvider::Local | StoreProvider::Garage)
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
        if let Some(worker) = &node.worker {
            if is_cp && !worker.devices.is_empty() {
                err(
                    "node.worker.devices",
                    "GPU/USB passthrough requires a dedicated worker".into(),
                );
            }
            let mut paths = std::collections::HashSet::new();
            for (name, path) in &worker.devices {
                if !(name.starts_with("gpu:") || name.starts_with("usb:"))
                    || name.len() <= 4
                    || !valid_pci_path(path)
                {
                    err(
                        "node.worker.devices",
                        format!(
                            "{name:?}: use gpu:<name> or usb:<name> with /sys/bus/pci/devices/0000:00:00.0"
                        ),
                    );
                }
                if !paths.insert(path) {
                    err(
                        "node.worker.devices",
                        format!("{path} is assigned more than once"),
                    );
                }
            }
            if worker
                .capabilities
                .iter()
                .any(|c| c.starts_with("gpu:") || c.starts_with("usb:"))
            {
                err(
                    "node.worker.capabilities",
                    "GPU/USB capabilities must be declared in node.worker.devices".into(),
                );
            }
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
            (Some(url), true)
                if !is_cp
                    && !cfg.iroh.control_plane_relays.is_empty()
                    && !cfg.iroh.control_plane_relays.values().any(|u| u == url)
                    && !cfg.iroh.relays.contains(url) =>
            {
                err(
                    "node.iroh.relay_url",
                    format!(
                        "{url:?} is neither a control-plane node's relay nor listed in iroh.relays"
                    ),
                )
            }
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
        let is_storage = node.roles.contains(&Role::Storage);
        let st = &node.storage;
        if !is_storage {
            for (field, set) in [
                ("objects_disk", st.objects_disk.is_some()),
                ("zone", st.zone.is_some()),
                ("capacity", st.capacity.is_some()),
            ] {
                if set {
                    err(
                        &format!("node.storage.{field}"),
                        "set but node does not have the storage role".into(),
                    );
                }
            }
        } else if cp.len() > 1 && st.objects_disk.is_none() {
            err(
                "node.storage.objects_disk",
                "required for storage nodes in multi-node clusters (§12.5)".into(),
            );
        }
        if let Some(z) = &st.zone
            && z.trim().is_empty()
        {
            err("node.storage.zone", "empty".into());
        }
        if let Some(c) = &st.capacity
            && !valid_capacity(c)
        {
            err(
                "node.storage.capacity",
                format!("{c:?}: a share (80%) or an amount (2T, 500GiB)"),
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
    let mut storage_nodes = 0usize;
    let mut cluster: Option<&Config> = None;
    for (name, cfg) in nodes {
        cluster.get_or_insert(cfg);
        let Some(node) = &cfg.node else { continue };
        if node.roles.contains(&Role::Storage) {
            storage_nodes += 1;
        }
        // Only control-plane nodes run one; a worker's is one of theirs.
        if !cfg.iroh.run_relay || !node.roles.contains(&Role::Controlplane) {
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
    // §12.5: Garage keeps each copy on another storage node, spread over as
    // many zones as there are.
    for (store, s) in cluster.iter().flat_map(|c| &c.storage) {
        if s.provider != StoreProvider::Garage || s.read_only {
            continue;
        }
        let message = if storage_nodes == 0 {
            "no node has the storage role".to_owned()
        } else if usize::from(s.replication()) > storage_nodes {
            format!(
                "replication = {} but there are {storage_nodes} storage node(s)",
                s.replication(),
            )
        } else {
            continue;
        };
        issues.push(Issue {
            path: format!("storage.{store}"),
            message,
        });
    }
    issues
}

/// `"80%"`, or an amount in binary units (`"2T"`, `"500GiB"`).
fn valid_capacity(s: &str) -> bool {
    let s = s.trim();
    if let Some(pct) = s.strip_suffix('%') {
        return pct
            .trim()
            .parse::<f64>()
            .is_ok_and(|p| p > 0.0 && p <= 100.0);
    }
    let digits = s.find(|c: char| !c.is_ascii_digit()).unwrap_or(s.len());
    let (n, unit) = s.split_at(digits);
    n.parse::<u64>().is_ok_and(|n| n > 0)
        && matches!(
            unit.trim().trim_end_matches(['B', 'i']),
            "" | "K" | "k" | "M" | "G" | "T"
        )
}

/// Whether two stores resolve to the same bucket (or directory) with one's
/// prefix inside the other's.
fn overlap(a: &crate::Store, b: &crate::Store) -> bool {
    let nested = |x: &str, y: &str| x.starts_with(y) || y.starts_with(x);
    match (a.provider, b.provider) {
        (StoreProvider::Garage, _) | (_, StoreProvider::Garage) => false,
        (StoreProvider::Local, StoreProvider::Local) => match (&a.path, &b.path) {
            (Some(x), Some(y)) => nested(
                &format!("{}/", x.trim_end_matches('/')),
                &format!("{}/", y.trim_end_matches('/')),
            ),
            _ => false,
        },
        (StoreProvider::Local, _) | (_, StoreProvider::Local) => false,
        _ => {
            a.s3_endpoint() == b.s3_endpoint()
                && a.bucket.is_some()
                && a.bucket == b.bucket
                && nested(a.prefix(), b.prefix())
        }
    }
}

/// `[auth]` (§18.9): its durations, and each OIDC provider's issuer, domains
/// and roles.
fn auth(auth: &crate::Auth, err: &mut impl FnMut(&str, String)) {
    let idle = duration("auth.session_idle", &auth.session_idle, &mut *err);
    let max = duration("auth.session_max", &auth.session_max, &mut *err);
    let step_up = duration("auth.step_up", &auth.step_up, &mut *err);
    cloudflare_access(&auth.cloudflare_access, &mut *err);
    let api_token_max = duration("auth.api_token_max_ttl", &auth.api_token_max_ttl, &mut *err);
    if let (Some(idle), Some(max)) = (idle, max)
        && idle > max
    {
        err(
            "auth.session_idle",
            "longer than auth.session_max, so it never applies".into(),
        );
    }
    for (path, d) in [
        ("auth.session_idle", idle),
        ("auth.session_max", max),
        ("auth.step_up", step_up),
        ("auth.api_token_max_ttl", api_token_max),
    ] {
        if d.is_some_and(|d| d < Duration::from_secs(30)) {
            err(path, "at least 30s".into());
        }
    }
    if step_up.is_some_and(|d| d > Duration::from_secs(3600)) {
        err(
            "auth.step_up",
            "at most 1h: it is how fresh a sign-in must be".into(),
        );
    }

    let mut names = std::collections::BTreeSet::new();
    for (i, p) in auth.oidc.iter().enumerate() {
        let at = |field: &str| format!("auth.oidc[{i}].{field}");
        let slug = !p.name.is_empty()
            && p.name.len() <= 40
            && p.name
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
            && !p.name.starts_with('-')
            && !p.name.ends_with('-');
        if !slug {
            err(
                &at("name"),
                format!(
                    "{:?}: 1-40 lowercase letters, digits and inner dashes",
                    p.name
                ),
            );
        } else if !names.insert(p.name.as_str()) {
            err(&at("name"), format!("{:?} names two providers", p.name));
        }
        if !oidc_issuer(&p.issuer) {
            err(
                &at("issuer"),
                format!(
                    "{:?}: an https:// URL without a query or fragment",
                    p.issuer
                ),
            );
        }
        if p.client_id.trim().is_empty() {
            err(&at("client_id"), "required".into());
        }
        for d in &p.allowed_domains {
            let ok = d.contains('.')
                && d.split('.').all(|label| {
                    !label.is_empty()
                        && label
                            .bytes()
                            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
                });
            if !ok {
                err(
                    &at("allowed_domains"),
                    format!("{d:?} is not a lowercase domain like \"example.com\""),
                );
            }
        }
        if let Some(ap) = &p.auto_provision {
            if p.allowed_domains.is_empty() {
                err(
                    &at("auto_provision"),
                    "needs allowed_domains: only verified emails in them are provisioned".into(),
                );
            }
            if !["admin", "member", "viewer"].contains(&ap.role.as_str()) {
                err(
                    &at("auto_provision.role"),
                    format!("{:?}: one of admin, member, viewer", ap.role),
                );
            }
        }
        if p.trust_email && p.allowed_domains.is_empty() {
            err(
                &at("trust_email"),
                "needs allowed_domains: emails only link or provision there".into(),
            );
        }
        if p.group_claim.as_deref().is_some_and(str::is_empty) {
            err(&at("group_claim"), "empty".into());
        }
        for (j, m) in p.role_mappings.iter().enumerate() {
            let at = |field: &str| format!("auth.oidc[{i}].role_mappings[{j}].{field}");
            if m.group.is_empty() {
                err(&at("group"), "empty".into());
            }
            match m.role.split_once(':') {
                Some(("org", r)) if ["owner", "admin", "member", "viewer"].contains(&r) => {
                    if p.org.is_none() {
                        err(&at("role"), "an org role needs the provider's org".into());
                    }
                }
                Some(("cluster", r)) if ["admin", "operator", "viewer"].contains(&r) => {}
                _ => err(
                    &at("role"),
                    format!(
                        "{:?}: org:<owner|admin|member|viewer> or cluster:<admin|operator|viewer>",
                        m.role
                    ),
                ),
            }
        }
    }
}

/// `[auth.cloudflare_access]`: a team domain and an audience once enabled.
fn cloudflare_access(cf: &crate::CloudflareAccess, err: &mut impl FnMut(&str, String)) {
    if !cf.enabled {
        return;
    }
    let d = &cf.team_domain;
    let ok = d.contains('.')
        && d.split('.').all(|label| {
            !label.is_empty()
                && label
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        });
    if !ok {
        err(
            "auth.cloudflare_access.team_domain",
            format!("{d:?}: a hostname like \"example.cloudflareaccess.com\""),
        );
    }
    if cf.audience.is_none() {
        err(
            "auth.cloudflare_access.audience",
            "required: the Access application's AUD tag, as a secret".into(),
        );
    }
}

/// `https://host[:port][/path]`, or plain `http://` to loopback for a local
/// issuer in development.
fn oidc_issuer(issuer: &str) -> bool {
    let rest = if let Some(r) = issuer.strip_prefix("https://") {
        r
    } else if let Some(r) = issuer.strip_prefix("http://") {
        let host = r.split(['/', ':']).next().unwrap_or_default();
        if !matches!(host, "localhost" | "127.0.0.1") {
            return false;
        }
        r
    } else {
        return false;
    };
    let host = rest.split(['/', ':']).next().unwrap_or_default();
    !host.is_empty() && !rest.contains(['?', '#', ' ', '@'])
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

fn valid_pci_path(path: &str) -> bool {
    let Some(id) = path.strip_prefix("/sys/bus/pci/devices/") else {
        return false;
    };
    id.len() == 12
        && id.bytes().enumerate().all(|(i, b)| match i {
            4 | 7 => b == b':',
            10 => b == b'.',
            _ => b.is_ascii_hexdigit(),
        })
}
