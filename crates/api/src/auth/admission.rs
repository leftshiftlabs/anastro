//! Transport-source keys for public authentication-flow admission control.

use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;

use anastro_db::admission::Source;
use anastro_iroh_transport::Peer;
use axum::extract::{ConnectInfo, Request, State};
use axum::http::{HeaderMap, header};
use axum::middleware::Next;
use axum::response::Response;

use super::web::WebAuth;

/// The non-secret source digest attached to every API request.
#[derive(Clone, Copy)]
pub struct FlowSource(pub Source);

pub async fn attach(State(auth): State<Arc<WebAuth>>, mut req: Request, next: Next) -> Response {
    let source = if let Some(peer) = req.extensions().get::<Peer>() {
        Source::new(format!("iroh:{}", peer.0))
    } else if let Some(ConnectInfo(peer)) = req.extensions().get::<ConnectInfo<SocketAddr>>() {
        let ip = forwarded_client(req.headers(), peer.ip(), &auth.trusted_proxies);
        Source::new(format!("ip:{ip}"))
    } else {
        Source::unknown()
    };
    req.extensions_mut().insert(FlowSource(source));
    next.run(req).await
}

/// Walk `X-Forwarded-For` from the direct peer toward the client. A header is
/// inert unless the current hop is explicitly trusted. Invalid chains are
/// ignored in full so crafted text cannot create fresh source buckets.
fn forwarded_client(headers: &HeaderMap, direct: IpAddr, trusted: &[IpAddr]) -> IpAddr {
    if !trusted.contains(&direct) {
        return direct;
    }
    let hops: Option<Vec<IpAddr>> = headers
        .get_all(header::HeaderName::from_static("x-forwarded-for"))
        .iter()
        .flat_map(|value| value.to_str().ok().into_iter())
        .flat_map(|value| value.split(','))
        .map(|hop| hop.trim().parse().ok())
        .collect();
    let Some(hops) = hops.filter(|hops| !hops.is_empty()) else {
        return direct;
    };
    let mut client = direct;
    for hop in hops.into_iter().rev() {
        if !trusted.contains(&client) {
            break;
        }
        client = hop;
    }
    client
}

#[cfg(test)]
mod tests {
    use super::*;

    fn headers(value: &str) -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert("x-forwarded-for", value.parse().unwrap());
        headers
    }

    #[test]
    fn forwarding_headers_need_an_explicitly_trusted_peer() {
        let direct = "127.0.0.1".parse().unwrap();
        let claimed = headers("203.0.113.9");
        assert_eq!(forwarded_client(&claimed, direct, &[]), direct);
        assert_eq!(
            forwarded_client(&claimed, direct, &[direct]),
            "203.0.113.9".parse::<IpAddr>().unwrap()
        );
    }

    #[test]
    fn a_trusted_proxy_chain_stops_at_the_first_untrusted_hop() {
        let direct = "127.0.0.1".parse().unwrap();
        let proxy = "10.0.0.2".parse().unwrap();
        let claimed = headers("192.0.2.55, 10.0.0.2");
        assert_eq!(
            forwarded_client(&claimed, direct, &[direct, proxy]),
            "192.0.2.55".parse::<IpAddr>().unwrap()
        );
    }

    #[test]
    fn an_invalid_chain_cannot_rotate_source_buckets() {
        let direct = "127.0.0.1".parse().unwrap();
        assert_eq!(
            forwarded_client(&headers("not-an-ip"), direct, &[direct]),
            direct
        );
    }
}
