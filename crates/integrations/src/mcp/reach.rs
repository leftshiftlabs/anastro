//! Which addresses `apid` may reach MCP servers and their authorization
//! servers at (§19.9). An org admin names the server, and the server names
//! its metadata and token URLs, so none of them may point `apid` at the
//! cluster: loopback, link-local, private and CGNAT ranges, multicast, and
//! the cluster's own networks are refused, unless `[integrations.mcp]
//! allow_private`.
//!
//! Hostnames are checked where they're resolved: the client connects to the
//! addresses checked, so a name can't resolve to a public address for the
//! check and an internal one for the connection. Addresses in URLs (and in
//! redirects) are checked before the request.

use std::collections::BTreeSet;
use std::error::Error as StdError;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;

use reqwest::Url;
use reqwest::dns::{Addrs, Name, Resolve, Resolving};

/// A network, as `<address>/<prefix>`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Net {
    addr: IpAddr,
    prefix: u8,
}

impl std::str::FromStr for Net {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, String> {
        let (addr, prefix) = match s.split_once('/') {
            Some((a, p)) => (a, Some(p)),
            None => (s, None),
        };
        let addr: IpAddr = addr.parse().map_err(|_| format!("{s}: not an address"))?;
        let max = if addr.is_ipv4() { 32 } else { 128 };
        let prefix = match prefix {
            Some(p) => p
                .parse::<u8>()
                .ok()
                .filter(|p| *p <= max)
                .ok_or_else(|| format!("{s}: bad prefix"))?,
            None => max,
        };
        Ok(Self { addr, prefix })
    }
}

impl Net {
    fn contains(&self, ip: IpAddr) -> bool {
        match (self.addr, ip) {
            (IpAddr::V4(n), IpAddr::V4(a)) => {
                let mask = u32::MAX
                    .checked_shl(32 - u32::from(self.prefix))
                    .unwrap_or(0);
                u32::from(n) & mask == u32::from(a) & mask
            }
            (IpAddr::V6(n), IpAddr::V6(a)) => {
                let mask = u128::MAX
                    .checked_shl(128 - u32::from(self.prefix))
                    .unwrap_or(0);
                u128::from(n) & mask == u128::from(a) & mask
            }
            _ => false,
        }
    }
}

/// What `apid` may reach.
#[derive(Debug, Clone, Default)]
pub struct Reach {
    allow_private: bool,
    /// Plain HTTP is only for the loopback fake used by tests and local dev.
    allow_http_loopback: bool,
    /// The cluster's own networks, refused even when public.
    cluster: Vec<Net>,
    /// Origins an administrator explicitly trusts for OAuth discovery.
    trusted_origins: BTreeSet<String>,
}

impl Reach {
    /// Public addresses outside `cluster` only.
    pub fn public(cluster: Vec<Net>) -> Self {
        Self {
            allow_private: false,
            allow_http_loopback: false,
            cluster,
            trusted_origins: BTreeSet::new(),
        }
    }

    /// Anywhere: `[integrations.mcp] allow_private`, and tests.
    pub fn anywhere() -> Self {
        Self {
            allow_private: true,
            allow_http_loopback: false,
            cluster: Vec::new(),
            trusted_origins: BTreeSet::new(),
        }
    }

    /// Trust loopback HTTP as well as private addresses. This is deliberately
    /// separate from `anywhere`: production's `allow_private` still requires
    /// TLS, while test and local-development fakes can opt into plain HTTP.
    pub fn loopback_for_tests() -> Self {
        Self {
            allow_private: true,
            allow_http_loopback: true,
            cluster: Vec::new(),
            trusted_origins: BTreeSet::new(),
        }
    }

    /// Permit OAuth discovery to cross to this administrator-approved HTTPS
    /// origin. Redirects carrying MCP or OAuth credentials remain same-origin.
    pub fn with_trusted_origin(mut self, origin: &str) -> Result<Self, Blocked> {
        let url = Url::parse(origin).map_err(|_| Blocked(format!("{origin:?} is not a URL")))?;
        self.check(&url)?;
        if url.origin().is_tuple() && url.path() == "/" && url.query().is_none() {
            self.trusted_origins
                .insert(url.origin().ascii_serialization());
            Ok(self)
        } else {
            Err(Blocked(format!("{origin:?} is not an origin")))
        }
    }

    pub fn allows(&self, ip: IpAddr) -> bool {
        if self.allow_private {
            return true;
        }
        let ip = canonical(ip);
        !internal(ip) && !self.cluster.iter().any(|n| n.contains(ip))
    }

    /// Refuse malformed, credential-bearing, non-HTTPS, or directly unsafe
    /// URLs. Names are checked again when they're resolved.
    pub fn check_url(&self, url: &str) -> Result<(), Blocked> {
        let url = Url::parse(url).map_err(|_| Blocked("not a valid URL".into()))?;
        self.check(&url)
    }

    fn check(&self, url: &Url) -> Result<(), Blocked> {
        let host = url
            .host_str()
            .ok_or_else(|| Blocked("the URL has no host".into()))?;
        if !url.username().is_empty() || url.password().is_some() {
            return Err(Blocked("credentials in URLs are not allowed".into()));
        }
        if url.fragment().is_some() {
            return Err(Blocked("URL fragments are not allowed".into()));
        }
        let loopback_http = self.allow_http_loopback
            && url.scheme() == "http"
            && (host.eq_ignore_ascii_case("localhost")
                || host
                    .trim_start_matches('[')
                    .trim_end_matches(']')
                    .parse::<IpAddr>()
                    .is_ok_and(|ip| canonical(ip).is_loopback()));
        if url.scheme() != "https" && !loopback_http {
            return Err(Blocked("the URL must use HTTPS".into()));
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
            Err(Blocked(format!("{ip} is an internal address")))
        }
    }

    /// A discovered URL may stay on the source origin or cross to an origin
    /// an administrator explicitly trusted. The destination still passes all
    /// ordinary URL and address checks.
    pub(crate) fn check_discovered(&self, source: &Url, target: &Url) -> Result<(), Blocked> {
        self.check(target)?;
        let target_origin = target.origin().ascii_serialization();
        if source.origin() == target.origin() || self.trusted_origins.contains(&target_origin) {
            Ok(())
        } else {
            Err(Blocked(format!(
                "cross-origin discovery from {} to {target_origin} is not trusted",
                source.origin().ascii_serialization()
            )))
        }
    }

    fn check_redirect(&self, source: &Url, target: &Url) -> Result<(), Blocked> {
        self.check(target)?;
        if source.origin() == target.origin() {
            Ok(())
        } else {
            Err(Blocked("cross-origin redirects are not allowed".into()))
        }
    }

    /// Resolves names to the addresses `apid` may reach, for the client.
    pub(crate) fn resolver(self: &Arc<Self>) -> Arc<dyn Resolve> {
        Arc::new(Resolver(self.clone()))
    }

    /// Follows up to `max` same-origin redirects, refusing downgrades and
    /// cross-origin hops so credentials never leave their original origin.
    pub(crate) fn redirects(self: &Arc<Self>, max: usize) -> reqwest::redirect::Policy {
        let reach = self.clone();
        reqwest::redirect::Policy::custom(move |attempt| {
            if attempt.previous().len() > max {
                return attempt.error("too many redirects");
            }
            let previous = attempt.previous().last();
            match previous.map_or_else(
                || reach.check(attempt.url()),
                |source| reach.check_redirect(source, attempt.url()),
            ) {
                Ok(()) => attempt.follow(),
                Err(e) => attempt.error(e),
            }
        })
    }
}

/// A refusal to reach an internal address.
#[derive(Debug, Clone, thiserror::Error)]
#[error("{0}: MCP servers and their authorization servers must be public")]
pub struct Blocked(String);

impl Blocked {
    /// The refusal behind a request's error, if that's what failed it.
    pub fn of<'a>(e: &'a (dyn StdError + 'static)) -> Option<&'a Blocked> {
        let mut cur = Some(e);
        while let Some(err) = cur {
            if let Some(b) = err.downcast_ref::<Blocked>() {
                return Some(b);
            }
            cur = err.source();
        }
        None
    }
}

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
                    "{host} resolves to an internal address ({})",
                    blocked.ip()
                ))) as Box<dyn StdError + Send + Sync>);
            }
            Ok(Box::new(found.into_iter()) as Addrs)
        })
    }
}

/// An IPv4 address however it's written in IPv6 (mapped, or NAT64), as IPv4.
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

/// Not on the public internet.
fn internal(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(a) => {
            let [o0, o1, ..] = a.octets();
            a.is_unspecified()
                || a.is_loopback()
                || a.is_private()
                || a.is_link_local()
                || a.is_multicast()
                || a.is_broadcast()
                || a.is_documentation()
                || o0 == 0
                || (o0 == 100 && (o1 & 0xc0) == 64)
                || (o0 == 192 && o1 == 0 && a.octets()[2] == 0)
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
    use super::*;

    fn ip(s: &str) -> IpAddr {
        s.parse().unwrap()
    }

    #[test]
    fn refuses_internal_addresses() {
        let reach = Reach::public(vec![
            "8.8.4.0/24".parse().unwrap(),
            "9.9.9.9".parse().unwrap(),
        ]);
        for a in [
            "127.0.0.1",
            "10.1.2.3",
            "172.16.0.1",
            "172.31.214.11",
            "192.168.1.1",
            "169.254.169.254",
            "100.64.0.1",
            "100.127.255.255",
            "224.0.0.1",
            "255.255.255.255",
            "0.0.0.0",
            "::1",
            "::",
            "fe80::1",
            "fd00::1",
            "fc00::1",
            "ff02::1",
            "::ffff:127.0.0.1",
            "::ffff:10.0.0.1",
            "64:ff9b::a9fe:a9fe",
            // The cluster's own, though public.
            "8.8.4.4",
            "9.9.9.9",
        ] {
            assert!(!reach.allows(ip(a)), "{a}");
        }
        for a in [
            "1.1.1.1",
            "100.128.0.1",
            "172.32.0.1",
            "2606:4700::1111",
            "9.9.9.10",
        ] {
            assert!(reach.allows(ip(a)), "{a}");
        }
        assert!(Reach::anywhere().allows(ip("127.0.0.1")));
    }

    #[test]
    fn checks_addresses_in_urls() {
        let reach = Reach::public(Vec::new());
        assert!(reach.check_url("http://127.0.0.1:8080/mcp").is_err());
        assert!(reach.check_url("https://[::1]/mcp").is_err());
        assert!(reach.check_url("https://169.254.169.254/latest").is_err());
        assert!(reach.check_url("https://1.1.1.1/mcp").is_ok());
        assert!(reach.check_url("https://user:secret@1.1.1.1/mcp").is_err());
        assert!(reach.check_url("https://1.1.1.1/mcp#secret").is_err());
        // Names are the resolver's to check.
        assert!(reach.check_url("https://localhost/mcp").is_ok());
    }

    #[test]
    fn refuses_redirect_downgrades_and_cross_origin_hops() {
        let reach = Reach::public(Vec::new());
        let source = Url::parse("https://1.1.1.1/mcp").unwrap();
        assert!(
            reach
                .check_redirect(&source, &Url::parse("http://1.1.1.1/mcp").unwrap())
                .unwrap_err()
                .to_string()
                .contains("HTTPS")
        );
        assert!(
            reach
                .check_redirect(&source, &Url::parse("https://8.8.8.8/mcp").unwrap())
                .unwrap_err()
                .to_string()
                .contains("cross-origin")
        );
        assert!(
            reach
                .check_redirect(&source, &Url::parse("https://1.1.1.1/next").unwrap())
                .is_ok()
        );
    }

    #[test]
    fn permits_explicitly_trusted_discovery_origins() {
        let reach = Reach::public(Vec::new())
            .with_trusted_origin("https://8.8.8.8")
            .unwrap();
        let source = Url::parse("https://1.1.1.1/mcp").unwrap();
        let trusted = Url::parse("https://8.8.8.8/oauth").unwrap();
        let unknown = Url::parse("https://9.9.9.9/oauth").unwrap();
        assert!(reach.check_discovered(&source, &trusted).is_ok());
        assert!(reach.check_discovered(&source, &unknown).is_err());
    }

    #[tokio::test]
    async fn resolves_names_to_allowed_addresses_only() {
        let reach = Arc::new(Reach::public(Vec::new()));
        let r = reach.resolver();
        let e = r.resolve("localhost".parse().unwrap()).await.err().unwrap();
        assert!(Blocked::of(e.as_ref()).is_some(), "{e}");
        let anywhere = Arc::new(Reach::anywhere()).resolver();
        assert!(
            anywhere
                .resolve("localhost".parse().unwrap())
                .await
                .unwrap()
                .count()
                > 0
        );
    }
}
