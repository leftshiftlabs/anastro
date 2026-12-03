//! `[auth]` as `apid` runs it (§18.9): the longest API key, the bundle's
//! recovery key, and which local UI proxy origins a request may come from.

use std::path::Path;
use std::time::Duration;

use axum::http::{HeaderMap, StatusCode, header};
use serde::{Deserialize, Serialize};
use url::Url;

use crate::ApiError;

const LOCAL_PROXY_SUFFIX: &str = ".anastro.localhost";
const LOCAL_PROXY_NONCE_LEN: usize = 32;

/// Proof that the auth gate identified an enrolled device on this request.
/// Only the parent auth module can mint it.
#[derive(Clone, Copy)]
pub(crate) struct TrustedLocalUi(());

impl TrustedLocalUi {
    pub(super) fn enrolled_device() -> Self {
        Self(())
    }
}

pub(super) fn local_proxy_hostname(name: &str) -> bool {
    name.strip_suffix(LOCAL_PROXY_SUFFIX).is_some_and(|nonce| {
        nonce.len() == LOCAL_PROXY_NONCE_LEN
            && nonce
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    })
}

/// What `machined` renders for `apid` from `[auth]` and the bundle
/// (`ANASTRO_AUTH_CONFIG`).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AuthFile {
    /// `[auth] api_key_max_ttl`; 0: the default, 90 days.
    #[serde(default)]
    pub api_key_max_secs: u64,
    /// `auth/recovery_public_key`: what `anastroctl cluster recover` dials
    /// and signs with (§18.3).
    #[serde(default)]
    pub recovery_key: Option<String>,
    /// `auth/recovery_ml_dsa_key`: the fingerprint of the ML-DSA-65 key
    /// that signs recovery requests beside it (§4.4).
    #[serde(default)]
    pub recovery_ml_dsa_key: Option<String>,
}

impl AuthFile {
    pub fn from_config(cfg: &anastro_config::Config) -> Self {
        Self {
            api_key_max_secs: cfg.auth.api_key_max_ttl().as_secs(),
            recovery_key: None,
            recovery_ml_dsa_key: None,
        }
    }
}

/// `[auth]` settings.
pub struct AuthSettings {
    /// The longest API key (§18.4).
    pub api_key_max: Duration,
    /// The public half of `auth/recovery_key` (§18.3).
    pub recovery_key: Option<anastro_iroh_transport::EndpointId>,
    /// Its ML-DSA-65 key's fingerprint: a recovery request needs that key's
    /// signature too.
    pub recovery_ml_dsa_key: Option<anastro_pqsig::Fingerprint>,
}

/// `[auth] api_key_max_ttl`'s default.
pub const API_KEY_MAX: Duration = Duration::from_secs(90 * 86400);

impl Default for AuthSettings {
    fn default() -> Self {
        Self {
            api_key_max: API_KEY_MAX,
            recovery_key: None,
            recovery_ml_dsa_key: None,
        }
    }
}

impl AuthSettings {
    pub fn new(file: AuthFile) -> Self {
        Self {
            api_key_max: match file.api_key_max_secs {
                0 => API_KEY_MAX,
                s => Duration::from_secs(s),
            },
            recovery_key: file.recovery_key.as_deref().and_then(|k| {
                let bytes: [u8; 32] = data_encoding::HEXLOWER_PERMISSIVE
                    .decode(k.trim().as_bytes())
                    .ok()?
                    .try_into()
                    .ok()?;
                anastro_iroh_transport::EndpointId::from_bytes(&bytes).ok()
            }),
            recovery_ml_dsa_key: file
                .recovery_ml_dsa_key
                .as_deref()
                .and_then(|k| k.trim().parse().ok()),
        }
    }

    pub fn load(path: &Path) -> anyhow::Result<Self> {
        let text = std::fs::read_to_string(path)?;
        Ok(Self::new(serde_json::from_str(&text)?))
    }
}

/// The local UI proxy's origin a browser request came from:
/// `http://<nonce>.anastro.localhost:<port>`, which `anastroctl ui` and the
/// apps serve the UI at. It is trusted only when an enrolled device carried
/// the request, as those proxies do; a hostname that merely looks random
/// proves nothing.
pub(crate) fn local_ui_origin(
    headers: &HeaderMap,
    trusted: Option<TrustedLocalUi>,
) -> Result<Url, ApiError> {
    let raw_host = headers
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default();
    let host = raw_host.to_ascii_lowercase();
    let name = match host.rsplit_once(':') {
        Some((name, port)) if !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()) => name,
        _ => host.as_str(),
    };
    let exact_port = host.rsplit_once(':').is_some_and(|(_, port)| {
        port.parse::<u16>()
            .is_ok_and(|parsed| parsed != 0 && parsed.to_string() == port)
    });
    if trusted.is_none() || raw_host != host || !exact_port || !local_proxy_hostname(name) {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "open the UI with `anastroctl ui` or the desktop app",
        ));
    }
    let url = Url::parse(&format!("http://{host}"))
        .map_err(|_| ApiError::new(StatusCode::BAD_REQUEST, "unusable Host header"))?;
    let exact = url.as_str().strip_suffix('/').unwrap_or(url.as_str());
    if headers
        .get(header::ORIGIN)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|given| !given.eq_ignore_ascii_case(exact))
    {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "use the UI's exact origin",
        ));
    }
    Ok(url)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(host: &str) -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert(header::HOST, host.parse().unwrap());
        headers
    }

    fn trust() -> Option<TrustedLocalUi> {
        Some(TrustedLocalUi::enrolled_device())
    }

    #[test]
    fn a_random_local_proxy_origin_is_exact() {
        let host = "0123456789abcdef0123456789abcdef.anastro.localhost:49152";
        let url = local_ui_origin(&at(host), trust()).unwrap();
        assert_eq!(url.as_str(), format!("http://{host}/"));
    }

    #[test]
    fn local_proxy_origin_format_does_not_admit_arbitrary_localhost_names() {
        for host in [
            "0123456789abcdef0123456789abcdef.anastro.localhost",
            "0123456789abcdef0123456789abcdef.anastro.localhost:0",
            "0123456789abcdef0123456789abcdef.anastro.localhost:049152",
            "0123456789abcdef0123456789abcdef.anastro.localhost:65536",
            "0123456789abcdef0123456789abcdef.anastro.localhost.:49152",
            "%30%31%32%33%34%35%36%37%38%39abcdef0123456789abcdef.anastro.localhost:49152",
            "xn--0123456789abcdef0123456789abcdef.anastro.localhost:49152",
            "anastro.localhost:49152",
            "localhost:49152",
            "other.localhost:49152",
            "localhost.localdomain:49152",
            "ip6-localhost:49152",
            "127.0.0.1:49152",
            "127.1:49152",
            "[::1]:49152",
            "anastro-0123456789abcdef0123456789abcdef.localhost:49152",
            "0123456789abcdef.anastro.localhost:49152",
            "0123456789abcdef0123456789abcdef0.anastro.localhost:49152",
            "0123456789abcdef0123456789abcdeg.anastro.localhost:49152",
            "0123456789ABCDEF0123456789ABCDEF.anastro.localhost:49152",
            "0123456789abcdef0123456789abcdef.anastro.localhost.evil:49152",
            "x0123456789abcdef0123456789abcdef.anastro.localhost:49152",
            "attacker@0123456789abcdef0123456789abcdef.anastro.localhost:49152",
        ] {
            assert!(local_ui_origin(&at(host), trust()).is_err(), "{host}");
        }
    }

    #[test]
    fn a_local_proxy_origin_needs_an_authenticated_proxy() {
        let host = "0123456789abcdef0123456789abcdef.anastro.localhost:49152";
        assert!(local_ui_origin(&at(host), None).is_err());
    }

    #[test]
    fn local_proxy_origin_checks_the_exact_scheme_host_and_port() {
        let host = "0123456789abcdef0123456789abcdef.anastro.localhost:49152";
        let mut exact = at(host);
        exact.insert(header::ORIGIN, format!("http://{host}").parse().unwrap());
        assert!(local_ui_origin(&exact, trust()).is_ok());
        for origin in [
            "http://0123456789abcdef0123456789abcdef.anastro.localhost:49153",
            "https://0123456789abcdef0123456789abcdef.anastro.localhost:49152",
            "http://fedcba9876543210fedcba9876543210.anastro.localhost:49152",
            "http://0123456789abcdef0123456789abcdef.anastro.localhost",
            "null",
        ] {
            let mut headers = at(host);
            headers.insert(header::ORIGIN, origin.parse().unwrap());
            assert!(local_ui_origin(&headers, trust()).is_err(), "{origin}");
        }
    }
}
