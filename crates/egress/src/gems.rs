//! RubyGems (`rubygems.org`, `index.rubygems.org`): the compact index's
//! `/info/{gem}`, one line per version and platform with its `created_at`,
//! and the downloads, `/gems/{name}-{version}[-{platform}].gem`.
//!
//! An `/info` file with versions left out no longer matches the checksum
//! in `/versions`, so Bundler fetches it whole each time: only those are
//! changed, and their digests and ETag dropped.

use std::collections::HashMap;

use time::OffsetDateTime;

fn name_ok(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 200
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
        && name != "."
        && name != ".."
}

pub fn info_name(path: &str) -> Option<&str> {
    let name = path.strip_prefix("/info/")?;
    name_ok(name).then_some(name)
}

fn version_ok(v: &str) -> bool {
    v.starts_with(|c: char| c.is_ascii_digit())
        && v.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'.')
        && (v.contains('.') || v.bytes().all(|b| b.is_ascii_digit()))
}

/// `{name}-{version}[-{platform}]`: names may have dashes, versions start
/// with a digit and have a dot (or are only digits).
fn split(file: &str) -> Option<(String, String)> {
    for (i, _) in file.match_indices('-') {
        let rest = &file[i + 1..];
        let version = rest.split('-').next().unwrap_or("");
        if version_ok(version) && name_ok(&file[..i]) {
            return Some((file[..i].to_owned(), version.to_owned()));
        }
    }
    None
}

/// A download: the gem's name and version (without its platform).
pub fn gem_file(path: &str) -> Option<(String, String)> {
    split(path.strip_prefix("/gems/")?.strip_suffix(".gem")?)
}

/// An `/info` line's version, without its platform, and its `created_at`.
fn line(l: &str) -> Option<(&str, Option<OffsetDateTime>)> {
    let (head, reqs) = l.split_once('|').unwrap_or((l, ""));
    let full = head.split(' ').next()?;
    let version = full.split('-').next()?;
    let created = reqs
        .split(',')
        .find_map(|r| r.strip_prefix("created_at:"))
        .and_then(|t| {
            OffsetDateTime::parse(t.trim(), &time::format_description::well_known::Rfc3339).ok()
        });
    version_ok(version).then_some((version, created))
}

pub fn versions(body: &str) -> Vec<String> {
    let mut out: Vec<String> = body
        .lines()
        .filter_map(line)
        .map(|(v, _)| v.to_owned())
        .collect();
    out.dedup();
    out
}

/// The file with `malware` and, with `cutoff`, what was published after it
/// left out; `None` if nothing was. What was, with why.
pub fn filter(
    body: &str,
    malware: &HashMap<String, Vec<String>>,
    cutoff: Option<OffsetDateTime>,
) -> Option<(String, Vec<(String, String)>)> {
    let mut out = String::with_capacity(body.len());
    let mut removed: Vec<(String, String)> = Vec::new();
    for l in body.lines() {
        let why = line(l).and_then(|(v, created)| {
            if let Some(ids) = malware.get(v) {
                return Some((v, format!("malware: {}", ids.join(", "))));
            }
            match (cutoff, created) {
                (Some(c), Some(t)) if t > c => Some((v, "cooldown".to_owned())),
                _ => None,
            }
        });
        match why {
            Some((v, why)) => {
                if removed.last().is_none_or(|(last, _)| last != v) {
                    removed.push((v.to_owned(), why));
                }
            }
            None => {
                out.push_str(l);
                out.push('\n');
            }
        }
    }
    (!removed.is_empty()).then_some((out, removed))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn downloads() {
        assert_eq!(
            gem_file("/gems/rack-3.1.8.gem"),
            Some(("rack".into(), "3.1.8".into()))
        );
        assert_eq!(
            gem_file("/gems/nokogiri-1.16.0-x86_64-linux.gem"),
            Some(("nokogiri".into(), "1.16.0".into()))
        );
        assert_eq!(
            gem_file("/gems/foo-2fa-1.0.gem"),
            Some(("foo-2fa".into(), "1.0".into()))
        );
        assert_eq!(
            gem_file("/gems/net-http2-0.1.0.pre.gem"),
            Some(("net-http2".into(), "0.1.0.pre".into()))
        );
        assert_eq!(gem_file("/gems/../x-1.0.gem"), None);
        assert_eq!(info_name("/info/rack"), Some("rack"));
        assert_eq!(info_name("/info/../x"), None);
    }

    #[test]
    fn info_files() {
        let body = "---\n\
1.0.0 dep:>= 0|checksum:aa,ruby:>= 2.4,created_at:2020-01-01T00:00:00Z\n\
1.0.0-java dep:>= 0|checksum:ab,created_at:2020-01-01T00:00:00Z\n\
1.1.0 |checksum:bb,created_at:2021-01-01T00:00:00Z\n\
1.2.0 |checksum:cc,created_at:2099-01-01T00:00:00Z\n\
1.3.0 |checksum:dd\n";
        assert_eq!(versions(body), ["1.0.0", "1.1.0", "1.2.0", "1.3.0"]);
        let malware = HashMap::from([("1.0.0".to_owned(), vec!["MAL-1".to_owned()])]);
        let (out, removed) = filter(body, &malware, Some(OffsetDateTime::now_utc())).unwrap();
        assert_eq!(
            removed,
            [
                ("1.0.0".to_owned(), "malware: MAL-1".to_owned()),
                ("1.2.0".to_owned(), "cooldown".to_owned())
            ]
        );
        assert_eq!(
            out,
            "---\n1.1.0 |checksum:bb,created_at:2021-01-01T00:00:00Z\n1.3.0 |checksum:dd\n"
        );
        assert!(filter(body, &HashMap::new(), None).is_none());
    }
}
