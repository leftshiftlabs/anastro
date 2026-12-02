//! Inference accounts, gateway tokens and usage (§17).

use serde::{Deserialize, Serialize};
use time::OffsetDateTime;
use utoipa::ToSchema;
use uuid::Uuid;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum AccountStatus {
    Active,
    NeedsReauth,
    /// Until `limited_until`.
    Limited,
    NotEligible,
    Revoked,
}

/// An inference account linked to an org (§17.1). Never carries credentials.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct InferenceAccount {
    pub id: Uuid,
    pub org: Uuid,
    /// `codex-oauth`, `openai-api-key`, `anthropic-api-key`, `claude-code` or `antigravity`.
    pub kind: String,
    pub label: String,
    pub status: AccountStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status_detail: Option<String>,
    #[serde(default, with = "time::serde::rfc3339::option")]
    pub limited_until: Option<OffsetDateTime>,
    /// An OpenAI- or Anthropic-compatible API instead of the provider's own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan: Option<String>,
    /// The provider's account ID (ChatGPT account for `codex-oauth`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
    /// Usage-window headers the provider last reported.
    pub limits: serde_json::Value,
    /// The plan's usage: the provider's windows and reset credits (§17.3).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<AccountUsage>,
    pub credential_version: i64,
    /// The org's default for new threads.
    pub default: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub daily_token_budget: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub linked_by: Option<Uuid>,
    #[serde(with = "time::serde::rfc3339")]
    pub linked_at: OffsetDateTime,
    #[serde(default, with = "time::serde::rfc3339::option")]
    pub last_refresh: Option<OffsetDateTime>,
}

/// An account's plan usage (§17.3), from the provider's usage endpoint and
/// what its responses report, whichever is newer for each window.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct AccountUsage {
    pub windows: Vec<UsageWindow>,
    /// Resets the account can redeem; absent when the provider offers none
    /// or they can't be read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reset_credits: Option<ResetCredits>,
    /// When the newest of it was read.
    #[serde(default, with = "time::serde::rfc3339::option")]
    pub checked_at: Option<OffsetDateTime>,
    /// Whether the usage endpoint can be read with this credential: a Codex
    /// login or a Claude login can; a `claude setup-token` token, an API key or
    /// Antigravity can't, and show only what responses report.
    pub probe: UsageProbe,
    /// Why the last probe failed, or what the credential lacks.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum UsageProbe {
    /// Read; or not yet tried.
    Ok,
    /// This credential can't read it.
    Unsupported,
    /// The last read failed; the windows are from before.
    Failed,
}

/// One window the provider counts usage in.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct UsageWindow {
    /// Stable for the account: `five_hour`, `seven_day`, `primary`, `requests`, …
    pub id: String,
    /// `session`, `weekly`, `model` (one model's allowance) or `rate` (an API rate limit).
    pub kind: String,
    pub label: String,
    /// 0-100.
    pub used_percent: f64,
    #[serde(default, with = "time::serde::rfc3339::option")]
    pub resets_at: Option<OffsetDateTime>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window_minutes: Option<u32>,
}

/// Resets the provider lets the account redeem early.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct ResetCredits {
    pub available: i64,
    /// What a reset with no `credit` redeems.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next: Option<String>,
    #[serde(default, with = "time::serde::rfc3339::option")]
    pub next_expires_at: Option<OffsetDateTime>,
    /// By kind (a 5-hour, weekly or full reset), when the provider has kinds.
    #[serde(default)]
    pub options: Vec<ResetOption>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct ResetOption {
    /// Send as `credit`.
    pub id: String,
    pub label: String,
    pub description: String,
    pub available: i64,
    #[serde(default, with = "time::serde::rfc3339::option")]
    pub expires_at: Option<OffsetDateTime>,
}

/// `POST /v1/inference/accounts/{id}/reset`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, ToSchema)]
pub struct RedeemReset {
    /// A reset option's `id`; default: the provider's next credit.
    #[serde(default)]
    pub credit: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ResetOutcome {
    /// The limits are refilled; paused threads resume.
    Reset,
    /// Nothing was used up, so the credit was kept.
    NothingToReset,
    /// An earlier attempt of this redemption already went through.
    AlreadyRedeemed,
    /// The account has no reset to redeem.
    NoCredit,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct ResetResult {
    pub outcome: ResetOutcome,
    pub account: InferenceAccount,
}

/// `POST /v1/inference/accounts`. API-key kinds need `api_key`; `codex-oauth`
/// starts a device-code login unless `codex_auth` imports one; `claude-code`
/// takes `claude_token` from `claude setup-token`, or without one starts a
/// Claude sign-in (whose page shows a code to paste back); `antigravity`
/// starts a Google sign-in through Antigravity's own CLI. Paste-back codes go
/// to `POST /v1/inference/logins/{id}/code`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, ToSchema)]
pub struct LinkAccount {
    /// Org ID or name; default: your personal org, or your only one.
    #[serde(default)]
    pub org: Option<String>,
    pub kind: String,
    #[serde(default)]
    pub label: Option<String>,
    #[serde(default)]
    pub api_key: Option<String>,
    /// A long-lived subscription token from `claude setup-token`, for `claude-code`.
    #[serde(default)]
    pub claude_token: Option<String>,
    /// For API-key kinds: another OpenAI- or Anthropic-compatible API (https).
    #[serde(default)]
    pub base_url: Option<String>,
    /// A Codex CLI login (`~/.codex/auth.json`) to move here.
    #[serde(default)]
    pub codex_auth: Option<serde_json::Value>,
    #[serde(default)]
    pub daily_token_budget: Option<i64>,
}

/// `POST /v1/inference/accounts/{id}/reauth`: a new API key, Claude subscription
/// token, Codex login to import, or no credential for a new Codex device code
/// or Claude sign-in.
#[derive(Debug, Clone, Default, Serialize, Deserialize, ToSchema)]
pub struct Reauth {
    /// A replacement token from `claude setup-token`.
    #[serde(default)]
    pub claude_token: Option<String>,
    #[serde(default)]
    pub api_key: Option<String>,
    #[serde(default)]
    pub codex_auth: Option<serde_json::Value>,
}

/// `PATCH /v1/inference/accounts/{id}`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, ToSchema)]
pub struct UpdateAccount {
    #[serde(default)]
    pub label: Option<String>,
    /// Tokens per UTC day; 0 removes the budget.
    #[serde(default)]
    pub daily_token_budget: Option<i64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum LoginStatus {
    Pending,
    Linked,
    Expired,
    Failed,
}

/// A device-code login: open `verification_uri` on any signed-in device and
/// enter `user_code` (§17.2).
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct InferenceLogin {
    pub id: Uuid,
    pub org: Uuid,
    /// The account it links, or re-authenticates; set once linked.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account: Option<Uuid>,
    pub kind: String,
    pub label: String,
    pub status: LoginStatus,
    /// Where to sign in: the Codex device page, Claude's sign-in link, or the
    /// Google link Antigravity's CLI printed.
    pub verification_uri: String,
    /// The code to enter there; empty for `claude-code` and `antigravity`,
    /// whose pages show a code to paste back.
    pub user_code: String,
    #[serde(with = "time::serde::rfc3339")]
    pub expires_at: OffsetDateTime,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

/// `POST /v1/inference/logins/{id}/code`: the code Claude's or Antigravity's
/// page showed after signing in, or that page's whole address.
#[derive(Debug, Clone, Default, Serialize, Deserialize, ToSchema)]
pub struct LoginCode {
    pub code: String,
}

/// What linking or re-authenticating did.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum LinkOutcome {
    Linked {
        account: InferenceAccount,
    },
    /// Waiting for the device code; poll `GET /v1/inference/logins/{id}`.
    Pending {
        login: InferenceLogin,
    },
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, ToSchema)]
pub struct TestAccount {
    /// Default: a small model of the account's kind.
    #[serde(default)]
    pub model: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct TestResult {
    pub ok: bool,
    pub model: String,
    pub latency_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    pub account: InferenceAccount,
}

/// `POST /v1/inference/tokens`: a personal gateway token (§17.4).
#[derive(Debug, Clone, Default, Serialize, Deserialize, ToSchema)]
pub struct CreateToken {
    #[serde(default)]
    pub org: Option<String>,
    /// Default and maximum: `inference.token_ttl.personal_max` (24 h).
    #[serde(default)]
    pub ttl_seconds: Option<u64>,
    /// Accounts it may use, in order; default: any in the org.
    #[serde(default)]
    pub accounts: Vec<Uuid>,
    /// Models it may call; default: any.
    #[serde(default)]
    pub models: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct IssuedToken {
    pub id: Uuid,
    pub org: Uuid,
    /// Shown once. Send it as `Authorization: Bearer` or `x-api-key`.
    pub token: String,
    #[serde(with = "time::serde::rfc3339")]
    pub expires_at: OffsetDateTime,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct GatewayToken {
    pub id: Uuid,
    pub org: Uuid,
    #[serde(with = "time::serde::rfc3339")]
    pub issued_at: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339")]
    pub expires_at: OffsetDateTime,
    #[serde(default, with = "time::serde::rfc3339::option")]
    pub revoked_at: Option<OffsetDateTime>,
}

/// `GET /v1/inference/models`, in the OpenAI list shape.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct ModelList {
    /// Always `list`.
    pub object: String,
    pub data: Vec<Model>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct Model {
    pub id: String,
    /// Always `model`.
    pub object: String,
    /// The account's label.
    pub owned_by: String,
    /// Send as the `anastro-account` header to use this account.
    pub account: Uuid,
    pub account_kind: String,
    /// What it takes, as far as the gateway knows (§17.3).
    #[serde(default)]
    pub capabilities: ModelCapabilities,
    /// A program the provider says the account has on this model, such as
    /// Defense Access in Anthropic's Cyber Verification Program.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub badge: Option<ModelBadge>,
}

/// A provider's note on a model for this account, as its own model picker
/// shows it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct ModelBadge {
    /// The full text, for the model's row (`CVP: Defense Access`).
    pub label: String,
    /// A shorter form for a narrow spot, such as the picker's button (`CVP`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub short: Option<String>,
}

/// How hard a model thinks (Pi's thinking levels), lowest first. Each
/// provider gets it its own way: OpenAI's `reasoning_effort` and
/// `reasoning.effort` (`off` is `none`), Claude's `thinking` and
/// `output_config.effort` (§17.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "lowercase")]
pub enum Effort {
    Off,
    Minimal,
    Low,
    Medium,
    High,
    Xhigh,
    Max,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, ToSchema)]
pub struct ModelCapabilities {
    /// Tokens; unknown for models the gateway doesn't know.
    pub context_window: Option<u64>,
    /// The efforts it takes, lowest first: `off` among them when thinking
    /// can be turned off. Empty when it doesn't reason, or isn't known.
    #[serde(default)]
    pub efforts: Vec<Effort>,
    /// What it uses when a message asks for none.
    pub default_effort: Option<Effort>,
    /// Thinking is on (`medium`) or `off`, rather than a level.
    #[serde(default)]
    pub thinking_toggle: bool,
    /// A fast mode: OpenAI's priority processing, or Claude's fast output.
    #[serde(default)]
    pub fast: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct UsageEntry {
    /// UTC, `YYYY-MM-DD`.
    pub day: String,
    pub account: Uuid,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user: Option<Uuid>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread: Option<Uuid>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub machine: Option<Uuid>,
    pub model: String,
    pub requests: i64,
    pub input_tokens: i64,
    pub output_tokens: i64,
    pub cached_tokens: i64,
}
