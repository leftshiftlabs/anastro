//! Network policy for inference providers. Provider names are checked by the
//! resolver that supplies reqwest's connection addresses, so DNS cannot name
//! a public address for validation and an internal one for the connection.

use std::error::Error as StdError;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use reqwest::Url;
use reqwest::dns::{Addrs, Name, Resolve, Resolving};

/// Build the only client used for provider traffic.
pub(super) fn client(allow_private: bool) -> reqwest::Client {
    let reach = Arc::new(Reach { allow_private });
    reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(10))
        .redirect(reqwest::redirect::Policy::none())
        // A proxy could resolve the provider name outside this resolver and
        // could itself route a request back into the cluster.
        .no_proxy()
        .dns_resolver(Arc::new(Resolver(reach)))
        .build()
        .expect("http client builds")
}

/// Parse and validate an API-key provider base URL. `allow_http` is the
/// explicit development/test escape hatch; it also permits private targets.
pub(super) fn base_url(value: &str, allow_http: bool) -> Result<String, Blocked> {
    let value = value.trim();
    let url = request_url(value, allow_http)?;
    if url.host().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err(Blocked(
            "base_url must have a host and no credentials, query, or fragment".into(),
        ));
    }
    Ok(url.as_str().trim_end_matches('/').to_owned())
}

/// Check final request URLs too. This covers accounts already present in the
/// database and IP literals, which an HTTP connector does not resolve.
pub(super) fn request_url(value: &str, allow_private: bool) -> Result<Url, Blocked> {
    let url = Url::parse(value).map_err(|_| Blocked("provider URL is not valid".into()))?;
    let scheme_ok = url.scheme() == "https" || allow_private && url.scheme() == "http";
    if !scheme_ok {
        return Err(Blocked("provider URL must use https".into()));
    }
    Reach { allow_private }.check(&url)?;
    Ok(url)
}

#[derive(Debug)]
struct Reach {
    allow_private: bool,
}

impl Reach {
    fn allows(&self, ip: IpAddr) -> bool {
        self.allow_private || !internal(canonical(ip))
    }

    fn check(&self, url: &Url) -> Result<(), Blocked> {
        let host = url.host_str().unwrap_or_default();
        if host.eq_ignore_ascii_case("localhost")
            || host.to_ascii_lowercase().ends_with(".localhost")
        {
            return Err(Blocked("base_url names a loopback host".into()));
        }
        let Ok(ip) = host
            .trim_start_matches('[')
            .trim_end_matches(']')
            .parse::<IpAddr>()
        else {
            return Ok(());
        };
        if self.allows(ip) {
            Ok(())
        } else {
            Err(Blocked(format!(
                "base_url names an internal address ({ip})"
            )))
        }
    }
}

/// A refusal that remains in reqwest's error source chain for useful logs.
#[derive(Debug)]
pub(super) struct Blocked(String);

impl std::fmt::Display for Blocked {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl StdError for Blocked {}

struct Resolver(Arc<Reach>);

impl Resolve for Resolver {
    fn resolve(&self, name: Name) -> Resolving {
        let reach = self.0.clone();
        let host = name.as_str().to_owned();
        Box::pin(async move {
            let found: Vec<SocketAddr> =
                tokio::net::lookup_host((host.as_str(), 0)).await?.collect();
            if let Some(blocked) = found.iter().find(|a| !reach.allows(a.ip())) {
                return Err(Box::new(Blocked(format!(
                    "provider host {host} resolves to an internal address ({})",
                    blocked.ip()
                ))) as Box<dyn StdError + Send + Sync>);
            }
            Ok(Box::new(found.into_iter()) as Addrs)
        })
    }
}

/// An IPv4 address however DNS writes it in IPv6, including the well-known
/// NAT64 prefix, so those forms cannot bypass the IPv4 checks.
fn canonical(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V6(v6) => {
            if let Some(v4) = v6.to_ipv4_mapped() {
                return IpAddr::V4(v4);
            }
            let s = v6.segments();
            if s[..6] == [0x64, 0xff9b, 0, 0, 0, 0] {
                let [a, b, c, d] =
                    [s[6] >> 8, s[6] & 0xff, s[7] >> 8, s[7] & 0xff].map(|x| x as u8);
                return IpAddr::V4(Ipv4Addr::new(a, b, c, d));
            }
            ip
        }
        v4 => v4,
    }
}

fn internal(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(a) => {
            let [o0, o1, o2, _] = a.octets();
            a.is_unspecified()
                || a.is_loopback()
                || a.is_private()
                || a.is_link_local()
                || a.is_multicast()
                || a.is_broadcast()
                || a.is_documentation()
                || o0 == 0
                || (o0 == 100 && (o1 & 0xc0) == 64)
                || (o0 == 192 && o1 == 0 && o2 == 0)
                || (o0 == 198 && (o1 & 0xfe) == 18)
                || o0 >= 240
        }
        IpAddr::V6(a) => {
            let s0 = a.segments()[0];
            a.is_unspecified()
                || a.is_loopback()
                || a.is_multicast()
                || (s0 & 0xfe00) == 0xfc00
                || (s0 & 0xffc0) == 0xfe80
                || (s0 & 0xffc0) == 0xfec0
                || (s0 == 0x2001 && a.segments()[1] == 0xdb8)
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use axum::Router;
    use axum::body::Body;
    use axum::http::{Method, StatusCode};
    use axum::response::Response;
    use axum::routing::any;

    use super::*;

    #[test]
    fn refuses_non_https_and_internal_provider_urls() {
        for url in [
            "http://api.example.com/v1",
            "https://localhost/v1",
            "https://models.localhost/v1",
            "https://127.0.0.1:7445",
            "https://10.0.0.1/v1",
            "https://172.31.2.3/v1",
            "https://192.168.1.1/v1",
            "https://169.254.169.254/latest",
            "https://[::1]/v1",
            "https://[fd00::1]/v1",
            "https://[::ffff:127.0.0.1]/v1",
            "https://[64:ff9b::7f00:1]/v1",
        ] {
            assert!(base_url(url, false).is_err(), "{url}");
        }
        assert_eq!(
            base_url(" https://api.example.com/v1/ ", false).unwrap(),
            "https://api.example.com/v1"
        );
    }

    #[tokio::test]
    async fn resolver_refuses_unsafe_answers() {
        let resolver = Resolver(Arc::new(Reach {
            allow_private: false,
        }));
        let error = resolver
            .resolve("localhost".parse().unwrap())
            .await
            .err()
            .expect("localhost is refused");
        assert!(error.to_string().contains("internal address"), "{error}");
    }

    #[tokio::test]
    async fn provider_client_never_follows_redirects() {
        let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
        let seen = Arc::new(AtomicUsize::new(0));
        let calls = seen.clone();
        let app = Router::new().fallback(any(move |method: Method| {
            let calls = calls.clone();
            async move {
                calls.fetch_add(1, Ordering::SeqCst);
                if method == Method::GET {
                    return Response::builder()
                        .status(StatusCode::OK)
                        .body(Body::from("got"))
                        .unwrap();
                }
                Response::builder()
                    .status(StatusCode::TEMPORARY_REDIRECT)
                    .header("location", "/read")
                    .body(Body::from("redirect"))
                    .unwrap()
            }
        }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

        for status in [
            StatusCode::MOVED_PERMANENTLY,
            StatusCode::FOUND,
            StatusCode::SEE_OTHER,
            StatusCode::TEMPORARY_REDIRECT,
            StatusCode::PERMANENT_REDIRECT,
        ] {
            let app = Router::new().fallback(any(move || async move {
                Response::builder()
                    .status(status)
                    .header("location", format!("http://{address}/read"))
                    .body(Body::from("redirect"))
                    .unwrap()
            }));
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let redirector = listener.local_addr().unwrap();
            tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
            let response = client(true)
                .post(format!("http://{redirector}/inference"))
                .json(&serde_json::json!({ "attacker": "body" }))
                .send()
                .await
                .unwrap();
            assert_eq!(response.status(), status);
        }
        assert_eq!(
            seen.load(Ordering::SeqCst),
            0,
            "no redirect target was reached"
        );
    }
}
