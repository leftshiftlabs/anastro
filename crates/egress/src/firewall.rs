//! The package firewall: a request a machine sent to a registry's host,
//! answered from upstream with what OSV reports as malware, and what's
//! newer than the cooldown, left out (`docs/package-firewall.md`).

use std::collections::{HashMap, HashSet};
use std::num::NonZeroUsize;
use std::sync::Mutex;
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
use crate::{cargo, gems, golang, maven, npm, pypi};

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

    /// Allow, and log, what can't be checked because OSV can't be reached,
    /// rather than refuse it (503).
    #[arg(long, env = "ANASTRO_PACKAGE_FAIL_OPEN", default_value_t = false, action = clap::ArgAction::Set)]
    pub fail_open: bool,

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

    /// crates.io's sparse index.
    #[arg(
        long,
        env = "ANASTRO_CRATES_INDEX_UPSTREAM",
        default_value = "https://index.crates.io/"
    )]
    pub crates_index_upstream: String,

    /// Where crates.io's downloads are.
    #[arg(
        long,
        env = "ANASTRO_CRATES_UPSTREAM",
        default_value = "https://static.crates.io/"
    )]
    pub crates_upstream: String,

    #[arg(
        long,
        env = "ANASTRO_GO_UPSTREAM",
        default_value = "https://proxy.golang.org/"
    )]
    pub go_upstream: String,

    #[arg(
        long,
        env = "ANASTRO_RUBYGEMS_UPSTREAM",
        default_value = "https://rubygems.org/"
    )]
    pub rubygems_upstream: String,

    /// A Maven repository's root, where `com/...` starts.
    #[arg(
        long,
        env = "ANASTRO_MAVEN_UPSTREAM",
        default_value = "https://repo.maven.apache.org/maven2/"
    )]
    pub maven_upstream: String,

    #[arg(long, env = "ANASTRO_OSV_URL", default_value = "https://api.osv.dev/")]
    pub osv: String,
}

/// Go and Maven versions whose publish time is looked up, newest first, for
/// the cooldown: a list's newest are what an install picks.
const TIMED: usize = 20;

/// The largest metadata document read to filter.
const MAX_METADATA: usize = 256 << 20;
const OSV_TIMEOUT: Duration = Duration::from_secs(10);

const NPM_ABBREVIATED: &str = "application/vnd.npm.install-v1+json";
const PYPI_JSON: &str = "application/vnd.pypi.simple.v1+json";

pub struct Firewall {
    cooldown: Option<Duration>,
    exempt: Vec<String>,
    fail_open: bool,
    npm: String,
    pypi: String,
    pypi_files: String,
    crates_index: String,
    crates: String,
    go: String,
    rubygems: String,
    maven: String,
    /// Publish times looked up (Go's `.info`, a POM's `Last-Modified`), by
    /// URL: they don't change.
    times: Mutex<lru::LruCache<String, Option<OffsetDateTime>>>,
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
        let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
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
            fail_open: args.fail_open,
            npm: base("npm upstream", &args.npm_upstream)?,
            pypi: base("PyPI upstream", &args.pypi_upstream)?,
            pypi_files: base("PyPI files upstream", &args.pypi_files_upstream)?,
            crates_index: base("crates.io index upstream", &args.crates_index_upstream)?,
            crates: base("crates.io upstream", &args.crates_upstream)?,
            go: base("Go upstream", &args.go_upstream)?,
            rubygems: base("RubyGems upstream", &args.rubygems_upstream)?,
            maven: base("Maven upstream", &args.maven_upstream)?,
            times: Mutex::new(lru::LruCache::new(
                NonZeroUsize::new(100_000).expect("nonzero"),
            )),
            raw,
            http,
            osv: Osv::new(osv_http, url::Url::parse(&base("OSV", &args.osv)?)?),
        })
    }

    /// When versions published after this are held back for `name`.
    fn cutoff(&self, eco: Ecosystem, name: &str) -> Option<OffsetDateTime> {
        let cooldown = self.cooldown?;
        let name = eco.normalize(name);
        let exempt = self.exempt.iter().any(|e| match e.strip_suffix('*') {
            Some(prefix) => name.starts_with(&match eco {
                Ecosystem::PyPI => prefix.to_ascii_lowercase(),
                _ => eco.normalize(prefix),
            }),
            None => eco.normalize(e) == name,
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
            Err(e) if !self.fail_open => Err(Refusal::Unchecked(format!("{e:#}"))),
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
            Err(e) if !self.fail_open => Err(Refusal::Unchecked(format!("{e:#}"))),
            Err(e) => {
                tracing::warn!(%machine, ecosystem = eco.osv(), package = name, error = format!("{e:#}"), "OSV unavailable: allowed unchecked");
                Ok((HashMap::new(), report.every().to_vec()))
            }
        }
    }

    /// A download of `name` `version`: refused if it's malware, or can't be
    /// checked.
    async fn download(
        &self,
        machine: Uuid,
        eco: Ecosystem,
        name: &str,
        version: &str,
    ) -> Result<(), Refusal> {
        let (m, every) = self.malware(machine, eco, name, &[version]).await?;
        if let Some(ids) = m
            .get(version)
            .cloned()
            .or_else(|| (!every.is_empty()).then_some(every))
        {
            return Err(Refusal::Malware(ids));
        }
        self.log_vulns(machine, eco, name, version).await;
        Ok(())
    }

    /// Which of `versions` are malware: each, with the IDs.
    async fn malware_of(
        &self,
        machine: Uuid,
        eco: Ecosystem,
        name: &str,
        versions: &[String],
    ) -> Result<HashMap<String, Vec<String>>, Refusal> {
        let refs: Vec<&str> = versions.iter().map(String::as_str).collect();
        let (malware, every) = self.malware(machine, eco, name, &refs).await?;
        Ok(if every.is_empty() {
            malware
        } else {
            versions
                .iter()
                .map(|v| (v.clone(), every.clone()))
                .collect()
        })
    }

    /// When the document at `url` was published: a Go `.info`'s `Time`, or
    /// (`head`) the file's `Last-Modified`.
    async fn published(&self, url: String, head: bool) -> Option<OffsetDateTime> {
        if let Some(t) = self.times.lock().expect("times").get(&url) {
            return *t;
        }
        let t = if head {
            let r = self.http.head(&url).send().await.ok()?;
            if !r.status().is_success() {
                return None;
            }
            r.headers()
                .get(header::LAST_MODIFIED)
                .and_then(|v| v.to_str().ok())
                .and_then(|v| httpdate::parse_http_date(v).ok())
                .map(OffsetDateTime::from)
        } else {
            let r = self.http.get(&url).send().await.ok()?;
            if !r.status().is_success() {
                return None;
            }
            golang::info_time(&r.bytes().await.ok()?)
        };
        self.times.lock().expect("times").put(url, t);
        t
    }

    /// Of `newest_first`, those published after `cutoff`: looked up until
    /// one isn't, or [`TIMED`] were.
    async fn held_back(
        &self,
        newest_first: &[String],
        skip: &HashMap<String, Vec<String>>,
        cutoff: OffsetDateTime,
        head: bool,
        url: impl Fn(&str) -> String,
    ) -> Vec<String> {
        let mut out = Vec::new();
        for v in newest_first
            .iter()
            .filter(|v| !skip.contains_key(*v))
            .take(TIMED)
        {
            match self.published(url(v), head).await {
                Some(t) if t > cutoff => out.push(v.clone()),
                _ => break,
            }
        }
        out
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
                                    return refuse_npm(
                                        machine,
                                        &name,
                                        version.as_deref(),
                                        Refusal::Malware(ids),
                                    );
                                }
                            }
                            Err(r) => return refuse_npm(machine, &name, version.as_deref(), r),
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
                                    &project,
                                    Some(&version),
                                    Refusal::Malware(ids),
                                );
                            }
                        }
                        Err(r) => return refuse_pypi(machine, &project, Some(&version), r),
                    }
                    self.log_vulns(machine, Ecosystem::PyPI, &project, &version)
                        .await;
                }
                self.forward(req, &url).await
            }
            "index.crates.io" => {
                let url = format!("{}{rest}{query}", self.crates_index);
                match cargo::index_name(&path) {
                    Some(name) if read => self.cargo_index(machine, name, &url, req).await,
                    _ => self.forward(req, &url).await,
                }
            }
            "static.crates.io" => {
                let url = format!("{}{rest}{query}", self.crates);
                if read
                    && let Some((name, version)) = cargo::crate_file(&path)
                    && let Err(r) = self
                        .download(machine, Ecosystem::Crates, &name, &version)
                        .await
                {
                    return refuse_text(machine, Ecosystem::Crates, &name, Some(&version), r);
                }
                self.forward(req, &url).await
            }
            "proxy.golang.org" => {
                let url = format!("{}{rest}{query}", self.go);
                match golang::parse(&path) {
                    golang::Path::List { module } if read => {
                        self.go_list(machine, &module, &url, req).await
                    }
                    golang::Path::Version { module, version } if read => {
                        if let Err(r) = self
                            .download(
                                machine,
                                Ecosystem::Go,
                                &module,
                                golang::osv_version(&version),
                            )
                            .await
                        {
                            return refuse_text(machine, Ecosystem::Go, &module, Some(&version), r);
                        }
                        self.forward(req, &url).await
                    }
                    golang::Path::Latest { module } if read => {
                        self.go_latest(machine, &module, &url, req).await
                    }
                    _ => self.forward(req, &url).await,
                }
            }
            "rubygems.org" | "index.rubygems.org" => {
                let url = format!("{}{rest}{query}", self.rubygems);
                if read && let Some(name) = gems::info_name(&path) {
                    return self.gems_info(machine, name, &url, req).await;
                }
                if read
                    && let Some((name, version)) = gems::gem_file(&path)
                    && let Err(r) = self
                        .download(machine, Ecosystem::RubyGems, &name, &version)
                        .await
                {
                    return refuse_text(machine, Ecosystem::RubyGems, &name, Some(&version), r);
                }
                self.forward(req, &url).await
            }
            "repo.maven.apache.org" | "repo1.maven.org" => {
                let Some(sub) = rest.strip_prefix("maven2/") else {
                    return self
                        .forward(req, &format!("https://{host}/{rest}{query}"))
                        .await;
                };
                let url = format!("{}{sub}{query}", self.maven);
                match maven::parse(sub) {
                    maven::Path::Metadata {
                        group,
                        artifact,
                        checksum,
                    } if read => {
                        self.maven_metadata(machine, &group, &artifact, checksum, &url, req)
                            .await
                    }
                    maven::Path::File {
                        group,
                        artifact,
                        version,
                    } if read => {
                        let name = format!("{group}:{artifact}");
                        if let Err(r) = self
                            .download(machine, Ecosystem::Maven, &name, &version)
                            .await
                        {
                            return refuse_text(
                                machine,
                                Ecosystem::Maven,
                                &name,
                                Some(&version),
                                r,
                            );
                        }
                        self.forward(req, &url).await
                    }
                    _ => self.forward(req, &url).await,
                }
            }
            _ => text(StatusCode::MISDIRECTED_REQUEST, "not a registry"),
        }
    }

    async fn cargo_index<B>(
        &self,
        machine: Uuid,
        name: &str,
        url: &str,
        req: Request<B>,
    ) -> Response<Body>
    where
        B: hyper::body::Body<Data = Bytes> + Send + Sync + 'static,
        B::Error: Into<Box<dyn std::error::Error + Send + Sync>>,
    {
        let (status, headers, body) = match self.fetch(&req, url, "*/*").await {
            Ok(r) => r,
            Err(e) => return upstream_error(e),
        };
        if status != StatusCode::OK {
            return passed(status, &headers, body);
        }
        let text = String::from_utf8_lossy(&body);
        let (published, versions) = cargo::versions(&text);
        let name = published.unwrap_or_else(|| name.to_owned());
        let malware = match self
            .malware_of(machine, Ecosystem::Crates, &name, &versions)
            .await
        {
            Ok(m) => m,
            Err(r) => return refuse_text(machine, Ecosystem::Crates, &name, None, r),
        };
        let cutoff = self.cutoff(Ecosystem::Crates, &name);
        let (out, changed) = cargo::filter(&text, &malware, cutoff);
        if changed.is_empty() {
            return self.forward(req, url).await;
        }
        for (v, reason) in &changed {
            left_out(machine, Ecosystem::Crates, &name, v, reason);
        }
        filtered(&req, &headers, out, "text/plain; charset=utf-8")
    }

    async fn go_list<B>(
        &self,
        machine: Uuid,
        module: &str,
        url: &str,
        req: Request<B>,
    ) -> Response<Body> {
        let (status, headers, body) = match self.fetch(&req, url, "*/*").await {
            Ok(r) => r,
            Err(e) => return upstream_error(e),
        };
        if status != StatusCode::OK {
            return passed(status, &headers, body);
        }
        let versions = golang::versions(&String::from_utf8_lossy(&body));
        let osv: Vec<String> = versions
            .iter()
            .map(|v| golang::osv_version(v).to_owned())
            .collect();
        let found = match self.malware_of(machine, Ecosystem::Go, module, &osv).await {
            Ok(m) => m,
            Err(r) => return refuse_text(machine, Ecosystem::Go, module, None, r),
        };
        let mut removed: Vec<(String, String)> = versions
            .iter()
            .filter_map(|v| {
                found
                    .get(golang::osv_version(v))
                    .map(|ids| (v.clone(), format!("malware: {}", ids.join(", "))))
            })
            .collect();
        if let Some(cutoff) = self.cutoff(Ecosystem::Go, module) {
            let skip: HashMap<String, Vec<String>> = removed
                .iter()
                .map(|(v, _)| (v.clone(), Vec::new()))
                .collect();
            let base = url.trim_end_matches("list");
            let held = self
                .held_back(
                    &golang::newest_first(&versions),
                    &skip,
                    cutoff,
                    false,
                    |v| format!("{base}{}.info", golang::escape(v)),
                )
                .await;
            removed.extend(held.into_iter().map(|v| (v, "cooldown".to_owned())));
        }
        for (v, reason) in &removed {
            left_out(machine, Ecosystem::Go, module, v, reason);
        }
        let gone: HashSet<&String> = removed.iter().map(|(v, _)| v).collect();
        let out: String = versions
            .iter()
            .filter(|v| !gone.contains(v))
            .map(|v| format!("{v}\n"))
            .collect();
        filtered(&req, &headers, out, "text/plain; charset=utf-8")
    }

    /// `@latest`, which Go asks for when the list has no release: refused
    /// (not a 404, which would send Go around the firewall) if it's malware
    /// or inside the cooldown.
    async fn go_latest<B>(
        &self,
        machine: Uuid,
        module: &str,
        url: &str,
        req: Request<B>,
    ) -> Response<Body> {
        let (status, headers, body) = match self.fetch(&req, url, "*/*").await {
            Ok(r) => r,
            Err(e) => return upstream_error(e),
        };
        let version = serde_json::from_slice::<Value>(&body)
            .ok()
            .and_then(|v| v.get("Version")?.as_str().map(str::to_owned));
        let (true, Some(version)) = (status == StatusCode::OK, version) else {
            return passed(status, &headers, body);
        };
        let what = format!("{module}@{version}");
        if let Err(r) = self
            .download(
                machine,
                Ecosystem::Go,
                module,
                golang::osv_version(&version),
            )
            .await
        {
            return refuse_text(machine, Ecosystem::Go, module, Some(&version), r);
        }
        if let (Some(cutoff), Some(t)) =
            (self.cutoff(Ecosystem::Go, module), golang::info_time(&body))
            && t > cutoff
        {
            tracing::info!(%machine, ecosystem = "Go", package = module, version, reason = "cooldown", "left out");
            return text(
                StatusCode::FORBIDDEN,
                &format!("{what} is newer than the package firewall's cooldown"),
            );
        }
        head_only(&req, passed(status, &headers, body))
    }

    async fn gems_info<B>(
        &self,
        machine: Uuid,
        name: &str,
        url: &str,
        req: Request<B>,
    ) -> Response<Body>
    where
        B: hyper::body::Body<Data = Bytes> + Send + Sync + 'static,
        B::Error: Into<Box<dyn std::error::Error + Send + Sync>>,
    {
        let (status, headers, body) = match self.fetch(&req, url, "*/*").await {
            Ok(r) => r,
            Err(e) => return upstream_error(e),
        };
        if status != StatusCode::OK {
            return passed(status, &headers, body);
        }
        let text = String::from_utf8_lossy(&body);
        let versions = gems::versions(&text);
        let malware = match self
            .malware_of(machine, Ecosystem::RubyGems, name, &versions)
            .await
        {
            Ok(m) => m,
            Err(r) => return refuse_text(machine, Ecosystem::RubyGems, name, None, r),
        };
        let cutoff = self.cutoff(Ecosystem::RubyGems, name);
        // Unchanged, it's passed on as it is: its checksum, ETag and ranges
        // as Bundler expects.
        let Some((out, removed)) = gems::filter(&text, &malware, cutoff) else {
            return self.forward(req, url).await;
        };
        for (v, reason) in &removed {
            left_out(machine, Ecosystem::RubyGems, name, v, reason);
        }
        filtered(&req, &headers, out, "text/plain; charset=utf-8")
    }

    async fn maven_metadata<B>(
        &self,
        machine: Uuid,
        group: &str,
        artifact: &str,
        checksum: Option<maven::Checksum>,
        url: &str,
        req: Request<B>,
    ) -> Response<Body>
    where
        B: hyper::body::Body<Data = Bytes> + Send + Sync + 'static,
        B::Error: Into<Box<dyn std::error::Error + Send + Sync>>,
    {
        let doc_url = match url.find("maven-metadata.xml") {
            Some(i) => format!("{}maven-metadata.xml", &url[..i]),
            None => return self.forward(req, url).await,
        };
        let (status, headers, body) = match self.fetch(&req, &doc_url, "*/*").await {
            Ok(r) => r,
            Err(e) => return upstream_error(e),
        };
        if status != StatusCode::OK {
            return match checksum {
                None => passed(status, &headers, body),
                Some(_) => self.forward(req, url).await,
            };
        }
        let xml = String::from_utf8_lossy(&body);
        let versions = maven::versions(&xml);
        let name = format!("{group}:{artifact}");
        let malware = match self
            .malware_of(machine, Ecosystem::Maven, &name, &versions)
            .await
        {
            Ok(m) => m,
            Err(r) => return refuse_text(machine, Ecosystem::Maven, &name, None, r),
        };
        let mut removed: Vec<(String, String)> = versions
            .iter()
            .filter_map(|v| {
                malware
                    .get(v)
                    .map(|ids| (v.clone(), format!("malware: {}", ids.join(", "))))
            })
            .collect();
        if let Some(cutoff) = self.cutoff(Ecosystem::Maven, &name) {
            let dir = doc_url.trim_end_matches("maven-metadata.xml").to_owned();
            let newest: Vec<String> = versions.iter().rev().cloned().collect();
            let held = self
                .held_back(&newest, &malware, cutoff, true, |v| {
                    format!("{dir}{v}/{artifact}-{v}.pom")
                })
                .await;
            removed.extend(held.into_iter().map(|v| (v, "cooldown".to_owned())));
        }
        if removed.is_empty() {
            return self.forward(req, url).await;
        }
        if checksum.is_none() {
            for (v, reason) in &removed {
                left_out(machine, Ecosystem::Maven, &name, v, reason);
            }
        }
        let gone: HashSet<String> = removed.into_iter().map(|(v, _)| v).collect();
        let out = maven::filter(&xml, &gone);
        match checksum {
            None => filtered(&req, &headers, out, "text/xml"),
            Some(c) => match maven::checksum(c, out.as_bytes()) {
                Some(sum) => filtered(&req, &headers, sum, "text/plain"),
                None => text(StatusCode::NOT_FOUND, "no MD5 of filtered metadata"),
            },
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
            Err(r) => return refuse_npm(machine, name, None, r),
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
            left_out(machine, Ecosystem::Npm, name, v, reason);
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
            Err(r) => return refuse_pypi(machine, &name, None, r),
        };
        let cutoff = self.cutoff(Ecosystem::PyPI, &name);
        if html && cutoff.is_some() {
            tracing::info!(%machine, ecosystem = "PyPI", package = name, "no upload times upstream: no cooldown");
        }
        let removed = pypi::filter(&mut doc, &malware, &every, cutoff);
        for (v, reason) in &removed {
            left_out(machine, Ecosystem::PyPI, &name, v, reason);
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

/// A package and version as its ecosystem writes them.
fn what(eco: Ecosystem, name: &str, version: Option<&str>) -> String {
    match (eco, version) {
        (_, None) => name.to_owned(),
        (Ecosystem::Npm | Ecosystem::Go, Some(v)) => format!("{name}@{v}"),
        (Ecosystem::Maven, Some(v)) => format!("{name}:{v}"),
        (_, Some(v)) => format!("{name} {v}"),
    }
}

fn report(
    machine: Uuid,
    eco: Ecosystem,
    name: &str,
    version: Option<&str>,
    action: &str,
    reason: &str,
    ids: Vec<String>,
) {
    crate::report::send(crate::report::PackageRefusal {
        machine,
        ecosystem: eco.osv().to_owned(),
        package: name.to_owned(),
        version: version.map(str::to_owned),
        action: action.to_owned(),
        reason: reason.to_owned(),
        ids,
        at: OffsetDateTime::now_utc(),
    });
}

/// A version left out of metadata: logged, and told the host agent if it's
/// malware (the cooldown's are routine).
fn left_out(machine: Uuid, eco: Ecosystem, name: &str, version: &str, reason: &str) {
    tracing::info!(%machine, ecosystem = eco.osv(), package = name, version, reason, "left out");
    if let Some(ids) = reason.strip_prefix("malware: ") {
        let ids = ids.split(", ").map(str::to_owned).collect();
        report(
            machine,
            eco,
            name,
            Some(version),
            "left_out",
            "malware",
            ids,
        );
    }
}

fn refusal(
    machine: Uuid,
    eco: Ecosystem,
    name: &str,
    version: Option<&str>,
    r: Refusal,
) -> (StatusCode, String) {
    let what = what(eco, name, version);
    match r {
        Refusal::Malware(ids) => {
            let joined = ids.join(", ");
            tracing::warn!(%machine, ecosystem = eco.osv(), package = what, reason = format!("malware: {joined}"), "refused");
            report(machine, eco, name, version, "refused", "malware", ids);
            (
                StatusCode::FORBIDDEN,
                format!("{what} is malware ({joined}); the package firewall refused it"),
            )
        }
        Refusal::Unchecked(e) => {
            tracing::warn!(%machine, ecosystem = eco.osv(), package = what, reason = "osv unavailable", error = e, "refused");
            report(
                machine,
                eco,
                name,
                version,
                "refused",
                "unchecked",
                Vec::new(),
            );
            (
                StatusCode::SERVICE_UNAVAILABLE,
                format!("{what}: the package firewall couldn't reach OSV to check it ({e})"),
            )
        }
    }
}

fn refuse_npm(machine: Uuid, name: &str, version: Option<&str>, r: Refusal) -> Response<Body> {
    let (status, msg) = refusal(machine, Ecosystem::Npm, name, version, r);
    json_response(status, &json!({ "error": msg }))
}

fn refuse_text(
    machine: Uuid,
    eco: Ecosystem,
    name: &str,
    version: Option<&str>,
    r: Refusal,
) -> Response<Body> {
    let (status, msg) = refusal(machine, eco, name, version, r);
    text(status, &msg)
}

/// A document the firewall changed: upstream's `Cache-Control` kept, not
/// its validators or digests, which were of what it sent.
fn filtered<B>(
    req: &Request<B>,
    upstream: &HeaderMap,
    body: String,
    ctype: &'static str,
) -> Response<Body> {
    let mut r = Response::new(Body::from(body));
    set(&mut r, header::CONTENT_TYPE, ctype);
    if let Some(cc) = upstream.get(header::CACHE_CONTROL) {
        r.headers_mut().insert(header::CACHE_CONTROL, cc.clone());
    }
    head_only(req, r)
}

fn refuse_pypi(machine: Uuid, name: &str, version: Option<&str>, r: Refusal) -> Response<Body> {
    refuse_text(machine, Ecosystem::PyPI, name, version, r)
}

#[cfg(test)]
mod tests;
