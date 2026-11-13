//! Same-origin paths used after browser authentication flows.

use url::Url;

/// Long enough for UI routes and their state, while keeping stored flow rows
/// and response headers bounded.
pub const MAX_LENGTH: usize = 512;

/// A parsed, normalized absolute path on the current origin.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SameOriginPath(String);

impl SameOriginPath {
    /// Parse one absolute path. Separators and percent signs may not be
    /// encoded because another URL parser or decode would then see a
    /// different authority or path.
    pub fn parse(raw: &str) -> Option<Self> {
        let bytes = raw.as_bytes();
        if bytes.is_empty()
            || bytes.len() > MAX_LENGTH
            || bytes[0] != b'/'
            || bytes.get(1).is_some_and(|b| matches!(b, b'/' | b'\\'))
            || raw
                .chars()
                .any(|c| c.is_control() || c.is_whitespace() || c == '\\')
            || ambiguous_encoding(bytes)
        {
            return None;
        }

        let base = Url::parse("https://same-origin.invalid/").expect("static base URL");
        let parsed = base.join(raw).ok()?;
        if parsed.origin() != base.origin()
            || !parsed.username().is_empty()
            || parsed.password().is_some()
            || parsed.host_str() != base.host_str()
        {
            return None;
        }

        let mut normalized = parsed.path().to_owned();
        if let Some(query) = parsed.query() {
            normalized.push('?');
            normalized.push_str(query);
        }
        if let Some(fragment) = parsed.fragment() {
            normalized.push('#');
            normalized.push_str(fragment);
        }
        if normalized
            .as_bytes()
            .get(1)
            .is_some_and(|b| matches!(b, b'/' | b'\\'))
        {
            return None;
        }
        Some(Self(normalized))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn into_string(self) -> String {
        self.0
    }

    /// Add an already form-encoded query field before any fragment.
    pub fn with_encoded_query(&self, field: &str) -> String {
        let (before_fragment, fragment) = self.0.split_once('#').unwrap_or((&self.0, ""));
        let mut out = String::with_capacity(self.0.len() + field.len() + 2);
        out.push_str(before_fragment);
        out.push(if before_fragment.contains('?') {
            '&'
        } else {
            '?'
        });
        out.push_str(field);
        if !fragment.is_empty() || self.0.ends_with('#') {
            out.push('#');
            out.push_str(fragment);
        }
        out
    }
}

fn ambiguous_encoding(bytes: &[u8]) -> bool {
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] != b'%' {
            i += 1;
            continue;
        }
        let Some((hi, lo)) = bytes.get(i + 1).zip(bytes.get(i + 2)) else {
            return true;
        };
        let Some(decoded) = hex(*hi).zip(hex(*lo)).map(|(hi, lo)| hi << 4 | lo) else {
            return true;
        };
        // Encoded percent permits double-encoded separators. Encoded slashes,
        // backslashes, controls, and whitespace change URL interpretation or
        // header parsing after a decode.
        if decoded == b'%'
            || decoded == b'/'
            || decoded == b'\\'
            || decoded.is_ascii_control()
            || decoded.is_ascii_whitespace()
        {
            return true;
        }
        i += 3;
    }
    false
}

fn hex(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_and_normalizes_ui_paths() {
        for (raw, normalized) in [
            ("/", "/"),
            ("/settings", "/settings"),
            (
                "/settings?tab=security&from=login",
                "/settings?tab=security&from=login",
            ),
            ("/settings#tokens", "/settings#tokens"),
            ("/a/../settings?tab=1#tokens", "/settings?tab=1#tokens"),
            ("/caf%C3%A9", "/caf%C3%A9"),
        ] {
            assert_eq!(
                SameOriginPath::parse(raw).unwrap().as_str(),
                normalized,
                "{raw}"
            );
        }
    }

    #[test]
    fn rejects_authorities_schemes_and_browser_normalization_tricks() {
        for raw in [
            "//attacker.example",
            "///attacker.example",
            "/\\attacker.example",
            "/%2fattacker.example",
            "/%2F%2Fattacker.example",
            "/%5cattacker.example",
            "/%5C%5Cattacker.example",
            "/%252fattacker.example",
            "/%25252fattacker.example",
            "/%255cattacker.example",
            "/a/..//attacker.example",
            "/%2e%2e//attacker.example",
            "https://attacker.example",
            "HtTpS://attacker.example",
            "//user:password@attacker.example",
            "user@attacker.example",
        ] {
            assert!(SameOriginPath::parse(raw).is_none(), "accepted {raw:?}");
        }
    }

    #[test]
    fn rejects_whitespace_controls_and_malformed_encoding() {
        for raw in [
            " /settings",
            "/ settings",
            "/\tsettings",
            "/\nsettings",
            "/\rsettings",
            "/settings\u{7f}",
            "/%09settings",
            "/%0Asettings",
            "/%0dsettings",
            "/%20settings",
            "/%",
            "/%2",
            "/%zz",
        ] {
            assert!(SameOriginPath::parse(raw).is_none(), "accepted {raw:?}");
        }
    }

    #[test]
    fn appends_query_before_the_fragment_without_decoding() {
        let path = SameOriginPath::parse("/settings?tab=1#tokens").unwrap();
        assert_eq!(
            path.with_encoded_query("auth_error=try+again%3A+expired"),
            "/settings?tab=1&auth_error=try+again%3A+expired#tokens"
        );
        assert_eq!(
            SameOriginPath::parse("/settings#tokens")
                .unwrap()
                .with_encoded_query("mcp_connected=server"),
            "/settings?mcp_connected=server#tokens"
        );
    }
}
