//! Cloudflare Access (§18.2): behind Access, every request to the UI carries
//! a `Cf-Access-Jwt-Assertion`, an RS256 JWT from the team's domain. It is
//! verified against the team's keys (`/cdn-cgi/access/certs`), issuer,
//! audience (the application's AUD tag) and expiry, and names the user by
//! the email Access signed them in with.

use std::str::FromStr;
use std::time::{Duration, Instant};

use axum::http::HeaderMap;
use openidconnect::core::{
    CoreIdToken, CoreIdTokenVerifier, CoreJsonWebKeySet, CoreJwsSigningAlgorithm,
};
use openidconnect::{ClientId, IssuerUrl, Nonce};
use serde::{Deserialize, Serialize};
use tokio::sync::Mutex;

pub const HEADER: &str = "cf-access-jwt-assertion";
/// Keys are refetched after this long, or sooner for an unknown key.
const KEYS_TTL: Duration = Duration::from_secs(3600);
const MAX_RESPONSE: usize = 1 << 20;

/// `[auth.cloudflare_access]`, its audience resolved.
#[derive(Clone, Serialize, Deserialize)]
pub struct AccessConfig {
    /// `https://<team_domain>`.
    pub issuer: String,
    pub audience: String,
}

impl std::fmt::Debug for AccessConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AccessConfig")
            .field("issuer", &self.issuer)
            .finish_non_exhaustive()
    }
}

pub struct Access {
    pub config: AccessConfig,
    http: reqwest::Client,
    keys: Mutex<Option<(Instant, CoreJsonWebKeySet)>>,
}

/// Who an assertion says signed in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Verified {
    pub subject: String,
    /// Lowercase. Absent for a service token, which is nobody.
    pub email: Option<String>,
}

impl Access {
    pub fn new(config: AccessConfig) -> Self {
        let http = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(20))
            .user_agent(concat!("anastro/", env!("CARGO_PKG_VERSION")))
            .build()
            .expect("http client builds");
        Self {
            config,
            http,
            keys: Mutex::new(None),
        }
    }

    /// The assertion on a request, if there is one.
    pub fn assertion(headers: &HeaderMap) -> Option<&str> {
        headers.get(HEADER).and_then(|v| v.to_str().ok())
    }

    async fn keys(&self, refresh: bool) -> Result<CoreJsonWebKeySet, String> {
        let mut cached = self.keys.lock().await;
        // A bad assertion refetches, but not more than once a minute.
        let fresh = if refresh {
            Duration::from_secs(60)
        } else {
            KEYS_TTL
        };
        if let Some((at, keys)) = cached.as_ref()
            && at.elapsed() < fresh
        {
            return Ok(keys.clone());
        }
        let url = format!(
            "{}/cdn-cgi/access/certs",
            self.config.issuer.trim_end_matches('/')
        );
        let resp = self
            .http
            .get(&url)
            .send()
            .await
            .map_err(|e| format!("fetching {url}: {e}"))?;
        if !resp.status().is_success() {
            return Err(format!("{url}: {}", resp.status()));
        }
        let body = resp.bytes().await.map_err(|e| format!("{url}: {e}"))?;
        if body.len() > MAX_RESPONSE {
            return Err(format!("{url}: response too large"));
        }
        let keys: CoreJsonWebKeySet =
            serde_json::from_slice(&body).map_err(|e| format!("{url}: {e}"))?;
        *cached = Some((Instant::now(), keys.clone()));
        Ok(keys)
    }

    /// Verify an assertion: signed by one of the team's keys (RS256), from
    /// the team's issuer, for this application's audience, unexpired.
    pub async fn verify(&self, assertion: &str) -> Result<Verified, String> {
        let token = CoreIdToken::from_str(assertion).map_err(|e| format!("not a JWT: {e}"))?;
        let issuer = IssuerUrl::new(self.config.issuer.clone()).map_err(|e| e.to_string())?;
        let check = |keys: CoreJsonWebKeySet| {
            let verifier = CoreIdTokenVerifier::new_public_client(
                ClientId::new(self.config.audience.clone()),
                issuer.clone(),
                keys,
            )
            .set_allowed_algs([CoreJwsSigningAlgorithm::RsaSsaPkcs1V15Sha256]);
            token
                .claims(&verifier, |_: Option<&Nonce>| Ok(()))
                .map(|c| Verified {
                    subject: c.subject().as_str().to_owned(),
                    email: c.email().map(|e| e.as_str().to_ascii_lowercase()),
                })
                .map_err(|e| e.to_string())
        };
        match check(self.keys(false).await?) {
            Ok(v) => Ok(v),
            Err(first) => check(self.keys(true).await?).map_err(|e| format!("{first}; then {e}")),
        }
    }
}
