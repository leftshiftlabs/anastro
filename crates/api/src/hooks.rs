//! The hooks listener (§11.5): everything the Cloudflare tunnel's hooks
//! hostname reaches, on a loopback port of its own. Not the API router: a
//! request here gets GitHub's webhook and setup redirect, triggers' and
//! Linear's webhooks (`/hooks/triggers/{id}`, `/hooks/linear`), the redirect
//! store's landing page, the signed `/.well-known/anastro`, and `/healthz`,
//! and nothing else, whatever its path.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anastro_api_types::SignedConfig;
use axum::Router;
use axum::extract::{Request, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};

use crate::AppState;
use crate::cluster::integrations::{github, linear, redirects};
use crate::cluster::triggers;

/// GitHub's webhooks are the largest thing that comes in here.
const MAX_BODY: usize = 5 << 20;
/// Requests a minute from one client (`CF-Connecting-IP`).
const PER_SOURCE: u32 = 300;
/// Sources tracked at once: past it, new sources wait for windows to end.
const MAX_SOURCES: usize = 10_000;
/// Requests handled at once, from everyone.
const IN_FLIGHT: usize = 64;
/// How long one request may take, its body included.
const TIMEOUT: Duration = Duration::from_secs(30);

/// The hooks listener's router. `node_config` is the node's signed config,
/// which carries the well-known document `cluster apply` signed.
pub fn app(state: AppState, node_config: Option<PathBuf>) -> Router {
    let limiter = Arc::new(Limiter::default());
    Router::new()
        .route(
            "/v1/integrations/github/webhook",
            post(github::github_webhook),
        )
        .route("/v1/integrations/github/setup", get(github::github_setup))
        .route("/hooks/triggers/{id}", post(triggers::webhook))
        .route("/hooks/linear", post(linear::webhook))
        .route("/v1/redirects/{flow}", get(redirects::land))
        .with_state(state)
        .route(
            "/.well-known/anastro",
            get(move || wellknown(node_config.clone())),
        )
        .route("/healthz", get(|| async { "ok" }))
        .fallback(|| async { StatusCode::NOT_FOUND })
        .layer(axum::middleware::from_fn_with_state(limiter, limit))
        .layer(axum::extract::DefaultBodyLimit::max(MAX_BODY))
        // The path only: redirects' query strings carry codes and states.
        .layer(
            tower_http::trace::TraceLayer::new_for_http().make_span_with(|req: &Request| {
                tracing::debug_span!("hooks", method = %req.method(), path = %req.uri().path())
            }),
        )
}

/// The well-known document as the operator signed it: clients check the
/// signature themselves, since this hostname's TLS ends at Cloudflare.
async fn wellknown(node_config: Option<PathBuf>) -> Response {
    let signed = node_config
        .and_then(|p| std::fs::read(p).ok())
        .and_then(|b| serde_json::from_slice::<SignedConfig>(&b).ok())
        .and_then(|c| c.wellknown);
    match signed {
        Some(wk) => {
            let mut res = axum::Json(wk).into_response();
            res.headers_mut().insert(
                header::CACHE_CONTROL,
                HeaderValue::from_static("public, max-age=60"),
            );
            res
        }
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

struct Limiter {
    windows: Mutex<HashMap<String, (Instant, u32)>>,
    in_flight: tokio::sync::Semaphore,
}

impl Default for Limiter {
    fn default() -> Self {
        Self {
            windows: Mutex::default(),
            in_flight: tokio::sync::Semaphore::new(IN_FLIGHT),
        }
    }
}

/// The bucket a source counts against: an IPv6 address by its /64, which
/// one host can have all of.
fn bucket(source: &str) -> String {
    match source.parse::<std::net::IpAddr>() {
        Ok(std::net::IpAddr::V6(v6)) => {
            let s = v6.segments();
            format!("{:x}:{:x}:{:x}:{:x}::/64", s[0], s[1], s[2], s[3])
        }
        Ok(ip) => ip.to_string(),
        Err(_) => source.chars().take(64).collect(),
    }
}

/// Per-source limits keyed on `CF-Connecting-IP`, which only Cloudflare's
/// edge sets in front of this listener; without it (a request from this
/// node), one shared bucket.
async fn limit(State(limiter): State<Arc<Limiter>>, req: Request, next: Next) -> Response {
    let source = bucket(
        req.headers()
            .get("cf-connecting-ip")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("local"),
    );
    let allowed = {
        let mut windows = limiter.windows.lock().expect("limiter lock");
        if windows.len() >= MAX_SOURCES && !windows.contains_key(&source) {
            windows.retain(|_, (at, _)| at.elapsed() < Duration::from_secs(60));
            // Never start everyone's windows over: that lifts every limit.
            if windows.len() >= MAX_SOURCES {
                return StatusCode::TOO_MANY_REQUESTS.into_response();
            }
        }
        let now = Instant::now();
        let entry = windows.entry(source).or_insert((now, 0));
        if entry.0.elapsed() >= Duration::from_secs(60) {
            *entry = (now, 0);
        }
        entry.1 += 1;
        entry.1 <= PER_SOURCE
    };
    if !allowed {
        return StatusCode::TOO_MANY_REQUESTS.into_response();
    }
    let Ok(_permit) = limiter.in_flight.try_acquire() else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    match tokio::time::timeout(TIMEOUT, next.run(req)).await {
        Ok(res) => res,
        Err(_) => StatusCode::REQUEST_TIMEOUT.into_response(),
    }
}

#[cfg(test)]
mod tests {
    use super::bucket;

    #[test]
    fn buckets_ipv6_by_64() {
        assert_eq!(
            bucket("2001:db8:1:2:3:4:5:6"),
            bucket("2001:db8:1:2:ffff::1")
        );
        assert_ne!(bucket("2001:db8:1:2::1"), bucket("2001:db8:1:3::1"));
        assert_eq!(bucket("203.0.113.7"), "203.0.113.7");
        assert_eq!(bucket("local"), "local");
    }
}
