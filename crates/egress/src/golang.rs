//! Go's module proxy (`proxy.golang.org`): `/{module}/@v/list`,
//! `/@v/{version}.info|.mod|.zip` and `/@latest`, with the module path
//! case-encoded (`!x` for `X`).
//!
//! What's refused is a `403`, never a `404` or `410`: with the default
//! `GOPROXY=https://proxy.golang.org,direct`, those make Go fetch the module
//! from its repository instead, around the firewall.

#[derive(Debug, PartialEq, Eq)]
pub enum Path {
    List {
        module: String,
    },
    /// `.info`, `.mod` or `.zip`.
    Version {
        module: String,
        version: String,
    },
    Latest {
        module: String,
    },
    Other,
}

/// `!x` back to `X`; `None` for an encoding Go wouldn't make.
fn decode(escaped: &str) -> Option<String> {
    let mut out = String::with_capacity(escaped.len());
    let mut bang = false;
    for c in escaped.chars() {
        if bang {
            if !c.is_ascii_lowercase() {
                return None;
            }
            out.push(c.to_ascii_uppercase());
            bang = false;
        } else if c == '!' {
            bang = true;
        } else if c.is_ascii_uppercase() {
            return None;
        } else {
            out.push(c);
        }
    }
    (!bang).then_some(out)
}

/// `X` to `!x`, as the proxy's paths have it.
pub fn escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        if c.is_ascii_uppercase() {
            out.push('!');
            out.push(c.to_ascii_lowercase());
        } else {
            out.push(c);
        }
    }
    out
}

fn module_ok(m: &str) -> bool {
    !m.is_empty()
        && m.len() <= 500
        && m.contains('.')
        && m.split('/').all(|s| !s.is_empty() && s != "." && s != "..")
        && m.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-._~/+".contains(&b))
}

pub fn parse(path: &str) -> Path {
    let p = path.trim_start_matches('/');
    let module = |m: &str| decode(m).filter(|m| module_ok(m));
    if let Some(m) = p.strip_suffix("/@latest") {
        return module(m).map_or(Path::Other, |module| Path::Latest { module });
    }
    let Some((m, file)) = p.split_once("/@v/") else {
        return Path::Other;
    };
    let Some(module) = module(m) else {
        return Path::Other;
    };
    if file == "list" {
        return Path::List { module };
    }
    let version = [".info", ".mod", ".zip"]
        .iter()
        .find_map(|ext| file.strip_suffix(ext))
        .and_then(decode)
        .filter(|v| v.starts_with('v') && !v.contains('/'));
    match version {
        Some(version) => Path::Version { module, version },
        None => Path::Other,
    }
}

/// The `.info` document's `Time`.
pub fn info_time(body: &[u8]) -> Option<time::OffsetDateTime> {
    let v: serde_json::Value = serde_json::from_slice(body).ok()?;
    time::OffsetDateTime::parse(
        v.get("Time")?.as_str()?,
        &time::format_description::well_known::Rfc3339,
    )
    .ok()
}

/// The version list's versions.
pub fn versions(list: &str) -> Vec<String> {
    list.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(str::to_owned)
        .collect()
}

/// Its versions newest first (semver, ignoring what doesn't parse), for
/// finding the ones inside the cooldown.
pub fn newest_first(versions: &[String]) -> Vec<String> {
    let mut parsed: Vec<(semver::Version, &String)> = versions
        .iter()
        .filter_map(|v| {
            semver::Version::parse(v.strip_prefix('v')?)
                .ok()
                .map(|p| (p, v))
        })
        .collect();
    parsed.sort_by(|a, b| b.0.cmp(&a.0));
    parsed.into_iter().map(|(_, v)| v.clone()).collect()
}

/// The version as OSV has it: without the `v`.
pub fn osv_version(v: &str) -> &str {
    v.strip_prefix('v').unwrap_or(v)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths() {
        assert_eq!(
            parse("/github.com/!burnt!sushi/toml/@v/list"),
            Path::List {
                module: "github.com/BurntSushi/toml".into()
            }
        );
        assert_eq!(
            parse("/golang.org/x/text/@v/v0.14.0.zip"),
            Path::Version {
                module: "golang.org/x/text".into(),
                version: "v0.14.0".into()
            }
        );
        assert_eq!(
            parse("/github.com/google/uuid/@latest"),
            Path::Latest {
                module: "github.com/google/uuid".into()
            }
        );
        assert_eq!(parse("/github.com/Upper/x/@v/list"), Path::Other);
        assert_eq!(parse("/sumdb/sum.golang.org/supported"), Path::Other);
        assert_eq!(parse("/github.com/a/b/@v/v1.0.0.txt"), Path::Other);
    }

    #[test]
    fn versions_and_times() {
        let v = versions("v1.0.0\nv1.10.0\nv1.2.0\n\nv2.0.0-rc.1\n");
        assert_eq!(
            newest_first(&v),
            ["v2.0.0-rc.1", "v1.10.0", "v1.2.0", "v1.0.0"]
        );
        assert_eq!(
            info_time(br#"{"Version":"v1.6.0","Time":"2024-01-23T18:54:04Z"}"#)
                .unwrap()
                .year(),
            2024
        );
        assert_eq!(osv_version("v1.2.3"), "1.2.3");
    }
}
