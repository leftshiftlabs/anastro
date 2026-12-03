//! Anastro's desktop app: the cluster's web UI in a window, signed in as this
//! device over iroh (as `anastroctl ui` does, in-process), with native
//! notifications, a tray icon counting the threads that wait on you, and
//! `anastro://` links. On iOS, the same app on a phone: the client file and
//! device key in its own data directory, and no tray.

mod cluster;

pub fn cluster(app: &AppHandle) -> Arc<Cluster> {
    app.state::<Arc<Cluster>>().inner().clone()
}
mod enroll;
mod github_app;
#[cfg(target_os = "ios")]
mod keychain;
#[cfg(target_os = "ios")]
mod launch_url;
#[cfg(any(mobile, test))]
mod lifecycle;
#[cfg(desktop)]
pub mod mcp;
#[cfg(desktop)]
mod notify;

#[cfg(mobile)]
mod notify {
    pub fn show(_: tauri::AppHandle, _: String, _: String, _: Option<String>) {}
}

#[tauri::command]
fn notify(app: AppHandle, title: String, body: String, path: Option<String>) {
    notify::show(app, title, body, path);
}
#[cfg(any(target_os = "ios", target_os = "macos"))]
mod web_auth;
#[cfg(target_os = "ios")]
mod push;
#[cfg(target_os = "ios")]
mod safe_area;
#[cfg(desktop)]
mod tray;
#[cfg(mobile)]
mod tray {
    pub fn update(_: &tauri::AppHandle) {}
}

use std::path::PathBuf;
use std::sync::Arc;

use anastroctl_lib::remote;
use tauri::ipc::CapabilityBuilder;
use tauri::webview::{NewWindowResponse, PageLoadEvent};
use tauri::{
    AppHandle, Manager as _, RunEvent, Url, WebviewUrl, WebviewWindowBuilder, WindowEvent,
};
use tauri_plugin_deep_link::DeepLinkExt as _;
use tauri_plugin_opener::OpenerExt as _;

use cluster::{Cluster, Status};

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    // reqwest (iroh's relays, the HTTPS API) is built without a default provider.
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
    let builder = tauri::Builder::default();
    // First, so a second launch (or a link opened while running) goes to this one.
    #[cfg(desktop)]
    let builder = builder.plugin(tauri_plugin_single_instance::init(|app, _argv, _cwd| {
        show_window(app);
    }));
    // Scan code, on the start page (§15.7).
    #[cfg(target_os = "ios")]
    let builder = builder.plugin(tauri_plugin_barcode_scanner::init());
    #[cfg(target_os = "ios")]
    let builder = builder.on_web_content_process_terminate(|webview| {
        let app = webview.app_handle();
        tauri::async_runtime::spawn(
            cluster(app).resume(app.clone(), lifecycle::RecoveryKind::WebContentTerminated),
        );
    });
    let app = builder
        .plugin(tauri_plugin_deep_link::init())
        .plugin(tauri_plugin_opener::init())
        .invoke_handler(tauri::generate_handler![
            status,
            retry,
            take_link,
            remember_path,
            notify,
            set_waiting,
            set_background,
            sign_in,
            cancel_sign_in,
            github_app::create_github_app,
            open_external,
            open_auth,
            push_status,
            push_enable,
            push_open_settings
        ])
        .setup(|app| {
            setup(app.handle())?;
            Ok(())
        })
        .build(tauri::generate_context!())
        .expect("building the app");
    // Once built, since tao registers its scene delegate with the event loop.
    #[cfg(target_os = "ios")]
    launch_url::install();
    #[cfg(target_os = "ios")]
    push::install(app.handle());
    #[cfg(mobile)]
    let mut lifecycle = lifecycle::Lifecycle::default();
    app.run(move |app, event| match event {
        // Clicking the Dock icon with the window closed.
        #[cfg(target_os = "macos")]
        RunEvent::Reopen { .. } => show_window(app),
        #[cfg(mobile)]
        RunEvent::WindowEvent {
            label,
            event: WindowEvent::Suspended,
            ..
        } if label == "main" => {
            lifecycle.suspend();
        }
        #[cfg(mobile)]
        RunEvent::WindowEvent {
            label,
            event: WindowEvent::Resumed,
            ..
        } if label == "main" => {
            if lifecycle.activate() {
                tauri::async_runtime::spawn(
                    cluster(app).resume(app.clone(), lifecycle::RecoveryKind::Foreground),
                );
            }
        }
        RunEvent::WindowEvent {
            label,
            event: WindowEvent::CloseRequested { api, .. },
            ..
        } if label == "main" => {
            // Closing hides: threads keep notifying, and the tray brings it back.
            api.prevent_close();
            if let Some(window) = app.get_webview_window("main") {
                let _ = window.hide();
            }
        }
        _ => {}
    });
}

fn setup(app: &AppHandle) -> anyhow::Result<()> {
    #[cfg(target_os = "macos")]
    let _ = notify_rust::set_application(&app.config().identifier);
    #[cfg(target_os = "ios")]
    start_log(app);

    let client_file = client_file(app)?;
    let saved_context = context_file(app)?;
    let context = std::env::var("ANASTRO_CONTEXT").ok().or_else(|| {
        // Dev recipes use the client file's current context unless named.
        if std::env::var_os("ANASTRO_DESKTOP_DEV_URL").is_some() {
            return None;
        }
        load_saved_context(&client_file, &saved_context)
    });
    let cluster = tauri::async_runtime::block_on(Cluster::bind(client_file, context))?;
    // The cluster's UI, from its origin: notifications, the count, links,
    // sign-ins, the background behind the phone's safe area, and the
    // phone's push settings.
    app.add_capability(
        CapabilityBuilder::new("cluster-ui")
            .remote(format!("{}/*", cluster.origin()))
            .window("main")
            .permission("allow-take-link")
            .permission("allow-remember-path")
            .permission("allow-notify")
            .permission("allow-set-waiting")
            .permission("allow-set-background")
            .permission("allow-create-github-app")
            .permission("allow-open-external")
            .permission("allow-open-auth")
            .permission("allow-push-status")
            .permission("allow-push-enable")
            .permission("allow-push-open-settings"),
    )?;
    // The start page's camera, to scan a sign-in code.
    #[cfg(target_os = "ios")]
    app.add_capability(
        CapabilityBuilder::new("scanner")
            .window("main")
            .permission("barcode-scanner:allow-check-permissions")
            .permission("barcode-scanner:allow-request-permissions")
            .permission("barcode-scanner:allow-open-app-settings")
            .permission("barcode-scanner:allow-scan")
            .permission("barcode-scanner:allow-cancel"),
    )?;
    app.manage(cluster.clone());
    app.manage(SignIn::default());

    // Back where the UI was last time; a link opened with the app wins.
    if let Some(path) = last_path(app, cluster.context().as_deref()) {
        cluster.put_link(path);
    }
    window(app, &cluster)?;
    #[cfg(desktop)]
    tray::create(app)?;

    // macOS takes the scheme from Info.plist; elsewhere the app registers it.
    #[cfg(any(target_os = "linux", windows))]
    let _ = app.deep_link().register_all();
    let handle = app.clone();
    app.deep_link().on_open_url(move |event| {
        for url in event.urls() {
            open_link(&handle, &url);
        }
    });
    if let Ok(Some(urls)) = app.deep_link().get_current() {
        for url in urls {
            open_link(app, &url);
        }
    }

    tauri::async_runtime::spawn(cluster.connect(app.clone()));
    Ok(())
}

/// iroh's account of the cluster connection, in Library/Caches/anastro.log:
/// what a phone that can't connect was doing. Each launch starts it afresh,
/// and it stops growing at 20 MB.
#[cfg(target_os = "ios")]
fn start_log(app: &AppHandle) {
    use tracing_subscriber::prelude::*;
    use tracing_subscriber::{filter::LevelFilter, filter::Targets, fmt};

    struct Capped(std::fs::File, usize);
    impl std::io::Write for Capped {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            if self.1 < 20 << 20 {
                self.1 += buf.len();
                self.0.write_all(buf)?;
            }
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            self.0.flush()
        }
    }

    let Ok(dir) = app.path().app_cache_dir() else {
        return;
    };
    let _ = std::fs::create_dir_all(&dir);
    let Ok(file) = std::fs::File::create(dir.join("anastro.log")) else {
        return;
    };
    let targets = Targets::new()
        .with_default(LevelFilter::WARN)
        .with_target("iroh", LevelFilter::DEBUG)
        .with_target("iroh_relay", LevelFilter::DEBUG);
    let _ = tracing_subscriber::registry()
        .with(
            fmt::layer()
                .with_ansi(false)
                .with_writer(std::sync::Mutex::new(Capped(file, 0)))
                .with_filter(targets),
        )
        .try_init();
}

/// Who the app connects as: on a phone, the key it keeps in the Keychain;
/// on a desktop, anastroctl's device key beside the client file.
pub fn identity() -> anyhow::Result<remote::As> {
    #[cfg(target_os = "ios")]
    return Ok(remote::As::Key(Box::new(
        keychain::load(keychain::DEVICE)?
            .ok_or_else(|| anyhow::anyhow!("this phone isn't signed in to a cluster yet"))?,
    )));
    #[cfg(not(target_os = "ios"))]
    Ok(remote::As::Device)
}

/// What this device tells the cluster about itself: kind, hostname, OS, model.
pub fn device_info() -> anastro_api_types::DeviceInfo {
    #[allow(unused_mut)]
    let mut info = anastroctl_lib::device::info(concat!("Anastro app ", env!("CARGO_PKG_VERSION")));
    #[cfg(target_os = "ios")]
    if info.os_version.is_none() {
        info.os_version = ios_version();
    }
    info
}

/// iOS's version (`26.1`): `uname` gives only Darwin's.
#[cfg(target_os = "ios")]
fn ios_version() -> Option<String> {
    let mut buf = [0u8; 64];
    let mut len = buf.len();
    // SAFETY: the name is NUL-terminated, and `buf`/`len` describe a writable
    // buffer that sysctlbyname fills with at most `len` bytes.
    let rc = unsafe {
        libc::sysctlbyname(
            c"kern.osproductversion".as_ptr(),
            buf.as_mut_ptr().cast(),
            &mut len,
            std::ptr::null_mut(),
            0,
        )
    };
    if rc != 0 {
        return None;
    }
    let version = std::ffi::CStr::from_bytes_until_nul(&buf[..len.min(buf.len())]).ok()?;
    let version = version.to_str().ok()?.trim();
    (!version.is_empty()).then(|| version.to_owned())
}

/// The client file: `ANASTROCONFIG` or anastroctl's on a desktop; the app's own
/// on a phone.
fn client_file(app: &AppHandle) -> anyhow::Result<PathBuf> {
    if cfg!(mobile) {
        return Ok(app.path().app_data_dir()?.join("config.toml"));
    }
    Ok(std::env::var_os("ANASTROCONFIG")
        .map(PathBuf::from)
        .unwrap_or_else(remote::default_path))
}

fn window(app: &AppHandle, cluster: &Arc<Cluster>) -> tauri::Result<()> {
    let origin = cluster.origin();
    let nav = app.clone();
    let popup = app.clone();
    let loaded = app.clone();
    let builder = WebviewWindowBuilder::new(app, "main", WebviewUrl::App("index.html".into()));
    #[cfg(desktop)]
    let builder = builder
        .title(app.config().product_name.as_deref().unwrap_or("Anastro"))
        .inner_size(1440.0, 900.0)
        .min_inner_size(800.0, 560.0);
    #[cfg(target_os = "ios")]
    let builder = builder.initialization_script(include_str!("safe_area.js"));
    let window = builder
        // Hidden or in the background, the UI still watches threads to notify.
        .background_throttling(tauri::utils::config::BackgroundThrottlingPolicy::Disabled)
        // The app's pages and the cluster's; any other link opens in the browser.
        // The cluster's UI says when it has rendered, or why it hasn't.
        .initialization_script(include_str!("ui_watch.js"))
        .on_navigation(move |url| {
            if url.scheme() == "anastro-app" {
                ui_report(&nav, url);
                return false;
            }
            if is_internal_navigation(url, &origin) {
                return true;
            }
            open_outside(&nav, url);
            false
        })
        .on_new_window(move |url, _| {
            open_outside(&popup, &url);
            NewWindowResponse::Deny
        })
        .on_page_load(move |_, payload| {
            if payload.event() == PageLoadEvent::Finished {
                tray::update(&loaded);
            }
        })
        .build()?;
    #[cfg(target_os = "ios")]
    safe_area::install(&window)?;
    #[cfg(not(target_os = "ios"))]
    let _ = window;
    Ok(())
}

fn is_app(url: &Url) -> bool {
    url.scheme() == "tauri" || url.host_str() == Some("tauri.localhost") || url.scheme() == "about"
}

fn is_internal_navigation(url: &Url, origin: &str) -> bool {
    is_app(url) || url.origin().ascii_serialization() == origin
}

/// Open a link from the UI in the system browser. A link with
/// `target="_blank"` doesn't reliably reach `on_new_window`, and on iOS wry
/// drops new-window requests altogether, so the UI sends its links here.
#[tauri::command]
fn open_external(app: AppHandle, url: String) -> Result<(), String> {
    let url = Url::parse(&url).map_err(|e| e.to_string())?;
    if !matches!(url.scheme(), "http" | "https" | "mailto") {
        return Err("only web and mail links open in the browser".into());
    }
    open_outside(&app, &url);
    Ok(())
}

/// This phone's notifications (§15.7): whether iOS lets the app show them
/// and whether the cluster has its token, for Settings → Notifications.
#[cfg(target_os = "ios")]
#[tauri::command]
async fn push_status() -> push::Status {
    push::status().await
}

/// Ask to notify, register, and send the token.
#[cfg(target_os = "ios")]
#[tauri::command]
async fn push_enable() -> push::Status {
    push::enable().await
}

/// Open the app's page in iOS Settings, for notifications refused once.
#[cfg(target_os = "ios")]
#[tauri::command]
fn push_open_settings() {
    push::open_settings();
}

#[cfg(not(target_os = "ios"))]
const PHONE_ONLY: &str = "notifications from the cluster are for the iPhone app";

#[cfg(not(target_os = "ios"))]
#[tauri::command]
fn push_status() -> Result<(), String> {
    Err(PHONE_ONLY.into())
}

#[cfg(not(target_os = "ios"))]
#[tauri::command]
fn push_enable() -> Result<(), String> {
    Err(PHONE_ONLY.into())
}

#[cfg(not(target_os = "ios"))]
#[tauri::command]
fn push_open_settings() -> Result<(), String> {
    Err(PHONE_ONLY.into())
}

/// Start a provider's sign-in that ends at an `anastro://` link (§11.5): on
/// macOS and iOS in an authentication session, which hands that link only
/// to this app; elsewhere in the system browser, whose deep link carries
/// nothing but the flow's state.
#[tauri::command]
fn open_auth(app: AppHandle, url: String) -> Result<(), String> {
    let url = Url::parse(&url).map_err(|e| e.to_string())?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err("a sign-in opens a web page".into());
    }
    #[cfg(any(target_os = "ios", target_os = "macos"))]
    web_auth::start(&app, url);
    #[cfg(not(any(target_os = "ios", target_os = "macos")))]
    open_outside(&app, &url);
    Ok(())
}

pub(crate) fn open_outside(app: &AppHandle, url: &Url) {
    if matches!(url.scheme(), "http" | "https" | "mailto") {
        let _ = app.opener().open_url(url.as_str(), None::<&str>);
    }
}

fn context_file(app: &AppHandle) -> anyhow::Result<PathBuf> {
    Ok(app.path().app_config_dir()?.join("context"))
}

/// A removed context must not hide the shared client file's current cluster.
fn load_saved_context(client_file: &std::path::Path, saved: &std::path::Path) -> Option<String> {
    let name = std::fs::read_to_string(saved).ok()?.trim().to_owned();
    let (contexts, _) = remote::contexts(client_file).ok()?;
    contexts.contains(&name).then_some(name)
}

pub fn show_window(app: &AppHandle) {
    if let Some(window) = app.get_webview_window("main") {
        #[cfg(desktop)]
        let _ = window.unminimize();
        let _ = window.show();
        let _ = window.set_focus();
    }
}

/// While connecting, or when that failed: the app's own page saying so.
pub fn show_start_page(app: &AppHandle) {
    let Some(window) = app.get_webview_window("main") else {
        return;
    };
    if window.url().is_ok_and(|u| is_app(&u)) {
        return;
    }
    if let Ok(url) = app_url(app, "index.html") {
        let _ = window.navigate(url);
    }
}

fn app_url(app: &AppHandle, path: &str) -> anyhow::Result<Url> {
    let base = if cfg!(windows) {
        "http://tauri.localhost/"
    } else {
        "tauri://localhost/"
    };
    // `tauri dev` serves the pages from its dev server instead.
    let base = app
        .config()
        .build
        .dev_url
        .as_ref()
        .filter(|_| cfg!(debug_assertions))
        .map_or_else(|| base.to_owned(), |u| u.to_string());
    Ok(Url::parse(&base)?.join(path)?)
}

/// What src/ui_watch.js says: `anastro-app://ready`, or
/// `anastro-app://failed?<why>`.
fn ui_report(app: &AppHandle, url: &Url) {
    let cluster = cluster(app);
    match url.host_str() {
        Some("ready") => cluster.ui_opened(),
        Some("failed") => {
            let why = url
                .query()
                .map(|q| percent_decode(q))
                .unwrap_or_else(|| "the page reported an error".into());
            let app = app.clone();
            // Not from inside WebKit's navigation callback.
            tauri::async_runtime::spawn(async move { cluster.ui_failed(&app, &why) });
        }
        _ => {}
    }
}

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        match (
            b[i],
            s.get(i + 1..i + 3)
                .and_then(|h| u8::from_str_radix(h, 16).ok()),
        ) {
            (b'%', Some(v)) => {
                out.push(v);
                i += 3;
            }
            (c, _) => {
                out.push(c);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Sign the window in again (after it signed out), or retry connecting.
pub fn reload(app: &AppHandle) {
    let cluster = cluster(app);
    if let (Status::Ready { .. }, Some(link)) = (cluster.status(), cluster.relink()) {
        cluster.open_ui(app, &link);
        return;
    }
    tauri::async_runtime::spawn(cluster.connect(app.clone()));
}

pub fn use_context(app: &AppHandle, name: String) {
    if let Ok(file) = context_file(app) {
        let _ = std::fs::create_dir_all(file.parent().unwrap_or(&file));
        let _ = std::fs::write(file, &name);
    }
    let cluster = cluster(app);
    cluster.set_context(name);
    // Leave the remote origin before deleting its service workers, caches,
    // IndexedDB, cookies and local/session storage. This also removes state
    // left by versions that did not enforce the proxy's no-worker policy.
    show_start_page(app);
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.clear_all_browsing_data();
    }
    tauri::async_runtime::spawn(cluster.connect(app.clone()));
}

/// `anastro://projects/<p>/threads/<t>` → `/projects/<p>/threads/<t>`.
fn link_path(url: &Url) -> Option<String> {
    if url.scheme() != "anastro" {
        return None;
    }
    let path = format!("/{}{}", url.host_str().unwrap_or(""), url.path());
    let path = path.trim_end_matches('/');
    let safe = path.split('/').skip(1).all(|seg| {
        !seg.is_empty()
            && seg != ".."
            && seg
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
    });
    match path {
        "" | "/open" => Some("/".to_owned()),
        _ if safe => Some(path.to_owned()),
        _ => None,
    }
}

pub(crate) fn open_link(app: &AppHandle, url: &Url) {
    // A phone that isn't signed in yet takes the key and nodes a QR code
    // carries at once: it has nothing to lose. Anywhere else, since any web
    // page can open a link, the start page asks first.
    if url.scheme() == "anastro" && url.host_str() == Some("enroll") {
        if cfg!(target_os = "ios") && !signed_in() {
            enroll::take(app, url);
            return;
        }
        *app.state::<SignIn>().0.lock().unwrap() = Some(url.clone());
        cluster(app).show(Status::Connecting);
        show_start_page(app);
        show_window(app);
        return;
    }
    if let Some(path) = github_app::link_return(url)
        .or_else(|| github_app::redirect_return(url))
        .or_else(|| link_path(url))
    {
        go(app, path);
    }
}

/// Show `path` in the web UI: it takes it once it's up, or now if it is.
pub fn go(app: &AppHandle, path: String) {
    show_window(app);
    cluster(app).put_link(path);
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.eval("window.dispatchEvent(new Event('anastro:link'))");
    }
}

/// Whether this phone has a key of its own yet. A desktop is signed in by
/// anastroctl's device key, which it always has.
fn signed_in() -> bool {
    #[cfg(target_os = "ios")]
    return keychain::load(keychain::DEVICE).is_ok_and(|k| k.is_some());
    #[cfg(not(target_os = "ios"))]
    true
}

/// A sign-in link opened, until the start page confirms or drops it.
#[derive(Default)]
struct SignIn(std::sync::Mutex<Option<Url>>);

#[tauri::command]
fn status(app: AppHandle) -> serde_json::Value {
    let cluster = cluster(&app);
    let mut v = serde_json::to_value(cluster.status()).unwrap_or_default();
    let proposed = app.state::<SignIn>().0.lock().unwrap().clone();
    v["sign_in"] = proposed.and_then(|u| enroll::cluster_of(&u).ok()).into();
    v["context"] = cluster.context().into();
    v["client_file"] = cluster.client_file.display().to_string().into();
    v["mobile"] = cfg!(mobile).into();
    v["signed_in"] = signed_in().into();
    v
}

/// Sign in with a pasted link, or the one opened and now confirmed.
#[tauri::command]
fn sign_in(app: AppHandle, link: Option<String>) -> Result<(), String> {
    let proposed = app.state::<SignIn>().0.lock().unwrap().take();
    let url = match link {
        Some(l) => Url::parse(l.trim())
            .map_err(|_| "that isn't a sign-in link (anastro://enroll#…)".to_owned())?,
        None => proposed.ok_or("no sign-in link to confirm")?,
    };
    enroll::cluster_of(&url).map_err(|e| format!("{e:#}"))?;
    enroll::take(&app, &url);
    Ok(())
}

#[tauri::command]
fn cancel_sign_in(app: AppHandle) {
    app.state::<SignIn>().0.lock().unwrap().take();
    reload(&app);
}

#[tauri::command]
fn retry(app: AppHandle) {
    #[cfg(mobile)]
    tauri::async_runtime::spawn(cluster(&app).resume(app, lifecycle::RecoveryKind::Foreground));
    #[cfg(desktop)]
    reload(&app);
}

#[tauri::command]
fn take_link(app: AppHandle) -> Option<String> {
    cluster(&app).take_link()
}

/// Where the UI is now, in the context in use, for the next launch to open.
#[tauri::command]
fn remember_path(app: AppHandle, path: String) {
    if !path.starts_with('/') || path.starts_with("/.anastroctl/") || path.len() > 2048 {
        return;
    }
    let Some(context) = cluster(&app).context() else {
        return;
    };
    if let Ok(file) = last_path_file(&app) {
        if let Some(dir) = file.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let _ = std::fs::write(file, format!("{context}\n{path}"));
    }
}

fn last_path_file(app: &AppHandle) -> anyhow::Result<PathBuf> {
    Ok(app.path().app_data_dir()?.join("last-path"))
}

/// The path [`remember_path`] kept for `context`.
fn last_path(app: &AppHandle, context: Option<&str>) -> Option<String> {
    let saved = std::fs::read_to_string(last_path_file(app).ok()?).ok()?;
    let (from, path) = saved.split_once('\n')?;
    (Some(from) == context && path.starts_with('/')).then(|| path.to_owned())
}

#[tauri::command]
fn set_waiting(app: AppHandle, count: u32) {
    #[cfg(target_os = "ios")]
    push::set_badge(count);
    if cluster(&app).set_waiting(count) {
        tray::update(&app);
    }
}

#[tauri::command]
fn set_background(window: tauri::WebviewWindow, color: [u8; 4]) -> Result<(), String> {
    #[cfg(target_os = "ios")]
    return safe_area::set_background(&window, color).map_err(|error| error.to_string());
    #[cfg(not(target_os = "ios"))]
    {
        let _ = (window, color);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A command the handler takes but the ACL (build.rs) doesn't list is
    /// refused at runtime, so nothing the UI calls can work.
    #[test]
    fn every_command_is_in_the_acl() {
        let lib = include_str!("lib.rs");
        let build = include_str!("../build.rs");
        let handler = lib
            .split("generate_handler![")
            .nth(1)
            .and_then(|s| s.split(']').next())
            .unwrap();
        let acl = build
            .split("const COMMANDS: &[&str] = &[")
            .nth(1)
            .and_then(|s| s.split("];").next())
            .unwrap();
        for command in handler.split(',').map(str::trim).filter(|c| !c.is_empty()) {
            let name = command.rsplit("::").next().unwrap();
            assert!(acl.contains(&format!("\"{name}\"")), "{name} isn't in build.rs's COMMANDS");
            let permission = format!("allow-{}", name.replace('_', "-"));
            let granted = lib.contains(&format!(".permission(\"{permission}\")"))
                || include_str!("../capabilities/default.json").contains(&format!("\"{permission}\""));
            assert!(granted, "no capability grants {permission}");
        }
    }

    #[test]
    fn removed_saved_context_falls_back_to_the_shared_current_context() {
        let dir = tempfile::tempdir().unwrap();
        let client = dir.path().join("config.toml");
        let saved = dir.path().join("context");
        std::fs::write(
            &client,
            "current = 'personal'\n[contexts.personal]\nnodes = []\n[contexts.work]\nnodes = []\n",
        )
        .unwrap();
        std::fs::write(&saved, "kvm").unwrap();
        let selected = load_saved_context(&client, &saved);
        assert_eq!(selected, None);
        assert!(remote::load_context(&client, selected.as_deref()).is_ok());
        assert_eq!(
            remote::contexts(&client).unwrap().1.as_deref(),
            Some("personal")
        );

        // A saved selection that still exists remains selected.
        std::fs::write(&saved, "work\n").unwrap();
        assert_eq!(load_saved_context(&client, &saved).as_deref(), Some("work"));
    }

    #[test]
    fn proxy_sign_in_and_pages_stay_in_the_app() {
        let origin = "http://0123456789abcdef0123456789abcdef.anastro.localhost:12345";
        for url in [
            "http://0123456789abcdef0123456789abcdef.anastro.localhost:12345/.anastroctl/sign-in?code=00",
            "http://0123456789abcdef0123456789abcdef.anastro.localhost:12345/",
            "http://0123456789abcdef0123456789abcdef.anastro.localhost:12345/projects/p1/threads/t1",
            "tauri://localhost/index.html",
            "about:blank",
        ] {
            assert!(
                is_internal_navigation(&Url::parse(url).unwrap(), origin),
                "{url}"
            );
        }
        for url in [
            "http://0123456789abcdef0123456789abcdef.anastro.localhost:12346/",
            "https://0123456789abcdef0123456789abcdef.anastro.localhost:12345/",
            "http://0123456789abcdef0123456789abcdef.anastro.localhost:12345@example.com/",
            "http://fedcba9876543210fedcba9876543210.anastro.localhost:12345/",
            "http://localhost:12345/",
            "https://example.com/",
        ] {
            assert!(
                !is_internal_navigation(&Url::parse(url).unwrap(), origin),
                "{url}"
            );
        }
    }

    fn path(s: &str) -> Option<String> {
        link_path(&Url::parse(s).unwrap())
    }

    #[test]
    fn links_name_a_page_of_the_ui() {
        assert_eq!(
            path("anastro://projects/p1/threads/t-2").as_deref(),
            Some("/projects/p1/threads/t-2")
        );
        assert_eq!(path("anastro://open").as_deref(), Some("/"));
        assert_eq!(path("anastro://").as_deref(), Some("/"));
        assert_eq!(
            path("anastro://projects/p1/").as_deref(),
            Some("/projects/p1")
        );
    }

    #[test]
    fn links_go_nowhere_else() {
        // The URL parser resolves `..` first: the link stays a page of the UI.
        assert_eq!(
            path("anastro://projects/../v1/auth").as_deref(),
            Some("/projects/v1/auth")
        );
        assert_eq!(path("anastro://projects//x"), None);
        assert_eq!(path("anastro://projects/a%2Fb"), None);
        assert_eq!(path("https://projects/p1"), None);
    }
}
