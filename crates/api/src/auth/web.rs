//! `[auth]` as `apid` runs it (§18.2, §18.9): session lifetimes, step-up,
//! passkeys and OIDC providers, and the origins the UI is served from.

use std::net::IpAddr;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use anastro_db::sessions::Lifetimes;
use axum::http::{HeaderMap, StatusCode, header};
use serde::{Deserialize, Serialize};
use url::Url;
use webauthn_rs::{Webauthn, WebauthnBuilder};

use super::{access, oidc};
use crate::ApiError;

const LOCAL_PROXY_PREFIX: &str = "anastro-";
const LOCAL_PROXY_SUFFIX: &str = ".localhost";
const LOCAL_PROXY_NONCE_LEN: usize = 32;

pub(super) fn local_proxy_hostname(name: &str) -> bool {
    name.strip_prefix(LOCAL_PROXY_PREFIX)
        .and_then(|name| name.strip_suffix(LOCAL_PROXY_SUFFIX))
        .is_some_and(|nonce| {
            nonce.len() == LOCAL_PROXY_NONCE_LEN
                && nonce
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        })
}

/// What `machined` renders for `apid` from `[auth]`, `[api] ui_hostname`
/// and the OIDC client secrets (`ANASTRO_AUTH_CONFIG`).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AuthFile {
    pub passkeys: bool,
    pub session_idle_secs: u64,
    pub session_max_secs: u64,
    pub step_up_secs: u64,
    pub ui_hostname: Option<String>,
    #[serde(default)]
    pub oidc: Vec<oidc::ProviderConfig>,
    /// `[auth] api_token_max_ttl`; 0: the default, 90 days.
    #[serde(default)]
    pub api_token_max_secs: u64,
    /// Direct proxy addresses trusted to append `X-Forwarded-For`.
    #[serde(default)]
    pub trusted_proxies: Vec<IpAddr>,
    #[serde(default)]
    pub cloudflare_access: Option<access::AccessConfig>,
    /// `auth/recovery_public_key`: what `anastroctl cluster recover` signs with (§18.3).
    #[serde(default)]
    pub recovery_key: Option<String>,
}

impl AuthFile {
    pub fn from_config(
        cfg: &anastro_config::Config,
        secret: impl Fn(&str) -> anyhow::Result<String>,
    ) -> anyhow::Result<Self> {
        let auth = &cfg.auth;
        Ok(Self {
            passkeys: auth.passkeys,
            session_idle_secs: auth.session_idle().as_secs(),
            session_max_secs: auth.session_max().as_secs(),
            step_up_secs: auth.step_up().as_secs(),
            ui_hostname: cfg.api.ui_hostname.clone(),
            api_token_max_secs: auth.api_token_max_ttl().as_secs(),
            trusted_proxies: auth.trusted_proxies.clone(),
            cloudflare_access: match &auth.cloudflare_access {
                cf if cf.enabled => Some(access::AccessConfig {
                    issuer: format!("https://{}", cf.team_domain),
                    audience: match &cf.audience {
                        Some(a) => secret(a.path())?.trim().to_owned(),
                        None => anyhow::bail!("[auth.cloudflare_access] needs an audience"),
                    },
                }),
                _ => None,
            },
            recovery_key: None,
            oidc: auth
                .oidc
                .iter()
                .map(|p| {
                    Ok(oidc::ProviderConfig {
                        name: p.name.clone(),
                        issuer: p.issuer.clone(),
                        client_id: p.client_id.clone(),
                        client_secret: secret(p.client_secret.path())?.trim().to_owned(),
                        allowed_domains: p.allowed_domains.clone(),
                        org: p.org.clone(),
                        provision_role: p.auto_provision.as_ref().map(|a| a.role.clone()),
                        group_claim: p.group_claim.clone().unwrap_or_else(|| "groups".into()),
                        role_mappings: p
                            .role_mappings
                            .iter()
                            .map(|m| (m.group.clone(), m.role.clone()))
                            .collect(),
                        trust_email: p.trust_email,
                    })
                })
                .collect::<anyhow::Result<_>>()?,
        })
    }
}

/// Web sign-in settings.
pub struct WebAuth {
    pub lifetimes: Lifetimes,
    pub step_up: Duration,
    pub passkeys: bool,
    /// `[api] ui_hostname`: passkeys there are for it, and OIDC redirects
    /// back to it. `localhost` (for `anastroctl ui`) works besides.
    pub ui_hostname: Option<String>,
    pub oidc: Vec<Arc<oidc::Provider>>,
    /// The longest API token (§18.4).
    pub api_token_max: Duration,
    /// Direct peers whose `X-Forwarded-For` chain is trusted for rate limits.
    /// Forwarding headers from other peers never affect the source key.
    pub trusted_proxies: Vec<IpAddr>,
    /// Cloudflare Access, when the UI is behind it (§18.2).
    pub cloudflare_access: Option<Arc<access::Access>>,
    /// The public half of `auth/recovery_key` (§18.3).
    pub recovery_key: Option<anastro_iroh_transport::EndpointId>,
}

/// `[auth] api_token_max_ttl`'s default.
pub const API_TOKEN_MAX: Duration = Duration::from_secs(90 * 86400);

impl Default for WebAuth {
    fn default() -> Self {
        Self {
            lifetimes: Lifetimes::default(),
            step_up: Duration::from_secs(300),
            passkeys: true,
            ui_hostname: None,
            oidc: Vec::new(),
            api_token_max: API_TOKEN_MAX,
            trusted_proxies: Vec::new(),
            cloudflare_access: None,
            recovery_key: None,
        }
    }
}

impl WebAuth {
    pub fn new(file: AuthFile) -> Self {
        let secs = |s: u64| time::Duration::seconds(i64::try_from(s).unwrap_or(i64::MAX));
        Self {
            lifetimes: Lifetimes {
                idle: secs(file.session_idle_secs),
                max: secs(file.session_max_secs),
            },
            step_up: Duration::from_secs(file.step_up_secs),
            passkeys: file.passkeys,
            ui_hostname: file.ui_hostname,
            oidc: file
                .oidc
                .into_iter()
                .map(|c| Arc::new(oidc::Provider::new(c)))
                .collect(),
            api_token_max: match file.api_token_max_secs {
                0 => API_TOKEN_MAX,
                s => Duration::from_secs(s),
            },
            trusted_proxies: file.trusted_proxies,
            cloudflare_access: file
                .cloudflare_access
                .map(|c| Arc::new(access::Access::new(c))),
            recovery_key: file.recovery_key.as_deref().and_then(|k| {
                let bytes: [u8; 32] = data_encoding::HEXLOWER_PERMISSIVE
                    .decode(k.trim().as_bytes())
                    .ok()?
                    .try_into()
                    .ok()?;
                anastro_iroh_transport::EndpointId::from_bytes(&bytes).ok()
            }),
        }
    }

    pub fn load(path: &Path) -> anyhow::Result<Self> {
        let text = std::fs::read_to_string(path)?;
        Ok(Self::new(serde_json::from_str(&text)?))
    }

    pub fn provider(&self, name: &str) -> Option<&Arc<oidc::Provider>> {
        self.oidc.iter().find(|p| p.config.name == name)
    }

    /// The UI origin a browser request came from: the UI's hostname over
    /// HTTPS, `localhost`, or an anastroctl-generated hostname below
    /// `.localhost`. OIDC redirects to the exact origin. Random local proxy
    /// hostnames share the `localhost` passkey RP ID so passkeys survive proxy
    /// restarts.
    pub fn origin(&self, headers: &HeaderMap) -> Result<UiOrigin, ApiError> {
        let host = headers
            .get(header::HOST)
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default()
            .to_ascii_lowercase();
        let name = match host.rsplit_once(':') {
            Some((name, port)) if !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()) => {
                name
            }
            _ => host.as_str(),
        };
        let local_proxy = local_proxy_hostname(name);
        let url = if name == "localhost" || local_proxy {
            format!("http://{host}")
        } else if self.ui_hostname.as_deref() == Some(name) && name == host {
            format!("https://{host}")
        } else {
            let at = match &self.ui_hostname {
                Some(h) => format!("https://{h} or http://localhost"),
                None => "http://localhost (set [api] ui_hostname for another)".into(),
            };
            return Err(ApiError::new(
                StatusCode::BAD_REQUEST,
                format!("passkeys and OIDC sign-in work at {at}"),
            ));
        };
        let url = Url::parse(&url)
            .map_err(|_| ApiError::new(StatusCode::BAD_REQUEST, "unusable Host header"))?;
        Ok(UiOrigin {
            rp_id: if local_proxy { "localhost" } else { name }.to_owned(),
            url,
        })
    }

    /// Passkeys at `origin`.
    pub fn webauthn(&self, origin: &UiOrigin) -> Result<Webauthn, ApiError> {
        if !self.passkeys {
            return Err(ApiError::new(
                StatusCode::NOT_FOUND,
                "passkeys are off ([auth] passkeys)",
            ));
        }
        let localhost = origin.rp_id == "localhost";
        let mut base = origin.url.clone();
        if localhost {
            let _ = base.set_port(None);
        }
        let mut builder = WebauthnBuilder::new(&origin.rp_id, &base)
            .map_err(|_| ApiError::new(StatusCode::BAD_REQUEST, "no relying party here"))?
            .rp_name("Anastro")
            .allow_any_port(localhost);
        let https = Url::parse("https://localhost").expect("valid URL");
        if localhost {
            builder = builder.append_allowed_origin(&https);
        }
        builder.build().map_err(|e| {
            tracing::error!(error = %e, "building webauthn");
            ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, "passkeys unavailable")
        })
    }
}

/// Where the UI is, as the browser sees it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UiOrigin {
    /// The WebAuthn relying party ID: the hostname, or `localhost` for a
    /// randomized anastroctl proxy hostname.
    pub rp_id: String,
    /// The exact browser origin.
    pub url: Url,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(host: &str) -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert(header::HOST, host.parse().unwrap());
        headers
    }

    #[test]
    fn random_local_proxy_origins_keep_the_localhost_passkey_rp() {
        let auth = WebAuth::default();
        let host = "anastro-0123456789abcdef0123456789abcdef.localhost:49152";
        let origin = auth.origin(&at(host)).unwrap();
        assert_eq!(origin.rp_id, "localhost");
        assert_eq!(origin.url.as_str(), format!("http://{host}/"));
        assert!(auth.webauthn(&origin).is_ok());
    }

    #[test]
    fn local_proxy_origin_format_does_not_admit_arbitrary_localhost_names() {
        let auth = WebAuth::default();
        for host in [
            "other.localhost:49152",
            "anastro-0123456789abcdef.localhost:49152",
            "anastro-0123456789abcdef0123456789abcdef0.localhost:49152",
            "anastro-0123456789abcdef0123456789abcdeg.localhost:49152",
            "anastro-0123456789abcdef0123456789abcdef.localhost.evil:49152",
            "xanastro-0123456789abcdef0123456789abcdef.localhost:49152",
        ] {
            assert!(auth.origin(&at(host)).is_err(), "{host}");
        }
    }

    #[test]
    fn oidc_uses_the_exact_random_proxy_origin() {
        let auth = WebAuth::default();
        let host = "anastro-fedcba9876543210fedcba9876543210.localhost:54321";
        let origin = auth.origin(&at(host)).unwrap();
        assert_eq!(
            origin.url.join("/v1/auth/oidc/callback").unwrap().as_str(),
            format!("http://{host}/v1/auth/oidc/callback")
        );
    }
}
