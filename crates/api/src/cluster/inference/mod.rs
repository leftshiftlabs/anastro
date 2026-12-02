//! Inference (§17): accounts linked per org, the gateway Pi sessions call, and
//! the gateway tokens they call it with.
//!
//! `apid` holds two keys for it, delivered like the node's other secrets:
//! `inference/kek`, which seals account credentials (§8.2), and
//! `tokens/signing_key`, which signs gateway tokens. Without them the
//! endpoints answer 503.

mod accounts;
pub(crate) mod agent;
mod gateway;
mod reach;
pub mod rekey;
pub mod usage;

pub(crate) use gateway::{OnBehalf, Serving, complete, sample, sample_with, serving_pinned};

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anastro_api_types::inference::{AccountStatus, AccountUsage, InferenceAccount, UsageProbe};
use anastro_db::Db;
use anastro_db::inference::{self as store, Account, Profile, SealedRow};
use anastro_inference::claude::{self, ClaudeConfig};
use anastro_inference::codex::{self, CodexConfig, CodexModel, RefreshError};
use anastro_inference::{AccountKind, Claims, Credential, Kek, Sealed, Signer, TokenKind};
use axum::http::{HeaderName, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use time::OffsetDateTime;
use utoipa_axum::router::OpenApiRouter;
use uuid::Uuid;

use crate::{ApiError, AppState};

pub fn router() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .merge(accounts::router())
        .merge(gateway::router())
        .merge(rekey::router())
        .merge(usage::router())
}

/// The longest personal token by default (`inference.token_ttl.personal_max`).
pub const PERSONAL_MAX: Duration = Duration::from_secs(24 * 3600);

/// The gateway's keys, provider configuration and credential cache. One per
/// `apid`; any node serves any request.
pub struct Inference {
    kek: Kek,
    signer: Signer,
    codex: CodexConfig,
    /// How Claude logins sign in and refresh, and where their usage is read.
    claude: ClaudeConfig,
    http: reqwest::Client,
    /// The node-local agents sidecar, which runs the native subscription runtimes (Claude Code, Antigravity).
    agents: Option<anastro_agents_client::Client>,
    personal_max: Duration,
    allow_machine_tokens: bool,
    /// The kinds orgs may link (`inference.account_kinds`); empty for all.
    kinds: Vec<AccountKind>,
    /// Accept `http://` base URLs (tests and development only).
    allow_http_base_urls: bool,
    /// Decrypted credentials, in memory only, by account and version (§17.3).
    cache: Mutex<HashMap<Uuid, (i64, Arc<Credential>)>>,
    /// Each Codex account's models, as the backend last listed them.
    codex_models: Mutex<HashMap<Uuid, Listed>>,
    /// Where Claude subscription accounts read Anthropic's model catalog.
    claude_api: String,
    /// Each Claude subscription account's model catalog, as Anthropic last
    /// gave it (empty when it refused).
    claude_catalog: Mutex<HashMap<Uuid, Catalog>>,
}

/// When the catalog was read for an account, and what it held.
type Catalog = (Instant, Arc<gateway::ClaudeCatalog>);

/// When the backend listed an account's models, and what it listed.
type Listed = (Instant, Arc<Vec<CodexModel>>);

impl Inference {
    pub fn new(kek: Kek, signer: Signer) -> Self {
        Self {
            kek,
            signer,
            codex: CodexConfig::pinned(),
            claude: ClaudeConfig::pinned(),
            http: reach::client(false),
            agents: None,
            personal_max: PERSONAL_MAX,
            allow_machine_tokens: false,
            kinds: Vec::new(),
            allow_http_base_urls: false,
            cache: Mutex::default(),
            codex_models: Mutex::default(),
            claude_api: anastro_inference::provider::ANTHROPIC_BASE.into(),
            claude_catalog: Mutex::default(),
        }
    }

    pub fn with_codex(mut self, codex: CodexConfig) -> Self {
        self.codex = codex;
        self
    }

    /// Read Claude subscription accounts' model catalog, usage and resets
    /// from `base` (tests).
    pub fn with_claude_api(mut self, base: &str) -> Self {
        self.claude_api = base.trim_end_matches('/').into();
        self.claude.api = self.claude_api.clone();
        self
    }

    pub fn with_claude(mut self, claude: ClaudeConfig) -> Self {
        self.claude = claude;
        self
    }

    pub fn with_agents(mut self, sidecar: anastro_agents_client::Client) -> Self {
        self.agents = Some(sidecar);
        self
    }

    pub fn with_personal_max(mut self, max: Duration) -> Self {
        self.personal_max = max;
        self
    }

    /// `inference.policy.allow_machine_tokens`.
    pub fn with_machine_tokens(mut self, allow: bool) -> Self {
        self.allow_machine_tokens = allow;
        self
    }

    pub fn with_account_kinds(mut self, kinds: Vec<AccountKind>) -> Self {
        self.kinds = kinds;
        self
    }

    pub fn with_http_base_urls(mut self, allow: bool) -> Self {
        self.allow_http_base_urls = allow;
        self.http = reach::client(allow);
        self
    }

    /// A thread token for the Pi Durable sidecar (§17.4): bound to the thread,
    /// its acting-as user and the accounts it may use, and expiring with the
    /// thread's lease. Mint a new one on each lease renewal.
    pub fn mint_thread_token(&self, grant: ThreadGrant) -> String {
        self.signer.mint(&Claims {
            kind: TokenKind::Thread,
            id: Uuid::now_v7(),
            org: grant.org,
            acting_as: grant.acting_as,
            project: Some(grant.project),
            thread: Some(grant.thread),
            machine: None,
            accounts: grant.accounts,
            models: grant.models,
            iat: OffsetDateTime::now_utc().unix_timestamp(),
            exp: grant.expires_at.unix_timestamp(),
        })
    }

    /// `inference.policy.allow_machine_tokens`: machine tokens are minted and
    /// taken at all (and then only for projects that turn them on).
    pub fn machine_tokens_allowed(&self) -> bool {
        self.allow_machine_tokens
    }

    /// A machine token, for agents a user runs inside a machine (§17.4). Only
    /// with `inference.policy.allow_machine_tokens`.
    pub fn mint_machine_token(&self, grant: MachineGrant) -> Option<String> {
        self.allow_machine_tokens.then(|| {
            self.signer.mint(&Claims {
                kind: TokenKind::Machine,
                id: Uuid::now_v7(),
                org: grant.org,
                acting_as: grant.acting_as,
                project: Some(grant.project),
                thread: grant.thread,
                machine: Some(grant.machine),
                accounts: grant.accounts,
                models: Vec::new(),
                iat: grant.issued_at.unix_timestamp(),
                exp: grant.expires_at.unix_timestamp(),
            })
        })
    }

    pub fn verify(&self, token: &str) -> Result<Claims, anastro_inference::token::TokenError> {
        self.signer.verify(token, OffsetDateTime::now_utc())
    }

    fn seal(&self, org: Uuid, account: Uuid, version: i64, cred: &Credential) -> SealedRow {
        let plain = serde_json::to_vec(cred).expect("credential serializes");
        let sealed = self.kek.seal(org, account, version, &plain);
        SealedRow {
            version,
            wrapped_dek: sealed.wrapped_dek,
            ciphertext: sealed.ciphertext,
        }
    }

    fn open(&self, org: Uuid, account: Uuid, row: &SealedRow) -> Result<Credential, ApiError> {
        let plain = self
            .kek
            .open(
                org,
                account,
                row.version,
                &Sealed {
                    wrapped_dek: row.wrapped_dek.clone(),
                    ciphertext: row.ciphertext.clone(),
                },
            )
            .map_err(|e| {
                tracing::error!(%account, error = %e, "opening inference credentials");
                ApiError::new(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "the account's credentials don't decrypt with this cluster's inference key",
                )
            })?;
        serde_json::from_slice(&plain)
            .map_err(|_| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, "bad credential"))
    }

    fn cache(&self, account: Uuid, version: i64, cred: Credential) -> (i64, Arc<Credential>) {
        let cred = Arc::new(cred);
        self.cache
            .lock()
            .expect("cache lock")
            .insert(account, (version, cred.clone()));
        (version, cred)
    }

    /// The account's current credential: from memory when its version is
    /// current, else from Postgres. A stale Codex access token is refreshed.
    /// Returns the credential and its version.
    async fn credential(
        &self,
        db: &Db,
        account: &Account,
    ) -> Result<(i64, Arc<Credential>), Refused> {
        let cached = self
            .cache
            .lock()
            .expect("cache lock")
            .get(&account.id)
            .filter(|(v, _)| *v == account.credential_version)
            .cloned();
        let (version, cred) = match cached {
            Some(c) => c,
            None => {
                let row = store::credentials(db, account.id)
                    .await?
                    .ok_or_else(|| Refused::needs_reauth(account, "no credentials"))?;
                let cred = self.open(account.org_id, account.id, &row)?;
                self.cache(account.id, row.version, cred)
            }
        };
        let now = OffsetDateTime::now_utc();
        match &*cred {
            Credential::Codex(t) if t.stale(now) => self.refresh(db, account, version).await,
            Credential::ClaudeOauth(t) if t.stale(now) => self.refresh(db, account, version).await,
            _ => Ok((version, cred)),
        }
    }

    /// Refresh a Codex or Claude login under the account's lock (§17.3). If another
    /// node refreshed since `seen` was read, its tokens are used instead:
    /// refresh tokens rotate, so two refreshes would break the account.
    async fn refresh(
        &self,
        db: &Db,
        account: &Account,
        seen: i64,
    ) -> Result<(i64, Arc<Credential>), Refused> {
        let mut conn = db.write().await?;
        let mut tx = conn.begin().await?;
        store::lock_account(&mut tx, account.id).await?;
        let row = store::credentials_in(&mut tx, account.id)
            .await?
            .ok_or_else(|| Refused::needs_reauth(account, "no credentials"))?;
        let cred = self.open(account.org_id, account.id, &row)?;
        if row.version != seen {
            tx.commit().await?;
            return Ok(self.cache(account.id, row.version, cred));
        }
        let refreshed = match &cred {
            Credential::Codex(tokens) => {
                codex::refresh(&self.http, &self.codex, tokens)
                    .await
                    .map(|new| {
                        let claims = codex::id_claims(&new.id_token);
                        let profile = Profile {
                            plan: claims.plan,
                            provider_account: new.account_id.clone(),
                            email: claims.email,
                        };
                        (profile, Credential::Codex(new))
                    })
            }
            Credential::ClaudeOauth(tokens) => claude::refresh(&self.http, &self.claude, tokens)
                .await
                .map(|new| {
                    let profile = Profile {
                        plan: None,
                        provider_account: new.account_uuid.clone(),
                        email: new.email.clone(),
                    };
                    (profile, Credential::ClaudeOauth(new))
                }),
            _ => {
                tx.commit().await?;
                return Ok(self.cache(account.id, row.version, cred));
            }
        };
        match refreshed {
            Ok((profile, new)) => {
                let version = store::save_refreshed(&mut tx, account.id, &profile, |v| {
                    self.seal(account.org_id, account.id, v, &new)
                })
                .await?;
                tx.commit().await?;
                tracing::info!(account = %account.id, version, "refreshed inference credentials");
                Ok(self.cache(account.id, version, new))
            }
            Err(RefreshError::Rejected(detail)) => {
                let detail = format!(
                    "the provider refused to refresh the login ({detail}); re-authenticate it"
                );
                store::set_status(&mut tx, account.id, "needs_reauth", Some(&detail), None).await?;
                tx.commit().await?;
                Err(Refused::needs_reauth(account, &detail))
            }
            Err(RefreshError::Transient(detail)) => {
                tracing::warn!(account = %account.id, detail, "refreshing inference credentials");
                Err(Refused::new(
                    StatusCode::BAD_GATEWAY,
                    "upstream",
                    format!("refreshing {}'s login failed: {detail}", account.label),
                ))
            }
        }
    }
}

/// What a thread token is bound to (§17.4).
#[derive(Debug, Clone)]
pub struct ThreadGrant {
    pub org: Uuid,
    pub project: Uuid,
    pub thread: Uuid,
    /// The user the thread acts as (§18.6).
    pub acting_as: Uuid,
    /// Accounts it may use, in order of preference; empty for the org's.
    pub accounts: Vec<Uuid>,
    pub models: Vec<String>,
    /// The end of the thread's lease.
    pub expires_at: OffsetDateTime,
}

/// What a machine token is bound to (§17.4).
#[derive(Debug, Clone)]
pub struct MachineGrant {
    pub org: Uuid,
    pub project: Uuid,
    pub machine: Uuid,
    pub thread: Option<Uuid>,
    pub acting_as: Uuid,
    pub accounts: Vec<Uuid>,
    /// Not before the machine's `revoked_before` (whole seconds round down,
    /// and a token is revoked when that's later than its issue).
    pub issued_at: OffsetDateTime,
    pub expires_at: OffsetDateTime,
}

fn inference(state: &AppState) -> Result<&Arc<Inference>, ApiError> {
    state.inference.as_ref().ok_or_else(|| {
        ApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "inference isn't enabled on this cluster ([inference] enabled, and the inference/kek and tokens/signing_key secrets)",
        )
    })
}

/// The header naming why the gateway refused a request, for callers (the
/// sidecar pauses a thread on `limited`, `budget` or `needs_reauth`).
pub const ERROR_HEADER: &str = "anastro-inference-error";

/// A refusal with a reason code: problem+json plus [`ERROR_HEADER`] and,
/// for limits, `retry-after`.
#[derive(Debug)]
pub struct Refused {
    status: StatusCode,
    code: &'static str,
    detail: String,
    retry_after: Option<u64>,
    reset_at: Option<OffsetDateTime>,
}

impl Refused {
    fn new(status: StatusCode, code: &'static str, detail: impl Into<String>) -> Self {
        Self {
            status,
            code,
            detail: detail.into(),
            retry_after: None,
            reset_at: None,
        }
    }

    fn needs_reauth(account: &Account, detail: &str) -> Self {
        Self::new(
            StatusCode::FORBIDDEN,
            "needs_reauth",
            format!(
                "inference account {:?} needs re-authentication: {detail}",
                account.label
            ),
        )
    }

    fn limited(account: &Account, until: OffsetDateTime) -> Self {
        let secs = (until - OffsetDateTime::now_utc()).whole_seconds().max(1) as u64;
        Self {
            retry_after: Some(secs),
            reset_at: Some(until),
            ..Self::new(
                StatusCode::TOO_MANY_REQUESTS,
                "limited",
                format!(
                    "limit reached on {:?}, resets at {}",
                    account.label,
                    until
                        .format(&time::format_description::well_known::Rfc3339)
                        .unwrap_or_default()
                ),
            )
        }
    }
}

impl From<ApiError> for Refused {
    fn from(e: ApiError) -> Self {
        Self::new(e.status, "error", e.detail.unwrap_or_default())
    }
}

impl From<sqlx::Error> for Refused {
    fn from(e: sqlx::Error) -> Self {
        ApiError::from(e).into()
    }
}

impl IntoResponse for Refused {
    fn into_response(self) -> Response {
        let mut res = ApiError::new(self.status, self.detail).into_response();
        let h = res.headers_mut();
        h.insert(
            HeaderName::from_static(ERROR_HEADER),
            HeaderValue::from_static(self.code),
        );
        if let Some(s) = self.retry_after {
            h.insert(header::RETRY_AFTER, HeaderValue::from(s));
        }
        res
    }
}

fn account_view(a: Account) -> InferenceAccount {
    let usage = usage_view(
        &kind_of(&a),
        &a.limits,
        a.usage.as_ref(),
        OffsetDateTime::now_utc(),
    );
    let status = match a.status.as_str() {
        // A limit that has reset reads as active until the next request says otherwise.
        "limited"
            if a.limited_until
                .is_none_or(|t| t <= OffsetDateTime::now_utc()) =>
        {
            AccountStatus::Active
        }
        "limited" => AccountStatus::Limited,
        "needs_reauth" => AccountStatus::NeedsReauth,
        "not_eligible" => AccountStatus::NotEligible,
        "revoked" => AccountStatus::Revoked,
        _ => AccountStatus::Active,
    };
    InferenceAccount {
        id: a.id,
        org: a.org_id,
        kind: a.kind,
        label: a.label,
        status,
        status_detail: a.status_detail,
        limited_until: a.limited_until.filter(|_| status == AccountStatus::Limited),
        base_url: a.base_url,
        plan: a.plan,
        account_id: a.provider_account,
        email: a.email,
        usage,
        limits: a.limits,
        credential_version: a.credential_version,
        default: a.is_default,
        daily_token_budget: a.daily_token_budget,
        linked_by: a.linked_by,
        linked_at: a.linked_at,
        last_refresh: a.last_refresh,
    }
}

/// The account's usage as people see it: per window, the newer of the last
/// probe and what responses since reported; a window past its reset reads as
/// unused.
fn usage_view(
    kind: &AccountKind,
    limits: &serde_json::Value,
    probed: Option<&serde_json::Value>,
    now: OffsetDateTime,
) -> Option<AccountUsage> {
    use anastro_inference::usage::{Window, from_limits};
    let stamp = |v: Option<&serde_json::Value>| {
        v.and_then(|v| v.as_str()).and_then(|s| {
            OffsetDateTime::parse(s, &time::format_description::well_known::Rfc3339).ok()
        })
    };
    let observed = stamp(limits.get("observed_at"));
    let live = from_limits(limits);
    let probe: Option<usage::Probed> = probed.and_then(|v| serde_json::from_value(v.clone()).ok());
    let probe_at = probe.as_ref().and_then(|p| p.checked_at);
    let mut windows: Vec<Window> = probe
        .as_ref()
        .map(|p| p.windows.clone())
        .unwrap_or_default();
    for w in live {
        match windows.iter_mut().find(|p| p.id == w.id) {
            Some(p) if observed >= probe_at => *p = w,
            Some(_) => {}
            None => windows.push(w),
        }
    }
    let probe_state = match probe.as_ref().and_then(|p| p.error.as_ref()) {
        Some(e) if e.kind == "unsupported" => UsageProbe::Unsupported,
        Some(_) => UsageProbe::Failed,
        None if probe.is_none() && !usage::probes(*kind) => UsageProbe::Unsupported,
        None => UsageProbe::Ok,
    };
    if windows.is_empty() && probe.is_none() {
        return None;
    }
    let detail = probe
        .as_ref()
        .and_then(|p| p.error.as_ref())
        .map(|e| e.detail.clone());
    Some(AccountUsage {
        windows: windows
            .into_iter()
            .map(|mut w| {
                if w.resets_at.is_some_and(|t| t <= now) {
                    w.used_percent = 0.0;
                    w.resets_at = None;
                }
                anastro_api_types::inference::UsageWindow {
                    id: w.id,
                    kind: w.kind,
                    label: w.label,
                    used_percent: w.used_percent,
                    resets_at: w.resets_at,
                    window_minutes: w.window_minutes,
                }
            })
            .collect(),
        reset_credits: probe.and_then(|p| p.reset_credits).map(|c| {
            anastro_api_types::inference::ResetCredits {
                available: c.available,
                next: c.next,
                next_expires_at: c.next_expires_at,
                options: c
                    .options
                    .into_iter()
                    .map(|o| anastro_api_types::inference::ResetOption {
                        id: o.id,
                        label: o.label,
                        description: o.description,
                        available: o.available,
                        expires_at: o.expires_at,
                    })
                    .collect(),
            }
        }),
        checked_at: observed.max(probe_at),
        probe: probe_state,
        detail,
    })
}

fn kind_of(a: &Account) -> AccountKind {
    a.kind.parse().expect("the schema checks account kinds")
}
