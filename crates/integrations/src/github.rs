//! The GitHub App's side of GitHub's API (§19.1, §19.3): creating the app from
//! a manifest, its installations, per-repository installation tokens, users'
//! authorization, and webhook signatures. The base URLs are settings, so
//! tests run against a recorded fake (§16.3).

pub mod issues;
pub mod pulls;

use std::time::Duration;

use ring::signature::{RSA_PKCS1_SHA256, RsaKeyPair};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use time::OffsetDateTime;

/// GitHub.com.
pub const API_URL: &str = "https://api.github.com";
pub const WEB_URL: &str = "https://github.com";

#[derive(Debug, thiserror::Error)]
pub enum GithubError {
    #[error("GitHub answered {status}: {message}")]
    Status { status: u16, message: String },
    #[error("GitHub is rate-limiting this app; retry in {retry_after}s")]
    RateLimited { retry_after: u64 },
    #[error("reaching GitHub: {0}")]
    Transport(String),
    #[error("{0}")]
    Invalid(String),
}

impl GithubError {
    pub fn not_found(&self) -> bool {
        matches!(self, Self::Status { status: 404, .. })
    }
}

impl From<reqwest::Error> for GithubError {
    fn from(e: reqwest::Error) -> Self {
        Self::Transport(e.to_string())
    }
}

type Result<T> = std::result::Result<T, GithubError>;

/// The app's identity: its ID and private key, which sign the JWTs it
/// authenticates as itself with.
pub struct AppKey {
    pub app_id: u64,
    key: RsaKeyPair,
}

impl std::fmt::Debug for AppKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "AppKey({})", self.app_id)
    }
}

impl AppKey {
    /// `pem`: the app's private key as GitHub hands it out (PKCS#1, `BEGIN
    /// RSA PRIVATE KEY`), or PKCS#8.
    pub fn new(app_id: u64, pem: &str) -> Result<Self> {
        let der = pem_body(pem).ok_or_else(|| GithubError::Invalid("not a PEM key".into()))?;
        let key = RsaKeyPair::from_der(&der)
            .or_else(|_| RsaKeyPair::from_pkcs8(&der))
            .map_err(|e| GithubError::Invalid(format!("the app's private key: {e}")))?;
        Ok(Self { app_id, key })
    }

    /// A JWT for the app, valid for 9 minutes (GitHub takes at most 10),
    /// issued a minute early for clock drift.
    pub fn jwt(&self, now: OffsetDateTime) -> String {
        let b64 = |v: &[u8]| data_encoding::BASE64URL_NOPAD.encode(v);
        let iat = now.unix_timestamp() - 60;
        let header = b64(br#"{"alg":"RS256","typ":"JWT"}"#);
        let claims = b64(
            json!({ "iat": iat, "exp": iat + 600, "iss": self.app_id.to_string() })
                .to_string()
                .as_bytes(),
        );
        let input = format!("{header}.{claims}");
        let mut sig = vec![0; self.key.public().modulus_len()];
        self.key
            .sign(
                &RSA_PKCS1_SHA256,
                &ring::rand::SystemRandom::new(),
                input.as_bytes(),
                &mut sig,
            )
            .expect("RSA signing works");
        format!("{input}.{}", b64(&sig))
    }
}

fn pem_body(pem: &str) -> Option<Vec<u8>> {
    let body: String = pem
        .lines()
        .map(str::trim)
        .filter(|l| !l.starts_with("-----") && !l.is_empty())
        .collect();
    data_encoding::BASE64.decode(body.as_bytes()).ok()
}

/// The app as GitHub's manifest conversion returns it, with its secrets.
#[derive(Debug, Clone, Deserialize)]
pub struct ManifestConversion {
    pub id: u64,
    pub slug: String,
    pub name: String,
    #[serde(default)]
    pub owner: Option<Account>,
    pub client_id: String,
    pub client_secret: String,
    #[serde(default)]
    pub webhook_secret: Option<String>,
    pub pem: String,
    pub html_url: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppInfo {
    pub id: u64,
    pub slug: String,
    pub name: String,
    #[serde(default)]
    pub owner: Option<Account>,
    pub html_url: String,
    #[serde(default)]
    pub client_id: Option<String>,
    #[serde(default)]
    pub permissions: Value,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Account {
    pub login: String,
    #[serde(default)]
    pub id: u64,
    #[serde(rename = "type", default)]
    pub kind: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Installation {
    pub id: u64,
    pub account: Account,
    #[serde(default)]
    pub repository_selection: String,
    #[serde(default)]
    pub permissions: Value,
    #[serde(default, with = "time::serde::rfc3339::option")]
    pub suspended_at: Option<OffsetDateTime>,
    #[serde(default, with = "time::serde::rfc3339::option")]
    pub created_at: Option<OffsetDateTime>,
}

/// A repository an installation covers.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Repo {
    /// `owner/name`.
    pub full_name: String,
    #[serde(default)]
    pub private: bool,
}

/// What an installation token may do, on one repository.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Access {
    Read,
    Write,
}

impl Access {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Read => "read",
            Self::Write => "write",
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct InstallationToken {
    pub token: String,
    #[serde(with = "time::serde::rfc3339")]
    pub expires_at: OffsetDateTime,
}

/// A user-to-server token from the app's user authorization.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UserToken {
    pub access_token: String,
    #[serde(default)]
    pub refresh_token: Option<String>,
    #[serde(default, with = "time::serde::rfc3339::option")]
    pub expires_at: Option<OffsetDateTime>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct GithubUser {
    pub id: u64,
    pub login: String,
    #[serde(default)]
    pub name: Option<String>,
}

impl GithubUser {
    /// The account's no-reply address, which GitHub attributes commits by.
    pub fn noreply_email(&self) -> String {
        format!("{}+{}@users.noreply.github.com", self.id, self.login)
    }
}

/// One of a user's email addresses on GitHub (`GET /user/emails`).
#[derive(Debug, Clone, Deserialize)]
pub struct GithubEmail {
    pub email: String,
    #[serde(default)]
    pub verified: bool,
    #[serde(default)]
    pub primary: bool,
}

/// A user's permissions on a repository, as GitHub reports them to them.
#[derive(Debug, Clone, Copy, Default, Deserialize)]
pub struct RepoPermissions {
    #[serde(default)]
    pub pull: bool,
    #[serde(default)]
    pub push: bool,
}

/// What `app create` registers (§19.1): the permissions the table lists, and
/// the webhook only when the cluster has a public hostname.
pub fn manifest(
    name: &str,
    url: &str,
    redirect_url: &str,
    public_url: Option<&str>,
    ui_url: Option<&str>,
    administration: bool,
    public: bool,
) -> Value {
    let mut permissions = json!({
        "contents": "write",
        "pull_requests": "write",
        "metadata": "read",
        "checks": "read",
        "statuses": "read",
        "issues": "write",
        "emails": "read",
    });
    if administration {
        permissions["administration"] = json!("write");
    }
    let mut m = json!({
        "name": name,
        "url": url,
        "redirect_url": redirect_url,
        "public": public,
        "request_oauth_on_install": false,
        "default_permissions": permissions,
        "default_events": [],
    });
    if let Some(base) = public_url {
        let base = base.trim_end_matches('/');
        m["hook_attributes"] =
            json!({ "url": format!("{base}/v1/integrations/github/webhook"), "active": true });
        m["default_events"] = json!([
            "pull_request",
            "pull_request_review",
            "pull_request_review_comment",
            "issue_comment",
            "check_suite",
            "check_run",
            "status",
            "issues",
            "push"
        ]);
        m["setup_url"] = json!(format!("{base}/v1/integrations/github/setup"));
    } else {
        m["hook_attributes"] = json!({ "url": "https://example.invalid/", "active": false });
    }
    // `anastroctl apps github account link` and `anastroctl ui` listen on a
    // loopback port: GitHub takes any port for a loopback callback. The
    // desktop and phone apps come back through their deep link.
    let mut callbacks = vec![
        json!("http://127.0.0.1/callback"),
        json!("anastro://github/callback"),
    ];
    // With the tunnel on, every client's links come back to the hooks
    // hostname's redirect store, and the client claims them over iroh (§11.5).
    if let Some(base) = public_url {
        callbacks.push(json!(format!(
            "{}/v1/redirects/github",
            base.trim_end_matches('/')
        )));
    }
    if let Some(ui) = ui_url {
        // The UI's GitHub settings finish installs: at the UI's own
        // hostname, ahead of `apid`'s setup page; on localhost only without
        // a public hostname, as other admins' UIs are elsewhere. Never at a
        // local proxy's (`anastroctl ui`, the desktop and phone apps): its
        // hostname and port last one launch, and other browsers can't use
        // it. Their installs finish when the UI is back in front (claim).
        // Its account settings finish account links.
        let ui = ui.trim_end_matches('/');
        if !local_proxy(ui) && (ui.starts_with("https://") || public_url.is_none()) {
            m["setup_url"] = json!(format!("{ui}/settings/github"));
        }
        callbacks.push(json!(format!("{ui}/settings")));
    }
    m["callback_urls"] = json!(callbacks);
    m
}

/// Whether `origin` is a local proxy's: `http://<nonce>.anastro.localhost:<port>`.
fn local_proxy(origin: &str) -> bool {
    let authority = origin
        .split_once("://")
        .map_or(origin, |(_, rest)| rest)
        .split('/')
        .next()
        .unwrap_or_default();
    let host = authority.rsplit_once(':').map_or(authority, |(h, _)| h);
    host.to_ascii_lowercase().ends_with(".anastro.localhost")
}

/// Whether `signature` (`X-Hub-Signature-256`, `sha256=<hex>`) is the
/// webhook secret's HMAC of `body`. An empty secret verifies nothing, since
/// anyone can sign with it.
pub fn verify_webhook(secret: &str, body: &[u8], signature: &str) -> bool {
    if secret.is_empty() {
        return false;
    }
    let Some(hex) = signature.strip_prefix("sha256=") else {
        return false;
    };
    let Ok(sig) = data_encoding::HEXLOWER_PERMISSIVE.decode(hex.as_bytes()) else {
        return false;
    };
    let key = ring::hmac::Key::new(ring::hmac::HMAC_SHA256, secret.as_bytes());
    ring::hmac::verify(&key, body, &sig).is_ok()
}

/// Sign a webhook body as GitHub does (for tests and fakes).
pub fn sign_webhook(secret: &str, body: &[u8]) -> String {
    let key = ring::hmac::Key::new(ring::hmac::HMAC_SHA256, secret.as_bytes());
    format!(
        "sha256={}",
        data_encoding::HEXLOWER.encode(ring::hmac::sign(&key, body).as_ref())
    )
}

/// GitHub's API and web endpoints.
#[derive(Debug, Clone)]
pub struct Github {
    http: reqwest::Client,
    pub api_url: String,
    pub web_url: String,
}

impl Default for Github {
    fn default() -> Self {
        Self::new(API_URL, WEB_URL)
    }
}

enum Auth<'a> {
    None,
    App(&'a AppKey),
    Token(&'a str),
}

impl Github {
    pub fn new(api_url: &str, web_url: &str) -> Self {
        Self {
            http: reqwest::Client::builder()
                .connect_timeout(Duration::from_secs(10))
                .timeout(Duration::from_secs(30))
                .user_agent(concat!("anastro/", env!("CARGO_PKG_VERSION")))
                .build()
                .expect("http client builds"),
            api_url: api_url.trim_end_matches('/').to_owned(),
            web_url: web_url.trim_end_matches('/').to_owned(),
        }
    }

    async fn call(
        &self,
        method: reqwest::Method,
        path: &str,
        auth: Auth<'_>,
        body: Option<Value>,
    ) -> Result<Option<Value>> {
        let mut req = self
            .http
            .request(method, format!("{}{path}", self.api_url))
            .header("accept", "application/vnd.github+json")
            .header("x-github-api-version", "2022-11-28");
        req = match auth {
            Auth::None => req,
            Auth::App(key) => req.bearer_auth(key.jwt(OffsetDateTime::now_utc())),
            Auth::Token(t) => req.bearer_auth(t),
        };
        if let Some(body) = body {
            req = req.json(&body);
        }
        let resp = req.send().await?;
        let status = resp.status();
        let remaining = header(&resp, "x-ratelimit-remaining");
        let retry = header(&resp, "retry-after").or_else(|| {
            header(&resp, "x-ratelimit-reset")
                .map(|reset| (reset - OffsetDateTime::now_utc().unix_timestamp()).max(1))
        });
        let text = resp.text().await?;
        if status.is_success() {
            return Ok(if text.is_empty() {
                None
            } else {
                Some(serde_json::from_str(&text).map_err(|e| {
                    GithubError::Transport(format!("{path}: unexpected response: {e}"))
                })?)
            });
        }
        if status.as_u16() == 429 || (status.as_u16() == 403 && remaining == Some(0)) {
            return Err(GithubError::RateLimited {
                retry_after: retry.unwrap_or(60) as u64,
            });
        }
        let message = serde_json::from_str::<Value>(&text)
            .ok()
            .and_then(|v| v["message"].as_str().map(str::to_owned))
            .unwrap_or(text);
        Err(GithubError::Status {
            status: status.as_u16(),
            message,
        })
    }

    async fn get<T: serde::de::DeserializeOwned>(&self, path: &str, auth: Auth<'_>) -> Result<T> {
        let v = self
            .call(reqwest::Method::GET, path, auth, None)
            .await?
            .unwrap_or_default();
        decode(path, v)
    }

    /// Finish the manifest flow: GitHub's one-time code for the new app.
    pub async fn convert_manifest(&self, code: &str) -> Result<ManifestConversion> {
        let path = format!("/app-manifests/{}/conversions", segment(code)?);
        let v = self
            .call(reqwest::Method::POST, &path, Auth::None, None)
            .await?
            .unwrap_or_default();
        decode(&path, v)
    }

    pub async fn app(&self, key: &AppKey) -> Result<AppInfo> {
        self.get("/app", Auth::App(key)).await
    }

    pub async fn installations(&self, key: &AppKey) -> Result<Vec<Installation>> {
        let mut out = Vec::new();
        for page in 1.. {
            let batch: Vec<Installation> = self
                .get(
                    &format!("/app/installations?per_page=100&page={page}"),
                    Auth::App(key),
                )
                .await?;
            let last = batch.len() < 100;
            out.extend(batch);
            if last {
                break;
            }
        }
        Ok(out)
    }

    /// The app's installations the user behind `token` can reach on GitHub.
    pub async fn user_installations(&self, token: &str) -> Result<Vec<Installation>> {
        #[derive(Deserialize)]
        struct Page {
            installations: Vec<Installation>,
        }
        let mut out = Vec::new();
        for page in 1.. {
            let batch: Page = self
                .get(
                    &format!("/user/installations?per_page=100&page={page}"),
                    Auth::Token(token),
                )
                .await?;
            let last = batch.installations.len() < 100;
            out.extend(batch.installations);
            if last {
                break;
            }
        }
        Ok(out)
    }

    pub async fn installation(&self, key: &AppKey, id: u64) -> Result<Option<Installation>> {
        optional(
            self.get(&format!("/app/installations/{id}"), Auth::App(key))
                .await,
        )
    }

    /// The installation that covers `owner/repo`, if any.
    pub async fn repo_installation(
        &self,
        key: &AppKey,
        owner: &str,
        repo: &str,
    ) -> Result<Option<Installation>> {
        let path = format!("/repos/{}/{}/installation", segment(owner)?, segment(repo)?);
        optional(self.get(&path, Auth::App(key)).await)
    }

    /// An installation token for one repository of the installation: contents
    /// and pull requests at `access`, metadata read, at most an hour (§19.3).
    pub async fn installation_token(
        &self,
        key: &AppKey,
        installation: u64,
        repo: &str,
        access: Access,
    ) -> Result<InstallationToken> {
        let path = format!("/app/installations/{installation}/access_tokens");
        let body = json!({
            "repositories": [repo],
            "permissions": {
                "contents": access.as_str(),
                "pull_requests": access.as_str(),
                "metadata": "read",
            },
        });
        let v = self
            .call(reqwest::Method::POST, &path, Auth::App(key), Some(body))
            .await?
            .unwrap_or_default();
        decode(&path, v)
    }

    /// Every repository an installation covers, read with a metadata-only
    /// token that is revoked afterwards.
    pub async fn installation_repos(&self, key: &AppKey, installation: u64) -> Result<Vec<Repo>> {
        let path = format!("/app/installations/{installation}/access_tokens");
        let body = json!({ "permissions": { "metadata": "read" } });
        let v = self
            .call(reqwest::Method::POST, &path, Auth::App(key), Some(body))
            .await?
            .unwrap_or_default();
        let token: InstallationToken = decode(&path, v)?;
        let listed = self.repos_with(&token.token).await;
        let _ = self.revoke_token(&token.token).await;
        listed
    }

    async fn repos_with(&self, token: &str) -> Result<Vec<Repo>> {
        #[derive(Deserialize)]
        struct Page {
            repositories: Vec<Repo>,
        }
        let mut out = Vec::new();
        for page in 1.. {
            let batch: Page = self
                .get(
                    &format!("/installation/repositories?per_page=100&page={page}"),
                    Auth::Token(token),
                )
                .await?;
            let last = batch.repositories.len() < 100;
            out.extend(batch.repositories);
            if last {
                break;
            }
        }
        Ok(out)
    }

    /// Revoke an installation token before it expires.
    pub async fn revoke_token(&self, token: &str) -> Result<()> {
        match self
            .call(
                reqwest::Method::DELETE,
                "/installation/token",
                Auth::Token(token),
                None,
            )
            .await
        {
            // Already expired or revoked.
            Err(GithubError::Status { status: 401, .. }) => Ok(()),
            other => other.map(|_| ()),
        }
    }

    /// The user ID of the app's bot, `<slug>[bot]`.
    pub async fn bot_user_id(&self, slug: &str) -> Result<Option<u64>> {
        let path = format!("/users/{}%5Bbot%5D", segment(slug)?);
        Ok(optional(self.get::<GithubUser>(&path, Auth::None).await)?.map(|u| u.id))
    }

    /// Where a user authorizes the app to act as them.
    pub fn authorize_url(
        &self,
        client_id: &str,
        state: &str,
        redirect_uri: Option<&str>,
    ) -> String {
        let mut url = reqwest::Url::parse(&format!("{}/login/oauth/authorize", self.web_url))
            .expect("the web URL parses");
        url.query_pairs_mut()
            .append_pair("client_id", client_id)
            .append_pair("state", state);
        if let Some(r) = redirect_uri {
            url.query_pairs_mut().append_pair("redirect_uri", r);
        }
        url.into()
    }

    /// Where an org admin installs the app, with `state` coming back on the
    /// app's setup URL.
    pub fn install_url(&self, slug: &str, state: &str) -> String {
        format!(
            "{}/apps/{slug}/installations/new?state={state}",
            self.web_url
        )
    }

    /// Where the manifest form posts: a personal app, or one owned by `org`.
    pub fn new_app_url(&self, org: Option<&str>, state: &str) -> String {
        match org {
            Some(org) => format!(
                "{}/organizations/{org}/settings/apps/new?state={state}",
                self.web_url
            ),
            None => format!("{}/settings/apps/new?state={state}", self.web_url),
        }
    }

    async fn oauth(&self, form: &[(&str, &str)]) -> Result<UserToken> {
        let resp = self
            .http
            .post(format!("{}/login/oauth/access_token", self.web_url))
            .header("accept", "application/json")
            .form(form)
            .send()
            .await?;
        let status = resp.status().as_u16();
        let v: Value = resp.json().await?;
        if let Some(err) = v["error"].as_str() {
            return Err(GithubError::Status {
                status: 400,
                message: v["error_description"].as_str().unwrap_or(err).to_owned(),
            });
        }
        if status >= 400 {
            return Err(GithubError::Status {
                status,
                message: v.to_string(),
            });
        }
        let access_token = v["access_token"]
            .as_str()
            .ok_or_else(|| GithubError::Transport("no access_token".into()))?
            .to_owned();
        Ok(UserToken {
            access_token,
            refresh_token: v["refresh_token"].as_str().map(str::to_owned),
            expires_at: v["expires_in"]
                .as_i64()
                .map(|s| OffsetDateTime::now_utc() + time::Duration::seconds(s)),
        })
    }

    pub async fn exchange_user_code(
        &self,
        client_id: &str,
        client_secret: &str,
        code: &str,
    ) -> Result<UserToken> {
        self.oauth(&[
            ("client_id", client_id),
            ("client_secret", client_secret),
            ("code", code),
        ])
        .await
    }

    pub async fn refresh_user_token(
        &self,
        client_id: &str,
        client_secret: &str,
        refresh_token: &str,
    ) -> Result<UserToken> {
        self.oauth(&[
            ("client_id", client_id),
            ("client_secret", client_secret),
            ("grant_type", "refresh_token"),
            ("refresh_token", refresh_token),
        ])
        .await
    }

    pub async fn user(&self, token: &str) -> Result<GithubUser> {
        self.get("/user", Auth::Token(token)).await
    }

    /// The user's email addresses; needs the app's "Email addresses: read"
    /// account permission, which GitHub otherwise answers with 403 or 404.
    pub async fn user_emails(&self, token: &str) -> Result<Vec<GithubEmail>> {
        self.get("/user/emails?per_page=100", Auth::Token(token))
            .await
    }

    /// The user's own permissions on `owner/repo`; None when they can't see it.
    pub async fn repo_permissions(
        &self,
        token: &str,
        owner: &str,
        repo: &str,
    ) -> Result<Option<RepoPermissions>> {
        #[derive(Deserialize)]
        struct Repo {
            #[serde(default)]
            permissions: RepoPermissions,
        }
        let path = format!("/repos/{}/{}", segment(owner)?, segment(repo)?);
        Ok(optional(self.get::<Repo>(&path, Auth::Token(token)).await)?.map(|r| r.permissions))
    }
}

fn header(resp: &reqwest::Response, name: &str) -> Option<i64> {
    resp.headers().get(name)?.to_str().ok()?.parse().ok()
}

fn decode<T: serde::de::DeserializeOwned>(path: &str, v: Value) -> Result<T> {
    serde_json::from_value(v)
        .map_err(|e| GithubError::Transport(format!("{path}: unexpected response: {e}")))
}

fn optional<T>(r: Result<T>) -> Result<Option<T>> {
    match r {
        Ok(v) => Ok(Some(v)),
        Err(e) if e.not_found() => Ok(None),
        Err(e) => Err(e),
    }
}

/// A path segment: GitHub names (owners, repositories, slugs, codes) only.
fn segment(s: &str) -> Result<&str> {
    let ok = !s.is_empty()
        && s != "."
        && s != ".."
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'));
    if ok {
        Ok(s)
    } else {
        Err(GithubError::Invalid(format!("{s:?} isn't a GitHub name")))
    }
}

/// `owner/name` of a repository, lowercased, from `github.com/owner/name`
/// paths as git sends them (`owner/name.git`, `owner/name/info/refs`).
pub fn parse_repo(path: &str) -> Option<(String, String)> {
    let mut parts = path.trim_start_matches('/').split('/');
    let owner = parts.next()?.to_ascii_lowercase();
    let name = parts.next()?.trim_end_matches(".git").to_ascii_lowercase();
    (segment(&owner).is_ok() && segment(&name).is_ok()).then_some((owner, name))
}

/// Whether `jwt` is RS256-signed by the RSA public key (PKCS#1 DER, base64):
/// what a fake GitHub checks.
pub fn verify_jwt(public_der_b64: &str, jwt: &str) -> bool {
    let Ok(der) = data_encoding::BASE64.decode(
        public_der_b64
            .chars()
            .filter(|c| !c.is_whitespace())
            .collect::<String>()
            .as_bytes(),
    ) else {
        return false;
    };
    let Some((input, sig)) = jwt.rsplit_once('.') else {
        return false;
    };
    let Ok(sig) = data_encoding::BASE64URL_NOPAD.decode(sig.as_bytes()) else {
        return false;
    };
    ring::signature::UnparsedPublicKey::new(&ring::signature::RSA_PKCS1_2048_8192_SHA256, der)
        .verify(input.as_bytes(), &sig)
        .is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repos_from_git_paths() {
        assert_eq!(
            parse_repo("Acme/API.git"),
            Some(("acme".into(), "api".into()))
        );
        assert_eq!(
            parse_repo("/acme/api/info/refs"),
            Some(("acme".into(), "api".into()))
        );
        assert_eq!(parse_repo("acme"), None);
        assert_eq!(parse_repo("acme/../x"), None);
    }

    #[test]
    fn manifests_without_a_public_hostname() {
        let cli = manifest(
            "A",
            "https://github.com",
            "http://127.0.0.1:9/callback",
            None,
            None,
            false,
            false,
        );
        assert!(cli.get("setup_url").is_none());
        assert_eq!(cli["public"], false);
        assert_eq!(
            cli["callback_urls"],
            json!(["http://127.0.0.1/callback", "anastro://github/callback"])
        );
        let ui = manifest(
            "A",
            "https://github.com",
            "http://localhost:7480/settings/github",
            None,
            Some("http://localhost:7480"),
            false,
            true,
        );
        assert_eq!(ui["setup_url"], "http://localhost:7480/settings/github");
        assert_eq!(ui["callback_urls"][2], "http://localhost:7480/settings");
        assert_eq!(ui["hook_attributes"]["active"], false);
        assert_eq!(ui["public"], true);
        let app = manifest(
            "A",
            "https://github.com",
            "http://127.0.0.1:9/callback",
            None,
            Some("http://0123456789abcdef0123456789abcdef.anastro.localhost:55583"),
            false,
            false,
        );
        assert!(app.get("setup_url").is_none());
        let public = manifest(
            "A",
            "https://anastro.example",
            "http://127.0.0.1:9/callback",
            Some("https://anastro.example"),
            Some("http://0123456789abcdef0123456789abcdef.anastro.localhost:55583/"),
            false,
            false,
        );
        assert_eq!(
            public["setup_url"],
            "https://anastro.example/v1/integrations/github/setup"
        );
        // The tunnel's hooks hostname: webhooks, and the redirect store
        // every client's account links come back to.
        assert_eq!(
            public["hook_attributes"]["url"],
            "https://anastro.example/v1/integrations/github/webhook"
        );
        assert_eq!(
            public["callback_urls"][2],
            "https://anastro.example/v1/redirects/github"
        );
    }

    #[test]
    fn webhook_signatures() {
        let sig = sign_webhook("s3cret", b"{}");
        assert!(verify_webhook("s3cret", b"{}", &sig));
        assert!(!verify_webhook("other", b"{}", &sig));
        assert!(!verify_webhook("s3cret", b"{ }", &sig));
        assert!(!verify_webhook("s3cret", b"{}", "sha1=00"));
        assert!(!verify_webhook("", b"{}", &sign_webhook("", b"{}")));
    }

    #[test]
    fn signs_app_jwts() {
        let key = AppKey::new(42, include_str!("../tests/fixtures/app-key.pem")).unwrap();
        let jwt = key.jwt(OffsetDateTime::from_unix_timestamp(1_000_000).unwrap());
        let parts: Vec<&str> = jwt.split('.').collect();
        assert_eq!(parts.len(), 3);
        let claims: Value = serde_json::from_slice(
            &data_encoding::BASE64URL_NOPAD
                .decode(parts[1].as_bytes())
                .unwrap(),
        )
        .unwrap();
        assert_eq!(claims["iss"], "42");
        assert_eq!(
            claims["exp"].as_i64().unwrap() - claims["iat"].as_i64().unwrap(),
            600
        );
        assert!(verify_jwt(
            include_str!("../tests/fixtures/app-key.pub.der.b64"),
            &jwt
        ));
        assert!(AppKey::new(1, "-----BEGIN RSA PRIVATE KEY-----\nAAAA\n").is_err());
    }
}
