//! `[auth]` as `apid` runs it (§18.2, §18.9): session lifetimes, step-up,
//! passkeys and OIDC providers, and the origins the UI is served from.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use anastro_db::sessions::Lifetimes;
use axum::http::{HeaderMap, StatusCode, header};
use serde::{Deserialize, Serialize};
use url::Url;
use webauthn_rs::{Webauthn, WebauthnBuilder};

use super::oidc;
use crate::ApiError;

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
}

impl Default for WebAuth {
    fn default() -> Self {
        Self {
            lifetimes: Lifetimes::default(),
            step_up: Duration::from_secs(300),
            passkeys: true,
            ui_hostname: None,
            oidc: Vec::new(),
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
    /// HTTPS, or `localhost` on any port. Passkeys are for its hostname, and
    /// OIDC redirects back to it.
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
        let url = if name == "localhost" {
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
            rp_id: name.to_owned(),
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
    /// The WebAuthn relying party ID: the hostname.
    pub rp_id: String,
    /// `https://<ui_hostname>`, or `http://localhost:<port>`.
    pub url: Url,
}
