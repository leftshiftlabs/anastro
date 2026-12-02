//! Inference accounts and the gateway's provider side (§17): credential
//! sealing, gateway tokens, the Codex device-code and Claude logins and their
//! refresh, plan usage and reset credits, and how
//! each account kind's requests are adapted, forwarded and metered. The HTTP
//! handlers and Postgres state live in `anastro-api` and `anastro-db`.

pub mod claude;
pub mod codex;
pub mod crypto;
pub mod models;
pub mod provider;
pub mod sse;
pub mod token;
pub mod usage;

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

pub use crypto::{Kek, Sealed};
pub use models::{Capabilities, Effort};
pub use provider::{Credential, Dialect, Meter, Usage};
pub use token::{Claims, Signer, TokenKind};

/// The account kinds the gateway serves (§17.1). `bedrock`, `vertex` and
/// `chatgpt-siwc` aren't built yet.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum AccountKind {
    #[serde(rename = "codex-oauth")]
    CodexOauth,
    #[serde(rename = "openai-api-key")]
    OpenaiApiKey,
    #[serde(rename = "anthropic-api-key")]
    AnthropicApiKey,
    #[serde(rename = "claude-code")]
    ClaudeCode,
    #[serde(rename = "antigravity")]
    Antigravity,
}

impl AccountKind {
    pub const ALL: [Self; 5] = [
        Self::CodexOauth,
        Self::OpenaiApiKey,
        Self::AnthropicApiKey,
        Self::ClaudeCode,
        Self::Antigravity,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::CodexOauth => "codex-oauth",
            Self::OpenaiApiKey => "openai-api-key",
            Self::AnthropicApiKey => "anthropic-api-key",
            Self::ClaudeCode => "claude-code",
            Self::Antigravity => "antigravity",
        }
    }

    /// Whether the kind's provider takes requests in `dialect` as they are.
    /// Translating between dialects isn't built yet.
    pub fn speaks(self, dialect: Dialect) -> bool {
        matches!(
            (self, dialect),
            (Self::CodexOauth, Dialect::Responses)
                | (
                    Self::OpenaiApiKey,
                    Dialect::Responses | Dialect::ChatCompletions
                )
                | (
                    Self::AnthropicApiKey | Self::ClaudeCode | Self::Antigravity,
                    Dialect::Messages
                )
        )
    }

    /// Accounts of this kind are subscriptions, never rotated across to get
    /// around a limit (§17.3).
    pub fn subscription(self) -> bool {
        matches!(
            self,
            Self::CodexOauth | Self::ClaudeCode | Self::Antigravity
        )
    }
}

impl fmt::Display for AccountKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for AccountKind {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, String> {
        Self::ALL
            .into_iter()
            .find(|k| k.as_str() == s)
            .ok_or_else(|| {
                format!(
                    "unknown account kind {s:?}: codex-oauth, openai-api-key, anthropic-api-key, claude-code or antigravity"
                )
            })
    }
}
