//! Which versions of a package OSV reports as malware (§5 of the spec).
//!
//! A record is malware if it isn't withdrawn and its ID or an alias starts
//! with `MAL-` (the OpenSSF malicious-packages records), or it's tagged
//! CWE-506 (GitHub's older malware advisories, which have no `MAL-` record).
//! Its versions are those it lists; a record whose only event is
//! `introduced: "0"` marks every version; any other range is OSV's to
//! evaluate, by `querybatch`.

use std::collections::{HashMap, HashSet};
use std::num::NonZeroUsize;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::Context;
use serde::Deserialize;
use serde_json::json;
use tokio::sync::OnceCell;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Ecosystem {
    Npm,
    PyPI,
    Crates,
    Go,
    RubyGems,
    Maven,
}

impl Ecosystem {
    pub fn osv(self) -> &'static str {
        match self {
            Self::Npm => "npm",
            Self::PyPI => "PyPI",
            Self::Crates => "crates.io",
            Self::Go => "Go",
            Self::RubyGems => "RubyGems",
            Self::Maven => "Maven",
        }
    }

    /// A name as compared: PyPI's normalized, crates.io's case and `-`/`_`
    /// folded, the rest as they are.
    pub fn normalize(self, name: &str) -> String {
        match self {
            Self::PyPI => crate::pypi::normalize(name),
            Self::Crates => name.to_ascii_lowercase().replace('_', "-"),
            _ => name.to_owned(),
        }
    }
}

/// How long a package's records are kept: how long a newly reported
/// version may still be served.
const TTL: Duration = Duration::from_secs(300);
const CACHED: usize = 50_000;

#[derive(Deserialize)]
struct QueryResponse {
    #[serde(default)]
    vulns: Vec<Record>,
    #[serde(default)]
    next_page_token: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Record {
    pub id: String,
    #[serde(default)]
    pub aliases: Vec<String>,
    #[serde(default)]
    pub withdrawn: Option<String>,
    #[serde(default)]
    pub database_specific: Option<serde_json::Value>,
    #[serde(default)]
    pub affected: Vec<Affected>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Affected {
    #[serde(default)]
    pub package: Option<Package>,
    #[serde(default)]
    pub versions: Vec<String>,
    #[serde(default)]
    pub ranges: Vec<Range>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Package {
    pub name: String,
    pub ecosystem: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Range {
    #[serde(default)]
    pub events: Vec<serde_json::Value>,
}

impl Record {
    pub fn malware(&self) -> bool {
        if self.withdrawn.is_some() {
            return false;
        }
        self.id.starts_with("MAL-")
            || self.aliases.iter().any(|a| a.starts_with("MAL-"))
            || self
                .database_specific
                .as_ref()
                .and_then(|d| d.get("cwe_ids"))
                .and_then(|c| c.as_array())
                .is_some_and(|c| c.iter().any(|c| c.as_str() == Some("CWE-506")))
    }
}

/// What OSV says of one package.
#[derive(Debug, Default)]
pub struct Report {
    /// Malware records naming versions: version to IDs.
    listed: HashMap<String, Vec<String>>,
    /// Malware records for every version.
    every: Vec<String>,
    /// Malware records with ranges for OSV to evaluate.
    ranged: HashSet<String>,
    /// Other records naming versions, logged only.
    vulns: HashMap<String, Vec<String>>,
    /// Ranged results so far: version to IDs.
    evaluated: Mutex<HashMap<String, Vec<String>>>,
}

impl Report {
    pub fn from_records(eco: Ecosystem, name: &str, records: &[Record]) -> Self {
        let mut r = Self::default();
        for rec in records {
            let malware = rec.malware();
            for a in &rec.affected {
                if let Some(p) = &a.package
                    && (p.ecosystem != eco.osv() || !same_name(eco, &p.name, name))
                {
                    continue;
                }
                let into = if malware { &mut r.listed } else { &mut r.vulns };
                for v in &a.versions {
                    into.entry(v.clone()).or_default().push(rec.id.clone());
                }
                if !malware {
                    continue;
                }
                let whole = !a.ranges.is_empty()
                    && a.ranges.iter().all(|range| {
                        range.events.len() == 1
                            && range.events[0].get("introduced").and_then(|v| v.as_str())
                                == Some("0")
                    });
                if whole {
                    r.every.push(rec.id.clone());
                } else if a.versions.is_empty() && !a.ranges.is_empty() {
                    r.ranged.insert(rec.id.clone());
                }
            }
        }
        for ids in r.listed.values_mut().chain(r.vulns.values_mut()) {
            ids.sort();
            ids.dedup();
        }
        r.every.sort();
        r.every.dedup();
        r
    }

    /// Malware records for every version.
    pub fn every(&self) -> &[String] {
        &self.every
    }

    /// Vulnerability (not malware) IDs naming `version`.
    pub fn vulns(&self, version: &str) -> &[String] {
        self.vulns.get(version).map_or(&[], Vec::as_slice)
    }
}

fn same_name(eco: Ecosystem, a: &str, b: &str) -> bool {
    eco.normalize(a) == eco.normalize(b)
}

type Key = (Ecosystem, String);
type Cell = Arc<OnceCell<Result<Arc<Report>, String>>>;

pub struct Osv {
    http: reqwest::Client,
    base: url::Url,
    cache: Mutex<lru::LruCache<Key, (Instant, Cell)>>,
}

impl Osv {
    pub fn new(http: reqwest::Client, base: url::Url) -> Self {
        Self {
            http,
            base,
            cache: Mutex::new(lru::LruCache::new(
                NonZeroUsize::new(CACHED).expect("nonzero"),
            )),
        }
    }

    /// The package's report, from the cache or OSV. Lookups of the same
    /// package at once share one call; a failed one isn't kept.
    pub async fn report(&self, eco: Ecosystem, name: &str) -> anyhow::Result<Arc<Report>> {
        let key = (eco, name.to_owned());
        let cell = {
            let mut cache = self.cache.lock().expect("cache");
            match cache.get(&key) {
                Some((at, cell)) if at.elapsed() < TTL => cell.clone(),
                _ => {
                    let cell: Cell = Arc::default();
                    cache.put(key.clone(), (Instant::now(), cell.clone()));
                    cell
                }
            }
        };
        let got = cell
            .get_or_init(|| async {
                self.fetch(eco, name)
                    .await
                    .map(Arc::new)
                    .map_err(|e| format!("{e:#}"))
            })
            .await
            .clone();
        if got.is_err() {
            let mut cache = self.cache.lock().expect("cache");
            if cache.peek(&key).is_some_and(|(_, c)| Arc::ptr_eq(c, &cell)) {
                cache.pop(&key);
            }
        }
        got.map_err(anyhow::Error::msg)
    }

    async fn fetch(&self, eco: Ecosystem, name: &str) -> anyhow::Result<Report> {
        let url = self.base.join("v1/query")?;
        let mut records = Vec::new();
        let mut page: Option<String> = None;
        for _ in 0..50 {
            let mut body = json!({"package": {"name": name, "ecosystem": eco.osv()}});
            if let Some(p) = &page {
                body["page_token"] = json!(p);
            }
            let resp: QueryResponse = self
                .http
                .post(url.clone())
                .json(&body)
                .send()
                .await
                .context("asking OSV")?
                .error_for_status()
                .context("asking OSV")?
                .json()
                .await
                .context("OSV's answer")?;
            records.extend(resp.vulns);
            match resp.next_page_token {
                Some(t) if !t.is_empty() => page = Some(t),
                _ => break,
            }
        }
        Ok(Report::from_records(eco, name, &records))
    }

    /// Which of `versions` are malware, with the records' IDs.
    pub async fn malware(
        &self,
        eco: Ecosystem,
        name: &str,
        report: &Report,
        versions: &[&str],
    ) -> anyhow::Result<HashMap<String, Vec<String>>> {
        let mut out = HashMap::new();
        for v in versions {
            let mut ids: Vec<String> = report.every.clone();
            if let Some(l) = report.listed.get(*v) {
                ids.extend(l.iter().cloned());
            }
            if !ids.is_empty() {
                ids.sort();
                ids.dedup();
                out.insert((*v).to_owned(), ids);
            }
        }
        if report.ranged.is_empty() {
            return Ok(out);
        }
        let ask: Vec<&str> = {
            let done = report.evaluated.lock().expect("evaluated");
            versions
                .iter()
                .copied()
                .filter(|v| !done.contains_key(*v))
                .collect()
        };
        let url = self.base.join("v1/querybatch")?;
        for chunk in ask.chunks(1000) {
            let queries: Vec<_> = chunk
                .iter()
                .map(|v| json!({"package": {"name": name, "ecosystem": eco.osv()}, "version": v}))
                .collect();
            #[derive(Deserialize)]
            struct Batch {
                results: Vec<BatchResult>,
            }
            #[derive(Deserialize)]
            struct BatchResult {
                #[serde(default)]
                vulns: Vec<Id>,
            }
            #[derive(Deserialize)]
            struct Id {
                id: String,
            }
            let batch: Batch = self
                .http
                .post(url.clone())
                .json(&json!({ "queries": queries }))
                .send()
                .await
                .context("asking OSV")?
                .error_for_status()
                .context("asking OSV")?
                .json()
                .await
                .context("OSV's answer")?;
            let mut done = report.evaluated.lock().expect("evaluated");
            for (v, r) in chunk.iter().zip(batch.results) {
                let ids: Vec<String> = r
                    .vulns
                    .into_iter()
                    .map(|i| i.id)
                    .filter(|id| report.ranged.contains(id))
                    .collect();
                done.insert((*v).to_owned(), ids);
            }
        }
        let done = report.evaluated.lock().expect("evaluated");
        for v in versions {
            if let Some(ids) = done.get(*v).filter(|ids| !ids.is_empty()) {
                let e = out.entry((*v).to_owned()).or_default();
                e.extend(ids.iter().cloned());
                e.sort();
                e.dedup();
            }
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn records(v: serde_json::Value) -> Vec<Record> {
        serde_json::from_value(v).unwrap()
    }

    #[test]
    fn what_counts_as_malware() {
        let recs = records(json!([
            {"id": "MAL-2025-1", "affected": [{"package": {"name": "evil", "ecosystem": "npm"}, "versions": ["1.0.1"]}]},
            {"id": "GHSA-aaaa", "aliases": ["MAL-2025-2"], "affected": [{"package": {"name": "evil", "ecosystem": "npm"}, "versions": ["1.0.2"]}]},
            {"id": "GHSA-bbbb", "database_specific": {"cwe_ids": ["CWE-506"]}, "affected": [{"package": {"name": "evil", "ecosystem": "npm"}, "versions": ["1.0.3"]}]},
            {"id": "MAL-2025-3", "withdrawn": "2025-01-01T00:00:00Z", "affected": [{"package": {"name": "evil", "ecosystem": "npm"}, "versions": ["1.0.4"]}]},
            {"id": "GHSA-cccc", "affected": [{"package": {"name": "evil", "ecosystem": "npm"}, "versions": ["1.0.5"]}]},
            {"id": "MAL-2025-4", "affected": [{"package": {"name": "other", "ecosystem": "npm"}, "versions": ["1.0.6"]}]},
            {"id": "MAL-2025-5", "affected": [{"package": {"name": "evil", "ecosystem": "npm"}, "ranges": [{"type": "SEMVER", "events": [{"introduced": "2.0.0"}, {"fixed": "2.0.3"}]}]}]}
        ]));
        let r = Report::from_records(Ecosystem::Npm, "evil", &recs);
        assert_eq!(r.listed["1.0.1"], ["MAL-2025-1"]);
        assert_eq!(r.listed["1.0.2"], ["GHSA-aaaa"]);
        assert_eq!(r.listed["1.0.3"], ["GHSA-bbbb"]);
        assert!(!r.listed.contains_key("1.0.4"), "withdrawn");
        assert!(!r.listed.contains_key("1.0.5"), "a vulnerability");
        assert_eq!(r.vulns("1.0.5"), ["GHSA-cccc"]);
        assert!(!r.listed.contains_key("1.0.6"), "another package");
        assert!(r.every.is_empty());
        assert_eq!(r.ranged, HashSet::from(["MAL-2025-5".to_owned()]));
    }

    #[test]
    fn a_whole_package_and_pypi_names() {
        let recs = records(json!([
            {"id": "MAL-2024-9", "affected": [{"package": {"name": "Evil_Pkg", "ecosystem": "PyPI"}, "ranges": [{"type": "ECOSYSTEM", "events": [{"introduced": "0"}]}]}]}
        ]));
        let r = Report::from_records(Ecosystem::PyPI, "evil-pkg", &recs);
        assert_eq!(r.every, ["MAL-2024-9"]);
        assert!(r.ranged.is_empty());
    }
}
