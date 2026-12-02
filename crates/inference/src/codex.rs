//! `codex-oauth` (§17.1): the device-code login and refresh the Codex CLI
//! uses (`codex login --device-auth`), against `auth.openai.com`, and the
//! client configuration they need. The configuration is data
//! (`codex.json`, pinned in the image and overridable with
//! `ANASTRO_CODEX_CONFIG`), so a backend change is an image release.

use std::collections::BTreeMap;
use std::time::Duration;

use data_encoding::BASE64URL_NOPAD;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use time::OffsetDateTime;

use crate::models::{Capabilities, Effort};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CodexConfig {
    /// The OAuth issuer.
    pub issuer: String,
    /// The Codex CLI's public OAuth client.
    pub client_id: String,
    /// The Codex backend; requests go to `<backend>/responses`.
    pub backend: String,
    /// The `originator` header the Codex CLI sends.
    pub originator: String,
    pub refresh_scope: String,
    /// How long a device code lasts.
    pub login_ttl_seconds: u64,
    /// Sent with every backend request.
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
    /// Added to every request's `include`: with `store: false`, reasoning
    /// comes back encrypted, for the caller to send with the next turn.
    #[serde(default)]
    pub include: Vec<String>,
    /// Request fields the backend takes; others are dropped.
    pub supported_parameters: Vec<String>,
    /// The Codex CLI version sent when listing models: the backend leaves
    /// out models newer than the client.
    pub client_version: String,
    /// What `GET /v1/inference/models` lists for these accounts when the
    /// backend's own list can't be had.
    pub models: Vec<String>,
}

impl CodexConfig {
    pub fn pinned() -> Self {
        serde_json::from_str(include_str!("codex.json")).expect("codex.json parses")
    }

    pub fn load(path: &std::path::Path) -> Result<Self, String> {
        let text = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
        serde_json::from_str(&text).map_err(|e| format!("{}: {e}", path.display()))
    }

    pub fn verification_uri(&self) -> String {
        format!("{}/codex/device", self.issuer)
    }

    pub fn responses_url(&self) -> String {
        format!("{}/responses", self.backend.trim_end_matches('/'))
    }

    pub fn models_url(&self) -> String {
        format!(
            "{}/models?client_version={}",
            self.backend.trim_end_matches('/'),
            self.client_version
        )
    }
}

/// A model the Codex backend offers an account (`GET <backend>/models`).
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct CodexModel {
    pub slug: String,
    /// `list` for the picker; `hide` and `none` aren't.
    pub visibility: String,
    /// Lowest first.
    #[serde(default)]
    pub priority: i64,
    #[serde(default)]
    pub supported_reasoning_levels: Vec<ReasoningLevel>,
    #[serde(default)]
    pub default_reasoning_level: Option<String>,
    #[serde(default)]
    pub context_window: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct ReasoningLevel {
    pub effort: String,
}

impl CodexModel {
    /// What the backend says the model takes; efforts Pi has no level for
    /// are left out. The backend takes no service tier, so never `fast`.
    pub fn capabilities(&self) -> Capabilities {
        let mut efforts: Vec<Effort> = self
            .supported_reasoning_levels
            .iter()
            .filter_map(|l| Effort::parse(&l.effort))
            .collect();
        efforts.sort();
        efforts.dedup();
        Capabilities {
            context_window: self.context_window,
            efforts,
            default_effort: self
                .default_reasoning_level
                .as_deref()
                .and_then(Effort::parse),
            thinking_toggle: false,
            fast: false,
        }
    }
}

/// The picker's models in a `/models` response, in the backend's order.
pub fn listed_models(body: Value) -> Result<Vec<CodexModel>, String> {
    #[derive(Deserialize)]
    struct ModelsResponse {
        models: Vec<CodexModel>,
    }
    let r: ModelsResponse = serde_json::from_value(body).map_err(|e| e.to_string())?;
    let mut models: Vec<CodexModel> = r
        .models
        .into_iter()
        .filter(|m| m.visibility == "list")
        .collect();
    models.sort_by_key(|m| m.priority);
    Ok(models)
}

/// A linked ChatGPT login: what `inference.credentials` holds, sealed.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CodexTokens {
    pub access_token: String,
    pub refresh_token: String,
    pub id_token: String,
    /// The ChatGPT account, sent as `chatgpt-account-id`.
    #[serde(default)]
    pub account_id: Option<String>,
    /// When the access token expires (Unix seconds), if known.
    #[serde(default)]
    pub expires_at: Option<i64>,
}

impl std::fmt::Debug for CodexTokens {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CodexTokens")
            .field("account_id", &self.account_id)
            .field("expires_at", &self.expires_at)
            .finish_non_exhaustive()
    }
}

impl CodexTokens {
    /// Tokens from a token endpoint response, keeping `previous`'s refresh
    /// and ID tokens when the response leaves them out.
    fn from_response(r: TokenResponse, previous: Option<&CodexTokens>) -> Result<Self, String> {
        let access_token = r.access_token.ok_or("no access_token in the response")?;
        let refresh_token = r
            .refresh_token
            .or_else(|| previous.map(|p| p.refresh_token.clone()))
            .ok_or("no refresh_token in the response")?;
        let id_token = r
            .id_token
            .or_else(|| previous.map(|p| p.id_token.clone()))
            .unwrap_or_default();
        let claims = id_claims(&id_token);
        let expires_at = r
            .expires_in
            .map(|s| OffsetDateTime::now_utc().unix_timestamp() + s)
            .or_else(|| jwt_exp(&access_token));
        Ok(Self {
            access_token,
            refresh_token,
            id_token,
            account_id: claims
                .account_id
                .or_else(|| previous.and_then(|p| p.account_id.clone())),
            expires_at,
        })
    }

    /// Tokens imported from a Codex CLI login (`~/.codex/auth.json`).
    pub fn import(auth_json: &serde_json::Value) -> Result<Self, String> {
        let t = &auth_json["tokens"];
        let get = |k: &str| t[k].as_str().map(str::to_owned);
        let access_token = get("access_token").ok_or("auth.json has no tokens.access_token")?;
        let refresh_token = get("refresh_token").ok_or("auth.json has no tokens.refresh_token")?;
        let id_token = get("id_token").unwrap_or_default();
        Ok(Self {
            account_id: get("account_id").or_else(|| id_claims(&id_token).account_id),
            expires_at: jwt_exp(&access_token),
            access_token,
            refresh_token,
            id_token,
        })
    }

    /// Whether to refresh before using the access token.
    pub fn stale(&self, now: OffsetDateTime) -> bool {
        self.expires_at
            .is_some_and(|exp| exp - now.unix_timestamp() < 300)
    }
}

/// What the ID token says about the ChatGPT account.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct IdClaims {
    pub email: Option<String>,
    pub account_id: Option<String>,
    pub plan: Option<String>,
}

/// The claims of a JWT, unverified: it came straight from the issuer over TLS.
fn jwt_payload(jwt: &str) -> Option<serde_json::Value> {
    let payload = jwt.split('.').nth(1)?;
    let bytes = BASE64URL_NOPAD
        .decode(payload.trim_end_matches('=').as_bytes())
        .ok()?;
    serde_json::from_slice(&bytes).ok()
}

pub fn id_claims(id_token: &str) -> IdClaims {
    let Some(c) = jwt_payload(id_token) else {
        return IdClaims::default();
    };
    let auth = &c["https://api.openai.com/auth"];
    let s = |v: &serde_json::Value| v.as_str().map(str::to_owned);
    IdClaims {
        email: s(&c["email"]),
        account_id: s(&auth["chatgpt_account_id"]),
        plan: s(&auth["chatgpt_plan_type"]),
    }
}

fn jwt_exp(jwt: &str) -> Option<i64> {
    jwt_payload(jwt)?["exp"].as_i64()
}

#[derive(Debug, Deserialize)]
struct TokenResponse {
    access_token: Option<String>,
    refresh_token: Option<String>,
    id_token: Option<String>,
    expires_in: Option<i64>,
}

#[derive(Debug, thiserror::Error)]
pub enum LoginError {
    #[error("the issuer refused: {0}")]
    Refused(String),
    #[error("reaching the issuer: {0}")]
    Transport(String),
}

impl From<reqwest::Error> for LoginError {
    fn from(e: reqwest::Error) -> Self {
        Self::Transport(e.without_url().to_string())
    }
}

/// A device code waiting for the user to enter it.
#[derive(Debug, Clone)]
pub struct DeviceCode {
    pub device_auth_id: String,
    pub user_code: String,
    pub interval: Duration,
    pub verification_uri: String,
}

pub async fn start_device_login(
    http: &reqwest::Client,
    cfg: &CodexConfig,
) -> Result<DeviceCode, LoginError> {
    let resp = http
        .post(format!("{}/api/accounts/deviceauth/usercode", cfg.issuer))
        .json(&serde_json::json!({ "client_id": cfg.client_id }))
        .send()
        .await?;
    if !resp.status().is_success() {
        return Err(LoginError::Refused(format!(
            "device code request: {}",
            resp.status()
        )));
    }
    let v: serde_json::Value = resp.json().await?;
    let s = |k: &str| v[k].as_str().map(str::to_owned);
    let interval = match &v["interval"] {
        serde_json::Value::String(s) => s.trim().parse().ok(),
        other => other.as_u64(),
    }
    .unwrap_or(5);
    Ok(DeviceCode {
        device_auth_id: s("device_auth_id")
            .ok_or_else(|| LoginError::Refused("no device_auth_id".into()))?,
        user_code: s("user_code")
            .or_else(|| s("usercode"))
            .ok_or_else(|| LoginError::Refused("no user_code".into()))?,
        interval: Duration::from_secs(interval.max(1)),
        verification_uri: cfg.verification_uri(),
    })
}

pub enum Poll {
    Pending,
    Approved(CodexTokens),
}

/// Ask once whether the code was entered; if it was, redeem it.
pub async fn poll_device_login(
    http: &reqwest::Client,
    cfg: &CodexConfig,
    code: &DeviceCode,
) -> Result<Poll, LoginError> {
    let resp = http
        .post(format!("{}/api/accounts/deviceauth/token", cfg.issuer))
        .json(&serde_json::json!({
            "device_auth_id": code.device_auth_id,
            "user_code": code.user_code,
        }))
        .send()
        .await?;
    match resp.status().as_u16() {
        403 | 404 => return Ok(Poll::Pending),
        s if !(200..300).contains(&s) => {
            return Err(LoginError::Refused(format!("device code poll: {s}")));
        }
        _ => {}
    }
    let v: serde_json::Value = resp.json().await?;
    let (Some(auth_code), Some(verifier)) = (
        v["authorization_code"].as_str(),
        v["code_verifier"].as_str(),
    ) else {
        return Err(LoginError::Refused(
            "no authorization_code in the approval".into(),
        ));
    };
    let form = form(&[
        ("grant_type", "authorization_code"),
        ("code", auth_code),
        (
            "redirect_uri",
            &format!("{}/deviceauth/callback", cfg.issuer),
        ),
        ("client_id", &cfg.client_id),
        ("code_verifier", verifier),
    ]);
    let resp = http
        .post(format!("{}/oauth/token", cfg.issuer))
        .header("content-type", "application/x-www-form-urlencoded")
        .body(form)
        .send()
        .await?;
    if !resp.status().is_success() {
        return Err(LoginError::Refused(format!(
            "code exchange: {}",
            resp.status()
        )));
    }
    let tokens =
        CodexTokens::from_response(resp.json().await?, None).map_err(LoginError::Refused)?;
    Ok(Poll::Approved(tokens))
}

#[derive(Debug, thiserror::Error)]
pub enum RefreshError {
    /// The refresh token is no good: the account needs re-authentication.
    #[error("refresh rejected: {0}")]
    Rejected(String),
    #[error("refresh failed: {0}")]
    Transient(String),
}

/// Trade the refresh token for new tokens. Refresh tokens rotate: the old one
/// stops working once this succeeds, so callers hold the account's lock
/// (§17.3).
pub async fn refresh(
    http: &reqwest::Client,
    cfg: &CodexConfig,
    current: &CodexTokens,
) -> Result<CodexTokens, RefreshError> {
    let resp = http
        .post(format!("{}/oauth/token", cfg.issuer))
        .json(&serde_json::json!({
            "client_id": cfg.client_id,
            "grant_type": "refresh_token",
            "refresh_token": current.refresh_token,
            "scope": cfg.refresh_scope,
        }))
        .send()
        .await
        .map_err(|e| RefreshError::Transient(e.without_url().to_string()))?;
    let status = resp.status();
    if matches!(status.as_u16(), 400 | 401 | 403) {
        let body: serde_json::Value = resp.json().await.unwrap_or_default();
        let code = body["error"]["code"]
            .as_str()
            .or(body["error"].as_str())
            .unwrap_or("refused");
        return Err(RefreshError::Rejected(format!("{status}: {code}")));
    }
    if !status.is_success() {
        return Err(RefreshError::Transient(status.to_string()));
    }
    let r = resp
        .json()
        .await
        .map_err(|e| RefreshError::Transient(e.without_url().to_string()))?;
    CodexTokens::from_response(r, Some(current)).map_err(RefreshError::Transient)
}

fn form(pairs: &[(&str, &str)]) -> String {
    pairs
        .iter()
        .map(|(k, v)| format!("{}={}", urlencode(k), urlencode(v)))
        .collect::<Vec<_>>()
        .join("&")
}

pub(crate) fn urlencode(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                (b as char).to_string()
            }
            _ => format!("%{b:02X}"),
        })
        .collect()
}

/// A JWT with these claims and no signature, for tests and fake issuers.
pub fn unsigned_jwt(claims: &serde_json::Value) -> String {
    format!(
        "{}.{}.",
        BASE64URL_NOPAD.encode(br#"{"alg":"none"}"#),
        BASE64URL_NOPAD.encode(&serde_json::to_vec(claims).expect("claims serialize"))
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_id_token_claims_and_imports() {
        let id = unsigned_jwt(&serde_json::json!({
            "email": "f@example.com",
            "https://api.openai.com/auth": { "chatgpt_account_id": "acct_1", "chatgpt_plan_type": "pro" },
        }));
        assert_eq!(
            id_claims(&id),
            IdClaims {
                email: Some("f@example.com".into()),
                account_id: Some("acct_1".into()),
                plan: Some("pro".into())
            }
        );
        let access = unsigned_jwt(&serde_json::json!({ "exp": 2_000_000_000 }));
        let t = CodexTokens::import(&serde_json::json!({
            "OPENAI_API_KEY": null,
            "tokens": { "id_token": id, "access_token": access, "refresh_token": "refresh-secret" },
        }))
        .unwrap();
        assert_eq!(t.account_id.as_deref(), Some("acct_1"));
        assert_eq!(t.expires_at, Some(2_000_000_000));
        assert!(!format!("{t:?}").contains("refresh-secret"));
        assert!(CodexTokens::import(&serde_json::json!({})).is_err());
        assert_eq!(form(&[("a b", "c/d")]), "a%20b=c%2Fd");
        let pinned = CodexConfig::pinned();
        assert!(pinned.supported_parameters.iter().any(|p| p == "input"));
        assert_eq!(
            pinned.models_url(),
            format!(
                "https://chatgpt.com/backend-api/codex/models?client_version={}",
                pinned.client_version
            )
        );
    }

    #[test]
    fn lists_the_backends_picker_models() {
        let models = listed_models(serde_json::json!({ "models": [
            { "slug": "b", "display_name": "B", "visibility": "list", "priority": 2,
              "supported_reasoning_levels": [{ "effort": "high", "description": "" },
                                             { "effort": "ultra", "description": "" },
                                             { "effort": "none", "description": "" }],
              "default_reasoning_level": "high", "context_window": 272000, "supported_in_api": true },
            { "slug": "hidden", "display_name": "H", "visibility": "hide", "priority": 0 },
            { "slug": "a", "display_name": "A", "visibility": "list", "priority": 1 },
        ] }))
        .unwrap();
        let slugs: Vec<&str> = models.iter().map(|m| m.slug.as_str()).collect();
        assert_eq!(slugs, ["a", "b"]);
        assert_eq!(
            models[1].capabilities(),
            Capabilities {
                context_window: Some(272_000),
                efforts: vec![Effort::Off, Effort::High],
                default_effort: Some(Effort::High),
                thinking_toggle: false,
                fast: false,
            }
        );
        assert_eq!(models[0].capabilities(), Capabilities::default());
        assert!(listed_models(serde_json::json!({ "detail": "nope" })).is_err());
    }
}
