//! Client for the anastro-agents sidecar's internal API (§14.9), generated
//! at build time from `api/openapi/agents.json`: `anastrod` never embeds a
//! JavaScript runtime, it calls the sidecar on its own node.

#![allow(clippy::all)]

include!(concat!(env!("OUT_DIR"), "/agents.rs"));

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("agents sidecar: {0}")]
    Http(#[from] reqwest::Error),
    /// The sidecar answered with an error; `problem` is its RFC 9457 body.
    #[error("agents sidecar: {status}: {}", problem.as_ref().and_then(|p| p.detail.as_deref()).unwrap_or(""))]
    Status {
        status: u16,
        problem: Option<Problem>,
    },
}

#[derive(Debug, Clone)]
pub struct Client {
    base: String,
    http: reqwest::Client,
}

impl Client {
    /// `base` is the sidecar's URL, `http://127.0.0.1:7445` by default.
    pub fn new(base: impl Into<String>) -> Self {
        Self {
            base: base.into().trim_end_matches('/').to_owned(),
            http: reqwest::Client::new(),
        }
    }
}

async fn check(res: reqwest::Response) -> Result<reqwest::Response, Error> {
    if res.status().is_success() {
        return Ok(res);
    }
    let status = res.status().as_u16();
    let problem = res.json::<Problem>().await.ok();
    Err(Error::Status { status, problem })
}
