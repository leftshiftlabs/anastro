//! A Claude subscription signed in the way Claude Code signs in (§17.2): an
//! OAuth authorization-code login with PKCE whose callback page shows a code
//! to paste back, and the refresh of its tokens. Unlike a `claude setup-token`
//! token, this login carries the profile scope, so the account's plan usage
//! can be read and its reset credits redeemed.

use data_encoding::BASE64URL_NOPAD;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use time::OffsetDateTime;

use crate::codex::{LoginError, RefreshError, urlencode};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ClaudeConfig {
    /// Where the person signs in with their Claude account.
    pub authorize_url: String,
    pub token_url: String,
    /// The page that shows the code to paste back.
    pub redirect_uri: String,
    /// Claude Code's public OAuth client.
    pub client_id: String,
    pub scopes: Vec<String>,
    /// How long a sign-in waits for its code.
    pub login_ttl_seconds: u64,
    /// Anthropic's API, for the account's profile, usage and resets.
    pub api: String,
    /// The Claude Code version the usage and reset endpoints are asked as.
    pub client_version: String,
}

impl ClaudeConfig {
    pub fn pinned() -> Self {
        serde_json::from_str(include_str!("claude.json")).expect("claude.json parses")
    }

    /// The headers Claude Code sends to its OAuth endpoints on api.anthropic.com.
    pub fn api_headers(&self, access_token: &str) -> Vec<(String, String)> {
        vec![
            ("authorization".into(), format!("Bearer {access_token}")),
            ("anthropic-beta".into(), "oauth-2025-04-20".into()),
            (
                "user-agent".into(),
                format!("claude-cli/{} (external, cli)", self.client_version),
            ),
        ]
    }
}

/// A Claude login's tokens, as sealed.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClaudeTokens {
    pub access_token: String,
    pub refresh_token: String,
    /// When the access token expires (Unix seconds), if known.
    #[serde(default)]
    pub expires_at: Option<i64>,
    #[serde(default)]
    pub scopes: Vec<String>,
    #[serde(default)]
    pub account_uuid: Option<String>,
    /// The organization resets are claimed for.
    #[serde(default)]
    pub organization_uuid: Option<String>,
    #[serde(default)]
    pub email: Option<String>,
}

impl std::fmt::Debug for ClaudeTokens {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ClaudeTokens")
            .field("expires_at", &self.expires_at)
            .field("scopes", &self.scopes)
            .field("organization_uuid", &self.organization_uuid)
            .finish_non_exhaustive()
    }
}

impl ClaudeTokens {
    /// Whether the access token expires within five minutes.
    pub fn stale(&self, now: OffsetDateTime) -> bool {
        self.expires_at
            .is_some_and(|exp| exp - now.unix_timestamp() < 300)
    }

    /// Whether the login may read the plan's usage and redeem its resets.
    pub fn has_profile(&self) -> bool {
        self.scopes.is_empty() || self.scopes.iter().any(|s| s == "user:profile")
    }

    fn from_response(
        r: TokenResponse,
        previous: Option<&ClaudeTokens>,
        now: OffsetDateTime,
    ) -> Result<Self, String> {
        let access_token = r.access_token.ok_or("no access_token in the response")?;
        let refresh_token = r
            .refresh_token
            .or_else(|| previous.map(|p| p.refresh_token.clone()))
            .ok_or("no refresh_token in the response")?;
        let scopes = match r.scope {
            Some(s) => s.split_whitespace().map(str::to_owned).collect(),
            None => previous.map(|p| p.scopes.clone()).unwrap_or_default(),
        };
        Ok(Self {
            access_token,
            refresh_token,
            expires_at: r.expires_in.map(|s| now.unix_timestamp() + s),
            scopes,
            account_uuid: r
                .account
                .as_ref()
                .and_then(|a| a.uuid.clone())
                .or_else(|| previous.and_then(|p| p.account_uuid.clone())),
            organization_uuid: r
                .organization
                .and_then(|o| o.uuid)
                .or_else(|| previous.and_then(|p| p.organization_uuid.clone())),
            email: r
                .account
                .and_then(|a| a.email_address)
                .or_else(|| previous.and_then(|p| p.email.clone())),
        })
    }
}

#[derive(Deserialize)]
struct TokenResponse {
    access_token: Option<String>,
    refresh_token: Option<String>,
    expires_in: Option<i64>,
    scope: Option<String>,
    account: Option<TokenAccount>,
    organization: Option<TokenOrganization>,
}

#[derive(Deserialize)]
struct TokenAccount {
    uuid: Option<String>,
    email_address: Option<String>,
}

#[derive(Deserialize)]
struct TokenOrganization {
    uuid: Option<String>,
}

/// A sign-in's PKCE secret and state. Kept on the node that started it.
#[derive(Clone)]
pub struct Pkce {
    pub verifier: String,
    pub state: String,
}

impl std::fmt::Debug for Pkce {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Pkce(..)")
    }
}

fn random() -> String {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).expect("the OS has randomness");
    BASE64URL_NOPAD.encode(&bytes)
}

impl Pkce {
    pub fn generate() -> Self {
        Self {
            verifier: random(),
            state: random(),
        }
    }

    fn challenge(&self) -> String {
        BASE64URL_NOPAD.encode(&Sha256::digest(self.verifier.as_bytes()))
    }
}

/// The link the person opens to sign in.
pub fn authorize_url(cfg: &ClaudeConfig, pkce: &Pkce) -> String {
    let params = [
        ("code", "true"),
        ("client_id", &cfg.client_id),
        ("response_type", "code"),
        ("redirect_uri", &cfg.redirect_uri),
        ("scope", &cfg.scopes.join(" ")),
        ("code_challenge", &pkce.challenge()),
        ("code_challenge_method", "S256"),
        ("state", &pkce.state),
    ];
    let query = params
        .iter()
        .map(|(k, v)| format!("{k}={}", urlencode(v)))
        .collect::<Vec<_>>()
        .join("&");
    format!("{}?{query}", cfg.authorize_url)
}

/// The code from what the person pasted: the callback page's `code#state`,
/// or the page's whole address.
pub fn pasted_code(pasted: &str, pkce: &Pkce) -> Result<String, LoginError> {
    let pasted = pasted.trim();
    let (code, state) = if let Some((_, query)) = pasted.split_once('?') {
        let query = query.split('#').next().unwrap_or_default();
        let param = |name: &str| {
            query
                .split('&')
                .find_map(|p| p.strip_prefix(&format!("{name}=")))
                .map(str::to_owned)
        };
        (param("code").unwrap_or_default(), param("state"))
    } else {
        match pasted.split_once('#') {
            Some((code, state)) => (code.to_owned(), Some(state.to_owned())),
            None => (pasted.to_owned(), None),
        }
    };
    if state.as_deref().is_some_and(|s| s != pkce.state) {
        return Err(LoginError::Refused(
            "that code is from another sign-in; use the link from this one".into(),
        ));
    }
    if code.is_empty() {
        return Err(LoginError::Refused(
            "paste the code Claude's page showed".into(),
        ));
    }
    Ok(code)
}

async fn token_request(
    http: &reqwest::Client,
    cfg: &ClaudeConfig,
    body: serde_json::Value,
) -> Result<Result<TokenResponse, (reqwest::StatusCode, String)>, reqwest::Error> {
    let resp = http
        .post(&cfg.token_url)
        .json(&body)
        .timeout(std::time::Duration::from_secs(30))
        .send()
        .await?;
    let status = resp.status();
    if !status.is_success() {
        let body: serde_json::Value = resp.json().await.unwrap_or_default();
        let detail = body["error_description"]
            .as_str()
            .or(body["error"]["message"].as_str())
            .or(body["error"].as_str())
            .unwrap_or("refused")
            .to_owned();
        return Ok(Err((status, detail)));
    }
    Ok(Ok(resp.json().await?))
}

/// Trade the pasted code for tokens.
pub async fn exchange(
    http: &reqwest::Client,
    cfg: &ClaudeConfig,
    code: &str,
    pkce: &Pkce,
) -> Result<ClaudeTokens, LoginError> {
    let r = token_request(
        http,
        cfg,
        serde_json::json!({
            "grant_type": "authorization_code",
            "code": code,
            "redirect_uri": cfg.redirect_uri,
            "client_id": cfg.client_id,
            "code_verifier": pkce.verifier,
            "state": pkce.state,
        }),
    )
    .await?
    .map_err(|(status, detail)| {
        LoginError::Refused(if status == reqwest::StatusCode::UNAUTHORIZED {
            "Claude didn't take that code; sign in again and paste the new one".into()
        } else {
            format!("{status}: {detail}")
        })
    })?;
    ClaudeTokens::from_response(r, None, OffsetDateTime::now_utc()).map_err(LoginError::Refused)
}

/// Trade the refresh token for new tokens. Refresh tokens rotate, so callers
/// hold the account's lock (§17.3).
pub async fn refresh(
    http: &reqwest::Client,
    cfg: &ClaudeConfig,
    current: &ClaudeTokens,
) -> Result<ClaudeTokens, RefreshError> {
    let scopes = if current.scopes.is_empty() {
        cfg.scopes.join(" ")
    } else {
        current.scopes.join(" ")
    };
    let r = token_request(
        http,
        cfg,
        serde_json::json!({
            "grant_type": "refresh_token",
            "refresh_token": current.refresh_token,
            "client_id": cfg.client_id,
            "scope": scopes,
        }),
    )
    .await
    .map_err(|e| RefreshError::Transient(e.without_url().to_string()))?
    .map_err(|(status, detail)| match status.as_u16() {
        400 | 401 | 403 => RefreshError::Rejected(format!("{status}: {detail}")),
        _ => RefreshError::Transient(status.to_string()),
    })?;
    ClaudeTokens::from_response(r, Some(current), OffsetDateTime::now_utc())
        .map_err(RefreshError::Transient)
}

/// The plan a login's profile names (`max`, `pro`, …), if it says.
pub async fn plan(
    http: &reqwest::Client,
    cfg: &ClaudeConfig,
    tokens: &ClaudeTokens,
) -> Option<String> {
    let mut req = http
        .get(format!("{}/api/oauth/profile", cfg.api))
        .timeout(std::time::Duration::from_secs(10));
    for (k, v) in cfg.api_headers(&tokens.access_token) {
        req = req.header(k, v);
    }
    let v: serde_json::Value = req
        .send()
        .await
        .ok()?
        .error_for_status()
        .ok()?
        .json()
        .await
        .ok()?;
    let org = &v["organization"];
    org["organization_type"]
        .as_str()
        .map(|t| t.trim_start_matches("claude_").to_owned())
        .or_else(|| {
            let a = &v["account"];
            if a["has_claude_max"] == true {
                Some("max".into())
            } else if a["has_claude_pro"] == true {
                Some("pro".into())
            } else {
                None
            }
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn authorize_url_carries_pkce() {
        let cfg = ClaudeConfig::pinned();
        let pkce = Pkce::generate();
        let url = authorize_url(&cfg, &pkce);
        assert!(url.starts_with(&cfg.authorize_url));
        assert!(url.contains("code_challenge_method=S256"));
        assert!(url.contains(&format!("state={}", pkce.state)));
        assert!(url.contains("scope=user%3Aprofile%20user%3Ainference"));
        assert!(!url.contains(&pkce.verifier));
    }

    #[test]
    fn pasted_codes() {
        let pkce = Pkce {
            verifier: "v".into(),
            state: "s1".into(),
        };
        assert_eq!(pasted_code(" abc#s1 ", &pkce).unwrap(), "abc");
        assert_eq!(pasted_code("abc", &pkce).unwrap(), "abc");
        assert_eq!(
            pasted_code(
                "https://platform.claude.com/oauth/code/callback?code=abc&state=s1",
                &pkce
            )
            .unwrap(),
            "abc"
        );
        assert!(pasted_code("abc#other", &pkce).is_err());
        assert!(pasted_code("#s1", &pkce).is_err());
    }

    #[test]
    fn refreshed_tokens_keep_what_the_response_leaves_out() {
        let previous = ClaudeTokens {
            access_token: "a1".into(),
            refresh_token: "r1".into(),
            expires_at: None,
            scopes: vec!["user:profile".into(), "user:inference".into()],
            account_uuid: Some("acct".into()),
            organization_uuid: Some("org".into()),
            email: Some("e@example.com".into()),
        };
        let r: TokenResponse =
            serde_json::from_value(serde_json::json!({ "access_token": "a2", "expires_in": 60 }))
                .unwrap();
        let now = OffsetDateTime::from_unix_timestamp(1_000).unwrap();
        let t = ClaudeTokens::from_response(r, Some(&previous), now).unwrap();
        assert_eq!(t.refresh_token, "r1");
        assert_eq!(t.expires_at, Some(1_060));
        assert_eq!(t.organization_uuid.as_deref(), Some("org"));
        assert!(t.has_profile() && t.stale(now));
    }
}
