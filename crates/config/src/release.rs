//! Independent validation of signed OS release artifacts.

use std::collections::{BTreeMap, BTreeSet};
use std::time::SystemTime;

use authenticode::{AttributeCertificateIterator, PeTrait as _, authenticode_digest};
use base64::Engine as _;
use der::asn1::{ObjectIdentifier, OctetString};
use der::{Decode as _, Encode as _};
use object::LittleEndian;
use object::pe::{IMAGE_FILE_DLL, IMAGE_FILE_EXECUTABLE_IMAGE, IMAGE_SUBSYSTEM_EFI_APPLICATION};
use object::read::pe::{ImageNtHeaders, ImageOptionalHeader, PeFile, PeFile32, PeFile64};
use object::{Architecture, FileKind, Object as _, ObjectSection as _};
use rsa::pkcs1::{DecodeRsaPublicKey as _, EncodeRsaPublicKey as _};
use rsa::pkcs8::{DecodePublicKey as _, EncodePublicKey as _};
use rsa::traits::PublicKeyParts as _;
use sha2::{Digest as _, Sha256};
use x509_cert::Certificate;

use crate::apply::{RELEASE_SECURITY_FILE, ReleaseSecurity};

pub const MAX_MANIFEST_ENTRIES: usize = 32;
pub const MAX_UKI_BYTES: usize = 512 << 20;
/// JSON and Nix both represent this bound exactly without signed overflow.
pub const MAX_RELEASE_GENERATION: u64 = i64::MAX as u64;
const MAX_MANIFEST_BYTES: usize = 1 << 20;
const MAX_SECURITY_BYTES: usize = 1 << 20;
const MAX_OSREL_BYTES: usize = 64 << 10;
const MAX_PCRSIG_BYTES: usize = 1 << 20;
const MAX_PCRSIG_EPOCHS: usize = 256;
const SYSTEMD_BOOT_PHASES: [&str; 4] = [
    "enter-initrd",
    "enter-initrd:leave-initrd",
    "enter-initrd:leave-initrd:sysinit",
    "enter-initrd:leave-initrd:sysinit:ready",
];
const MAX_PCRSIG_ENTRIES: usize = MAX_PCRSIG_EPOCHS * SYSTEMD_BOOT_PHASES.len();
const MAX_PE_SECTIONS: usize = 96;
const MAX_AUTHENTICODE_BYTES: usize = 4 << 20;
const MIN_RSA_BYTES: usize = 256;
const MAX_RSA_BYTES: usize = 1024;

// systemd 262 src/fundamental/uki.[ch]. This order is part of the PCR 11 ABI.
// Anastro's Nix/ukify pipeline emits exactly the required subset below. A new
// measured section must be added here when that pipeline or systemd-stub's
// measurement contract changes.
const SYSTEMD_UNIFIED_SECTIONS: [&str; 15] = [
    ".linux", ".osrel", ".cmdline", ".initrd", ".ucode", ".splash", ".dtb", ".uname", ".sbat",
    ".pcrsig", ".pcrpkey", ".profile", ".dtbauto", ".hwids", ".efifw",
];
const ANASTRO_UKI_SECTIONS: [&str; 8] = [
    ".linux", ".osrel", ".cmdline", ".initrd", ".uname", ".sbat", ".pcrsig", ".pcrpkey",
];
const RELEASE_VERSION_FIELD: &str = "ANASTRO_RELEASE_VERSION";
const RELEASE_EPOCH_FIELD: &str = "ANASTRO_RELEASE_EPOCH";
const RELEASE_GENERATION_FIELD: &str = "ANASTRO_RELEASE_GENERATION";

#[derive(Debug, PartialEq, Eq)]
struct UkiReleaseIdentity {
    version: String,
    epoch: u64,
    generation: u64,
}

#[derive(Debug, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct PcrSignatureBanks {
    sha256: Vec<PcrSignature>,
}

#[derive(Debug, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct PcrSignature {
    pcrs: Vec<u8>,
    pkfp: String,
    pol: String,
    #[serde(rename = "ref")]
    reference: String,
    sig: String,
    tbs: String,
}

#[derive(Debug, Clone)]
pub struct ReleaseManifest {
    entries: BTreeMap<String, String>,
}

impl ReleaseManifest {
    pub fn get(&self, name: &str) -> Option<&str> {
        self.entries.get(name).map(String::as_str)
    }

    pub fn entries(&self) -> impl Iterator<Item = (&str, &str)> {
        self.entries
            .iter()
            .map(|(name, hash)| (name.as_str(), hash.as_str()))
    }
}

/// Parse the signed manifest once, with no first-entry/last-entry ambiguity.
pub fn parse_release_manifest(sums: &[u8]) -> Result<ReleaseManifest, String> {
    if sums.len() > MAX_MANIFEST_BYTES {
        return Err(format!(
            "SHA256SUMS exceeds its {MAX_MANIFEST_BYTES}-byte limit"
        ));
    }
    let text = std::str::from_utf8(sums).map_err(|_| "SHA256SUMS is not UTF-8")?;
    let mut entries = BTreeMap::new();
    for (index, line) in text.lines().enumerate() {
        if line.is_empty() {
            continue;
        }
        if entries.len() == MAX_MANIFEST_ENTRIES {
            return Err(format!(
                "SHA256SUMS has more than {MAX_MANIFEST_ENTRIES} entries"
            ));
        }
        let (hash, file) = line
            .split_once(char::is_whitespace)
            .ok_or_else(|| format!("SHA256SUMS line {} is malformed", index + 1))?;
        let name = file.trim_start().trim_start_matches('*');
        if hash.len() != 64 || !hash.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return Err(format!(
                "SHA256SUMS line {} has an invalid SHA-256 digest",
                index + 1
            ));
        }
        if name.is_empty()
            || name.len() > 255
            || name == "."
            || name == ".."
            || matches!(name, "SHA256SUMS" | "SHA256SUMS.sig")
            || name.contains('/')
            || name.contains('\\')
            || name.chars().any(char::is_control)
        {
            return Err(format!(
                "SHA256SUMS line {} has an invalid artifact name",
                index + 1
            ));
        }
        if entries
            .insert(name.to_owned(), hash.to_ascii_lowercase())
            .is_some()
        {
            return Err(format!("SHA256SUMS contains duplicate artifact {name:?}"));
        }
    }
    if entries.is_empty() {
        return Err("SHA256SUMS is empty".into());
    }
    Ok(ReleaseManifest { entries })
}

pub fn expected_architecture() -> Result<&'static str, String> {
    match std::env::consts::ARCH {
        "aarch64" => Ok("aarch64"),
        "x86_64" => Ok("x86_64"),
        arch => Err(format!("unsupported node architecture {arch}")),
    }
}

/// Verify metadata, content hashes, PE structure, Authenticode, architecture,
/// and the signed PCR policy before a release is signed or admitted.
pub fn validate_release_security(
    sums: &[u8],
    security_bytes: &[u8],
    uki: &[u8],
    secure_boot_certificate: &[u8],
    pcr_public_key: &[u8],
    requested_version: Option<&str>,
    expected_arch: Option<&str>,
) -> Result<ReleaseSecurity, String> {
    if security_bytes.len() > MAX_SECURITY_BYTES {
        return Err(format!(
            "{RELEASE_SECURITY_FILE} exceeds its {MAX_SECURITY_BYTES}-byte limit"
        ));
    }
    if uki.len() > MAX_UKI_BYTES {
        return Err(format!("release UKI exceeds {MAX_UKI_BYTES} bytes"));
    }
    let manifest = parse_release_manifest(sums)?;
    for marker in ["UNSIGNED-SIGNING-INPUT", "DEVELOPMENT-ONLY-UNSIGNED"] {
        if manifest.get(marker).is_some() {
            return Err(format!("release contains refusal marker {marker}"));
        }
    }
    let security_hash = manifest
        .get(RELEASE_SECURITY_FILE)
        .ok_or_else(|| format!("{RELEASE_SECURITY_FILE} is not in SHA256SUMS"))?;
    if hex_sha256(security_bytes) != security_hash {
        return Err(format!("{RELEASE_SECURITY_FILE} does not match SHA256SUMS"));
    }
    let security: ReleaseSecurity = serde_json::from_slice(security_bytes)
        .map_err(|error| format!("{RELEASE_SECURITY_FILE}: {error}"))?;
    if serde_json::to_vec(&security).map_err(|error| error.to_string())? != security_bytes {
        return Err(format!(
            "{RELEASE_SECURITY_FILE} is not canonical compact JSON"
        ));
    }
    validate_metadata(&manifest, &security, requested_version)?;
    if hex_sha256(uki) != security.uki_sha256 {
        return Err("release UKI content does not match its signed manifest hash".into());
    }

    let anchors = Certificate::load_pem_chain(secure_boot_certificate)
        .map_err(|error| format!("invalid Secure Boot certificate: {error}"))?;
    let [anchor] = anchors.as_slice() else {
        return Err("Secure Boot certificate file must contain exactly one certificate".into());
    };
    let anchor_der = anchor
        .to_der()
        .map_err(|error| format!("encoding Secure Boot certificate: {error}"))?;
    if hex_sha256(&anchor_der) != security.secure_boot_certificate_sha256 {
        return Err("release names a different Secure Boot certificate".into());
    }
    let pcr_key_text =
        std::str::from_utf8(pcr_public_key).map_err(|_| "PCR public key is not UTF-8 PEM")?;
    let pcr_key = rsa::PublicKey::from_public_key_pem(pcr_key_text)
        .map_err(|error| format!("invalid PCR public key: {error}"))?;
    validate_rsa_key(&pcr_key, "PCR public key")?;
    let pcr_key_der = pcr_key
        .to_public_key_der()
        .map_err(|error| format!("encoding PCR public key: {error}"))?;
    if hex_sha256(pcr_key_der.as_bytes()) != security.pcr_public_key_sha256 {
        return Err("release names a different PCR public key".into());
    }

    match FileKind::parse(uki).map_err(|error| format!("release UKI is not PE/COFF: {error}"))? {
        FileKind::Pe32 => verify_pe(
            &PeFile32::parse(uki).map_err(|error| format!("invalid PE32 UKI: {error}"))?,
            anchor,
            &pcr_key,
            &security,
            expected_arch,
        )?,
        FileKind::Pe64 => verify_pe(
            &PeFile64::parse(uki).map_err(|error| format!("invalid PE32+ UKI: {error}"))?,
            anchor,
            &pcr_key,
            &security,
            expected_arch,
        )?,
        _ => return Err("release UKI is not a PE/COFF image".into()),
    }
    Ok(security)
}

fn validate_metadata(
    manifest: &ReleaseManifest,
    security: &ReleaseSecurity,
    requested_version: Option<&str>,
) -> Result<(), String> {
    if security.format != 3 || !security.secure_boot {
        return Err("release does not require verified Secure Boot".into());
    }
    if security.epoch == 0 || security.epoch > MAX_PCRSIG_EPOCHS as u64 {
        return Err(format!(
            "release PCR policy epoch must be between 1 and {MAX_PCRSIG_EPOCHS}"
        ));
    }
    if security.generation == 0 || security.generation > MAX_RELEASE_GENERATION {
        return Err(format!(
            "release generation must be between 1 and {MAX_RELEASE_GENERATION}"
        ));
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
    validate_version(&security.version)?;
    let expected_uki = format!("anastro_{}.efi", security.version);
    if security.uki != expected_uki {
        return Err("release security metadata names the wrong UKI".into());
    }
    let hash = manifest
        .get(&security.uki)
        .ok_or("release UKI is not in SHA256SUMS")?;
    if security.uki_sha256 != hash
        || !valid_sha256(&security.uki_sha256)
        || !valid_sha256(&security.secure_boot_certificate_sha256)
        || !valid_sha256(&security.pcr_public_key_sha256)
    {
        return Err("release security metadata does not bind verified artifact hashes".into());
    }
    if !matches!(security.architecture.as_str(), "aarch64" | "x86_64") {
        return Err("release security metadata has an unsupported architecture".into());
    }
    Ok(())
}

fn validate_version(version: &str) -> Result<(), String> {
    let bytes = version.as_bytes();
    if bytes.is_empty()
        || bytes.len() > 128
        || !version.is_ascii()
        || !bytes[0].is_ascii_alphanumeric()
        || !bytes[bytes.len() - 1].is_ascii_alphanumeric()
        || !bytes
            .iter()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'+'))
        || version.split('.').any(str::is_empty)
        || version.bytes().filter(|byte| *byte == b'+').count() > 1
    {
        return Err("release security metadata has an invalid version".into());
    }
    Ok(())
}

/// Parse the release identity from the measured `.osrel` PE section. The
/// three Anastro assignments are unique and use the same canonical encoding
/// as NixOS' os-release generator: an alphanumeric version is unquoted, a
/// version containing `.`, `-`, or `+` is double-quoted, and the two integers
/// are unquoted base-10 without leading zeroes.
fn parse_uki_release_identity(osrel: &[u8]) -> Result<UkiReleaseIdentity, String> {
    if osrel.len() > MAX_OSREL_BYTES {
        return Err(format!(
            "release UKI .osrel exceeds its {MAX_OSREL_BYTES}-byte limit"
        ));
    }
    let text = std::str::from_utf8(osrel).map_err(|_| "release UKI .osrel is not UTF-8")?;
    if !text.ends_with('\n') || text.contains('\r') || text.contains('\0') {
        return Err("release UKI .osrel does not use canonical LF-terminated lines".into());
    }

    let mut version = None;
    let mut epoch = None;
    let mut generation = None;
    for (line_number, line) in text.lines().enumerate() {
        let Some((name, value)) = line.split_once('=') else {
            continue;
        };
        let target = match name {
            RELEASE_VERSION_FIELD => &mut version,
            RELEASE_EPOCH_FIELD => &mut epoch,
            RELEASE_GENERATION_FIELD => &mut generation,
            _ => continue,
        };
        if target.replace(value).is_some() {
            return Err(format!("release UKI .osrel has duplicate {name} fields"));
        }
        if value.is_empty() {
            return Err(format!(
                "release UKI .osrel line {} has an empty {name} value",
                line_number + 1
            ));
        }
    }

    let version =
        version.ok_or_else(|| format!("release UKI .osrel is missing {RELEASE_VERSION_FIELD}"))?;
    let decoded_version =
        if version.len() >= 2 && version.starts_with('"') && version.ends_with('"') {
            &version[1..version.len() - 1]
        } else {
            version
        };
    validate_version(decoded_version)
        .map_err(|_| format!("release UKI .osrel has malformed {RELEASE_VERSION_FIELD}"))?;
    let canonical_version = if decoded_version
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric())
    {
        decoded_version.to_owned()
    } else {
        format!("\"{decoded_version}\"")
    };
    if version != canonical_version {
        return Err(format!(
            "release UKI .osrel {RELEASE_VERSION_FIELD} is not canonically encoded"
        ));
    }

    let parse_number = |field: &str, value: Option<&str>, maximum: u64| {
        let value = value.ok_or_else(|| format!("release UKI .osrel is missing {field}"))?;
        if !value.bytes().all(|byte| byte.is_ascii_digit()) {
            return Err(format!("release UKI .osrel has malformed {field}"));
        }
        let parsed: u64 = value
            .parse()
            .map_err(|_| format!("release UKI .osrel has overflowing {field}"))?;
        if parsed == 0 || parsed > maximum {
            return Err(format!(
                "release UKI .osrel {field} must be between 1 and {maximum}"
            ));
        }
        if value != parsed.to_string() {
            return Err(format!(
                "release UKI .osrel {field} is not canonically encoded"
            ));
        }
        Ok(parsed)
    };

    Ok(UkiReleaseIdentity {
        version: decoded_version.to_owned(),
        epoch: parse_number(RELEASE_EPOCH_FIELD, epoch, MAX_PCRSIG_EPOCHS as u64)?,
        generation: parse_number(RELEASE_GENERATION_FIELD, generation, MAX_RELEASE_GENERATION)?,
    })
}

pub(crate) fn validate_rsa_key(key: &rsa::PublicKey, name: &str) -> Result<(), String> {
    if !(MIN_RSA_BYTES..=MAX_RSA_BYTES).contains(&key.size()) {
        return Err(format!(
            "{name} must be an RSA key between {} and {} bits",
            MIN_RSA_BYTES * 8,
            MAX_RSA_BYTES * 8
        ));
    }
    Ok(())
}

fn validate_pe_layout<I: ImageNtHeaders>(pe: &PeFile<'_, I>) -> Result<(), String> {
    let data = pe.data();
    let nt_headers = pe.nt_headers();
    if !nt_headers.is_type_64() {
        return Err("release UKI must use the PE32+ optional header".into());
    }
    let optional = nt_headers.optional_header();
    if optional.subsystem() != IMAGE_SUBSYSTEM_EFI_APPLICATION {
        return Err("release UKI is not an EFI application".into());
    }
    let characteristics = nt_headers.file_header().characteristics.get(LittleEndian);
    if characteristics & IMAGE_FILE_EXECUTABLE_IMAGE == 0 || characteristics & IMAGE_FILE_DLL != 0 {
        return Err("release UKI has invalid PE executable characteristics".into());
    }

    let sections = pe.section_table();
    if sections.is_empty() || sections.len() > MAX_PE_SECTIONS {
        return Err(format!(
            "release UKI must have between 1 and {MAX_PE_SECTIONS} sections"
        ));
    }
    let size_of_headers = optional.size_of_headers() as usize;
    let section_table_end = (pe.dos_header().nt_headers_offset() as usize)
        .checked_add(4 + 20)
        .and_then(|offset| {
            offset.checked_add(
                nt_headers
                    .file_header()
                    .size_of_optional_header
                    .get(LittleEndian) as usize,
            )
        })
        .and_then(|offset| offset.checked_add(sections.len() * 40))
        .ok_or("release UKI header offsets overflow")?;
    if size_of_headers < section_table_end || size_of_headers > data.len() {
        return Err("release UKI has an invalid PE header size".into());
    }

    let file_alignment = optional.file_alignment() as usize;
    let section_alignment = optional.section_alignment() as usize;
    if !file_alignment.is_power_of_two()
        || !(512..=64 << 10).contains(&file_alignment)
        || !section_alignment.is_power_of_two()
        || section_alignment < file_alignment
        || !size_of_headers.is_multiple_of(file_alignment)
    {
        return Err("release UKI has invalid PE section alignment".into());
    }

    let mut raw_ranges = Vec::with_capacity(sections.len());
    let mut virtual_ranges = Vec::with_capacity(sections.len());
    for section in sections.iter() {
        let raw_start = section.pointer_to_raw_data.get(LittleEndian) as usize;
        let raw_size = section.size_of_raw_data.get(LittleEndian) as usize;
        if raw_size != 0 {
            let raw_end = raw_start
                .checked_add(raw_size)
                .filter(|end| *end <= data.len())
                .ok_or("release UKI has an out-of-bounds PE section")?;
            if raw_start < size_of_headers
                || !raw_start.is_multiple_of(file_alignment)
                || !raw_size.is_multiple_of(file_alignment)
            {
                return Err("release UKI has a misaligned PE section".into());
            }
            raw_ranges.push((raw_start, raw_end));
        }

        let virtual_start = section.virtual_address.get(LittleEndian) as usize;
        // The loader maps VirtualSize bytes. File-alignment padding in
        // SizeOfRawData is not part of the in-memory section and may extend
        // past SizeOfImage for the last section of a ukify-built image.
        let virtual_size = section.virtual_size.get(LittleEndian) as usize;
        if virtual_size != 0 {
            let virtual_end = virtual_start
                .checked_add(virtual_size)
                .filter(|end| *end <= optional.size_of_image() as usize)
                .ok_or("release UKI has an out-of-bounds virtual PE section")?;
            if virtual_start == 0 || !virtual_start.is_multiple_of(section_alignment) {
                return Err("release UKI has a misaligned virtual PE section".into());
            }
            virtual_ranges.push((virtual_start, virtual_end));
        }
    }
    raw_ranges.sort_unstable();
    virtual_ranges.sort_unstable();
    if raw_ranges.is_empty() {
        return Err("release UKI has no file-backed PE sections".into());
    }
    let mut raw_end = size_of_headers;
    for (start, end) in raw_ranges {
        if start != raw_end {
            return Err("release UKI has overlapping or non-contiguous PE sections".into());
        }
        raw_end = end;
    }
    let mut virtual_end = 0;
    for (start, end) in virtual_ranges {
        if start < virtual_end {
            return Err("release UKI has overlapping virtual PE sections".into());
        }
        virtual_end = end;
    }

    let certificate_range = pe
        .certificate_table_range()
        .map_err(|_| "release UKI has an invalid Authenticode certificate table")?
        .ok_or("release UKI is not Authenticode signed")?;
    let certificate_size = certificate_range
        .end
        .checked_sub(certificate_range.start)
        .ok_or("release UKI has an invalid Authenticode certificate table")?;
    if certificate_range.start != raw_end
        || !certificate_range.start.is_multiple_of(8)
        || certificate_range.end != data.len()
        || certificate_size == 0
        || certificate_size > MAX_AUTHENTICODE_BYTES
    {
        return Err(
            "release UKI has an overlapping, oversized, or trailing Authenticode table".into(),
        );
    }
    Ok(())
}

fn uki_sections<'a, I: ImageNtHeaders>(
    pe: &PeFile<'a, I>,
) -> Result<BTreeMap<String, &'a [u8]>, String> {
    let mut found = BTreeMap::new();
    let data = pe.data();
    for (header, section) in pe.section_table().iter().zip(pe.sections()) {
        let name = section
            .name()
            .map_err(|error| format!("reading PE section name: {error}"))?;
        if !SYSTEMD_UNIFIED_SECTIONS.contains(&name) {
            continue;
        }
        if !ANASTRO_UKI_SECTIONS.contains(&name) {
            return Err(format!(
                "release UKI contains unsupported measured section {name}"
            ));
        }
        let virtual_size = header.virtual_size.get(LittleEndian) as usize;
        let raw_size = header.size_of_raw_data.get(LittleEndian) as usize;
        let raw_start = header.pointer_to_raw_data.get(LittleEndian) as usize;
        if virtual_size == 0 || raw_size < virtual_size {
            return Err(format!(
                "release UKI {name} section is empty or not fully file-backed"
            ));
        }
        let raw_end = raw_start
            .checked_add(raw_size)
            .filter(|end| *end <= data.len())
            .ok_or_else(|| format!("release UKI {name} section is out of bounds"))?;
        let memory_end = raw_start
            .checked_add(virtual_size)
            .ok_or_else(|| format!("release UKI {name} section size overflows"))?;
        if data[memory_end..raw_end].iter().any(|byte| *byte != 0) {
            return Err(format!(
                "release UKI {name} section has nonzero data outside its measured size"
            ));
        }
        if found
            .insert(name.to_owned(), &data[raw_start..memory_end])
            .is_some()
        {
            return Err(format!("release UKI has duplicate {name} sections"));
        }
    }
    for wanted in ANASTRO_UKI_SECTIONS {
        if !found.contains_key(wanted) {
            return Err(format!("release UKI has no {wanted} section"));
        }
    }
    Ok(found)
}

fn verify_pe<I: ImageNtHeaders>(
    pe: &PeFile<'_, I>,
    anchor: &Certificate,
    pcr_key: &rsa::PublicKey,
    security: &ReleaseSecurity,
    expected_arch: Option<&str>,
) -> Result<(), String> {
    validate_pe_layout(pe)?;
    let architecture = match pe.architecture() {
        Architecture::Aarch64 => "aarch64",
        Architecture::X86_64 => "x86_64",
        other => {
            return Err(format!(
                "release UKI has unsupported architecture {other:?}"
            ));
        }
    };
    if architecture != security.architecture {
        return Err("release UKI architecture does not match its signed metadata".into());
    }
    if expected_arch.is_some_and(|expected| expected != architecture) {
        return Err(format!(
            "release UKI architecture {architecture} does not match node architecture {}",
            expected_arch.expect("checked")
        ));
    }

    let sections = uki_sections(pe)?;
    let identity = parse_uki_release_identity(sections[".osrel"])?;
    if identity.version != security.version
        || identity.epoch != security.epoch
        || identity.generation != security.generation
    {
        return Err("release UKI .osrel identity does not match ANASTRO-SECURITY.json".into());
    }
    let pcrsig = sections[".pcrsig"];
    let embedded_pcr_key = sections[".pcrpkey"];
    let embedded_pcr_key = std::str::from_utf8(embedded_pcr_key)
        .map_err(|_| "release UKI .pcrpkey is not UTF-8 PEM")?;
    let embedded_pcr_key = rsa::PublicKey::from_public_key_pem(embedded_pcr_key)
        .map_err(|error| format!("invalid release UKI .pcrpkey: {error}"))?;
    if embedded_pcr_key != *pcr_key {
        return Err("release UKI embeds a different PCR public key".into());
    }
    let expected_policies = derive_pcr_policies(&sections);
    verify_pcrsig(pcrsig, pcr_key, security, &expected_policies)?;
    // Authenticode covers `.osrel`, and systemd-stub measures it into the PCR
    // 11 policies checked above. No parsed identity is admitted until both
    // checks have authenticated the containing UKI.
    verify_authenticode(pe, anchor)
}

fn verify_authenticode<I: ImageNtHeaders>(
    pe: &PeFile<'_, I>,
    anchor: &Certificate,
) -> Result<(), String> {
    let now = SystemTime::now();
    validate_certificate_time(anchor, now)?;
    let mut certificates = AttributeCertificateIterator::new(pe)
        .map_err(|error| format!("malformed Authenticode certificate table: {error}"))?
        .ok_or("release UKI is not Authenticode signed")?;
    let certificate = certificates
        .next()
        .ok_or("release UKI has an empty Authenticode certificate table")?
        .map_err(|error| format!("malformed Authenticode certificate: {error}"))?;
    if certificates.next().is_some() {
        return Err("release UKI has multiple Authenticode signatures".into());
    }
    let signer = strict_authenticode_signer(certificate.data)?;
    let signature = certificate
        .get_authenticode_signature()
        .map_err(|error| format!("malformed Authenticode signature: {error}"))?;
    if signer.to_der().map_err(|error| error.to_string())?
        != anchor.to_der().map_err(|error| error.to_string())?
    {
        return Err("Authenticode signer is not the configured Secure Boot certificate".into());
    }

    let signer_info = signature.signer_info();
    let cms::signed_data::SignerIdentifier::IssuerAndSerialNumber(sid) = &signer_info.sid else {
        return Err("Authenticode signer uses an unsupported identifier".into());
    };
    if sid.issuer != anchor.tbs_certificate.issuer
        || sid.serial_number != anchor.tbs_certificate.serial_number
    {
        return Err("Authenticode signer identifier does not match its certificate".into());
    }
    if !algorithm_is_sha256(
        &signer_info.digest_alg.oid,
        signer_info.digest_alg.parameters.as_ref(),
    ) || !matches!(
        signer_info.signature_algorithm.oid.to_string().as_str(),
        "1.2.840.113549.1.1.1" | "1.2.840.113549.1.1.11"
    ) || !null_or_absent(signer_info.signature_algorithm.parameters.as_ref())
    {
        return Err("Authenticode signature must use RSA with SHA-256".into());
    }
    if !algorithm_is_sha256(
        &signature.digest_algorithm().oid,
        signature.digest_algorithm().parameters.as_ref(),
    ) {
        return Err("Authenticode image digest must use SHA-256".into());
    }
    let mut actual_digest = Sha256::new();
    authenticode_digest(pe, &mut actual_digest)
        .map_err(|_| "could not compute Authenticode image digest")?;
    if &actual_digest.finalize()[..] != signature.digest() {
        return Err("Authenticode image digest does not match the UKI".into());
    }

    let attrs = signer_info
        .signed_attrs
        .as_ref()
        .ok_or("Authenticode signature has no signed attributes")?;
    let mut attribute_oids = BTreeSet::new();
    for attribute in attrs.iter() {
        if !attribute_oids.insert(attribute.oid) || attribute.values.len() != 1 {
            return Err("Authenticode signature has duplicate or multi-valued attributes".into());
        }
    }
    let content = signature
        .encapsulated_content()
        .ok_or("Authenticode signature has no encapsulated content")?;
    let message_digest = one_attribute(attrs, "1.2.840.113549.1.9.4")?
        .decode_as::<OctetString>()
        .map_err(|error| format!("malformed Authenticode messageDigest: {error}"))?;
    if message_digest.as_bytes() != &Sha256::digest(content)[..] {
        return Err("Authenticode signed content digest does not match".into());
    }
    let content_type = one_attribute(attrs, "1.2.840.113549.1.9.3")?
        .decode_as::<ObjectIdentifier>()
        .map_err(|error| format!("malformed Authenticode contentType: {error}"))?;
    if content_type != authenticode::SPC_INDIRECT_DATA_OBJID {
        return Err("Authenticode signed content type is wrong".into());
    }

    let public_key_bytes = anchor
        .tbs_certificate
        .subject_public_key_info
        .subject_public_key
        .as_bytes()
        .ok_or("Secure Boot certificate has a malformed public key")?;
    let public_key = rsa::PublicKey::from_pkcs1_der(public_key_bytes)
        .map_err(|error| format!("Secure Boot certificate has an invalid RSA key: {error}"))?;
    if anchor
        .tbs_certificate
        .subject_public_key_info
        .algorithm
        .oid
        .to_string()
        != "1.2.840.113549.1.1.1"
        || !null_or_absent(
            anchor
                .tbs_certificate
                .subject_public_key_info
                .algorithm
                .parameters
                .as_ref(),
        )
    {
        return Err("Secure Boot certificate must contain an RSA public key".into());
    }
    validate_rsa_key(&public_key, "Secure Boot certificate key")?;
    if signer_info.signature.as_bytes().len() != public_key.size() {
        return Err("Authenticode signature has the wrong RSA length".into());
    }
    let attrs_der = attrs
        .to_der()
        .map_err(|error| format!("encoding Authenticode signed attributes: {error}"))?;
    public_key
        .pkcs1v15_verify::<sha2_11::Sha256>(&attrs_der, signer_info.signature.as_bytes())
        .map_err(|_| "Authenticode cryptographic signature is invalid".into())
}

fn strict_authenticode_signer(data: &[u8]) -> Result<Certificate, String> {
    let content_info = cms::content_info::ContentInfo::from_der(data)
        .map_err(|error| format!("malformed or trailing Authenticode CMS data: {error}"))?;
    if content_info.content_type.to_string() != "1.2.840.113549.1.7.2" {
        return Err("Authenticode CMS content type is not SignedData".into());
    }
    let signed_data = content_info
        .content
        .decode_as::<cms::signed_data::SignedData>()
        .map_err(|error| format!("malformed Authenticode SignedData: {error}"))?;
    let certificates = signed_data
        .certificates
        .ok_or("Authenticode signature has no signer certificate")?;
    let choices = certificates.0.as_slice();
    let [choice] = choices else {
        return Err("Authenticode signature must contain exactly one signer certificate".into());
    };
    match choice {
        cms::cert::CertificateChoices::Certificate(certificate) => Ok(certificate.clone()),
        _ => Err("Authenticode signer certificate has an unsupported CMS type".into()),
    }
}

pub(crate) fn null_or_absent(parameters: Option<&der::Any>) -> bool {
    parameters.is_none_or(|parameters| parameters == &der::Any::null())
}

fn algorithm_is_sha256(oid: &ObjectIdentifier, parameters: Option<&der::Any>) -> bool {
    oid.to_string() == "2.16.840.1.101.3.4.2.1" && null_or_absent(parameters)
}

fn one_attribute<'a>(
    attrs: &'a cms::signed_data::SignedAttributes,
    oid: &str,
) -> Result<&'a der::Any, String> {
    let mut found = attrs.iter().filter(|attr| attr.oid.to_string() == oid);
    let attr = found
        .next()
        .ok_or_else(|| format!("Authenticode signature is missing attribute {oid}"))?;
    if found.next().is_some() || attr.values.len() != 1 {
        return Err(format!(
            "Authenticode signature has duplicate or multi-valued attribute {oid}"
        ));
    }
    Ok(attr.values.get(0).expect("one value"))
}

fn validate_certificate_time(anchor: &Certificate, now: SystemTime) -> Result<(), String> {
    let validity = &anchor.tbs_certificate.validity;
    if now < validity.not_before.to_system_time() || now > validity.not_after.to_system_time() {
        return Err("Secure Boot signing certificate is not currently valid".into());
    }
    Ok(())
}

/// Reproduce systemd 262's systemd-stub/systemd-measure PCR 11 ABI.
///
/// Each event extends the SHA-256 PCR with the SHA-256 digest of the event
/// bytes. Unified-section names include their terminating NUL; section data
/// and phase words do not. PolicyPCR uses the TPM wire encoding for a single
/// SHA-256 selection containing PCR 11.
fn derive_pcr_policies(sections: &BTreeMap<String, &[u8]>) -> Vec<[u8; 32]> {
    let mut kernel_pcr = [0_u8; 32];
    for name in SYSTEMD_UNIFIED_SECTIONS {
        if name == ".pcrsig" {
            continue;
        }
        let Some(data) = sections.get(name) else {
            continue;
        };
        let mut terminated_name = Vec::with_capacity(name.len() + 1);
        terminated_name.extend_from_slice(name.as_bytes());
        terminated_name.push(0);
        extend_pcr(&mut kernel_pcr, &Sha256::digest(&terminated_name));
        extend_pcr(&mut kernel_pcr, &Sha256::digest(data));
    }

    SYSTEMD_BOOT_PHASES
        .iter()
        .map(|phase| {
            let mut pcr = kernel_pcr;
            for word in phase.split(':').filter(|word| !word.is_empty()) {
                extend_pcr(&mut pcr, &Sha256::digest(word.as_bytes()));
            }
            policy_pcr_digest(&pcr)
        })
        .collect()
}

fn extend_pcr(pcr: &mut [u8; 32], event_digest: &[u8]) {
    let mut digest = Sha256::new();
    digest.update(*pcr);
    digest.update(event_digest);
    pcr.copy_from_slice(&digest.finalize());
}

fn policy_pcr_digest(pcr: &[u8; 32]) -> [u8; 32] {
    // TPM2_CC_PolicyPCR followed by TPML_PCR_SELECTION. TPM wire integers are
    // big-endian. The three-byte selector has bit 11 set in its second byte.
    const TPM2_CC_POLICY_PCR: u32 = 0x0000_017f;
    const TPM2_ALG_SHA256: u16 = 0x000b;
    let mut marshalled = Vec::with_capacity(4 + 4 + 2 + 1 + 3);
    marshalled.extend_from_slice(&TPM2_CC_POLICY_PCR.to_be_bytes());
    marshalled.extend_from_slice(&1_u32.to_be_bytes());
    marshalled.extend_from_slice(&TPM2_ALG_SHA256.to_be_bytes());
    marshalled.push(3);
    marshalled.extend_from_slice(&[0, 1 << (11 % 8), 0]);

    let pcr_values_digest = Sha256::digest(pcr);
    let mut digest = Sha256::new();
    digest.update([0_u8; 32]);
    digest.update(marshalled);
    digest.update(pcr_values_digest);
    digest.finalize().into()
}

fn verify_pcrsig(
    bytes: &[u8],
    pcr_key: &rsa::PublicKey,
    security: &ReleaseSecurity,
    expected_policies: &[[u8; 32]],
) -> Result<(), String> {
    if bytes.is_empty() || bytes.len() > MAX_PCRSIG_BYTES {
        return Err("release UKI has an empty or oversized .pcrsig section".into());
    }
    let policies: PcrSignatureBanks =
        serde_json::from_slice(bytes).map_err(|error| format!("invalid .pcrsig JSON: {error}"))?;
    let entries = policies.sha256;
    if entries.is_empty() || entries.len() > MAX_PCRSIG_ENTRIES {
        return Err(".pcrsig has no policies or too many policies".into());
    }
    let expected_entries = security
        .policy_refs
        .len()
        .checked_mul(expected_policies.len())
        .ok_or(".pcrsig policy count overflows")?;
    if entries.len() != expected_entries {
        return Err(".pcrsig does not contain the complete Anastro policy epoch set".into());
    }
    // systemd's pubkey_fingerprint() hashes the PKCS#1 RSAPublicKey DER, not
    // the SubjectPublicKeyInfo DER used by ANASTRO-SECURITY.json.
    let expected_fingerprint = hex_sha256(
        pcr_key
            .to_pkcs1_der()
            .map_err(|error| format!("encoding PCR public key fingerprint: {error}"))?
            .as_bytes(),
    );
    for (index, entry) in entries.iter().enumerate() {
        let expected_reference = &security.policy_refs[index / expected_policies.len()];
        let expected_policy = &expected_policies[index % expected_policies.len()];
        let reference = short_string(&entry.reference, "ref", 128)?;
        if reference != expected_reference {
            return Err(
                ".pcrsig policy epochs or boot phases are missing, extra, or out of order".into(),
            );
        }
        let policy = short_string(&entry.pol, "pol", 64)?;
        if !valid_sha256(policy) {
            return Err(".pcrsig policy digest is not SHA-256".into());
        }
        let fingerprint = short_string(&entry.pkfp, "pkfp", 64)?;
        if !fingerprint.eq_ignore_ascii_case(&expected_fingerprint) {
            return Err(".pcrsig was made for a different PCR public key".into());
        }
        let tbs_hex = short_string(&entry.tbs, "tbs", 8192)?;
        if tbs_hex.is_empty() || !tbs_hex.len().is_multiple_of(2) {
            return Err(".pcrsig signed payload has invalid hexadecimal encoding".into());
        }
        let tbs = data_encoding::HEXLOWER_PERMISSIVE
            .decode(tbs_hex.as_bytes())
            .map_err(|_| ".pcrsig signed payload has invalid hexadecimal encoding")?;
        let policy_bytes = data_encoding::HEXLOWER_PERMISSIVE
            .decode(policy.as_bytes())
            .map_err(|_| ".pcrsig policy digest has invalid hexadecimal encoding")?;
        if policy_bytes.as_slice() != expected_policy {
            return Err(
                ".pcrsig policy digest was not derived from this UKI and boot phase".into(),
            );
        }
        let reference_digest = Sha256::digest(reference.as_bytes());
        if tbs.len() != 64 || tbs[..32] != policy_bytes || tbs[32..] != reference_digest[..] {
            return Err(".pcrsig signed payload does not bind its policy and reference".into());
        }
        let sig_text = short_string(&entry.sig, "sig", 8192)?;
        let signature = base64::engine::general_purpose::STANDARD
            .decode(sig_text)
            .map_err(|_| ".pcrsig signature is not valid base64")?;
        if signature.len() != pcr_key.size() {
            return Err(".pcrsig signature has the wrong RSA length".into());
        }
        pcr_key
            .pkcs1v15_verify::<sha2_11::Sha256>(&tbs, &signature)
            .map_err(|_| ".pcrsig cryptographic signature is invalid")?;
        if entry.pcrs != [11] {
            return Err(".pcrsig policy is not for PCR 11".into());
        }
    }
    Ok(())
}

fn short_string<'a>(value: &'a str, name: &str, max: usize) -> Result<&'a str, String> {
    if value.len() > max {
        return Err(format!(".pcrsig policy {name} is oversized"));
    }
    Ok(value)
}

fn valid_sha256(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

/// The SHA-256 a release's `ANASTRO-SECURITY.json` names a Secure Boot
/// certificate by (one PEM certificate): over its DER.
pub fn secure_boot_certificate_sha256(pem: &[u8]) -> Result<String, String> {
    let anchors = Certificate::load_pem_chain(pem)
        .map_err(|error| format!("invalid Secure Boot certificate: {error}"))?;
    let [anchor] = anchors.as_slice() else {
        return Err("Secure Boot certificate file must contain exactly one certificate".into());
    };
    let der = anchor
        .to_der()
        .map_err(|error| format!("encoding Secure Boot certificate: {error}"))?;
    Ok(hex_sha256(&der))
}

/// The SHA-256 a release's `ANASTRO-SECURITY.json` names a PCR public key
/// (PEM) by: over its DER.
pub fn pcr_public_key_sha256(pem: &[u8]) -> Result<String, String> {
    let text = std::str::from_utf8(pem).map_err(|_| "PCR public key is not UTF-8 PEM")?;
    let key = rsa::PublicKey::from_public_key_pem(text)
        .map_err(|error| format!("invalid PCR public key: {error}"))?;
    let der = key
        .to_public_key_der()
        .map_err(|error| format!("encoding PCR public key: {error}"))?;
    Ok(hex_sha256(der.as_bytes()))
}

fn hex_sha256(bytes: &[u8]) -> String {
    data_encoding::HEXLOWER.encode(&Sha256::digest(bytes))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn trust_hashes_match_what_project_releases_name() {
        // v0.0.1's x86_64-ANASTRO-SECURITY.json names the project's keys so.
        assert_eq!(
            secure_boot_certificate_sha256(include_bytes!(
                "../../../nix/release/secureboot-public/db.crt"
            ))
            .unwrap(),
            "15c992ab24224b47009cade4cb08341febb664aa19e9f95937238ed97d647fee"
        );
        assert_eq!(
            pcr_public_key_sha256(include_bytes!(
                "../../../nix/release/secureboot-public/tpm2-pcr-public-key.pem"
            ))
            .unwrap(),
            "2ce55c5460d02e2d6ca085eaaf31cd8e9ce727dca7d7618044e425c8fc88b360"
        );
    }

    const UKI: &[u8] = include_bytes!("../tests/signed-uki-x86_64.efi");
    const ARM64_UKI: &[u8] = include_bytes!("../tests/signed-uki-aarch64.efi");
    const MALFORMED_OSREL_UKI: &[u8] =
        include_bytes!("../tests/signed-uki-x86_64-malformed-osrel.efi");
    const DUPLICATE_OSREL_UKI: &[u8] =
        include_bytes!("../tests/signed-uki-x86_64-duplicate-osrel.efi");
    const STALE_LINUX_UKI: &[u8] = include_bytes!("../tests/signed-uki-x86_64-stale-linux.efi");
    const STALE_PCRSIG_UKI: &[u8] = include_bytes!("../tests/signed-uki-x86_64-stale-pcrsig.efi");
    const ZERO_POLICY_UKI: &[u8] = include_bytes!("../tests/signed-uki-x86_64-zero-policy.efi");
    const DB_CERT: &[u8] = include_bytes!("../../../nix/dev/secureboot/public/db.crt");
    const PCR_KEY: &[u8] =
        include_bytes!("../../../nix/dev/secureboot/public/tpm2-pcr-public-key.pem");
    const OTHER_CERT: &[u8] = include_bytes!("../tests/untrusted-db.crt");
    const OTHER_PCR_KEY: &[u8] = include_bytes!("../tests/untrusted-pcr-public-key.pem");

    fn release_for_arch(
        uki: &[u8],
        cert: &[u8],
        pcr_key: &[u8],
        architecture: &str,
    ) -> (Vec<u8>, Vec<u8>) {
        let cert = Certificate::load_pem_chain(cert).unwrap().remove(0);
        let cert_hash = hex_sha256(&cert.to_der().unwrap());
        let pcr =
            rsa::PublicKey::from_public_key_pem(std::str::from_utf8(pcr_key).unwrap()).unwrap();
        let pcr_hash = hex_sha256(pcr.to_public_key_der().unwrap().as_bytes());
        let uki_hash = hex_sha256(uki);
        let security = format!(
            r#"{{"format":3,"version":"1","secure_boot":true,"pcrs":[7,11],"epoch":1,"generation":1,"policy_refs":["anastro-epoch-1"],"uki":"anastro_1.efi","uki_sha256":"{uki_hash}","architecture":"{architecture}","secure_boot_certificate_sha256":"{cert_hash}","pcr_public_key_sha256":"{pcr_hash}"}}"#
        )
        .into_bytes();
        let sums = format!(
            "{uki_hash}  anastro_1.efi\n{}  {RELEASE_SECURITY_FILE}\n",
            hex_sha256(&security)
        )
        .into_bytes();
        (sums, security)
    }

    fn release(uki: &[u8], cert: &[u8], pcr_key: &[u8]) -> (Vec<u8>, Vec<u8>) {
        release_for_arch(uki, cert, pcr_key, "x86_64")
    }

    fn reject(uki: &[u8], cert: &[u8]) -> String {
        let (sums, security) = release(uki, cert, PCR_KEY);
        validate_release_security(
            &sums,
            &security,
            uki,
            cert,
            PCR_KEY,
            Some("1"),
            Some("x86_64"),
        )
        .unwrap_err()
    }

    fn assert_fixture_signatures_valid(uki: &[u8]) {
        let pe = PeFile64::parse(uki).unwrap();
        let anchor = Certificate::load_pem_chain(DB_CERT).unwrap().remove(0);
        verify_authenticode(&pe, &anchor).unwrap();

        let sections = uki_sections(&pe).unwrap();
        let policies: PcrSignatureBanks = serde_json::from_slice(sections[".pcrsig"]).unwrap();
        let key =
            rsa::PublicKey::from_public_key_pem(std::str::from_utf8(PCR_KEY).unwrap()).unwrap();
        for entry in policies.sha256 {
            let tbs = data_encoding::HEXLOWER_PERMISSIVE
                .decode(entry.tbs.as_bytes())
                .unwrap();
            let signature = base64::engine::general_purpose::STANDARD
                .decode(entry.sig)
                .unwrap();
            key.pkcs1v15_verify::<sha2_11::Sha256>(&tbs, &signature)
                .unwrap();
        }
    }

    fn pe_header_offset(uki: &[u8]) -> usize {
        u32::from_le_bytes(uki[0x3c..0x40].try_into().unwrap()) as usize
    }

    fn section_header_offset(uki: &[u8], index: usize) -> usize {
        let pe = pe_header_offset(uki);
        let optional_size = u16::from_le_bytes(uki[pe + 20..pe + 22].try_into().unwrap()) as usize;
        pe + 24 + optional_size + index * 40
    }

    fn certificate_range(uki: &[u8]) -> std::ops::Range<usize> {
        PeFile64::parse(uki)
            .unwrap()
            .certificate_table_range()
            .unwrap()
            .unwrap()
    }

    fn replace_section(uki: &mut [u8], name: &[u8; 8], replacement: &[u8]) {
        let offset = uki
            .windows(name.len())
            .position(|window| window == name)
            .unwrap();
        let header = offset - (offset - section_header_offset(uki, 0)) % 40;
        let virtual_size = u32::from_le_bytes(uki[header + 8..header + 12].try_into().unwrap());
        let raw_offset =
            u32::from_le_bytes(uki[header + 20..header + 24].try_into().unwrap()) as usize;
        assert_eq!(replacement.len(), virtual_size as usize);
        uki[raw_offset..raw_offset + replacement.len()].copy_from_slice(replacement);
    }

    #[test]
    fn verifies_real_signed_uki() {
        let (sums, security) = release(UKI, DB_CERT, PCR_KEY);
        validate_release_security(
            &sums,
            &security,
            UKI,
            DB_CERT,
            PCR_KEY,
            Some("1"),
            Some("x86_64"),
        )
        .unwrap();

        let (sums, security) = release_for_arch(ARM64_UKI, DB_CERT, PCR_KEY, "aarch64");
        validate_release_security(
            &sums,
            &security,
            ARM64_UKI,
            DB_CERT,
            PCR_KEY,
            Some("1"),
            Some("aarch64"),
        )
        .unwrap();
    }

    #[test]
    fn signed_uki_release_identity_is_mandatory_unique_and_canonical() {
        assert_eq!(
            parse_uki_release_identity(
                b"ANASTRO_RELEASE_VERSION=\"1.2.3-rc.1+build.7\"\nANASTRO_RELEASE_EPOCH=256\nANASTRO_RELEASE_GENERATION=9223372036854775807\n"
            )
            .unwrap(),
            UkiReleaseIdentity {
                version: "1.2.3-rc.1+build.7".into(),
                epoch: 256,
                generation: MAX_RELEASE_GENERATION,
            }
        );

        let error = reject(MALFORMED_OSREL_UKI, DB_CERT);
        assert!(error.contains("not canonically encoded"), "{error}");

        let error = reject(DUPLICATE_OSREL_UKI, DB_CERT);
        assert!(error.contains("duplicate ANASTRO_RELEASE_EPOCH"), "{error}");

        for invalid in [
            b"ID=anastro\n".as_slice(),
            b"ANASTRO_RELEASE_VERSION=\"1\"\nANASTRO_RELEASE_EPOCH=1\nANASTRO_RELEASE_GENERATION=1\n",
            b"ANASTRO_RELEASE_VERSION=1\nANASTRO_RELEASE_EPOCH=0\nANASTRO_RELEASE_GENERATION=1\n",
            b"ANASTRO_RELEASE_VERSION=1\nANASTRO_RELEASE_EPOCH=1\nANASTRO_RELEASE_GENERATION=9223372036854775808\n",
            b"ANASTRO_RELEASE_VERSION=1\r\nANASTRO_RELEASE_EPOCH=1\r\nANASTRO_RELEASE_GENERATION=1\r\n",
        ] {
            assert!(parse_uki_release_identity(invalid).is_err());
        }
    }

    #[test]
    fn signed_uki_identity_rejects_relabelled_higher_generation() {
        let (sums, security) = release(UKI, DB_CERT, PCR_KEY);
        let mut security: ReleaseSecurity = serde_json::from_slice(&security).unwrap();
        security.generation = 2;
        let security = serde_json::to_vec(&security).unwrap();
        let manifest = parse_release_manifest(&sums).unwrap();
        let sums = manifest
            .entries()
            .map(|(name, hash)| {
                let hash = if name == RELEASE_SECURITY_FILE {
                    hex_sha256(&security)
                } else {
                    hash.to_owned()
                };
                format!("{hash}  {name}\n")
            })
            .collect::<String>();
        let error = validate_release_security(
            sums.as_bytes(),
            &security,
            UKI,
            DB_CERT,
            PCR_KEY,
            Some("1"),
            Some("x86_64"),
        )
        .unwrap_err();
        assert!(error.contains(".osrel identity does not match"), "{error}");
    }

    #[test]
    fn rust_policies_match_pinned_systemd_measure_for_both_architectures() {
        for uki in [UKI, ARM64_UKI] {
            let pe = PeFile64::parse(uki).unwrap();
            let sections = uki_sections(&pe).unwrap();
            let expected = derive_pcr_policies(&sections);
            let policies: PcrSignatureBanks = serde_json::from_slice(sections[".pcrsig"]).unwrap();
            assert_eq!(policies.sha256.len(), SYSTEMD_BOOT_PHASES.len());
            for (entry, policy) in policies.sha256.iter().zip(expected) {
                assert_eq!(
                    data_encoding::HEXLOWER_PERMISSIVE
                        .decode(entry.pol.as_bytes())
                        .unwrap(),
                    policy
                );
                let mut tbs = policy.to_vec();
                tbs.extend_from_slice(&Sha256::digest(entry.reference.as_bytes()));
                assert_eq!(
                    data_encoding::HEXLOWER_PERMISSIVE
                        .decode(entry.tbs.as_bytes())
                        .unwrap(),
                    tbs
                );
            }
        }
    }

    #[test]
    fn manifest_rejects_duplicate_names() {
        let hash = "0".repeat(64);
        let error = parse_release_manifest(
            format!("{hash}  image\n{}  image\n", "1".repeat(64)).as_bytes(),
        )
        .unwrap_err();
        assert!(error.contains("duplicate artifact"));
        assert!(parse_release_manifest(format!("{hash}  SHA256SUMS.sig\n").as_bytes()).is_err());
    }

    #[test]
    fn arbitrary_bytes_are_not_a_uki() {
        let (sums, security) = release(b"uki", DB_CERT, PCR_KEY);
        let error = validate_release_security(
            &sums,
            &security,
            b"uki",
            DB_CERT,
            PCR_KEY,
            Some("1"),
            Some("x86_64"),
        )
        .unwrap_err();
        assert!(error.contains("PE/COFF"), "{error}");
    }

    #[test]
    fn rejects_unsigned_pe() {
        let mut uki = UKI.to_vec();
        let pe = PeFile64::parse(uki.as_slice()).unwrap();
        let offsets = authenticode::PeTrait::offsets(&pe).unwrap();
        uki[offsets.security_data_dir..offsets.after_security_data_dir].fill(0);
        let error = reject(&uki, DB_CERT);
        assert!(error.contains("not Authenticode signed"), "{error}");
    }

    #[test]
    fn rejects_untrusted_authenticode_signer() {
        let error = reject(UKI, OTHER_CERT);
        assert!(
            error.contains("not the configured Secure Boot certificate"),
            "{error}"
        );
    }

    #[test]
    fn rejects_malformed_authenticode_signature() {
        let pe = PeFile64::parse(UKI).unwrap();
        let certificate = AttributeCertificateIterator::new(&pe)
            .unwrap()
            .unwrap()
            .next()
            .unwrap()
            .unwrap();
        let signature = certificate.get_authenticode_signature().unwrap();
        let needle = signature.signature();
        let offset = UKI
            .windows(needle.len())
            .position(|window| window == needle)
            .unwrap();
        let mut uki = UKI.to_vec();
        uki[offset] ^= 1;
        let error = reject(&uki, DB_CERT);
        assert!(
            error.contains("cryptographic signature is invalid"),
            "{error}"
        );
    }

    #[test]
    fn authenticode_hashes_headers_and_section_padding_but_excludes_checksum() {
        let pe = PeFile64::parse(UKI).unwrap();
        let offsets = pe.offsets().unwrap();

        let mut checksum_only = UKI.to_vec();
        checksum_only[offsets.check_sum..offsets.after_check_sum].fill(0xa5);
        let (sums, security) = release(&checksum_only, DB_CERT, PCR_KEY);
        validate_release_security(
            &sums,
            &security,
            &checksum_only,
            DB_CERT,
            PCR_KEY,
            Some("1"),
            Some("x86_64"),
        )
        .unwrap();

        let mut header = UKI.to_vec();
        let timestamp = pe_header_offset(&header) + 8;
        header[timestamp] ^= 1;
        let error = reject(&header, DB_CERT);
        assert!(error.contains("image digest does not match"), "{error}");

        let mut section_padding = UKI.to_vec();
        let first = section_header_offset(&section_padding, 0);
        let raw_start =
            u32::from_le_bytes(section_padding[first + 20..first + 24].try_into().unwrap())
                as usize;
        let raw_size =
            u32::from_le_bytes(section_padding[first + 16..first + 20].try_into().unwrap())
                as usize;
        section_padding[raw_start + raw_size - 1] ^= 1;
        let error = reject(&section_padding, DB_CERT);
        assert!(error.contains("image digest does not match"), "{error}");
    }

    #[test]
    fn rejects_certificate_table_ambiguity_and_trailing_data() {
        let range = certificate_range(UKI);

        let mut trailing_file_data = UKI.to_vec();
        trailing_file_data.extend_from_slice(&[0; 8]);
        let error = reject(&trailing_file_data, DB_CERT);
        assert!(error.contains("trailing Authenticode table"), "{error}");

        let mut trailing_cms_data = UKI.to_vec();
        trailing_cms_data.extend_from_slice(&[0; 8]);
        let certificate_length = u32::from_le_bytes(
            trailing_cms_data[range.start..range.start + 4]
                .try_into()
                .unwrap(),
        );
        trailing_cms_data[range.start..range.start + 4]
            .copy_from_slice(&(certificate_length + 8).to_le_bytes());
        let offsets = PeFile64::parse(UKI).unwrap().offsets().unwrap();
        let table_size = u32::from_le_bytes(
            trailing_cms_data[offsets.security_data_dir + 4..offsets.after_security_data_dir]
                .try_into()
                .unwrap(),
        );
        trailing_cms_data[offsets.security_data_dir + 4..offsets.after_security_data_dir]
            .copy_from_slice(&(table_size + 8).to_le_bytes());
        let error = reject(&trailing_cms_data, DB_CERT);
        assert!(error.contains("trailing Authenticode CMS data"), "{error}");

        let mut duplicate = UKI.to_vec();
        duplicate.extend_from_slice(&UKI[range.clone()]);
        duplicate[offsets.security_data_dir + 4..offsets.after_security_data_dir]
            .copy_from_slice(&((range.len() * 2) as u32).to_le_bytes());
        let error = reject(&duplicate, DB_CERT);
        assert!(
            error.contains("multiple Authenticode signatures"),
            "{error}"
        );
    }

    #[test]
    fn rejects_ambiguous_pe_section_layouts() {
        let mut overlap = UKI.to_vec();
        let second = section_header_offset(&overlap, 1);
        overlap[second + 20..second + 24].copy_from_slice(&512_u32.to_le_bytes());
        let error = reject(&overlap, DB_CERT);
        assert!(
            error.contains("overlapping or non-contiguous")
                || error.contains("misaligned PE section"),
            "{error}"
        );

        let mut too_many = UKI.to_vec();
        let pe = pe_header_offset(&too_many);
        too_many[pe + 6..pe + 8].copy_from_slice(&((MAX_PE_SECTIONS + 1) as u16).to_le_bytes());
        let error = reject(&too_many, DB_CERT);
        assert!(
            error.contains("sections") || error.contains("PE32+"),
            "{error}"
        );
    }

    #[test]
    fn rejects_missing_or_invalid_pcrsig() {
        let mut missing = UKI.to_vec();
        let offset = missing
            .windows(b".pcrsig".len())
            .position(|window| window == b".pcrsig")
            .unwrap();
        missing[offset..offset + 7].copy_from_slice(b".pcrbad");
        let error = reject(&missing, DB_CERT);
        assert!(error.contains("no .pcrsig section"), "{error}");

        let mut invalid = UKI.to_vec();
        let marker = b"4534c50d643a5697370c2218af853c3cf94e39843a3d7626601756481a37619f";
        let offset = invalid
            .windows(marker.len())
            .position(|window| window == marker)
            .unwrap();
        invalid[offset] = b'5';
        let error = reject(&invalid, DB_CERT);
        assert!(
            error.contains("does not bind its policy and reference"),
            "{error}"
        );

        let mut missing_pcrs = UKI.to_vec();
        let offset = missing_pcrs
            .windows(b"\"pcrs\"".len())
            .position(|window| window == b"\"pcrs\"")
            .unwrap();
        missing_pcrs[offset + 4] = b'x';
        let error = reject(&missing_pcrs, DB_CERT);
        assert!(error.contains("unknown field"), "{error}");
    }

    #[test]
    fn rejects_trusted_signed_stale_or_unrelated_pcr_policies() {
        for uki in [STALE_LINUX_UKI, STALE_PCRSIG_UKI, ZERO_POLICY_UKI] {
            let error = reject(uki, DB_CERT);
            assert!(
                error.contains("was not derived from this UKI and boot phase"),
                "{error}"
            );

            // Each regression artifact has valid trusted Authenticode and
            // valid PCR RSA signatures. Rejection is specifically the
            // policy-to-UKI binding.
            assert_fixture_signatures_valid(uki);
        }
    }

    #[test]
    fn rejects_missing_empty_or_duplicate_linux() {
        let name_offset = UKI
            .windows(b".linux\0\0".len())
            .position(|window| window == b".linux\0\0")
            .unwrap();

        let mut missing = UKI.to_vec();
        missing[name_offset..name_offset + 8].copy_from_slice(b".lbad\0\0\0");
        let error = reject(&missing, DB_CERT);
        assert!(error.contains("no .linux section"), "{error}");

        let mut empty = UKI.to_vec();
        let header = name_offset - (name_offset - section_header_offset(&empty, 0)) % 40;
        empty[header + 8..header + 12].fill(0);
        let error = reject(&empty, DB_CERT);
        assert!(error.contains(".linux section is empty"), "{error}");

        let mut duplicate = UKI.to_vec();
        let osrel = duplicate
            .windows(b".osrel\0\0".len())
            .position(|window| window == b".osrel\0\0")
            .unwrap();
        duplicate[osrel..osrel + 8].copy_from_slice(b".linux\0\0");
        let error = reject(&duplicate, DB_CERT);
        assert!(error.contains("duplicate .linux sections"), "{error}");
    }

    #[test]
    fn rejects_missing_duplicate_or_mismatched_pcr_key_sections() {
        let mut missing = UKI.to_vec();
        let offset = missing
            .windows(b".pcrpkey".len())
            .position(|window| window == b".pcrpkey")
            .unwrap();
        missing[offset..offset + 8].copy_from_slice(b".pcrbad\0");
        let error = reject(&missing, DB_CERT);
        assert!(error.contains("no .pcrpkey section"), "{error}");

        let mut duplicate = UKI.to_vec();
        let offset = duplicate
            .windows(b".pcrpkey".len())
            .position(|window| window == b".pcrpkey")
            .unwrap();
        duplicate[offset..offset + 8].copy_from_slice(b".pcrsig\0");
        let error = reject(&duplicate, DB_CERT);
        assert!(error.contains("duplicate .pcrsig sections"), "{error}");

        assert_eq!(PCR_KEY.len(), OTHER_PCR_KEY.len());
        let mut mismatched = UKI.to_vec();
        replace_section(&mut mismatched, b".pcrpkey", OTHER_PCR_KEY);
        let error = reject(&mismatched, DB_CERT);
        assert!(
            error.contains("embeds a different PCR public key"),
            "{error}"
        );
    }

    #[test]
    fn rejects_duplicate_or_unknown_pcrsig_fields() {
        let key =
            rsa::PublicKey::from_public_key_pem(std::str::from_utf8(PCR_KEY).unwrap()).unwrap();
        let metadata: ReleaseSecurity =
            serde_json::from_slice(&release(UKI, DB_CERT, PCR_KEY).1).unwrap();
        let pe = PeFile64::parse(UKI).unwrap();
        let sections = uki_sections(&pe).unwrap();
        let fixture = std::str::from_utf8(sections[".pcrsig"]).unwrap();

        let duplicate = fixture.replace(
            "\"ref\": \"anastro-epoch-1\"",
            "\"ref\": \"anastro-epoch-1\",\"ref\":\"anastro-epoch-1\"",
        );
        let expected = [[0_u8; 32]; SYSTEMD_BOOT_PHASES.len()];
        let error = verify_pcrsig(duplicate.as_bytes(), &key, &metadata, &expected).unwrap_err();
        assert!(error.contains("duplicate field"), "{error}");

        let unknown = fixture.replace("\"pcrs\":", "\"unknown\":0,\"pcrs\":");
        let error = verify_pcrsig(unknown.as_bytes(), &key, &metadata, &expected).unwrap_err();
        assert!(error.contains("unknown field"), "{error}");
    }

    #[test]
    fn rejects_incomplete_reordered_zero_and_wrong_bank_policy_sets() {
        let key =
            rsa::PublicKey::from_public_key_pem(std::str::from_utf8(PCR_KEY).unwrap()).unwrap();
        let metadata: ReleaseSecurity =
            serde_json::from_slice(&release(UKI, DB_CERT, PCR_KEY).1).unwrap();
        let pe = PeFile64::parse(UKI).unwrap();
        let sections = uki_sections(&pe).unwrap();
        let expected = derive_pcr_policies(&sections);
        let fixture = sections[".pcrsig"];
        let mut value: serde_json::Value = serde_json::from_slice(fixture).unwrap();

        value["sha256"].as_array_mut().unwrap().swap(0, 1);
        let error = verify_pcrsig(
            &serde_json::to_vec(&value).unwrap(),
            &key,
            &metadata,
            &expected,
        )
        .unwrap_err();
        assert!(error.contains("not derived"), "{error}");

        let mut value: serde_json::Value = serde_json::from_slice(fixture).unwrap();
        value["sha256"].as_array_mut().unwrap().pop();
        let error = verify_pcrsig(
            &serde_json::to_vec(&value).unwrap(),
            &key,
            &metadata,
            &expected,
        )
        .unwrap_err();
        assert!(
            error.contains("complete Anastro policy epoch set"),
            "{error}"
        );

        let mut value: serde_json::Value = serde_json::from_slice(fixture).unwrap();
        value["sha256"][0]["pol"] = serde_json::Value::String("0".repeat(64));
        let error = verify_pcrsig(
            &serde_json::to_vec(&value).unwrap(),
            &key,
            &metadata,
            &expected,
        )
        .unwrap_err();
        assert!(error.contains("not derived"), "{error}");

        let wrong_bank =
            std::str::from_utf8(fixture)
                .unwrap()
                .replacen("\"sha256\"", "\"sha384\"", 1);
        let error = verify_pcrsig(wrong_bank.as_bytes(), &key, &metadata, &expected).unwrap_err();
        assert!(
            error.contains("unknown field") || error.contains("missing field"),
            "{error}"
        );
    }

    #[test]
    fn rejects_extra_or_missing_policy_epochs() {
        let key =
            rsa::PublicKey::from_public_key_pem(std::str::from_utf8(PCR_KEY).unwrap()).unwrap();
        let pe = PeFile64::parse(UKI).unwrap();
        let sections = uki_sections(&pe).unwrap();
        let expected = derive_pcr_policies(&sections);
        let fixture = sections[".pcrsig"];
        let mut metadata: ReleaseSecurity =
            serde_json::from_slice(&release(UKI, DB_CERT, PCR_KEY).1).unwrap();

        metadata.epoch = 2;
        metadata.policy_refs.push("anastro-epoch-2".into());
        let error = verify_pcrsig(fixture, &key, &metadata, &expected).unwrap_err();
        assert!(
            error.contains("complete Anastro policy epoch set"),
            "{error}"
        );

        let mut value: serde_json::Value = serde_json::from_slice(fixture).unwrap();
        let extra = value["sha256"][0].clone();
        value["sha256"].as_array_mut().unwrap().push(extra);
        metadata.epoch = 1;
        metadata.policy_refs.truncate(1);
        let error = verify_pcrsig(
            &serde_json::to_vec(&value).unwrap(),
            &key,
            &metadata,
            &expected,
        )
        .unwrap_err();
        assert!(
            error.contains("complete Anastro policy epoch set"),
            "{error}"
        );
    }

    #[test]
    fn rejects_wrong_architecture() {
        let (sums, security) = release(UKI, DB_CERT, PCR_KEY);
        let error = validate_release_security(
            &sums,
            &security,
            UKI,
            DB_CERT,
            PCR_KEY,
            Some("1"),
            Some("aarch64"),
        )
        .unwrap_err();
        assert!(error.contains("node architecture aarch64"), "{error}");

        let (sums, security) = release_for_arch(ARM64_UKI, DB_CERT, PCR_KEY, "x86_64");
        let error = validate_release_security(
            &sums,
            &security,
            ARM64_UKI,
            DB_CERT,
            PCR_KEY,
            Some("1"),
            None,
        )
        .unwrap_err();
        assert!(error.contains("architecture does not match"), "{error}");
    }

    #[test]
    fn rejects_artifact_and_security_hash_mismatches() {
        let (sums, security) = release(UKI, DB_CERT, PCR_KEY);
        let mut uki = UKI.to_vec();
        uki[0] ^= 1;
        let error = validate_release_security(
            &sums,
            &security,
            &uki,
            DB_CERT,
            PCR_KEY,
            Some("1"),
            Some("x86_64"),
        )
        .unwrap_err();
        assert!(error.contains("content does not match"), "{error}");

        let mut security = security;
        security.push(b' ');
        let error = validate_release_security(
            &sums,
            &security,
            UKI,
            DB_CERT,
            PCR_KEY,
            Some("1"),
            Some("x86_64"),
        )
        .unwrap_err();
        assert!(error.contains("does not match SHA256SUMS"), "{error}");
    }

    #[test]
    fn rejects_expired_certificate() {
        let certificate = Certificate::load_pem_chain(DB_CERT).unwrap().remove(0);
        let before_validity = certificate
            .tbs_certificate
            .validity
            .not_before
            .to_system_time()
            .checked_sub(Duration::from_secs(1))
            .unwrap();
        let error = validate_certificate_time(&certificate, before_validity).unwrap_err();
        assert!(error.contains("not currently valid"));

        let after_expiry = certificate
            .tbs_certificate
            .validity
            .not_after
            .to_system_time()
            + Duration::from_secs(1);
        let error = validate_certificate_time(&certificate, after_expiry).unwrap_err();
        assert!(error.contains("not currently valid"));
    }

    #[test]
    fn rejects_malformed_and_oversized_inputs() {
        assert!(parse_release_manifest(b"not-a-manifest").is_err());
        assert!(parse_release_manifest(&vec![b' '; MAX_MANIFEST_BYTES + 1]).is_err());
        let hash = "0".repeat(64);
        let too_many: String = (0..=MAX_MANIFEST_ENTRIES)
            .map(|index| format!("{hash}  file-{index}\n"))
            .collect();
        assert!(parse_release_manifest(too_many.as_bytes()).is_err());

        let key =
            rsa::PublicKey::from_public_key_pem(std::str::from_utf8(PCR_KEY).unwrap()).unwrap();
        let metadata: ReleaseSecurity =
            serde_json::from_slice(&release(UKI, DB_CERT, PCR_KEY).1).unwrap();
        let error =
            verify_pcrsig(&vec![b' '; MAX_PCRSIG_BYTES + 1], &key, &metadata, &[]).unwrap_err();
        assert!(error.contains("oversized"));

        let (sums, security) = release(UKI, DB_CERT, PCR_KEY);
        assert!(
            validate_release_security(
                &sums,
                &vec![b' '; MAX_SECURITY_BYTES + 1],
                UKI,
                DB_CERT,
                PCR_KEY,
                Some("1"),
                Some("x86_64"),
            )
            .unwrap_err()
            .contains("byte limit")
        );

        let unbounded_epoch = String::from_utf8(security)
            .unwrap()
            .replace("\"epoch\":1", "\"epoch\":18446744073709551615");
        let metadata: ReleaseSecurity = serde_json::from_str(&unbounded_epoch).unwrap();
        let manifest = parse_release_manifest(&sums).unwrap();
        let error = validate_metadata(&manifest, &metadata, Some("1")).unwrap_err();
        assert!(error.contains("between 1 and"), "{error}");
    }

    #[test]
    fn generation_is_required_canonical_and_bounded() {
        let (sums, security) = release(UKI, DB_CERT, PCR_KEY);
        let text = String::from_utf8(security.clone()).unwrap();
        let manifest = parse_release_manifest(&sums).unwrap();

        for invalid in [
            text.replace("\"generation\":1,", ""),
            text.replace("\"generation\":1", "\"generation\":0"),
            text.replace("\"generation\":1", "\"generation\":9223372036854775808"),
            text.replace("\"generation\":1", "\"generation\":18446744073709551616"),
            text.replace("\"generation\":1", "\"generation\":1,\"generation\":2"),
        ] {
            let parsed = serde_json::from_str::<ReleaseSecurity>(&invalid);
            if let Ok(metadata) = parsed {
                assert!(validate_metadata(&manifest, &metadata, Some("1")).is_err());
            }
        }

        let maximum = text.replace(
            "\"generation\":1",
            &format!("\"generation\":{MAX_RELEASE_GENERATION}"),
        );
        let maximum: ReleaseSecurity = serde_json::from_str(&maximum).unwrap();
        validate_metadata(&manifest, &maximum, Some("1")).unwrap();

        let mut noncanonical = security;
        noncanonical.push(b'\n');
        let mut entries = manifest.entries;
        entries.insert(RELEASE_SECURITY_FILE.into(), hex_sha256(&noncanonical));
        let sums: String = entries
            .into_iter()
            .map(|(name, hash)| format!("{hash}  {name}\n"))
            .collect();
        let error = validate_release_security(
            sums.as_bytes(),
            &noncanonical,
            UKI,
            DB_CERT,
            PCR_KEY,
            Some("1"),
            Some("x86_64"),
        )
        .unwrap_err();
        assert!(error.contains("canonical compact JSON"), "{error}");
    }

    #[test]
    fn rejects_incomplete_security_policy() {
        let (sums, security) = release(UKI, DB_CERT, PCR_KEY);
        for invalid in [
            String::from_utf8(security.clone())
                .unwrap()
                .replace("\"secure_boot\":true", "\"secure_boot\":false"),
            String::from_utf8(security.clone())
                .unwrap()
                .replace("[7,11]", "[7]"),
            String::from_utf8(security.clone())
                .unwrap()
                .replace("\"format\":3", "\"format\":2"),
            String::from_utf8(security.clone())
                .unwrap()
                .replace("\"format\":3", "\"format\":3,\"format\":3"),
            String::from_utf8(security.clone())
                .unwrap()
                .replace("\"epoch\":1", "\"epoch\":257"),
        ] {
            let invalid = invalid.into_bytes();
            let mut manifest = parse_release_manifest(&sums).unwrap().entries;
            manifest.insert(RELEASE_SECURITY_FILE.into(), hex_sha256(&invalid));
            let sums: String = manifest
                .into_iter()
                .map(|(name, hash)| format!("{hash}  {name}\n"))
                .collect();
            assert!(
                validate_release_security(
                    sums.as_bytes(),
                    &invalid,
                    UKI,
                    DB_CERT,
                    PCR_KEY,
                    Some("1"),
                    Some("x86_64"),
                )
                .is_err()
            );
        }
    }
}
