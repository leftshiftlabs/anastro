//! Project releases as releases.anastro.dev publishes them (§9.3): per tag
//! and architecture, a `manifest.json` naming each file of the signed release
//! directory with its download URL, SHA-256 and size, and `manifest.json.sig`,
//! the project's Secure Boot db key's signature over it. An operator key
//! signs the same manifest for its cluster's nodes, which then fetch the files
//! from those URLs.

use std::collections::BTreeSet;

use base64::Engine as _;
use rsa::pkcs1::DecodeRsaPublicKey as _;
use rsa::traits::PublicKeyParts as _;
use serde::Deserialize;
use x509_cert::Certificate;

use crate::release::{null_or_absent, validate_rsa_key};

pub const MANIFEST_FILE: &str = "manifest.json";
pub const MANIFEST_SIGNATURE_FILE: &str = "manifest.json.sig";
pub const MAX_MANIFEST_BYTES: usize = 64 << 10;
pub const MAX_MANIFEST_SIGNATURE_BYTES: usize = 4 << 10;
const MAX_FILES: usize = 64;
const MAX_URL_BYTES: usize = 4096;
const MANIFEST_FORMAT: u32 = 1;

/// What the project's and an operator's signatures over `manifest` sign.
/// Unlike `release_message`'s, so neither passes for the other.
pub fn manifest_message(manifest: &[u8]) -> Vec<u8> {
    [b"anastro-release-manifest/1\n".as_slice(), manifest].concat()
}

/// The version a release tag names: `v0.2.0` is `0.2.0`. Tags are
/// `vMAJOR.MINOR.PATCH`, digits only.
pub fn tag_version(tag: &str) -> Option<&str> {
    tag.strip_prefix('v').filter(|version| {
        let parts: Vec<_> = version.split('.').collect();
        parts.len() == 3
            && parts
                .iter()
                .all(|p| !p.is_empty() && p.len() <= 9 && p.bytes().all(|b| b.is_ascii_digit()))
    })
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PublishedRelease {
    pub format: u32,
    pub tag: String,
    pub version: String,
    pub arch: String,
    pub files: Vec<PublishedFile>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PublishedFile {
    pub name: String,
    pub url: String,
    /// Lowercase hex.
    pub sha256: String,
    pub size: u64,
}

impl PublishedRelease {
    pub fn file(&self, name: &str) -> Option<&PublishedFile> {
        self.files.iter().find(|file| file.name == name)
    }
}

/// A manifest whose shape is sound: format 1, a tag naming its version, a
/// known architecture, and uniquely named files, `SHA256SUMS` among them, each
/// with an https URL and a SHA-256. Whether it's signed is checked apart.
pub fn parse_published_release(bytes: &[u8]) -> Result<PublishedRelease, String> {
    if bytes.len() > MAX_MANIFEST_BYTES {
        return Err(format!(
            "release manifest is over {MAX_MANIFEST_BYTES} bytes"
        ));
    }
    let release: PublishedRelease =
        serde_json::from_slice(bytes).map_err(|error| format!("release manifest: {error}"))?;
    if release.format != MANIFEST_FORMAT {
        return Err(format!(
            "release manifest format {} isn't {MANIFEST_FORMAT}",
            release.format
        ));
    }
    if release.version.is_empty() || release.tag.strip_prefix('v') != Some(&release.version) {
        return Err(format!(
            "release manifest's tag {:?} doesn't name its version {:?}",
            release.tag, release.version
        ));
    }
    if !matches!(release.arch.as_str(), "x86_64" | "aarch64") {
        return Err(format!(
            "release manifest is for an unknown architecture {:?}",
            release.arch
        ));
    }
    if release.files.is_empty() || release.files.len() > MAX_FILES {
        return Err(format!(
            "release manifest must list between 1 and {MAX_FILES} files"
        ));
    }
    let mut names = BTreeSet::new();
    for file in &release.files {
        if !plain_file_name(&file.name) {
            return Err(format!(
                "release manifest names a file {:?} that isn't a plain file name",
                file.name
            ));
        }
        if !names.insert(file.name.as_str()) {
            return Err(format!(
                "release manifest lists {} more than once",
                file.name
            ));
        }
        check_download_url(&file.url).map_err(|error| format!("{}: {error}", file.name))?;
        if file.sha256.len() != 64
            || !file
                .sha256
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        {
            return Err(format!(
                "{}: sha256 must be 64 lowercase hex digits",
                file.name
            ));
        }
    }
    if release.file("SHA256SUMS").is_none() {
        return Err("release manifest doesn't list SHA256SUMS".into());
    }
    Ok(release)
}

fn plain_file_name(name: &str) -> bool {
    (1..=255).contains(&name.len())
        && !name.starts_with('.')
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'+' | b'-'))
}

/// An https URL without credentials or a fragment: where a release file may
/// be downloaded from.
pub fn check_download_url(url: &str) -> Result<(), String> {
    if url.len() > MAX_URL_BYTES {
        return Err(format!("URL is over {MAX_URL_BYTES} bytes"));
    }
    if !url.bytes().all(|b| b.is_ascii_graphic()) || url.contains('\\') {
        return Err("URL has spaces, control or non-ASCII characters".into());
    }
    let rest = url.strip_prefix("https://").ok_or("URL must use https")?;
    if url.contains('#') {
        return Err("URL must not have a fragment".into());
    }
    let authority = rest.split(['/', '?']).next().unwrap_or_default();
    if authority.is_empty() {
        return Err("URL has no host".into());
    }
    if authority.contains('@') {
        return Err("URL must not contain credentials".into());
    }
    Ok(())
}

/// The project's release signing key: its Secure Boot db certificate's RSA key.
pub struct ProjectKey(rsa::PublicKey);

impl ProjectKey {
    pub fn from_certificate(pem: &[u8]) -> Result<Self, String> {
        let certificates = Certificate::load_pem_chain(pem)
            .map_err(|error| format!("invalid release certificate: {error}"))?;
        let [certificate] = certificates.as_slice() else {
            return Err("release certificate file must contain exactly one certificate".into());
        };
        let info = &certificate.tbs_certificate.subject_public_key_info;
        if info.algorithm.oid.to_string() != "1.2.840.113549.1.1.1"
            || !null_or_absent(info.algorithm.parameters.as_ref())
        {
            return Err("release certificate must contain an RSA public key".into());
        }
        let bytes = info
            .subject_public_key
            .as_bytes()
            .ok_or("release certificate has a malformed public key")?;
        let key = rsa::PublicKey::from_pkcs1_der(bytes)
            .map_err(|error| format!("release certificate has an invalid RSA key: {error}"))?;
        validate_rsa_key(&key, "release certificate key")?;
        Ok(Self(key))
    }

    /// Check `manifest.json.sig`: one line of base64, an RSASSA-PKCS1-v1_5
    /// SHA-256 signature over [`manifest_message`].
    pub fn verify(&self, manifest: &[u8], signature: &[u8]) -> Result<(), String> {
        if signature.len() > MAX_MANIFEST_SIGNATURE_BYTES {
            return Err("release manifest signature is too long".into());
        }
        let line = signature
            .strip_suffix(b"\n")
            .map(|line| line.strip_suffix(b"\r").unwrap_or(line))
            .unwrap_or(signature);
        let signature = base64::engine::general_purpose::STANDARD
            .decode(line)
            .map_err(|_| "release manifest signature isn't one line of base64")?;
        if signature.len() != self.0.size() {
            return Err("release manifest signature has the wrong length".into());
        }
        self.0
            .pkcs1v15_verify::<sha2_11::Sha256>(&manifest_message(manifest), &signature)
            .map_err(|_| "the project's signature doesn't match the release manifest".into())
    }
}

#[cfg(test)]
mod tests {
    use rsa::pkcs8::DecodePrivateKey as _;

    use super::*;

    const DB_CERT: &[u8] = include_bytes!("../../../nix/dev/secureboot/public/db.crt");
    const DB_KEY: &str = include_str!("../../../nix/dev/secureboot/private/db.key");
    const PROJECT_CERT: &[u8] = include_bytes!("../../../nix/release/secureboot-public/db.crt");

    fn sign(manifest: &[u8]) -> Vec<u8> {
        sign_message(&manifest_message(manifest))
    }

    fn sign_message(message: &[u8]) -> Vec<u8> {
        let key = rsa::PrivateKey::from_pkcs8_pem(DB_KEY).unwrap();
        let signature = key.pkcs1v15_sign::<sha2_11::Sha256>(message).unwrap();
        let mut line = base64::engine::general_purpose::STANDARD
            .encode(signature)
            .into_bytes();
        line.push(b'\n');
        line
    }

    fn manifest() -> serde_json::Value {
        let file = |name: &str| {
            serde_json::json!({
                "name": name,
                "url": format!("https://github.com/leftshiftlabs/anastro/releases/download/v0.1.0/x86_64-{name}"),
                "sha256": "0".repeat(64),
                "size": 1234,
            })
        };
        serde_json::json!({
            "format": 1,
            "tag": "v0.1.0",
            "version": "0.1.0",
            "arch": "x86_64",
            "files": [file("SHA256SUMS"), file("ANASTRO-SECURITY.json"), file("anastro_0.1.0.efi")],
        })
    }

    fn parse(value: &serde_json::Value) -> Result<PublishedRelease, String> {
        parse_published_release(&serde_json::to_vec(value).unwrap())
    }

    #[test]
    fn the_project_signs_the_manifest_bytes() {
        let key = ProjectKey::from_certificate(DB_CERT).unwrap();
        let bytes = serde_json::to_vec_pretty(&manifest()).unwrap();
        let signature = sign(&bytes);
        key.verify(&bytes, &signature).unwrap();
        key.verify(&bytes, signature.strip_suffix(b"\n").unwrap())
            .unwrap();

        let mut changed = bytes.clone();
        changed.push(b'\n');
        assert!(key.verify(&changed, &signature).is_err());
        let project = ProjectKey::from_certificate(PROJECT_CERT).unwrap();
        assert!(project.verify(&bytes, &signature).is_err());
        let over_sums = sign_message(&crate::apply::release_message(&bytes));
        assert!(key.verify(&bytes, &over_sums).is_err());
        assert!(key.verify(&bytes, b"not base64\n").is_err());
        assert!(key.verify(&bytes, b"AAAA\n").is_err());
        let mut two_lines = signature.clone();
        two_lines.extend_from_slice(b"\n");
        assert!(key.verify(&bytes, &two_lines).is_err());
    }

    #[test]
    fn manifests_are_checked_for_shape() {
        let release = parse(&manifest()).unwrap();
        assert_eq!(release.version, "0.1.0");
        assert_eq!(release.file("SHA256SUMS").unwrap().size, 1234);

        type Edit = Box<dyn Fn(&mut serde_json::Value)>;
        let edits: Vec<(&str, Edit)> = vec![
            ("format", Box::new(|m| m["format"] = 2.into())),
            ("tag", Box::new(|m| m["tag"] = "v0.1.1".into())),
            ("tag", Box::new(|m| m["tag"] = "0.1.0".into())),
            (
                "tag",
                Box::new(|m| {
                    m["tag"] = "v".into();
                    m["version"] = "".into();
                }),
            ),
            ("architecture", Box::new(|m| m["arch"] = "riscv64".into())),
            ("between", Box::new(|m| m["files"] = serde_json::json!([]))),
            (
                "SHA256SUMS",
                Box::new(|m| {
                    m["files"].as_array_mut().unwrap().remove(0);
                }),
            ),
            (
                "more than once",
                Box::new(|m| {
                    let first = m["files"][1].clone();
                    m["files"].as_array_mut().unwrap().push(first);
                }),
            ),
            (
                "plain file name",
                Box::new(|m| m["files"][1]["name"] = "../x".into()),
            ),
            (
                "plain file name",
                Box::new(|m| m["files"][1]["name"] = ".hidden".into()),
            ),
            (
                "plain file name",
                Box::new(|m| m["files"][1]["name"] = "a/b".into()),
            ),
            (
                "https",
                Box::new(|m| m["files"][1]["url"] = "http://example.com/x".into()),
            ),
            (
                "credentials",
                Box::new(|m| m["files"][1]["url"] = "https://u:p@example.com/x".into()),
            ),
            (
                "fragment",
                Box::new(|m| m["files"][1]["url"] = "https://example.com/x#y".into()),
            ),
            (
                "no host",
                Box::new(|m| m["files"][1]["url"] = "https:///x".into()),
            ),
            (
                "spaces",
                Box::new(|m| m["files"][1]["url"] = "https://example.com/a b".into()),
            ),
            (
                "lowercase hex",
                Box::new(|m| m["files"][1]["sha256"] = "A".repeat(64).into()),
            ),
            (
                "lowercase hex",
                Box::new(|m| m["files"][1]["sha256"] = "0".repeat(63).into()),
            ),
            ("unknown field", Box::new(|m| m["extra"] = true.into())),
            (
                "unknown field",
                Box::new(|m| m["files"][1]["mode"] = 420.into()),
            ),
        ];
        for (expected, edit) in edits {
            let mut value = manifest();
            edit(&mut value);
            let error = parse(&value).unwrap_err();
            assert!(error.contains(expected), "{expected}: {error}");
        }
        assert!(parse_published_release(b"{\"format\":1,\"format\":1}").is_err());
        assert!(parse_published_release(&vec![b' '; MAX_MANIFEST_BYTES + 1]).is_err());
    }

    #[test]
    fn tags_name_their_version() {
        assert_eq!(tag_version("v0.2.0"), Some("0.2.0"));
        assert_eq!(tag_version("v10.20.300"), Some("10.20.300"));
        for bad in [
            "",
            "v",
            "0.2.0",
            "V0.2.0",
            "v0.2",
            "v0.2.0.1",
            "v0..2",
            "v0.2.x",
            "v0.2.0-rc1",
            "v+1.2.3",
            "v1.2. 3",
            "v0.2.0/",
            "v0.2.0/../x",
            "v1234567890.0.0",
        ] {
            assert_eq!(tag_version(bad), None, "{bad:?}");
        }
    }
}
