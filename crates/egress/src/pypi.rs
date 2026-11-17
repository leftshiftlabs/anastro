//! PyPI's simple index (PEP 503, 691, 700): project names, the version a
//! file is of, and a project's page with files left out (§7.2 of the spec).

use std::collections::{BTreeMap, HashMap};

use serde_json::{Map, Value, json};
use time::OffsetDateTime;

/// PEP 503: lowercase, with runs of `-`, `_` and `.` as one `-`.
pub fn normalize(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    let mut sep = false;
    for c in name.chars() {
        if matches!(c, '-' | '_' | '.') {
            sep = true;
        } else {
            if sep && !out.is_empty() {
                out.push('-');
            }
            sep = false;
            out.extend(c.to_lowercase());
        }
    }
    out
}

/// The project (normalized) and version a distribution's file name gives.
pub fn file_version(filename: &str) -> Option<(String, String)> {
    let f = filename.strip_suffix(".metadata").unwrap_or(filename);
    if let Some(stem) = f.strip_suffix(".whl").or_else(|| f.strip_suffix(".egg")) {
        let mut parts = stem.split('-');
        let (name, version) = (parts.next()?, parts.next()?);
        return (!name.is_empty() && !version.is_empty())
            .then(|| (normalize(name), version.to_owned()));
    }
    let stem = [".tar.gz", ".tar.bz2", ".tar.xz", ".tgz", ".zip", ".tar"]
        .iter()
        .find_map(|s| f.strip_suffix(s))?;
    let (name, version) = stem.rsplit_once('-')?;
    (!name.is_empty() && !version.is_empty()).then(|| (normalize(name), version.to_owned()))
}

/// `/simple/{project}/`'s project, as asked.
pub fn index_project(path: &str) -> Option<&str> {
    let p = path.strip_prefix("/simple/")?;
    let p = p.strip_suffix('/').unwrap_or(p);
    (!p.is_empty()
        && !p.contains('/')
        && p.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-._".contains(&b)))
    .then_some(p)
}

/// Upstream HTML's anchors as PEP 691 files.
pub fn parse_html(html: &str) -> Vec<Value> {
    let mut files = Vec::new();
    let lower = html.to_ascii_lowercase();
    let mut at = 0;
    while let Some(i) = lower[at..].find("<a ") {
        let start = at + i + 3;
        let Some(close) = lower[start..].find('>') else {
            break;
        };
        let attrs = &html[start..start + close];
        let text_start = start + close + 1;
        let Some(end) = lower[text_start..].find("</a>") else {
            break;
        };
        let text = unescape(html[text_start..text_start + end].trim());
        at = text_start + end + 4;
        let attrs = attributes(attrs);
        let Some(href) = attrs.get("href") else {
            continue;
        };
        let (url, frag) = href.split_once('#').unwrap_or((href, ""));
        let mut hashes = Map::new();
        if let Some((alg, hex)) = frag.split_once('=') {
            hashes.insert(alg.to_owned(), Value::String(hex.to_owned()));
        }
        let mut f = json!({"filename": text, "url": url, "hashes": hashes});
        if let Some(rp) = attrs.get("data-requires-python") {
            f["requires-python"] = Value::String(rp.clone());
        }
        if let Some(y) = attrs.get("data-yanked") {
            f["yanked"] = if y.is_empty() {
                Value::Bool(true)
            } else {
                Value::String(y.clone())
            };
        }
        for (attr, key) in [
            ("data-core-metadata", "core-metadata"),
            ("data-dist-info-metadata", "dist-info-metadata"),
        ] {
            if let Some(m) = attrs.get(attr) {
                f[key] = match m.split_once('=') {
                    Some((alg, hex)) => json!({ alg: hex }),
                    None => Value::Bool(true),
                };
            }
        }
        files.push(f);
    }
    files
}

fn attributes(s: &str) -> HashMap<String, String> {
    let mut out = HashMap::new();
    let b = s.as_bytes();
    let mut i = 0;
    while i < b.len() {
        while i < b.len() && b[i].is_ascii_whitespace() {
            i += 1;
        }
        let k0 = i;
        while i < b.len() && !b[i].is_ascii_whitespace() && b[i] != b'=' && b[i] != b'/' {
            i += 1;
        }
        let key = s[k0..i].to_ascii_lowercase();
        if i < b.len() && b[i] == b'=' {
            i += 1;
            let (v0, v1);
            if i < b.len() && (b[i] == b'"' || b[i] == b'\'') {
                let q = b[i];
                i += 1;
                v0 = i;
                while i < b.len() && b[i] != q {
                    i += 1;
                }
                v1 = i;
                i += 1;
            } else {
                v0 = i;
                while i < b.len() && !b[i].is_ascii_whitespace() {
                    i += 1;
                }
                v1 = i;
            }
            out.insert(key, unescape(&s[v0..v1.min(s.len())]));
        } else if !key.is_empty() {
            out.insert(key, String::new());
        } else {
            i += 1;
        }
    }
    out
}

fn unescape(s: &str) -> String {
    s.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&#x27;", "'")
        .replace("&amp;", "&")
}

fn escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// Leaves out of a PEP 691 document the files of versions `malware` says
/// are malware (with `every`, all of them) and, with `cutoff`, of versions
/// first uploaded after it. What was left out, by version, with why.
pub fn filter(
    doc: &mut Value,
    malware: &HashMap<String, Vec<String>>,
    every: &[String],
    cutoff: Option<OffsetDateTime>,
) -> Vec<(String, String)> {
    let Some(files) = doc.get("files").and_then(|f| f.as_array()) else {
        return Vec::new();
    };
    let version = |f: &Value| {
        f.get("filename")
            .and_then(|n| n.as_str())
            .and_then(file_version)
            .map(|(_, v)| v)
    };
    let mut first: HashMap<String, OffsetDateTime> = HashMap::new();
    for f in files {
        let (Some(v), Some(at)) = (
            version(f),
            f.get("upload-time").and_then(|t| t.as_str()).and_then(|t| {
                OffsetDateTime::parse(t, &time::format_description::well_known::Rfc3339).ok()
            }),
        ) else {
            continue;
        };
        first
            .entry(v)
            .and_modify(|e| *e = (*e).min(at))
            .or_insert(at);
    }
    let mut removed: BTreeMap<String, String> = BTreeMap::new();
    let why = |v: Option<&str>| -> Option<String> {
        if !every.is_empty() {
            return Some(format!("malware: {}", every.join(", ")));
        }
        let v = v?;
        if let Some(ids) = malware.get(v) {
            return Some(format!("malware: {}", ids.join(", ")));
        }
        if let (Some(cutoff), Some(at)) = (cutoff, first.get(v))
            && *at > cutoff
        {
            return Some("cooldown".to_owned());
        }
        None
    };
    let kept: Vec<Value> = files
        .iter()
        .filter(|f| {
            let v = version(f);
            match why(v.as_deref()) {
                Some(reason) => {
                    removed.insert(v.unwrap_or_else(|| "?".into()), reason);
                    false
                }
                None => true,
            }
        })
        .cloned()
        .collect();
    doc["files"] = Value::Array(kept);
    if let Some(versions) = doc.get_mut("versions").and_then(|v| v.as_array_mut()) {
        versions
            .retain(|v| v.as_str().is_none_or(|v| !removed.contains_key(v)) && every.is_empty());
    }
    removed.into_iter().collect()
}

/// Every file's URL, resolved against `base`; those under `from` are moved
/// under `to`.
pub fn rewrite_urls(doc: &mut Value, base: &url::Url, from: &str, to: &str) {
    let Some(files) = doc.get_mut("files").and_then(|f| f.as_array_mut()) else {
        return;
    };
    for f in files {
        let Some(u) = f.get("url").and_then(|u| u.as_str()) else {
            continue;
        };
        let Ok(abs) = base.join(u) else {
            continue;
        };
        let abs = abs.to_string();
        let new = match abs.strip_prefix(from) {
            Some(rest) => format!("{to}{rest}"),
            None => abs,
        };
        f["url"] = Value::String(new);
    }
}

/// The versions in a document's files, for OSV.
pub fn versions(doc: &Value) -> Vec<String> {
    let mut out: Vec<String> = doc
        .get("files")
        .and_then(|f| f.as_array())
        .into_iter()
        .flatten()
        .filter_map(|f| f.get("filename").and_then(|n| n.as_str()))
        .filter_map(file_version)
        .map(|(_, v)| v)
        .collect();
    out.sort();
    out.dedup();
    out
}

/// The PEP 503 HTML page of a PEP 691 document.
pub fn render_html(doc: &Value, project: &str) -> String {
    let name = escape(doc.get("name").and_then(|n| n.as_str()).unwrap_or(project));
    let mut out = format!(
        "<!DOCTYPE html>\n<html>\n<head>\n<meta name=\"pypi:repository-version\" content=\"1.1\">\n<title>Links for {name}</title>\n</head>\n<body>\n<h1>Links for {name}</h1>\n"
    );
    for f in doc
        .get("files")
        .and_then(|f| f.as_array())
        .into_iter()
        .flatten()
    {
        let (Some(filename), Some(url)) = (
            f.get("filename").and_then(|v| v.as_str()),
            f.get("url").and_then(|v| v.as_str()),
        ) else {
            continue;
        };
        let mut href = url.to_owned();
        if let Some(h) = f.get("hashes").and_then(|h| h.as_object()) {
            let pick = h.get_key_value("sha256").or_else(|| h.iter().next());
            if let Some((alg, hex)) = pick
                && let Some(hex) = hex.as_str()
            {
                href.push_str(&format!("#{alg}={hex}"));
            }
        }
        out.push_str(&format!("<a href=\"{}\"", escape(&href)));
        if let Some(rp) = f.get("requires-python").and_then(|v| v.as_str()) {
            out.push_str(&format!(" data-requires-python=\"{}\"", escape(rp)));
        }
        match f.get("yanked") {
            Some(Value::Bool(true)) => out.push_str(" data-yanked=\"\""),
            Some(Value::String(r)) => out.push_str(&format!(" data-yanked=\"{}\"", escape(r))),
            _ => {}
        }
        let meta = f
            .get("core-metadata")
            .or_else(|| f.get("dist-info-metadata"));
        let meta = match meta {
            Some(Value::Bool(true)) => Some("true".to_owned()),
            Some(Value::Object(h)) => h
                .iter()
                .next()
                .and_then(|(alg, hex)| hex.as_str().map(|hex| format!("{alg}={hex}"))),
            _ => None,
        };
        if let Some(m) = meta {
            let m = escape(&m);
            out.push_str(&format!(
                " data-core-metadata=\"{m}\" data-dist-info-metadata=\"{m}\""
            ));
        }
        out.push_str(&format!(">{}</a><br />\n", escape(filename)));
    }
    out.push_str("</body>\n</html>\n");
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_and_versions() {
        assert_eq!(normalize("Foo.Bar__baz-Qux"), "foo-bar-baz-qux");
        assert_eq!(normalize("requests"), "requests");
        assert_eq!(
            file_version("numpy-2.1.0-cp312-cp312-manylinux_2_17_x86_64.whl"),
            Some(("numpy".into(), "2.1.0".into()))
        );
        assert_eq!(
            file_version("python-dateutil-2.8.2.tar.gz"),
            Some(("python-dateutil".into(), "2.8.2".into()))
        );
        assert_eq!(
            file_version("Django-5.0.zip"),
            Some(("django".into(), "5.0".into()))
        );
        assert_eq!(
            file_version("requests-2.32.0-py3-none-any.whl.metadata"),
            Some(("requests".into(), "2.32.0".into()))
        );
        assert_eq!(file_version("README.txt"), None);
        assert_eq!(index_project("/simple/Requests/"), Some("Requests"));
        assert_eq!(index_project("/simple/requests"), Some("requests"));
        assert_eq!(index_project("/simple/"), None);
        assert_eq!(index_project("/simple/a/b/"), None);
        assert_eq!(index_project("/pypi/requests/json"), None);
    }

    fn doc() -> Value {
        json!({
            "meta": {"api-version": "1.1"},
            "name": "pkg",
            "versions": ["1.0", "1.1", "2.0"],
            "files": [
                {"filename": "pkg-1.0.tar.gz", "url": "https://files.pythonhosted.org/packages/aa/pkg-1.0.tar.gz", "hashes": {"sha256": "a1"}, "upload-time": "2024-01-01T00:00:00Z"},
                {"filename": "pkg-1.1-py3-none-any.whl", "url": "../../packages/bb/pkg-1.1-py3-none-any.whl", "hashes": {"sha256": "b2"}, "upload-time": "2024-02-01T00:00:00Z", "requires-python": ">=3.8", "core-metadata": {"sha256": "m1"}},
                {"filename": "pkg-2.0-py3-none-any.whl", "url": "https://files.pythonhosted.org/packages/cc/pkg-2.0-py3-none-any.whl", "hashes": {"sha256": "c3"}, "upload-time": "2025-06-01T12:00:00Z", "yanked": "broken"}
            ]
        })
    }

    #[test]
    fn files_are_left_out() {
        let mut d = doc();
        let malware = HashMap::from([("1.0".to_owned(), vec!["MAL-2".to_owned()])]);
        let cutoff = OffsetDateTime::parse(
            "2025-06-01T00:00:00Z",
            &time::format_description::well_known::Rfc3339,
        )
        .ok();
        let removed = filter(&mut d, &malware, &[], cutoff);
        assert_eq!(
            removed,
            [
                ("1.0".to_owned(), "malware: MAL-2".to_owned()),
                ("2.0".to_owned(), "cooldown".to_owned())
            ]
        );
        assert_eq!(d["files"].as_array().unwrap().len(), 1);
        assert_eq!(d["versions"], json!(["1.1"]));

        let mut d = doc();
        let removed = filter(&mut d, &HashMap::new(), &["MAL-9".to_owned()], None);
        assert_eq!(removed.len(), 3);
        assert!(d["files"].as_array().unwrap().is_empty());
    }

    #[test]
    fn urls_and_html() {
        let mut d = doc();
        let base = url::Url::parse("https://vendor.example/pypi/simple/pkg/").unwrap();
        rewrite_urls(
            &mut d,
            &base,
            "https://vendor.example/pypi/",
            "https://files.pythonhosted.org/",
        );
        assert_eq!(
            d["files"][1]["url"],
            "https://files.pythonhosted.org/packages/bb/pkg-1.1-py3-none-any.whl"
        );
        assert_eq!(
            d["files"][0]["url"],
            "https://files.pythonhosted.org/packages/aa/pkg-1.0.tar.gz"
        );

        let html = render_html(&d, "pkg");
        assert!(html.contains("<a href=\"https://files.pythonhosted.org/packages/bb/pkg-1.1-py3-none-any.whl#sha256=b2\" data-requires-python=\"&gt;=3.8\" data-core-metadata=\"sha256=m1\""), "{html}");
        assert!(html.contains("data-yanked=\"broken\">pkg-2.0-py3-none-any.whl</a>"));

        // And back.
        let files = parse_html(&html);
        assert_eq!(files.len(), 3);
        assert_eq!(files[1]["filename"], "pkg-1.1-py3-none-any.whl");
        assert_eq!(files[1]["hashes"]["sha256"], "b2");
        assert_eq!(files[1]["requires-python"], ">=3.8");
        assert_eq!(files[1]["core-metadata"]["sha256"], "m1");
        assert_eq!(files[2]["yanked"], "broken");
        assert!(files[0].get("yanked").is_none());
    }
}
