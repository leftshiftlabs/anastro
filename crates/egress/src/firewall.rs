//! The package firewall: a request a machine sent to a registry's host,
//! answered from upstream with what OSV reports as malware, and what's
//! newer than the cooldown, left out (`docs/package-firewall.md`).

use std::collections::HashMap;
use std::time::Duration;

use anyhow::Context;
use axum::body::Body;
use bytes::Bytes;
use hyper::header::{self, HeaderMap, HeaderName, HeaderValue};
use hyper::{Method, Request, Response, StatusCode};
use serde_json::{Value, json};
use time::OffsetDateTime;
use uuid::Uuid;

use crate::osv::{Ecosystem, Osv, Report};
use crate::{npm, pypi};

#[derive(Debug, Clone, clap::Args)]
// Flattened into the proxy's `Args`: a group of the same name would clash.
#[group(id = "FirewallArgs")]
pub struct Args {
    /// `[machines.package_firewall] cooldown`: versions published less than
    /// this long ago are left out of metadata. `0s`: no cooldown.
    #[arg(long, env = "ANASTRO_PACKAGE_COOLDOWN", default_value = "1d")]
    pub cooldown: String,

    /// Names the cooldown doesn't hold back; a trailing `*` matches any rest.
    #[arg(long, env = "ANASTRO_PACKAGE_COOLDOWN_EXEMPT", value_delimiter = ',')]
    pub cooldown_exempt: Vec<String>,

    /// Refuse (503) what can't be checked because OSV can't be reached,
    /// rather than allow it.
    #[arg(long, env = "ANASTRO_PACKAGE_FAIL_CLOSED", default_value_t = false, action = clap::ArgAction::Set)]
    pub fail_closed: bool,

    #[arg(
        long,
        env = "ANASTRO_NPM_UPSTREAM",
        default_value = "https://registry.npmjs.org/"
    )]
    pub npm_upstream: String,

    #[arg(
        long,
        env = "ANASTRO_PYPI_UPSTREAM",
        default_value = "https://pypi.org/simple/"
    )]
    pub pypi_upstream: String,

    #[arg(
        long,
        env = "ANASTRO_PYPI_FILES_UPSTREAM",
        default_value = "https://files.pythonhosted.org/"
    )]
    pub pypi_files_upstream: String,

    #[arg(long, env = "ANASTRO_OSV_URL", default_value = "https://api.osv.dev/")]
    pub osv: String,
}

/// The largest metadata document read to filter.
const MAX_METADATA: usize = 256 << 20;
const OSV_TIMEOUT: Duration = Duration::from_secs(10);

const NPM_ABBREVIATED: &str = "application/vnd.npm.install-v1+json";
const PYPI_JSON: &str = "application/vnd.pypi.simple.v1+json";

pub struct Firewall {
    cooldown: Option<Duration>,
    exempt: Vec<String>,
    fail_closed: bool,
    npm: String,
    pypi: String,
    pypi_files: String,
    /// Upstream as it answers, compressed or not, for what's passed on.
    raw: reqwest::Client,
    /// Decompressing, for what's read to filter.
    http: reqwest::Client,
    osv: Osv,
}

fn base(name: &str, url: &str) -> anyhow::Result<String> {
    let u = url::Url::parse(url).with_context(|| format!("{name}: {url:?}"))?;
    anyhow::ensure!(
        matches!(u.scheme(), "https" | "http") && url.ends_with('/'),
        "{name}: {url:?} must be an http(s) URL ending in /"
    );
    Ok(u.to_string())
}

/// What a refusal says, and what's logged.
enum Refusal {
    Malware(Vec<String>),
    Unchecked(String),
}

impl Firewall {
    pub fn new(args: &Args) -> anyhow::Result<Self> {
        // Its clients' TLS; `anastrod` installs the same.
        let _ = rustls::crypto::ring::default_provider().install_default();
        let cooldown = humantime::parse_duration(&args.cooldown)
            .with_context(|| format!("cooldown {:?}", args.cooldown))?;
        let raw = reqwest::Client::builder()
            .no_gzip()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(10))
            .build()?;
        let http = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::limited(5))
            .connect_timeout(Duration::from_secs(10))
            .build()?;
        let osv_http = reqwest::Client::builder().timeout(OSV_TIMEOUT).build()?;
        Ok(Self {
            cooldown: (!cooldown.is_zero()).then_some(cooldown),
            exempt: args
                .cooldown_exempt
                .iter()
                .filter(|e| !e.trim().is_empty())
                .map(|e| e.trim().to_owned())
                .collect(),
            fail_closed: args.fail_closed,
            npm: base("npm upstream", &args.npm_upstream)?,
            pypi: base("PyPI upstream", &args.pypi_upstream)?,
            pypi_files: base("PyPI files upstream", &args.pypi_files_upstream)?,
            raw,
            http,
            osv: Osv::new(osv_http, url::Url::parse(&base("OSV", &args.osv)?)?),
        })
    }

    /// When versions published after this are held back for `name`.
    fn cutoff(&self, eco: Ecosystem, name: &str) -> Option<OffsetDateTime> {
        let cooldown = self.cooldown?;
        let norm = |s: &str| match eco {
            Ecosystem::Npm => s.to_owned(),
            Ecosystem::PyPI => pypi::normalize(s),
        };
        let name = norm(name);
        let exempt = self.exempt.iter().any(|e| match e.strip_suffix('*') {
            Some(prefix) => name.starts_with(&match eco {
                Ecosystem::Npm => prefix.to_owned(),
                Ecosystem::PyPI => prefix.to_ascii_lowercase(),
            }),
            None => norm(e) == name,
        });
        (!exempt).then(|| OffsetDateTime::now_utc() - cooldown)
    }

    /// The package's report, or what to do without one.
    async fn report(
        &self,
        machine: Uuid,
        eco: Ecosystem,
        name: &str,
    ) -> Result<Option<std::sync::Arc<Report>>, Refusal> {
        match self.osv.report(eco, name).await {
            Ok(r) => Ok(Some(r)),
            Err(e) if self.fail_closed => Err(Refusal::Unchecked(format!("{e:#}"))),
            Err(e) => {
                tracing::warn!(%machine, ecosystem = eco.osv(), package = name, error = format!("{e:#}"), "OSV unavailable: allowed unchecked");
                Ok(None)
            }
        }
    }

    async fn malware(
        &self,
        machine: Uuid,
        eco: Ecosystem,
        name: &str,
        versions: &[&str],
    ) -> Result<(HashMap<String, Vec<String>>, Vec<String>), Refusal> {
        let Some(report) = self.report(machine, eco, name).await? else {
            return Ok(Default::default());
        };
        match self.osv.malware(eco, name, &report, versions).await {
            Ok(m) => Ok((m, report.every().to_vec())),
            Err(e) if self.fail_closed => Err(Refusal::Unchecked(format!("{e:#}"))),
            Err(e) => {
                tracing::warn!(%machine, ecosystem = eco.osv(), package = name, error = format!("{e:#}"), "OSV unavailable: allowed unchecked");
                Ok((HashMap::new(), report.every().to_vec()))
            }
        }
    }

    /// Logs the vulnerabilities (not malware) OSV lists for a version served.
    async fn log_vulns(&self, machine: Uuid, eco: Ecosystem, name: &str, version: &str) {
        if let Ok(r) = self.osv.report(eco, name).await
            && !r.vulns(version).is_empty()
        {
            tracing::info!(%machine, ecosystem = eco.osv(), package = name, version, vulns = r.vulns(version).join(", "), "served with known vulnerabilities");
        }
    }

    /// A request `machine` sent to `host`, one of [`crate::REGISTRY_HOSTS`].
    pub async fn handle<B>(&self, machine: Uuid, host: &str, req: Request<B>) -> Response<Body>
    where
        B: hyper::body::Body<Data = Bytes> + Send + Sync + 'static,
        B::Error: Into<Box<dyn std::error::Error + Send + Sync>>,
    {
        let path = req.uri().path().to_owned();
        let query = req
            .uri()
            .query()
            .map(|q| format!("?{q}"))
            .unwrap_or_default();
        if !npm::safe(&path) {
            return text(StatusCode::BAD_REQUEST, "no such path");
        }
        let read = matches!(*req.method(), Method::GET | Method::HEAD);
        let rest = path.trim_start_matches('/');
        match host {
            "registry.npmjs.org" | "registry.npmjs.com" | "registry.yarnpkg.com" => {
                let url = format!("{}{rest}{query}", self.npm);
                match npm::parse(&path) {
                    npm::Path::Metadata { name } if read => {
                        self.npm_metadata(machine, host, &name, &url, req).await
                    }
                    npm::Path::Tarball { name, version } if read => {
                        let versions: Vec<&str> = version.as_deref().into_iter().collect();
                        let what = match &version {
                            Some(v) => format!("{name}@{v}"),
                            None => name.clone(),
                        };
                        match self
                            .malware(machine, Ecosystem::Npm, &name, &versions)
                            .await
                        {
                            Ok((m, every)) => {
                                let ids = version
                                    .as_ref()
                                    .and_then(|v| m.get(v).cloned())
                                    .or_else(|| (!every.is_empty()).then_some(every));
                                if let Some(ids) = ids {
                                    return refuse_npm(machine, &what, Refusal::Malware(ids));
                                }
                            }
                            Err(r) => return refuse_npm(machine, &what, r),
                        }
                        if let Some(v) = &version {
                            self.log_vulns(machine, Ecosystem::Npm, &name, v).await;
                        }
                        self.forward(req, &url).await
                    }
                    _ => self.forward(req, &url).await,
                }
            }
            "pypi.org" => match pypi::index_project(&path) {
                Some(project) if read => {
                    let project = project.to_owned();
                    let url = format!("{}{}/", self.pypi, pypi::normalize(&project));
                    self.pypi_index(machine, &project, &url, req).await
                }
                _ => {
                    let url = match rest.strip_prefix("simple/") {
                        Some(r) => format!("{}{r}{query}", self.pypi),
                        None => format!("https://pypi.org/{rest}{query}"),
                    };
                    self.forward(req, &url).await
                }
            },
            "files.pythonhosted.org" => {
                let url = format!("{}{rest}{query}", self.pypi_files);
                let file = rest.rsplit('/').next().unwrap_or("");
                if read && let Some((project, version)) = pypi::file_version(file) {
                    match self
                        .malware(machine, Ecosystem::PyPI, &project, &[&version])
                        .await
                    {
                        Ok((m, every)) => {
                            let ids = m
                                .get(&version)
                                .cloned()
                                .or_else(|| (!every.is_empty()).then_some(every));
                            if let Some(ids) = ids {
                                return refuse_pypi(
                                    machine,
                                    &format!("{project} {version}"),
                                    Refusal::Malware(ids),
                                );
                            }
                        }
                        Err(r) => return refuse_pypi(machine, &format!("{project} {version}"), r),
                    }
                    self.log_vulns(machine, Ecosystem::PyPI, &project, &version)
                        .await;
                }
                self.forward(req, &url).await
            }
            _ => text(StatusCode::MISDIRECTED_REQUEST, "not a registry"),
        }
    }

    async fn npm_metadata<B>(
        &self,
        machine: Uuid,
        host: &str,
        name: &str,
        url: &str,
        req: Request<B>,
    ) -> Response<Body> {
        let url = {
            // The registry takes a scoped name with its slash encoded.
            let encoded = name.replacen('/', "%2f", 1);
            let q = url
                .split_once('?')
                .map(|(_, q)| format!("?{q}"))
                .unwrap_or_default();
            format!("{}{encoded}{q}", self.npm)
        };
        let wants_abbreviated = req
            .headers()
            .get(header::ACCEPT)
            .and_then(|a| a.to_str().ok())
            .is_some_and(|a| a.contains(NPM_ABBREVIATED));
        let cutoff = self.cutoff(Ecosystem::Npm, name);
        // The abbreviated form has no publish times: the cooldown needs the
        // full one.
        let accept = if wants_abbreviated && cutoff.is_none() {
            NPM_ABBREVIATED
        } else {
            "application/json"
        };
        let (status, headers, body) = match self.fetch(&req, &url, accept).await {
            Ok(r) => r,
            Err(e) => return upstream_error(e),
        };
        if status != StatusCode::OK {
            return passed(status, &headers, body);
        }
        let Ok(mut doc) = serde_json::from_slice::<Value>(&body) else {
            return text(StatusCode::BAD_GATEWAY, "the registry's answer isn't JSON");
        };
        let versions: Vec<String> = doc
            .get("versions")
            .and_then(|v| v.as_object())
            .map(|v| v.keys().cloned().collect())
            .unwrap_or_default();
        let refs: Vec<&str> = versions.iter().map(String::as_str).collect();
        let (malware, every) = match self.malware(machine, Ecosystem::Npm, name, &refs).await {
            Ok(m) => m,
            Err(r) => return refuse_npm(machine, name, r),
        };
        let malware = if every.is_empty() {
            malware
        } else {
            versions
                .iter()
                .map(|v| (v.clone(), every.clone()))
                .collect()
        };
        let removed = npm::filter(&mut doc, &malware, cutoff);
        for (v, reason) in &removed {
            tracing::info!(%machine, ecosystem = "npm", package = name, version = v, reason, "left out");
        }
        if !removed.is_empty()
            && doc
                .get("versions")
                .and_then(|v| v.as_object())
                .is_some_and(|v| v.is_empty())
        {
            let why: Vec<String> = removed.iter().map(|(v, r)| format!("{v}: {r}")).collect();
            return json_response(
                StatusCode::NOT_FOUND,
                &json!({"error": format!("{name}: every version is held back by the package firewall ({})", why.join("; "))}),
            );
        }
        npm::rewrite_tarballs(&mut doc, &self.npm, &format!("https://{host}/"));
        let (doc, ctype) = if wants_abbreviated {
            if accept == NPM_ABBREVIATED {
                (doc, NPM_ABBREVIATED)
            } else {
                (npm::abbreviate(&doc), NPM_ABBREVIATED)
            }
        } else {
            (doc, "application/json")
        };
        let mut resp = json_response(StatusCode::OK, &doc);
        set(&mut resp, header::CONTENT_TYPE, ctype);
        if let Some(cc) = headers.get(header::CACHE_CONTROL) {
            resp.headers_mut().insert(header::CACHE_CONTROL, cc.clone());
        }
        head_only(&req, resp)
    }

    async fn pypi_index<B>(
        &self,
        machine: Uuid,
        project: &str,
        url: &str,
        req: Request<B>,
    ) -> Response<Body> {
        let accept = format!("{PYPI_JSON}, text/html;q=0.1");
        let (status, headers, body) = match self.fetch(&req, url, &accept).await {
            Ok(r) => r,
            Err(e) => return upstream_error(e),
        };
        if status != StatusCode::OK {
            return passed(status, &headers, body);
        }
        let ctype = headers
            .get(header::CONTENT_TYPE)
            .and_then(|c| c.to_str().ok())
            .unwrap_or("");
        let html = !ctype.contains("json");
        let mut doc = if html {
            let files = pypi::parse_html(&String::from_utf8_lossy(&body));
            json!({"meta": {"api-version": "1.0"}, "name": pypi::normalize(project), "files": files})
        } else {
            match serde_json::from_slice::<Value>(&body) {
                Ok(d) => d,
                Err(_) => return text(StatusCode::BAD_GATEWAY, "the index's answer isn't JSON"),
            }
        };
        let versions = pypi::versions(&doc);
        let refs: Vec<&str> = versions.iter().map(String::as_str).collect();
        let name = pypi::normalize(project);
        let (malware, every) = match self.malware(machine, Ecosystem::PyPI, &name, &refs).await {
            Ok(m) => m,
            Err(r) => return refuse_pypi(machine, &name, r),
        };
        let cutoff = self.cutoff(Ecosystem::PyPI, &name);
        if html && cutoff.is_some() {
            tracing::info!(%machine, ecosystem = "PyPI", package = name, "no upload times upstream: no cooldown");
        }
        let removed = pypi::filter(&mut doc, &malware, &every, cutoff);
        for (v, reason) in &removed {
            tracing::info!(%machine, ecosystem = "PyPI", package = name, version = v, reason, "left out");
        }
        if let Ok(base) = url::Url::parse(url) {
            pypi::rewrite_urls(
                &mut doc,
                &base,
                &self.pypi_files,
                "https://files.pythonhosted.org/",
            );
        }
        let wants_json = req
            .headers()
            .get(header::ACCEPT)
            .and_then(|a| a.to_str().ok())
            .is_some_and(|a| a.contains(PYPI_JSON));
        let mut resp = if wants_json {
            let mut r = json_response(StatusCode::OK, &doc);
            set(&mut r, header::CONTENT_TYPE, PYPI_JSON);
            r
        } else {
            let mut r = Response::new(Body::from(pypi::render_html(&doc, project)));
            set(&mut r, header::CONTENT_TYPE, "text/html; charset=utf-8");
            r
        };
        set(&mut resp, header::VARY, "Accept");
        head_only(&req, resp)
    }

    /// Upstream's answer to a GET of `url`, read whole, for filtering.
    async fn fetch<B>(
        &self,
        req: &Request<B>,
        url: &str,
        accept: &str,
    ) -> anyhow::Result<(StatusCode, HeaderMap, Bytes)> {
        let mut headers = forwarded(req.headers());
        for h in [
            header::IF_NONE_MATCH,
            header::IF_MODIFIED_SINCE,
            header::RANGE,
        ] {
            headers.remove(h);
        }
        headers.insert(header::ACCEPT, HeaderValue::from_str(accept)?);
        let mut resp = self.http.get(url).headers(headers).send().await?;
        let status = resp.status();
        let headers = resp.headers().clone();
        let mut body = Vec::new();
        while let Some(chunk) = resp.chunk().await? {
            body.extend_from_slice(&chunk);
            anyhow::ensure!(body.len() <= MAX_METADATA, "the document is over 256 MiB");
        }
        Ok((status, headers, body.into()))
    }

    /// The request passed on to `url`, and upstream's answer passed back as
    /// it comes.
    async fn forward<B>(&self, req: Request<B>, url: &str) -> Response<Body>
    where
        B: hyper::body::Body<Data = Bytes> + Send + Sync + 'static,
        B::Error: Into<Box<dyn std::error::Error + Send + Sync>>,
    {
        let (parts, body) = req.into_parts();
        let mut headers = forwarded(&parts.headers);
        if let Some(ae) = parts.headers.get(header::ACCEPT_ENCODING) {
            headers.insert(header::ACCEPT_ENCODING, ae.clone());
        }
        let mut out = self.raw.request(parts.method.clone(), url).headers(headers);
        if !matches!(parts.method, Method::GET | Method::HEAD) {
            out = out.body(reqwest::Body::wrap(body));
        }
        let resp = match out.send().await {
            Ok(r) => r,
            Err(e) => return upstream_error(e.into()),
        };
        let mut back = Response::builder().status(resp.status());
        for (k, v) in resp.headers() {
            if !hop_by_hop(k) && k != header::SET_COOKIE {
                back = back.header(k, v);
            }
        }
        let body = if parts.method == Method::HEAD {
            Body::empty()
        } else {
            Body::from_stream(resp.bytes_stream())
        };
        back.body(body)
            .unwrap_or_else(|_| text(StatusCode::BAD_GATEWAY, "bad upstream answer"))
    }
}

fn hop_by_hop(name: &HeaderName) -> bool {
    matches!(
        name.as_str(),
        "connection"
            | "keep-alive"
            | "proxy-authenticate"
            | "proxy-authorization"
            | "proxy-connection"
            | "te"
            | "trailer"
            | "transfer-encoding"
            | "upgrade"
    )
}

/// What of a machine's request headers goes upstream: not hop-by-hop ones,
/// `host`, cookies, or the body's framing (set again by the client).
fn forwarded(from: &HeaderMap) -> HeaderMap {
    let mut out = HeaderMap::new();
    for (k, v) in from {
        if hop_by_hop(k)
            || matches!(
                k.as_str(),
                "host" | "cookie" | "accept-encoding" | "content-length"
            )
        {
            continue;
        }
        out.append(k.clone(), v.clone());
    }
    out
}

fn set(resp: &mut Response<Body>, name: HeaderName, value: &'static str) {
    resp.headers_mut()
        .insert(name, HeaderValue::from_static(value));
}

fn text(status: StatusCode, msg: &str) -> Response<Body> {
    let mut r = Response::new(Body::from(format!("{msg}\n")));
    *r.status_mut() = status;
    set(&mut r, header::CONTENT_TYPE, "text/plain; charset=utf-8");
    r
}

fn json_response(status: StatusCode, v: &Value) -> Response<Body> {
    let mut r = Response::new(Body::from(serde_json::to_vec(v).unwrap_or_default()));
    *r.status_mut() = status;
    set(&mut r, header::CONTENT_TYPE, "application/json");
    r
}

fn passed(status: StatusCode, headers: &HeaderMap, body: Bytes) -> Response<Body> {
    let mut r = Response::new(Body::from(body));
    *r.status_mut() = status;
    if let Some(c) = headers.get(header::CONTENT_TYPE) {
        r.headers_mut().insert(header::CONTENT_TYPE, c.clone());
    }
    r
}

fn head_only<B>(req: &Request<B>, resp: Response<Body>) -> Response<Body> {
    if req.method() != Method::HEAD {
        return resp;
    }
    let (parts, _) = resp.into_parts();
    Response::from_parts(parts, Body::empty())
}

fn upstream_error(e: anyhow::Error) -> Response<Body> {
    tracing::warn!(error = format!("{e:#}"), "registry upstream");
    text(StatusCode::BAD_GATEWAY, &format!("upstream: {e:#}"))
}

fn refusal(machine: Uuid, eco: &str, what: &str, r: Refusal) -> (StatusCode, String) {
    match r {
        Refusal::Malware(ids) => {
            let ids = ids.join(", ");
            tracing::warn!(%machine, ecosystem = eco, package = what, reason = format!("malware: {ids}"), "refused");
            (
                StatusCode::FORBIDDEN,
                format!("{what} is malware ({ids}); the package firewall refused it"),
            )
        }
        Refusal::Unchecked(e) => {
            tracing::warn!(%machine, ecosystem = eco, package = what, reason = "osv unavailable", error = e, "refused");
            (
                StatusCode::SERVICE_UNAVAILABLE,
                format!("{what}: the package firewall couldn't reach OSV to check it ({e})"),
            )
        }
    }
}

fn refuse_npm(machine: Uuid, what: &str, r: Refusal) -> Response<Body> {
    let (status, msg) = refusal(machine, "npm", what, r);
    json_response(status, &json!({ "error": msg }))
}

fn refuse_pypi(machine: Uuid, what: &str, r: Refusal) -> Response<Body> {
    let (status, msg) = refusal(machine, "PyPI", what, r);
    text(status, &msg)
}

#[cfg(test)]
mod tests;
