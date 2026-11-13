//! `anastroctl ui` (§15.1, §18.3): the web UI on loopback, forwarded over iroh
//! as this device, so the browser is you without a web session.
//!
//! Whatever reaches the port acts as you, so the proxy serves only the browser
//! it opened. The link it prints carries a single-use code, traded for an
//! `HttpOnly`, `SameSite=Strict` cookie that every request must carry. Other
//! localhost ports share cookies and count as the same site, so a request must
//! also name this listener as its `Host` (no DNS rebinding), and come from
//! this origin: an `Origin` that isn't it, or a `Sec-Fetch-Site` other than
//! `same-origin` or `none` (the address bar), is refused.
//!
//! The link names `localhost`, since passkeys and OIDC take no IP address as
//! the relying party. Browsers resolve it to `::1` or `127.0.0.1`, so the
//! proxy holds the port on both: whatever else held the other one would get
//! the link and the cookie.

use std::future::Future;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::path::Path;
use std::pin::Pin;
use std::sync::{Arc, Mutex};

use anastro_api_types::WhoAmI;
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
    // Asked for an address, that one; otherwise the usual port or the next free one.
    let (listen, fixed) = match listen {
        Some(l) => (l, true),
        None => (SocketAddr::from((Ipv4Addr::LOCALHOST, DEFAULT_PORT)), false),
    };
    if !listen.ip().is_loopback() {
        bail!("the UI listens on loopback only");
    }
    let session = Arc::new(Session::open(client_file, context, As::Device).await?);
    let connect = connector(session.clone());
    let client = connect().await?;
    let name = user(&client).await?;

    let mut listeners = if fixed {
        bind(listen).await
    } else {
        bind_from(listen).await
    }
    .with_context(|| format!("binding {listen}"))?;
    let first = listeners.remove(0);
    let addr = first.local_addr()?;
    let mut proxy = Proxy::new(addr, connect, Some(client))?.with_nodes(session.context());
    proxy.dev = dev;
    let proxy = Arc::new(proxy);
    let link = proxy.link();
    println!(
        "the web UI as {name}, on http://localhost:{}/; Ctrl-C to stop",
        addr.port()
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

/// The UI's port when `--listen` doesn't name one.
const DEFAULT_PORT: u16 = 7480;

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
    /// `Host` values that name this listener; the first is the link's.
    hosts: [String; 3],
    cookie: String,
    code: Mutex<Option<String>>,
    token: Mutex<Option<String>>,
    connect: Connect,
    client: tokio::sync::Mutex<Option<Client>>,
    nodes: Option<String>,
    dev: Option<dev::Server>,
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
        Ok(Self {
            hosts: [
                format!("localhost:{}", addr.port()),
                format!("127.0.0.1:{}", addr.port()),
                format!("[::1]:{}", addr.port()),
            ],
            cookie: format!("anastroctl_ui_{}", addr.port()),
            code: Mutex::new(Some(random()?)),
            token: Mutex::new(None),
            connect,
            client: tokio::sync::Mutex::new(client),
            nodes: None,
            dev: None,
        })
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

    /// The single-use sign-in link.
    pub fn link(&self) -> String {
        let code = self.code.lock().unwrap().clone().unwrap_or_default();
        format!("http://{}{SIGN_IN}?code={code}", self.hosts[0])
    }

    /// A new single-use sign-in link, in place of any unused one: for the
    /// desktop app to sign its window in again after it signs out.
    pub fn relink(&self) -> anyhow::Result<String> {
        *self.code.lock().unwrap() = Some(random()?);
        Ok(self.link())
    }

    /// Why a request isn't from this origin, if it isn't.
    fn foreign(&self, headers: &HeaderMap) -> Option<&'static str> {
        let get = |name| {
            headers
                .get(name)
                .and_then(|v: &HeaderValue| v.to_str().ok())
        };
        let Some(host) = get(header::HOST).filter(|h| self.hosts.iter().any(|ok| ok == h)) else {
            return Some("this proxy answers only to its own address");
        };
        if get(header::ORIGIN).is_some_and(|o| o != format!("http://{host}")) {
            return Some("cross-origin requests are refused");
        }
        if get(header::HeaderName::from_static("sec-fetch-site"))
            .is_some_and(|s| s != "same-origin" && s != "none")
        {
            return Some("requests from other sites are refused");
        }
        None
    }

    /// Whether another site sent the browser to one of the UI's pages, as
    /// GitHub does back to `/settings/github`. The cookie is SameSite=Strict,
    /// so such a load arrives without it, and is refused as cross-site anyway.
    fn sent_from_elsewhere<B>(&self, req: &Request<B>) -> bool {
        let get = |name: &'static str| req.headers().get(name).and_then(|v| v.to_str().ok());
        let path = req.uri().path();
        req.method() == Method::GET
            && get("host").is_some_and(|h| self.hosts.iter().any(|ok| ok == h))
            && get("sec-fetch-site").is_some_and(|s| s == "cross-site" || s == "same-site")
            && get("sec-fetch-mode") == Some("navigate")
            && get("sec-fetch-dest") == Some("document")
            && !path.starts_with("/v1/")
            && !path.starts_with("/.anastroctl/")
    }

    fn signed_in(&self, headers: &HeaderMap) -> bool {
        let Some(token) = self.token.lock().unwrap().clone() else {
            return false;
        };
        headers
            .get_all(header::COOKIE)
            .iter()
            .filter_map(|v| v.to_str().ok())
            .flat_map(|v| v.split(';'))
            .filter_map(|c| c.trim().split_once('='))
            .any(|(k, v)| k == self.cookie && same(v, &token))
    }

    fn sign_in(&self, query: Option<&str>) -> Response<Body> {
        let given = query
            .unwrap_or("")
            .split('&')
            .find_map(|kv| kv.strip_prefix("code="))
            .unwrap_or("");
        let mut code = self.code.lock().unwrap();
        if !code.as_deref().is_some_and(|c| same(c, given)) {
            return page(
                StatusCode::FORBIDDEN,
                "This sign-in link is wrong or was used already. Run anastroctl ui again for a new one.",
            );
        }
        *code = None;
        let token = match random() {
            Ok(t) => t,
            Err(e) => return page(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string()),
        };
        let cookie = format!("{}={token}; HttpOnly; SameSite=Strict; Path=/", self.cookie);
        *self.token.lock().unwrap() = Some(token);
        Response::builder()
            .status(StatusCode::SEE_OTHER)
            .header(header::LOCATION, "/")
            .header(header::SET_COOKIE, cookie)
            .header(header::CACHE_CONTROL, "no-store")
            .body(Either::Right(Either::Right(Empty::new())))
            .expect("valid response")
    }

    pub async fn handle(&self, req: Request<Incoming>) -> Response<Body> {
        if self.sent_from_elsewhere(&req) {
            return again_from_here(req.uri());
        }
        if let Some(why) = self.foreign(req.headers()) {
            return page(StatusCode::FORBIDDEN, why);
        }
        if req.uri().path() == SIGN_IN {
            return self.sign_in(req.uri().query());
        }
        if !self.signed_in(req.headers()) {
            return page(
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
                .header(
                    header::SET_COOKIE,
                    format!(
                        "{}=; HttpOnly; SameSite=Strict; Path=/; Max-Age=0",
                        self.cookie
                    ),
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
        let mut client = self.client.lock().await;
        if let Some(c) = &*client {
            return Ok(c.clone());
        }
        let c = (self.connect)().await?;
        *client = Some(c.clone());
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
        // The Host already checked: apid takes passkeys' relying party, and
        // where OIDC returns, from it (`localhost` on any port).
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
                *self.client.lock().await = None;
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
    use anastro_iroh_transport::{
        EndpointAddr, Handler, Options, Peer, SecretKey, bind, send_over, upgraded,
    };
    use axum::extract::ws::WebSocketUpgrade;
    use axum::routing::get;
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
        fn request(&self, path: &str, headers: &[(&str, &str)]) -> hyper::http::request::Builder {
            let mut req = Request::get(path);
            if !headers.iter().any(|(k, _)| *k == "host") {
                req = req.header("host", self.addr.to_string());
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

        /// Follow the printed link; the cookie it sets.
        async fn sign_in(&self) -> String {
            let link = self.proxy.link();
            let base = format!("http://localhost:{}", self.addr.port());
            let path = link.strip_prefix(&base).unwrap();
            let host = base.strip_prefix("http://").unwrap();
            let (status, headers, _) = self
                .get(path, &[("sec-fetch-site", "none"), ("host", host)])
                .await;
            assert_eq!(status, StatusCode::SEE_OTHER);
            assert_eq!(headers["location"], "/");
            let set = headers["set-cookie"].to_str().unwrap();
            assert!(
                set.contains("HttpOnly") && set.contains("SameSite=Strict"),
                "{set}"
            );
            set.split(';').next().unwrap().to_owned()
        }
    }

    #[tokio::test]
    async fn forwards_as_the_device_once_signed_in() {
        let s = stack().await;
        assert_eq!(
            s.get("/v1/auth/whoami", &[]).await.0,
            StatusCode::UNAUTHORIZED
        );
        let wrong = format!("{SIGN_IN}?code=nope");
        assert_eq!(s.get(&wrong, &[]).await.0, StatusCode::FORBIDDEN);

        let link = s.proxy.link();
        let cookie = s.sign_in().await;
        // The link works once.
        let path = link
            .strip_prefix(&format!("http://localhost:{}", s.addr.port()))
            .unwrap();
        assert_eq!(s.get(path, &[]).await.0, StatusCode::FORBIDDEN);

        let origin = format!("http://{}", s.addr);
        let mine = [
            ("cookie", cookie.as_str()),
            ("authorization", "Bearer someone-else"),
            ("origin", origin.as_str()),
            ("sec-fetch-site", "same-origin"),
        ];
        let (status, _, body) = s.get("/v1/auth/whoami", &mine).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let seen: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!(seen["peer"], s.device);
        assert_eq!(seen["host"], s.addr.to_string());
        // Nothing of the browser's goes on: the device is the credential.
        assert_eq!(seen["cookie"], false);
        assert_eq!(seen["authorization"], false);
        assert_eq!(seen["origin"], false);

        // localhost and both loopback addresses name this listener.
        for host in ["localhost", "[::1]"] {
            let host = format!("{host}:{}", s.addr.port());
            let (status, ..) = s
                .get("/v1/auth/whoami", &[("cookie", &cookie), ("host", &host)])
                .await;
            assert_eq!(status, StatusCode::OK, "{host}");
        }

        // The node's cookies stay out of localhost.
        let (status, headers, _) = s.get("/cookie", &[("cookie", &cookie)]).await;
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
        let cookie = s.sign_in().await;
        let (status, _, body) = s.get("/.anastroctl/nodes", &[("cookie", &cookie)]).await;
        assert_eq!(status, StatusCode::OK);
        let nodes: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!(nodes[0]["name"], "cp1");
        assert_eq!(nodes[0]["relay"], "https://relay.example.com/");
        assert_eq!(nodes[0]["node_id"].as_str().unwrap().len(), 64);
    }

    #[tokio::test]
    async fn refuses_other_origins_even_with_the_cookie() {
        let s = stack().await;
        let cookie = s.sign_in().await;
        let refused: &[(&str, &str)] = &[
            // Another local app: cookies don't care about ports.
            ("origin", "http://localhost:3000"),
            ("origin", "null"),
            ("sec-fetch-site", "same-site"),
            ("sec-fetch-site", "cross-site"),
            // DNS rebinding: an attacker's name for 127.0.0.1.
            ("host", "evil.example"),
        ];
        for extra in refused {
            let (status, ..) = s
                .get("/v1/auth/whoami", &[("cookie", &cookie), *extra])
                .await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{extra:?}");
        }
        let (status, ..) = s.get("/v1/auth/whoami", &[("cookie", &cookie)]).await;
        assert_eq!(status, StatusCode::OK);
    }

    #[tokio::test]
    async fn another_site_sending_the_browser_back_loads_the_page_again_from_here() {
        let s = stack().await;
        let cookie = s.sign_in().await;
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
                &[navigate[0], navigate[1], navigate[2], ("cookie", &cookie)],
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
        let (status, ..) = s
            .get(
                "/settings/github",
                &[
                    navigate[0],
                    navigate[1],
                    navigate[2],
                    ("host", "evil.example"),
                ],
            )
            .await;
        assert_eq!(status, StatusCode::FORBIDDEN);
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
        let cookie = s.sign_in().await;
        let req = s
            .request("/v1/auth/sign-out", &[("cookie", &cookie)])
            .method(Method::POST);
        let resp = s.send(req).await;
        assert_eq!(resp.status(), StatusCode::NO_CONTENT);
        let clear = resp.headers()["set-cookie"].to_str().unwrap();
        assert!(clear.contains("Max-Age=0"), "{clear}");
        assert_eq!(
            s.get("/v1/auth/whoami", &[("cookie", &cookie)]).await.0,
            StatusCode::UNAUTHORIZED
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
        let cookie = s.sign_in().await;
        let (status, headers, body) = s
            .get(
                "/",
                &[("cookie", &cookie), ("authorization", "Bearer hidden")],
            )
            .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body, "local UI");
        assert!(!headers.contains_key(header::SET_COOKIE));
        let (status, _, body) = s.get("/v1/auth/whoami", &[("cookie", &cookie)]).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&body).unwrap()["peer"],
            s.device
        );
        assert_eq!(
            s.get(
                "/",
                &[("cookie", &cookie), ("origin", "http://localhost:3000")]
            )
            .await
            .0,
            StatusCode::FORBIDDEN
        );
        let origin = format!("http://{}", s.addr);
        let req = s.request(
            "/@vite/ws?token=hmr-token",
            &[
                ("cookie", &cookie),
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
        let (status, _, body) = s.get("/", &[("cookie", &cookie)]).await;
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
        let cookie = s.sign_in().await;
        let origin = format!("http://{}", s.addr);
        let req = s.request(
            "/ws",
            &[
                ("cookie", &cookie),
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
