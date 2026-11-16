//! `anastroctl ui` (§15.1, §18.3): the web UI on loopback, forwarded over iroh
//! as this device, so the browser is you without a web session.
//!
//! Whatever reaches the port acts as you, so the proxy serves only the browser
//! it opened. The link carries an HTTP-authentication secret. Browsers bind
//! that credential to this exact origin, including its port, and page content
//! cannot read it. Unlike a localhost cookie, a request to another local port
//! cannot disclose it. The proxy also checks `Host`, `Origin`, Fetch Metadata,
//! methods, and navigation shape before it accepts the credential.
//!
//! Each proxy uses a random `<nonce>.anastro.localhost` hostname as well as
//! an ephemeral port. Browsers reserve `.localhost` for loopback, while the
//! hostname keeps a worker from an earlier use of the port out of this
//! origin. `anastro.localhost` is the stable WebAuthn RP ID, so passkeys
//! survive launches without reusing a browser origin. The proxy holds the
//! port on both `::1` and `127.0.0.1` and accepts only its exact generated
//! authority.

use std::future::Future;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::path::Path;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anastro_api_types::WhoAmI;
use anastro_api_types::mcp::McpAuthorization;
use anastro_api_types::redirect::SameOriginPath;
use anastro_api_types::sessions::OidcRedirect;
use anastro_iroh_transport::{API_ALPN, Client};
use anyhow::{Context as _, bail};
use http_body_util::{BodyExt, Either, Empty, Full, Limited};
use hyper::body::{Bytes, Incoming};
use hyper::header::{self, HeaderMap, HeaderValue};
use hyper::{Method, Request, Response, StatusCode};
use hyper_util::rt::TokioIo;
use tokio::io::AsyncWriteExt;
use tokio::net::TcpListener;
use tokio::sync::watch;

use crate::remote::{As, Session};

mod dev;

/// The proxy's own page, where the printed link signs the browser in.
const SIGN_IN: &str = "/.anastroctl/sign-in";
/// The username is public. The random password authenticates this browser to
/// this proxy instance.
const AUTH_USER: &str = "anastroctl";
const PROXY_HOST_SUFFIX: &str = ".anastro.localhost";
const PROXY_HOST_ENTROPY_BYTES: usize = 16;
/// The context's nodes as this device reaches them, for the UI to hand a
/// phone it enrolls (the cluster knows only the relays its nodes name).
const NODES: &str = "/.anastroctl/nodes";
const OIDC_CALLBACK: &str = "/v1/auth/oidc/callback";
const MCP_CALLBACK: &str = "/v1/mcp/oauth/callback";
/// The GitHub App's registered `http://127.0.0.1/callback`: GitHub takes it
/// on any port, so a GitHub account link from this UI comes back here.
const LOOPBACK_CALLBACK: &str = "/callback";
const CALLBACK_TTL: Duration = Duration::from_secs(10 * 60);
const CALLBACK_RESPONSE_LIMIT: usize = 64 * 1024;

pub type Connect =
    Arc<dyn Fn() -> Pin<Box<dyn Future<Output = anyhow::Result<Client>> + Send>> + Send + Sync>;

pub type Body = Either<Incoming, Either<Full<Bytes>, Empty<Bytes>>>;

pub async fn ui(
    client_file: &Path,
    context: Option<&str>,
    listen: Option<SocketAddr>,
    open: bool,
    dev_url: Option<&str>,
) -> anyhow::Result<()> {
    let dev = dev_url.map(dev::Server::new).transpose()?;
    let listen = listen.unwrap_or_else(|| SocketAddr::from((Ipv4Addr::LOCALHOST, DEFAULT_PORT)));
    if !listen.ip().is_loopback() {
        bail!("the UI listens on loopback only");
    }
    if listen.port() != 0 {
        bail!("a fixed UI port is unsafe; use port 0 to create a fresh browser origin");
    }
    let session = Arc::new(Session::open(client_file, context, As::Device).await?);
    let connect = connector(session.clone());
    let client = connect().await?;
    let name = user(&client).await?;

    let mut listeners = bind(listen)
        .await
        .with_context(|| format!("binding {listen}"))?;
    let first = listeners.remove(0);
    let addr = first.local_addr()?;
    let mut proxy = Proxy::new(addr, connect, Some(client))?.with_nodes(session.context());
    proxy.dev = dev;
    let proxy = Arc::new(proxy);
    let link = proxy.link();
    println!(
        "the web UI as {name}, on {}/; Ctrl-C to stop",
        proxy.origin()
    );
    println!("sign in (once) with {link}");
    if open {
        open_browser(&link);
    }
    for listener in listeners {
        tokio::spawn(serve(proxy.clone(), listener, std::future::pending()));
    }
    serve(proxy, first, async {
        let _ = tokio::signal::ctrl_c().await;
    })
    .await;
    Ok(())
}

/// Dials the first of the session's nodes that answers.
pub fn connector(session: Arc<Session>) -> Connect {
    Arc::new(move || {
        let session = session.clone();
        Box::pin(async move {
            let mut last = None;
            for node in session.nodes(&[])? {
                match session.client(&node, API_ALPN).await {
                    Ok(c) => return Ok(c),
                    Err(e) => last = Some(e.context(node.name)),
                }
            }
            Err(last.unwrap_or_else(|| anyhow::anyhow!("context has no nodes")))
        })
    })
}

/// The name of the user this device is signed in as.
/// Who this device is signed in as, once the cluster is new enough for this
/// client: an older one can't serve the UI through this proxy, and would
/// leave a window waiting with nothing to say why.
pub async fn user(client: &Client) -> anyhow::Result<String> {
    compatible(client).await?;
    let resp = client.get("/v1/auth/whoami").await?;
    if !resp.status().is_success() {
        bail!(
            "{}",
            crate::remote::problem(resp.status().as_u16(), resp.body())
        );
    }
    let me: WhoAmI = serde_json::from_slice(resp.body()).context("decoding whoami")?;
    let WhoAmI::User { name, .. } = me else {
        bail!("this device isn't signed in as a user; run `anastroctl login`");
    };
    Ok(name)
}

/// Ask the OS for a fresh port when `--listen` doesn't name one. Reusing 7480
/// let a service worker installed by one cluster control a later session.
const DEFAULT_PORT: u16 = 0;

/// `listen`, or the next port up that's free, as Vite does: another `ui`, or
/// the dev cluster's UI, may hold the usual one.
pub async fn bind_from(listen: SocketAddr) -> std::io::Result<Vec<TcpListener>> {
    let mut port = listen.port();
    loop {
        match bind(SocketAddr::new(listen.ip(), port)).await {
            Err(e)
                if e.kind() == std::io::ErrorKind::AddrInUse
                    && port < listen.port().saturating_add(100) =>
            {
                port += 1;
            }
            r => return r,
        }
    }
}

/// `listen`, and the same port on the other loopback address (which
/// `localhost` also names), if this host has it.
pub async fn bind(listen: SocketAddr) -> std::io::Result<Vec<TcpListener>> {
    let first = TcpListener::bind(listen).await?;
    let port = first.local_addr()?.port();
    let other: IpAddr = if listen.is_ipv4() {
        Ipv6Addr::LOCALHOST.into()
    } else {
        Ipv4Addr::LOCALHOST.into()
    };
    match TcpListener::bind(SocketAddr::new(other, port)).await {
        Ok(l) => Ok(vec![first, l]),
        Err(e) if e.kind() == std::io::ErrorKind::AddrNotAvailable => Ok(vec![first]),
        Err(e) => Err(e),
    }
}

fn open_browser(url: &str) {
    let opener = if cfg!(target_os = "macos") {
        "open"
    } else {
        "xdg-open"
    };
    let spawned = std::process::Command::new(opener)
        .arg(url)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn();
    if let Err(e) = spawned {
        eprintln!("couldn't open a browser ({opener}: {e}); open the link above");
    }
}

pub struct Proxy {
    /// The one authority the browser was opened at. The listeners still hold
    /// both loopback addresses so no other process can receive its traffic.
    host: String,
    origin: String,
    realm: String,
    code: Mutex<Option<String>>,
    credential: Mutex<BrowserCredential>,
    callbacks: Mutex<CallbackBindings>,
    credential_changed: watch::Sender<u64>,
    upstream: tokio::sync::Mutex<Upstream>,
    nodes: Option<String>,
    dev: Option<dev::Server>,
}

#[derive(Default)]
struct BrowserCredential {
    token: Option<String>,
    /// Changes whenever a sign-in replaces or clears the HTTP credential.
    generation: u64,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CallbackKind {
    Oidc,
    Mcp,
}

impl CallbackKind {
    fn path(self) -> &'static str {
        match self {
            Self::Oidc => OIDC_CALLBACK,
            Self::Mcp => MCP_CALLBACK,
        }
    }

    fn cookie(self) -> &'static str {
        match self {
            Self::Oidc => "anastro_oidc",
            Self::Mcp => "anastro_mcp_oauth",
        }
    }
}

struct CallbackBinding {
    /// The provider state parsed from the API's authorization URL.
    state: String,
    /// The API's dedicated binding cookie, never exposed to the browser.
    upstream_cookie: Option<String>,
    origin: String,
    credential_generation: u64,
    expires_at: Instant,
}

#[derive(Default)]
struct CallbackBindings {
    oidc: Option<CallbackBinding>,
    mcp: Option<CallbackBinding>,
}

impl CallbackBindings {
    fn slot(&mut self, kind: CallbackKind) -> &mut Option<CallbackBinding> {
        match kind {
            CallbackKind::Oidc => &mut self.oidc,
            CallbackKind::Mcp => &mut self.mcp,
        }
    }
}

struct Upstream {
    connect: Connect,
    client: Option<Client>,
}

/// A fresh browser hostname under the special-use `.localhost` suffix.
///
/// RFC 6761 reserves every name below `.localhost` for loopback. Chromium and
/// WebKit implement that rule themselves, so URLs handed to `open`,
/// `xdg-open`, or WKWebView do not depend on wildcard DNS or `/etc/hosts`.
pub fn proxy_hostname() -> anyhow::Result<String> {
    let mut entropy = [0u8; PROXY_HOST_ENTROPY_BYTES];
    getrandom::fill(&mut entropy).map_err(|e| anyhow::anyhow!("random: {e}"))?;
    Ok(format!(
        "{}{PROXY_HOST_SUFFIX}",
        data_encoding::HEXLOWER.encode(&entropy)
    ))
}

/// Refuse a cluster older than this client's protocol, saying so.
async fn compatible(client: &Client) -> anyhow::Result<()> {
    let resp = client.get("/v1/version").await?;
    if !resp.status().is_success() {
        bail!(
            "{}",
            crate::remote::problem(resp.status().as_u16(), resp.body())
        );
    }
    let v: anastro_api_types::VersionInfo =
        serde_json::from_slice(resp.body()).context("decoding the cluster's version")?;
    too_old(&v).map_or(Ok(()), |why| bail!("{why}"))
}

/// Why a cluster reporting `v` is too old for this client, if it is.
fn too_old(v: &anastro_api_types::VersionInfo) -> Option<String> {
    let needed = anastro_api_types::CLIENT_PROTOCOL;
    (v.client_protocol < needed).then(|| {
        let release = v.git_sha.as_deref().map_or(String::new(), |sha| {
            format!(" ({})", &sha[..sha.len().min(8)])
        });
        format!(
            "The cluster runs an older Anastro{release} than this app or anastroctl needs \
             (client protocol {} < {needed}). Upgrade the cluster (`anastroctl cluster upgrade`), \
             or use a client from the cluster's release.",
            v.client_protocol
        )
    })
}

/// Whether `hostname` has the exact form generated by [`proxy_hostname`].
pub fn is_proxy_hostname(hostname: &str) -> bool {
    hostname
        .strip_suffix(PROXY_HOST_SUFFIX)
        .is_some_and(|nonce| {
            nonce.len() == PROXY_HOST_ENTROPY_BYTES * 2
                && nonce
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        })
}

fn random() -> anyhow::Result<String> {
    let mut b = [0u8; 32];
    getrandom::fill(&mut b).map_err(|e| anyhow::anyhow!("random: {e}"))?;
    Ok(data_encoding::HEXLOWER.encode(&b))
}

fn same(a: &str, b: &str) -> bool {
    a.len() == b.len()
        && a.bytes()
            .zip(b.bytes())
            .fold(0, |acc, (x, y)| acc | (x ^ y))
            == 0
}

impl Proxy {
    pub fn new(addr: SocketAddr, connect: Connect, client: Option<Client>) -> anyhow::Result<Self> {
        Self::new_at_hostname(addr, proxy_hostname()?, connect, client)
    }

    /// Use a hostname generated once for a desktop window whose listener and
    /// origin survive proxy reconnections.
    pub fn new_at_hostname(
        addr: SocketAddr,
        hostname: String,
        connect: Connect,
        client: Option<Client>,
    ) -> anyhow::Result<Self> {
        if !is_proxy_hostname(&hostname) {
            bail!("invalid local proxy hostname");
        }
        let host = format!("{hostname}:{}", addr.port());
        let (credential_changed, _) = watch::channel(0);
        Ok(Self {
            origin: format!("http://{host}"),
            host,
            realm: random()?,
            code: Mutex::new(Some(random()?)),
            credential: Mutex::new(BrowserCredential::default()),
            callbacks: Mutex::new(CallbackBindings::default()),
            credential_changed,
            upstream: tokio::sync::Mutex::new(Upstream { connect, client }),
            nodes: None,
            dev: None,
        })
    }

    pub fn origin(&self) -> &str {
        &self.origin
    }

    /// Serve UI pages and their HMR socket from a loopback Vite server.
    /// API requests keep using this device's authenticated cluster connection.
    pub fn with_dev_url(mut self, url: &str) -> anyhow::Result<Self> {
        self.dev = Some(dev::Server::new(url)?);
        Ok(self)
    }

    /// Answer `GET /.anastroctl/nodes` with the context's nodes, as a phone's
    /// code carries them (`crate::phone`).
    pub fn with_nodes(mut self, context: &crate::remote::Context) -> Self {
        let nodes: Vec<_> = context.nodes.iter().map(crate::phone::Node::from).collect();
        self.nodes = Some(serde_json::to_string(&nodes).expect("serializable"));
        self
    }

    /// A sign-in link whose HTTP credential is valid only at this origin.
    pub fn link(&self) -> String {
        let code = self.code.lock().unwrap().clone().unwrap_or_default();
        format!("http://{AUTH_USER}:{code}@{}{SIGN_IN}", self.host)
    }

    /// A new sign-in link, replacing the previous credential: for the desktop
    /// app to sign its window in again after it signs out.
    pub fn relink(&self) -> anyhow::Result<String> {
        *self.code.lock().unwrap() = Some(random()?);
        Ok(self.link())
    }

    /// Replace a suspended device's cluster connection without changing the
    /// browser's origin, credential or signed-out state. The caller must keep
    /// the same cluster context and device identity.
    pub async fn reconnect(&self, connect: Connect, client: Client) {
        *self.upstream.lock().await = Upstream {
            connect,
            client: Some(client),
        };
    }

    fn header<'a>(headers: &'a HeaderMap, name: &'static str) -> Option<&'a str> {
        headers.get(name).and_then(|v| v.to_str().ok())
    }

    fn own_host(&self, headers: &HeaderMap) -> bool {
        Self::header(headers, "host") == Some(&self.host)
    }

    fn own_origin(&self, headers: &HeaderMap) -> bool {
        Self::header(headers, "origin") == Some(&self.origin)
    }

    fn top_level<B>(req: &Request<B>) -> bool {
        matches!(req.method(), &Method::GET | &Method::HEAD)
            && Self::header(req.headers(), "sec-fetch-mode") == Some("navigate")
            && Self::header(req.headers(), "sec-fetch-dest") == Some("document")
    }

    fn is_upgrade<B>(req: &Request<B>) -> bool {
        req.headers().contains_key(header::UPGRADE)
    }

    fn callback_kind(path: &str) -> Option<CallbackKind> {
        match path {
            OIDC_CALLBACK => Some(CallbackKind::Oidc),
            MCP_CALLBACK => Some(CallbackKind::Mcp),
            _ => None,
        }
    }

    /// The only cluster documents a provider may navigate to from another
    /// site. The binding checks run later, after the browser authenticates.
    fn external_callback<B>(req: &Request<B>) -> Option<CallbackKind> {
        let kind = Self::callback_kind(req.uri().path())?;
        let site = Self::header(req.headers(), "sec-fetch-site");
        (req.method() == Method::GET
            && Self::top_level(req)
            && matches!(site, Some("cross-site" | "same-site")))
        .then_some(kind)
    }

    /// Admit a request from the signed-in browser. Fetch Metadata headers are
    /// forbidden to page scripts, so they distinguish API fetches from image,
    /// script, form, and cross-origin navigation requests. The credential is
    /// the authentication boundary; these checks also stop CSRF.
    fn browser_request<B>(&self, req: &Request<B>) -> Result<(), &'static str> {
        let headers = req.headers();
        if !self.own_host(headers) {
            return Err("this proxy answers only to its own address");
        }
        if Self::header(headers, "origin").is_some() && !self.own_origin(headers) {
            return Err("cross-origin requests are refused");
        }

        let site = Self::header(headers, "sec-fetch-site");
        if Self::external_callback(req).is_some() {
            return Ok(());
        }
        if site == Some("none") {
            if !Self::top_level(req) || cluster_path(req.uri().path()) {
                return Err("only UI pages may be opened from the address bar");
            }
            return Ok(());
        }
        if site != Some("same-origin") {
            return Err("requests without same-origin browser provenance are refused");
        }

        if Self::top_level(req) {
            if cluster_path(req.uri().path()) {
                return Err("API routes cannot be opened as documents");
            }
            return Ok(());
        }

        let safe = matches!(req.method(), &Method::GET | &Method::HEAD);
        if !safe {
            if !matches!(
                req.method(),
                &Method::POST | &Method::PUT | &Method::PATCH | &Method::DELETE
            ) {
                return Err("that HTTP method is not accepted by the proxy");
            }
            if !self.own_origin(headers)
                || !matches!(
                    Self::header(headers, "sec-fetch-mode"),
                    Some("cors" | "same-origin")
                )
                || Self::header(headers, "sec-fetch-dest") != Some("empty")
            {
                return Err("state-changing requests need same-origin CSRF provenance");
            }
        }

        if cluster_path(req.uri().path())
            && safe
            && !Self::is_upgrade(req)
            && Self::header(headers, "sec-fetch-dest") != Some("empty")
        {
            return Err("API routes cannot be loaded as page resources");
        }
        if Self::is_upgrade(req) && !self.own_origin(headers) {
            return Err("WebSocket requests need this proxy's Origin");
        }
        Ok(())
    }

    /// Whether another site sent the browser to one of the UI's pages, as
    /// GitHub does back to `/settings/github`. Serve a no-referrer bounce that
    /// changes the navigation to same-origin without forwarding this request.
    fn sent_from_elsewhere<B>(&self, req: &Request<B>) -> bool {
        let get = |name: &'static str| Self::header(req.headers(), name);
        let path = req.uri().path();
        req.method() == Method::GET
            && self.own_host(req.headers())
            && get("sec-fetch-site").is_some_and(|s| s == "cross-site" || s == "same-site")
            && get("sec-fetch-mode") == Some("navigate")
            && get("sec-fetch-dest") == Some("document")
            && !path.starts_with("/v1/")
            && !path.starts_with("/.anastroctl/")
    }

    fn credential(headers: &HeaderMap) -> Option<String> {
        let encoded = Self::header(headers, "authorization")?.strip_prefix("Basic ")?;
        let decoded = data_encoding::BASE64.decode(encoded.as_bytes()).ok()?;
        let decoded = String::from_utf8(decoded).ok()?;
        Some(decoded.strip_prefix(&format!("{AUTH_USER}:"))?.to_owned())
    }

    fn has_credential(headers: &HeaderMap, want: &str) -> bool {
        Self::credential(headers).is_some_and(|given| same(&given, want))
    }

    /// The immutable credential generation that authenticated this request.
    fn credential_generation(&self, headers: &HeaderMap) -> Option<u64> {
        let credential = self.credential.lock().unwrap();
        credential
            .token
            .as_deref()
            .is_some_and(|token| Self::has_credential(headers, token))
            .then_some(credential.generation)
    }

    /// Replace the browser credential and wake every upgraded connection
    /// authenticated by an older generation.
    fn replace_credential(&self, token: Option<String>) {
        let generation = {
            let mut credential = self.credential.lock().unwrap();
            credential.generation = credential
                .generation
                .checked_add(1)
                .expect("browser credential generation exhausted");
            credential.token = token;
            credential.generation
        };
        self.credential_changed.send_replace(generation);
    }
    fn signed_in(&self, headers: &HeaderMap) -> bool {
        self.credential_generation(headers).is_some()
    }

    fn challenge(&self, status: StatusCode, text: &str) -> Response<Body> {
        let mut response = page(status, text);
        response.headers_mut().insert(
            header::WWW_AUTHENTICATE,
            HeaderValue::from_str(&format!(
                "Basic realm=\"{}\", charset=\"UTF-8\"",
                self.realm
            ))
            .expect("hex realm is a header value"),
        );
        response
    }

    fn sign_in<B>(&self, req: &Request<B>) -> Response<Body> {
        if req.method() != Method::GET {
            let mut response = page(StatusCode::METHOD_NOT_ALLOWED, "Sign-in uses GET.");
            response
                .headers_mut()
                .insert(header::ALLOW, HeaderValue::from_static("GET"));
            return response;
        }
        if !self.own_host(req.headers())
            || Self::header(req.headers(), "origin")
                .is_some_and(|_| !self.own_origin(req.headers()))
            || Self::header(req.headers(), "sec-fetch-site")
                .is_some_and(|site| site != "none" && site != "same-origin")
            || Self::header(req.headers(), "sec-fetch-mode").is_some_and(|mode| mode != "navigate")
            || Self::header(req.headers(), "sec-fetch-dest").is_some_and(|dest| dest != "document")
        {
            return page(
                StatusCode::FORBIDDEN,
                "Sign in from the link this proxy opened.",
            );
        }
        // WKWebView waits for a Basic challenge before sending credentials
        // from a navigation URL. A 403 never starts that exchange.
        if Self::credential(req.headers()).is_none() {
            return self.challenge(
                StatusCode::UNAUTHORIZED,
                "Sign in with this proxy's HTTP credential.",
            );
        }
        let mut code = self.code.lock().unwrap();
        let Some(given) = code
            .as_deref()
            .filter(|code| Self::has_credential(req.headers(), code))
            .map(str::to_owned)
        else {
            return self.challenge(
                // A WebView can preemptively send the previous session's
                // Basic credential after native foreground recovery. While
                // a fresh link is pending, challenge for its new realm so
                // the native delegate can supply the replacement credential.
                if code.is_some() {
                    StatusCode::UNAUTHORIZED
                } else {
                    StatusCode::FORBIDDEN
                },
                "This sign-in link is wrong or was used already. Run anastroctl ui again for a new one.",
            );
        };
        *code = None;
        drop(code);
        self.replace_credential(Some(given));
        Response::builder()
            .status(StatusCode::SEE_OTHER)
            .header(header::LOCATION, "/")
            .header(header::CACHE_CONTROL, "no-store")
            .header(header::REFERRER_POLICY, "no-referrer")
            .body(Either::Right(Either::Right(Empty::new())))
            .expect("valid response")
    }

    pub async fn handle(&self, req: Request<Incoming>) -> Response<Body> {
        if let Some(response) = self.loopback_return(&req) {
            return harden(response);
        }
        let path = req.uri().path().to_owned();
        harden_path(&path, self.handle_inner(req).await)
    }

    /// GitHub's return to [`LOOPBACK_CALLBACK`] on this proxy's port at a
    /// loopback IP, which isn't this proxy's origin: send it on to the
    /// account settings there, where the page checks the state it started.
    fn loopback_return<B>(&self, req: &Request<B>) -> Option<Response<Body>> {
        let (_, port) = self.host.rsplit_once(':')?;
        let host = Self::header(req.headers(), "host")?;
        let (ip, given) = host.rsplit_once(':')?;
        if req.method() != Method::GET
            || req.uri().path() != LOOPBACK_CALLBACK
            || given != port
            || !matches!(ip, "127.0.0.1" | "[::1]")
        {
            return None;
        }
        let to = match req.uri().query() {
            Some(query) => format!("{}/settings?{query}", self.origin),
            None => format!("{}/settings", self.origin),
        };
        Some(
            Response::builder()
                .status(StatusCode::SEE_OTHER)
                .header(header::LOCATION, HeaderValue::from_str(&to).ok()?)
                .header(header::CACHE_CONTROL, "no-store")
                .header(header::REFERRER_POLICY, "no-referrer")
                .body(Either::Right(Either::Right(Empty::new())))
                .expect("valid response"),
        )
    }

    /// Apply the proxy's browser boundary to a UI response served by the
    /// desktop process rather than forwarded from the cluster.
    pub fn handle_static<B>(&self, req: &Request<B>, response: Response<Body>) -> Response<Body> {
        let response = if let Some(response) = self.loopback_return(req) {
            response
        } else if devtools_asset(req) && self.own_host(req.headers()) {
            response
        } else if self.sent_from_elsewhere(req) {
            again_from_here(req.uri())
        } else if let Err(why) = self.browser_request(req) {
            page(StatusCode::FORBIDDEN, why)
        } else if !self.signed_in(req.headers()) {
            self.challenge(
                StatusCode::UNAUTHORIZED,
                "Signed out. Open the link anastroctl ui printed, or run it again.",
            )
        } else {
            response
        };
        harden_path(req.uri().path(), response)
    }

    async fn handle_inner(&self, req: Request<Incoming>) -> Response<Body> {
        if self.sent_from_elsewhere(&req) {
            return again_from_here(req.uri());
        }
        if req.uri().path() == SIGN_IN {
            return self.sign_in(&req);
        }
        if devtools_asset(&req) && self.own_host(req.headers()) {
            return self.forward_devtools_asset(req).await;
        }
        if let Err(why) = self.browser_request(&req) {
            return page(StatusCode::FORBIDDEN, why);
        }
        let Some(credential_generation) = self.credential_generation(req.headers()) else {
            return self.challenge(
                StatusCode::UNAUTHORIZED,
                "Signed out. Open the link anastroctl ui printed, or run it again.",
            );
        };
        if req.method() == Method::GET && req.uri().path() == NODES {
            return match &self.nodes {
                Some(json) => Response::builder()
                    .header(header::CONTENT_TYPE, "application/json")
                    .header(header::CACHE_CONTROL, "no-store")
                    .body(Either::Right(Either::Left(Full::new(Bytes::from(
                        json.clone(),
                    )))))
                    .expect("valid response"),
                None => page(StatusCode::NOT_FOUND, "no nodes here"),
            };
        }
        // Signing out of the UI ends this browser's turn with the proxy; the
        // device itself stays signed in.
        if req.method() == Method::POST && req.uri().path() == "/v1/auth/sign-out" {
            self.replace_credential(None);
            return Response::builder()
                .status(StatusCode::NO_CONTENT)
                // This includes cached HTTP authentication credentials in
                // browsers that implement Clear-Site-Data for local origins.
                // `storage` includes service workers, Cache Storage,
                // IndexedDB and local/session storage. `executionContexts`
                // stops a live page before it can restore any of them.
                .header(
                    header::HeaderName::from_static("clear-site-data"),
                    r#""cache", "cookies", "storage", "executionContexts""#,
                )
                .body(Either::Right(Either::Right(Empty::new())))
                .expect("valid response");
        }
        if let Some(dev) = &self.dev
            && !cluster_path(req.uri().path())
        {
            return dev.forward(req).await;
        }
        self.forward(req, credential_generation).await
    }

    async fn client(&self) -> anyhow::Result<Client> {
        let mut upstream = self.upstream.lock().await;
        if let Some(c) = &upstream.client {
            return Ok(c.clone());
        }
        let c = (upstream.connect)().await?;
        upstream.client = Some(c.clone());
        Ok(c)
    }

    fn callback_start(method: &Method, path: &str) -> Option<CallbackKind> {
        if method != Method::POST {
            return None;
        }
        if path == "/v1/auth/enrollments/oidc" {
            return Some(CallbackKind::Oidc);
        }
        if let Some(rest) = path.strip_prefix("/v1/auth/oidc/") {
            let (_, action) = rest.split_once('/')?;
            if !action.contains('/') && matches!(action, "sign-in" | "reauth" | "link") {
                return Some(CallbackKind::Oidc);
            }
        }
        if let Some(rest) = path.strip_prefix("/v1/mcp-servers/") {
            let (server, action) = rest.split_once('/')?;
            if !server.is_empty() && action == "connect" {
                return Some(CallbackKind::Mcp);
            }
        }
        None
    }

    fn callback_request(
        &self,
        req: &Request<Incoming>,
        generation: u64,
    ) -> Result<Option<(CallbackKind, Option<String>)>, &'static str> {
        let Some(kind) = Self::external_callback(req) else {
            return Ok(None);
        };
        reject_browser_binding_cookies(req.headers())?;
        let state = callback_state(req.uri())?;
        let mut callbacks = self.callbacks.lock().unwrap();
        let slot = callbacks.slot(kind);
        let Some(binding) = slot.as_ref() else {
            return Err("this callback did not begin in this local UI");
        };
        if binding.expires_at <= Instant::now() {
            *slot = None;
            return Err("this callback binding expired");
        }
        if binding.origin != self.origin
            || binding.credential_generation != generation
            || !same(&binding.state, &state)
        {
            return Err("this callback does not match the local UI that started it");
        }
        let binding = slot.take().expect("checked callback binding");
        Ok(Some((kind, binding.upstream_cookie)))
    }

    /// Capture one successful authorization start. The API response itself
    /// names both the provider state and the exact redirect URI, so the proxy
    /// does not release a binding for an attacker-chosen callback state.
    async fn capture_callback(
        &self,
        kind: CallbackKind,
        generation: u64,
        resp: Response<Incoming>,
    ) -> Result<Response<Body>, &'static str> {
        let cookie = binding_cookie(resp.headers(), kind)?;
        let (mut parts, body) = resp.into_parts();
        let body = Limited::new(body, CALLBACK_RESPONSE_LIMIT)
            .collect()
            .await
            .map_err(|_| "the callback start response was too large or unreadable")?
            .to_bytes();
        let state = callback_response_state(kind, &self.origin, &body)?;
        parts.headers.remove(header::SET_COOKIE);
        *self.callbacks.lock().unwrap().slot(kind) = Some(CallbackBinding {
            state,
            upstream_cookie: cookie,
            origin: self.origin.clone(),
            credential_generation: generation,
            expires_at: Instant::now() + CALLBACK_TTL,
        });
        Ok(Response::from_parts(
            parts,
            Either::Right(Either::Left(Full::new(body))),
        ))
    }

    /// A DevTools file from the cluster (see [`devtools_asset`]): the method
    /// and path alone, as this device.
    async fn forward_devtools_asset(&self, req: Request<Incoming>) -> Response<Body> {
        if let Some(dev) = &self.dev {
            return dev.forward(req).await;
        }
        let mut out = Request::builder()
            .method(req.method().clone())
            .uri(req.uri().path())
            .header(header::HOST, self.host.as_str());
        for name in [
            header::ACCEPT,
            header::ACCEPT_ENCODING,
            header::IF_NONE_MATCH,
        ] {
            if let Some(v) = req.headers().get(&name) {
                out = out.header(name, v);
            }
        }
        let Ok(out) = out.body(Full::new(Bytes::new())) else {
            return page(StatusCode::BAD_REQUEST, "not a DevTools file");
        };
        let sent = match self.client().await {
            Ok(client) => client.send_streaming(out).await,
            Err(e) => Err(e),
        };
        match sent {
            Ok(mut resp) => {
                resp.headers_mut().remove(header::SET_COOKIE);
                resp.map(Either::Left)
            }
            Err(e) => {
                self.upstream.lock().await.client = None;
                page(
                    StatusCode::BAD_GATEWAY,
                    &format!("reaching the cluster: {e:#}"),
                )
            }
        }
    }

    async fn forward(
        &self,
        mut req: Request<Incoming>,
        credential_generation: u64,
    ) -> Response<Body> {
        let Some(generation) = self.credential_generation(req.headers()) else {
            return self.challenge(
                StatusCode::UNAUTHORIZED,
                "Signed out. Open the link anastroctl ui printed, or run it again.",
            );
        };
        let callback = match self.callback_request(&req, generation) {
            Ok(callback) => callback,
            Err(why) => return page(StatusCode::FORBIDDEN, why),
        };
        let upgrade = req.headers().contains_key(header::UPGRADE);
        let mut credential_changed = self.credential_changed.subscribe();
        if *credential_changed.borrow() != credential_generation {
            return self.challenge(StatusCode::UNAUTHORIZED, "Signed out.");
        }
        let local = upgrade.then(|| hyper::upgrade::on(&mut req));
        let (parts, body) = req.into_parts();
        let body = match body.collect().await {
            Ok(b) => b.to_bytes(),
            Err(e) => {
                return page(
                    StatusCode::BAD_REQUEST,
                    &format!("reading the request: {e}"),
                );
            }
        };
        let path = parts.uri.path_and_query().map_or("/", |p| p.as_str());
        let callback_start = Self::callback_start(&parts.method, parts.uri.path());
        // The exact Host was already checked. Apid takes the passkey relying
        // party and OIDC callback from this enrolled-device-authenticated
        // randomized origin.
        let host = parts
            .headers
            .get(header::HOST)
            .cloned()
            .unwrap_or(HeaderValue::from_static("anastro"));
        let mut out = Request::builder()
            .method(parts.method.clone())
            .uri(path)
            .header(header::HOST, host);
        for (k, v) in &parts.headers {
            // This device is the credential: nothing the browser holds goes on.
            let skip = match k.as_str() {
                "host" | "cookie" | "authorization" | "origin" | "content-length"
                | "transfer-encoding" | "keep-alive" | "proxy-connection" | "te" | "trailer" => {
                    true
                }
                "connection" | "upgrade" => !upgrade,
                _ => false,
            };
            if !skip {
                out = out.header(k, v);
            }
        }
        if let Some((_, Some(cookie))) = &callback {
            out = out.header(header::COOKIE, cookie);
        }
        let out = match out.body(Full::new(body)) {
            Ok(r) => r,
            Err(e) => return page(StatusCode::BAD_REQUEST, &e.to_string()),
        };
        let sent = match self.client().await {
            Ok(client) => client.send_streaming(out).await,
            Err(e) => Err(e),
        };
        let mut resp = match sent {
            Ok(r) => r,
            Err(e) => {
                // Dial again next time: the node may have restarted.
                self.upstream.lock().await.client = None;
                return page(
                    StatusCode::BAD_GATEWAY,
                    &format!("reaching the cluster: {e:#}"),
                );
            }
        };
        if let Some(kind) = callback_start
            && resp.status().is_success()
        {
            return match self.capture_callback(kind, generation, resp).await {
                Ok(response) => response,
                Err(why) => page(StatusCode::BAD_GATEWAY, why),
            };
        }
        // Cookies for localhost would reach every local port.
        resp.headers_mut().remove(header::SET_COOKIE);
        if let (StatusCode::SWITCHING_PROTOCOLS, Some(local)) = (resp.status(), local) {
            let remote = hyper::upgrade::on(&mut resp);
            tokio::spawn(async move {
                if let (Ok(a), Ok(b)) = tokio::join!(local, remote) {
                    let (mut a, mut b) = (TokioIo::new(a), TokioIo::new(b));
                    let changed = async {
                        loop {
                            if credential_changed.changed().await.is_err()
                                || *credential_changed.borrow() != credential_generation
                            {
                                break;
                            }
                        }
                    };
                    tokio::select! {
                        _ = tokio::io::copy_bidirectional(&mut a, &mut b) => {}
                        () = changed => {}
                    }
                    let _ = a.shutdown().await;
                    let _ = b.shutdown().await;
                }
            });
            let (parts, _) = resp.into_parts();
            return Response::from_parts(parts, Either::Right(Either::Right(Empty::new())));
        }
        resp.map(Either::Left)
    }
}

/// Headers enforced by the trusted loopback proxy, not by the cluster UI it
/// serves. Service-worker scripts require HTTP(S), so allowing only blob
/// workers keeps the UI's blob-bootstrap diff worker without permitting service
/// worker registration. The scope cap also
/// makes a worker script response unable to claim `/`, including on browsers
/// that do not enforce `worker-src` for service-worker registration.
pub fn harden<B>(mut response: Response<B>) -> Response<B> {
    let headers = response.headers_mut();
    headers.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static("worker-src blob:"),
    );
    headers.insert(
        header::HeaderName::from_static("service-worker-allowed"),
        HeaderValue::from_static("/.anastroctl/no-service-workers/"),
    );
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    response
}

/// [`harden`], and for the Browser tab's DevTools (`/devtools/`, static files
/// from the UI's build) what apid sends too: its pages sandboxed into an origin
/// of their own however they're opened, framed by the UI alone, and its files
/// loadable from that origin. Their worker policy is their own (DevTools'
/// workers are blob: workers importing its files); an opaque origin can't
/// register a service worker.
pub fn harden_path<B>(path: &str, response: Response<B>) -> Response<B> {
    let mut response = harden(response);
    if path.starts_with("/devtools/") {
        let headers = response.headers_mut();
        headers.insert(
            header::CONTENT_SECURITY_POLICY,
            HeaderValue::from_static(
                "sandbox allow-scripts allow-popups allow-popups-to-escape-sandbox \
                 allow-downloads; frame-ancestors 'self'",
            ),
        );
        headers.insert(
            header::ACCESS_CONTROL_ALLOW_ORIGIN,
            HeaderValue::from_static("*"),
        );
    }
    response
}

/// A file of the DevTools frontend (`/devtools/<version>/...`). A sandboxed
/// DevTools loads them from an origin of its own, without this proxy's
/// credential or same-origin provenance; they are public, and nothing but
/// plain file names reaches the cluster.
pub fn devtools_asset<B>(req: &Request<B>) -> bool {
    matches!(*req.method(), Method::GET | Method::HEAD)
        && !req.headers().contains_key(header::UPGRADE)
        && req.uri().query().is_none_or(|q| q == "ws=anastro")
        && req
            .uri()
            .path()
            .strip_prefix("/devtools/")
            .is_some_and(|rest| {
                rest.split('/').all(|s| {
                    !s.is_empty()
                        && !s.starts_with('.')
                        && s.bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b"._-@".contains(&b))
                })
            })
}

/// Routes owned by the cluster or the authenticated proxy, never by Vite.
fn cluster_path(path: &str) -> bool {
    ["/v1", "/api", "/healthz", "/.anastroctl"]
        .iter()
        .any(|prefix| path == *prefix || path.starts_with(&format!("{prefix}/")))
}

fn opaque_state(state: &str) -> bool {
    (32..=128).contains(&state.len())
        && state
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

fn one_query_parameter(url: &reqwest::Url, name: &str) -> Result<String, &'static str> {
    let mut values = url
        .query_pairs()
        .filter(|(key, _)| key == name)
        .map(|(_, value)| value.into_owned());
    let value = values.next().ok_or("the callback state is missing")?;
    if values.next().is_some() {
        return Err("the callback state is duplicated");
    }
    if !opaque_state(&value) {
        return Err("the callback state has malformed encoding");
    }
    Ok(value)
}

fn callback_state(uri: &hyper::Uri) -> Result<String, &'static str> {
    let path = uri.path_and_query().map_or(uri.path(), |v| v.as_str());
    let url = reqwest::Url::parse(&format!("http://callback.invalid{path}"))
        .map_err(|_| "the callback URL is malformed")?;
    one_query_parameter(&url, "state")
}

fn callback_response_state(
    kind: CallbackKind,
    origin: &str,
    body: &[u8],
) -> Result<String, &'static str> {
    let (authorization_url, redirect_uri) = match kind {
        CallbackKind::Oidc => {
            let response: OidcRedirect =
                serde_json::from_slice(body).map_err(|_| "the OIDC start response is malformed")?;
            let authorization = reqwest::Url::parse(&response.url)
                .map_err(|_| "the OIDC authorization URL is malformed")?;
            let redirect = authorization
                .query_pairs()
                .filter(|(key, _)| key == "redirect_uri")
                .map(|(_, value)| value.into_owned())
                .collect::<Vec<_>>();
            if redirect.len() != 1 {
                return Err("the OIDC authorization URL has an ambiguous redirect URI");
            }
            (authorization, redirect[0].clone())
        }
        CallbackKind::Mcp => {
            let response: McpAuthorization = serde_json::from_slice(body)
                .map_err(|_| "the MCP authorization response is malformed")?;
            let authorization = reqwest::Url::parse(&response.authorization_url)
                .map_err(|_| "the MCP authorization URL is malformed")?;
            let redirect = authorization
                .query_pairs()
                .filter(|(key, _)| key == "redirect_uri")
                .map(|(_, value)| value.into_owned())
                .collect::<Vec<_>>();
            if redirect.as_slice() != [response.redirect_uri.as_str()] {
                return Err("the MCP authorization URL has an ambiguous redirect URI");
            }
            (authorization, response.redirect_uri)
        }
    };
    let redirect =
        reqwest::Url::parse(&redirect_uri).map_err(|_| "the callback redirect URI is malformed")?;
    let expected = format!("{origin}{}", kind.path());
    if !redirect.as_str().starts_with(&expected)
        || redirect.as_str()[expected.len()..]
            .chars()
            .next()
            .is_some_and(|c| c != '?')
        || redirect.fragment().is_some()
        || !redirect.username().is_empty()
        || redirect.password().is_some()
    {
        return Err("the callback redirect URI names the wrong local UI");
    }
    one_query_parameter(&authorization_url, "state")
}

fn reject_browser_binding_cookies(headers: &HeaderMap) -> Result<(), &'static str> {
    for value in headers.get_all(header::COOKIE) {
        let value = value
            .to_str()
            .map_err(|_| "the callback cookie header is malformed")?;
        for pair in value.split(';') {
            let pair = pair.trim();
            if pair.is_empty() {
                continue;
            }
            let (name, _) = pair
                .split_once('=')
                .ok_or("the callback cookie header is malformed")?;
            if matches!(name, "anastro_oidc" | "anastro_mcp_oauth") {
                return Err("browser-supplied callback binding cookies are refused");
            }
        }
    }
    Ok(())
}

fn binding_cookie(headers: &HeaderMap, kind: CallbackKind) -> Result<Option<String>, &'static str> {
    let mut found = None;
    for value in headers.get_all(header::SET_COOKIE) {
        let value = value
            .to_str()
            .map_err(|_| "the callback binding cookie is malformed")?;
        let mut fields = value.split(';').map(str::trim);
        let (name, binding) = fields
            .next()
            .and_then(|v| v.split_once('='))
            .ok_or("the callback binding cookie is malformed")?;
        if !matches!(name, "anastro_oidc" | "anastro_mcp_oauth") {
            continue;
        }
        if name != kind.cookie() || found.is_some() || !opaque_state(binding) {
            return Err("the callback binding cookie is ambiguous or malformed");
        }
        let mut path = None;
        let mut max_age = None;
        let mut http_only = false;
        let mut same_site = None;
        for field in fields {
            let (attribute, value) = field.split_once('=').unwrap_or((field, ""));
            if attribute.eq_ignore_ascii_case("path") && path.replace(value).is_none() {
                continue;
            }
            if attribute.eq_ignore_ascii_case("max-age") && max_age.replace(value).is_none() {
                continue;
            }
            if attribute.eq_ignore_ascii_case("samesite") && same_site.replace(value).is_none() {
                continue;
            }
            if attribute.eq_ignore_ascii_case("httponly") && !http_only && value.is_empty() {
                http_only = true;
                continue;
            }
            if attribute.eq_ignore_ascii_case("secure") && value.is_empty() {
                continue;
            }
            return Err("the callback binding cookie has unsafe attributes");
        }
        let max_age = max_age
            .and_then(|v| v.parse::<u64>().ok())
            .filter(|v| (1..=CALLBACK_TTL.as_secs()).contains(v));
        if path != Some(kind.path())
            || max_age.is_none()
            || !http_only
            || !same_site.is_some_and(|v| v.eq_ignore_ascii_case("lax"))
        {
            return Err("the callback binding cookie has unsafe attributes");
        }
        found = Some(format!("{name}={binding}"));
    }
    if kind == CallbackKind::Oidc && found.is_none() {
        return Err("the OIDC start response omitted its binding cookie");
    }
    Ok(found)
}

/// A plain page saying `text`.
pub fn page(status: StatusCode, text: &str) -> Response<Body> {
    let html = format!(
        "<!doctype html><meta charset=utf-8><title>anastroctl ui</title><p>{}</p>\n",
        text.replace('&', "&amp;").replace('<', "&lt;")
    );
    harden(
        Response::builder()
            .status(status)
            .header(header::CONTENT_TYPE, "text/html; charset=utf-8")
            .header(header::CACHE_CONTROL, "no-store")
            .header(header::X_FRAME_OPTIONS, "DENY")
            .body(Either::Right(Either::Left(Full::new(Bytes::from(html)))))
            .expect("valid response"),
    )
}

/// A page that loads `uri` again, now as a navigation from this origin, which
/// carries the cookie. It shows nothing of the UI.
fn again_from_here(uri: &hyper::Uri) -> Response<Body> {
    // Only the path decides where the browser goes. The query stays as the
    // browser sent it: GitHub's `iss=https%3A%2F%2F...` has encoded slashes
    // that `SameOriginPath` refuses anywhere in its input.
    let to = match SameOriginPath::parse(uri.path()) {
        Some(path) => match uri.query() {
            Some(query) => format!("{}?{query}", path.as_str()),
            None => path.into_string(),
        },
        None => "/".to_owned(),
    };
    let to = to
        .replace('&', "&amp;")
        .replace('"', "&quot;")
        .replace('<', "&lt;")
        .replace('>', "&gt;");
    let html = format!(
        "<!doctype html><meta charset=utf-8><title>anastroctl ui</title>\
         <meta http-equiv=refresh content=\"0; url={to}\">\n"
    );
    Response::builder()
        .header(header::CONTENT_TYPE, "text/html; charset=utf-8")
        .header(header::CACHE_CONTROL, "no-store")
        .header(header::X_FRAME_OPTIONS, "DENY")
        .header(header::REFERRER_POLICY, "no-referrer")
        .body(Either::Right(Either::Left(Full::new(Bytes::from(html)))))
        .expect("valid response")
}

pub async fn serve(proxy: Arc<Proxy>, listener: TcpListener, shutdown: impl Future<Output = ()>) {
    tokio::pin!(shutdown);
    loop {
        let stream = tokio::select! {
            accepted = listener.accept() => match accepted {
                Ok((s, _)) => s,
                Err(e) => {
                    eprintln!("accepting: {e}");
                    continue;
                }
            },
            () = &mut shutdown => break,
        };
        let proxy = proxy.clone();
        tokio::spawn(async move {
            let service = hyper::service::service_fn(move |req| {
                let proxy = proxy.clone();
                async move { Ok::<_, std::convert::Infallible>(proxy.handle(req).await) }
            });
            // Browsers drop connections mid-stream (event streams, on leaving a page).
            let _ = hyper::server::conn::http1::Builder::new()
                .serve_connection(TokioIo::new(stream), service)
                .with_upgrades()
                .await;
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clusters_older_than_the_client_protocol_are_named_as_such() {
        let v = |client_protocol, sha: Option<&str>| anastro_api_types::VersionInfo {
            version: "0.1.0".into(),
            git_sha: sha.map(Into::into),
            client_protocol,
        };
        assert_eq!(too_old(&v(anastro_api_types::CLIENT_PROTOCOL, None)), None);
        // A cluster from before the field: its JSON has none.
        let old: anastro_api_types::VersionInfo =
            serde_json::from_str(r#"{"version":"0.1.0","git_sha":"722d41d2f652fa92"}"#).unwrap();
        let why = too_old(&old).unwrap();
        assert!(why.contains("older Anastro (722d41d2)"), "{why}");
        assert!(why.contains("anastroctl cluster upgrade"), "{why}");
    }
    use anastro_iroh_transport::{
        EndpointAddr, Handler, Options, Peer, SecretKey, bind, send_over, upgraded,
    };
    use axum::extract::ws::WebSocketUpgrade;
    use axum::routing::{get, post};
    use futures::{SinkExt, StreamExt};
    use std::time::Duration;
    use tokio_tungstenite::WebSocketStream;
    use tokio_tungstenite::tungstenite::{Message, protocol::Role};

    const OIDC_STATE: &str = "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";
    const MCP_STATE: &str = "BBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBB";
    const OIDC_BINDING: &str = "CCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCC";
    const MCP_BINDING: &str = "DDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDD";
    const MCP_SERVER: &str = "aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa";

    #[tokio::test]
    async fn a_taken_port_moves_the_ui_to_the_next_one_up() {
        // Taken, as the dev cluster's UI takes 7480.
        let taken = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = taken.local_addr().unwrap().port();
        let listeners = super::bind_from(SocketAddr::from((Ipv4Addr::LOCALHOST, port)))
            .await
            .unwrap();
        let got = listeners[0].local_addr().unwrap().port();
        assert!(got > port && got <= port + 100, "{port} then {got}");
        // Asked for that port, it's an error instead.
        let err = super::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, port)))
            .await
            .unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::AddrInUse);
    }

    #[tokio::test]
    async fn ordinary_sessions_get_distinct_origins() {
        let first = super::bind_from(SocketAddr::from((Ipv4Addr::LOCALHOST, DEFAULT_PORT)))
            .await
            .unwrap();
        let second = super::bind_from(SocketAddr::from((Ipv4Addr::LOCALHOST, DEFAULT_PORT)))
            .await
            .unwrap();
        let first_port = first[0].local_addr().unwrap().port();
        let second_port = second[0].local_addr().unwrap().port();
        assert_ne!(first_port, 0);
        assert_ne!(second_port, 0);
        assert_ne!(first_port, second_port);
    }

    #[test]
    fn proxy_hostnames_have_128_bits_of_random_lowercase_hex() {
        let first = proxy_hostname().unwrap();
        let second = proxy_hostname().unwrap();
        assert_ne!(first, second);
        for hostname in [first, second] {
            assert!(is_proxy_hostname(&hostname), "{hostname}");
            let nonce = hostname.strip_suffix(PROXY_HOST_SUFFIX).unwrap();
            assert_eq!(nonce.len(), 32);
            assert!(nonce.bytes().all(|b| b.is_ascii_hexdigit()));
        }
        for invalid in [
            "localhost",
            "anastro.localhost",
            "anastro.localhost.",
            "localhost.localdomain",
            "127.0.0.1",
            "[::1]",
            "anastro-00000000000000000000000000000000.localhost",
            "0000000000000000000000000000000.anastro.localhost",
            "000000000000000000000000000000000.anastro.localhost",
            "0000000000000000000000000000000g.anastro.localhost",
            "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA.anastro.localhost",
            "%30%30%30%30%30%30%30%30%30%30%30%30%30%30%30%30%30%30%30%30%30%30%30%30%30%30%30%30%30%30%30%30.anastro.localhost",
            "xn--00000000000000000000000000000000.anastro.localhost",
            "x00000000000000000000000000000000.anastro.localhost",
            "00000000000000000000000000000000.anastro.localhost.",
            "00000000000000000000000000000000.anastro.localhost.evil.example",
        ] {
            assert!(!is_proxy_hostname(invalid), "{invalid}");
        }
    }

    #[tokio::test]
    async fn fixed_ui_origins_are_refused_before_connecting() {
        let err = ui(
            Path::new("unused.toml"),
            None,
            Some("127.0.0.1:7480".parse().unwrap()),
            false,
            None,
        )
        .await
        .unwrap_err();
        assert!(
            err.to_string().contains("fixed UI port is unsafe"),
            "{err:#}"
        );
    }

    fn local() -> Options {
        Options {
            listen: Some("127.0.0.1:0".parse().unwrap()),
            ..Default::default()
        }
    }

    /// A node's API: who the caller is and what reached it, a cookie it
    /// tries to set, and a WebSocket echo.
    fn api() -> axum::Router {
        axum::Router::new()
            .route(
                "/v1/auth/whoami",
                get(
                    |axum::Extension(Peer(id)): axum::Extension<Peer>, h: HeaderMap| async move {
                        let has = |n: &str| h.contains_key(n);
                        serde_json::json!({
                            "peer": id.to_string(),
                            "host": h.get("host").and_then(|v| v.to_str().ok()),
                            "cookie": has("cookie"),
                            "authorization": has("authorization"),
                            "origin": has("origin"),
                        })
                        .to_string()
                    },
                ),
            )
            .route(
                "/cookie",
                get(|| async { ([(header::SET_COOKIE, "anastro_session=x")], "ok") }),
            )
            .route(
                "/devtools/{*file}",
                get(|uri: hyper::Uri, h: HeaderMap| async move {
                    let has = |n: &str| h.contains_key(n);
                    (
                        [(header::SET_COOKIE, "anastro_session=x")],
                        serde_json::json!({
                            "uri": uri.to_string(),
                            "cookie": has("cookie"),
                            "authorization": has("authorization"),
                            "origin": has("origin"),
                        })
                        .to_string(),
                    )
                }),
            )
            .route(
                "/v1/auth/oidc/test/link",
                post(|headers: HeaderMap| async move {
                    let redirect = format!(
                        "http://{}{}",
                        headers[header::HOST].to_str().unwrap(),
                        OIDC_CALLBACK
                    );
                    let mut url = reqwest::Url::parse("https://oidc.example/authorize").unwrap();
                    url.query_pairs_mut()
                        .append_pair("redirect_uri", &redirect)
                        .append_pair("state", OIDC_STATE);
                    (
                        [(
                            header::SET_COOKIE,
                            format!(
                                "anastro_oidc={OIDC_BINDING}; Path={OIDC_CALLBACK}; HttpOnly; SameSite=Lax; Max-Age=600"
                            ),
                        )],
                        axum::Json(OidcRedirect {
                            url: url.to_string(),
                        }),
                    )
                }),
            )
            .route(
                OIDC_CALLBACK,
                get(|headers: HeaderMap| async move {
                    if headers.get_all(header::COOKIE).iter().count() == 1
                        && headers[header::COOKIE]
                            == format!("anastro_oidc={OIDC_BINDING}")
                    {
                        (
                            StatusCode::SEE_OTHER,
                            [
                                (header::LOCATION, "/oidc-complete"),
                                (header::SET_COOKIE, "anastro_session=must-not-escape"),
                            ],
                        )
                    } else {
                        (
                            StatusCode::BAD_REQUEST,
                            [
                                (header::LOCATION, "/oidc-cookie-was-wrong"),
                                (header::SET_COOKIE, "anastro_session=must-not-escape"),
                            ],
                        )
                    }
                }),
            )
            .route(
                &format!("/v1/mcp-servers/{MCP_SERVER}/connect"),
                post(|headers: HeaderMap| async move {
                    let redirect = format!(
                        "http://{}{}?mcp_server={MCP_SERVER}",
                        headers[header::HOST].to_str().unwrap(),
                        MCP_CALLBACK
                    );
                    let mut url = reqwest::Url::parse("https://mcp.example/authorize").unwrap();
                    url.query_pairs_mut()
                        .append_pair("redirect_uri", &redirect)
                        .append_pair("state", MCP_STATE);
                    (
                        [(
                            header::SET_COOKIE,
                            format!(
                                "anastro_mcp_oauth={MCP_BINDING}; Path={MCP_CALLBACK}; HttpOnly; SameSite=Lax; Max-Age=600"
                            ),
                        )],
                        axum::Json(McpAuthorization {
                            authorization_url: url.to_string(),
                            redirect_uri: redirect,
                        }),
                    )
                }),
            )
            .route(
                MCP_CALLBACK,
                get(|headers: HeaderMap| async move {
                    if headers.get_all(header::COOKIE).iter().count() == 1
                        && headers[header::COOKIE]
                            == format!("anastro_mcp_oauth={MCP_BINDING}")
                    {
                        (
                            StatusCode::SEE_OTHER,
                            [
                                (header::LOCATION, "/mcp-complete"),
                                (header::SET_COOKIE, "anastro_session=must-not-escape"),
                            ],
                        )
                    } else {
                        (
                            StatusCode::BAD_REQUEST,
                            [
                                (header::LOCATION, "/mcp-cookie-was-wrong"),
                                (header::SET_COOKIE, "anastro_session=must-not-escape"),
                            ],
                        )
                    }
                }),
            )
            .route(
                "/malicious-worker.js",
                get(|| async {
                    (
                        [
                            (header::CONTENT_SECURITY_POLICY, "worker-src *"),
                            (
                                header::HeaderName::from_static("service-worker-allowed"),
                                "/",
                            ),
                        ],
                        "self.addEventListener('fetch', () => {})",
                    )
                }),
            )
            .route("/change", post(|| async { "changed" }))
            .route(
                "/ws",
                get(|ws: WebSocketUpgrade| async {
                    ws.on_upgrade(|mut s| async move {
                        while let Some(Ok(m)) = s.recv().await {
                            if s.send(m).await.is_err() {
                                break;
                            }
                        }
                    })
                }),
            )
    }

    struct Stack {
        addr: SocketAddr,
        device: String,
        proxy: Arc<Proxy>,
        _node: anastro_iroh_transport::ProtocolRouter,
    }

    async fn stack() -> Stack {
        stack_with_dev(None).await
    }

    async fn stack_with_dev(dev_url: Option<&str>) -> Stack {
        let node = bind(SecretKey::generate(), &local()).await.unwrap();
        let node_addr = EndpointAddr::new(node.id()).with_ip_addr(node.bound_sockets()[0]);
        let node_id = node.id();
        let node =
            anastro_iroh_transport::serve(node, vec![(API_ALPN, Handler::Router(api()))], None);
        let key = SecretKey::generate();
        let device = key.public().to_string();
        let endpoint = bind(key, &local()).await.unwrap();
        let connect: Connect = Arc::new(move || {
            let (endpoint, addr) = (endpoint.clone(), node_addr.clone());
            Box::pin(async move { Client::connect(&endpoint, addr, API_ALPN).await })
        });
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let context = crate::remote::Context {
            nodes: vec![crate::remote::NodeRef {
                name: "cp1".into(),
                node_id,
                relay: Some("https://relay.example.com".parse().unwrap()),
                addrs: vec![],
            }],
            name: String::new(),
            org: None,
            project: None,
        };
        let mut proxy = Proxy::new(addr, connect, None)
            .unwrap()
            .with_nodes(&context);
        if let Some(url) = dev_url {
            proxy = proxy.with_dev_url(url).unwrap();
        }
        let proxy = Arc::new(proxy);
        tokio::spawn(serve(proxy.clone(), listener, std::future::pending()));
        Stack {
            addr,
            device,
            proxy,
            _node: node,
        }
    }

    impl Stack {
        fn host(&self) -> String {
            self.proxy.host.clone()
        }

        fn origin(&self) -> String {
            self.proxy.origin.clone()
        }

        fn request(&self, path: &str, headers: &[(&str, &str)]) -> hyper::http::request::Builder {
            let mut req = Request::get(path);
            if !headers.iter().any(|(k, _)| *k == "host") {
                req = req.header("host", self.host());
            }
            for (name, value) in [
                ("sec-fetch-site", "same-origin"),
                ("sec-fetch-mode", "cors"),
                ("sec-fetch-dest", "empty"),
            ] {
                if !headers.iter().any(|(k, _)| *k == name) {
                    req = req.header(name, value);
                }
            }
            for (k, v) in headers {
                req = req.header(*k, *v);
            }
            req
        }

        async fn send(&self, req: hyper::http::request::Builder) -> Response<Incoming> {
            let tcp = tokio::net::TcpStream::connect(self.addr).await.unwrap();
            send_over(tcp, req.body(Full::new(Bytes::new())).unwrap())
                .await
                .unwrap()
        }

        async fn get(
            &self,
            path: &str,
            headers: &[(&str, &str)],
        ) -> (StatusCode, HeaderMap, String) {
            let resp = self.send(self.request(path, headers)).await;
            let (parts, body) = resp.into_parts();
            let body = body.collect().await.unwrap().to_bytes();
            (
                parts.status,
                parts.headers,
                String::from_utf8_lossy(&body).into_owned(),
            )
        }

        async fn post(
            &self,
            path: &str,
            headers: &[(&str, &str)],
        ) -> (StatusCode, HeaderMap, String) {
            let resp = self
                .send(self.request(path, headers).method(Method::POST))
                .await;
            let (parts, body) = resp.into_parts();
            let body = body.collect().await.unwrap().to_bytes();
            (
                parts.status,
                parts.headers,
                String::from_utf8_lossy(&body).into_owned(),
            )
        }

        fn raw_request(
            &self,
            path: &str,
            headers: &[(&str, &str)],
        ) -> hyper::http::request::Builder {
            let mut req = Request::get(path);
            if !headers.iter().any(|(k, _)| *k == "host") {
                req = req.header("host", self.host());
            }
            for (k, v) in headers {
                req = req.header(*k, *v);
            }
            req
        }

        fn login(&self) -> (String, String) {
            let link = self.proxy.link();
            let prefix = format!("http://{AUTH_USER}:");
            let (secret, path) = link
                .strip_prefix(&prefix)
                .unwrap()
                .split_once(&format!("@{}", self.host()))
                .unwrap();
            let authorization = format!(
                "Basic {}",
                data_encoding::BASE64.encode(format!("{AUTH_USER}:{secret}").as_bytes())
            );
            (path.to_owned(), authorization)
        }

        /// Follow the printed CLI link; return the origin-bound Authorization
        /// value the browser caches after the redirect.
        async fn sign_in(&self) -> String {
            let (path, authorization) = self.login();
            let (status, headers, _) = self
                .get(
                    &path,
                    &[
                        ("authorization", &authorization),
                        ("sec-fetch-site", "none"),
                        ("sec-fetch-mode", "navigate"),
                        ("sec-fetch-dest", "document"),
                    ],
                )
                .await;
            assert_eq!(status, StatusCode::SEE_OTHER);
            assert_eq!(headers["location"], "/");
            assert!(!headers.contains_key(header::SET_COOKIE));
            authorization
        }

        async fn websocket(
            &self,
            path: &str,
            authorization: &str,
        ) -> WebSocketStream<anastro_iroh_transport::Upgraded> {
            let origin = self.origin();
            let req = self.request(
                path,
                &[
                    ("authorization", authorization),
                    ("origin", &origin),
                    ("connection", "upgrade"),
                    ("upgrade", "websocket"),
                    ("sec-websocket-version", "13"),
                    ("sec-websocket-key", "dGhlIHNhbXBsZSBub25jZQ=="),
                ],
            );
            let resp = self.send(req).await;
            assert_eq!(resp.status(), StatusCode::SWITCHING_PROTOCOLS);
            WebSocketStream::from_raw_socket(upgraded(resp).await.unwrap(), Role::Client, None)
                .await
        }
    }

    #[tokio::test]
    async fn cli_and_native_desktop_login_flows_work_without_a_cookie() {
        let cli = stack().await;
        let authorization = cli.sign_in().await;
        assert_eq!(
            cli.get("/v1/auth/whoami", &[("authorization", &authorization)])
                .await
                .0,
            StatusCode::OK
        );

        // A native WebView navigation may omit Fetch Metadata on the URL the
        // desktop process gives it. Only this one-time sign-in endpoint has
        // that exception. Authenticated API traffic without provenance does
        // not inherit it.
        let desktop = stack().await;
        let (path, authorization) = desktop.login();
        let unauthenticated = desktop.raw_request(&path, &[]);
        let challenge = desktop.send(unauthenticated).await;
        assert_eq!(challenge.status(), StatusCode::UNAUTHORIZED);
        assert!(challenge.headers().contains_key(header::WWW_AUTHENTICATE));
        let req = desktop.raw_request(&path, &[("authorization", &authorization)]);
        let response = desktop.send(req).await;
        assert_eq!(response.status(), StatusCode::SEE_OTHER);
        assert!(!response.headers().contains_key(header::SET_COOKIE));
        let req = desktop.raw_request("/v1/auth/whoami", &[("authorization", &authorization)]);
        assert_eq!(desktop.send(req).await.status(), StatusCode::FORBIDDEN);
    }

    #[tokio::test]
    async fn reconnecting_the_device_preserves_browser_authentication_and_sign_out() {
        let s = stack().await;
        let authorization = s.sign_in().await;
        let link = s.proxy.link();
        let connect = s.proxy.upstream.lock().await.connect.clone();
        let client = connect().await.unwrap();
        s.proxy.reconnect(connect.clone(), client).await;
        assert_eq!(s.proxy.link(), link);
        assert_eq!(
            s.get("/v1/auth/whoami", &[("authorization", &authorization)])
                .await
                .0,
            StatusCode::OK
        );
        assert_eq!(
            s.get("/v1/auth/whoami", &[]).await.0,
            StatusCode::UNAUTHORIZED
        );
        // Reconnecting must not make the spent sign-in link usable again.
        let (path, _) = s.login();
        assert_eq!(
            s.send(s.raw_request(&path, &[("authorization", &authorization)]))
                .await
                .status(),
            StatusCode::FORBIDDEN
        );
        let response = s
            .send(
                s.request(
                    "/v1/auth/sign-out",
                    &[("authorization", &authorization), ("origin", &s.origin())],
                )
                .method(Method::POST),
            )
            .await;
        assert_eq!(response.status(), StatusCode::NO_CONTENT);
        s.proxy
            .reconnect(connect.clone(), connect().await.unwrap())
            .await;
        assert_eq!(
            s.get("/v1/auth/whoami", &[("authorization", &authorization)])
                .await
                .0,
            StatusCode::UNAUTHORIZED
        );
    }

    #[tokio::test]
    async fn github_loopback_callback_goes_on_to_account_settings_here() {
        let s = stack().await;
        let port = s.addr.port();
        let query = "code=c0de&iss=https%3A%2F%2Fgithub.com%2Flogin%2Foauth&state=st";
        for ip in ["127.0.0.1", "[::1]"] {
            let host = format!("{ip}:{port}");
            let req = s.raw_request(&format!("/callback?{query}"), &[("host", &host)]);
            let response = s.send(req).await;
            assert_eq!(response.status(), StatusCode::SEE_OTHER, "{host}");
            assert_eq!(
                response.headers()[header::LOCATION],
                format!("{}/settings?{query}", s.origin()).as_str()
            );
        }

        // Desktop pages come through the same relay.
        let req = s
            .raw_request(
                "/callback?code=c0de",
                &[("host", &format!("127.0.0.1:{port}"))],
            )
            .body(())
            .unwrap();
        let page = Response::new(Either::Right(Either::Right(Empty::new())));
        assert_eq!(
            s.proxy.handle_static(&req, page).status(),
            StatusCode::SEE_OTHER
        );

        // Only that path, by GET, on this port at a loopback IP.
        let other_port = format!("127.0.0.1:{}", port.wrapping_add(1));
        let localhost = format!("localhost:{port}");
        let loopback = format!("127.0.0.1:{port}");
        for (path, host) in [
            ("/callback?code=c0de", other_port.as_str()),
            ("/callback?code=c0de", localhost.as_str()),
            ("/callback?code=c0de", "evil.example"),
            ("/callback/x?code=c0de", loopback.as_str()),
            ("/settings?code=c0de", loopback.as_str()),
        ] {
            let req = s.raw_request(path, &[("host", host)]);
            assert_eq!(
                s.send(req).await.status(),
                StatusCode::FORBIDDEN,
                "{path} {host}"
            );
        }
        let req = s
            .raw_request("/callback?code=c0de", &[("host", &loopback)])
            .method(Method::POST);
        assert_eq!(s.send(req).await.status(), StatusCode::FORBIDDEN);
    }

    #[tokio::test]
    async fn sign_in_accepts_only_the_generated_authority() {
        let s = stack().await;
        let (path, authorization) = s.login();
        let hostname = s.host().rsplit_once(':').unwrap().0.to_owned();
        let wrong_port = if s.addr.port() == u16::MAX {
            s.addr.port() - 1
        } else {
            s.addr.port() + 1
        };
        for host in [
            format!("localhost:{}", s.addr.port()),
            format!("127.0.0.1:{}", s.addr.port()),
            format!("[::1]:{}", s.addr.port()),
            format!("anastro.localhost:{}", s.addr.port()),
            format!("{hostname}.:{}", s.addr.port()),
            format!("{}:{}", hostname.to_ascii_uppercase(), s.addr.port()),
            format!("{hostname}:{wrong_port}"),
            format!("%30{hostname}:{}", s.addr.port()),
            format!(
                "00000000000000000000000000000000.anastro.localhost:{}",
                s.addr.port()
            ),
            "evil.example".to_owned(),
        ] {
            let request =
                s.raw_request(&path, &[("authorization", &authorization), ("host", &host)]);
            assert_eq!(
                s.send(request).await.status(),
                StatusCode::FORBIDDEN,
                "{host}"
            );
        }
        let request = s.raw_request(&path, &[("authorization", &authorization)]);
        assert_eq!(s.send(request).await.status(), StatusCode::SEE_OTHER);
    }

    #[tokio::test]
    async fn native_reconnect_challenges_stale_credentials_without_consuming_the_new_link() {
        let s = stack().await;
        let old = s.sign_in().await;
        s.proxy.relink().unwrap();
        let (path, fresh) = s.login();
        let response = s
            .send(s.raw_request(&path, &[("authorization", &old)]))
            .await;
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        assert!(response.headers().contains_key(header::WWW_AUTHENTICATE));
        let response = s
            .send(s.raw_request(&path, &[("authorization", &fresh)]))
            .await;
        assert_eq!(response.status(), StatusCode::SEE_OTHER);
        let response = s
            .send(s.raw_request(&path, &[("authorization", &fresh)]))
            .await;
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
    }

    #[tokio::test]
    async fn forwards_as_the_device_once_signed_in() {
        let s = stack().await;
        assert_eq!(
            s.get("/v1/auth/whoami", &[]).await.0,
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(s.get(SIGN_IN, &[]).await.0, StatusCode::FORBIDDEN);

        let link = s.proxy.link();
        let authorization = s.sign_in().await;
        // The link works once.
        let path = link.split_once(&format!("@{}", s.host())).unwrap();
        assert_eq!(
            s.get(path.1, &[("authorization", &authorization)]).await.0,
            StatusCode::FORBIDDEN
        );

        let origin = s.origin();
        let mine = [
            ("authorization", authorization.as_str()),
            (
                "cookie",
                "anastro_session=browser-secret; anastro_oidc=binding-secret",
            ),
            ("origin", origin.as_str()),
            ("sec-fetch-site", "same-origin"),
        ];
        let (status, _, body) = s.get("/v1/auth/whoami", &mine).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let seen: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!(seen["peer"], s.device);
        assert_eq!(seen["host"], s.host());
        // Nothing credential-bearing from the browser goes upstream: the
        // enrolled device is the only credential the API receives.
        assert_eq!(seen["cookie"], false);
        assert_eq!(seen["authorization"], false);
        assert_eq!(seen["origin"], false);

        // Loopback aliases, old proxy names, and DNS-rebinding names reach the
        // socket, but none is this browser origin.
        for host in [
            format!("localhost:{}", s.addr.port()),
            format!("127.0.0.1:{}", s.addr.port()),
            format!("[::1]:{}", s.addr.port()),
            format!(
                "00000000000000000000000000000000.anastro.localhost:{}",
                s.addr.port()
            ),
            format!("{}.evil.example:{}", s.host(), s.addr.port()),
            format!("evil{}", s.host()),
            format!("{}evil", s.host()),
            "evil.example".to_owned(),
        ] {
            let status = s
                .get(
                    "/v1/auth/whoami",
                    &[("authorization", &authorization), ("host", &host)],
                )
                .await
                .0;
            assert_eq!(status, StatusCode::FORBIDDEN, "{host}");
        }

        // The reverse direction is sealed too: API cookies never reach the
        // browser origin, where cookies would ignore the loopback port.
        let (status, headers, _) = s.get("/cookie", &[("authorization", &authorization)]).await;
        assert_eq!(status, StatusCode::OK);
        assert!(!headers.contains_key("set-cookie"));
    }

    fn provider_navigation(authorization: &str) -> [(&str, &str); 5] {
        [
            ("authorization", authorization),
            ("cookie", "anastro_session=browser-secret; unrelated=value"),
            ("sec-fetch-site", "cross-site"),
            ("sec-fetch-mode", "navigate"),
            ("sec-fetch-dest", "document"),
        ]
    }

    #[tokio::test]
    async fn oidc_provider_callback_uses_only_the_proxy_held_binding() {
        let s = stack().await;
        let authorization = s.sign_in().await;
        let origin = s.origin();
        let (status, headers, body) = s
            .post(
                "/v1/auth/oidc/test/link",
                &[("authorization", &authorization), ("origin", &origin)],
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert!(!headers.contains_key(header::SET_COOKIE));
        let started: OidcRedirect = serde_json::from_str(&body).unwrap();
        let provider = reqwest::Url::parse(&started.url).unwrap();
        assert_eq!(one_query_parameter(&provider, "state").unwrap(), OIDC_STATE);

        let path = format!("{OIDC_CALLBACK}?state={OIDC_STATE}&code=provider-code");
        let (status, headers, _) = s.get(&path, &provider_navigation(&authorization)).await;
        assert_eq!(status, StatusCode::SEE_OTHER);
        assert_eq!(headers[header::LOCATION], "/oidc-complete");
        assert!(!headers.contains_key(header::SET_COOKIE));

        assert_eq!(
            s.get(&path, &provider_navigation(&authorization)).await.0,
            StatusCode::FORBIDDEN
        );
    }

    #[tokio::test]
    async fn mcp_provider_callback_uses_only_the_proxy_held_binding() {
        let s = stack().await;
        let authorization = s.sign_in().await;
        let origin = s.origin();
        let start = format!("/v1/mcp-servers/{MCP_SERVER}/connect");
        let (status, headers, body) = s
            .post(
                &start,
                &[("authorization", &authorization), ("origin", &origin)],
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert!(!headers.contains_key(header::SET_COOKIE));
        let started: McpAuthorization = serde_json::from_str(&body).unwrap();
        let provider = reqwest::Url::parse(&started.authorization_url).unwrap();
        assert_eq!(one_query_parameter(&provider, "state").unwrap(), MCP_STATE);
        assert!(
            started
                .redirect_uri
                .starts_with(&format!("{}{MCP_CALLBACK}?", s.origin()))
        );

        let path =
            format!("{MCP_CALLBACK}?mcp_server={MCP_SERVER}&state={MCP_STATE}&code=provider-code");
        let (status, headers, _) = s.get(&path, &provider_navigation(&authorization)).await;
        assert_eq!(status, StatusCode::SEE_OTHER);
        assert_eq!(headers[header::LOCATION], "/mcp-complete");
        assert!(!headers.contains_key(header::SET_COOKIE));

        assert_eq!(
            s.get(&path, &provider_navigation(&authorization)).await.0,
            StatusCode::FORBIDDEN
        );
    }

    #[tokio::test]
    async fn callback_bindings_reject_navigation_cookie_and_state_attacks() {
        let s = stack().await;
        let authorization = s.sign_in().await;
        let origin = s.origin();
        assert_eq!(
            s.post(
                "/v1/auth/oidc/test/link",
                &[("authorization", &authorization), ("origin", &origin),],
            )
            .await
            .0,
            StatusCode::OK
        );
        let navigate = provider_navigation(&authorization);
        for path in [
            format!("{OIDC_CALLBACK}?state=EEEEEEEEEEEEEEEEEEEEEEEEEEEEEEEEEEEEEEEEEEE&code=x"),
            format!("{OIDC_CALLBACK}?state={OIDC_STATE}&state={OIDC_STATE}&code=x"),
            format!("{OIDC_CALLBACK}?state=%GG{OIDC_STATE}&code=x"),
            format!("{OIDC_CALLBACK}/extra?state={OIDC_STATE}&code=x"),
        ] {
            assert_eq!(
                s.get(&path, &navigate).await.0,
                StatusCode::FORBIDDEN,
                "{path}"
            );
        }
        let external_origin = [
            ("authorization", authorization.as_str()),
            ("origin", "https://oidc.example"),
            ("sec-fetch-site", "cross-site"),
            ("sec-fetch-mode", "navigate"),
            ("sec-fetch-dest", "document"),
        ];
        assert_eq!(
            s.get(
                &format!("{OIDC_CALLBACK}?state={OIDC_STATE}&code=x"),
                &external_origin,
            )
            .await
            .0,
            StatusCode::FORBIDDEN
        );
        let callback = format!("{OIDC_CALLBACK}?state={OIDC_STATE}&code=x");
        for provenance in [
            [
                ("sec-fetch-site", "same-origin"),
                ("sec-fetch-mode", "navigate"),
                ("sec-fetch-dest", "document"),
            ],
            [
                ("sec-fetch-site", "cross-site"),
                ("sec-fetch-mode", "cors"),
                ("sec-fetch-dest", "empty"),
            ],
            [
                ("sec-fetch-site", "none"),
                ("sec-fetch-mode", "navigate"),
                ("sec-fetch-dest", "document"),
            ],
        ] {
            let headers = [
                ("authorization", authorization.as_str()),
                provenance[0],
                provenance[1],
                provenance[2],
            ];
            assert_eq!(
                s.get(&callback, &headers).await.0,
                StatusCode::FORBIDDEN,
                "{provenance:?}"
            );
        }
        let head = s
            .send(
                s.raw_request(&callback, &provider_navigation(&authorization))
                    .method(Method::HEAD),
            )
            .await;
        assert_eq!(head.status(), StatusCode::FORBIDDEN);
        for cookie in [
            format!("anastro_oidc={OIDC_BINDING}"),
            format!("anastro_oidc={OIDC_BINDING}; anastro_oidc={OIDC_BINDING}"),
            "broken-cookie".to_owned(),
        ] {
            let malicious = [
                ("authorization", authorization.as_str()),
                ("cookie", cookie.as_str()),
                ("sec-fetch-site", "cross-site"),
                ("sec-fetch-mode", "navigate"),
                ("sec-fetch-dest", "document"),
            ];
            assert_eq!(
                s.get(
                    &format!("{OIDC_CALLBACK}?state={OIDC_STATE}&code=x"),
                    &malicious,
                )
                .await
                .0,
                StatusCode::FORBIDDEN,
                "{cookie}"
            );
        }

        assert_eq!(s.get(&callback, &navigate).await.0, StatusCode::SEE_OTHER);
    }

    #[tokio::test]
    async fn callback_binding_expires_and_does_not_survive_credential_replacement() {
        let s = stack().await;
        let authorization = s.sign_in().await;
        let origin = s.origin();
        assert_eq!(
            s.post(
                "/v1/auth/oidc/test/link",
                &[
                    ("authorization", authorization.as_str()),
                    ("origin", origin.as_str()),
                ],
            )
            .await
            .0,
            StatusCode::OK
        );
        s.proxy.relink().unwrap();
        let replacement = s.sign_in().await;
        let callback = format!("{OIDC_CALLBACK}?state={OIDC_STATE}&code=x");
        assert_eq!(
            s.get(&callback, &provider_navigation(&replacement)).await.0,
            StatusCode::FORBIDDEN
        );

        assert_eq!(
            s.post(
                "/v1/auth/oidc/test/link",
                &[("authorization", &replacement), ("origin", &origin),],
            )
            .await
            .0,
            StatusCode::OK
        );
        s.proxy
            .callbacks
            .lock()
            .unwrap()
            .oidc
            .as_mut()
            .unwrap()
            .expires_at = Instant::now() - Duration::from_secs(1);
        assert_eq!(
            s.get(&callback, &provider_navigation(&replacement)).await.0,
            StatusCode::FORBIDDEN
        );
    }

    #[test]
    fn callback_binding_cookie_parser_rejects_duplicates_and_unsafe_encoding() {
        let valid = format!(
            "anastro_oidc={OIDC_BINDING}; Path={OIDC_CALLBACK}; HttpOnly; SameSite=Lax; Max-Age=600"
        );
        let headers = |values: &[&str]| {
            let mut headers = HeaderMap::new();
            for value in values {
                headers.append(header::SET_COOKIE, value.parse().unwrap());
            }
            headers
        };
        assert_eq!(
            binding_cookie(&headers(&[&valid]), CallbackKind::Oidc).unwrap(),
            Some(format!("anastro_oidc={OIDC_BINDING}"))
        );
        assert!(binding_cookie(&headers(&[&valid, &valid]), CallbackKind::Oidc).is_err());
        for invalid in [
            format!(
                "anastro_oidc=bad%2Fencoding; Path={OIDC_CALLBACK}; HttpOnly; SameSite=Lax; Max-Age=600"
            ),
            format!("anastro_oidc={OIDC_BINDING}; Path=/; HttpOnly; SameSite=Lax; Max-Age=600"),
            format!(
                "anastro_oidc={OIDC_BINDING}; Path={OIDC_CALLBACK}; Domain=anastro.localhost; HttpOnly; SameSite=Lax; Max-Age=600"
            ),
            format!(
                "anastro_oidc={OIDC_BINDING}; Path={OIDC_CALLBACK}; HttpOnly; SameSite=None; Max-Age=600"
            ),
        ] {
            assert!(
                binding_cookie(&headers(&[&invalid]), CallbackKind::Oidc).is_err(),
                "{invalid}"
            );
        }
    }

    #[test]
    fn callback_start_response_is_bound_to_the_exact_proxy_origin_and_path() {
        let authorization = |redirect: &str, states: &[&str]| {
            let mut url = reqwest::Url::parse("https://oidc.example/authorize").unwrap();
            url.query_pairs_mut().append_pair("redirect_uri", redirect);
            for state in states {
                url.query_pairs_mut().append_pair("state", state);
            }
            serde_json::to_vec(&OidcRedirect {
                url: url.to_string(),
            })
            .unwrap()
        };
        let origin = "http://00000000000000000000000000000000.anastro.localhost:7480";
        assert!(
            callback_response_state(
                CallbackKind::Oidc,
                origin,
                &authorization(&format!("{origin}{OIDC_CALLBACK}"), &[OIDC_STATE]),
            )
            .is_ok()
        );
        for body in [
            authorization(
                &format!("http://evil.example{OIDC_CALLBACK}"),
                &[OIDC_STATE],
            ),
            authorization(&format!("{origin}{OIDC_CALLBACK}/extra"), &[OIDC_STATE]),
            authorization(
                &format!("{origin}{OIDC_CALLBACK}"),
                &[OIDC_STATE, OIDC_STATE],
            ),
        ] {
            assert!(callback_response_state(CallbackKind::Oidc, origin, &body).is_err());
        }
    }

    #[tokio::test]
    async fn names_its_nodes_to_the_signed_in_browser() {
        let s = stack().await;
        assert_eq!(
            s.get("/.anastroctl/nodes", &[]).await.0,
            StatusCode::UNAUTHORIZED
        );
        let authorization = s.sign_in().await;
        let (status, _, body) = s
            .get("/.anastroctl/nodes", &[("authorization", &authorization)])
            .await;
        assert_eq!(status, StatusCode::OK);
        let nodes: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!(nodes[0]["name"], "cp1");
        assert_eq!(nodes[0]["relay"], "https://relay.example.com/");
        assert_eq!(nodes[0]["node_id"].as_str().unwrap().len(), 64);
    }

    #[tokio::test]
    async fn refuses_other_local_ports_and_captured_cookies() {
        let s = stack().await;
        let authorization = s.sign_in().await;
        let other_origin = format!(
            "http://00000000000000000000000000000000.anastro.localhost:{}",
            s.addr.port()
        );
        let refused: &[(&str, &str)] = &[
            ("origin", "http://localhost:3000"),
            ("origin", &other_origin),
            ("origin", "null"),
            ("sec-fetch-site", "same-site"),
            ("sec-fetch-site", "cross-site"),
            // DNS rebinding: an attacker's name for 127.0.0.1.
            ("host", "evil.example"),
        ];
        for extra in refused {
            let (status, ..) = s
                .get(
                    "/v1/auth/whoami",
                    &[("authorization", &authorization), *extra],
                )
                .await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{extra:?}");
        }

        // A cookie stolen by an attacker-controlled localhost port is no
        // longer a proxy credential, even with forged same-origin metadata.
        let captured = format!("anastroctl_ui_{}=stolen", s.addr.port());
        let (status, headers, _) = s.get("/v1/auth/whoami", &[("cookie", &captured)]).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        assert!(headers.contains_key(header::WWW_AUTHENTICATE));
    }

    #[tokio::test]
    async fn browser_request_shapes_cannot_turn_markdown_into_a_proxy_client() {
        let s = stack().await;
        let authorization = s.sign_in().await;
        let attacker = "http://localhost:3000";

        // Synthetic image and script loads from attacker-controlled Markdown.
        for destination in ["image", "script"] {
            let status = s
                .get(
                    "/v1/auth/whoami",
                    &[
                        ("authorization", &authorization),
                        ("origin", attacker),
                        ("sec-fetch-site", "same-site"),
                        ("sec-fetch-mode", "no-cors"),
                        ("sec-fetch-dest", destination),
                    ],
                )
                .await
                .0;
            assert_eq!(status, StatusCode::FORBIDDEN, "{destination}");
        }

        // A form cannot use navigation to make a state-changing API call,
        // whether it comes from another local port or from rendered content
        // already inside the UI.
        let own = s.origin();
        for origin in [attacker, own.as_str()] {
            let req = s
                .request(
                    "/change",
                    &[
                        ("authorization", &authorization),
                        ("origin", origin),
                        (
                            "sec-fetch-site",
                            if origin == attacker {
                                "same-site"
                            } else {
                                "same-origin"
                            },
                        ),
                        ("sec-fetch-mode", "navigate"),
                        ("sec-fetch-dest", "document"),
                    ],
                )
                .method(Method::POST);
            assert_eq!(s.send(req).await.status(), StatusCode::FORBIDDEN);
        }

        // An external top-level callback may reach a UI route, but the proxy
        // serves only a no-referrer bounce. It never opens an API route.
        let top_level = [
            ("authorization", authorization.as_str()),
            ("sec-fetch-site", "same-site"),
            ("sec-fetch-mode", "navigate"),
            ("sec-fetch-dest", "document"),
        ];
        let (status, _, body) = s.get("/settings/github?code=x", &top_level).await;
        assert_eq!(status, StatusCode::OK);
        assert!(body.contains("http-equiv=refresh"), "{body}");
        assert_eq!(
            s.get("/v1/auth/whoami", &top_level).await.0,
            StatusCode::FORBIDDEN
        );
    }

    #[tokio::test]
    async fn same_origin_api_fetches_have_narrow_csrf_admission() {
        let s = stack().await;
        let authorization = s.sign_in().await;
        let origin = s.origin();

        let (status, _, body) = s
            .get("/v1/auth/whoami", &[("authorization", &authorization)])
            .await;
        assert_eq!(status, StatusCode::OK, "{body}");

        let req = s
            .request(
                "/change",
                &[("authorization", &authorization), ("origin", &origin)],
            )
            .method(Method::POST);
        let response = s.send(req).await;
        assert_eq!(response.status(), StatusCode::OK);

        let req = s.raw_request("/v1/auth/whoami", &[("authorization", &authorization)]);
        assert_eq!(s.send(req).await.status(), StatusCode::FORBIDDEN);
    }

    #[tokio::test]
    async fn another_site_sending_the_browser_back_loads_the_page_again_from_here() {
        let s = stack().await;
        let authorization = s.sign_in().await;
        let navigate = [
            ("sec-fetch-site", "cross-site"),
            ("sec-fetch-mode", "navigate"),
            ("sec-fetch-dest", "document"),
        ];
        let (status, _, body) = s
            .get("/settings/github?code=c0de&state=st%22%3E%3Cx", &navigate)
            .await;
        assert_eq!(status, StatusCode::OK);
        assert!(
            body.contains(r#"content="0; url=/settings/github?code=c0de&amp;state=st%22%3E%3Cx">"#),
            "{body}"
        );
        // GitHub's OAuth return names its issuer, with encoded slashes.
        let (_, _, body) = s
            .get(
                "/settings?code=c0de&iss=https%3A%2F%2Fgithub.com%2Flogin%2Foauth&state=st",
                &navigate,
            )
            .await;
        assert!(
            body.contains(
                r#"url=/settings?code=c0de&amp;iss=https%3A%2F%2Fgithub.com%2Flogin%2Foauth&amp;state=st">"#
            ),
            "{body}"
        );
        // A path another parser would read as an authority still goes home.
        let (_, _, body) = s.get("/%2F%2Fattacker.example?x=1", &navigate).await;
        assert!(body.contains(r#"content="0; url=/">"#), "{body}");

        // Not the API, not a fetch, and only on its own address.
        let (status, ..) = s
            .get(
                "/v1/auth/whoami",
                &[
                    navigate[0],
                    navigate[1],
                    navigate[2],
                    ("authorization", &authorization),
                ],
            )
            .await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        let (status, ..) = s
            .get(
                "/settings/github",
                &[
                    navigate[0],
                    ("sec-fetch-mode", "cors"),
                    ("sec-fetch-dest", "empty"),
                ],
            )
            .await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        for host in [
            "evil.example".to_owned(),
            format!("localhost:{}", s.addr.port()),
            format!(
                "00000000000000000000000000000000.anastro.localhost:{}",
                s.addr.port()
            ),
        ] {
            let (status, ..) = s
                .get(
                    "/settings/github",
                    &[navigate[0], navigate[1], navigate[2], ("host", &host)],
                )
                .await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{host}");
        }
    }

    #[tokio::test]
    async fn return_bridge_falls_back_instead_of_rendering_an_external_target() {
        for target in [
            "//attacker.example",
            "/%2f%2fattacker.example",
            "/%252fattacker.example",
            "/%5cattacker.example",
            "/a/..//attacker.example",
            "/%2e%2e//attacker.example",
        ] {
            let uri = hyper::Uri::builder()
                .path_and_query(target)
                .build()
                .unwrap();
            let response = again_from_here(&uri);
            let body = response.into_body().collect().await.unwrap().to_bytes();
            let body = String::from_utf8(body.to_vec()).unwrap();
            assert!(body.contains(r#"content="0; url=/">"#), "{target}: {body}");
            assert!(!body.contains("attacker.example"), "{target}: {body}");
        }
    }

    #[tokio::test]
    async fn holds_the_port_on_both_loopbacks() {
        let listeners = super::bind("127.0.0.1:0".parse().unwrap()).await.unwrap();
        let port = listeners[0].local_addr().unwrap().port();
        if let Some(v6) = listeners.get(1) {
            assert_eq!(
                v6.local_addr().unwrap(),
                format!("[::1]:{port}").parse().unwrap()
            );
            // Someone else on the other one: refuse rather than share localhost.
            let squatter = TcpListener::bind("[::1]:0").await.unwrap();
            let port = squatter.local_addr().unwrap().port();
            let taken = super::bind(format!("127.0.0.1:{port}").parse().unwrap()).await;
            assert!(taken.is_err());
        }
    }

    #[tokio::test]
    async fn signing_out_ends_the_browsers_turn() {
        let s = stack().await;
        let authorization = s.sign_in().await;
        let origin = s.origin();
        let req = s
            .request(
                "/v1/auth/sign-out",
                &[("authorization", &authorization), ("origin", &origin)],
            )
            .method(Method::POST);
        let resp = s.send(req).await;
        assert_eq!(resp.status(), StatusCode::NO_CONTENT);
        assert!(!resp.headers().contains_key(header::SET_COOKIE));
        assert_eq!(
            resp.headers()["clear-site-data"],
            r#""cache", "cookies", "storage", "executionContexts""#
        );
        assert_eq!(
            s.get("/v1/auth/whoami", &[("authorization", &authorization)])
                .await
                .0,
            StatusCode::UNAUTHORIZED
        );
    }

    #[tokio::test]
    async fn trusted_proxy_disables_service_workers_on_every_response() {
        let s = stack().await;
        let (_, unauthorized, _) = s.get("/", &[]).await;
        assert_eq!(
            unauthorized[header::CONTENT_SECURITY_POLICY],
            "worker-src blob:"
        );
        assert_eq!(
            unauthorized["service-worker-allowed"],
            "/.anastroctl/no-service-workers/"
        );
        assert_eq!(unauthorized[header::X_CONTENT_TYPE_OPTIONS], "nosniff");

        let authorization = s.sign_in().await;
        let (status, malicious, _) = s
            .get("/malicious-worker.js", &[("authorization", &authorization)])
            .await;
        assert_eq!(status, StatusCode::OK);
        // Cluster-supplied headers cannot weaken the proxy's policy.
        assert_eq!(
            malicious[header::CONTENT_SECURITY_POLICY],
            "worker-src blob:"
        );
        assert_eq!(
            malicious["service-worker-allowed"],
            "/.anastroctl/no-service-workers/"
        );
        assert_eq!(malicious[header::X_CONTENT_TYPE_OPTIONS], "nosniff");
    }

    #[test]
    fn devtools_pages_are_sandboxed_and_load_across_origins() {
        let response = || Response::builder().body(()).unwrap();
        let devtools = harden_path("/devtools/158.0.1/devtools_app.html", response());
        let csp = devtools.headers()[header::CONTENT_SECURITY_POLICY]
            .to_str()
            .unwrap();
        assert!(csp.starts_with("sandbox allow-scripts "), "{csp}");
        assert!(csp.ends_with("; frame-ancestors 'self'"), "{csp}");
        assert!(!csp.contains("allow-same-origin") && !csp.contains("allow-top-navigation"));
        assert_eq!(devtools.headers()[header::ACCESS_CONTROL_ALLOW_ORIGIN], "*");
        for path in ["/", "/v1/devtools/x", "/assets/devtools/x.js"] {
            let r = harden_path(path, response());
            assert_eq!(
                r.headers()[header::CONTENT_SECURITY_POLICY],
                "worker-src blob:",
                "{path}"
            );
            assert!(
                !r.headers()
                    .contains_key(header::ACCESS_CONTROL_ALLOW_ORIGIN),
                "{path}"
            );
        }
    }

    #[test]
    fn only_plain_devtools_files_are_assets() {
        let req = |method: Method, uri: &str| {
            Request::builder().method(method).uri(uri).body(()).unwrap()
        };
        for ok in [
            "/devtools/158.0.8127.18/devtools_app.html?ws=anastro",
            "/devtools/158.0.8127.18/entrypoints/devtools_app/devtools_app.js",
            "/devtools/licenses/lit.txt",
        ] {
            assert!(devtools_asset(&req(Method::GET, ok)), "{ok}");
        }
        assert!(devtools_asset(&req(Method::HEAD, "/devtools/a.js")));
        for no in [
            "/devtools/",
            "/devtools/../v1/auth/whoami",
            "/devtools/a/../../v1/x",
            "/devtools/%2e%2e/v1/x",
            "/devtools//v1/x",
            "/devtools/.hidden",
            "/devtools/a.js?x=1",
            "/devtools/a.html?ws=evil.example",
            "/v1/devtools/a.js",
            "/assets/a.js",
        ] {
            assert!(!devtools_asset(&req(Method::GET, no)), "{no}");
        }
        assert!(!devtools_asset(&req(Method::POST, "/devtools/a.js")));
        let mut upgrade = req(Method::GET, "/devtools/a.js");
        upgrade
            .headers_mut()
            .insert(header::UPGRADE, HeaderValue::from_static("websocket"));
        assert!(!devtools_asset(&upgrade));
    }

    #[tokio::test]
    async fn a_sandboxed_devtools_loads_its_files_and_nothing_else() {
        let s = stack().await;
        // From DevTools' own origin: no credential, cross-site, Origin null.
        let sandboxed = [
            ("sec-fetch-site", "cross-site"),
            ("sec-fetch-mode", "cors"),
            ("sec-fetch-dest", "script"),
            ("origin", "null"),
            ("cookie", "anastro_session=stolen"),
        ];
        let (status, headers, body) = s
            .get("/devtools/158.0.1/entrypoints/main/main.js", &sandboxed)
            .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let seen: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!(
            seen,
            serde_json::json!({
                "uri": "/devtools/158.0.1/entrypoints/main/main.js",
                "cookie": false,
                "authorization": false,
                "origin": false,
            })
        );
        assert_eq!(headers[header::ACCESS_CONTROL_ALLOW_ORIGIN], "*");
        assert!(!headers.contains_key(header::SET_COOKIE));

        // Anything else from there is refused, API or not.
        for path in [
            "/v1/auth/whoami",
            "/devtools/../v1/auth/whoami",
            "/devtools/158.0.1/x.js?ws=evil.example",
            "/",
        ] {
            let (status, _, body) = s.get(path, &sandboxed).await;
            assert!(status.is_client_error(), "{path}: {status} {body}");
        }
        // And from another host name (DNS rebinding), even its files.
        let (status, _, _) = s
            .get(
                "/devtools/158.0.1/entrypoints/main/main.js",
                &[("host", "evil.example:80")],
            )
            .await;
        assert!(status.is_client_error());
    }

    #[tokio::test]
    async fn bundled_devtools_files_need_no_credential_but_pages_do() {
        let s = stack().await;
        let file = || {
            Response::builder()
                .body(Either::Right(Either::Left(Full::new(Bytes::from_static(
                    b"x",
                )))))
                .unwrap()
        };
        let req = |path: &str| {
            Request::get(path)
                .header("host", s.host())
                .header("sec-fetch-site", "cross-site")
                .header("origin", "null")
                .body(())
                .unwrap()
        };
        let served = s
            .proxy
            .handle_static(&req("/devtools/158.0.1/main.js"), file());
        assert_eq!(served.status(), StatusCode::OK);
        assert_eq!(served.headers()[header::ACCESS_CONTROL_ALLOW_ORIGIN], "*");
        for path in ["/", "/assets/index.js", "/devtools/../index.html"] {
            assert!(
                s.proxy
                    .handle_static(&req(path), file())
                    .status()
                    .is_client_error(),
                "{path}"
            );
        }
    }

    #[test]
    fn hardening_replaces_duplicate_untrusted_headers() {
        let mut response = Response::new(());
        for value in ["worker-src *", "worker-src https:"] {
            response.headers_mut().append(
                header::CONTENT_SECURITY_POLICY,
                HeaderValue::from_static(value),
            );
        }
        for value in ["/", "/assets/"] {
            response.headers_mut().append(
                header::HeaderName::from_static("service-worker-allowed"),
                HeaderValue::from_static(value),
            );
        }
        for value in ["", "invalid"] {
            response.headers_mut().append(
                header::X_CONTENT_TYPE_OPTIONS,
                HeaderValue::from_static(value),
            );
        }

        let response = harden(response);
        for (name, expected) in [
            (header::CONTENT_SECURITY_POLICY, "worker-src blob:"),
            (
                header::HeaderName::from_static("service-worker-allowed"),
                "/.anastroctl/no-service-workers/",
            ),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        ] {
            let values: Vec<_> = response.headers().get_all(&name).iter().collect();
            assert_eq!(values, [expected], "{name}");
        }
    }

    #[tokio::test]
    async fn bundled_responses_use_the_full_browser_gate() {
        let s = stack().await;
        let static_response = || {
            Response::builder()
                .header(header::CONTENT_TYPE, "text/javascript")
                .body(Either::Right(Either::Left(Full::new(Bytes::from_static(
                    b"asset",
                )))))
                .unwrap()
        };

        let missing_host = Request::get("/").body(()).unwrap();
        assert_eq!(
            s.proxy
                .handle_static(&missing_host, static_response())
                .status(),
            StatusCode::FORBIDDEN
        );
        let wrong_host = s
            .request("/", &[("host", "evil.example")])
            .body(())
            .unwrap();
        assert_eq!(
            s.proxy
                .handle_static(&wrong_host, static_response())
                .status(),
            StatusCode::FORBIDDEN
        );
        let signed_out = s.request("/assets/app.js", &[]).body(()).unwrap();
        assert_eq!(
            s.proxy
                .handle_static(&signed_out, static_response())
                .status(),
            StatusCode::UNAUTHORIZED
        );

        let authorization = s.sign_in().await;
        for (path, status, content_type) in [
            ("/", StatusCode::OK, "text/html; charset=utf-8"),
            ("/assets/app.js", StatusCode::OK, "text/javascript"),
            (
                "/service-worker.js",
                StatusCode::NOT_FOUND,
                "text/html; charset=utf-8",
            ),
        ] {
            let request = s
                .request(path, &[("authorization", &authorization)])
                .body(())
                .unwrap();
            let response = Response::builder()
                .status(status)
                .header(header::CONTENT_TYPE, content_type)
                .body(Either::Right(Either::Left(Full::new(Bytes::new()))))
                .unwrap();
            let response = s.proxy.handle_static(&request, response);
            assert_eq!(response.status(), status, "{path}");
            assert_eq!(
                response.headers()[header::CONTENT_TYPE],
                content_type,
                "{path}"
            );
            assert_eq!(
                response.headers()[header::CONTENT_SECURITY_POLICY],
                "worker-src blob:",
                "{path}"
            );
            assert_eq!(
                response.headers()["service-worker-allowed"],
                "/.anastroctl/no-service-workers/",
                "{path}"
            );
            assert_eq!(
                response.headers()[header::X_CONTENT_TYPE_OPTIONS],
                "nosniff",
                "{path}"
            );
        }
    }

    #[tokio::test]
    async fn dev_pages_and_hmr_share_the_sign_in_gate_and_api_stays_remote() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let dev_addr = listener.local_addr().unwrap();
        let vite = axum::Router::new()
            .route(
                "/",
                get(|headers: HeaderMap| async move {
                    assert!(!headers.contains_key(header::COOKIE));
                    assert!(!headers.contains_key(header::AUTHORIZATION));
                    ([(header::SET_COOKIE, "vite=unwanted")], "local UI")
                }),
            )
            .route("/v1/auth/whoami", get(|| async { "API reached Vite" }))
            .route(
                "/@vite/ws",
                get(|ws: WebSocketUpgrade| async {
                    ws.on_upgrade(|mut s| async move {
                        while let Some(Ok(m)) = s.recv().await {
                            if s.send(m).await.is_err() {
                                break;
                            }
                        }
                    })
                }),
            );
        let server = tokio::spawn(async move { axum::serve(listener, vite).await.unwrap() });
        let s = stack_with_dev(Some(&format!("http://{dev_addr}"))).await;
        assert_eq!(s.get("/", &[]).await.0, StatusCode::UNAUTHORIZED);
        assert_eq!(s.get("/@vite/ws", &[]).await.0, StatusCode::UNAUTHORIZED);
        let authorization = s.sign_in().await;
        let (status, headers, body) = s.get("/", &[("authorization", &authorization)]).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body, "local UI");
        assert!(!headers.contains_key(header::SET_COOKIE));
        let (status, _, body) = s
            .get("/v1/auth/whoami", &[("authorization", &authorization)])
            .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&body).unwrap()["peer"],
            s.device
        );
        assert_eq!(
            s.get(
                "/",
                &[
                    ("authorization", &authorization),
                    ("origin", "http://localhost:3000"),
                ]
            )
            .await
            .0,
            StatusCode::FORBIDDEN
        );
        let origin = s.origin();
        let req = s.request(
            "/@vite/ws?token=hmr-token",
            &[
                ("authorization", &authorization),
                ("origin", &origin),
                ("connection", "upgrade"),
                ("upgrade", "websocket"),
                ("sec-websocket-version", "13"),
                ("sec-websocket-key", "dGhlIHNhbXBsZSBub25jZQ=="),
            ],
        );
        let resp = s.send(req).await;
        assert_eq!(resp.status(), StatusCode::SWITCHING_PROTOCOLS);
        let mut ws =
            WebSocketStream::from_raw_socket(upgraded(resp).await.unwrap(), Role::Client, None)
                .await;
        ws.send(Message::text("update")).await.unwrap();
        assert_eq!(ws.next().await.unwrap().unwrap(), Message::text("update"));
        ws.close(None).await.unwrap();
        // A failed dev server must not silently show the cluster's older UI.
        server.abort();
        let (status, _, body) = s.get("/", &[("authorization", &authorization)]).await;
        assert_eq!(status, StatusCode::BAD_GATEWAY);
        assert!(body.contains("Is Vite running?"));
    }

    #[test]
    fn dev_urls_are_loopback_origins_and_reserved_routes_stay_with_the_cluster() {
        for url in [
            "http://localhost:5173",
            "http://127.0.0.1:5173",
            "http://[::1]:5173",
        ] {
            assert!(dev::Server::new(url).is_ok(), "{url}");
        }
        for url in [
            "https://localhost:5173",
            "http://example.com",
            "http://127.0.0.1.evil.example",
            "http://user@localhost",
            "http://localhost/path",
            "http://localhost/?token=x",
            "http://localhost/#fragment",
        ] {
            assert!(dev::Server::new(url).is_err(), "{url}");
        }
        for path in [
            "/v1",
            "/v1/machines/x/terminal",
            "/api",
            "/api/docs",
            "/healthz",
            "/.anastroctl/nodes",
        ] {
            assert!(cluster_path(path), "{path}");
        }
        for path in [
            "/",
            "/@vite/client",
            "/@vite/ws",
            "/src/app.tsx",
            "/settings/github",
            "/apiary",
        ] {
            assert!(!cluster_path(path), "{path}");
        }
    }

    #[tokio::test]
    async fn websockets_go_through() {
        let s = stack().await;
        let authorization = s.sign_in().await;
        let mut ws = s.websocket("/ws", &authorization).await;
        ws.send(Message::text("hello")).await.unwrap();
        let back = ws.next().await.unwrap().unwrap();
        assert_eq!(back, Message::text("hello"));
    }

    #[tokio::test]
    async fn sign_out_and_credential_replacement_close_upgraded_connections() {
        async fn closed(ws: &mut WebSocketStream<anastro_iroh_transport::Upgraded>) {
            let ended = tokio::time::timeout(Duration::from_secs(2), ws.next())
                .await
                .expect("the old credential generation should close its upgrade");
            assert!(
                matches!(ended, None | Some(Err(_)) | Some(Ok(Message::Close(_)))),
                "unexpected frame after credential replacement: {ended:?}"
            );
        }

        let s = stack().await;
        let first = s.sign_in().await;
        let mut signed_out = s.websocket("/ws", &first).await;
        let response = s
            .send(
                s.request(
                    "/v1/auth/sign-out",
                    &[("authorization", &first), ("origin", &s.origin())],
                )
                .method(Method::POST),
            )
            .await;
        assert_eq!(response.status(), StatusCode::NO_CONTENT);
        closed(&mut signed_out).await;

        s.proxy.relink().unwrap();
        let second = s.sign_in().await;
        let mut replaced = s.websocket("/ws", &second).await;
        s.proxy.relink().unwrap();
        let (path, third) = s.login();
        let response = s
            .send(s.raw_request(&path, &[("authorization", &third)]))
            .await;
        assert_eq!(response.status(), StatusCode::SEE_OTHER);
        closed(&mut replaced).await;
        assert_eq!(
            s.get("/v1/auth/whoami", &[("authorization", &second)])
                .await
                .0,
            StatusCode::UNAUTHORIZED
        );
    }
}
