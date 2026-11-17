//! npm's registry: what a path asks for, and a packument with versions left
//! out (§7.1 of the spec).

use std::collections::HashMap;

use serde_json::{Map, Value};
use time::OffsetDateTime;

#[derive(Debug, PartialEq, Eq)]
pub enum Path {
    /// `/{name}`, `/@scope%2f{name}`, `/@scope/{name}`.
    Metadata { name: String },
    /// `/{name}/-/{file}.tgz`; the version, if the file name gives it.
    Tarball {
        name: String,
        version: Option<String>,
    },
    /// Anything else (`/-/v1/search`, a version's own document): passed on.
    Other,
}

/// A path's segments are never `.` or `..` (decoded or not), and it has no
/// backslash or NUL: it stays under the upstream's own.
pub fn safe(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    !path.contains('\\')
        && !path.contains('\0')
        && !lower.contains("%2e")
        && !lower.contains("%5c")
        && !lower.contains("%00")
        && path.split('/').all(|s| s != "." && s != "..")
}

fn name_ok(name: &str) -> bool {
    let plain = |s: &str| {
        !s.is_empty()
            && s.len() <= 214
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-._~".contains(&b))
    };
    match name.strip_prefix('@') {
        Some(scoped) => scoped
            .split_once('/')
            .is_some_and(|(s, n)| plain(s) && plain(n)),
        None => plain(name),
    }
}

pub fn parse(path: &str) -> Path {
    let p = path.trim_start_matches('/');
    if p.starts_with("-/") || p.is_empty() {
        return Path::Other;
    }
    let decoded = p
        .replace("%2f", "/")
        .replace("%2F", "/")
        .replace("%40", "@");
    if let Some((name, file)) = decoded.split_once("/-/") {
        if !name_ok(name) || file.contains('/') {
            return Path::Other;
        }
        let base = name.rsplit('/').next().unwrap_or(name);
        let version = file
            .strip_suffix(".tgz")
            .and_then(|f| f.strip_prefix(base))
            .and_then(|f| f.strip_prefix('-'))
            .filter(|v| !v.is_empty())
            .map(str::to_owned);
        if !file.ends_with(".tgz") {
            return Path::Other;
        }
        return Path::Tarball {
            name: name.to_owned(),
            version,
        };
    }
    if name_ok(&decoded) {
        Path::Metadata { name: decoded }
    } else {
        Path::Other
    }
}

/// The version a removed `latest` moves to: the highest release below it,
/// else the highest release, else the highest of any.
fn latest(versions: &Map<String, Value>, removed: &str) -> Option<String> {
    let parsed: Vec<(semver::Version, &String)> = versions
        .keys()
        .filter_map(|k| semver::Version::parse(k).ok().map(|v| (v, k)))
        .collect();
    let old = semver::Version::parse(removed).ok();
    let release = |v: &&(semver::Version, &String)| v.0.pre.is_empty();
    parsed
        .iter()
        .filter(release)
        .filter(|v| old.as_ref().is_none_or(|o| v.0 < *o))
        .max_by(|a, b| a.0.cmp(&b.0))
        .or_else(|| parsed.iter().filter(release).max_by(|a, b| a.0.cmp(&b.0)))
        .or_else(|| parsed.iter().max_by(|a, b| a.0.cmp(&b.0)))
        .map(|v| v.1.clone())
        .or_else(|| versions.keys().next().cloned())
}

/// Leaves out of `doc` the versions `malware` names and, with `cutoff`,
/// those published after it, fixing up `dist-tags`. What was left out,
/// with why.
pub fn filter(
    doc: &mut Value,
    malware: &HashMap<String, Vec<String>>,
    cutoff: Option<OffsetDateTime>,
) -> Vec<(String, String)> {
    let published = |v: &str| {
        doc.get("time")
            .and_then(|t| t.get(v))
            .and_then(|t| t.as_str())
            .and_then(|t| {
                OffsetDateTime::parse(t, &time::format_description::well_known::Rfc3339).ok()
            })
    };
    let mut removed = Vec::new();
    if let Some(versions) = doc.get("versions").and_then(|v| v.as_object()) {
        for v in versions.keys() {
            if let Some(ids) = malware.get(v) {
                removed.push((v.clone(), format!("malware: {}", ids.join(", "))));
            } else if let (Some(cutoff), Some(at)) = (cutoff, published(v))
                && at > cutoff
            {
                removed.push((v.clone(), "cooldown".to_owned()));
            }
        }
    }
    if removed.is_empty() {
        return removed;
    }
    if let Some(versions) = doc.get_mut("versions").and_then(|v| v.as_object_mut()) {
        for (v, _) in &removed {
            versions.remove(v);
        }
    }
    if let Some(time) = doc.get_mut("time").and_then(|v| v.as_object_mut()) {
        for (v, _) in &removed {
            time.remove(v);
        }
    }
    let versions = doc
        .get("versions")
        .and_then(|v| v.as_object())
        .cloned()
        .unwrap_or_default();
    if let Some(tags) = doc.get_mut("dist-tags").and_then(|v| v.as_object_mut()) {
        let gone: Vec<(String, String)> = tags
            .iter()
            .filter_map(|(t, v)| {
                let v = v.as_str()?;
                (!versions.contains_key(v)).then(|| (t.clone(), v.to_owned()))
            })
            .collect();
        for (tag, was) in gone {
            match (tag == "latest").then(|| latest(&versions, &was)).flatten() {
                Some(to) => {
                    tags.insert(tag, Value::String(to));
                }
                None => {
                    tags.remove(&tag);
                }
            }
        }
    }
    removed
}

/// Each `dist.tarball` under `from` is moved under `to`.
pub fn rewrite_tarballs(doc: &mut Value, from: &str, to: &str) {
    let Some(versions) = doc.get_mut("versions").and_then(|v| v.as_object_mut()) else {
        return;
    };
    for v in versions.values_mut() {
        if let Some(t) = v.pointer_mut("/dist/tarball")
            && let Some(rest) = t.as_str().and_then(|s| s.strip_prefix(from))
        {
            *t = Value::String(format!("{to}{rest}"));
        }
    }
}

const TOP: &[&str] = &["name", "dist-tags", "versions", "modified"];
const VERSION: &[&str] = &[
    "name",
    "version",
    "deprecated",
    "dependencies",
    "optionalDependencies",
    "devDependencies",
    "peerDependencies",
    "peerDependenciesMeta",
    "bundleDependencies",
    "bin",
    "directories",
    "dist",
    "engines",
    "cpu",
    "os",
    "libc",
    "_hasShrinkwrap",
    "hasInstallScript",
];

/// The abbreviated form (`application/vnd.npm.install-v1+json`) of a full
/// document.
pub fn abbreviate(doc: &Value) -> Value {
    let mut out = Map::new();
    for k in TOP {
        if let Some(v) = doc.get(*k) {
            out.insert((*k).to_owned(), v.clone());
        }
    }
    if !out.contains_key("modified")
        && let Some(m) = doc.pointer("/time/modified")
    {
        out.insert("modified".into(), m.clone());
    }
    if let Some(versions) = doc.get("versions").and_then(|v| v.as_object()) {
        let trimmed: Map<String, Value> = versions
            .iter()
            .map(|(k, v)| {
                let mut m = Map::new();
                for f in VERSION {
                    if let Some(x) = v.get(*f) {
                        m.insert((*f).to_owned(), x.clone());
                    }
                }
                if !m.contains_key("hasInstallScript")
                    && v.pointer("/scripts").is_some_and(|s| {
                        ["preinstall", "install", "postinstall"]
                            .iter()
                            .any(|k| s.get(*k).is_some())
                    })
                {
                    m.insert("hasInstallScript".into(), Value::Bool(true));
                }
                (k.clone(), Value::Object(m))
            })
            .collect();
        out.insert("versions".into(), Value::Object(trimmed));
    }
    Value::Object(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn paths() {
        let meta = |n: &str| Path::Metadata { name: n.into() };
        assert_eq!(parse("/lodash"), meta("lodash"));
        assert_eq!(parse("/@types%2fnode"), meta("@types/node"));
        assert_eq!(parse("/@types%2Fnode"), meta("@types/node"));
        assert_eq!(parse("/@types/node"), meta("@types/node"));
        assert_eq!(
            parse("/lodash/-/lodash-4.17.21.tgz"),
            Path::Tarball {
                name: "lodash".into(),
                version: Some("4.17.21".into())
            }
        );
        assert_eq!(
            parse("/@types/node/-/node-20.1.0-beta.1.tgz"),
            Path::Tarball {
                name: "@types/node".into(),
                version: Some("20.1.0-beta.1".into())
            }
        );
        assert_eq!(
            parse("/lodash/-/other-1.0.0.tgz"),
            Path::Tarball {
                name: "lodash".into(),
                version: None
            }
        );
        assert_eq!(parse("/-/v1/search"), Path::Other);
        assert_eq!(parse("/-/npm/v1/security/advisories/bulk"), Path::Other);
        assert_eq!(parse("/lodash/4.17.21"), Path::Other);
        assert_eq!(parse("/"), Path::Other);
        assert!(safe("/lodash/-/lodash-1.0.0.tgz"));
        for bad in ["/../x", "/a/./b", "/%2e%2e/x", "/a\\b", "/a%5cb", "/a\0"] {
            assert!(!safe(bad), "{bad}");
        }
    }

    fn doc() -> Value {
        json!({
            "name": "pkg",
            "dist-tags": {"latest": "2.0.0", "next": "3.0.0-rc.1", "old": "1.0.0"},
            "versions": {
                "1.0.0": {"name": "pkg", "version": "1.0.0", "dist": {"tarball": "https://registry.npmjs.org/pkg/-/pkg-1.0.0.tgz"}, "readme": "x"},
                "1.1.0": {"name": "pkg", "version": "1.1.0", "dist": {"tarball": "https://registry.npmjs.org/pkg/-/pkg-1.1.0.tgz"}, "scripts": {"postinstall": "node x"}},
                "2.0.0": {"name": "pkg", "version": "2.0.0", "dist": {"tarball": "https://registry.npmjs.org/pkg/-/pkg-2.0.0.tgz"}},
                "3.0.0-rc.1": {"name": "pkg", "version": "3.0.0-rc.1", "dist": {"tarball": "https://elsewhere.example/pkg-3.tgz"}}
            },
            "time": {
                "modified": "2025-06-02T00:00:00.000Z",
                "1.0.0": "2024-01-01T00:00:00.000Z",
                "1.1.0": "2024-06-01T00:00:00.000Z",
                "2.0.0": "2025-06-01T12:00:00.000Z",
                "3.0.0-rc.1": "2025-06-01T13:00:00.000Z"
            }
        })
    }

    #[test]
    fn malware_and_new_versions_are_left_out() {
        let mut d = doc();
        let malware = HashMap::from([("1.0.0".to_owned(), vec!["MAL-1".to_owned()])]);
        let cutoff = OffsetDateTime::parse(
            "2025-06-01T00:00:00Z",
            &time::format_description::well_known::Rfc3339,
        )
        .unwrap();
        let mut removed = filter(&mut d, &malware, Some(cutoff));
        removed.sort();
        assert_eq!(
            removed,
            [
                ("1.0.0".to_owned(), "malware: MAL-1".to_owned()),
                ("2.0.0".to_owned(), "cooldown".to_owned()),
                ("3.0.0-rc.1".to_owned(), "cooldown".to_owned()),
            ]
        );
        assert_eq!(
            d["versions"]
                .as_object()
                .unwrap()
                .keys()
                .collect::<Vec<_>>(),
            ["1.1.0"]
        );
        assert_eq!(d["dist-tags"], json!({"latest": "1.1.0"}));
        assert!(d["time"].get("2.0.0").is_none());
        assert!(d["time"].get("modified").is_some());

        // Nothing to leave out: untouched.
        let mut d = doc();
        assert!(filter(&mut d, &HashMap::new(), None).is_empty());
        assert_eq!(d, doc());
    }

    #[test]
    fn tarballs_and_the_abbreviated_form() {
        let mut d = doc();
        rewrite_tarballs(
            &mut d,
            "https://vendor.example/npm/",
            "https://registry.npmjs.org/",
        );
        assert_eq!(
            d["versions"]["1.0.0"]["dist"]["tarball"],
            "https://registry.npmjs.org/pkg/-/pkg-1.0.0.tgz"
        );
        let mut d = json!({"versions": {"1.0.0": {"dist": {"tarball": "https://vendor.example/npm/pkg/-/pkg-1.0.0.tgz"}}}});
        rewrite_tarballs(
            &mut d,
            "https://vendor.example/npm/",
            "https://registry.npmjs.org/",
        );
        assert_eq!(
            d["versions"]["1.0.0"]["dist"]["tarball"],
            "https://registry.npmjs.org/pkg/-/pkg-1.0.0.tgz"
        );

        let a = abbreviate(&doc());
        assert_eq!(a["modified"], "2025-06-02T00:00:00.000Z");
        assert!(a.get("time").is_none());
        assert!(a["versions"]["1.0.0"].get("readme").is_none());
        assert_eq!(a["versions"]["1.1.0"]["hasInstallScript"], true);
        assert_eq!(
            a["versions"]["2.0.0"]["dist"],
            doc()["versions"]["2.0.0"]["dist"]
        );
    }
}
