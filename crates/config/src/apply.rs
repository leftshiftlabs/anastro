//! What changes between two configs, and how each change takes effect (§4.5).

use std::collections::BTreeMap;
use std::fmt;

use crate::Config;

pub use crate::release::validate_release_security;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Mode {
    /// Applied in place, no disruption.
    Live,
    /// Restarts a service, one node at a time.
    Restart,
    /// Takes effect only after a reboot.
    Reboot,
    /// Can't change on a running cluster.
    Immutable,
}

impl fmt::Display for Mode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Mode::Live => "live",
            Mode::Restart => "restart",
            Mode::Reboot => "reboot",
            Mode::Immutable => "immutable",
        })
    }
}

/// Longest matching prefix wins; anything unlisted needs a reboot, which
/// `every_config_key_has_a_mode` doesn't let happen unnoticed.
const MODES: &[(&str, Mode)] = &[
    ("cluster.id", Mode::Immutable),
    ("cluster.name", Mode::Immutable),
    ("cluster.control_plane", Mode::Immutable),
    ("cluster.operator_keys", Mode::Live),
    ("cluster.deploy_keys", Mode::Live),
    ("cluster.plan_keys", Mode::Live),
    ("cluster.ml_dsa_keys", Mode::Live),
    ("cluster.signatures", Mode::Live),
    ("api", Mode::Live),
    ("cloudflare", Mode::Live),
    ("iroh.relays", Mode::Live),
    ("iroh.control_plane_relays", Mode::Live),
    ("postgres.mode", Mode::Immutable),
    ("postgres.synchronous", Mode::Live),
    ("postgres.upgrade", Mode::Live),
    ("postgres.max_connections", Mode::Restart),
    ("postgres.memory", Mode::Restart),
    ("postgres.extensions", Mode::Restart),
    ("postgres.settings", Mode::Restart),
    ("storage", Mode::Live),
    // machined plans Garage and its gateway, and forwards to the storage
    // nodes, from the running config on every pass (§12.5).
    ("storage_nodes", Mode::Live),
    ("backup", Mode::Live),
    // Immutable once workspaces exist (§4.5); none can yet.
    ("filesystem", Mode::Live),
    ("pidurable", Mode::Live),
    ("threads", Mode::Live),
    ("machines", Mode::Live),
    ("inference", Mode::Live),
    ("ui", Mode::Live),
    ("auth", Mode::Live),
    ("integrations", Mode::Live),
    ("push", Mode::Live),
    ("secrets", Mode::Live),
    ("observability", Mode::Live),
    ("upgrade", Mode::Live),
    ("node.name", Mode::Immutable),
    ("node.install_disk", Mode::Immutable),
    ("node.worker", Mode::Live),
    // Read when machined starts, or the network is configured at boot.
    ("iroh.run_relay", Mode::Reboot),
    ("network.private", Mode::Reboot),
    ("network.wireguard", Mode::Reboot),
    ("node.boot", Mode::Reboot),
    ("node.iroh", Mode::Reboot),
    ("node.network", Mode::Reboot),
    // Live only when it adds or drops `storage` (roles_mode).
    ("node.roles", Mode::Reboot),
    ("git", Mode::Reboot),
    ("node.storage", Mode::Live),
];

/// A change to `node.roles`: live when it only adds or removes `storage`,
/// whose services machined starts and stops as it plans (§12.5).
fn roles_mode(old: Option<&String>, new: Option<&String>) -> Mode {
    let roles = |v: Option<&String>| -> Option<std::collections::BTreeSet<String>> {
        let v: toml::Value = toml::from_str(&format!("v = {}", v?)).ok()?;
        v.get("v")?
            .as_array()?
            .iter()
            .map(|r| r.as_str().map(str::to_owned))
            .collect()
    };
    match (roles(old), roles(new)) {
        (Some(a), Some(b)) if a.symmetric_difference(&b).all(|r| r == "storage") => Mode::Live,
        _ => mode("node.roles"),
    }
}

/// The MODES entry `path` falls under, if any.
fn listed(path: &str) -> Option<Mode> {
    MODES
        .iter()
        .filter(|(prefix, _)| {
            path == *prefix
                || path
                    .strip_prefix(prefix)
                    .is_some_and(|rest| rest.starts_with('.'))
        })
        .max_by_key(|(prefix, _)| prefix.len())
        .map(|(_, mode)| *mode)
}

pub fn mode(path: &str) -> Mode {
    listed(path).unwrap_or(Mode::Reboot)
}

/// What a deploy key may change (§4.4): fixed here, and changed only with a
/// release. Each entry is a field, or a table whose fields it covers. A new
/// config field is off the list until it's added on purpose:
/// `deploy_fields_are_reviewed` fails until every field under these sections
/// is in this list or in `DEPLOY_REFUSED`.
pub const DEPLOY_FIELDS: &[&str] = &[
    "upgrade.channel",
    "upgrade.auto",
    "upgrade.window",
    "upgrade.download.max_artifact_bytes",
    "upgrade.download.max_release_bytes",
    "upgrade.download.max_manifest_bytes",
    "upgrade.download.min_free_bytes",
    "upgrade.download.connect_timeout",
    "upgrade.download.first_byte_timeout",
    "upgrade.download.idle_timeout",
    "upgrade.download.total_timeout",
    "upgrade.download.max_redirects",
    "upgrade.download.max_concurrent",
    "upgrade.download.max_headers",
    "upgrade.download.max_header_bytes",
    "filesystem.gc",
    "filesystem.repack",
    "filesystem.leases",
    "backup.policy",
    "machines.drain",
];

/// Fields in the deploy sections a deploy key may not change: where releases
/// come from, and where telemetry goes (the OTLP endpoint receives the
/// `otlp_headers` credentials and everything the cluster reports).
pub const DEPLOY_REFUSED: &[&str] = &[
    "upgrade.image",
    "observability.otlp_endpoint",
    "observability.otlp_headers",
];

/// The sections `DEPLOY_FIELDS` and `DEPLOY_REFUSED` decide between.
pub const DEPLOY_SECTIONS: &[&str] = &[
    "upgrade",
    "filesystem.gc",
    "filesystem.repack",
    "filesystem.leases",
    "backup.policy",
    "machines.drain",
    "observability",
];

fn covered(list: &[&str], path: &str) -> bool {
    list.iter().any(|f| {
        path == *f
            || path
                .strip_prefix(f)
                .is_some_and(|rest| rest.starts_with('.'))
    })
}

/// Whether a config signed by a deploy key may change `path` (a `diff` path).
pub fn deploy_may_change(path: &str) -> bool {
    !covered(DEPLOY_REFUSED, path) && covered(DEPLOY_FIELDS, path)
}

/// The changes a deploy key may not make: empty when one could sign them.
pub fn deploy_refuses(changes: &[Change]) -> Vec<&str> {
    changes
        .iter()
        .map(|c| c.path.as_str())
        .filter(|p| !deploy_may_change(p))
        .collect()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Change {
    /// Dotted path, e.g. `postgres.max_connections`. Arrays change as a whole.
    pub path: String,
    pub mode: Mode,
    /// TOML values; `None` when unset.
    pub old: Option<String>,
    pub new: Option<String>,
}

/// Every field that differs, defaults included, in path order.
pub fn diff(old: &Config, new: &Config) -> Vec<Change> {
    let (old, new) = (flatten(old), flatten(new));
    let paths: std::collections::BTreeSet<&String> = old.keys().chain(new.keys()).collect();
    paths
        .into_iter()
        .filter(|p| old.get(*p) != new.get(*p))
        .map(|p| Change {
            path: p.clone(),
            mode: if p == "node.roles" {
                roles_mode(old.get(p), new.get(p))
            } else {
                mode(p)
            },
            old: old.get(p).cloned(),
            new: new.get(p).cloned(),
        })
        .collect()
}

fn flatten(cfg: &Config) -> BTreeMap<String, String> {
    fn walk(prefix: &str, table: &toml::Table, out: &mut BTreeMap<String, String>) {
        for (k, v) in table {
            let path = if prefix.is_empty() {
                k.clone()
            } else {
                format!("{prefix}.{k}")
            };
            match v {
                toml::Value::Table(t) => walk(&path, t, out),
                v => {
                    out.insert(path, v.to_string());
                }
            }
        }
    }
    let mut out = BTreeMap::new();
    if let Ok(toml::Value::Table(t)) = toml::Value::try_from(cfg) {
        walk("", &t, &mut out);
    }
    out
}

/// The bytes an operator key signs: a config for one node, issued at a time
/// (seconds since the epoch). Nodes refuse configs issued before the one they run.
/// With `endpoints` (node name -> endpoint ID), the config is pinned to the
/// node's key, and names the peers a sealed node may ask for its secrets (§8.4).
pub fn signed_message(
    issued_at: i64,
    endpoints: &BTreeMap<String, String>,
    config: &str,
) -> Vec<u8> {
    if endpoints.is_empty() {
        return format!("anastro-config/1\n{issued_at}\n{config}").into_bytes();
    }
    let lines: String = endpoints
        .iter()
        .map(|(n, id)| format!("{n}={id}\n"))
        .collect();
    format!("anastro-config/2\n{issued_at}\n{lines}\n{config}").into_bytes()
}

/// What an operator key signs for `/.well-known/anastro` (§11.5): the
/// document's JSON and when it was issued. Its own prefix, so no config or
/// release signature can pass for one.
pub fn wellknown_message(issued_at: i64, document: &str) -> Vec<u8> {
    format!("anastro-wellknown/1\n{issued_at}\n{document}").into_bytes()
}

/// What an operator key signs for a release (§9.3): its `SHA256SUMS`.
pub fn release_message(sums: &[u8]) -> Vec<u8> {
    [b"anastro-release/1\n".as_slice(), sums].concat()
}

pub const RELEASE_SECURITY_FILE: &str = "ANASTRO-SECURITY.json";

/// Security evidence emitted only by the external Secure Boot signer. The
/// operator signature covers this file through `SHA256SUMS`.
#[derive(Debug, serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub struct ReleaseSecurity {
    pub format: u8,
    pub version: String,
    pub secure_boot: bool,
    pub pcrs: Vec<u8>,
    pub epoch: u64,
    pub generation: u64,
    pub policy_refs: Vec<String>,
    pub uki: String,
    pub uki_sha256: String,
    pub architecture: String,
    pub secure_boot_certificate_sha256: String,
    pub pcr_public_key_sha256: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pinned_configs_sign_their_endpoints_too() {
        let none = BTreeMap::new();
        assert_eq!(signed_message(7, &none, "x"), b"anastro-config/1\n7\nx");
        let pins = BTreeMap::from([
            ("cp1".to_owned(), "aa".to_owned()),
            ("cp2".into(), "bb".into()),
        ]);
        assert_eq!(
            signed_message(7, &pins, "x"),
            b"anastro-config/2\n7\ncp1=aa\ncp2=bb\n\nx"
        );
    }

    fn cfg(extra: &str) -> Config {
        toml::from_str(&format!(
            "[cluster]\nname = \"t\"\nid = \"c_1\"\ncontrol_plane = [\"a\"]\n{extra}"
        ))
        .unwrap()
    }

    /// Every key the config schema has, dotted; a map's entries as `*`.
    fn schema_paths() -> Vec<String> {
        fn walk(
            v: &serde_json::Value,
            defs: &serde_json::Value,
            path: &str,
            out: &mut Vec<String>,
            depth: u32,
        ) {
            if depth > 12 {
                return;
            }
            if let Some(r) = v.get("$ref").and_then(|r| r.as_str()) {
                let name = r.rsplit('/').next().unwrap();
                return walk(&defs[name], defs, path, out, depth + 1);
            }
            for key in ["anyOf", "oneOf", "allOf"] {
                if let Some(options) = v.get(key).and_then(|o| o.as_array()) {
                    for o in options {
                        if o.get("type").and_then(|t| t.as_str()) != Some("null") {
                            walk(o, defs, path, out, depth + 1);
                        }
                    }
                    return;
                }
            }
            let mut nested = false;
            if let Some(props) = v.get("properties").and_then(|p| p.as_object()) {
                for (k, sub) in props {
                    let p = if path.is_empty() {
                        k.clone()
                    } else {
                        format!("{path}.{k}")
                    };
                    walk(sub, defs, &p, out, depth + 1);
                }
                nested = true;
            }
            if let Some(entries) = v.get("additionalProperties").filter(|a| a.is_object()) {
                walk(entries, defs, &format!("{path}.*"), out, depth + 1);
                nested = true;
            }
            if !nested && !path.is_empty() {
                out.push(path.to_owned());
            }
        }
        let schema = crate::json_schema();
        let mut out = Vec::new();
        walk(&schema, &schema["$defs"], "", &mut out, 0);
        out.sort();
        out.dedup();
        out
    }

    /// A key no MODES entry covers would need a reboot to apply without
    /// anyone having said so: a new key must be given its mode here.
    #[test]
    fn every_config_key_has_a_mode() {
        let paths = schema_paths();
        assert!(paths.len() > 50, "{paths:?}");
        let missing: Vec<_> = paths
            .iter()
            .filter(|p| listed(&p.replace(".*.", ".x.").replace(".*", ".x")).is_none())
            .collect();
        assert!(
            missing.is_empty(),
            "config keys without an apply mode (add them to MODES): {missing:#?}"
        );
    }

    /// Every field under the deploy sections has been decided, one way or
    /// the other: a new one fails here until someone says.
    #[test]
    fn deploy_fields_are_reviewed() {
        let undecided: Vec<_> = schema_paths()
            .into_iter()
            .map(|p| p.replace(".*", ""))
            .filter(|p| covered(DEPLOY_SECTIONS, p))
            .filter(|p| !deploy_may_change(p) && !covered(DEPLOY_REFUSED, p))
            .collect();
        assert!(
            undecided.is_empty(),
            "decide whether a deploy key may change these (DEPLOY_FIELDS or DEPLOY_REFUSED): {undecided:#?}"
        );
    }

    #[test]
    fn deploy_keys_change_only_the_allowlist() {
        for ok in [
            "upgrade.channel",
            "upgrade.download.max_redirects",
            "filesystem.gc.interval",
            "machines.drain.parallel",
            "backup.policy.keep_daily",
        ] {
            assert!(deploy_may_change(ok), "{ok}");
        }
        for refused in [
            "upgrade.image",
            "upgrade",
            "upgrade.new_field",
            "observability.otlp_endpoint",
            "observability.otlp_headers.authorization",
            "cluster.operator_keys",
            "cluster.deploy_keys",
            "cluster.plan_keys",
            "cluster.ml_dsa_keys",
            "cluster.signatures",
            "machines.image",
            "machines.nix.substituters",
            "machines.drainage",
            "filesystem.store",
            "node.roles",
            "secrets.recipients",
        ] {
            assert!(!deploy_may_change(refused), "{refused}");
        }
    }

    #[test]
    fn modes_follow_the_longest_prefix() {
        assert_eq!(mode("postgres.max_connections"), Mode::Restart);
        assert_eq!(mode("postgres.synchronous"), Mode::Live);
        assert_eq!(mode("postgres.mode"), Mode::Immutable);
        assert_eq!(mode("cloudflare.hooks_hostname"), Mode::Live);
        assert_eq!(mode("cluster.id"), Mode::Immutable);
        assert_eq!(mode("cluster.idx"), Mode::Reboot);
        assert_eq!(mode("node.network.interfaces"), Mode::Reboot);
        assert_eq!(mode("node.worker.max_cpu"), Mode::Live);
        assert_eq!(mode("node.storage.zone"), Mode::Live);
        assert_eq!(mode("storage_nodes.cp1.address"), Mode::Live);
    }

    #[test]
    fn taking_or_dropping_the_storage_role_is_live() {
        let s = |v: &str| Some(v.to_owned());
        assert_eq!(
            roles_mode(
                s(r#"["controlplane"]"#).as_ref(),
                s(r#"["controlplane", "storage"]"#).as_ref()
            ),
            Mode::Live
        );
        assert_eq!(
            roles_mode(
                s(r#"["worker", "storage"]"#).as_ref(),
                s(r#"["worker"]"#).as_ref()
            ),
            Mode::Live
        );
        assert_eq!(
            roles_mode(
                s(r#"["controlplane"]"#).as_ref(),
                s(r#"["controlplane", "worker"]"#).as_ref()
            ),
            Mode::Reboot
        );
    }

    #[test]
    fn diffs_against_defaults() {
        let a = cfg("");
        assert!(diff(&a, &cfg("[postgres]\nmax_connections = 200")).is_empty());
        let changes = diff(
            &a,
            &cfg("[postgres]\nmax_connections = 300\n[cloudflare]\nhooks_hostname = \"x\""),
        );
        let got: Vec<_> = changes
            .iter()
            .map(|c| (c.path.as_str(), c.mode, c.old.as_deref(), c.new.as_deref()))
            .collect();
        assert_eq!(
            got,
            [
                ("cloudflare.hooks_hostname", Mode::Live, None, Some("\"x\"")),
                (
                    "postgres.max_connections",
                    Mode::Restart,
                    Some("200"),
                    Some("300")
                ),
            ]
        );
    }

    #[test]
    fn unset_fields_show_as_none() {
        let changes = diff(
            &cfg(""),
            &cfg("[cloudflare]\nhooks_hostname = \"a.example\""),
        );
        assert_eq!(changes.len(), 1);
        assert_eq!(changes[0].old, None);
        assert_eq!(changes[0].new.as_deref(), Some("\"a.example\""));
    }
}
