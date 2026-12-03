//! Each machine's own CA, which only that machine trusts and which may only
//! name [`REGISTRY_HOSTS`](crate::REGISTRY_HOSTS) (name constraints). The host
//! agent makes it when the machine first boots with the firewall on, keeps it
//! in the machine's record (a live move takes it along), and gives the
//! certificate to the guest on its kernel command line. Its key never enters
//! the guest, though nothing would follow if it did: a machine's CA vouches
//! for names to that machine alone.

use std::sync::Arc;

use anyhow::Context;
use rcgen::{
    BasicConstraints, CertificateParams, DistinguishedName, DnType, ExtendedKeyUsagePurpose,
    GeneralSubtree, IsCa, Issuer, KeyPair, KeyUsagePurpose, NameConstraints,
    PKCS_ECDSA_P384_SHA384,
};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use time::{Duration, OffsetDateTime};

const CN: &str = "Anastro package firewall";

/// A new ECDSA P-384 key, for a CA or a leaf.
pub fn key() -> anyhow::Result<KeyPair> {
    Ok(KeyPair::generate_for(&PKCS_ECDSA_P384_SHA384)?)
}

fn ca_params() -> CertificateParams {
    ca_params_for(crate::REGISTRY_HOSTS)
}

fn ca_params_for(names: &[&str]) -> CertificateParams {
    let mut p = CertificateParams::default();
    let mut dn = DistinguishedName::new();
    dn.push(DnType::CommonName, CN);
    p.distinguished_name = dn;
    p.is_ca = IsCa::Ca(BasicConstraints::Constrained(0));
    p.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign];
    p.name_constraints = Some(NameConstraints {
        permitted_subtrees: names
            .iter()
            .map(|h| GeneralSubtree::DnsName((*h).to_owned()))
            .collect(),
        excluded_subtrees: Vec::new(),
    });
    p
}

/// A new CA: its certificate, then its key, PEM.
pub fn generate() -> anyhow::Result<String> {
    generate_for(crate::REGISTRY_HOSTS)
}

fn generate_for(names: &[&str]) -> anyhow::Result<String> {
    generate_with(names, &key()?)
}

fn generate_with(names: &[&str], key: &KeyPair) -> anyhow::Result<String> {
    let mut p = ca_params_for(names);
    let now = OffsetDateTime::now_utc();
    p.not_before = now - Duration::days(1);
    p.not_after = now + Duration::days(3650);
    let cert = p.self_signed(key)?;
    Ok(format!("{}{}", cert.pem(), key.serialize_pem()))
}

/// The `label` block of `pem`, whole.
fn block<'a>(pem: &'a str, label: &str) -> anyhow::Result<&'a str> {
    let begin = format!("-----BEGIN {label}-----");
    let end = format!("-----END {label}-----");
    let start = pem.find(&begin).with_context(|| format!("no {label}"))?;
    let stop = start
        + pem[start..]
            .find(&end)
            .with_context(|| format!("no {label}"))?
        + end.len();
    Ok(&pem[start..stop])
}

/// The certificate's DER in `pem`, for the guest.
pub fn certificate(pem: &str) -> anyhow::Result<Vec<u8>> {
    let cert = block(pem, "CERTIFICATE")?;
    let b64: String = cert
        .lines()
        .filter(|l| !l.starts_with("-----"))
        .flat_map(|l| l.split_whitespace())
        .collect();
    use base64::Engine;
    Ok(base64::engine::general_purpose::STANDARD.decode(b64)?)
}

/// The names a CA (PEM) may vouch for: its permitted DNS subtrees.
pub fn names(pem: &str) -> anyhow::Result<Vec<String>> {
    let der = certificate(pem)?;
    let (_, cert) = x509_parser::parse_x509_certificate(&der)
        .map_err(|e| anyhow::anyhow!("the CA's certificate: {e}"))?;
    let Some(nc) = cert
        .name_constraints()
        .map_err(|e| anyhow::anyhow!("its name constraints: {e}"))?
    else {
        return Ok(Vec::new());
    };
    Ok(nc
        .value
        .permitted_subtrees
        .iter()
        .flatten()
        .filter_map(|s| match s.base {
            x509_parser::extensions::GeneralName::DNSName(n) => Some(n.to_owned()),
            _ => None,
        })
        .collect())
}

/// Whether a CA (PEM) is P-384 and may vouch for every registry host. One
/// made before a registry was added, or before CAs were P-384, isn't, and is
/// made again when its machine next boots.
pub fn current(pem: &str) -> bool {
    let p384 = block(pem, "PRIVATE KEY")
        .and_then(|k| Ok(KeyPair::from_pem(k)?))
        .is_ok_and(|k| k.algorithm() == &PKCS_ECDSA_P384_SHA384);
    p384 && names(pem).is_ok_and(|n| {
        crate::REGISTRY_HOSTS
            .iter()
            .all(|h| n.iter().any(|c| c == h))
    })
}

/// A machine's CA, ready to sign leaves.
pub struct Ca {
    issuer: Issuer<'static, KeyPair>,
}

impl Ca {
    pub fn from_pem(pem: &str) -> anyhow::Result<Self> {
        let key = KeyPair::from_pem(block(pem, "PRIVATE KEY")?).context("the CA's key")?;
        Ok(Self {
            issuer: Issuer::new(ca_params(), key),
        })
    }

    /// A certificate for `host` with `key`, good for a week.
    pub fn leaf(&self, host: &str, key: &KeyPair) -> anyhow::Result<CertificateDer<'static>> {
        let mut p = CertificateParams::new(vec![host.to_owned()])?;
        let mut dn = DistinguishedName::new();
        dn.push(DnType::CommonName, host);
        p.distinguished_name = dn;
        p.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
        p.key_usages = vec![KeyUsagePurpose::DigitalSignature];
        p.use_authority_key_identifier_extension = true;
        let now = OffsetDateTime::now_utc();
        p.not_before = now - Duration::hours(1);
        p.not_after = now + Duration::days(7);
        Ok(p.signed_by(key, &self.issuer)?.der().clone())
    }

    /// A TLS server config presenting a certificate for `host`.
    pub fn server_config(
        &self,
        host: &str,
        key: &KeyPair,
    ) -> anyhow::Result<Arc<rustls::ServerConfig>> {
        let leaf = self.leaf(host, key)?;
        let private = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(key.serialize_der()));
        let mut cfg = rustls::ServerConfig::builder_with_provider(Arc::new(
            rustls::crypto::aws_lc_rs::default_provider(),
        ))
        .with_safe_default_protocol_versions()?
        .with_no_client_auth()
        .with_single_cert(vec![leaf], private)?;
        cfg.alpn_protocols = vec![b"http/1.1".to_vec()];
        Ok(Arc::new(cfg))
    }
}

#[cfg(test)]
mod tests {
    use rustls::client::danger::ServerCertVerifier;

    use super::*;

    #[test]
    fn a_ca_from_before_a_registry_was_added_isnt_current() {
        let old = generate_for(&crate::REGISTRY_HOSTS[..5]).unwrap();
        assert!(!current(&old));
        assert_eq!(names(&old).unwrap(), crate::REGISTRY_HOSTS[..5]);
        // It still signs for what it covers.
        let ca = Ca::from_pem(&old).unwrap();
        assert!(ca.leaf("pypi.org", &key().unwrap()).is_ok());
    }

    #[test]
    fn a_p256_ca_isnt_current_but_still_signs() {
        let old = generate_with(crate::REGISTRY_HOSTS, &KeyPair::generate().unwrap()).unwrap();
        assert!(!current(&old));
        let ca = Ca::from_pem(&old).unwrap();
        assert!(ca.leaf("pypi.org", &key().unwrap()).is_ok());
    }

    #[test]
    fn a_leaf_chains_to_its_machines_ca_only() {
        let pem = generate().unwrap();
        let der = certificate(&pem).unwrap();
        let other = certificate(&generate().unwrap()).unwrap();
        let ca = Ca::from_pem(&pem).unwrap();
        let key = key().unwrap();
        let leaf = ca.leaf("registry.npmjs.org", &key).unwrap();

        let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
        let verify = |anchor: &[u8], host: &str| {
            let mut roots = rustls::RootCertStore::empty();
            roots.add(CertificateDer::from(anchor.to_vec())).unwrap();
            let v = rustls::client::WebPkiServerVerifier::builder_with_provider(
                Arc::new(roots),
                provider.clone(),
            )
            .build()
            .unwrap();
            v.verify_server_cert(
                &leaf,
                &[],
                &rustls::pki_types::ServerName::try_from(host.to_owned()).unwrap(),
                &[],
                rustls::pki_types::UnixTime::now(),
            )
        };
        assert!(verify(&der, "registry.npmjs.org").is_ok());
        assert!(
            verify(&other, "registry.npmjs.org").is_err(),
            "another machine's CA"
        );
        assert!(verify(&der, "example.com").is_err(), "not the leaf's name");

        // Nor can the CA vouch for any name past its constraints.
        let evil = ca.leaf("example.com", &key).unwrap();
        let mut roots = rustls::RootCertStore::empty();
        roots.add(CertificateDer::from(der.clone())).unwrap();
        let v = rustls::client::WebPkiServerVerifier::builder_with_provider(
            Arc::new(roots),
            provider.clone(),
        )
        .build()
        .unwrap();
        assert!(
            v.verify_server_cert(
                &evil,
                &[],
                &rustls::pki_types::ServerName::try_from("example.com").unwrap(),
                &[],
                rustls::pki_types::UnixTime::now(),
            )
            .is_err()
        );
        // It fits on a kernel command line (2048 bytes, with the rest).
        assert!(der.len() < 800, "{} bytes", der.len());
        assert!(current(&pem));
        assert_eq!(names(&pem).unwrap(), crate::REGISTRY_HOSTS);
    }
}
