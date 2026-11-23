//! The cluster the window shows: a context from the client file, reached over
//! iroh as this device through `anastroctl ui`'s proxy, on a loopback port the
//! app holds for its whole life. Each launch uses a fresh origin, and cluster
//! switches clear the WebView's origin state before it is reused.

use std::convert::Infallible;
use std::net::{Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use anastroctl_lib::remote::{self, Session};
use anastroctl_lib::ui::{self, Proxy};
use http_body_util::{Either, Full};
use hyper::body::{Bytes, Incoming};
use hyper::{Request, Response, StatusCode, header};
use hyper_util::rt::TokioIo;
use serde::Serialize;
use tauri::{AppHandle, Manager as _};
use tokio::net::TcpListener;

#[cfg(target_os = "ios")]
include!(concat!(env!("OUT_DIR"), "/phone_ui.rs"));

/// Ask the OS for a fresh origin on every launch. A fixed port would let a
/// service worker left by an older version control a newly authenticated UI.
const PORT: u16 = 0;

#[derive(Clone, Serialize)]
#[serde(tag = "state", rename_all = "lowercase")]
pub enum Status {
    Connecting,
    Ready { user: String },
    Failed { message: String },
}

pub struct Cluster {
    pub client_file: PathBuf,
    pub addr: SocketAddr,
    hostname: String,
    local_ui: Option<PathBuf>,
    dev_url: Option<String>,
    servers: tokio::sync::Mutex<Vec<tauri::async_runtime::JoinHandle<()>>>,
    #[cfg(mobile)]
    recovering: Mutex<crate::lifecycle::Recovery>,
    inner: Mutex<Inner>,
}

struct Inner {
    /// The context picked in the tray, if any; else the client file's `current`.
    context: Option<String>,
    status: Status,
    proxy: Option<Arc<Proxy>>,
    /// Bumped by each connect, so a slow one that lost the race is dropped.
    attempt: u64,
    /// A thread a link or notification asked for, until the web UI takes it.
    link: Option<String>,
    waiting: u32,
    /// The UI said it rendered, since the window last opened it.
    ui_ready: bool,
}

/// How long the window waits for the cluster's UI to say it rendered before
/// it shows why not on the start page, rather than staying blank.
const UI_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(20);

impl Cluster {
    /// Hold the port, serving whichever proxy is current.
    pub async fn bind(client_file: PathBuf, context: Option<String>) -> anyhow::Result<Arc<Self>> {
        let mut listeners = ui::bind_from(SocketAddr::from((Ipv4Addr::LOCALHOST, PORT))).await?;
        let addr = listeners[0].local_addr()?;
        let hostname = ui::proxy_hostname()?;
        let local_ui = std::env::var_os("ANASTRO_DESKTOP_UI").map(PathBuf::from);
        let cluster = Arc::new(Self {
            client_file,
            addr,
            hostname,
            local_ui,
            dev_url: std::env::var("ANASTRO_DESKTOP_DEV_URL").ok(),
            servers: tokio::sync::Mutex::new(Vec::new()),
            #[cfg(mobile)]
            recovering: Mutex::new(crate::lifecycle::Recovery::default()),
            inner: Mutex::new(Inner {
                context,
                status: Status::Connecting,
                proxy: None,
                attempt: 0,
                link: None,
                waiting: 0,
                ui_ready: false,
            }),
        });
        *cluster.servers.lock().await = listeners
            .drain(..)
            .map(|listener| tauri::async_runtime::spawn(serve(cluster.clone(), listener)))
            .collect();
        Ok(cluster)
    }

    /// iOS can invalidate listening sockets while the app is suspended.
    /// Release both loopback listeners before reclaiming the same origin.
    #[cfg(any(mobile, test))]
    async fn rebind(self: &Arc<Self>) -> anyhow::Result<()> {
        let mut servers = self.servers.lock().await;
        for task in servers.drain(..) {
            task.abort();
            let _ = task.await;
        }
        *servers = ui::bind(self.addr)
            .await?
            .into_iter()
            .map(|listener| tauri::async_runtime::spawn(serve(self.clone(), listener)))
            .collect();
        Ok(())
    }

    /// Restore suspended sockets and the cluster session while keeping a live
    /// page and its browser credential. Only process loss needs a new page.
    #[cfg(mobile)]
    pub async fn resume(self: Arc<Self>, app: AppHandle, kind: crate::lifecycle::RecoveryKind) {
        if !self.recovering.lock().unwrap().request(kind) {
            return;
        }
        struct Recovery<'a> {
            state: &'a Mutex<crate::lifecycle::Recovery>,
            finished: bool,
        }
        impl Recovery<'_> {
            fn finish(&mut self) -> bool {
                self.finished = true;
                self.state.lock().unwrap().finish()
            }
        }
        impl Drop for Recovery<'_> {
            fn drop(&mut self) {
                if !self.finished {
                    self.state.lock().unwrap().finish();
                }
            }
        }
        let mut recovery = Recovery {
            state: &self.recovering,
            finished: false,
        };
        let retained = self.proxy();
        if let Err(e) = self.rebind().await {
            self.show(Status::Failed {
                message: format!("restarting the app's local proxy: {e:#}"),
            });
            crate::show_start_page(&app);
            return;
        }
        // A connection that still answers stays: rebuilding it risks a
        // working session for one that may not reach the relays yet.
        let ready = match &retained {
            Some(proxy) if proxy.answers(std::time::Duration::from_secs(2)).await => true,
            _ => {
                self.clone()
                    .connect_retaining(app.clone(), retained.clone())
                    .await
            }
        };
        let reload_page = recovery.finish();
        if !ready || retained.is_none() {
            return;
        }
        if reload_page {
            if let Some(window) = app.get_webview_window("main")
                && let Ok(url) = window.url()
                && url.origin().ascii_serialization() == self.origin()
                && !url.path().starts_with("/.anastroctl/")
            {
                let mut path = url.path().to_owned();
                if let Some(query) = url.query() {
                    path.push('?');
                    path.push_str(query);
                }
                if let Some(fragment) = url.fragment() {
                    path.push('#');
                    path.push_str(fragment);
                }
                // A deep link already waiting takes priority.
                self.inner.lock().unwrap().link.get_or_insert(path);
            }
            crate::reload(&app);
        } else if let Some(window) = app.get_webview_window("main") {
            let _ = window.eval("window.dispatchEvent(new Event('anastro:reconnected'))");
        }
    }

    /// The web UI's origin.
    pub fn origin(&self) -> String {
        format!("http://{}:{}", self.hostname, self.addr.port())
    }

    pub fn status(&self) -> Status {
        self.inner.lock().unwrap().status.clone()
    }

    /// Show `status` on the start page, dropping any connection under way:
    /// while a phone swaps in its own key, or why that failed.
    pub fn show(&self, status: Status) {
        let mut inner = self.inner.lock().unwrap();
        inner.attempt += 1;
        inner.proxy = None;
        inner.status = status;
    }

    /// The context in use: the one picked, or the client file's `current`.
    pub fn context(&self) -> Option<String> {
        let picked = self.inner.lock().unwrap().context.clone();
        picked.or_else(|| remote::contexts(&self.client_file).ok()?.1)
    }

    /// The client file's contexts, for the tray.
    pub fn contexts(&self) -> Vec<String> {
        remote::contexts(&self.client_file)
            .map(|(names, _)| names)
            .unwrap_or_default()
    }

    pub fn set_context(&self, name: String) {
        self.inner.lock().unwrap().context = Some(name);
    }

    pub fn waiting(&self) -> u32 {
        self.inner.lock().unwrap().waiting
    }

    pub fn set_waiting(&self, n: u32) -> bool {
        let mut inner = self.inner.lock().unwrap();
        std::mem::replace(&mut inner.waiting, n) != n
    }

    pub fn put_link(&self, path: String) {
        self.inner.lock().unwrap().link = Some(path);
    }

    pub fn take_link(&self) -> Option<String> {
        self.inner.lock().unwrap().link.take()
    }

    fn proxy(&self) -> Option<Arc<Proxy>> {
        self.inner.lock().unwrap().proxy.clone()
    }

    /// A fresh sign-in link for the window, once connected.
    pub fn relink(&self) -> Option<String> {
        self.proxy()?.relink().ok()
    }

    /// Open the cluster's UI at `link` in the window, and watch that it
    /// renders: without word from the page in [`UI_TIMEOUT`], the start page
    /// says so.
    pub fn open_ui(self: &Arc<Self>, app: &AppHandle, link: &str) {
        let (Some(window), Ok(url)) = (app.get_webview_window("main"), link.parse()) else {
            return;
        };
        let attempt = {
            let mut inner = self.inner.lock().unwrap();
            inner.ui_ready = false;
            inner.attempt
        };
        let _ = window.navigate(url);
        let (this, app) = (self.clone(), app.clone());
        tauri::async_runtime::spawn(async move {
            tokio::time::sleep(UI_TIMEOUT).await;
            let stalled = {
                let inner = this.inner.lock().unwrap();
                inner.attempt == attempt
                    && !inner.ui_ready
                    && matches!(inner.status, Status::Ready { .. })
            };
            if stalled {
                this.ui_failed(
                    &app,
                    &format!("nothing rendered in {} seconds", UI_TIMEOUT.as_secs()),
                );
            }
        });
    }

    /// The UI rendered (src/ui_watch.js).
    pub fn ui_opened(&self) {
        self.inner.lock().unwrap().ui_ready = true;
    }

    /// The UI didn't render, and `why`: the start page says so, with Try
    /// again.
    pub fn ui_failed(&self, app: &AppHandle, why: &str) {
        if !matches!(self.status(), Status::Ready { .. }) {
            return;
        }
        self.show(Status::Failed {
            message: format!("The cluster's UI didn't open: {why}"),
        });
        crate::show_start_page(app);
        crate::tray::update(app);
    }

    /// Connect to the context in use, then sign the window in.
    pub async fn connect(self: Arc<Self>, app: AppHandle) {
        self.connect_retaining(app, None).await;
    }

    async fn connect_retaining(
        self: Arc<Self>,
        app: AppHandle,
        retained: Option<Arc<Proxy>>,
    ) -> bool {
        let attempt = {
            let mut inner = self.inner.lock().unwrap();
            inner.attempt += 1;
            inner.status = Status::Connecting;
            if retained.is_none() {
                inner.proxy = None;
                inner.waiting = 0;
            }
            inner.attempt
        };
        if retained.is_none() {
            crate::show_start_page(&app);
        }
        crate::tray::update(&app);
        let context = self.context();
        let result = retry_connection(4, std::time::Duration::from_millis(500), || async {
            let session = Arc::new(
                Session::open(&self.client_file, context.as_deref(), crate::identity()?).await?,
            );
            let connect = ui::connector(session.clone());
            let client = match connect().await {
                Ok(client) => client,
                Err(e) => {
                    // The nodes may have moved since this device paired: take
                    // the cluster's signed addresses for the next attempt.
                    let refreshed =
                        anastroctl_lib::wellknown::refresh(&self.client_file, session.context())
                            .await;
                    return Err(match refreshed {
                        Err(w) => {
                            e.context(format!("and the cluster's well-known document: {w:#}"))
                        }
                        Ok(_) => e,
                    });
                }
            };
            let user = ui::user(&client).await?;
            if retained.is_none() {
                report_device_info(session.clone());
                #[cfg(target_os = "ios")]
                crate::push::connected(session.clone());
            }
            if let Some(proxy) = &retained {
                proxy.reconnect(connect, client).await;
                return Ok((user, proxy.clone()));
            }
            let mut proxy =
                Proxy::new_at_hostname(self.addr, self.hostname.clone(), connect, Some(client))?
                    .with_nodes(session.context());
            if let Some(url) = &self.dev_url {
                proxy = proxy.with_dev_url(url)?;
            }
            let proxy = Arc::new(proxy);
            anyhow::Ok((user, proxy))
        })
        .await;
        let (link, ready) = {
            let mut inner = self.inner.lock().unwrap();
            if inner.attempt != attempt {
                return false;
            }
            match result {
                Ok((user, proxy)) => {
                    let link = retained.is_none().then(|| proxy.link());
                    inner.status = Status::Ready { user };
                    inner.proxy = Some(proxy);
                    (link, true)
                }
                Err(e) => {
                    inner.status = Status::Failed {
                        message: format!("{e:#}"),
                    };
                    inner.proxy = None;
                    (None, false)
                }
            }
        };
        if let Some(link) = link {
            self.open_ui(&app, &link);
        }
        if !ready {
            crate::show_start_page(&app);
        }
        crate::tray::update(&app);
        ready
    }
}

/// Tell the cluster what this device is now (its OS after an update, say), so
/// its device list names it. Best effort: an older cluster has no such call.
fn report_device_info(session: Arc<Session>) {
    tauri::async_runtime::spawn(async move {
        let Ok(info) = serde_json::to_value(crate::device_info()) else {
            return;
        };
        let sent: anyhow::Result<serde_json::Value> = session
            .call(None, anastro_iroh_transport::Method::PUT, "/v1/auth/devices/info", Some(&info))
            .await;
        if let Err(e) = sent {
            eprintln!("reporting device info: {e:#}");
        }
    });
}

/// A phone's VPN and QUIC paths can still be waking up on the first request,
/// on a launch as much as on a return to the app. Recreate the session after a
/// dropped handshake instead of requiring the user to tap Try again.
async fn retry_connection<T, F, Fut>(
    attempts: usize,
    delay: std::time::Duration,
    mut connect: F,
) -> anyhow::Result<T>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = anyhow::Result<T>>,
{
    for attempt in 0..attempts {
        let result = tokio::time::timeout(std::time::Duration::from_secs(10), connect())
            .await
            .unwrap_or_else(|_| Err(anyhow::anyhow!("timed out reconnecting to the cluster")));
        if result.is_ok() || attempt + 1 == attempts {
            return result;
        }
        tokio::time::sleep(delay * (1 << attempt)).await;
    }
    unreachable!("a connection needs at least one attempt")
}

async fn serve(cluster: Arc<Cluster>, listener: TcpListener) {
    loop {
        let (stream, _) = match listener.accept().await {
            Ok(accepted) => accepted,
            Err(e) => {
                eprintln!("accepting a connection to the app's local proxy: {e}");
                // A defunct mobile socket must not spin until foreground
                // recovery replaces it.
                tokio::time::sleep(std::time::Duration::from_millis(250)).await;
                continue;
            }
        };
        let cluster = cluster.clone();
        tauri::async_runtime::spawn(async move {
            let service = hyper::service::service_fn(move |req: Request<Incoming>| {
                let proxy = cluster.proxy();
                let local = if cluster.dev_url.is_none() {
                    cluster
                        .local_ui
                        .as_deref()
                        .and_then(|dir| local_ui(dir, req.uri().path()))
                } else {
                    None
                };
                #[cfg(target_os = "ios")]
                let local = local.or_else(|| {
                    cluster
                        .dev_url
                        .is_none()
                        .then(|| phone_ui(req.uri().path()))
                        .flatten()
                });
                async move {
                    Ok::<_, Infallible>(match (local, proxy) {
                        (Some(page), Some(p)) => p.handle_static(&req, page),
                        (None, Some(p)) => p.handle(req).await,
                        (_, None) => {
                            ui::page(StatusCode::SERVICE_UNAVAILABLE, "Not connected yet.")
                        }
                    })
                }
            });
            let _ = hyper::server::conn::http1::Builder::new()
                .serve_connection(TokioIo::new(stream), service)
                .with_upgrades()
                .await;
        });
    }
}

/// With `ANASTRO_DESKTOP_UI` naming a built UI (`web/dist`), its pages come
/// from there and only the API from the cluster: for working on the UI
/// against a cluster that serves another build.
fn local_ui(dir: &Path, path: &str) -> Option<Response<ui::Body>> {
    let rel = ui_path(path)?;
    // A route of the app, not a file: its index, as apid serves it.
    let requested = dir.join(rel);
    let file = if !rel.is_empty() && requested.is_file() {
        requested
    } else if rel.starts_with("assets/") || Path::new(rel).extension().is_some() {
        return Some(ui::page(StatusCode::NOT_FOUND, "UI asset not found."));
    } else {
        dir.join("index.html")
    };
    let bytes = std::fs::read(&file).ok()?;
    Some(ui_response(path, &file, Bytes::from(bytes)))
}

fn ui_path(path: &str) -> Option<&str> {
    let api = ["/v1/", "/api/", "/healthz", "/.anastroctl/"];
    if api.iter().any(|p| path.starts_with(p)) {
        return None;
    }
    let rel = path.trim_start_matches('/');
    if rel
        .split('/')
        .any(|seg| seg == ".." || seg.starts_with('.'))
    {
        return None;
    }
    Some(rel)
}

#[cfg(target_os = "ios")]
fn phone_ui(path: &str) -> Option<Response<ui::Body>> {
    bundled_ui_response(path, bundled_ui)
}

#[cfg(any(target_os = "ios", test))]
fn bundled_ui_response(
    path: &str,
    bundled: impl Fn(&str) -> Option<&'static [u8]>,
) -> Option<Response<ui::Body>> {
    let rel = ui_path(path)?;
    let (name, bytes) = if let Some(bytes) = bundled(rel) {
        (rel, bytes)
    } else if rel.starts_with("assets/") || Path::new(rel).extension().is_some() {
        return Some(ui::page(StatusCode::NOT_FOUND, "UI asset not found."));
    } else {
        ("index.html", bundled("index.html")?)
    };
    Some(ui_response(path, Path::new(name), Bytes::from_static(bytes)))
}

fn ui_response(path: &str, file: &Path, bytes: Bytes) -> Response<ui::Body> {
    let kind = match file.extension().and_then(|e| e.to_str()) {
        Some("html") => "text/html; charset=utf-8",
        Some("js" | "mjs") => "text/javascript; charset=utf-8",
        Some("css") => "text/css; charset=utf-8",
        Some("json" | "map") => "application/json",
        Some("svg") => "image/svg+xml",
        Some("png") => "image/png",
        Some("woff2") => "font/woff2",
        Some("wasm") => "application/wasm",
        Some("txt") => "text/plain; charset=utf-8",
        _ => "application/octet-stream",
    };
    ui::harden_path(
        path,
        Response::builder()
            .header(header::CONTENT_TYPE, kind)
            .header(header::CACHE_CONTROL, "no-store")
            .body(Either::Right(Either::Left(Full::new(bytes))))
            .expect("static UI response headers"),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use http_body_util::BodyExt as _;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    fn assert_hardened<B>(response: &Response<B>) {
        assert_eq!(
            response.headers()[header::CONTENT_SECURITY_POLICY],
            "worker-src blob:"
        );
        assert_eq!(
            response.headers()["service-worker-allowed"],
            "/.anastroctl/no-service-workers/"
        );
        assert_eq!(
            response.headers()[header::X_CONTENT_TYPE_OPTIONS],
            "nosniff"
        );
    }

    #[tokio::test]
    async fn wakeup_retries_a_dropped_connection_and_stops_after_success() {
        let mut calls = 0;
        let result = retry_connection(4, std::time::Duration::from_millis(1), || {
            calls += 1;
            let call = calls;
            async move {
                if call < 3 {
                    anyhow::bail!("connection closed before message completed")
                }
                Ok("signed in")
            }
        })
        .await
        .unwrap();
        assert_eq!(result, "signed in");
        assert_eq!(calls, 3);
    }

    #[tokio::test]
    async fn an_unreachable_cluster_exhausts_the_bounded_wakeup_retries() {
        let mut calls = 0;
        let result: anyhow::Result<()> =
            retry_connection(4, std::time::Duration::from_millis(1), || {
                calls += 1;
                async { anyhow::bail!("unreachable") }
            })
            .await;
        assert!(result.is_err());
        assert_eq!(calls, 4);
    }

    #[test]
    fn bundled_ui_leaves_api_and_authentication_to_the_proxy() {
        for path in [
            "/v1/auth/whoami",
            "/api/socket",
            "/healthz",
            "/.anastroctl/sign-in",
            "/assets/../config.toml",
            "/.hidden",
        ] {
            assert_eq!(ui_path(path), None, "{path}");
        }
        assert_eq!(
            ui_path("/projects/p1/threads/t1"),
            Some("projects/p1/threads/t1")
        );
        assert_eq!(ui_path("/assets/app.js"), Some("assets/app.js"));
    }

    #[tokio::test]
    async fn desktop_and_ios_static_responses_cover_assets_and_errors() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("assets")).unwrap();
        std::fs::write(dir.path().join("index.html"), b"desktop root").unwrap();
        std::fs::write(dir.path().join("assets/app.js"), b"desktop asset").unwrap();

        for (path, status, content_type, expected_body) in [
            (
                "/",
                StatusCode::OK,
                "text/html; charset=utf-8",
                "desktop root",
            ),
            (
                "/assets/app.js",
                StatusCode::OK,
                "text/javascript; charset=utf-8",
                "desktop asset",
            ),
            (
                "/service-worker.js",
                StatusCode::NOT_FOUND,
                "text/html; charset=utf-8",
                "UI asset not found.",
            ),
        ] {
            let response = local_ui(dir.path(), path).unwrap();
            assert_eq!(response.status(), status, "{path}");
            assert_eq!(
                response.headers()[header::CONTENT_TYPE],
                content_type,
                "{path}"
            );
            assert_hardened(&response);
            let bytes = response.into_body().collect().await.unwrap().to_bytes();
            assert!(
                String::from_utf8_lossy(&bytes).contains(expected_body),
                "{path}"
            );
        }

        fn bundle(path: &str) -> Option<&'static [u8]> {
            match path {
                "index.html" => Some(b"ios root"),
                "assets/app.js" => Some(b"ios asset"),
                _ => None,
            }
        }
        for (path, status, content_type, expected_body) in [
            ("/", StatusCode::OK, "text/html; charset=utf-8", "ios root"),
            (
                "/assets/app.js",
                StatusCode::OK,
                "text/javascript; charset=utf-8",
                "ios asset",
            ),
            (
                "/service-worker.js",
                StatusCode::NOT_FOUND,
                "text/html; charset=utf-8",
                "UI asset not found.",
            ),
        ] {
            let response = bundled_ui_response(path, bundle).unwrap();
            assert_eq!(response.status(), status, "{path}");
            assert_eq!(
                response.headers()[header::CONTENT_TYPE],
                content_type,
                "{path}"
            );
            assert_hardened(&response);
            let bytes = response.into_body().collect().await.unwrap().to_bytes();
            assert!(
                String::from_utf8_lossy(&bytes).contains(expected_body),
                "{path}"
            );
        }
    }

    #[test]
    fn every_bundled_asset_type_has_an_explicit_content_type() {
        for (name, expected) in [
            ("index.html", "text/html; charset=utf-8"),
            ("app.js", "text/javascript; charset=utf-8"),
            ("worker.mjs", "text/javascript; charset=utf-8"),
            ("app.css", "text/css; charset=utf-8"),
            ("data.json", "application/json"),
            ("app.js.map", "application/json"),
            ("logo.svg", "image/svg+xml"),
            ("logo.png", "image/png"),
            ("symbols.woff2", "font/woff2"),
            ("terminal.wasm", "application/wasm"),
            ("licenses.txt", "text/plain; charset=utf-8"),
        ] {
            let response = ui_response(&format!("/{name}"), Path::new(name), Bytes::new());
            assert_eq!(response.headers()[header::CONTENT_TYPE], expected, "{name}");
            assert_hardened(&response);
        }
    }

    #[test]
    fn tauri_start_page_has_a_worker_blocking_policy() {
        let config: serde_json::Value =
            serde_json::from_str(include_str!("../tauri.conf.json")).unwrap();
        let security = &config["app"]["security"];
        let csp = security["csp"].as_str().unwrap();
        assert!(csp.contains("worker-src 'none'"), "{csp}");
        assert_eq!(
            security["headers"]["Service-Worker-Allowed"],
            "/.anastroctl/no-service-workers/"
        );
        assert_eq!(security["headers"]["X-Content-Type-Options"], "nosniff");
    }

    async fn serves_startup_response(addr: SocketAddr, host: &str) {
        let mut stream = tokio::net::TcpStream::connect(addr).await.unwrap();
        let request = format!("GET / HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n\r\n");
        stream.write_all(request.as_bytes()).await.unwrap();
        let mut response = String::new();
        tokio::time::timeout(
            std::time::Duration::from_secs(2),
            stream.read_to_string(&mut response),
        )
        .await
        .unwrap()
        .unwrap();
        assert!(response.starts_with("HTTP/1.1 503"), "{response}");
        assert!(response.contains("Not connected yet."));
        let response = response.to_ascii_lowercase();
        assert!(
            response.contains("content-security-policy: worker-src blob:"),
            "{response}"
        );
        assert!(
            response.contains("service-worker-allowed: /.anastroctl/no-service-workers/"),
            "{response}"
        );
        assert!(
            response.contains("x-content-type-options: nosniff"),
            "{response}"
        );
    }

    #[tokio::test]
    async fn restores_the_launchs_random_loopback_origin() {
        let cluster = Cluster::bind(PathBuf::from("unused.toml"), None)
            .await
            .unwrap();
        let origin = cluster.origin();
        let host = format!("{}:{}", cluster.hostname, cluster.addr.port());
        let addr = cluster.addr;
        let other = Cluster::bind(PathBuf::from("unused.toml"), None)
            .await
            .unwrap();
        assert_ne!(cluster.origin(), other.origin());
        serves_startup_response(addr, &host).await;
        cluster.rebind().await.unwrap();
        assert_eq!(cluster.origin(), origin);
        serves_startup_response(addr, &host).await;
        let ipv6 = SocketAddr::new(std::net::Ipv6Addr::LOCALHOST.into(), addr.port());
        serves_startup_response(ipv6, &host).await;
        for task in cluster.servers.lock().await.drain(..) {
            task.abort();
            let _ = task.await;
        }
        for task in other.servers.lock().await.drain(..) {
            task.abort();
            let _ = task.await;
        }
    }
}
