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
    DWFS_LEASE_SIGNING_KEY, DWFS_ROOT_KEY, GARAGE_CREDENTIAL_GENERATION, GARAGE_GATEWAY_KEY,
    GARAGE_KEY_OVERLAP_SECS, GARAGE_PREVIOUS_GATEWAY_KEY, GARAGE_PREVIOUS_GATEWAY_UNTIL,
    GARAGE_STORAGE_ONLY, INFERENCE, INTEGRATIONS_KEK, ONEPASSWORD_KEK, POSTGRES_HA, RECOVERY_KEY,
    RECOVERY_ML_DSA_KEY, RECOVERY_PUBLIC_KEY, Repo, SECRETS_KEK, optional_secrets,
    required_secrets, valid_secret_path, wanted_secrets,
};
use anastro_iroh_transport::Method;
use anyhow::{Context as _, bail};

use crate::remote::Session;

pub const BUNDLE: &str = "secrets.age";

/// Secret values by path.
pub type Bundle = BTreeMap<String, String>;

/// An operator's age identity file: a post-quantum key (`AGE-SECRET-KEY-PQ-1…`,
/// hybrid ML-KEM-768 + X25519), a classical X25519 key (`AGE-SECRET-KEY-1…`),
/// or both, while a bundle encrypted to the classical one is still around.
pub struct Identity {
    keys: Vec<Box<dyn age::Identity>>,
    /// The post-quantum key's recipient.
    pq: Option<String>,
}

impl Identity {
    fn parse(path: &Path, text: &str) -> anyhow::Result<Self> {
        let mut id = Identity {
            keys: Vec::new(),
            pq: None,
        };
        let bad = |e: &dyn std::fmt::Display| anyhow::anyhow!("{}: {e}", path.display());
        for line in text.lines().map(str::trim) {
            if line.starts_with("AGE-SECRET-KEY-PQ-") {
                let key = age::pq::Identity::from_str(line).map_err(|e| bad(&e))?;
                id.pq.get_or_insert_with(|| key.to_public().to_string());
                id.keys.push(Box::new(key));
            } else if line.starts_with("AGE-SECRET-KEY-") {
                id.keys.push(Box::new(
                    age::x25519::Identity::from_str(line).map_err(|e| bad(&e))?,
                ));
            }
        }
        anyhow::ensure!(
            !id.keys.is_empty(),
            "{}: no AGE-SECRET-KEY line",
            path.display()
        );
        Ok(id)
    }

    fn decrypt(&self, ciphertext: &[u8]) -> Result<Vec<u8>, age::DecryptError> {
        let decryptor = age::Decryptor::new_buffered(age::armor::ArmoredReader::new(ciphertext))?;
        let mut reader = decryptor.decrypt(self.keys.iter().map(|k| k.as_ref()))?;
        let mut plain = Vec::new();
        reader.read_to_end(&mut plain)?;
        Ok(plain)
    }
}

/// An age identity: created by `cluster key age`, never by other commands.
pub fn identity(path: &Path) -> anyhow::Result<Identity> {
    let text = std::fs::read_to_string(path).with_context(|| {
        format!(
            "reading {}; create an identity with `anastroctl cluster key age` and list its recipient in [secrets] recipients",
            path.display()
        )
    })?;
    Identity::parse(path, &text)
}

/// Print the identity's post-quantum recipient, creating the identity if
/// needed. An identity with only a classical key gets a post-quantum one
/// beside it; the classical key stays, to read bundles encrypted to it.
pub fn identity_recipient(path: &Path) -> anyhow::Result<String> {
    let fresh = !path.exists();
    if !fresh && let Some(pq) = identity(path)?.pq {
        return Ok(pq);
    }
    if fresh && let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let id = age::pq::Identity::generate();
    let mut f = std::fs::OpenOptions::new()
        .append(true)
        .create_new(fresh)
        .mode(0o600)
        .open(path)?;
    if !fresh {
        eprintln!(
            "added a post-quantum key to {}; replace this identity's classical recipient in [secrets] recipients with the one below, then run `anastroctl cluster bundle rewrap`",
            path.display()
        );
    }
    writeln!(
        f,
        "# post-quantum (ML-KEM-768 + X25519) public key: {}",
        id.to_public()
    )?;
    writeln!(f, "{}", id.to_string().expose_secret())?;
    Ok(id.to_public().to_string())
}

fn bundle_path(repo: &Repo) -> PathBuf {
    repo.root.join(BUNDLE)
}

/// The bundle's contents; empty when there is no bundle yet.
pub fn load(repo: &Repo, id: &Identity) -> anyhow::Result<Bundle> {
    load_file(&bundle_path(repo), id)
}

/// A bundle at `path`; empty when there is none.
pub fn load_file(path: &Path, id: &Identity) -> anyhow::Result<Bundle> {
    let ciphertext = match std::fs::read(path) {
        Ok(c) => c,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Bundle::new()),
        Err(e) => return Err(e).context(format!("reading {}", path.display())),
    };
    let plain = id.decrypt(&ciphertext).map_err(|e| {
        anyhow::anyhow!(
            "decrypting {}: {e} (is this identity one of [secrets] recipients?)",
            path.display()
        )
    })?;
    serde_json::from_slice(&plain).with_context(|| format!("parsing {}", path.display()))
}

/// The recipients to encrypt to: all post-quantum, or all classical, as age
/// can't mix the two in one file.
fn recipients(list: &[String]) -> anyhow::Result<Vec<Box<dyn age::Recipient>>> {
    if list.is_empty() {
        bail!(
            "anastro.toml lists no [secrets] recipients; add yours (`anastroctl cluster key age`)"
        );
    }
    let classical: Vec<&String> = list.iter().filter(|r| !r.starts_with("age1pq1")).collect();
    if !classical.is_empty() && classical.len() < list.len() {
        bail!(
            "[secrets] recipients mixes post-quantum and classical recipients, which age can't encrypt to together; replace each classical one ({}) with its identity's post-quantum recipient (`anastroctl cluster key age`)",
            classical
                .iter()
                .map(|r| format!("{}…", &r[..r.len().min(16)]))
                .collect::<Vec<_>>()
                .join(", ")
        );
    }
    let bad =
        |r: &str, e: &dyn std::fmt::Display| anyhow::anyhow!("[secrets] recipients: {r:?}: {e}");
    list.iter()
        .map(|r| -> anyhow::Result<Box<dyn age::Recipient>> {
            Ok(if r.starts_with("age1pq1") {
                Box::new(age::pq::Recipient::from_str(r).map_err(|e| bad(r, &e))?)
            } else {
                // Kept for existing bundles; `save` warns about them.
                #[allow(deprecated)]
                Box::new(age::x25519::Recipient::from_str(r).map_err(|e| bad(r, &e))?)
            })
        })
        .collect()
}

/// Encrypt the bundle to the repo's `[secrets] recipients`.
pub fn save(repo: &Repo, bundle: &Bundle) -> anyhow::Result<()> {
    let list = repo.cluster_config()?.secrets.recipients;
    let out = encrypt(&list, bundle)?;
    if !list[0].starts_with("age1pq1") {
        eprintln!(
            "warning: {BUNDLE} is encrypted to classical X25519 recipients only, which a future quantum computer could decrypt from the git history; give each operator a post-quantum recipient (`anastroctl cluster key age`), list those instead, and rotate the cluster's keys (§8.2)"
        );
    }
    let path = bundle_path(repo);
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, out)?;
    std::fs::rename(&tmp, &path)?;
    Ok(())
}

fn encrypt(list: &[String], bundle: &Bundle) -> anyhow::Result<Vec<u8>> {
    let recipients = recipients(list)?;
    let encryptor = age::Encryptor::with_recipients(recipients.iter().map(|r| r.as_ref()))?;
    let mut out = Vec::new();
    let mut writer = encryptor.wrap_output(age::armor::ArmoredWriter::wrap_output(
        &mut out,
        age::armor::Format::AsciiArmor,
    )?)?;
    writer.write_all(&serde_json::to_vec_pretty(bundle)?)?;
    writer.finish()?.finish()?;
    Ok(out)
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
        (GARAGE_GATEWAY_KEY, hex(32)?),
        ("garage_access_key_id", format!("GK{}", hex(12)?)),
        ("garage_secret_access_key", hex(32)?),
        ("garage_rpc_secret", hex(32)?),
        ("garage_admin_token", hex(32)?),
        (GARAGE_CREDENTIAL_GENERATION, "0".to_owned()),
    ] {
        let path = format!("storage/{store}/{name}");
        if !bundle.contains_key(&path) {
            bundle.insert(path.clone(), value);
            added.push(path);
        }
    }
    Ok(added)
}

/// Replace every credential a storage node has for Garage and advance the
/// generation which fences stale S3 identities. The caller saves the bundle;
/// nodes receive it through the ordinary unseal path.
pub fn rotate_garage(repo: &Repo, bundle: &mut Bundle) -> anyhow::Result<Vec<String>> {
    let cfg = repo.cluster_config()?;
    let store = anastro_config::garage_store(&cfg).context("the cluster has no garage store")?;
    let path = |name: &str| format!("storage/{store}/{name}");
    let old = bundle
        .get(&path(GARAGE_CREDENTIAL_GENERATION))
        .map_or(Ok(0), |v| {
            v.parse::<u64>().context("garage credential generation")
        })?;
    let now = u64::try_from(time::OffsetDateTime::now_utc().unix_timestamp()).unwrap_or(0);
    let generation = old
        .checked_add(1)
        .context("garage credential generation overflow")?
        .max(now);
    let previous = bundle
        .get(&path(GARAGE_GATEWAY_KEY))
        .cloned()
        .context("the bundle has no Garage gateway key; initialize it first")?;
    let previous_until = now
        .checked_add(GARAGE_KEY_OVERLAP_SECS)
        .context("Garage gateway overlap overflow")?;
    let hex = |n: usize| -> anyhow::Result<String> {
        let mut bytes = vec![0u8; n];
        getrandom::fill(&mut bytes).map_err(|e| anyhow::anyhow!("random: {e}"))?;
        Ok(data_encoding::HEXLOWER.encode(&bytes))
    };
    let values = [
        (GARAGE_GATEWAY_KEY, hex(32)?),
        (GARAGE_PREVIOUS_GATEWAY_KEY, previous),
        (GARAGE_PREVIOUS_GATEWAY_UNTIL, previous_until.to_string()),
        (GARAGE_STORAGE_ONLY[0], format!("GK{}", hex(12)?)),
        (GARAGE_STORAGE_ONLY[1], hex(32)?),
        (GARAGE_STORAGE_ONLY[2], hex(32)?),
        (GARAGE_STORAGE_ONLY[3], hex(32)?),
        (GARAGE_CREDENTIAL_GENERATION, generation.to_string()),
    ];
    let mut changed = Vec::new();
    for (name, value) in values {
        let path = path(name);
        bundle.insert(path.clone(), value);
        changed.push(path);
    }
    Ok(changed)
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
    let recovery: Vec<(String, String)> = match bundle.get(RECOVERY_KEY) {
        Some(seed) if wanted.contains(RECOVERY_PUBLIC_KEY) => {
            let key = recovery_key(seed)?;
            let mut derived = vec![(
                RECOVERY_PUBLIC_KEY.to_owned(),
                data_encoding::HEXLOWER.encode(key.public().as_bytes()),
            )];
            if wanted.contains(RECOVERY_ML_DSA_KEY) {
                derived.push((
                    RECOVERY_ML_DSA_KEY.to_owned(),
                    crate::config::ml_dsa_fingerprint(&key),
                ));
            }
            derived
        }
        _ => Vec::new(),
    };
    let optional = optional_secrets(&cfg);
    let values: BTreeMap<String, String> = required
        .into_iter()
        .chain(wanted.into_iter().filter(|p| bundle.contains_key(p)))
        .chain(optional.into_iter().filter(|p| bundle.contains_key(p)))
        .map(|p| {
            let v = bundle[&p].clone();
            (p, v)
        })
        .chain(recovery)
        .collect();
    let mut remove = Vec::new();
    if let Some(store) = anastro_config::garage_store(&repo.cluster_config()?) {
        for name in [GARAGE_GATEWAY_KEY]
            .into_iter()
            .chain(GARAGE_STORAGE_ONLY)
            .chain([
                GARAGE_CREDENTIAL_GENERATION,
                GARAGE_PREVIOUS_GATEWAY_KEY,
                GARAGE_PREVIOUS_GATEWAY_UNTIL,
            ])
        {
            let path = format!("storage/{store}/{name}");
            if !values.contains_key(&path) {
                remove.push(path);
            }
        }
    }
    Ok(SecretValues { values, remove })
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

    fn bundle() -> Bundle {
        Bundle::from([("secrets/kek".to_owned(), "k".to_owned())])
    }

    #[test]
    fn new_identities_are_post_quantum() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("age.key");
        let recipient = identity_recipient(&path).unwrap();
        assert!(recipient.starts_with("age1pq1"), "{recipient}");
        assert_eq!(identity_recipient(&path).unwrap(), recipient, "kept");

        let file = dir.path().join(BUNDLE);
        std::fs::write(
            &file,
            encrypt(std::slice::from_ref(&recipient), &bundle()).unwrap(),
        )
        .unwrap();
        let text = std::fs::read_to_string(&file).unwrap();
        let header = age::armor::ArmoredReader::new(text.as_bytes());
        let decryptor = age::Decryptor::new_buffered(header).unwrap();
        assert_eq!(
            decryptor.has_recipient_stanza_tag("mlkem768x25519"),
            Some(true)
        );
        assert_eq!(
            load_file(&file, &identity(&path).unwrap()).unwrap(),
            bundle()
        );
    }

    #[test]
    fn a_classical_identity_gains_a_post_quantum_key_and_reads_old_bundles() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("age.key");
        #[allow(deprecated)]
        let classical = age::x25519::Identity::generate();
        std::fs::write(
            &path,
            format!("{}\n", classical.to_string().expose_secret()),
        )
        .unwrap();
        let file = dir.path().join(BUNDLE);
        let old = classical.to_public().to_string();
        std::fs::write(
            &file,
            encrypt(std::slice::from_ref(&old), &bundle()).unwrap(),
        )
        .unwrap();

        let pq = identity_recipient(&path).unwrap();
        assert!(pq.starts_with("age1pq1"), "{pq}");
        let id = identity(&path).unwrap();
        assert_eq!(load_file(&file, &id).unwrap(), bundle(), "the old bundle");
        std::fs::write(
            &file,
            encrypt(std::slice::from_ref(&pq), &bundle()).unwrap(),
        )
        .unwrap();
        assert_eq!(load_file(&file, &id).unwrap(), bundle(), "rewrapped");

        let mixed = recipients(&[pq, old]).err().unwrap().to_string();
        assert!(
            mixed.contains("mixes post-quantum and classical"),
            "{mixed}"
        );
    }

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

    #[test]
    fn demoted_node_is_told_to_forget_every_garage_secret() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("nodes")).unwrap();
        std::fs::write(
            dir.path().join("anastro.toml"),
            "[cluster]\nname='t'\nid='c_1'\ncontrol_plane=['cp']\n\
             [storage.w]\nprovider='garage'\nreplication=1\n\
             [filesystem]\nenabled=true\nstore='w'\n",
        )
        .unwrap();
        std::fs::write(
            dir.path().join("nodes/s.toml"),
            "[node]\nname='s'\nroles=['storage']\ninstall_disk='/dev/vda'\n",
        )
        .unwrap();
        std::fs::write(
            dir.path().join("nodes/w.toml"),
            "[node]\nname='w'\nroles=['worker']\ninstall_disk='/dev/vda'\n",
        )
        .unwrap();
        let repo = Repo::load(dir.path()).unwrap();
        let mut bundle = Bundle::new();
        init(&mut bundle).unwrap();
        init_garage(&repo, &mut bundle).unwrap();
        rotate_garage(&repo, &mut bundle).unwrap();
        let storage = values(&repo, &bundle, "s").unwrap();
        assert!(storage.remove.is_empty());
        assert!(
            storage
                .values
                .contains_key("storage/w/garage_credential_generation")
        );
        let demoted = values(&repo, &bundle, "w").unwrap();
        assert!(
            demoted
                .values
                .keys()
                .all(|path| !path.starts_with("storage/w/garage_"))
        );
        assert_eq!(demoted.remove.len(), 8);
        assert!(
            demoted
                .remove
                .contains(&"storage/w/garage_admin_token".into())
        );
    }
}
