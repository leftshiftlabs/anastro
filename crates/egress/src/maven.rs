//! Maven Central (`repo.maven.apache.org`, `repo1.maven.org`, under
//! `/maven2/`): an artifact's `maven-metadata.xml` lists its versions, and
//! each version's files are under `{group}/{artifact}/{version}/`. The
//! metadata has no publish times: a version's is its POM's `Last-Modified`.

use std::collections::HashSet;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Checksum {
    Md5,
    Sha1,
    Sha256,
    Sha512,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Path {
    /// `{group}/{artifact}/maven-metadata.xml`, or its checksum.
    Metadata {
        group: String,
        artifact: String,
        checksum: Option<Checksum>,
    },
    /// A file of one version.
    File {
        group: String,
        artifact: String,
        version: String,
    },
    Other,
}

fn segment_ok(s: &str) -> bool {
    !s.is_empty()
        && s != "."
        && s != ".."
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.+".contains(&b))
}

/// A path under the repository's root (`/maven2/` taken off).
pub fn parse(path: &str) -> Path {
    let parts: Vec<&str> = path.trim_start_matches('/').split('/').collect();
    if parts.len() < 3 || !parts.iter().all(|s| segment_ok(s)) {
        return Path::Other;
    }
    let n = parts.len();
    let file = parts[n - 1];
    if let Some(rest) = file.strip_prefix("maven-metadata.xml") {
        let checksum = match rest {
            "" => None,
            ".md5" => Some(Checksum::Md5),
            ".sha1" => Some(Checksum::Sha1),
            ".sha256" => Some(Checksum::Sha256),
            ".sha512" => Some(Checksum::Sha512),
            _ => return Path::Other,
        };
        return Path::Metadata {
            group: parts[..n - 2].join("."),
            artifact: parts[n - 2].to_owned(),
            checksum,
        };
    }
    if n < 4 {
        return Path::Other;
    }
    let (artifact, version) = (parts[n - 3], parts[n - 2]);
    if !file.starts_with(&format!("{artifact}-{version}")) {
        return Path::Other;
    }
    Path::File {
        group: parts[..n - 3].join("."),
        artifact: artifact.to_owned(),
        version: version.to_owned(),
    }
}

/// The metadata's versions, in its order (oldest first).
pub fn versions(xml: &str) -> Vec<String> {
    let Some(list) = between(xml, "<versions>", "</versions>") else {
        return Vec::new();
    };
    list.split("<version>")
        .skip(1)
        .filter_map(|s| s.split_once("</version>"))
        .map(|(v, _)| v.trim().to_owned())
        .collect()
}

fn between<'a>(s: &'a str, open: &str, close: &str) -> Option<&'a str> {
    let start = s.find(open)? + open.len();
    let end = start + s[start..].find(close)?;
    Some(&s[start..end])
}

/// The metadata without `remove`, its `<latest>` and `<release>` moved to
/// the last left (the last that isn't a SNAPSHOT, for `<release>`).
pub fn filter(xml: &str, remove: &HashSet<String>) -> String {
    let kept: Vec<String> = versions(xml)
        .into_iter()
        .filter(|v| !remove.contains(v))
        .collect();
    let Some(start) = xml.find("<versions>") else {
        return xml.to_owned();
    };
    let Some(end) = xml[start..].find("</versions>").map(|e| start + e) else {
        return xml.to_owned();
    };
    let indent = xml[..start]
        .rsplit('\n')
        .next()
        .filter(|s| s.trim().is_empty())
        .unwrap_or("");
    let mut list = String::from("<versions>");
    for v in &kept {
        list.push_str(&format!("\n{indent}  <version>{v}</version>"));
    }
    list.push_str(&format!("\n{indent}"));
    let mut out = format!("{}{list}{}", &xml[..start], &xml[end..]);
    let release = kept.iter().rev().find(|v| !v.ends_with("-SNAPSHOT"));
    for (tag, to) in [("latest", kept.last()), ("release", release)] {
        let (open, close) = (format!("<{tag}>"), format!("</{tag}>"));
        if let Some(s) = out.find(&open) {
            let from = s + open.len();
            if let Some(e) = out[from..].find(&close).map(|e| from + e) {
                let to = to.cloned().unwrap_or_default();
                out.replace_range(from..e, &to);
            }
        }
    }
    out
}

/// The checksum file's body for `doc`.
pub fn checksum(c: Checksum, doc: &[u8]) -> Option<String> {
    use ring::digest;
    let alg = match c {
        Checksum::Md5 => return None,
        Checksum::Sha1 => &digest::SHA1_FOR_LEGACY_USE_ONLY,
        Checksum::Sha256 => &digest::SHA256,
        Checksum::Sha512 => &digest::SHA512,
    };
    Some(
        digest::digest(alg, doc)
            .as_ref()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const XML: &str = "<?xml version=\"1.0\" encoding=\"UTF-8\"?>
<metadata>
  <groupId>com.example</groupId>
  <artifactId>lib</artifactId>
  <versioning>
    <latest>1.2.0</latest>
    <release>1.2.0</release>
    <versions>
      <version>1.0.0</version>
      <version>1.1.0</version>
      <version>1.2.0</version>
    </versions>
    <lastUpdated>20260101000000</lastUpdated>
  </versioning>
</metadata>
";

    #[test]
    fn paths() {
        assert_eq!(
            parse("/com/example/lib/maven-metadata.xml.sha1"),
            Path::Metadata {
                group: "com.example".into(),
                artifact: "lib".into(),
                checksum: Some(Checksum::Sha1)
            }
        );
        assert_eq!(
            parse("/com/example/lib/1.0.0/lib-1.0.0-sources.jar"),
            Path::File {
                group: "com.example".into(),
                artifact: "lib".into(),
                version: "1.0.0".into()
            }
        );
        assert_eq!(parse("/com/example/lib/1.0.0/other-1.0.0.jar"), Path::Other);
        assert_eq!(parse("/com/../lib/1.0.0/lib-1.0.0.jar"), Path::Other);
    }

    #[test]
    fn metadata() {
        assert_eq!(versions(XML), ["1.0.0", "1.1.0", "1.2.0"]);
        let out = filter(XML, &HashSet::from(["1.2.0".to_owned()]));
        assert_eq!(versions(&out), ["1.0.0", "1.1.0"]);
        assert!(out.contains("<latest>1.1.0</latest>"));
        assert!(out.contains("<release>1.1.0</release>"));
        assert!(out.contains("<lastUpdated>20260101000000</lastUpdated>"));
        assert!(
            out.contains("<versions>\n      <version>1.0.0</version>\n      <version>1.1.0</version>\n    </versions>"),
            "{out}"
        );
        assert_eq!(filter(XML, &HashSet::new()), XML);
        assert_eq!(
            checksum(Checksum::Sha1, b"abc").unwrap(),
            "a9993e364706816aba3e25717850c26c9cd0d89d"
        );
    }
}
