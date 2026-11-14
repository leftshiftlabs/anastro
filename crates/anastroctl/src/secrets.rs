//! The operator's secrets bundle (§8.2): `secrets.age` in the config repo,
//! encrypted with age to `[secrets] recipients`, and `unseal`, which sends each
//! node the secrets its config needs.

use std::collections::BTreeMap;
use std::io::{IsTerminal, Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::str::FromStr;

use age::secrecy::ExposeSecret;
use anastro_api_types::{SecretValues, SecretsStatus};
use anastro_config::{
    DWFS_LEASE_SIGNING_KEY, DWFS_ROOT_KEY, INFERENCE, INTEGRATIONS_KEK, ONEPASSWORD_KEK,
    POSTGRES_HA, RECOVERY_KEY, RECOVERY_PUBLIC_KEY, Repo, SECRETS_KEK, required_secrets,
    valid_secret_path, wanted_secrets,
};
use anastro_iroh_transport::Method;
use anyhow::{Context as _, bail};

use crate::remote::Session;

pub const BUNDLE: &str = "secrets.age";

/// Secret values by path.
pub type Bundle = BTreeMap<String, String>;

/// An age identity: created by `secret identity`, never by other commands.
pub fn identity(path: &Path) -> anyhow::Result<age::x25519::Identity> {
    let text = std::fs::read_to_string(path).with_context(|| {
        format!(
            "reading {}; create an identity with `anastroctl cluster key age` and list its recipient in [secrets] recipients",
            path.display()
        )
    })?;
    let line = text
        .lines()
        .map(str::trim)
        .find(|l| l.starts_with("AGE-SECRET-KEY-"))
        .with_context(|| format!("{}: no AGE-SECRET-KEY line", path.display()))?;
    age::x25519::Identity::from_str(line).map_err(|e| anyhow::anyhow!("{}: {e}", path.display()))
}

/// Print the identity's recipient, creating the identity if needed.
pub fn identity_recipient(path: &Path) -> anyhow::Result<String> {
    if !path.exists() {
        let id = age::x25519::Identity::generate();
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(path)?;
        writeln!(f, "# public key: {}", id.to_public())?;
        writeln!(f, "{}", id.to_string().expose_secret())?;
    }
    Ok(identity(path)?.to_public().to_string())
}

fn bundle_path(repo: &Repo) -> PathBuf {
    repo.root.join(BUNDLE)
}

/// The bundle's contents; empty when there is no bundle yet.
pub fn load(repo: &Repo, id: &age::x25519::Identity) -> anyhow::Result<Bundle> {
    load_file(&bundle_path(repo), id)
}

/// A bundle at `path`; empty when there is none.
pub fn load_file(path: &Path, id: &age::x25519::Identity) -> anyhow::Result<Bundle> {
    let ciphertext = match std::fs::read(path) {
        Ok(c) => c,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Bundle::new()),
        Err(e) => return Err(e).context(format!("reading {}", path.display())),
    };
    let plain = age::decrypt(id, &ciphertext).map_err(|e| {
        anyhow::anyhow!(
            "decrypting {}: {e} (is this identity one of [secrets] recipients?)",
            path.display()
        )
    })?;
    serde_json::from_slice(&plain).with_context(|| format!("parsing {}", path.display()))
}

/// Encrypt the bundle to the repo's `[secrets] recipients`.
pub fn save(repo: &Repo, bundle: &Bundle) -> anyhow::Result<()> {
    let recipients: Vec<age::x25519::Recipient> = repo
        .cluster_config()?
        .secrets
        .recipients
        .iter()
        .map(|r| {
            age::x25519::Recipient::from_str(r)
                .map_err(|e| anyhow::anyhow!("[secrets] recipients: {r:?}: {e}"))
        })
        .collect::<anyhow::Result<_>>()?;
    if recipients.is_empty() {
        bail!(
            "anastro.toml lists no [secrets] recipients; add yours (`anastroctl cluster key age`)"
        );
    }
    let encryptor =
        age::Encryptor::with_recipients(recipients.iter().map(|r| r as &dyn age::Recipient))?;
    let mut out = Vec::new();
    let mut writer = encryptor.wrap_output(age::armor::ArmoredWriter::wrap_output(
        &mut out,
        age::armor::Format::AsciiArmor,
    )?)?;
    writer.write_all(&serde_json::to_vec_pretty(bundle)?)?;
    writer.finish()?.finish()?;
    let path = bundle_path(repo);
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, out)?;
    std::fs::rename(&tmp, &path)?;
    Ok(())
}

/// The value from stdin, or a prompt without echo.
pub fn read_value(path: &str) -> anyhow::Result<String> {
    let value = if std::io::stdin().is_terminal() {
        rpassword::prompt_password(format!("{path}: "))?
    } else {
        let mut s = String::new();
        std::io::stdin().read_to_string(&mut s)?;
        s.trim_end_matches(['\r', '\n']).to_owned()
    };
    if value.is_empty() {
        bail!("{path}: empty value");
    }
    Ok(value)
}

pub fn check_path(path: &str) -> anyhow::Result<()> {
    if !valid_secret_path(path) {
        bail!("invalid secret path {path:?}: lowercase letters, digits, _ and -, separated by /");
    }
    Ok(())
}

/// Generate the cluster's own Postgres passwords, the DWFS keys (§13.10,
/// §13.13), the inference keys (32 bytes, §17), the integration keys
/// (§19), the recovery key (§18.3) and the cluster KEK (§8.2) that the
/// bundle lacks. The KEK, like the DWFS root key, is kept here alone: lose
/// the bundle and every secret in the cluster store is lost. The
/// DWFS root key is bootstrap-class: without it every workspace is lost, so
/// keep the bundle.
pub fn init(bundle: &mut Bundle) -> anyhow::Result<Vec<&'static str>> {
    let mut added = Vec::new();
    let sizes = POSTGRES_HA
        .iter()
        .map(|p| (*p, 24))
        .chain(INFERENCE.iter().map(|p| (*p, 32)))
        .chain([INTEGRATIONS_KEK, ONEPASSWORD_KEK].map(|p| (p, 32)));
    for (path, size) in sizes {
        if bundle.contains_key(path) {
            continue;
        }
        let mut bytes = vec![0u8; size];
        getrandom::fill(&mut bytes).map_err(|e| anyhow::anyhow!("random: {e}"))?;
        bundle.insert(path.into(), data_encoding::BASE64URL_NOPAD.encode(&bytes));
        added.push(path);
    }
    for path in [
        DWFS_ROOT_KEY,
        DWFS_LEASE_SIGNING_KEY,
        RECOVERY_KEY,
        SECRETS_KEK,
    ] {
        if bundle.contains_key(path) {
            continue;
        }
        let mut bytes = [0u8; 32];
        getrandom::fill(&mut bytes).map_err(|e| anyhow::anyhow!("random: {e}"))?;
        bundle.insert(path.into(), data_encoding::HEXLOWER.encode(&bytes));
        added.push(path);
    }
    Ok(added)
}

/// A `garage` workspaces store's secrets the bundle lacks (§12.5): the
/// gateway key, and Garage's key (its `GK…` ID and secret), RPC secret and
/// admin token.
pub fn init_garage(repo: &Repo, bundle: &mut Bundle) -> anyhow::Result<Vec<String>> {
    let cfg = repo.cluster_config()?;
    let Some(store) = anastro_config::garage_store(&cfg) else {
        return Ok(Vec::new());
    };
    let hex = |n: usize| -> anyhow::Result<String> {
        let mut bytes = vec![0u8; n];
        getrandom::fill(&mut bytes).map_err(|e| anyhow::anyhow!("random: {e}"))?;
        Ok(data_encoding::HEXLOWER.encode(&bytes))
    };
    let mut added = Vec::new();
    for (name, value) in [
        (anastro_config::GARAGE_GATEWAY_KEY, hex(32)?),
        ("garage_access_key_id", format!("GK{}", hex(12)?)),
        ("garage_secret_access_key", hex(32)?),
        ("garage_rpc_secret", hex(32)?),
        ("garage_admin_token", hex(32)?),
    ] {
        let path = format!("storage/{store}/{name}");
        if !bundle.contains_key(&path) {
            bundle.insert(path.clone(), value);
            added.push(path);
        }
    }
    Ok(added)
}

/// The bundle's `auth/recovery_key` (§18.3).
pub fn recovery_key(seed: &str) -> anyhow::Result<anastro_iroh_transport::SecretKey> {
    let bytes: [u8; 32] = data_encoding::HEXLOWER_PERMISSIVE
        .decode(seed.trim().as_bytes())
        .ok()
        .and_then(|b| b.try_into().ok())
        .with_context(|| format!("{RECOVERY_KEY} isn't 32 bytes of hex"))?;
    Ok(anastro_iroh_transport::SecretKey::from_bytes(&bytes))
}

/// The secrets `node`'s config (from the repo) needs, from the bundle.
pub fn values(repo: &Repo, bundle: &Bundle, node: &str) -> anyhow::Result<SecretValues> {
    let cfg = repo.node_config(node)?;
    let mut resolved = bundle.clone();
    if anastro_config::postgres_ha(&cfg) {
        for (target, source) in [
            ("etcd/peer_certificate", "certificate"),
            ("etcd/peer_key", "key"),
        ] {
            if let Some(value) = bundle.get(&format!("etcd/nodes/{node}/{source}")) {
                resolved.insert(target.into(), value.clone());
            }
        }
    }
    let bundle = &resolved;
    let required = required_secrets(&cfg);
    let missing: Vec<&str> = required
        .iter()
        .filter(|p| !bundle.contains_key(*p))
        .map(String::as_str)
        .collect();
    if !missing.is_empty() {
        bail!(
            "{node}: {BUNDLE} has no {} (set with `anastroctl cluster bundle set`{})",
            missing.join(", "),
            if missing.iter().any(|m| POSTGRES_HA.contains(m)
                || INFERENCE.contains(m)
                || *m == DWFS_LEASE_SIGNING_KEY)
            {
                ", or `anastroctl cluster bundle init` for postgres/*, inference/kek, tokens/signing_key and dwfs/lease_signing_key"
            } else {
                ""
            }
        );
    }
    let wanted = wanted_secrets(&repo.node_config(node)?);
    let recovery = match bundle.get(RECOVERY_KEY) {
        Some(seed) if wanted.contains(RECOVERY_PUBLIC_KEY) => Some((
            RECOVERY_PUBLIC_KEY.to_owned(),
            data_encoding::HEXLOWER.encode(recovery_key(seed)?.public().as_bytes()),
        )),
        _ => None,
    };
    let values = required
        .into_iter()
        .chain(wanted.into_iter().filter(|p| bundle.contains_key(p)))
        .map(|p| {
            let v = bundle[&p].clone();
            (p, v)
        })
        .chain(recovery)
        .collect();
    Ok(SecretValues {
        values,
        remove: Vec::new(),
    })
}

/// Send each node the secrets its config (from the repo) needs.
pub async fn unseal(
    session: &Session,
    repo: &Repo,
    bundle: &Bundle,
    names: &[String],
) -> anyhow::Result<()> {
    unseal_with_recovery(session, repo, bundle, names, false).await
}

pub async fn unseal_with_recovery(
    session: &Session,
    repo: &Repo,
    bundle: &Bundle,
    names: &[String],
    recover_etcd: bool,
) -> anyhow::Result<()> {
    let nodes = session.nodes(names)?;
    let sends = nodes
        .iter()
        .map(|node| values(repo, bundle, &node.name))
        .collect::<anyhow::Result<Vec<_>>>()?;
    for (node, body) in nodes.iter().zip(sends) {
        let count = body.values.len();
        let status: SecretsStatus = session
            .call_node(
                Some(&node.name),
                Method::PUT,
                if recover_etcd {
                    "/v1/secrets?recover_etcd=true"
                } else {
                    "/v1/secrets"
                },
                Some(&serde_json::to_value(&body)?),
            )
            .await?;
        if status.sealed {
            println!(
                "{}: sent {count} secrets; still sealed, missing {}",
                node.name,
                status.missing.join(", ")
            );
        } else {
            println!("{}: sent {count} secrets; unsealed", node.name);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn init_makes_a_recovery_key_that_signs() {
        let mut bundle = Bundle::new();
        let added = init(&mut bundle).unwrap();
        assert!(added.contains(&RECOVERY_KEY) && added.contains(&SECRETS_KEK));
        assert_eq!(bundle[SECRETS_KEK].len(), 64, "32 bytes, hex");
        let key = recovery_key(&bundle[RECOVERY_KEY]).unwrap();
        let sig = key.sign(b"m");
        assert!(key.public().verify(b"m", &sig).is_ok());
        assert!(init(&mut bundle).unwrap().is_empty(), "kept");
        assert!(recovery_key("abcd").is_err());
    }
}
