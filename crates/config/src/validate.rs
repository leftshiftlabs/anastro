use std::collections::BTreeSet;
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

    for (field, keys) in [
        ("deploy_keys", &cfg.cluster.deploy_keys),
        ("plan_keys", &cfg.cluster.plan_keys),
    ] {
        for (i, key) in keys.iter().enumerate() {
            let path = format!("cluster.{field}[{i}]");
            if key.len() != 64 || !key.bytes().all(|b| b.is_ascii_hexdigit()) {
                err(
                    &path,
                    format!("{key:?} is not a public key (64 hex characters)"),
                );
            } else if crate::insecure_operator_key(key) {
                err(
                    &path,
                    "this publicly known test key cannot be trusted; generate a unique key".into(),
                );
            } else if cfg
                .cluster
                .operator_keys
                .iter()
                .any(|k| k.eq_ignore_ascii_case(key))
            {
                err(
                    &path,
                    "this key is already an operator key; give CI a key of its own".into(),
                );
            }
        }
    }
    let signers = || {
        cfg.cluster
            .operator_keys
            .iter()
            .chain(&cfg.cluster.deploy_keys)
    };
    for (key, pin) in &cfg.cluster.ml_dsa_keys {
        let path = format!("cluster.ml_dsa_keys.{key}");
        if !signers().any(|k| k.eq_ignore_ascii_case(key)) {
            err(&path, "not an operator or deploy key".into());
        } else if pin.parse::<anastro_pqsig::Fingerprint>().is_err() {
            err(
                &path,
                format!(
                    "{pin:?} is not an ML-DSA key fingerprint (64 hex characters, as `anastroctl cluster key operator --ml-dsa` prints it)"
                ),
            );
        }
    }
    if cfg.cluster.hybrid() {
        for key in signers() {
            if cfg.cluster.ml_dsa().pin(key).is_none() {
                err(
                    "cluster.ml_dsa_keys",
                    format!(
                        "{key} has no ML-DSA key, and cluster.signatures is hybrid; add the fingerprint `anastroctl cluster key operator --ml-dsa` (or `key deploy --ml-dsa`) prints, or set cluster.signatures = \"ed25519\""
                    ),
                );
            }
        }
    }
    if let Some(key) = cfg.cluster.deploy_keys.iter().find(|k| {
        cfg.cluster
            .plan_keys
            .iter()
            .any(|p| p.eq_ignore_ascii_case(k))
    }) {
        err(
            "cluster.plan_keys",
            format!("{key} is a deploy key too; a plan key can only read"),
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
        (
            "machines.package_firewall.cooldown",
            &cfg.machines.package_firewall.cooldown,
        ),
    ] {
        duration(path, value, &mut err);
    }
    let up = &cfg.machines.package_firewall.upstream;
    for (path, url) in [
        ("machines.package_firewall.upstream.npm", &up.npm),
        ("machines.package_firewall.upstream.pypi", &up.pypi),
        (
            "machines.package_firewall.upstream.pypi_files",
            &up.pypi_files,
        ),
        (
            "machines.package_firewall.upstream.crates_index",
            &up.crates_index,
        ),
        ("machines.package_firewall.upstream.crates", &up.crates),
        ("machines.package_firewall.upstream.go", &up.go),
        ("machines.package_firewall.upstream.rubygems", &up.rubygems),
        ("machines.package_firewall.upstream.maven", &up.maven),
    ] {
        let host = url
            .strip_prefix("https://")
            .or_else(|| url.strip_prefix("http://"))
            .and_then(|r| r.split('/').next())
            .unwrap_or("");
        if host.is_empty() || !url.ends_with('/') || url.contains(char::is_whitespace) {
            err(
                path,
                format!(
                    "{url:?} must be an http(s) URL ending in /, e.g. https://registry.npmjs.org/"
                ),
            );
        }
    }
    for e in &cfg.machines.package_firewall.cooldown_exempt {
        if e.trim().is_empty() || e.contains(',') || e[..e.len().saturating_sub(1)].contains('*') {
            err(
                "machines.package_firewall.cooldown_exempt",
                format!("{e:?}: a package name, or a prefix ending in *"),
            );
        }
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

    if let Some(apns) = &cfg.push.apns {
        let apple_id = |s: &str| {
            s.len() == 10
                && s.bytes()
                    .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
        };
        if !apple_id(&apns.team_id) {
            err(
                "push.apns.team_id",
                "a team ID is ten letters and digits, like KNBPD99JQM".into(),
            );
        }
        if !apple_id(&apns.key_id) {
            err(
                "push.apns.key_id",
                "a key ID is ten letters and digits, as the key's page shows it".into(),
            );
        }
        let bundle = |s: &str| {
            s.split('.').count() >= 2
                && s.split('.').all(|p| {
                    !p.is_empty() && p.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
                })
        };
        if !bundle(&apns.bundle_id) {
            err(
                "push.apns.bundle_id",
                "a bundle ID is reverse-DNS, like com.example.anastro".into(),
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
        && !matches!(store.provider, StoreProvider::Local | StoreProvider::Garage)
        && (store.access_key_id.is_none() || store.secret_access_key.is_none())
    {
        err(
            "backup.store",
            "the backups store needs access_key_id and secret_access_key".into(),
        );
    }

    cloudflare(cfg, &mut err);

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

/// `[auth]` (§18.9): the longest API key.
fn auth(auth: &crate::Auth, err: &mut impl FnMut(&str, String)) {
    let max = duration("auth.api_key_max_ttl", &auth.api_key_max_ttl, &mut *err);
    if max.is_some_and(|d| d < Duration::from_secs(30)) {
        err("auth.api_key_max_ttl", "at least 30s".into());
    }
}

/// `[cloudflare]` (§11.5): a tunnel, its credentials and the hooks hostname
/// once enabled, and HTTPS relay hostnames of their own for the tunnel to
/// route, since relays are stateful and can't share a hostname (§11.3).
fn cloudflare(cfg: &Config, err: &mut impl FnMut(&str, String)) {
    let cf = &cfg.cloudflare;
    if !cf.enabled {
        return;
    }
    match cf.tunnel_id.as_deref() {
        None => err(
            "cloudflare.tunnel_id",
            "required when cloudflare.enabled".into(),
        ),
        Some(id) if !tunnel_uuid(id) => err(
            "cloudflare.tunnel_id",
            format!("{id:?} is not a tunnel UUID (cloudflared tunnel list prints it)"),
        ),
        _ => {}
    }
    if cf.credentials.is_none() {
        err(
            "cloudflare.credentials",
            "required when cloudflare.enabled: the tunnel's credentials JSON, as a secret".into(),
        );
    }
    let hooks = match cf.hooks_hostname.as_deref() {
        None => {
            err(
                "cloudflare.hooks_hostname",
                "required when cloudflare.enabled".into(),
            );
            None
        }
        Some(h) if !hostname(h) => {
            err(
                "cloudflare.hooks_hostname",
                format!("{h:?} must be a bare hostname, such as hooks.example.com"),
            );
            None
        }
        Some(h) => Some(h),
    };
    let mut seen: BTreeSet<String> = hooks.map(str::to_owned).into_iter().collect();
    let mut relays: Vec<(String, &String)> = cfg
        .iroh
        .control_plane_relays
        .iter()
        .map(|(n, u)| (format!("nodes/{n}.toml: node.iroh.relay_url"), u))
        .collect();
    if let Some(node) = &cfg.node
        && node.roles.contains(&Role::Controlplane)
        && let Some(url) = &node.iroh.relay_url
        && !cfg.iroh.control_plane_relays.values().any(|u| u == url)
    {
        relays.push(("node.iroh.relay_url".into(), url));
    }
    for (path, url) in relays {
        let host = url
            .strip_prefix("https://")
            .map(|rest| rest.trim_end_matches('/'));
        match host {
            Some(host) if hostname(host) => {
                if !seen.insert(host.to_owned()) {
                    err(
                        &path,
                        format!(
                            "{host:?} is already another relay's or the hooks hostname: each relay needs its own"
                        ),
                    );
                }
            }
            _ => err(
                &path,
                format!(
                    "{url:?} must be https://<its own hostname> with cloudflare.enabled: the tunnel routes it"
                ),
            ),
        }
    }
}

/// `8-4-4-4-12` lowercase hex, as `cloudflared` prints tunnel IDs.
fn tunnel_uuid(id: &str) -> bool {
    let groups: Vec<&str> = id.split('-').collect();
    groups.iter().map(|g| g.len()).eq([8, 4, 4, 4, 12])
        && groups.iter().all(|g| {
            g.bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        })
}

/// A DNS name: labels of letters, digits and dashes, at least two.
fn hostname(h: &str) -> bool {
    h.len() <= 253
        && h.split('.').count() >= 2
        && h.split('.').all(|l| {
            !l.is_empty()
                && l.len() <= 63
                && l.bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
                && !l.starts_with('-')
                && !l.ends_with('-')
        })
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
