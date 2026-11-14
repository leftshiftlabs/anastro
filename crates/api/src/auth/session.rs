//! Web session cookies (§18.2): `HttpOnly`, `SameSite=Strict`, and `Secure` on
//! the configured HTTPS UI. The auth gate never accepts one on a loopback
//! origin, so a local process cannot replay a cookie captured on another port.

use axum::http::{HeaderMap, HeaderValue, header};

pub const COOKIE: &str = "anastro_session";
/// Binds an OIDC sign-in to the browser that started it (§18.2). `Lax`, so
/// it comes back with the provider's redirect, and only to the callback.
pub const OIDC_COOKIE: &str = "anastro_oidc";
pub const OIDC_CALLBACK: &str = "/v1/auth/oidc/callback";
/// Hands a verified OIDC sign-in from the callback to the UI's same-origin
/// finish, which can see the session cookie it replaces.
pub const OIDC_FINISH_COOKIE: &str = "anastro_oidc_finish";
pub const OIDC_FINISH: &str = "/v1/auth/oidc/finish";
/// Binds an MCP server's authorization to the browser that started it
/// (§19.9), as `OIDC_COOKIE` does a sign-in.
pub const MCP_COOKIE: &str = "anastro_mcp_oauth";
pub const MCP_CALLBACK: &str = "/v1/mcp/oauth/callback";

/// The session token in the request's cookies.
pub fn token(headers: &HeaderMap) -> Option<String> {
    cookie(headers, COOKIE)
}

/// A cookie's value.
pub fn cookie(headers: &HeaderMap, name: &str) -> Option<String> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .filter_map(|kv| kv.trim().split_once('='))
        .find(|(k, _)| *k == name)
        .map(|(_, v)| v.to_owned())
}

/// `Set-Cookie` for an OIDC sign-in's binding secret; empty drops it.
pub fn oidc_binding(headers: &HeaderMap, binding: &str, max_age: i64) -> HeaderValue {
    let secure = if loopback(headers) { "" } else { "; Secure" };
    HeaderValue::from_str(&format!(
        "{OIDC_COOKIE}={binding}; Path={OIDC_CALLBACK}; HttpOnly; SameSite=Lax; Max-Age={max_age}{secure}"
    ))
    .expect("binding is a valid header value")
}

/// `Set-Cookie` for an MCP authorization's binding secret; empty drops it.
pub fn mcp_binding(headers: &HeaderMap, binding: &str, max_age: i64) -> HeaderValue {
    let secure = if loopback(headers) { "" } else { "; Secure" };
    HeaderValue::from_str(&format!(
        "{MCP_COOKIE}={binding}; Path={MCP_CALLBACK}; HttpOnly; SameSite=Lax; Max-Age={max_age}{secure}"
    ))
    .expect("binding is a valid header value")
}

/// `Set-Cookie` for a verified OIDC sign-in's handoff secret; empty drops it.
pub fn oidc_finish(headers: &HeaderMap, secret: &str, max_age: i64) -> HeaderValue {
    let secure = if loopback(headers) { "" } else { "; Secure" };
    HeaderValue::from_str(&format!(
        "{OIDC_FINISH_COOKIE}={secret}; Path={OIDC_FINISH}; HttpOnly; SameSite=Lax; Max-Age={max_age}{secure}"
    ))
    .expect("secret is a valid header value")
}

/// Whether the request's `Origin`, if it has one, is the host it was sent to.
/// Browsers send `Origin` on every cross-origin request and on WebSocket
/// handshakes, so a missing one is a same-origin `GET` or not a browser.
pub fn same_origin(headers: &HeaderMap) -> bool {
    let Some(origin) = headers.get(header::ORIGIN).and_then(|v| v.to_str().ok()) else {
        return true;
    };
    let host = headers.get(header::HOST).and_then(|v| v.to_str().ok());
    let authority = origin.split_once("://").map(|(_, a)| a);
    matches!((authority, host), (Some(a), Some(h)) if a.eq_ignore_ascii_case(h))
}

/// Plain HTTP to this machine's local proxy; anything else is reached over
/// HTTPS, through the tunnel, and gets `Secure` cookies.
/// Session issuers validate the origin's trust before calling these builders.
fn loopback(headers: &HeaderMap) -> bool {
    let host = headers
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .to_ascii_lowercase();
    let name = match host.rsplit_once(':') {
        Some((name, port)) if port.bytes().all(|b| b.is_ascii_digit()) => name,
        _ => host.as_str(),
    };
    matches!(name, "localhost" | "127.0.0.1" | "[::1]") || super::web::local_proxy_hostname(name)
}

/// `Set-Cookie` for a new session token, for `max_age` seconds.
pub fn set(headers: &HeaderMap, token: &str, max_age: i64) -> HeaderValue {
    let secure = if loopback(headers) { "" } else { "; Secure" };
    HeaderValue::from_str(&format!(
        "{COOKIE}={token}; Path=/; HttpOnly; SameSite=Strict; Max-Age={max_age}{secure}"
    ))
    .expect("token is a valid header value")
}

/// `Set-Cookie` that drops the session cookie.
pub fn clear(headers: &HeaderMap) -> HeaderValue {
    set(headers, "", 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn headers(pairs: &[(&str, &str)]) -> HeaderMap {
        let mut h = HeaderMap::new();
        for (k, v) in pairs {
            h.append(
                header::HeaderName::from_bytes(k.as_bytes()).unwrap(),
                v.parse().unwrap(),
            );
        }
        h
    }

    #[test]
    fn finds_the_cookie_among_others() {
        let h = headers(&[("cookie", "a=1; anastro_session=anastro_ws_x; b=2")]);
        assert_eq!(token(&h).as_deref(), Some("anastro_ws_x"));
        assert_eq!(token(&headers(&[("cookie", "a=1")])), None);
    }

    #[test]
    fn origin_must_be_the_host() {
        assert!(same_origin(&headers(&[("host", "a.example")])));
        assert!(same_origin(&headers(&[
            ("host", "a.example"),
            ("origin", "https://a.example")
        ])));
        assert!(!same_origin(&headers(&[
            ("host", "a.example"),
            ("origin", "https://evil.example")
        ])));
        assert!(!same_origin(&headers(&[("origin", "https://a.example")])));
    }

    #[test]
    fn secure_except_on_loopback() {
        let local = set(&headers(&[("host", "127.0.0.1:7443")]), "t", 60);
        assert!(!local.to_str().unwrap().contains("Secure"));
        let proxy = set(
            &headers(&[(
                "host",
                "0123456789abcdef0123456789abcdef.anastro.localhost:49152",
            )]),
            "t",
            60,
        );
        assert!(!proxy.to_str().unwrap().contains("Secure"));
        let remote = set(&headers(&[("host", "anastro.example.com")]), "t", 60);
        let remote = remote.to_str().unwrap();
        assert!(remote.ends_with("; Secure"));
        assert!(remote.contains("Path=/"));
        assert!(remote.contains("HttpOnly"));
        assert!(remote.contains("SameSite=Strict"));
        assert!(!remote.contains("Domain="));
        let arbitrary_localhost = set(&headers(&[("host", "other.localhost:49152")]), "t", 60);
        assert!(arbitrary_localhost.to_str().unwrap().ends_with("; Secure"));
    }
}
