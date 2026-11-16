//! A browser must submit the manifest itself. Opening GitHub's URL through
//! the OS drops the WebView's POST body and opens an empty registration form.

use std::convert::Infallible;
use std::sync::Mutex;
use std::time::Duration;

use anastro_api_types::integrations::{AppManifest, AppManifestRequest, GithubApp};
use anastro_iroh_transport::Method;
use anastroctl_lib::remote::Session;
use anyhow::Context as _;
use http_body_util::Full;
use hyper::body::{Bytes, Incoming};
use hyper::service::service_fn;
use hyper::{Request, Response, StatusCode};
use hyper_util::rt::TokioIo;
use serde_json::json;
use tauri::{AppHandle, Url};
use tauri_plugin_opener::OpenerExt as _;
use tokio::net::TcpListener;

/// Where GitHub sends an account link back to in this app: the link opens
/// in the system browser, and GitHub returns through this deep link.
pub const LINK_RETURN: &str = "anastro://github/callback";

/// GitHub's return from an account link, as the Settings page that finishes
/// it in the app's window, which still holds the state the link began with.
/// Any page can open this link, but without that state it finishes nothing.
pub fn link_return(url: &Url) -> Option<String> {
    if !url.as_str().starts_with(LINK_RETURN)
        || url.scheme() != "anastro"
        || url.host_str() != Some("github")
        || url.path() != "/callback"
    {
        return None;
    }
    let one = |key: &str| {
        let values: Vec<_> = url.query_pairs().filter(|(k, _)| k == key).collect();
        match values.as_slice() {
            [(_, v)]
                if !v.is_empty()
                    && v.bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b)) =>
            {
                Some(v.to_string())
            }
            _ => None,
        }
    };
    Some(format!(
        "/settings?code={}&state={}",
        one("code")?,
        one("state")?
    ))
}

/// The tunnel's redirect store sending this app back (§11.5):
/// `anastro://redirects/done?flow=…&state=…&verifier=…`, with the flow's
/// name, its state and the landing's one-time code, and nothing else. The
/// page for the flow (Settings for a GitHub account, Settings → Connectors
/// for a connector) claims what the provider sent with the secret it kept
/// and that code, so another app claiming this scheme gets no provider code,
/// and someone who sent this device's browser their own flow gets nothing.
pub fn redirect_return(url: &Url) -> Option<String> {
    if url.scheme() != "anastro" || url.host_str() != Some("redirects") || url.path() != "/done" {
        return None;
    }
    let only = |key: &str| -> Option<Option<String>> {
        let values: Vec<_> = url.query_pairs().filter(|(k, _)| k == key).collect();
        match values.as_slice() {
            [] => Some(None),
            [(_, v)] => Some(Some(v.to_string())),
            _ => None,
        }
    };
    let page = match only("flow")?.as_deref() {
        None | Some("github") => "/settings",
        Some("connector") => "/settings/mcp",
        Some(_) => return None,
    };
    let state = only("state")??;
    let verifier = only("verifier")?;
    let valid = !state.is_empty()
        && state.len() <= 256
        && state
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
        && verifier.as_deref().is_none_or(|v| {
            !v.is_empty() && v.len() <= 16 && v.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        });
    valid.then(|| match verifier {
        Some(v) => format!("{page}?redirect_state={state}&redirect_verifier={v}"),
        None => format!("{page}?redirect_state={state}"),
    })
}

#[tauri::command]
pub async fn create_github_app(
    app: AppHandle,
    mut request: AppManifestRequest,
) -> Result<GithubApp, String> {
    create(&app, &mut request)
        .await
        .map_err(|e| format!("{e:#}"))
}

async fn create(app: &AppHandle, request: &mut AppManifestRequest) -> anyhow::Result<GithubApp> {
    let cluster = crate::cluster(app);
    let session = Session::open(
        &cluster.client_file,
        cluster.context().as_deref(),
        crate::identity()?,
    )
    .await?;
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let origin = format!("http://{}", listener.local_addr()?);
    request.redirect_url = format!("{origin}/callback");
    let manifest: AppManifest = session
        .call(
            None,
            Method::POST,
            "/v1/integrations/github/app/manifest",
            Some(&serde_json::to_value(request)?),
        )
        .await?;
    app.opener().open_url(&origin, None::<&str>)?;
    let code = tokio::time::timeout(Duration::from_secs(15 * 60), receive(listener, &manifest))
        .await
        .context("Timed out waiting for GitHub. Try creating the app again.")??;
    session
        .call(
            None,
            Method::POST,
            "/v1/integrations/github/app/conversions",
            Some(&json!({ "code": code, "state": manifest.state })),
        )
        .await
}

fn escape(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('"', "&quot;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

fn form(manifest: &AppManifest) -> String {
    format!(
        "<!doctype html><meta charset=utf-8><title>Create GitHub App</title>\
         <form method=post action=\"{}\"><input type=hidden name=manifest value=\"{}\">\
         <button>Continue on GitHub</button></form><script>document.forms[0].submit()</script>",
        escape(&manifest.post_url),
        escape(&manifest.manifest.to_string()),
    )
}

async fn receive(listener: TcpListener, manifest: &AppManifest) -> anyhow::Result<String> {
    let host = listener.local_addr()?.to_string();
    let code = Mutex::new(None);
    loop {
        let (stream, _) = listener.accept().await?;
        let service = service_fn(|req: Request<Incoming>| {
            let response = respond(&req, &host, manifest, &code);
            async { Ok::<_, Infallible>(response) }
        });
        // A stalled local connection must not prevent the browser's callback.
        let _ = tokio::time::timeout(
            Duration::from_secs(5),
            hyper::server::conn::http1::Builder::new()
                .serve_connection(TokioIo::new(stream), service),
        )
        .await;
        if let Some(code) = code.lock().unwrap().take() {
            return Ok(code);
        }
    }
}

fn respond<B>(
    req: &Request<B>,
    host: &str,
    manifest: &AppManifest,
    completed: &Mutex<Option<String>>,
) -> Response<Full<Bytes>> {
    let (status, body) = if req.method() != hyper::Method::GET
        || req.headers().get("host").and_then(|v| v.to_str().ok()) != Some(host)
    {
        (StatusCode::FORBIDDEN, "Request refused.".into())
    } else if req.uri().path() == "/" {
        (StatusCode::OK, form(manifest))
    } else if req.uri().path() == "/callback" {
        let url = Url::parse(&format!("http://{host}{}", req.uri())).expect("valid request URI");
        let query = url.query_pairs().collect::<Vec<_>>();
        let state = query
            .iter()
            .find(|(k, _)| k == "state")
            .map(|(_, v)| v.as_ref());
        let code = query
            .iter()
            .find(|(k, _)| k == "code")
            .map(|(_, v)| v.as_ref());
        if state == Some(manifest.state.as_str()) && code.is_some_and(|c| !c.is_empty()) {
            *completed.lock().unwrap() = code.map(str::to_owned);
            (
                StatusCode::OK,
                "<p>Return to Anastro to finish registering the GitHub App.</p>".into(),
            )
        } else {
            (
                StatusCode::BAD_REQUEST,
                "GitHub's response did not match this setup. Try again from Anastro.".into(),
            )
        }
    } else {
        (StatusCode::NOT_FOUND, "Page not found.".into())
    };
    Response::builder()
        .status(status)
        .header("content-type", "text/html; charset=utf-8")
        .header("cache-control", "no-store")
        .header("referrer-policy", "no-referrer")
        .header("x-frame-options", "DENY")
        .header("connection", "close")
        .body(Full::new(Bytes::from(body)))
        .expect("valid response")
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

    fn manifest() -> AppManifest {
        AppManifest {
            post_url: "https://github.com/organizations/acme/settings/apps/new?state=expected"
                .into(),
            manifest: json!({
                "name": "Anastro <acme> & \"team\"",
                "default_permissions": { "contents": "write", "pull_requests": "write" },
                "hook_attributes": { "url": "https://cluster.example/v1/integrations/github/webhook" },
            }),
            state: "expected".into(),
        }
    }

    #[tokio::test]
    async fn browser_gets_the_manifest_and_only_a_matching_callback_finishes() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let manifest = manifest();
        let browser = async {
            let get = |path: &'static str| async move {
                let mut stream = tokio::net::TcpStream::connect(addr).await.unwrap();
                stream
                    .write_all(
                        format!("GET {path} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n")
                            .as_bytes(),
                    )
                    .await
                    .unwrap();
                let mut response = String::new();
                stream.read_to_string(&mut response).await.unwrap();
                response
            };
            let page = get("/").await;
            assert!(page.starts_with("HTTP/1.1 200"));
            assert!(page.contains("method=post"));
            assert!(page.contains(&escape(&manifest.post_url)));
            assert!(page.contains(&escape(&manifest.manifest.to_string())));
            assert!(page.contains("document.forms[0].submit()"));
            assert!(page.contains("referrer-policy: no-referrer"));
            assert!(get("/favicon.ico").await.starts_with("HTTP/1.1 404"));
            assert!(
                get("/callback?state=wrong&code=bad")
                    .await
                    .starts_with("HTTP/1.1 400")
            );
            assert!(
                get("/callback?state=expected")
                    .await
                    .starts_with("HTTP/1.1 400")
            );
            assert!(
                get("/callback?state=expected&code=one%2Btime")
                    .await
                    .starts_with("HTTP/1.1 200")
            );
        };
        let (result, ()) = tokio::time::timeout(Duration::from_secs(5), async {
            tokio::join!(receive(listener, &manifest), browser)
        })
        .await
        .unwrap();
        assert_eq!(result.unwrap(), "one+time");
    }

    #[test]
    fn a_foreign_host_or_post_cannot_complete_registration() {
        let completed = Mutex::new(None);
        for (method, host) in [("GET", "attacker.example"), ("POST", "127.0.0.1:1234")] {
            let req = Request::builder()
                .method(method)
                .uri("/callback?state=expected&code=bad")
                .header("host", host)
                .body(())
                .unwrap();
            assert_eq!(
                respond(&req, "127.0.0.1:1234", &manifest(), &completed).status(),
                StatusCode::FORBIDDEN
            );
            assert!(completed.lock().unwrap().is_none());
        }
    }

    fn back(s: &str) -> Option<String> {
        link_return(&Url::parse(s).unwrap())
    }

    #[test]
    fn the_redirect_store_sends_back_only_a_state() {
        let done = |s: &str| redirect_return(&Url::parse(s).unwrap());
        assert_eq!(
            done("anastro://redirects/done?state=Ab-_9").as_deref(),
            Some("/settings?redirect_state=Ab-_9")
        );
        assert_eq!(
            done("anastro://redirects/done?flow=github&state=Ab-_9").as_deref(),
            Some("/settings?redirect_state=Ab-_9")
        );
        assert_eq!(
            done("anastro://redirects/done?flow=connector&state=Ab-_9").as_deref(),
            Some("/settings/mcp?redirect_state=Ab-_9")
        );
        assert_eq!(
            done("anastro://redirects/done?flow=github&state=Ab-_9&verifier=7K2Q-M9XD").as_deref(),
            Some("/settings?redirect_state=Ab-_9&redirect_verifier=7K2Q-M9XD")
        );
        for bad in [
            "anastro://redirects/done?flow=other&state=a",
            "anastro://redirects/done?flow=github&flow=connector&state=a",
            "anastro://redirects/done",
            "anastro://redirects/done?state=",
            "anastro://redirects/done?state=a&state=b",
            "anastro://redirects/done?state=a%26code%3D1",
            "anastro://redirects/done?state=a&verifier=",
            "anastro://redirects/done?state=a&verifier=x%26code%3D1",
            "anastro://redirects/done?state=a&verifier=a&verifier=b",
            "anastro://redirects/other?state=a",
            "https://redirects/done?state=a",
        ] {
            assert_eq!(done(bad), None, "{bad}");
        }
    }

    #[test]
    fn github_comes_back_to_the_account_settings() {
        assert_eq!(
            back("anastro://github/callback?code=4f1a&iss=https%3A%2F%2Fgithub.com%2Flogin%2Foauth&state=Ab-_9").as_deref(),
            Some("/settings?code=4f1a&state=Ab-_9")
        );
        for url in [
            "anastro://github/callback?code=4f1a",
            "anastro://github/callback?state=st",
            "anastro://github/callback?code=&state=st",
            "anastro://github/callback?code=a&code=b&state=st",
            "anastro://github/callback?code=a%26x%3D1&state=st",
            "anastro://github/callback?code=a/..&state=st",
            "anastro://github/other?code=a&state=st",
            "anastro://projects/callback?code=a&state=st",
            "https://github/callback?code=a&state=st",
        ] {
            assert_eq!(back(url), None, "{url}");
        }
    }
}
