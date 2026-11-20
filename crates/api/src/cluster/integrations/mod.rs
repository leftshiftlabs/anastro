//! Org integrations (§19): the cluster's GitHub App, git credentials for
//! machines, secrets from 1Password through `opd`, and remote MCP servers
//! (§19.9).
//!
//! `apid` holds `integrations/kek`, which seals what it keeps of GitHub (the
//! app's private key and secrets, users' tokens, minted installation tokens)
//! and agents' saves until they're written. 1Password service account tokens
//! are sealed by `opd` with a key `apid` doesn't have. Without the key the
//! endpoints answer 503.

mod agent;
mod gh;
mod git;
pub(crate) mod github;
pub(super) mod issues;
pub(crate) mod linear;
pub mod mcp;
pub(super) mod pulls;
pub(crate) mod redirects;
mod secrets;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use anastro_db::Db;
use anastro_db::integrations::{self as store, SealedRow};
use anastro_integrations::github::{AppKey, Github, GithubError};
use anastro_integrations::mcp::reach::Reach;
use anastro_integrations::opd::{OpError, OpdClient};
use anastro_integrations::seal::{Kek, Sealed};
use axum::http::StatusCode;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use time::OffsetDateTime;
use utoipa_axum::router::OpenApiRouter;

use crate::{ApiError, AppState};

pub(crate) use agent::placed;
pub use agent::router as agent_router;
pub use gh::REPO_HEADER as GH_REPO_HEADER;

/// `integrations/kek`'s HKDF purpose.
pub const PURPOSE: &str = "anastro-integrations/1";

pub fn router() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .merge(github::router())
        .merge(pulls::router())
        .merge(secrets::router())
        .merge(mcp::router())
        .merge(redirects::router())
        .merge(linear::router())
}

/// What `apid` needs for §19; one per process, any node serves any request.
pub struct Integrations {
    kek: Kek,
    github: Option<GithubSettings>,
    /// Linear's API, for orgs' Linear apps (docs/board-automation.md §10.2).
    linear: anastro_integrations::linear::Linear,
    opd: Option<OpdClient>,
    /// `https://<api.public_hostname>`: webhooks and GitHub's redirects.
    public_url: Option<String>,
    /// The app's parsed key, while the stored app is the one it came from.
    app: Mutex<Option<Arc<LoadedApp>>>,
    mcp: mcp::Mcp,
    /// Installation tokens `apid` reads and acts on pull requests with, by
    /// installation, repository and write; never a machine's.
    pr_tokens: pulls::TokenCache,
    /// Installation tokens the API proxy uses for machines' `gh`, never
    /// given to them.
    gh_tokens: gh::TokenCache,
    enforce_branch_prefix: bool,
}

/// `[integrations.github]`.
pub struct GithubSettings {
    pub api: Github,
    /// Check the acting-as user's own access before minting (§19.1).
    pub require_user_access: bool,
}

/// The app's secrets, sealed together in `integrations.github_app`.
#[derive(Serialize, Deserialize)]
struct AppSecrets {
    private_key: String,
    #[serde(default)]
    client_secret: Option<String>,
    #[serde(default)]
    webhook_secret: Option<String>,
}

struct LoadedApp {
    row: store::App,
    key: AppKey,
    secrets: AppSecrets,
}

impl LoadedApp {
    fn bot(&self) -> String {
        format!("{}[bot]", self.row.slug)
    }

    fn bot_email(&self) -> Option<String> {
        self.row
            .bot_user_id
            .map(|id| format!("{id}+{}@users.noreply.github.com", self.bot()))
    }
}

const APP_CONTEXT: &str = "github_app";

impl Integrations {
    pub fn new(kek: Kek) -> Self {
        Self {
            kek,
            github: None,
            linear: Default::default(),
            opd: None,
            public_url: None,
            app: Mutex::default(),
            mcp: mcp::Mcp::new(false, Reach::public(Vec::new())),
            pr_tokens: Default::default(),
            gh_tokens: Default::default(),
            enforce_branch_prefix: false,
        }
    }

    /// Take loopback `http://` MCP servers, for tests and local development.
    pub fn with_mcp_http(mut self) -> Self {
        self.mcp = mcp::Mcp::new(true, Reach::loopback_for_tests());
        self
    }

    /// What MCP servers and their authorization servers may be at (§19.9):
    /// public addresses outside the cluster's networks, unless `[integrations.mcp] allow_private`.
    pub fn with_mcp_reach(mut self, reach: Reach) -> Self {
        self.mcp = mcp::Mcp::new(false, reach);
        self
    }

    pub fn with_github(mut self, api: Github, require_user_access: bool) -> Self {
        self.github = Some(GithubSettings {
            api,
            require_user_access,
        });
        self
    }

    /// Linear's API somewhere else (a fake, in tests).
    pub fn with_linear(mut self, linear: anastro_integrations::linear::Linear) -> Self {
        self.linear = linear;
        self
    }

    pub fn with_git_branch_enforcement(mut self, enabled: bool) -> Self {
        self.enforce_branch_prefix = enabled;
        self
    }

    pub fn with_opd(mut self, opd: OpdClient) -> Self {
        self.opd = Some(opd);
        self
    }

    /// Whether GitHub's webhooks reach this cluster (a public URL).
    pub fn webhooks(&self) -> bool {
        self.public_url.is_some()
    }

    /// The hooks hostname's URL, where webhooks come in.
    pub fn public_url(&self) -> Option<&str> {
        self.public_url.as_deref()
    }

    pub fn with_public_url(mut self, url: Option<String>) -> Self {
        self.public_url = url.map(|u| u.trim_end_matches('/').to_owned());
        self
    }

    /// Seal bytes with `integrations/kek` under `context`: the wrapped key and the ciphertext.
    pub(crate) fn seal_bytes(&self, context: &str, plain: &[u8]) -> (Vec<u8>, Vec<u8>) {
        let s = self.kek.seal(context, plain);
        (s.wrapped_dek, s.ciphertext)
    }

    pub(crate) fn open_bytes(
        &self,
        context: &str,
        dek: &[u8],
        ciphertext: &[u8],
    ) -> Option<Vec<u8>> {
        self.kek
            .open(
                context,
                &Sealed {
                    wrapped_dek: dek.to_vec(),
                    ciphertext: ciphertext.to_vec(),
                },
            )
            .ok()
    }

    fn seal<T: Serialize>(&self, context: &str, value: &T) -> SealedRow {
        let s = self.kek.seal_json(context, value);
        SealedRow {
            wrapped_dek: s.wrapped_dek,
            ciphertext: s.ciphertext,
        }
    }

    fn open<T: serde::de::DeserializeOwned>(
        &self,
        context: &str,
        wrapped_dek: &[u8],
        ciphertext: &[u8],
    ) -> Result<T, ApiError> {
        let sealed = Sealed {
            wrapped_dek: wrapped_dek.to_vec(),
            ciphertext: ciphertext.to_vec(),
        };
        self.kek.open_json(context, &sealed).map_err(|_| {
            tracing::error!(context, "a sealed integration credential doesn't open");
            ApiError::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                "a stored credential doesn't decrypt with this cluster's integrations/kek",
            )
        })
    }

    fn github(&self) -> Result<&GithubSettings, ApiError> {
        self.github.as_ref().ok_or_else(|| {
            ApiError::new(
                StatusCode::SERVICE_UNAVAILABLE,
                "GitHub isn't enabled on this cluster ([integrations.github] enabled)",
            )
        })
    }

    /// Whether 1Password is on: `opd` runs only with `[integrations.onepassword]`.
    pub fn onepassword(&self) -> bool {
        self.opd.is_some()
    }

    fn opd(&self) -> Result<&OpdClient, ApiError> {
        self.opd.as_ref().ok_or_else(|| {
            ApiError::new(
                StatusCode::SERVICE_UNAVAILABLE,
                "1Password isn't enabled on this cluster ([integrations.onepassword] enabled)",
            )
        })
    }

    /// Drop what this process holds of a removed app: its key and the
    /// installation tokens it minted.
    fn forget_app(&self) {
        *self.app.lock().expect("app cache") = None;
        self.pr_tokens.lock().expect("token cache").clear();
        self.gh_tokens.lock().expect("token cache").clear();
    }

    /// The cluster's app, if one is registered.
    async fn try_app(&self, db: &Db) -> Result<Option<Arc<LoadedApp>>, ApiError> {
        let Some(row) = store::app(db).await? else {
            return Ok(None);
        };
        let cached = self.app.lock().expect("app cache").clone();
        if let Some(app) =
            cached.filter(|a| a.row.app_id == row.app_id && a.row.created_at == row.created_at)
        {
            return Ok(Some(app));
        }
        let secrets: AppSecrets = self.open(APP_CONTEXT, &row.wrapped_dek, &row.ciphertext)?;
        let key = AppKey::new(row.app_id as u64, &secrets.private_key).map_err(|e| {
            ApiError::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("the GitHub App's key: {e}"),
            )
        })?;
        let app = Arc::new(LoadedApp { row, key, secrets });
        *self.app.lock().expect("app cache") = Some(app.clone());
        Ok(Some(app))
    }

    async fn app(&self, db: &Db) -> Result<Arc<LoadedApp>, ApiError> {
        self.try_app(db).await?.ok_or_else(|| {
            ApiError::new(
                StatusCode::CONFLICT,
                "this cluster has no GitHub App yet: `anastroctl apps github setup create`",
            )
        })
    }
}

fn integrations(state: &AppState) -> Result<(&Arc<Integrations>, &Db), ApiError> {
    let db = crate::cluster::db(state)?;
    let i = state.integrations.as_ref().ok_or_else(|| {
        ApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "integrations aren't enabled on this cluster (the integrations/kek secret)",
        )
    })?;
    Ok((i, db))
}

/// A one-time state: 256 random bits, kept only as its hash.
fn new_state() -> (String, Vec<u8>) {
    let state = data_encoding::BASE64URL_NOPAD.encode(&anastro_integrations::seal::random::<32>());
    let hash = state_hash(&state);
    (state, hash)
}

fn state_hash(state: &str) -> Vec<u8> {
    Sha256::digest(state.as_bytes()).to_vec()
}

fn github_error(e: GithubError) -> ApiError {
    let status = match &e {
        GithubError::Status { status: 404, .. } => StatusCode::NOT_FOUND,
        GithubError::Status {
            status: 401 | 403, ..
        } => StatusCode::BAD_GATEWAY,
        GithubError::Status {
            status: 422 | 400, ..
        }
        | GithubError::Invalid(_) => StatusCode::BAD_REQUEST,
        GithubError::RateLimited { .. } => StatusCode::SERVICE_UNAVAILABLE,
        _ => StatusCode::BAD_GATEWAY,
    };
    ApiError::new(status, e.to_string())
}

fn op_error(e: OpError) -> ApiError {
    let status = match &e {
        OpError::Auth { .. } | OpError::Failed { .. } => StatusCode::BAD_GATEWAY,
        OpError::RateLimited { .. } => StatusCode::SERVICE_UNAVAILABLE,
        OpError::NotFound { .. } => StatusCode::NOT_FOUND,
        OpError::Invalid { .. } => StatusCode::BAD_REQUEST,
    };
    ApiError::new(status, e.to_string())
}

/// The background work of §19 every `apid` runs, each pass safe on any
/// number of nodes at once: revoking installation tokens whose access is
/// gone, and writing queued saves to 1Password with backoff.
pub fn spawn(state: AppState) {
    let Some(i) = state.integrations.clone() else {
        return;
    };
    let Some(db) = state.db.clone() else {
        return;
    };
    if i.github.is_some() {
        let (i, db) = (i.clone(), db.clone());
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_secs(30)).await;
                if let Err(e) = github::revoke_lost(&i, &db).await {
                    tracing::warn!(error = %e, "revoking git credentials");
                }
            }
        });
    }
    if i.opd.is_some() {
        tokio::spawn(async move {
            loop {
                match secrets::write_next(&i, &db).await {
                    Ok(true) => continue,
                    Ok(false) => {}
                    Err(e) => tracing::warn!(error = %e, "writing saved secrets"),
                }
                tokio::time::sleep(Duration::from_secs(5)).await;
            }
        });
    }
}

/// One pass of both, for tests.
pub async fn run_once(state: &AppState) -> Result<(), ApiError> {
    let (i, db) = integrations(state)?;
    if i.github.is_some() {
        github::revoke_lost(i, db).await?;
    }
    if i.opd.is_some() {
        while secrets::write_next(i, db).await? {}
    }
    Ok(())
}

fn now() -> OffsetDateTime {
    OffsetDateTime::now_utc()
}
