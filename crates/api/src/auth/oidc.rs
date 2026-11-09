//! OIDC providers (§18.2): the authorization code flow with PKCE and a
//! nonce, and ID tokens verified against the issuer's discovered keys
//! (signature, issuer, audience, expiry, nonce).

use std::future::Future;
use std::pin::Pin;
use std::time::{Duration, Instant};

use openidconnect::core::{
    CoreAuthenticationFlow, CoreClient, CoreJsonWebKey, CoreJwsSigningAlgorithm,
    CoreProviderMetadata,
};
use openidconnect::{
    AccessTokenHash, AuthorizationCode, ClientId, ClientSecret, CsrfToken, IssuerUrl, Nonce,
    OAuth2TokenResponse, PkceCodeChallenge, PkceCodeVerifier, RedirectUrl, Scope, TokenResponse,
};
use serde::{Deserialize, Serialize};
use tokio::sync::Mutex;

/// Discovered metadata and keys are refetched after this long, or sooner
/// when a token's key isn't among them.
const METADATA_TTL: Duration = Duration::from_secs(3600);
/// The most `apid` reads of any response from a provider.
const MAX_RESPONSE: usize = 1 << 20;

/// One `[[auth.oidc]]`, its client secret resolved.
#[derive(Clone, Serialize, Deserialize)]
pub struct ProviderConfig {
    pub name: String,
    pub issuer: String,
    pub client_id: String,
    pub client_secret: String,
    #[serde(default)]
    pub allowed_domains: Vec<String>,
    #[serde(default)]
    pub org: Option<String>,
    /// `auto_provision.role`, if the provider provisions.
    #[serde(default)]
    pub provision_role: Option<String>,
    pub group_claim: String,
    /// `(group, role)`.
    #[serde(default)]
    pub role_mappings: Vec<(String, String)>,
    /// Emails count as verified when ID tokens don't say.
    #[serde(default)]
    pub trust_email: bool,
}

impl std::fmt::Debug for ProviderConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProviderConfig")
            .field("name", &self.name)
            .field("issuer", &self.issuer)
            .field("client_id", &self.client_id)
            .finish_non_exhaustive()
    }
}

#[derive(Debug)]
pub struct Error(String);

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Error {}

fn error(what: &str, e: impl std::fmt::Display) -> Error {
    Error(format!("{what}: {e}"))
}

/// openidconnect's HTTP client: reqwest without redirects, with a size limit.
struct Http(reqwest::Client);

impl<'c> openidconnect::AsyncHttpClient<'c> for Http {
    type Error = Error;
    type Future =
        Pin<Box<dyn Future<Output = Result<openidconnect::HttpResponse, Self::Error>> + Send + 'c>>;

    fn call(&'c self, request: openidconnect::HttpRequest) -> Self::Future {
        Box::pin(async move {
            let (parts, body) = request.into_parts();
            let resp = self
                .0
                .request(parts.method, parts.uri.to_string())
                .headers(parts.headers)
                .body(body)
                .send()
                .await
                .map_err(|e| error("request", e))?;
            if resp
                .content_length()
                .is_some_and(|n| n > MAX_RESPONSE as u64)
            {
                return Err(Error("response too large".into()));
            }
            let status = resp.status();
            let headers = resp.headers().clone();
            let body = resp.bytes().await.map_err(|e| error("response", e))?;
            if body.len() > MAX_RESPONSE {
                return Err(Error("response too large".into()));
            }
            let mut out = openidconnect::http::Response::new(body.to_vec());
            *out.status_mut() = status;
            *out.headers_mut() = headers;
            Ok(out)
        })
    }
}

pub struct Provider {
    pub config: ProviderConfig,
    http: Http,
    metadata: Mutex<Option<(Instant, CoreProviderMetadata)>>,
}

/// What a verified ID token says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Verified {
    pub issuer: String,
    pub subject: String,
    /// Lowercase, and only when the provider says it's verified.
    pub email: Option<String>,
    pub name: Option<String>,
    pub groups: Vec<String>,
}

impl Provider {
    pub fn new(config: ProviderConfig) -> Self {
        let http = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(20))
            .user_agent(concat!("anastro/", env!("CARGO_PKG_VERSION")))
            .build()
            .expect("http client builds");
        Self {
            config,
            http: Http(http),
            metadata: Mutex::new(None),
        }
    }

    async fn metadata(&self, refresh: bool) -> Result<CoreProviderMetadata, Error> {
        let mut cached = self.metadata.lock().await;
        if let Some((at, m)) = cached.as_ref()
            && !refresh
            && at.elapsed() < METADATA_TTL
        {
            return Ok(m.clone());
        }
        let issuer = IssuerUrl::new(self.config.issuer.clone()).map_err(|e| error("issuer", e))?;
        let m = CoreProviderMetadata::discover_async(issuer, &self.http)
            .await
            .map_err(|e| error("discovery", e))?;
        *cached = Some((Instant::now(), m.clone()));
        Ok(m)
    }

    fn client(
        &self,
        metadata: CoreProviderMetadata,
        redirect_uri: &str,
    ) -> Result<OidcClient, Error> {
        Ok(CoreClient::from_provider_metadata(
            metadata,
            ClientId::new(self.config.client_id.clone()),
            Some(ClientSecret::new(self.config.client_secret.clone())),
        )
        .set_redirect_uri(
            RedirectUrl::new(redirect_uri.to_owned()).map_err(|e| error("redirect URI", e))?,
        ))
    }

    /// A fresh nonce and PKCE verifier, kept server-side until the callback.
    pub fn secrets() -> (String, String) {
        let (_, verifier) = PkceCodeChallenge::new_random_sha256();
        (
            Nonce::new_random().secret().clone(),
            verifier.secret().clone(),
        )
    }

    /// Where to send the browser: the provider's authorization endpoint with
    /// `state`, the nonce and the verifier's PKCE challenge.
    pub async fn authorize_url(
        &self,
        redirect_uri: &str,
        state: &str,
        nonce: &str,
        pkce_verifier: &str,
    ) -> Result<url::Url, Error> {
        let client = self.client(self.metadata(false).await?, redirect_uri)?;
        let challenge = PkceCodeChallenge::from_code_verifier_sha256(&PkceCodeVerifier::new(
            pkce_verifier.to_owned(),
        ));
        let (state, nonce) = (state.to_owned(), nonce.to_owned());
        let (url, _, _) = client
            .authorize_url(
                CoreAuthenticationFlow::AuthorizationCode,
                move || CsrfToken::new(state),
                move || Nonce::new(nonce),
            )
            .add_scope(Scope::new("email".into()))
            .add_scope(Scope::new("profile".into()))
            .set_pkce_challenge(challenge)
            .url();
        Ok(url)
    }

    /// Redeem `code` and verify the ID token that comes back.
    pub async fn verify(
        &self,
        code: &str,
        pkce_verifier: &str,
        redirect_uri: &str,
        nonce: &str,
    ) -> Result<Verified, Error> {
        let mut client = self.client(self.metadata(false).await?, redirect_uri)?;
        let token = client
            .exchange_code(AuthorizationCode::new(code.to_owned()))
            .map_err(|e| error("token endpoint", e))?
            .set_pkce_verifier(PkceCodeVerifier::new(pkce_verifier.to_owned()))
            .request_async(&self.http)
            .await
            .map_err(|e| error("redeeming the code", e))?;
        let id_token = token
            .id_token()
            .ok_or_else(|| Error("the provider sent no ID token".into()))?;
        let nonce = Nonce::new(nonce.to_owned());
        let checked = id_token.claims(&verifier(&client), &nonce).cloned();
        let claims = match checked {
            Ok(c) => c,
            Err(first) => {
                // Perhaps a key the provider rotated in since discovery.
                client = self.client(self.metadata(true).await?, redirect_uri)?;
                id_token
                    .claims(&verifier(&client), &nonce)
                    .map_err(|e| error("ID token", format!("{first}; then {e}")))?
                    .clone()
            }
        };
        if let Some(expected) = claims.access_token_hash() {
            let verifier = verifier(&client);
            let alg = id_token.signing_alg().map_err(|e| error("ID token", e))?;
            let key = id_token
                .signing_key(&verifier)
                .map_err(|e| error("ID token", e))?;
            let actual = AccessTokenHash::from_token(token.access_token(), alg, key)
                .map_err(|e| error("at_hash", e))?;
            if actual != *expected {
                return Err(Error(
                    "ID token: at_hash doesn't match the access token".into(),
                ));
            }
        }
        let verified = claims.email_verified().unwrap_or(self.config.trust_email);
        let email = claims
            .email()
            .filter(|_| verified)
            .map(|e| e.as_str().to_ascii_lowercase());
        let name = claims
            .name()
            .and_then(|n| n.get(None))
            .map(|n| n.as_str().to_owned());
        Ok(Verified {
            issuer: claims.issuer().as_str().to_owned(),
            subject: claims.subject().as_str().to_owned(),
            email,
            name,
            groups: groups(&id_token.to_string(), &self.config.group_claim),
        })
    }

    /// Whether `email`'s domain is one of the provider's allowed domains.
    pub fn email_allowed(&self, email: &str) -> bool {
        email.rsplit_once('@').is_some_and(|(_, domain)| {
            self.config
                .allowed_domains
                .iter()
                .any(|d| d.eq_ignore_ascii_case(domain))
        })
    }

    /// The roles `groups` map to.
    pub fn roles(&self, groups: &[String]) -> Vec<String> {
        self.config
            .role_mappings
            .iter()
            .filter(|(g, _)| groups.contains(g))
            .map(|(_, r)| r.clone())
            .collect()
    }
}

type OidcClient = CoreClient<
    openidconnect::EndpointSet,
    openidconnect::EndpointNotSet,
    openidconnect::EndpointNotSet,
    openidconnect::EndpointNotSet,
    openidconnect::EndpointMaybeSet,
    openidconnect::EndpointMaybeSet,
>;

/// Checks signature, issuer, audience and expiry, for asymmetric keys only.
fn verifier(client: &OidcClient) -> openidconnect::IdTokenVerifier<'_, CoreJsonWebKey> {
    client.id_token_verifier().set_allowed_algs([
        CoreJwsSigningAlgorithm::RsaSsaPkcs1V15Sha256,
        CoreJwsSigningAlgorithm::RsaSsaPkcs1V15Sha384,
        CoreJwsSigningAlgorithm::RsaSsaPkcs1V15Sha512,
        CoreJwsSigningAlgorithm::RsaSsaPssSha256,
        CoreJwsSigningAlgorithm::EcdsaP256Sha256,
        CoreJwsSigningAlgorithm::EcdsaP384Sha384,
        CoreJwsSigningAlgorithm::EdDsa,
    ])
}

/// The group claim of a verified ID token: a list of strings, or one string.
fn groups(jwt: &str, claim: &str) -> Vec<String> {
    let payload = jwt
        .split('.')
        .nth(1)
        .and_then(|p| data_encoding::BASE64URL_NOPAD.decode(p.as_bytes()).ok())
        .and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok());
    match payload.as_ref().and_then(|p| p.get(claim)) {
        Some(serde_json::Value::Array(items)) => items
            .iter()
            .filter_map(|i| i.as_str().map(str::to_owned))
            .collect(),
        Some(serde_json::Value::String(s)) => vec![s.clone()],
        _ => Vec::new(),
    }
}
