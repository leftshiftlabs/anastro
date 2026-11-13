//! The client side of the MCP authorization spec (§19.9): protected-resource
//! metadata (RFC 9728), authorization server metadata (RFC 8414, then
//! OpenID Connect discovery), dynamic client registration (RFC 7591), the
//! authorization code grant with PKCE (S256) and resource indicators
//! (RFC 8707), refreshing, and revoking (RFC 7009).

use reqwest::Url;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use super::reach::Blocked;
use super::{BodyError, McpClient, read_bytes};

#[derive(Debug, thiserror::Error)]
pub enum OAuthError {
    #[error("couldn't reach {what}: {detail}")]
    Unreachable { what: &'static str, detail: String },
    #[error("{0}")]
    Discovery(String),
    #[error("the authorization server refused: {0}")]
    Rejected(String),
    #[error("the authorization server's answer: {0}")]
    Invalid(String),
}

pub type Result<T, E = OAuthError> = std::result::Result<T, E>;

/// RFC 8414's fields that matter here.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServerMetadata {
    pub issuer: String,
    #[serde(default)]
    pub authorization_response_iss_parameter_supported: bool,
    pub authorization_endpoint: String,
    pub token_endpoint: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub registration_endpoint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revocation_endpoint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scopes_supported: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code_challenge_methods_supported: Option<Vec<String>>,
}

/// Where and how to authorize for one MCP server.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Discovery {
    /// The resource indicator: the protected-resource metadata's `resource`,
    /// else the server's URL.
    pub resource: String,
    pub scope: Option<String>,
    pub server: ServerMetadata,
}

/// A client of the authorization server: registered by `apid`, or by hand.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Client {
    pub client_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_secret: Option<String>,
    /// `none`, `client_secret_post` or `client_secret_basic`.
    pub auth_method: String,
}

impl Client {
    pub fn manual(client_id: String, client_secret: Option<String>) -> Self {
        let auth_method = if client_secret.is_some() {
            "client_secret_basic"
        } else {
            "none"
        };
        Self {
            client_id,
            client_secret,
            auth_method: auth_method.into(),
        }
    }
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Tokens {
    pub access_token: String,
    #[serde(default)]
    pub token_type: Option<String>,
    #[serde(default)]
    pub refresh_token: Option<String>,
    #[serde(default)]
    pub expires_in: Option<i64>,
    #[serde(default)]
    pub scope: Option<String>,
}

impl std::fmt::Debug for Tokens {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Tokens")
            .field("expires_in", &self.expires_in)
            .field("scope", &self.scope)
            .finish_non_exhaustive()
    }
}

/// A PKCE verifier and its S256 challenge.
pub struct Pkce {
    pub verifier: String,
    pub challenge: String,
}

pub fn pkce() -> Pkce {
    let verifier = data_encoding::BASE64URL_NOPAD.encode(&crate::seal::random::<32>());
    let challenge = challenge(&verifier);
    Pkce {
        verifier,
        challenge,
    }
}

pub fn challenge(verifier: &str) -> String {
    data_encoding::BASE64URL_NOPAD.encode(&Sha256::digest(verifier.as_bytes()))
}

/// `/.well-known/<name>` for `url`: with the path inserted after it (RFC
/// 8414 §3.1, RFC 9728 §3.1), then at the root.
fn well_known(url: &Url, name: &str) -> Vec<String> {
    let path = url.path().trim_end_matches('/');
    let origin = url.origin().ascii_serialization();
    let mut out = Vec::new();
    if !path.is_empty() {
        out.push(format!("{origin}/.well-known/{name}{path}"));
    }
    out.push(format!("{origin}/.well-known/{name}"));
    out
}

/// A request's error without its URL, or why the address was refused.
fn detail(e: reqwest::Error) -> String {
    match Blocked::of(&e) {
        Some(b) => b.to_string(),
        None => e.without_url().to_string(),
    }
}

fn parse(url: &str) -> Result<Url> {
    Url::parse(url).map_err(|_| OAuthError::Discovery("not a valid URL".into()))
}

fn normalized(url: &Url) -> String {
    let mut url = url.clone();
    url.set_fragment(None);
    if url.path().len() > 1 {
        let path = url.path().trim_end_matches('/').to_owned();
        url.set_path(&path);
    }
    url.to_string()
}

fn response_error(error: BodyError, what: &'static str) -> OAuthError {
    match error {
        BodyError::Limit(detail) => OAuthError::Invalid(format!("{what}: {detail}")),
        BodyError::Transport(detail) => OAuthError::Unreachable { what, detail },
    }
}

impl McpClient {
    /// Refuse an endpoint at an address `apid` may not reach.
    fn reachable(&self, url: &str, what: &'static str) -> Result<()> {
        self.reach
            .check_url(url)
            .map_err(|e| OAuthError::Unreachable {
                what,
                detail: e.to_string(),
            })
    }

    async fn get_json(&self, source: &Url, url: &str, what: &'static str) -> Result<Option<Value>> {
        let target = parse(url)?;
        self.reach
            .check_discovered(source, &target)
            .map_err(|e| OAuthError::Unreachable {
                what,
                detail: e.to_string(),
            })?;
        let res = self
            .http
            .get(target)
            .header("accept", "application/json")
            .send()
            .await
            .map_err(|e| OAuthError::Unreachable {
                what,
                detail: detail(e),
            })?;
        if !res.status().is_success() {
            return Ok(None);
        }
        let body = read_bytes(res, self.limits.response_bytes)
            .await
            .map_err(|e| response_error(e, what))?;
        Ok(serde_json::from_slice(&body).ok())
    }

    fn discovered_url(&self, source: &Url, url: &str, what: &'static str) -> Result<Url> {
        let target = parse(url)?;
        self.reach
            .check_discovered(source, &target)
            .map_err(|e| OAuthError::Unreachable {
                what,
                detail: e.to_string(),
            })?;
        Ok(target)
    }

    fn validate_metadata(&self, expected_issuer: &Url, meta: &ServerMetadata) -> Result<()> {
        let issuer = self.discovered_url(
            expected_issuer,
            &meta.issuer,
            "the authorization server issuer",
        )?;
        if normalized(&issuer) != normalized(expected_issuer) {
            return Err(OAuthError::Discovery(format!(
                "authorization server metadata has issuer {}, expected {}",
                issuer, expected_issuer
            )));
        }
        for (url, what) in [
            (&meta.authorization_endpoint, "the authorization endpoint"),
            (&meta.token_endpoint, "the token endpoint"),
        ] {
            self.discovered_url(&issuer, url, what)?;
        }
        for (url, what) in [
            (
                meta.registration_endpoint.as_deref(),
                "the registration endpoint",
            ),
            (
                meta.revocation_endpoint.as_deref(),
                "the revocation endpoint",
            ),
        ] {
            if let Some(url) = url {
                self.discovered_url(&issuer, url, what)?;
            }
        }
        Ok(())
    }

    /// Find the authorization server for the MCP server at `server_url`.
    /// `resource_metadata` and `scope` come from its 401, when it gave them.
    pub async fn discover(
        &self,
        server_url: &str,
        resource_metadata: Option<&str>,
        scope: Option<&str>,
    ) -> Result<Discovery> {
        self.reachable(server_url, "the MCP server")?;
        let server = parse(server_url)?;
        let candidates = match resource_metadata {
            Some(u) => vec![u.to_owned()],
            None => well_known(&server, "oauth-protected-resource"),
        };
        let mut prm = None;
        for u in candidates {
            if let Some(v) = self
                .get_json(&server, &u, "the protected-resource metadata")
                .await?
                .filter(|v| v.is_object())
            {
                prm = Some(v);
                break;
            }
        }
        let resource = prm
            .as_ref()
            .and_then(|p| p["resource"].as_str())
            .map(str::to_owned)
            .unwrap_or_else(|| {
                let mut u = server.clone();
                u.set_fragment(None);
                u.to_string()
            });
        self.discovered_url(&server, &resource, "the protected resource")?;
        let issuer = prm
            .as_ref()
            .and_then(|p| p["authorization_servers"][0].as_str())
            .map(str::to_owned);
        let scope = scope.map(str::to_owned).or_else(|| {
            prm.as_ref()
                .and_then(|p| p["scopes_supported"].as_array())
                .map(|s| {
                    s.iter()
                        .filter_map(Value::as_str)
                        .collect::<Vec<_>>()
                        .join(" ")
                })
                .filter(|s| !s.is_empty())
        });
        let issuer_url = match &issuer {
            Some(i) => self.discovered_url(&server, i, "the authorization server")?,
            None => {
                let mut u = server.clone();
                u.set_path("");
                u.set_query(None);
                u
            }
        };
        let mut candidates = well_known(&issuer_url, "oauth-authorization-server");
        candidates.extend(
            well_known(&issuer_url, "openid-configuration")
                .into_iter()
                .take(1),
        );
        let path = issuer_url.path().trim_end_matches('/');
        if !path.is_empty() {
            candidates.push(format!(
                "{}{path}/.well-known/openid-configuration",
                issuer_url.origin().ascii_serialization()
            ));
        }
        let mut meta = None;
        for u in candidates {
            if let Some(v) = self
                .get_json(&issuer_url, &u, "the authorization server")
                .await?
                && let Ok(m) = serde_json::from_value::<ServerMetadata>(v)
            {
                meta = Some(m);
                break;
            }
        }
        let server_meta = match (meta, issuer) {
            (Some(m), _) => m,
            (None, Some(i)) => {
                return Err(OAuthError::Discovery(format!(
                    "{i} publishes no authorization server metadata"
                )));
            }
            (None, None) => {
                return Err(OAuthError::Discovery(
                    "the server describes no OAuth authorization (RFC 9728 or RFC 8414)".into(),
                ));
            }
        };
        self.validate_metadata(&issuer_url, &server_meta)?;
        if let Some(methods) = &server_meta.code_challenge_methods_supported
            && !methods.iter().any(|m| m == "S256")
        {
            return Err(OAuthError::Discovery(
                "the authorization server doesn't support PKCE with S256".into(),
            ));
        }
        Ok(Discovery {
            resource,
            scope,
            server: server_meta,
        })
    }

    /// Register a client for `redirect_uri` (RFC 7591).
    pub async fn register(&self, meta: &ServerMetadata, redirect_uri: &str) -> Result<Client> {
        let issuer = parse(&meta.issuer)?;
        self.reachable(&meta.issuer, "the authorization server issuer")?;
        self.validate_metadata(&issuer, meta)?;
        let Some(endpoint) = &meta.registration_endpoint else {
            return Err(OAuthError::Discovery(
                "the authorization server takes no registrations: give a client ID".into(),
            ));
        };
        self.reachable(endpoint, "the registration endpoint")?;
        let res = self
            .http
            .post(endpoint)
            .json(&json!({
                "client_name": "Anastro",
                "redirect_uris": [redirect_uri],
                "grant_types": ["authorization_code", "refresh_token"],
                "response_types": ["code"],
                "token_endpoint_auth_method": "none",
            }))
            .send()
            .await
            .map_err(|e| OAuthError::Unreachable {
                what: "the registration endpoint",
                detail: detail(e),
            })?;
        let status = res.status();
        let limit = if status.is_success() {
            self.limits.response_bytes
        } else {
            self.limits.error_bytes
        };
        let body = read_bytes(res, limit)
            .await
            .map_err(|e| response_error(e, "the registration endpoint"))?;
        let body: Value = serde_json::from_slice(&body).unwrap_or_default();
        if !status.is_success() {
            return Err(OAuthError::Rejected(format!(
                "registration: {}",
                error_text(&body, status.as_u16())
            )));
        }
        let client_id = body["client_id"]
            .as_str()
            .ok_or_else(|| OAuthError::Invalid("registration without a client_id".into()))?
            .to_owned();
        let client_secret = body["client_secret"].as_str().map(str::to_owned);
        let auth_method = body["token_endpoint_auth_method"]
            .as_str()
            .map(str::to_owned)
            .unwrap_or_else(|| {
                if client_secret.is_some() {
                    "client_secret_basic".into()
                } else {
                    "none".into()
                }
            });
        Ok(Client {
            client_id,
            client_secret,
            auth_method,
        })
    }

    /// Redeem an authorization code.
    pub async fn exchange(
        &self,
        token_endpoint: &str,
        client: &Client,
        code: &str,
        verifier: &str,
        redirect_uri: &str,
        resource: &str,
    ) -> Result<Tokens> {
        self.token(
            token_endpoint,
            client,
            &[
                ("grant_type", "authorization_code"),
                ("code", code),
                ("code_verifier", verifier),
                ("redirect_uri", redirect_uri),
                ("resource", resource),
            ],
            resource,
        )
        .await
    }

    pub async fn refresh(
        &self,
        token_endpoint: &str,
        client: &Client,
        refresh_token: &str,
        resource: &str,
    ) -> Result<Tokens> {
        self.token(
            token_endpoint,
            client,
            &[
                ("grant_type", "refresh_token"),
                ("refresh_token", refresh_token),
                ("resource", resource),
            ],
            resource,
        )
        .await
    }

    /// Revoke a token (RFC 7009); `hint` is its `token_type_hint`.
    pub async fn revoke(
        &self,
        endpoint: &str,
        client: &Client,
        token: &str,
        hint: &str,
        resource: &str,
    ) -> Result<()> {
        let resource = parse(resource)?;
        self.discovered_url(&resource, endpoint, "the revocation endpoint")?;
        let res = self
            .authenticated(
                endpoint,
                client,
                &[("token", token), ("token_type_hint", hint)],
            )
            .send()
            .await
            .map_err(|e| OAuthError::Unreachable {
                what: "the revocation endpoint",
                detail: detail(e),
            })?;
        let status = res.status();
        if !status.is_success() {
            let body = read_bytes(res, self.limits.error_bytes)
                .await
                .map_err(|e| response_error(e, "the revocation endpoint"))?;
            let body: Value = serde_json::from_slice(&body).unwrap_or_default();
            return Err(OAuthError::Rejected(error_text(&body, status.as_u16())));
        }
        Ok(())
    }

    /// A form POST to the authorization server, as `client`.
    fn authenticated(
        &self,
        endpoint: &str,
        client: &Client,
        params: &[(&str, &str)],
    ) -> reqwest::RequestBuilder {
        let mut form: Vec<(&str, &str)> = params.to_vec();
        let mut req = self
            .http
            .post(endpoint)
            .header("accept", "application/json");
        match (client.auth_method.as_str(), &client.client_secret) {
            ("client_secret_basic", Some(secret)) => {
                req = req.basic_auth(&client.client_id, Some(secret));
            }
            ("client_secret_post", Some(secret)) => {
                form.push(("client_id", &client.client_id));
                form.push(("client_secret", secret));
            }
            _ => form.push(("client_id", &client.client_id)),
        }
        req.form(&form)
    }

    async fn token(
        &self,
        endpoint: &str,
        client: &Client,
        params: &[(&str, &str)],
        resource: &str,
    ) -> Result<Tokens> {
        let resource = parse(resource)?;
        self.discovered_url(&resource, endpoint, "the token endpoint")?;
        let res = self
            .authenticated(endpoint, client, params)
            .send()
            .await
            .map_err(|e| OAuthError::Unreachable {
                what: "the token endpoint",
                detail: detail(e),
            })?;
        let status = res.status();
        let limit = if status.is_success() {
            self.limits.response_bytes
        } else {
            self.limits.error_bytes
        };
        let body = read_bytes(res, limit)
            .await
            .map_err(|e| response_error(e, "the token endpoint"))?;
        let body: Value = serde_json::from_slice(&body).unwrap_or_default();
        if !status.is_success() {
            return Err(OAuthError::Rejected(error_text(&body, status.as_u16())));
        }
        let tokens: Tokens = serde_json::from_value(body)
            .map_err(|e| OAuthError::Invalid(format!("token response: {e}")))?;
        if tokens
            .token_type
            .as_deref()
            .is_some_and(|t| !t.eq_ignore_ascii_case("bearer"))
        {
            return Err(OAuthError::Invalid("not a bearer token".into()));
        }
        Ok(tokens)
    }
}

/// The authorization request's URL.
pub fn authorize_url(
    meta: &ServerMetadata,
    client_id: &str,
    redirect_uri: &str,
    state: &str,
    challenge: &str,
    resource: &str,
    scope: Option<&str>,
) -> Result<String> {
    let mut url = parse(&meta.authorization_endpoint)?;
    {
        let mut q = url.query_pairs_mut();
        q.append_pair("response_type", "code")
            .append_pair("client_id", client_id)
            .append_pair("redirect_uri", redirect_uri)
            .append_pair("state", state)
            .append_pair("code_challenge", challenge)
            .append_pair("code_challenge_method", "S256")
            .append_pair("resource", resource);
        if let Some(s) = scope.filter(|s| !s.is_empty()) {
            q.append_pair("scope", s);
        }
    }
    Ok(url.to_string())
}

fn error_text(body: &Value, status: u16) -> String {
    let text: String = match (body["error"].as_str(), body["error_description"].as_str()) {
        (Some(e), Some(d)) => format!("{e}: {d}"),
        (Some(e), None) => e.to_owned(),
        _ => format!("status {status}"),
    };
    text.chars().filter(|c| !c.is_control()).take(200).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn well_known_paths() {
        let u = Url::parse("https://as.example/tenant1/").unwrap();
        assert_eq!(
            well_known(&u, "oauth-authorization-server"),
            vec![
                "https://as.example/.well-known/oauth-authorization-server/tenant1",
                "https://as.example/.well-known/oauth-authorization-server",
            ]
        );
        let u = Url::parse("https://mcp.example").unwrap();
        assert_eq!(
            well_known(&u, "oauth-protected-resource"),
            vec!["https://mcp.example/.well-known/oauth-protected-resource"]
        );
    }

    #[test]
    fn pkce_is_s256() {
        // RFC 7636 appendix B.
        assert_eq!(
            challenge("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk"),
            "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
        );
        let p = pkce();
        assert_eq!(p.verifier.len(), 43);
        assert_eq!(challenge(&p.verifier), p.challenge);
    }

    #[test]
    fn authorization_url_has_pkce_and_resource() {
        let meta = ServerMetadata {
            issuer: "https://as.example".into(),
            authorization_response_iss_parameter_supported: false,
            authorization_endpoint: "https://as.example/authorize?x=1".into(),
            token_endpoint: "https://as.example/token".into(),
            registration_endpoint: None,
            revocation_endpoint: None,
            scopes_supported: None,
            code_challenge_methods_supported: None,
        };
        let u = authorize_url(
            &meta,
            "c1",
            "https://a.example/cb",
            "s",
            "ch",
            "https://mcp.example/mcp",
            Some("read write"),
        )
        .unwrap();
        let u = Url::parse(&u).unwrap();
        let q: std::collections::HashMap<_, _> = u.query_pairs().into_owned().collect();
        assert_eq!(q["x"], "1");
        assert_eq!(q["code_challenge_method"], "S256");
        assert_eq!(q["resource"], "https://mcp.example/mcp");
        assert_eq!(q["scope"], "read write");
        assert_eq!(q["redirect_uri"], "https://a.example/cb");
    }
}
