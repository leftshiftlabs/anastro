//! Operator-held cluster CA and per-node etcd peer identities. Only leaf keys
//! and public trust reach nodes, through the ordinary sealed-secret bootstrap.
use crate::secrets::Bundle;
use anastro_config::Repo;
use anyhow::{Context, bail};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::process::Command;

const CA: &str = "etcd/ca_certificate";
const KEY: &str = "etcd/ca_key";
const NEXT_CA: &str = "etcd/next_ca_certificate";
const NEXT_KEY: &str = "etcd/next_ca_key";
const ROTATION: &str = "etcd/ca_rotation";
pub const TRUST: &str = "etcd/trusted_ca";

struct Scratch(PathBuf);
impl Scratch {
    fn new() -> anyhow::Result<Self> {
        let dir = std::env::temp_dir().join(format!("anastro-pki-{}", uuid::Uuid::now_v7()));
        std::fs::DirBuilder::new().mode(0o700).create(&dir)?;
        Ok(Self(dir))
    }
    fn put(&self, name: &str, value: &str) -> anyhow::Result<()> {
        use std::io::Write;
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(self.0.join(name))?;
        f.write_all(value.as_bytes())?;
        Ok(())
    }
    fn get(&self, name: &str) -> anyhow::Result<String> {
        Ok(std::fs::read_to_string(self.0.join(name))?)
    }
}
impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn openssl(dir: &Path, args: &[&str]) -> anyhow::Result<()> {
    let out = Command::new("openssl")
        .current_dir(dir)
        .args(args)
        .output()
        .context("running openssl for etcd certificates")?;
    if !out.status.success() {
        bail!(
            "openssl {}: {}",
            args[0],
            String::from_utf8_lossy(&out.stderr)
        );
    }
    Ok(())
}

fn ca() -> anyhow::Result<(String, String)> {
    let d = Scratch::new()?;
    openssl(
        &d.0,
        &[
            "req",
            "-x509",
            "-newkey",
            "ec",
            "-pkeyopt",
            "ec_paramgen_curve:secp384r1",
            "-pkeyopt",
            "ec_param_enc:named_curve",
            "-nodes",
            "-sha384",
            "-days",
            "3650",
            "-subj",
            &format!("/CN=Anastro etcd peer CA {}", uuid::Uuid::now_v7()),
            "-addext",
            "basicConstraints=critical,CA:TRUE",
            "-addext",
            "keyUsage=critical,keyCertSign,cRLSign",
            "-keyout",
            "ca.key",
            "-out",
            "ca.pem",
        ],
    )?;
    Ok((d.get("ca.pem")?, d.get("ca.key")?))
}

fn leaf(cert: &str, key: &str, node: &str, addr: &str) -> anyhow::Result<(String, String)> {
    let ip: std::net::IpAddr = addr.parse().context("etcd peer address must be an IP")?;
    let d = Scratch::new()?;
    d.put("ca.pem", cert)?;
    d.put("ca.key", key)?;
    // Names are only a CN, never interpolated into an OpenSSL config.
    if node.is_empty()
        || !node
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        bail!("invalid etcd node name");
    }
    d.put("extensions", &format!("basicConstraints=critical,CA:FALSE\nkeyUsage=critical,digitalSignature\nextendedKeyUsage=serverAuth,clientAuth\nsubjectAltName=IP:{ip}\nauthorityKeyIdentifier=keyid,issuer\n"))?;
    openssl(
        &d.0,
        &[
            "req",
            "-new",
            "-newkey",
            "ec",
            "-pkeyopt",
            "ec_paramgen_curve:secp384r1",
            "-pkeyopt",
            "ec_param_enc:named_curve",
            "-nodes",
            "-subj",
            &format!("/CN={node}"),
            "-keyout",
            "peer.key",
            "-out",
            "peer.csr",
        ],
    )?;
    openssl(
        &d.0,
        &[
            "x509",
            "-req",
            "-in",
            "peer.csr",
            "-CA",
            "ca.pem",
            "-CAkey",
            "ca.key",
            "-CAcreateserial",
            "-days",
            "365",
            "-sha384",
            "-extfile",
            "extensions",
            "-out",
            "peer.pem",
        ],
    )?;
    openssl(
        &d.0,
        &[
            "verify",
            "-CAfile",
            "ca.pem",
            "-purpose",
            "sslclient",
            "peer.pem",
        ],
    )?;
    Ok((d.get("peer.pem")?, d.get("peer.key")?))
}

/// Initialize absent identities, or renew every leaf under the existing CA.
pub fn provision(repo: &Repo, bundle: &mut Bundle, renew: bool) -> anyhow::Result<Vec<String>> {
    let cfg = repo.cluster_config()?;
    if !anastro_config::postgres_ha(&cfg) {
        return Ok(Vec::new());
    }
    let mut added = Vec::new();
    if !bundle.contains_key(CA) {
        if bundle.contains_key(KEY) {
            bail!("etcd CA certificate missing; refusing to replace its key");
        }
        let (cert, key) = ca()?;
        bundle.insert(CA.into(), cert.clone());
        bundle.insert(KEY.into(), key);
        bundle.insert(TRUST.into(), cert);
        added.push(CA.into());
    }
    let cert = bundle.get(CA).context("missing etcd CA")?.clone();
    let key = bundle
        .get(KEY)
        .context("missing etcd CA private key")?
        .clone();
    let effective = repo.node_config(
        cfg.cluster
            .control_plane
            .first()
            .context("no control-plane nodes")?,
    )?;
    let members = &effective
        .network
        .private
        .as_ref()
        .context("HA needs private network")?
        .members;
    for node in &cfg.cluster.control_plane {
        let prefix = format!("etcd/nodes/{node}");
        let address = members.get(node).context("missing etcd peer address")?;
        if !renew
            && bundle.get(&format!("{prefix}/address")) == Some(address)
            && bundle.contains_key(&format!("{prefix}/certificate"))
            && bundle.contains_key(&format!("{prefix}/key"))
        {
            continue;
        }
        let (cert, key) = leaf(&cert, &key, node, address)?;
        bundle.insert(format!("{prefix}/certificate"), cert);
        bundle.insert(format!("{prefix}/key"), key);
        bundle.insert(format!("{prefix}/address"), address.clone());
        added.push(prefix);
    }
    Ok(added)
}

/// Three explicit stages allow rolling unseals without losing peer trust.
/// Prepare distributes old+new trust. Activate issues new leaves. Finish drops
/// old trust, only after all nodes have received the active leaves.
pub fn rotate_ca(repo: &Repo, bundle: &mut Bundle, phase: &str) -> anyhow::Result<()> {
    match phase {
        "prepare" => {
            if bundle.contains_key(ROTATION) || bundle.contains_key(NEXT_CA) {
                bail!("CA rollover already prepared");
            }
            let old = bundle
                .get(CA)
                .context("initialize etcd certificates first")?
                .clone();
            let (cert, key) = ca()?;
            bundle.insert(TRUST.into(), format!("{old}\n{cert}"));
            bundle.insert(NEXT_CA.into(), cert);
            bundle.insert(NEXT_KEY.into(), key);
            bundle.insert(ROTATION.into(), "prepared".into());
        }
        "activate" => {
            if bundle.get(ROTATION).map(String::as_str) != Some("prepared") {
                bail!("prepare and unseal trust on every node before activation");
            }
            let cert = bundle
                .remove(NEXT_CA)
                .context("prepare and unseal trust on every node first")?;
            let key = bundle.remove(NEXT_KEY).context("prepared CA key missing")?;
            bundle.insert(CA.into(), cert);
            bundle.insert(KEY.into(), key);
            provision(repo, bundle, true)?;
            bundle.insert(ROTATION.into(), "activated".into());
        }
        "finish" => {
            if bundle.get(ROTATION).map(String::as_str) != Some("activated") {
                bail!("activate and unseal new leaves on every node first");
            }
            bundle.insert(
                TRUST.into(),
                bundle.get(CA).context("no active CA")?.clone(),
            );
            bundle.remove(ROTATION);
        }
        _ => bail!("phase is prepare, activate or finish"),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn bootstrap_renewal_and_ca_rollover_keep_recovery_identities_scoped() {
        let d = Scratch::new().unwrap();
        d.put("anastro.toml", "[cluster]\nname = 'test'\nid = 'c_test'\ncontrol_plane = ['cp1', 'cp2', 'cp3']\n[network.private]\ncidr = '10.0.0.0/24'\n").unwrap();
        std::fs::create_dir(d.0.join("nodes")).unwrap();
        for (name, ip) in [
            ("cp1", "10.0.0.1"),
            ("cp2", "10.0.0.2"),
            ("cp3", "10.0.0.3"),
        ] {
            std::fs::write(d.0.join(format!("nodes/{name}.toml")), format!("[node]\nname = '{name}'\nroles = ['controlplane']\ninstall_disk = '/dev/test'\n[[node.network.interfaces]]\nmatch = {{ name = 'eth0' }}\naddresses = ['{ip}/24']\n")).unwrap();
        }
        let repo = Repo::load(&d.0).unwrap();
        let mut bundle = Bundle::new();
        crate::secrets::init(&mut bundle).unwrap();
        assert_eq!(provision(&repo, &mut bundle, false).unwrap().len(), 4);
        assert!(provision(&repo, &mut bundle, false).unwrap().is_empty());
        let old = bundle["etcd/nodes/cp1/certificate"].clone();
        let old_ca = bundle[CA].clone();
        let values = crate::secrets::values(&repo, &bundle, "cp1")
            .unwrap()
            .values;
        assert_eq!(values["etcd/peer_certificate"], old);
        assert_ne!(
            values["etcd/peer_certificate"],
            bundle["etcd/nodes/cp2/certificate"]
        );
        assert!(!values.contains_key(KEY));
        assert!(
            values.contains_key("etcd/nodes/cp2/key"),
            "sealed recovery identity for a replacement"
        );
        assert!(rotate_ca(&repo, &mut bundle, "activate").is_err());
        rotate_ca(&repo, &mut bundle, "prepare").unwrap();
        assert!(rotate_ca(&repo, &mut bundle, "finish").is_err());
        assert!(bundle[TRUST].contains(&old_ca));
        rotate_ca(&repo, &mut bundle, "activate").unwrap();
        assert!(
            rotate_ca(&repo, &mut bundle, "prepare").is_err(),
            "finish an in-flight rollover before starting another"
        );
        let new = bundle["etcd/nodes/cp1/certificate"].clone();
        assert_ne!(old, new);
        d.put("old.pem", &old).unwrap();
        d.put("new.pem", &new).unwrap();
        d.put("overlap.pem", &bundle[TRUST]).unwrap();
        for cert in ["old.pem", "new.pem"] {
            openssl(&d.0, &["verify", "-CAfile", "overlap.pem", cert]).unwrap();
        }
        rotate_ca(&repo, &mut bundle, "finish").unwrap();
        d.put("final.pem", &bundle[TRUST]).unwrap();
        assert!(openssl(&d.0, &["verify", "-CAfile", "final.pem", "old.pem"]).is_err());
        openssl(&d.0, &["verify", "-CAfile", "final.pem", "new.pem"]).unwrap();
        let current_ca = bundle[CA].clone();
        provision(&repo, &mut bundle, true).unwrap();
        assert_eq!(bundle[CA], current_ca, "leaf renewal preserves CA trust");
        assert_ne!(bundle["etcd/nodes/cp1/certificate"], new);
    }

    #[test]
    fn peer_identity_verifies_both_roles_and_only_its_ip() {
        let (cert, key) = ca().unwrap();
        let (peer, peer_key) = leaf(&cert, &key, "cp1", "10.0.0.1").unwrap();
        let d = Scratch::new().unwrap();
        d.put("ca.pem", &cert).unwrap();
        d.put("peer.pem", &peer).unwrap();
        d.put("peer.key", &peer_key).unwrap();
        for purpose in ["sslclient", "sslserver"] {
            openssl(
                &d.0,
                &[
                    "verify", "-CAfile", "ca.pem", "-purpose", purpose, "peer.pem",
                ],
            )
            .unwrap();
        }
        for pem in ["ca.pem", "peer.pem"] {
            let out = std::process::Command::new("openssl")
                .current_dir(&d.0)
                .args(["x509", "-noout", "-text", "-in", pem])
                .output()
                .unwrap();
            let text = String::from_utf8_lossy(&out.stdout);
            assert!(
                text.contains("secp384r1") && text.contains("ecdsa-with-SHA384"),
                "{pem}: P-384, signed with SHA-384"
            );
        }
        use rustls::client::danger::ServerCertVerifier;
        use rustls::pki_types::{
            CertificateDer, PrivateKeyDer, ServerName, UnixTime, pem::PemObject,
        };
        let ca_der = CertificateDer::from_pem_slice(cert.as_bytes()).unwrap();
        let peer_der = CertificateDer::from_pem_slice(peer.as_bytes()).unwrap();
        let mut roots = rustls::RootCertStore::empty();
        roots.add(ca_der).unwrap();
        let provider = std::sync::Arc::new(rustls::crypto::aws_lc_rs::default_provider());
        let verifier = rustls::client::WebPkiServerVerifier::builder_with_provider(
            std::sync::Arc::new(roots),
            provider.clone(),
        )
        .build()
        .unwrap();
        for (ip, expected) in [("10.0.0.1", true), ("10.0.0.2", false)] {
            let name = ServerName::try_from(ip.to_owned()).unwrap();
            let verified = verifier.verify_server_cert(&peer_der, &[], &name, &[], UnixTime::now());
            assert_eq!(verified.is_ok(), expected, "{ip}: {verified:?}");
        }
        let expired = UnixTime::since_unix_epoch(
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                + std::time::Duration::from_secs(400 * 86400),
        );
        assert!(
            verifier
                .verify_server_cert(
                    &peer_der,
                    &[],
                    &ServerName::try_from("10.0.0.1".to_owned()).unwrap(),
                    &[],
                    expired
                )
                .is_err()
        );
        rustls::sign::CertifiedKey::from_der(
            vec![peer_der],
            PrivateKeyDer::from_pem_slice(peer_key.as_bytes()).unwrap(),
            &provider,
        )
        .unwrap();
        let (other, _) = ca().unwrap();
        d.put("other.pem", &other).unwrap();
        assert!(openssl(&d.0, &["verify", "-CAfile", "other.pem", "peer.pem"]).is_err());
        assert!(leaf(&cert, &key, "cp1/OU=admin", "10.0.0.1").is_err());
    }
}
