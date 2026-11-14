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

const LOCAL_PROXY_SUFFIX: &str = ".anastro.localhost";
const LOCAL_PROXY_NONCE_LEN: usize = 32;
const LOCAL_PROXY_RP_ID: &str = "anastro.localhost";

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
    /// back to it. Local proxies use `anastro.localhost` for passkeys and
    /// redirect OIDC to their exact randomized origin, but only after an
    /// enrolled device authenticated the proxy request.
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

    /// The UI origin a browser request came from. The configured public UI is
    /// trusted by configuration. A randomized local origin is trusted only
    /// when an enrolled device carried the request, as the CLI and desktop
    /// proxies do. Local origins use the stable `anastro.localhost` passkey RP
    /// ID while keeping an exact randomized browser origin. A hostname that
    /// merely looks random proves nothing.
    pub(crate) fn origin_for(
        &self,
        headers: &HeaderMap,
        trusted_local_proxy: Option<TrustedLocalUi>,
    ) -> Result<UiOrigin, ApiError> {
        let raw_host = headers
            .get(header::HOST)
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default();
        let host = raw_host.to_ascii_lowercase();
        let name = match host.rsplit_once(':') {
            Some((name, port)) if !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()) => {
                name
            }
            _ => host.as_str(),
        };
        let exact_local_port = host.rsplit_once(':').is_some_and(|(_, port)| {
            port.parse::<u16>()
                .is_ok_and(|parsed| parsed != 0 && parsed.to_string() == port)
        });
        let local_proxy = trusted_local_proxy.is_some()
            && raw_host == host
            && exact_local_port
            && local_proxy_hostname(name);
        let url = if local_proxy {
            format!("http://{host}")
        } else if self.ui_hostname.as_deref() == Some(name) && name == host {
            format!("https://{host}")
        } else {
            let at = match &self.ui_hostname {
                Some(h) => format!("https://{h} or a trusted local UI proxy"),
                None => "a trusted local UI proxy (set [api] ui_hostname for HTTPS access)".into(),
            };
            return Err(ApiError::new(
                StatusCode::BAD_REQUEST,
                format!("passkeys and OIDC sign-in work at {at}"),
            ));
        };
        let url = Url::parse(&url)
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
        Ok(UiOrigin {
            rp_id: if local_proxy { LOCAL_PROXY_RP_ID } else { name }.to_owned(),
            url,
        })
    }

    /// The configured public HTTPS UI origin. Local UI origins need the
    /// explicit enrolled-device trust passed to [`Self::origin_for`].
    pub fn origin(&self, headers: &HeaderMap) -> Result<UiOrigin, ApiError> {
        self.origin_for(headers, None)
    }

    /// Whether a browser session cookie may authenticate this direct HTTP
    /// request. Local proxies authenticate upstream as devices and strip
    /// browser cookies, so sessions belong only to the configured HTTPS UI.
    pub fn accepts_session(&self, headers: &HeaderMap) -> bool {
        let Some(hostname) = self.ui_hostname.as_deref() else {
            return false;
        };
        let expected = format!("https://{hostname}");
        let Ok(configured) = Url::parse(&expected) else {
            return false;
        };
        // Keep configuration and request comparison textual as well as
        // structural. URL normalization must not turn a Unicode name, an
        // explicit default port, or another ambiguous spelling into the
        // configured browser origin.
        if configured.scheme() != "https"
            || configured.host_str() != Some(hostname)
            || configured.port().is_some()
            || configured.username() != ""
            || configured.password().is_some()
            || configured.path() != "/"
            || configured.query().is_some()
            || configured.fragment().is_some()
            || configured.as_str() != format!("{expected}/")
        {
            return false;
        }

        let mut hosts = headers.get_all(header::HOST).iter();
        let Some(host) = hosts.next().and_then(|value| value.to_str().ok()) else {
            return false;
        };
        if hosts.next().is_some() || host != hostname {
            return false;
        }

        let mut origins = headers.get_all(header::ORIGIN).iter();
        let Some(raw) = origins.next().and_then(|value| value.to_str().ok()) else {
            return false;
        };
        if origins.next().is_some() || raw != expected {
            return false;
        }
        let Ok(origin) = Url::parse(raw) else {
            return false;
        };
        origin.scheme() == "https"
            && origin.host_str() == Some(hostname)
            && origin.port().is_none()
            && origin.username().is_empty()
            && origin.password().is_none()
            && origin.path() == "/"
            && origin.query().is_none()
            && origin.fragment().is_none()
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
    /// The WebAuthn relying party ID: the hostname, or `anastro.localhost`
    /// for a randomized anastroctl proxy hostname.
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
    fn random_local_proxy_origins_share_a_valid_stable_passkey_rp() {
        let auth = WebAuth::default();
        let host = "0123456789abcdef0123456789abcdef.anastro.localhost:49152";
        let origin = auth
            .origin_for(&at(host), Some(TrustedLocalUi::enrolled_device()))
            .unwrap();
        assert_eq!(origin.rp_id, "anastro.localhost");
        assert_eq!(origin.url.as_str(), format!("http://{host}/"));
        assert!(auth.webauthn(&origin).is_ok());
    }

    #[test]
    fn local_proxy_origin_format_does_not_admit_arbitrary_localhost_names() {
        let auth = WebAuth::default();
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
            assert!(
                auth.origin_for(&at(host), Some(TrustedLocalUi::enrolled_device()))
                    .is_err(),
                "{host}"
            );
        }
    }

    #[test]
    fn random_local_proxy_origin_needs_an_authenticated_proxy() {
        let auth = WebAuth::default();
        let host = "0123456789abcdef0123456789abcdef.anastro.localhost:49152";
        assert!(auth.origin(&at(host)).is_err());
        assert!(!auth.accepts_session(&at(host)));
        assert!(auth.origin(&at("localhost:7443")).is_err());
        assert!(!auth.accepts_session(&at("localhost:7443")));
    }

    #[test]
    fn local_proxy_origin_checks_the_exact_scheme_host_and_port() {
        let auth = WebAuth::default();
        let host = "0123456789abcdef0123456789abcdef.anastro.localhost:49152";
        let trust = || Some(TrustedLocalUi::enrolled_device());

        let mut exact = at(host);
        exact.insert(header::ORIGIN, format!("http://{host}").parse().unwrap());
        assert!(auth.origin_for(&exact, trust()).is_ok());

        for origin in [
            "http://0123456789abcdef0123456789abcdef.anastro.localhost:49153",
            "https://0123456789abcdef0123456789abcdef.anastro.localhost:49152",
            "http://fedcba9876543210fedcba9876543210.anastro.localhost:49152",
            "http://0123456789abcdef0123456789abcdef.anastro.localhost",
            "null",
        ] {
            let mut headers = at(host);
            headers.insert(header::ORIGIN, origin.parse().unwrap());
            assert!(auth.origin_for(&headers, trust()).is_err(), "{origin}");
        }
    }

    #[test]
    fn sessions_belong_only_to_the_configured_https_origin() {
        let auth = WebAuth {
            ui_hostname: Some("ui.example.com".into()),
            ..Default::default()
        };
        assert!(!auth.accepts_session(&at("ui.example.com")));

        let mut same = at("ui.example.com");
        same.insert(header::ORIGIN, "https://ui.example.com".parse().unwrap());
        assert!(auth.accepts_session(&same));

        for origin in [
            "http://ui.example.com",
            "https://ui.example.com:443",
            "https://UI.EXAMPLE.COM",
            "https://ui.example.com.",
            "https://xn--ui-9la.example.com",
            "https://ui.example.com/",
            "https://ui.example.com/path",
            "https://ui.example.com?query",
            "https://user@ui.example.com",
            "https://[",
            "null",
            "https://ui.example.com, https://ui.example.com",
        ] {
            let mut headers = at("ui.example.com");
            headers.insert(header::ORIGIN, origin.parse().unwrap());
            assert!(!auth.accepts_session(&headers), "{origin}");
        }

        let mut duplicate = same.clone();
        duplicate.append(header::ORIGIN, "https://ui.example.com".parse().unwrap());
        assert!(!auth.accepts_session(&duplicate));

        let mut duplicate_host = same;
        duplicate_host.append(header::HOST, "ui.example.com".parse().unwrap());
        assert!(!auth.accepts_session(&duplicate_host));
    }

    #[test]
    fn oidc_uses_the_exact_random_proxy_origin() {
        let auth = WebAuth::default();
        let host = "fedcba9876543210fedcba9876543210.anastro.localhost:54321";
        let origin = auth
            .origin_for(&at(host), Some(TrustedLocalUi::enrolled_device()))
            .unwrap();
        assert_eq!(
            origin.url.join("/v1/auth/oidc/callback").unwrap().as_str(),
            format!("http://{host}/v1/auth/oidc/callback")
        );
    }
}
