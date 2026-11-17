//! The firewall against a fake registry and a fake OSV on loopback.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use axum::Router;
use axum::extract::{Path, State};
use axum::http::HeaderMap as AxumHeaders;
use axum::response::IntoResponse;
use axum::routing::{get, post};
use http_body_util::{BodyExt, Full};

use super::*;

fn ago(secs: i64) -> String {
    (OffsetDateTime::now_utc() - time::Duration::seconds(secs))
        .format(&time::format_description::well_known::Rfc3339)
        .unwrap()
}

#[derive(Clone)]
struct Fake {
    base: String,
    osv_down: Arc<AtomicBool>,
}

async fn packument(
    State(f): State<Fake>,
    Path(name): Path<String>,
    h: AxumHeaders,
) -> impl IntoResponse {
    assert_eq!(
        h.get("accept").unwrap(),
        "application/json",
        "the full form"
    );
    let name = name.replace("%2f", "/");
    let doc = json!({
        "name": name,
        "dist-tags": {"latest": "1.2.0"},
        "versions": {
            "1.0.0": {"name": name, "version": "1.0.0", "dist": {"tarball": format!("{}{name}/-/pkg-1.0.0.tgz", f.base)}},
            "1.1.0": {"name": name, "version": "1.1.0", "dist": {"tarball": format!("{}{name}/-/pkg-1.1.0.tgz", f.base)}},
            "1.2.0": {"name": name, "version": "1.2.0", "dist": {"tarball": format!("{}{name}/-/pkg-1.2.0.tgz", f.base)}}
        },
        "time": {"1.0.0": ago(90 * 86400), "1.1.0": ago(30 * 86400), "1.2.0": ago(3600)}
    });
    (
        [("cache-control", "max-age=300"), ("etag", "\"up\"")],
        axum::Json(doc),
    )
}

async fn tarball(Path((_, file)): Path<(String, String)>) -> impl IntoResponse {
    (
        [("content-type", "application/octet-stream")],
        format!("tarball {file}"),
    )
}

async fn simple(Path(project): Path<String>, h: AxumHeaders) -> axum::response::Response {
    assert!(
        h.get("accept")
            .unwrap()
            .to_str()
            .unwrap()
            .starts_with(PYPI_JSON)
    );
    if project == "htmlonly" {
        return (
            [("content-type", "text/html")],
            "<html><body><a href=\"/files/packages/h/htmlonly-1.0.tar.gz#sha256=ab\">htmlonly-1.0.tar.gz</a></body></html>",
        )
            .into_response();
    }
    let doc = json!({
        "meta": {"api-version": "1.1"},
        "name": project,
        "versions": ["1.0", "2.0"],
        "files": [
            {"filename": format!("{project}-1.0-py3-none-any.whl"), "url": "/files/packages/a/x-1.0-py3-none-any.whl", "hashes": {"sha256": "aa"}, "upload-time": ago(90 * 86400)},
            {"filename": format!("{project}-2.0-py3-none-any.whl"), "url": "/files/packages/b/x-2.0-py3-none-any.whl", "hashes": {"sha256": "bb"}, "upload-time": ago(60)}
        ]
    });
    ([("content-type", PYPI_JSON)], axum::Json(doc)).into_response()
}

async fn file(Path(rest): Path<String>) -> String {
    format!("file {rest}")
}

async fn osv_query(
    State(f): State<Fake>,
    axum::Json(q): axum::Json<Value>,
) -> axum::response::Response {
    if f.osv_down.load(Ordering::Relaxed) {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    }
    let name = q["package"]["name"].as_str().unwrap().to_owned();
    let eco = q["package"]["ecosystem"].as_str().unwrap().to_owned();
    let vulns = match name.as_str() {
        "evil" | "@evil/scoped" | "evilpy" => json!([
            {"id": "MAL-2025-1", "affected": [{"package": {"name": name, "ecosystem": eco}, "versions": ["1.0.0", "1.0"]}]}
        ]),
        "wholly-evil" => json!([
            {"id": "MAL-2025-2", "affected": [{"package": {"name": name, "ecosystem": eco}, "ranges": [{"type": "SEMVER", "events": [{"introduced": "0"}]}]}]}
        ]),
        _ => json!([]),
    };
    axum::Json(json!({ "vulns": vulns })).into_response()
}

async fn fake() -> (Firewall, Fake) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let base = format!("http://{addr}/npm/");
    let f = Fake {
        base: base.clone(),
        osv_down: Arc::default(),
    };
    let app = Router::new()
        .route("/npm/{name}", get(packument))
        .route("/npm/{name}/-/{file}", get(tarball))
        .route("/simple/{project}/", get(simple))
        .route("/files/{*rest}", get(file))
        .route("/osv/v1/query", post(osv_query))
        .with_state(f.clone());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let args = Args {
        cooldown: "1d".into(),
        cooldown_exempt: vec!["@myorg/*".into(), "Fresh_Py".into()],
        fail_closed: false,
        npm_upstream: base,
        pypi_upstream: format!("http://{addr}/simple/"),
        pypi_files_upstream: format!("http://{addr}/files/"),
        osv: format!("http://{addr}/osv/"),
    };
    (Firewall::new(&args).unwrap(), f)
}

fn req(path: &str, accept: Option<&str>) -> Request<Full<Bytes>> {
    let mut b = Request::get(path);
    if let Some(a) = accept {
        b = b.header("accept", a);
    }
    b.body(Full::new(Bytes::new())).unwrap()
}

async fn body(r: Response<Body>) -> (StatusCode, HeaderMap, Value, String) {
    let status = r.status();
    let headers = r.headers().clone();
    let bytes = r.into_body().collect().await.unwrap().to_bytes();
    let text = String::from_utf8_lossy(&bytes).into_owned();
    (
        status,
        headers,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        text,
    )
}

const M: Uuid = Uuid::nil();
const NPM: &str = "registry.npmjs.org";

#[tokio::test]
async fn npm_metadata_leaves_out_malware_and_new_versions() {
    let (fw, _) = fake().await;
    let (status, headers, doc, _) =
        body(fw.handle(M, NPM, req("/evil", Some(NPM_ABBREVIATED))).await).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers["content-type"], NPM_ABBREVIATED);
    assert_eq!(headers["cache-control"], "max-age=300");
    assert!(headers.get("etag").is_none());
    let versions: Vec<&String> = doc["versions"].as_object().unwrap().keys().collect();
    assert_eq!(versions, ["1.1.0"], "1.0.0 is malware, 1.2.0 an hour old");
    assert_eq!(doc["dist-tags"]["latest"], "1.1.0");
    assert!(doc.get("time").is_none(), "abbreviated");
    assert_eq!(
        doc["versions"]["1.1.0"]["dist"]["tarball"],
        "https://registry.npmjs.org/evil/-/pkg-1.1.0.tgz",
        "back through the firewall"
    );

    // Exempt from the cooldown, and scoped.
    let (_, _, doc, _) = body(fw.handle(M, NPM, req("/@myorg%2fthing", None)).await).await;
    assert_eq!(doc["versions"].as_object().unwrap().len(), 3);
    assert_eq!(doc["dist-tags"]["latest"], "1.2.0");
    assert!(doc["time"].get("1.2.0").is_some(), "the full form");

    // Every version malware: none to install.
    let (status, _, doc, _) = body(fw.handle(M, NPM, req("/wholly-evil", None)).await).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert!(
        doc["error"].as_str().unwrap().contains("MAL-2025-2"),
        "{doc}"
    );
}

#[tokio::test]
async fn npm_tarballs_of_malware_are_refused() {
    let (fw, _) = fake().await;
    let (status, _, doc, _) =
        body(fw.handle(M, NPM, req("/evil/-/evil-1.0.0.tgz", None)).await).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert!(
        doc["error"]
            .as_str()
            .unwrap()
            .contains("evil@1.0.0 is malware (MAL-2025-1)"),
        "{doc}"
    );
    let (status, _, _, text) = body(
        fw.handle(
            M,
            "registry.yarnpkg.com",
            req("/evil/-/evil-1.1.0.tgz", None),
        )
        .await,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(text, "tarball evil-1.1.0.tgz");
    let (status, _, _, _) = body(
        fw.handle(M, NPM, req("/@evil/scoped/-/scoped-1.0.0.tgz", None))
            .await,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _, _, _) = body(fw.handle(M, NPM, req("/../etc/passwd", None)).await).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn osv_down_fails_open_or_closed() {
    let (fw, f) = fake().await;
    f.osv_down.store(true, Ordering::Relaxed);
    let (status, _, _, _) =
        body(fw.handle(M, NPM, req("/evil/-/evil-1.0.0.tgz", None)).await).await;
    assert_eq!(status, StatusCode::OK, "allowed unchecked");
    let mut closed = fw;
    closed.fail_closed = true;
    let (status, _, doc, _) = body(
        closed
            .handle(M, NPM, req("/other/-/other-1.0.0.tgz", None))
            .await,
    )
    .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert!(
        doc["error"]
            .as_str()
            .unwrap()
            .contains("couldn't reach OSV")
    );
}

#[tokio::test]
async fn pypi_index_and_files() {
    let (fw, _) = fake().await;
    let (status, headers, doc, _) = body(
        fw.handle(
            M,
            "pypi.org",
            req(
                "/simple/EvilPy/",
                Some(&format!("{PYPI_JSON}, text/html;q=0.01")),
            ),
        )
        .await,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers["content-type"], PYPI_JSON);
    assert!(
        doc["files"].as_array().unwrap().is_empty(),
        "1.0 malware, 2.0 a minute old: {doc}"
    );
    assert_eq!(doc["versions"], json!([]));

    let (_, headers, _, html) = body(
        fw.handle(M, "pypi.org", req("/simple/fresh-py/", None))
            .await,
    )
    .await;
    assert!(
        headers["content-type"]
            .to_str()
            .unwrap()
            .starts_with("text/html")
    );
    assert!(
        html.contains("fresh-py-2.0-py3-none-any.whl"),
        "exempt: {html}"
    );
    assert!(
        html.contains(
            "href=\"https://files.pythonhosted.org/packages/a/x-1.0-py3-none-any.whl#sha256=aa\""
        ),
        "{html}"
    );

    let (_, _, doc, _) = body(
        fw.handle(M, "pypi.org", req("/simple/htmlonly/", Some(PYPI_JSON)))
            .await,
    )
    .await;
    assert_eq!(
        doc["files"][0]["url"],
        "https://files.pythonhosted.org/packages/h/htmlonly-1.0.tar.gz"
    );
    assert_eq!(doc["files"][0]["hashes"]["sha256"], "ab");

    let (status, _, _, text) = body(
        fw.handle(
            M,
            "files.pythonhosted.org",
            req("/packages/a/evilpy-1.0-py3-none-any.whl", None),
        )
        .await,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert!(text.contains("evilpy 1.0 is malware"), "{text}");
    let (status, _, _, text) = body(
        fw.handle(
            M,
            "files.pythonhosted.org",
            req("/packages/a/good-1.0.tar.gz", None),
        )
        .await,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(text, "file packages/a/good-1.0.tar.gz");
}
