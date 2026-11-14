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

use anastro_api_types::WhoAmI;
use anastro_api_types::redirect::SameOriginPath;
use anastro_iroh_transport::{API_ALPN, Client};
use anyhow::{Context as _, bail};
use http_body_util::{BodyExt, Either, Empty, Full};
use hyper::body::{Bytes, Incoming};
use hyper::header::{self, HeaderMap, HeaderValue};
use hyper::{Method, Request, Response, StatusCode};
use hyper_util::rt::TokioIo;
use tokio::net::TcpListener;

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
pub async fn user(client: &Client) -> anyhow::Result<String> {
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
    token: Mutex<Option<String>>,
    upstream: tokio::sync::Mutex<Upstream>,
    nodes: Option<String>,
    dev: Option<dev::Server>,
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
        Ok(Self {
            origin: format!("http://{host}"),
            host,
            realm: random()?,
            code: Mutex::new(Some(random()?)),
            token: Mutex::new(None),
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

    /// Whether a desktop-owned static response may be served on this proxy's
    /// authority. API and sign-in requests perform the same check internally.
    pub fn accepts_host(&self, headers: &HeaderMap) -> bool {
        self.own_host(headers)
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

    fn signed_in(&self, headers: &HeaderMap) -> bool {
        self.token
            .lock()
            .unwrap()
            .as_deref()
            .is_some_and(|token| Self::has_credential(headers, token))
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
        *self.token.lock().unwrap() = Some(given);
        Response::builder()
            .status(StatusCode::SEE_OTHER)
            .header(header::LOCATION, "/")
            .header(header::CACHE_CONTROL, "no-store")
            .header(header::REFERRER_POLICY, "no-referrer")
            .body(Either::Right(Either::Right(Empty::new())))
            .expect("valid response")
    }

    pub async fn handle(&self, req: Request<Incoming>) -> Response<Body> {
        harden(self.handle_inner(req).await)
    }

    async fn handle_inner(&self, req: Request<Incoming>) -> Response<Body> {
        if self.sent_from_elsewhere(&req) {
            return again_from_here(req.uri());
        }
        if req.uri().path() == SIGN_IN {
            return self.sign_in(&req);
        }
        if let Err(why) = self.browser_request(&req) {
            return page(StatusCode::FORBIDDEN, why);
        }
        if !self.signed_in(req.headers()) {
            return self.challenge(
                StatusCode::UNAUTHORIZED,
                "Signed out. Open the link anastroctl ui printed, or run it again.",
            );
        }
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
            *self.token.lock().unwrap() = None;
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
        self.forward(req).await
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

    async fn forward(&self, mut req: Request<Incoming>) -> Response<Body> {
        let upgrade = req.headers().contains_key(header::UPGRADE);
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
        // The exact Host was already checked. Apid takes the passkey relying
        // party and OIDC callback from this enrolled-device-authenticated
        // randomized origin.
        let host = parts
            .headers
            .get(header::HOST)
            .cloned()
            .unwrap_or(HeaderValue::from_static("anastro"));
        let mut out = Request::builder()
            .method(parts.method)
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
        // Cookies for localhost would reach every local port.
        resp.headers_mut().remove(header::SET_COOKIE);
        if let (StatusCode::SWITCHING_PROTOCOLS, Some(local)) = (resp.status(), local) {
            let remote = hyper::upgrade::on(&mut resp);
            tokio::spawn(async move {
                if let (Ok(a), Ok(b)) = tokio::join!(local, remote) {
                    let _ =
                        tokio::io::copy_bidirectional(&mut TokioIo::new(a), &mut TokioIo::new(b))
                            .await;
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
fn harden(mut response: Response<Body>) -> Response<Body> {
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

/// Routes owned by the cluster or the authenticated proxy, never by Vite.
fn cluster_path(path: &str) -> bool {
    ["/v1", "/api", "/healthz", "/.anastroctl"]
        .iter()
        .any(|prefix| path == *prefix || path.starts_with(&format!("{prefix}/")))
}

/// A plain page saying `text`.
pub fn page(status: StatusCode, text: &str) -> Response<Body> {
    let html = format!(
        "<!doctype html><meta charset=utf-8><title>anastroctl ui</title><p>{}</p>\n",
        text.replace('&', "&amp;").replace('<', "&lt;")
    );
    Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, "text/html; charset=utf-8")
        .header(header::CACHE_CONTROL, "no-store")
        .header(header::X_FRAME_OPTIONS, "DENY")
        .body(Either::Right(Either::Left(Full::new(Bytes::from(html)))))
        .expect("valid response")
}

/// A page that loads `uri` again, now as a navigation from this origin, which
/// carries the cookie. It shows nothing of the UI.
fn again_from_here(uri: &hyper::Uri) -> Response<Body> {
    let to = uri.path_and_query().map_or("/", |p| p.as_str());
    let to = SameOriginPath::parse(to)
        .unwrap_or_else(|| SameOriginPath::parse("/").expect("static root path is same-origin"));
    let to = to
        .as_str()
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
    use anastro_iroh_transport::{
        EndpointAddr, Handler, Options, Peer, SecretKey, bind, send_over, upgraded,
    };
    use axum::extract::ws::WebSocketUpgrade;
    use axum::routing::{get, post};
    use futures::{SinkExt, StreamExt};
    use tokio_tungstenite::WebSocketStream;
    use tokio_tungstenite::tungstenite::{Message, protocol::Role};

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
            https_api: None,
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
        let origin = s.origin();
        let req = s.request(
            "/ws",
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
        let io = upgraded(resp).await.unwrap();
        let mut ws = WebSocketStream::from_raw_socket(io, Role::Client, None).await;
        ws.send(Message::text("hello")).await.unwrap();
        let back = ws.next().await.unwrap().unwrap();
        assert_eq!(back, Message::text("hello"));
    }
}
