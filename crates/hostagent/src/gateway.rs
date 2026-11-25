//! The inference and Git gateways from inside a machine (§17.4, §19.2). Machines can't reach
//! the control plane over IP (§2.3): programs in one call the guest agent's
//! loopback listener (`OPENAI_BASE_URL`), which relays each connection over
//! vsock to the machine's gateway port here, a Unix socket beside its vsock
//! socket, so the socket names the machine. This end speaks HTTP/1.1 and
//! passes model endpoints and the scoped Git broker on to `apid`, on the agent's
//! own connection, as `/v1/agent/machines/{id}/inference/...`, where `apid`
//! takes nothing but a machine token for this machine. Nothing else of the
//! control plane is reachable from a machine this way.
//!
//! Requests for GitHub's API (`Host: api.github.com`, from the guest's `gh`)
//! go to `apid`'s GitHub proxy, which adds a token the machine never holds.
//!
//! A process that started with an older token of this boot (the host agent
//! renews them before they expire) has the current one swapped in.

use std::convert::Infallible;
use std::sync::Arc;

use anastro_agent_proto::secrets::{GITHUB_API_HOST, GITHUB_REPO_HEADER, gateway_path};
use bytes::Bytes;
use http_body_util::combinators::BoxBody;
use http_body_util::{BodyExt, Full, Limited};
use hyper::header::{self, HeaderMap, HeaderName};
use hyper::{Request, Response, StatusCode};
use hyper_util::rt::TokioIo;
use tokio::net::UnixListener;

use crate::secrets::Delivery;
use crate::vm::Machine;

pub type GatewayBody = BoxBody<Bytes, hyper::Error>;
pub type GatewayRequest = Request<Full<Bytes>>;

/// As the gateway's own limit: Pi sends a whole context each turn.
const MAX_REQUEST: usize = 64 << 20;

/// The machine's gateway port, while it exists.
pub async fn serve(listener: UnixListener, m: Arc<Machine>, delivery: Arc<Delivery>) {
    loop {
        let Ok((stream, _)) = listener.accept().await else {
            return;
        };
        let (m, delivery) = (m.clone(), delivery.clone());
        tokio::spawn(async move {
            let service = hyper::service::service_fn(move |req| {
                let (m, delivery) = (m.clone(), delivery.clone());
                async move { Ok::<_, Infallible>(forward(&delivery, &m, req).await) }
            });
            if let Err(e) = hyper::server::conn::http1::Builder::new()
                .serve_connection(TokioIo::new(stream), service)
                .await
            {
                tracing::debug!(error = %e, "gateway connection from a machine");
            }
        });
    }
}

/// One request from inside `m`.
pub async fn forward<B>(delivery: &Delivery, m: &Machine, req: Request<B>) -> Response<GatewayBody>
where
    B: hyper::body::Body<Data = Bytes>,
    B::Error: Into<Box<dyn std::error::Error + Send + Sync>>,
{
    let (parts, body) = req.into_parts();
    let host = parts
        .headers
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .map(|h| h.split(':').next().unwrap_or(h));
    if host.is_some_and(|h| h.eq_ignore_ascii_case(GITHUB_API_HOST)) {
        return github(delivery, m, parts, body).await;
    }
    let path = parts
        .uri
        .path_and_query()
        .map(|p| p.as_str())
        .unwrap_or("/");
    let git = path.strip_prefix("/v1/git/");
    let git_commit = path == "/v1/git-commit" && parts.method == hyper::Method::POST;
    let Some(rest) = path
        .strip_prefix("/v1/inference/")
        .filter(|rest| gateway_path(parts.method.as_str(), rest))
        .or(git)
        .or(git_commit.then_some(""))
    else {
        return local(
            StatusCode::NOT_FOUND,
            "only the inference gateway's model endpoints (/v1/inference/...) are served here",
        );
    };
    let body = match Limited::new(body, MAX_REQUEST).collect().await {
        Ok(b) => b.to_bytes(),
        Err(e) => {
            return local(
                StatusCode::BAD_REQUEST,
                &format!("reading the request: {e}"),
            );
        }
    };
    if git.is_some() || git_commit {
        let valid = if git_commit {
            true
        } else {
            let path = rest.split('?').next().unwrap_or(rest);
            let fields: Vec<_> = path.split('/').collect();
            (fields.len() == 3 || fields.len() == 4)
                && fields[..2].iter().all(|v| {
                    !v.is_empty()
                        && v.bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
                })
                && ((parts.method == hyper::Method::GET
                    && fields.len() == 4
                    && fields[2] == "info"
                    && fields[3] == "refs"
                    && rest.ends_with("?service=git-receive-pack"))
                    || (parts.method == hyper::Method::POST && fields[2] == "git-receive-pack"))
        };
        if !valid || parts.headers.contains_key("content-encoding") {
            return local(StatusCode::BAD_REQUEST, "unsupported git proxy request");
        }
        if !git_commit && parts.method == hyper::Method::POST {
            let session = delivery.session(m).await;
            if session
                .env
                .get("ANASTRO_GIT_ENFORCE_BRANCH_PREFIX")
                .map(String::as_str)
                == Some("true")
            {
                let Some(prefix) = session.env.get("ANASTRO_GIT_BRANCH_PREFIX") else {
                    return local(StatusCode::FORBIDDEN, "branch policy is unavailable");
                };
                if let Err(error) = anastro_agent_proto::git::check_push(&body, prefix) {
                    return local(StatusCode::FORBIDDEN, error);
                }
            }
        }
        let suffix = if git_commit {
            "git-commit".to_owned()
        } else {
            format!("git/{rest}")
        };
        let mut builder = Request::builder()
            .method(parts.method)
            .uri(format!("/v1/agent/machines/{}/{suffix}", m.id))
            .header(header::HOST, "anastro");
        if let Some(content_type) = parts.headers.get(header::CONTENT_TYPE) {
            builder = builder.header(header::CONTENT_TYPE, content_type);
        }
        let request = builder
            .body(Full::new(body))
            .expect("validated git request");
        return match delivery.source().gateway(m.id, request).await {
            Ok(response) => response,
            Err(error) => local(
                StatusCode::BAD_GATEWAY,
                &format!("reaching the git broker: {error:#}"),
            ),
        };
    }
    let presented = token(&parts.headers);
    let mut swapped = match presented {
        Some(t) => delivery.swap_token(m, t, false).await,
        None => None,
    };
    let mut retried = false;
    loop {
        let token = swapped.as_deref().or(presented);
        let req = match upstream(&parts.method, &parts.headers, m, rest, token, body.clone()) {
            Ok(r) => r,
            Err(e) => return local(StatusCode::BAD_REQUEST, &e.to_string()),
        };
        // A model call is the machine at work, for idle spin-down (§14.2).
        m.touch();
        let resp = match delivery.source().gateway(m.id, req).await {
            Ok(r) => r,
            Err(e) => {
                return local(
                    StatusCode::BAD_GATEWAY,
                    &format!("reaching the control plane: {e:#}"),
                );
            }
        };
        // Our token, refused: revoked when the machine was attached or
        // detached, say. A new one, once.
        if resp.status() == StatusCode::UNAUTHORIZED && swapped.is_some() && !retried {
            retried = true;
            let renewed = delivery.swap_token(m, presented.unwrap_or(""), true).await;
            if renewed.is_some() && renewed != swapped {
                swapped = renewed;
                continue;
            }
        }
        return resp;
    }
}

/// Headers of `gh`'s requests that GitHub reads; never its `Authorization`,
/// which holds only the repository it's for.
const GITHUB_HEADERS: &[&str] = &[
    "accept",
    "content-type",
    "graphql-features",
    "if-modified-since",
    "if-none-match",
    "user-agent",
    "x-github-api-version",
];

/// A request for GitHub's API, to `apid`'s proxy for this machine.
async fn github<B>(
    delivery: &Delivery,
    m: &Machine,
    parts: hyper::http::request::Parts,
    body: B,
) -> Response<GatewayBody>
where
    B: hyper::body::Body<Data = Bytes>,
    B::Error: Into<Box<dyn std::error::Error + Send + Sync>>,
{
    let path = parts
        .uri
        .path_and_query()
        .map(|p| p.as_str())
        .unwrap_or("/");
    let body = match Limited::new(body, MAX_REQUEST).collect().await {
        Ok(b) => b.to_bytes(),
        Err(e) => {
            return local(
                StatusCode::BAD_REQUEST,
                &format!("reading the request: {e}"),
            );
        }
    };
    let mut builder = Request::builder()
        .method(parts.method)
        .uri(format!(
            "/v1/agent/machines/{}/github/{}",
            m.id,
            path.trim_start_matches('/')
        ))
        .header(header::HOST, "anastro");
    for name in GITHUB_HEADERS {
        if let Some(v) = parts.headers.get(*name) {
            builder = builder.header(*name, v);
        }
    }
    let repo = parts
        .headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.split_once(' '))
        .map(|(_, r)| r.trim());
    if let Some(r) = repo.filter(|r| !r.is_empty()) {
        builder = builder.header(GITHUB_REPO_HEADER, r);
    }
    let Ok(request) = builder.body(Full::new(body)) else {
        return local(StatusCode::BAD_REQUEST, "unsupported GitHub request");
    };
    m.touch();
    match delivery.source().gateway(m.id, request).await {
        Ok(response) => response,
        Err(error) => local(
            StatusCode::BAD_GATEWAY,
            &format!("reaching Anastro's GitHub proxy: {error:#}"),
        ),
    }
}

/// A gateway token from `Authorization: Bearer` or `x-api-key`, as the
/// gateway reads it.
fn token(h: &HeaderMap) -> Option<&str> {
    h.get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer ").or(v.strip_prefix("bearer ")))
        .or_else(|| h.get("x-api-key").and_then(|v| v.to_str().ok()))
        .map(str::trim)
}

/// Hop-by-hop headers, and the credentials, which go as one bearer token.
fn dropped(name: &HeaderName) -> bool {
    matches!(
        name.as_str(),
        "host"
            | "connection"
            | "keep-alive"
            | "proxy-connection"
            | "proxy-authorization"
            | "te"
            | "trailer"
            | "transfer-encoding"
            | "upgrade"
            | "content-length"
            | "authorization"
            | "x-api-key"
            // The control plane's audit records name requests by it.
            | "x-request-id"
    )
}

fn upstream(
    method: &hyper::Method,
    headers: &HeaderMap,
    m: &Machine,
    rest: &str,
    token: Option<&str>,
    body: Bytes,
) -> Result<GatewayRequest, hyper::http::Error> {
    let mut req = Request::builder()
        .method(method.clone())
        .uri(format!("/v1/agent/machines/{}/inference/{rest}", m.id))
        .header(header::HOST, "anastro");
    for (k, v) in headers {
        if !dropped(k) {
            req = req.header(k, v);
        }
    }
    if let Some(t) = token {
        req = req.header(header::AUTHORIZATION, format!("Bearer {t}"));
    }
    req.body(Full::new(body))
}

fn local(status: StatusCode, detail: &str) -> Response<GatewayBody> {
    let body = serde_json::json!({
        "type": "about:blank",
        "title": "anastro host agent",
        "status": status.as_u16(),
        "detail": detail,
    });
    Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, "application/problem+json")
        .body(
            Full::new(Bytes::from(body.to_string()))
                .map_err(|never| match never {})
                .boxed(),
        )
        .expect("a valid response")
}
