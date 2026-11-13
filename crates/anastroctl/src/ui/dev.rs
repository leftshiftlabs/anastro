//! Vite behind the UI's existing origin and sign-in gate, including HMR.

use std::net::IpAddr;
use std::time::Duration;

use anastro_iroh_transport::send_over;
use anyhow::{Context as _, ensure};
use http_body_util::{BodyExt, Either, Empty, Full};
use hyper::body::Incoming;
use hyper::{Request, Response, StatusCode, header};
use hyper_util::rt::TokioIo;
use tokio::net::TcpStream;

use super::{Body, page};

pub(super) struct Server {
    host: String,
    port: u16,
    authority: String,
}

impl Server {
    pub(super) fn new(url: &str) -> anyhow::Result<Self> {
        let url = reqwest::Url::parse(url).context("parsing the UI dev URL")?;
        let host = url.host_str().unwrap_or_default();
        let loopback = host == "localhost"
            || host
                .trim_matches(['[', ']'])
                .parse::<IpAddr>()
                .is_ok_and(|ip| ip.is_loopback());
        ensure!(
            url.scheme() == "http"
                && loopback
                && url.username().is_empty()
                && url.password().is_none()
                && url.path() == "/"
                && url.query().is_none()
                && url.fragment().is_none(),
            "the UI dev URL must be a loopback HTTP origin, for example http://127.0.0.1:5173"
        );
        let port = url
            .port_or_known_default()
            .context("UI dev URL has no port")?;
        Ok(Self {
            authority: format!("{host}:{port}"),
            host: host.trim_matches(['[', ']']).to_owned(),
            port,
        })
    }

    pub(super) async fn forward(&self, req: Request<Incoming>) -> Response<Body> {
        match self.send(req).await {
            Ok(resp) => resp,
            Err(e) => page(
                StatusCode::BAD_GATEWAY,
                &format!("reaching the UI dev server: {e:#}. Is Vite running?"),
            ),
        }
    }

    async fn send(&self, mut req: Request<Incoming>) -> anyhow::Result<Response<Body>> {
        let upgrade = req.headers().contains_key(header::UPGRADE);
        let local = upgrade.then(|| hyper::upgrade::on(&mut req));
        let (mut parts, body) = req.into_parts();
        // Neither the proxy's cookie nor cluster credentials belong in Vite.
        parts.headers.remove(header::COOKIE);
        parts.headers.remove(header::AUTHORIZATION);
        parts.headers.insert(header::HOST, self.authority.parse()?);
        let body = body.collect().await?.to_bytes();
        let req = Request::from_parts(parts, Full::new(body));
        let tcp = tokio::time::timeout(
            Duration::from_secs(3),
            TcpStream::connect((self.host.as_str(), self.port)),
        )
        .await??;
        let mut resp = send_over(tcp, req).await?;
        resp.headers_mut().remove(header::SET_COOKIE);
        if resp.status() == StatusCode::SWITCHING_PROTOCOLS
            && let Some(local) = local
        {
            let remote = hyper::upgrade::on(&mut resp);
            tokio::spawn(async move {
                if let (Ok(a), Ok(b)) = tokio::join!(local, remote) {
                    let _ =
                        tokio::io::copy_bidirectional(&mut TokioIo::new(a), &mut TokioIo::new(b))
                            .await;
                }
            });
            let (parts, _) = resp.into_parts();
            return Ok(Response::from_parts(
                parts,
                Either::Right(Either::Right(Empty::new())),
            ));
        }
        Ok(resp.map(Either::Left))
    }
}
