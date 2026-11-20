//! crates.io: the sparse index (`index.crates.io`, one JSON line per
//! version) and the downloads (`static.crates.io`).
//!
//! A version inside the cooldown is marked yanked rather than left out: a
//! new resolution skips it, as it would a removed one, but a `Cargo.lock`
//! that already has it still builds. Malware is left out.

use std::collections::HashMap;

use serde_json::Value;
use time::OffsetDateTime;

fn name_ok(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// The crate an index path is for: `1/{n}`, `2/{n}`, `3/{a}/{n}`,
/// `{ab}/{cd}/{n}`, lowercase, as Cargo asks.
pub fn index_name(path: &str) -> Option<&str> {
    let parts: Vec<&str> = path.trim_start_matches('/').split('/').collect();
    let name = *parts.last()?;
    if !name_ok(name) || name.bytes().any(|b| b.is_ascii_uppercase()) {
        return None;
    }
    let want: Vec<String> = match name.len() {
        1 => vec!["1".into()],
        2 => vec!["2".into()],
        3 => vec!["3".into(), name[..1].into()],
        _ => vec![name[..2].into(), name[2..4].into()],
    };
    (parts[..parts.len() - 1] == want).then_some(name)
}

/// A download, `crates/{name}/{name}-{version}.crate`: its name and version.
pub fn crate_file(path: &str) -> Option<(String, String)> {
    let rest = path.trim_start_matches('/').strip_prefix("crates/")?;
    let (name, file) = rest.split_once('/')?;
    let version = file
        .strip_suffix(".crate")?
        .strip_prefix(name)?
        .strip_prefix('-')?;
    (name_ok(name) && !version.is_empty() && !version.contains('/'))
        .then(|| (name.to_owned(), version.to_owned()))
}

/// The index file's entries.
fn entries(body: &str) -> Vec<Value> {
    body.lines()
        .filter_map(|l| serde_json::from_str(l).ok())
        .collect()
}

/// Its versions, and the crate's name as published.
pub fn versions(body: &str) -> (Option<String>, Vec<String>) {
    let all = entries(body);
    let name = all
        .iter()
        .find_map(|e| e.get("name").and_then(Value::as_str))
        .map(str::to_owned);
    let versions = all
        .iter()
        .filter_map(|e| e.get("vers").and_then(Value::as_str))
        .map(str::to_owned)
        .collect();
    (name, versions)
}

/// The index file with `malware` left out and, with `cutoff`, versions
/// published after it yanked. What changed, with why.
pub fn filter(
    body: &str,
    malware: &HashMap<String, Vec<String>>,
    cutoff: Option<OffsetDateTime>,
) -> (String, Vec<(String, String)>) {
    let mut out = String::with_capacity(body.len());
    let mut changed = Vec::new();
    for line in body.lines() {
        let Ok(mut e) = serde_json::from_str::<Value>(line) else {
            out.push_str(line);
            out.push('\n');
            continue;
        };
        let vers = e
            .get("vers")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        if let Some(ids) = malware.get(&vers) {
            changed.push((vers, format!("malware: {}", ids.join(", "))));
            continue;
        }
        let published = e.get("pubtime").and_then(Value::as_str).and_then(|t| {
            OffsetDateTime::parse(t, &time::format_description::well_known::Rfc3339).ok()
        });
        let yanked = e.get("yanked").and_then(Value::as_bool) == Some(true);
        if let (Some(c), Some(p)) = (cutoff, published)
            && p > c
            && !yanked
        {
            e["yanked"] = Value::Bool(true);
            changed.push((vers, "cooldown".into()));
            out.push_str(&e.to_string());
            out.push('\n');
            continue;
        }
        out.push_str(line);
        out.push('\n');
    }
    (out, changed)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn paths() {
        assert_eq!(index_name("/se/rd/serde"), Some("serde"));
        assert_eq!(index_name("/3/s/syn"), Some("syn"));
        assert_eq!(index_name("/2/cc"), Some("cc"));
        assert_eq!(index_name("/1/a"), Some("a"));
        assert_eq!(index_name("/xx/rd/serde"), None);
        assert_eq!(index_name("/se/rd/Serde"), None);
        assert_eq!(index_name("/config.json"), None);
        assert_eq!(
            crate_file("/crates/serde/serde-1.0.200.crate"),
            Some(("serde".into(), "1.0.200".into()))
        );
        assert_eq!(
            crate_file("/crates/foo-bar/foo-bar-0.1.0-alpha.1.crate"),
            Some(("foo-bar".into(), "0.1.0-alpha.1".into()))
        );
        assert_eq!(crate_file("/crates/serde/other-1.0.crate"), None);
    }

    #[test]
    fn malware_out_and_new_versions_yanked() {
        let line = |v: &str, t: &str| {
            json!({"name": "Evil", "vers": v, "deps": [], "cksum": "00", "features": {}, "yanked": false, "pubtime": t}).to_string()
        };
        let body = format!(
            "{}\n{}\n{}\n",
            line("1.0.0", "2020-01-01T00:00:00Z"),
            line("1.1.0", "2021-01-01T00:00:00Z"),
            line("1.2.0", "2099-01-01T00:00:00Z")
        );
        assert_eq!(
            versions(&body),
            (
                Some("Evil".into()),
                vec!["1.0.0".into(), "1.1.0".into(), "1.2.0".into()]
            )
        );
        let malware = HashMap::from([("1.0.0".to_owned(), vec!["MAL-1".to_owned()])]);
        let (out, changed) = filter(&body, &malware, Some(OffsetDateTime::now_utc()));
        assert_eq!(
            changed,
            [
                ("1.0.0".to_owned(), "malware: MAL-1".to_owned()),
                ("1.2.0".to_owned(), "cooldown".to_owned())
            ]
        );
        let kept = entries(&out);
        assert_eq!(kept.len(), 2);
        assert_eq!(kept[0]["vers"], "1.1.0");
        assert_eq!(kept[0]["yanked"], false);
        assert_eq!(kept[1]["vers"], "1.2.0");
        assert_eq!(kept[1]["yanked"], true);
        let (same, changed) = filter(&body, &HashMap::new(), None);
        assert!(changed.is_empty());
        assert_eq!(same, body);
    }
}
