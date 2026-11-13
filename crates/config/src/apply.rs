//! What changes between two configs, and how each change takes effect (§4.5).

use std::collections::BTreeMap;
use std::fmt;

use crate::Config;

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

/// Longest matching prefix wins; anything unlisted needs a reboot.
const MODES: &[(&str, Mode)] = &[
    ("cluster.id", Mode::Immutable),
    ("cluster.name", Mode::Immutable),
    ("cluster.control_plane", Mode::Immutable),
    ("cluster.operator_keys", Mode::Live),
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
    ("secrets", Mode::Live),
    ("observability", Mode::Live),
    ("upgrade", Mode::Live),
    ("node.name", Mode::Immutable),
    ("node.install_disk", Mode::Immutable),
    ("node.worker", Mode::Live),
];

pub fn mode(path: &str) -> Mode {
    MODES
        .iter()
        .filter(|(prefix, _)| {
            path == *prefix
                || path
                    .strip_prefix(prefix)
                    .is_some_and(|rest| rest.starts_with('.'))
        })
        .max_by_key(|(prefix, _)| prefix.len())
        .map_or(Mode::Reboot, |(_, mode)| *mode)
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
            mode: mode(p),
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

/// What an operator key signs for a release (§9.3): its `SHA256SUMS`.
pub fn release_message(sums: &[u8]) -> Vec<u8> {
    [b"anastro-release/1\n".as_slice(), sums].concat()
}

pub const RELEASE_SECURITY_FILE: &str = "ANASTRO-SECURITY.json";

/// Security evidence emitted only by the external Secure Boot signer. The
/// operator signature covers this file through `SHA256SUMS`.
#[derive(Debug, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReleaseSecurity {
    pub format: u8,
    pub version: String,
    pub secure_boot: bool,
    pub pcrs: Vec<u8>,
    pub epoch: u64,
    pub policy_refs: Vec<String>,
    pub uki: String,
    pub uki_sha256: String,
}

/// Refuse an unsigned signing input, a development release, or incomplete PCR
/// policy metadata before an operator or node accepts a release.
pub fn validate_release_security(
    sums: &[u8],
    security: &[u8],
    requested_version: Option<&str>,
) -> Result<ReleaseSecurity, String> {
    let sums_text = String::from_utf8_lossy(sums);
    let entries: BTreeMap<&str, &str> = sums_text
        .lines()
        .filter_map(|line| {
            let (hash, file) = line.split_once(char::is_whitespace)?;
            Some((file.trim_start().trim_start_matches('*'), hash))
        })
        .collect();
    for marker in ["UNSIGNED-SIGNING-INPUT", "DEVELOPMENT-ONLY-UNSIGNED"] {
        if entries.contains_key(marker) {
            return Err(format!("release contains refusal marker {marker}"));
        }
    }
    if !entries.contains_key(RELEASE_SECURITY_FILE) {
        return Err(format!("{RELEASE_SECURITY_FILE} is not in SHA256SUMS"));
    }
    let security: ReleaseSecurity = serde_json::from_slice(security)
        .map_err(|error| format!("{RELEASE_SECURITY_FILE}: {error}"))?;
    if security.format != 1 || !security.secure_boot {
        return Err("release does not require Secure Boot".into());
    }
    if security.epoch == 0 {
        return Err("release PCR policy epoch must be positive".into());
    }
    if security.pcrs != [7, 11] {
        return Err("release must bind /var to PCR 7 and signed PCR 11".into());
    }
    let expected_refs: Vec<_> = (1..=security.epoch)
        .map(|epoch| format!("anastro-epoch-{epoch}"))
        .collect();
    if security.policy_refs != expected_refs {
        return Err("release has missing or malformed PCR policy epoch references".into());
    }
    if requested_version.is_some_and(|version| version != security.version) {
        return Err("release security version does not match the requested version".into());
    }
    let expected_uki = format!("anastro_{}.efi", security.version);
    if security.uki != expected_uki {
        return Err("release security metadata names the wrong UKI".into());
    }
    let Some(hash) = entries.get(security.uki.as_str()) else {
        return Err("release UKI is not in SHA256SUMS".into());
    };
    if security.uki_sha256 != *hash
        || security.uki_sha256.len() != 64
        || !security
            .uki_sha256
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit())
    {
        return Err("release security metadata does not bind the signed UKI hash".into());
    }
    Ok(security)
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

    #[test]
    fn release_security_requires_secure_boot_and_complete_epoch_policy() {
        let uki_hash = "a".repeat(64);
        let security = format!(
            r#"{{"format":1,"version":"2","secure_boot":true,"pcrs":[7,11],"epoch":2,"policy_refs":["anastro-epoch-1","anastro-epoch-2"],"uki":"anastro_2.efi","uki_sha256":"{uki_hash}"}}"#
        );
        let sums = format!(
            "{uki_hash}  anastro_2.efi\n{}  {RELEASE_SECURITY_FILE}\n",
            "b".repeat(64)
        );
        assert!(validate_release_security(sums.as_bytes(), security.as_bytes(), Some("2")).is_ok());

        for bad in [
            security.replace("true", "false"),
            security.replace("[7,11]", "[7]"),
            security.replace(",\"anastro-epoch-2\"", ""),
        ] {
            assert!(validate_release_security(sums.as_bytes(), bad.as_bytes(), Some("2")).is_err());
        }
        let development = format!("{sums}{}  DEVELOPMENT-ONLY-UNSIGNED\n", "c".repeat(64));
        assert!(
            validate_release_security(development.as_bytes(), security.as_bytes(), Some("2"))
                .unwrap_err()
                .contains("refusal marker")
        );
    }

    fn cfg(extra: &str) -> Config {
        toml::from_str(&format!(
            "[cluster]\nname = \"t\"\nid = \"c_1\"\ncontrol_plane = [\"a\"]\n{extra}"
        ))
        .unwrap()
    }

    #[test]
    fn modes_follow_the_longest_prefix() {
        assert_eq!(mode("postgres.max_connections"), Mode::Restart);
        assert_eq!(mode("postgres.synchronous"), Mode::Live);
        assert_eq!(mode("postgres.mode"), Mode::Immutable);
        assert_eq!(mode("cloudflare.routes"), Mode::Live);
        assert_eq!(mode("cluster.id"), Mode::Immutable);
        assert_eq!(mode("cluster.idx"), Mode::Reboot);
        assert_eq!(mode("node.network.interfaces"), Mode::Reboot);
        assert_eq!(mode("node.worker.max_cpu"), Mode::Live);
    }

    #[test]
    fn diffs_against_defaults() {
        let a = cfg("");
        assert!(diff(&a, &cfg("[postgres]\nmax_connections = 200")).is_empty());
        let changes = diff(
            &a,
            &cfg(
                "[postgres]\nmax_connections = 300\n[cloudflare]\nroutes = [{ hostname = \"x\", service = \"api\" }]",
            ),
        );
        let got: Vec<_> = changes
            .iter()
            .map(|c| (c.path.as_str(), c.mode, c.old.as_deref(), c.new.as_deref()))
            .collect();
        assert_eq!(
            got,
            [
                (
                    "cloudflare.routes",
                    Mode::Live,
                    Some("[]"),
                    Some("[{ hostname = \"x\", service = \"api\" }]")
                ),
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
        let changes = diff(&cfg(""), &cfg("[api]\npublic_hostname = \"a.example\""));
        assert_eq!(changes.len(), 1);
        assert_eq!(changes[0].old, None);
        assert_eq!(changes[0].new.as_deref(), Some("\"a.example\""));
    }
}
