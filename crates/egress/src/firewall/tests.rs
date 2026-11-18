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
        "evil" | "@evil/scoped" | "evilpy" | "github.com/evil/mod" | "com.evil:lib" => json!([
            {"id": "MAL-2025-1", "affected": [{"package": {"name": name, "ecosystem": eco}, "versions": ["1.0.0", "1.0"]}]}
        ]),
        "wholly-evil" => json!([
            {"id": "MAL-2025-2", "affected": [{"package": {"name": name, "ecosystem": eco}, "ranges": [{"type": "SEMVER", "events": [{"introduced": "0"}]}]}]}
        ]),
        _ => json!([]),
    };
    axum::Json(json!({ "vulns": vulns })).into_response()
}

/// The newest of three versions is an hour old; the others, a month.
fn published(version: &str) -> String {
    if version.trim_start_matches('v') == "1.2.0" {
        ago(3600)
    } else {
        ago(30 * 86400)
    }
}

const VERSIONS: [&str; 3] = ["1.0.0", "1.1.0", "1.2.0"];

async fn crates_index(Path(rest): Path<String>) -> String {
    let name = rest.rsplit('/').next().unwrap();
    VERSIONS
        .iter()
        .map(|v| {
            json!({"name": name, "vers": v, "deps": [], "cksum": "00", "features": {}, "yanked": false, "pubtime": published(v)})
                .to_string()
                + "\n"
        })
        .collect()
}

async fn go(Path(rest): Path<String>) -> axum::response::Response {
    let info = |v: &str| axum::Json(json!({"Version": v, "Time": published(v)})).into_response();
    if rest.ends_with("/@v/list") {
        return "v1.0.0\nv1.1.0\nv1.2.0\n".into_response();
    }
    if rest.ends_with("/@latest") {
        return info("v1.2.0");
    }
    if let Some(v) = rest
        .strip_suffix(".info")
        .and_then(|r| r.rsplit('/').next())
    {
        return info(v);
    }
    format!("go {rest}").into_response()
}

async fn gems(Path(rest): Path<String>) -> axum::response::Response {
    if rest.starts_with("info/") {
        let body: String = std::iter::once("---\n".to_owned())
            .chain(
                VERSIONS
                    .iter()
                    .map(|v| format!("{v} |checksum:00,created_at:{}\n", published(v))),
            )
            .collect();
        return ([("etag", "\"up\""), ("repr-digest", "sha-256=:x:")], body).into_response();
    }
    format!("gem {rest}").into_response()
}

async fn maven_repo(Path(rest): Path<String>) -> axum::response::Response {
    if rest.ends_with("maven-metadata.xml") {
        let versions: String = VERSIONS
            .iter()
            .map(|v| format!("\n      <version>{v}</version>"))
            .collect();
        return format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<metadata>\n  <versioning>\n    <latest>1.2.0</latest>\n    <release>1.2.0</release>\n    <versions>{versions}\n    </versions>\n  </versioning>\n</metadata>\n"
        )
        .into_response();
    }
    if rest.ends_with(".pom") {
        let v = rest.rsplit('/').nth(1).unwrap();
        let t = OffsetDateTime::parse(
            &published(v),
            &time::format_description::well_known::Rfc3339,
        )
        .unwrap();
        return (
            [("last-modified", httpdate::fmt_http_date(t.into()))],
            "<project/>",
        )
            .into_response();
    }
    format!("maven {rest}").into_response()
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
        .route("/crates-index/{*rest}", get(crates_index))
        .route("/crates/{*rest}", get(file))
        .route("/go/{*rest}", get(go))
        .route("/gems/{*rest}", get(gems))
        .route("/maven2/{*rest}", get(maven_repo))
        .with_state(f.clone());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let args = Args {
        cooldown: "1d".into(),
        cooldown_exempt: vec!["@myorg/*".into(), "Fresh_Py".into()],
        fail_open: false,
        npm_upstream: base,
        pypi_upstream: format!("http://{addr}/simple/"),
        pypi_files_upstream: format!("http://{addr}/files/"),
        crates_index_upstream: format!("http://{addr}/crates-index/"),
        crates_upstream: format!("http://{addr}/"),
        go_upstream: format!("http://{addr}/go/"),
        rubygems_upstream: format!("http://{addr}/gems/"),
        maven_upstream: format!("http://{addr}/maven2/"),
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
    assert_eq!(
        status,
        StatusCode::SERVICE_UNAVAILABLE,
        "refused by default"
    );
    let mut open = fw;
    open.fail_open = true;
    let (status, _, _, _) = body(
        open.handle(M, NPM, req("/other/-/other-1.0.0.tgz", None))
            .await,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "allowed unchecked");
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

#[tokio::test]
async fn cargo_index_and_downloads() {
    let (fw, _) = fake().await;
    let (status, _, _, text) = body(
        fw.handle(M, "index.crates.io", req("/ev/il/evil", None))
            .await,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let lines: Vec<Value> = text
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    let kept: Vec<(&str, bool)> = lines
        .iter()
        .map(|l| (l["vers"].as_str().unwrap(), l["yanked"].as_bool().unwrap()))
        .collect();
    assert_eq!(
        kept,
        [("1.1.0", false), ("1.2.0", true)],
        "1.0.0 malware, 1.2.0 new"
    );

    let get = |path: &'static str| fw.handle(M, "static.crates.io", req(path, None));
    let (status, _, _, text) = body(get("/crates/evil/evil-1.0.0.crate").await).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert!(
        text.contains("evil 1.0.0 is malware (MAL-2025-1)"),
        "{text}"
    );
    let (status, _, _, text) = body(get("/crates/evil/evil-1.2.0.crate").await).await;
    assert_eq!(
        status,
        StatusCode::OK,
        "an exact version, in the cooldown or not"
    );
    assert_eq!(text, "file evil/evil-1.2.0.crate");
}

#[tokio::test]
async fn go_lists_versions_and_latest() {
    let (fw, _) = fake().await;
    let get = |path: &'static str| fw.handle(M, "proxy.golang.org", req(path, None));
    let (status, _, _, text) = body(get("/github.com/evil/mod/@v/list").await).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(text, "v1.1.0\n", "v1.0.0 malware, v1.2.0 new");
    let (_, _, _, text) = body(get("/github.com/good/mod/@v/list").await).await;
    assert_eq!(text, "v1.0.0\nv1.1.0\n");
    let (status, _, _, text) = body(get("/github.com/evil/mod/@v/v1.0.0.zip").await).await;
    assert_eq!(
        status,
        StatusCode::FORBIDDEN,
        "not a 404: Go would go around"
    );
    assert!(
        text.contains("github.com/evil/mod@v1.0.0 is malware"),
        "{text}"
    );
    let (status, _, _, text) = body(get("/github.com/good/mod/@v/v1.2.0.mod").await).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(text, "go github.com/good/mod/@v/v1.2.0.mod");
    let (status, _, _, text) = body(get("/github.com/good/mod/@latest").await).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{text}");
    assert!(text.contains("cooldown"), "{text}");
}

#[tokio::test]
async fn rubygems_info_and_gems() {
    let (fw, _) = fake().await;
    let (status, headers, _, text) = body(
        fw.handle(M, "index.rubygems.org", req("/info/evil", None))
            .await,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(text.starts_with("---\n1.1.0 |"), "{text}");
    assert_eq!(text.lines().count(), 2, "{text}");
    assert!(
        headers.get("etag").is_none() && headers.get("repr-digest").is_none(),
        "of what upstream sent, not this"
    );
    let (status, _, _, text) = body(
        fw.handle(M, "rubygems.org", req("/gems/evil-1.0.0.gem", None))
            .await,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert!(text.contains("evil 1.0.0 is malware"), "{text}");
}

#[tokio::test]
async fn maven_metadata_checksums_and_files() {
    let (fw, _) = fake().await;
    let get = |path: &'static str| fw.handle(M, "repo.maven.apache.org", req(path, None));
    let (status, _, _, xml) = body(get("/maven2/com/evil/lib/maven-metadata.xml").await).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(maven::versions(&xml), ["1.1.0"], "{xml}");
    assert!(xml.contains("<latest>1.1.0</latest>") && xml.contains("<release>1.1.0</release>"));
    let (_, _, _, sha1) = body(get("/maven2/com/evil/lib/maven-metadata.xml.sha1").await).await;
    assert_eq!(
        sha1,
        maven::checksum(maven::Checksum::Sha1, xml.as_bytes()).unwrap()
    );
    let (_, _, _, xml) = body(get("/maven2/org/good/lib/maven-metadata.xml").await).await;
    assert_eq!(maven::versions(&xml), ["1.0.0", "1.1.0"]);
    let (status, _, _, text) = body(get("/maven2/com/evil/lib/1.0.0/lib-1.0.0.jar").await).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert!(text.contains("com.evil:lib:1.0.0 is malware"), "{text}");
    let (status, _, _, text) = body(get("/maven2/org/good/lib/1.2.0/lib-1.2.0.jar").await).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(text, "maven org/good/lib/1.2.0/lib-1.2.0.jar");
}
