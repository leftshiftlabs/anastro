//! The web UI at `/` (§15.1): the build embedded at compile time
//! (`ANASTRO_UI_DIST`, see `build.rs`), or a directory (`apid --ui-dir`) read
//! on each request, for development. Paths that aren't files are the SPA's own
//! routes and get `index.html`; Vite's content-hashed `assets/` and the
//! versioned DevTools frontend under `devtools/<version>/` are cached for good,
//! everything else is revalidated.

use std::path::PathBuf;

use axum::body::{Body, Bytes};
use axum::http::{HeaderValue, Method, Request, StatusCode, header};
use axum::response::{IntoResponse, Response};

mod embedded {
    include!(concat!(env!("OUT_DIR"), "/ui.rs"));
}

#[derive(Clone)]
pub(crate) enum Ui {
    Embedded(&'static [(&'static str, &'static [u8])]),
    Dir(PathBuf),
    None,
}

impl Ui {
    /// `dir` if given, else the embedded build, if this binary has one.
    pub(crate) fn new(dir: Option<PathBuf>) -> Self {
        match dir {
            Some(dir) => Ui::Dir(dir),
            None if embedded::FILES.is_empty() => Ui::None,
            None => Ui::Embedded(embedded::FILES),
        }
    }

    async fn get(&self, rel: &str) -> Option<Bytes> {
        match self {
            Ui::Embedded(files) => files
                .binary_search_by_key(&rel, |(name, _)| name)
                .ok()
                .map(|i| Bytes::from_static(files[i].1)),
            Ui::Dir(dir) => {
                let safe = rel
                    .split('/')
                    .all(|s| !s.is_empty() && s != "." && s != ".." && !s.contains(['\\', '\0']));
                if !safe {
                    return None;
                }
                tokio::fs::read(dir.join(rel)).await.ok().map(Bytes::from)
            }
            Ui::None => None,
        }
    }
}

const NOT_BUILT: &str = "<!doctype html><meta charset=utf-8><title>Anastro</title>\
<p>This <code>anastrod</code> was built without the web UI. Build it with Nix, \
or serve a build of <code>web/</code> with <code>apid --ui-dir web/dist</code>.</p>\n";

pub(crate) async fn serve(ui: Ui, req: Request<Body>) -> Response {
    let path = req.uri().path();
    if path == "/v1" || path.starts_with("/v1/") || path.starts_with("/api/") {
        return StatusCode::NOT_FOUND.into_response();
    }
    if !matches!(*req.method(), Method::GET | Method::HEAD) {
        return (
            StatusCode::METHOD_NOT_ALLOWED,
            [(header::ALLOW, "GET, HEAD")],
        )
            .into_response();
    }
    if matches!(ui, Ui::None) {
        return file(
            StatusCode::NOT_FOUND,
            "index.html",
            Bytes::from_static(NOT_BUILT.as_bytes()),
        );
    }
    let rel = match path.trim_start_matches('/') {
        "" => "index.html",
        rel => rel,
    };
    if let Some(bytes) = ui.get(rel).await {
        return file(StatusCode::OK, rel, bytes);
    }
    if client_route(rel)
        && let Some(index) = ui.get("index.html").await
    {
        return file(StatusCode::OK, "index.html", index);
    }
    StatusCode::NOT_FOUND.into_response()
}

/// A path the SPA's router handles: not under `assets/`, and with no file
/// extension, so a missing script or image is a 404 rather than HTML.
fn client_route(rel: &str) -> bool {
    !rel.starts_with("assets/")
        && !rel.starts_with("devtools/")
        && !rel.rsplit('/').next().unwrap_or(rel).contains('.')
}

fn file(status: StatusCode, rel: &str, bytes: Bytes) -> Response {
    let mut res = (status, bytes).into_response();
    let h = res.headers_mut();
    let html = rel.ends_with(".html");
    // The Browser tab's DevTools (`web/public/devtools/<version>/`): it shows
    // what a machine's page sends it, so its pages are sandboxed into an origin
    // of their own however they're opened, framed by the UI alone, and load
    // their files (static, public) across origins.
    let devtools = rel.starts_with("devtools/");
    h.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static(content_type(rel)),
    );
    h.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static(if rel.starts_with("assets/") || devtools {
            "public, max-age=31536000, immutable"
        } else {
            "no-cache"
        }),
    );
    h.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    if devtools {
        h.insert(
            header::ACCESS_CONTROL_ALLOW_ORIGIN,
            HeaderValue::from_static("*"),
        );
    }
    if html && devtools {
        h.insert(
            header::X_FRAME_OPTIONS,
            HeaderValue::from_static("SAMEORIGIN"),
        );
        h.insert(
            header::CONTENT_SECURITY_POLICY,
            HeaderValue::from_static(DEVTOOLS_CSP),
        );
    } else if html {
        // Never framed: a page acting as the user must not be clickjacked.
        h.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
        h.insert(
            header::CONTENT_SECURITY_POLICY,
            HeaderValue::from_static("frame-ancestors 'none'"),
        );
    }
    res
}

/// A DevTools page's policy: an origin of its own (`sandbox` without
/// `allow-same-origin`), with scripts, links opened in windows of their own,
/// and saving files; framed only by the UI.
const DEVTOOLS_CSP: &str = "sandbox allow-scripts allow-popups allow-popups-to-escape-sandbox allow-downloads; frame-ancestors 'self'";

fn content_type(rel: &str) -> &'static str {
    let ext = rel.rsplit_once('.').map_or("", |(_, e)| e);
    match ext {
        "html" => "text/html; charset=utf-8",
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "json" | "map" => "application/json",
        "webmanifest" => "application/manifest+json",
        "txt" => "text/plain; charset=utf-8",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "avif" => "image/avif",
        "ico" => "image/x-icon",
        "woff" => "font/woff",
        "woff2" => "font/woff2",
        "ttf" => "font/ttf",
        "otf" => "font/otf",
        "wasm" => "application/wasm",
        _ => "application/octet-stream",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use http_body_util::BodyExt;

    static FILES: &[(&str, &[u8])] = &[
        ("assets/index-abc123.js", b"console.log(1)"),
        (
            "devtools/158.0.1/devtools_app.html",
            b"<!doctype html><title>DevTools</title>",
        ),
        ("devtools/158.0.1/main.js", b"export {}"),
        ("favicon.svg", b"<svg/>"),
        ("index.html", b"<!doctype html><div id=root></div>"),
    ];

    async fn get(ui: &Ui, method: Method, path: &str) -> (StatusCode, Response, String) {
        let req = Request::builder()
            .method(method)
            .uri(path)
            .body(Body::empty())
            .unwrap();
        let res = serve(ui.clone(), req).await;
        let status = res.status();
        let (parts, body) = res.into_parts();
        let body = String::from_utf8(body.collect().await.unwrap().to_bytes().to_vec()).unwrap();
        (status, Response::from_parts(parts, Body::empty()), body)
    }

    fn header(res: &Response, name: header::HeaderName) -> &str {
        res.headers().get(name).map_or("", |v| v.to_str().unwrap())
    }

    async fn serves(ui: Ui) {
        let (status, res, body) = get(&ui, Method::GET, "/").await;
        assert_eq!(status, StatusCode::OK);
        assert!(body.contains("id=root"));
        assert_eq!(
            header(&res, header::CONTENT_TYPE),
            "text/html; charset=utf-8"
        );
        assert_eq!(header(&res, header::CACHE_CONTROL), "no-cache");
        assert_eq!(header(&res, header::X_FRAME_OPTIONS), "DENY");

        // Client routes fall back to index.html.
        for route in ["/machines", "/projects/p_1/threads/t_2", "/sign-in"] {
            let (status, res, body) = get(&ui, Method::GET, route).await;
            assert_eq!(status, StatusCode::OK, "{route}");
            assert!(body.contains("id=root"), "{route}");
            assert_eq!(
                header(&res, header::CONTENT_TYPE),
                "text/html; charset=utf-8"
            );
        }

        let (status, res, body) = get(&ui, Method::GET, "/assets/index-abc123.js").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body, "console.log(1)");
        assert_eq!(
            header(&res, header::CONTENT_TYPE),
            "text/javascript; charset=utf-8"
        );
        assert_eq!(
            header(&res, header::CACHE_CONTROL),
            "public, max-age=31536000, immutable"
        );
        assert_eq!(header(&res, header::X_CONTENT_TYPE_OPTIONS), "nosniff");

        let (status, res, _) = get(&ui, Method::GET, "/favicon.svg").await;
        assert_eq!(header(&res, header::ACCESS_CONTROL_ALLOW_ORIGIN), "");
        assert_eq!(status, StatusCode::OK);
        assert_eq!(header(&res, header::CONTENT_TYPE), "image/svg+xml");
        assert_eq!(header(&res, header::CACHE_CONTROL), "no-cache");

        // The Browser tab's DevTools: versioned, and framed by the UI alone.
        let (status, res, body) =
            get(&ui, Method::GET, "/devtools/158.0.1/devtools_app.html").await;
        assert_eq!(status, StatusCode::OK);
        assert!(body.contains("DevTools"));
        assert_eq!(header(&res, header::X_FRAME_OPTIONS), "SAMEORIGIN");
        assert_eq!(header(&res, header::CONTENT_SECURITY_POLICY), DEVTOOLS_CSP);
        assert!(DEVTOOLS_CSP.starts_with("sandbox "));
        assert!(!DEVTOOLS_CSP.contains("allow-same-origin"));
        assert!(!DEVTOOLS_CSP.contains("allow-top-navigation"));
        assert_eq!(header(&res, header::ACCESS_CONTROL_ALLOW_ORIGIN), "*");
        assert_eq!(
            header(&res, header::CACHE_CONTROL),
            "public, max-age=31536000, immutable"
        );
        let (_, res, _) = get(&ui, Method::GET, "/devtools/158.0.1/main.js").await;
        assert_eq!(header(&res, header::ACCESS_CONTROL_ALLOW_ORIGIN), "*");
        assert_eq!(
            header(&res, header::CACHE_CONTROL),
            "public, max-age=31536000, immutable"
        );

        // A missing file is not the app; neither are the API's paths.
        for missing in [
            "/assets/index-old.js",
            "/logo.png",
            "/v1/nope",
            "/api/nope",
            "/devtools/157.0.1/devtools_app.html",
            "/devtools/158.0.1/panels",
        ] {
            assert_eq!(
                get(&ui, Method::GET, missing).await.0,
                StatusCode::NOT_FOUND,
                "{missing}"
            );
        }
        assert_eq!(
            get(&ui, Method::POST, "/machines").await.0,
            StatusCode::METHOD_NOT_ALLOWED
        );
        assert_eq!(get(&ui, Method::HEAD, "/machines").await.0, StatusCode::OK);
    }

    #[tokio::test]
    async fn serves_the_embedded_build() {
        serves(Ui::Embedded(FILES)).await;
    }

    #[tokio::test]
    async fn serves_a_directory() {
        let tmp = tempfile::tempdir().unwrap();
        let dist = tmp.path().join("dist");
        for (rel, bytes) in FILES {
            let path = dist.join(rel);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, bytes).unwrap();
        }
        std::fs::write(tmp.path().join("secret.txt"), "no").unwrap();
        let ui = Ui::Dir(dist);
        serves(ui.clone()).await;
        for escape in [
            "/../secret.txt",
            "/assets/../../secret.txt",
            "/%2e%2e/secret.txt",
        ] {
            assert_eq!(
                get(&ui, Method::GET, escape).await.0,
                StatusCode::NOT_FOUND,
                "{escape}"
            );
        }
    }

    #[tokio::test]
    async fn says_when_there_is_no_ui() {
        let (status, res, body) = get(&Ui::None, Method::GET, "/machines").await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert!(body.contains("built without the web UI"));
        assert_eq!(
            header(&res, header::CONTENT_TYPE),
            "text/html; charset=utf-8"
        );
        assert_eq!(
            get(&Ui::None, Method::GET, "/v1/nope").await.0,
            StatusCode::NOT_FOUND
        );
    }
}
