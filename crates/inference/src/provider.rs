//! What each account kind's provider wants (§17.3): where a request goes,
//! with which credential headers, how its body is adapted, and how usage and
//! completion are read from the response as it passes through.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::AccountKind;
use crate::claude::ClaudeTokens;
use crate::codex::{CodexConfig, CodexTokens};
use crate::sse;

pub const OPENAI_BASE: &str = "https://api.openai.com/v1";
pub const ANTHROPIC_BASE: &str = "https://api.anthropic.com";
pub const ANTHROPIC_VERSION: &str = "2023-06-01";

/// The request shapes the gateway serves.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Dialect {
    /// OpenAI Responses (`/responses`).
    Responses,
    /// OpenAI Chat Completions (`/chat/completions`).
    ChatCompletions,
    /// Anthropic Messages (`/v1/messages`).
    Messages,
}

impl Dialect {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Responses => "responses",
            Self::ChatCompletions => "chat/completions",
            Self::Messages => "messages",
        }
    }
}

/// A credential, as sealed in `inference.credentials`.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Credential {
    ApiKey {
        key: String,
    },
    Codex(CodexTokens),
    /// A long-lived token from `claude setup-token`.
    ClaudeCode {
        token: String,
    },
    /// A Claude login, as Claude Code signs in: it refreshes, and can read
    /// the plan's usage and redeem its resets.
    ClaudeOauth(ClaudeTokens),
    /// The sign-in file Antigravity's own `agy --login` wrote.
    Antigravity {
        token: String,
    },
}

impl std::fmt::Debug for Credential {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::ApiKey { .. } => f.write_str("ApiKey(..)"),
            Self::Codex(t) => t.fmt(f),
            Self::ClaudeCode { .. } => f.write_str("ClaudeCode(..)"),
            Self::ClaudeOauth(t) => t.fmt(f),
            Self::Antigravity { .. } => f.write_str("Antigravity(..)"),
        }
    }
}

impl Credential {
    /// What Claude Code signs in with: a setup token or a login's access token.
    pub fn claude_token(&self) -> Option<&str> {
        match self {
            Self::ClaudeCode { token } => Some(token),
            Self::ClaudeOauth(t) => Some(&t.access_token),
            _ => None,
        }
    }

    /// Whether the credential refreshes, so a 401 is worth one refresh.
    pub fn refreshes(&self) -> bool {
        matches!(self, Self::Codex(_) | Self::ClaudeOauth(_))
    }
}

/// A request ready to send upstream.
#[derive(Debug)]
pub struct Prepared {
    pub url: String,
    /// Includes the credential: never log these.
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
    pub model: String,
    /// Whether the caller asked for a stream. The Codex backend always
    /// streams; a caller that didn't ask gets the collected response.
    pub client_stream: bool,
}

#[derive(Debug, thiserror::Error)]
pub enum PrepareError {
    #[error("the request body must be a JSON object with a model")]
    Body,
    #[error("{0} accounts take a different credential")]
    Credential(AccountKind),
}

/// Request headers callers may set that go through to the provider.
pub const FORWARDED_HEADERS: &[&str] = &["anthropic-version", "anthropic-beta", "openai-beta"];

#[allow(clippy::too_many_arguments)]
pub fn prepare(
    kind: AccountKind,
    dialect: Dialect,
    base_url: Option<&str>,
    codex: &CodexConfig,
    credential: &Credential,
    body: Value,
    forwarded: &[(String, String)],
    session: &str,
) -> Result<Prepared, PrepareError> {
    let Value::Object(mut body) = body else {
        return Err(PrepareError::Body);
    };
    let model = body
        .get("model")
        .and_then(Value::as_str)
        .ok_or(PrepareError::Body)?
        .to_owned();
    let client_stream = body.get("stream").and_then(Value::as_bool) == Some(true);
    crate::models::adapt(kind, dialect, &mut body);
    let mut headers = vec![("content-type".to_owned(), "application/json".to_owned())];
    let fwd = |name: &str| {
        forwarded
            .iter()
            .find(|(n, _)| n.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.clone())
    };

    let url = match (kind, credential) {
        (AccountKind::AnthropicApiKey, Credential::ApiKey { key }) => {
            headers.push(("x-api-key".into(), key.clone()));
            headers.push((
                "anthropic-version".into(),
                fwd("anthropic-version").unwrap_or_else(|| ANTHROPIC_VERSION.into()),
            ));
            headers.extend(fwd("anthropic-beta").map(|v| ("anthropic-beta".into(), v)));
            format!(
                "{}/v1/messages",
                base_url.unwrap_or(ANTHROPIC_BASE).trim_end_matches('/')
            )
        }
        (AccountKind::OpenaiApiKey, Credential::ApiKey { key }) => {
            headers.push(("authorization".into(), format!("Bearer {key}")));
            headers.extend(fwd("openai-beta").map(|v| ("openai-beta".into(), v)));
            if dialect == Dialect::ChatCompletions && client_stream {
                // Usage comes in a last chunk only when asked for.
                body.insert("stream_options".into(), json!({ "include_usage": true }));
            }
            format!(
                "{}/{}",
                base_url.unwrap_or(OPENAI_BASE).trim_end_matches('/'),
                dialect.as_str()
            )
        }
        (AccountKind::CodexOauth, Credential::Codex(tokens)) => {
            headers.push((
                "authorization".into(),
                format!("Bearer {}", tokens.access_token),
            ));
            headers.extend(
                tokens
                    .account_id
                    .clone()
                    .map(|a| ("chatgpt-account-id".into(), a)),
            );
            headers.push(("originator".into(), codex.originator.clone()));
            headers.push(("session_id".into(), session.to_owned()));
            headers.push(("accept".into(), "text/event-stream".into()));
            headers.extend(
                codex
                    .headers
                    .iter()
                    .map(|(k, v)| (k.to_lowercase(), v.clone())),
            );
            adapt_codex(codex, &mut body);
            codex.responses_url()
        }
        (kind, _) => return Err(PrepareError::Credential(kind)),
    };
    Ok(Prepared {
        url,
        headers,
        body: serde_json::to_vec(&body).expect("json serializes"),
        model,
        client_stream,
    })
}

/// The Codex backend's terms (§17.3): `stream: true`, `store: false`, only the
/// parameters it supports, and `system` messages as `instructions`.
fn adapt_codex(cfg: &CodexConfig, body: &mut Map<String, Value>) {
    let mut instructions: Vec<String> = body
        .get("instructions")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .into_iter()
        .collect();
    let input = match body.remove("input") {
        Some(Value::String(text)) => vec![json!({
            "type": "message",
            "role": "user",
            "content": [{ "type": "input_text", "text": text }],
        })],
        Some(Value::Array(items)) => items,
        _ => Vec::new(),
    };
    let mut kept = Vec::with_capacity(input.len());
    for item in input {
        if item["role"] == "system" {
            instructions.push(text_of(&item["content"]));
        } else {
            kept.push(item);
        }
    }
    // The backend wants instructions: without any, a leading developer
    // message is them, as OpenAI SDKs send a system prompt to reasoning models.
    if instructions.is_empty() && kept.first().is_some_and(|i| i["role"] == "developer") {
        instructions.push(text_of(&kept.remove(0)["content"]));
    }
    body.insert("input".into(), Value::Array(kept));
    if !instructions.is_empty() {
        body.insert(
            "instructions".into(),
            Value::String(instructions.join("\n\n")),
        );
    }
    body.retain(|k, _| cfg.supported_parameters.iter().any(|p| p == k));
    body.insert("stream".into(), Value::Bool(true));
    body.insert("store".into(), Value::Bool(false));
    if !cfg.include.is_empty() {
        let include = body
            .entry("include")
            .or_insert_with(|| Value::Array(Vec::new()));
        if let Value::Array(list) = include {
            for i in &cfg.include {
                if !list.iter().any(|v| v == i) {
                    list.push(Value::String(i.clone()));
                }
            }
        }
    }
}

fn text_of(content: &Value) -> String {
    match content {
        Value::String(s) => s.clone(),
        Value::Array(parts) => parts
            .iter()
            .filter_map(|p| p["text"].as_str())
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

/// Where a kind's provider lists its models, with the request's headers.
pub fn models_request(
    kind: AccountKind,
    base_url: Option<&str>,
    codex: &CodexConfig,
    credential: &Credential,
) -> Option<(String, Vec<(String, String)>)> {
    match (kind, credential) {
        (AccountKind::CodexOauth, Credential::Codex(tokens)) => {
            let mut headers = vec![
                (
                    "authorization".into(),
                    format!("Bearer {}", tokens.access_token),
                ),
                ("originator".into(), codex.originator.clone()),
            ];
            headers.extend(
                tokens
                    .account_id
                    .clone()
                    .map(|a| ("chatgpt-account-id".into(), a)),
            );
            headers.extend(
                codex
                    .headers
                    .iter()
                    .map(|(k, v)| (k.to_lowercase(), v.clone())),
            );
            Some((codex.models_url(), headers))
        }
        (AccountKind::OpenaiApiKey, Credential::ApiKey { key }) => Some((
            format!(
                "{}/models",
                base_url.unwrap_or(OPENAI_BASE).trim_end_matches('/')
            ),
            vec![("authorization".into(), format!("Bearer {key}"))],
        )),
        (AccountKind::AnthropicApiKey, Credential::ApiKey { key }) => Some((
            format!(
                "{}/v1/models",
                base_url.unwrap_or(ANTHROPIC_BASE).trim_end_matches('/')
            ),
            vec![
                ("x-api-key".into(), key.clone()),
                ("anthropic-version".into(), ANTHROPIC_VERSION.into()),
            ],
        )),
        _ => None,
    }
}

/// The smallest streamed request that proves an account works
/// (`anastroctl inference account test`).
pub fn test_request(kind: AccountKind, model: &str) -> (Dialect, Value) {
    match kind {
        AccountKind::AnthropicApiKey | AccountKind::ClaudeCode | AccountKind::Antigravity => (
            Dialect::Messages,
            json!({ "model": model, "max_tokens": 1, "stream": true,
                    "messages": [{ "role": "user", "content": "ping" }] }),
        ),
        AccountKind::OpenaiApiKey | AccountKind::CodexOauth => (
            Dialect::Responses,
            json!({ "model": model, "stream": true, "instructions": "Reply with one word.",
                    "input": [{ "type": "message", "role": "user",
                                "content": [{ "type": "input_text", "text": "ping" }] }] }),
        ),
    }
}

/// A model to test each kind with when the caller doesn't name one.
pub fn default_test_model(kind: AccountKind, codex: &CodexConfig) -> String {
    match kind {
        AccountKind::CodexOauth => codex.models.first().cloned().unwrap_or_default(),
        AccountKind::OpenaiApiKey => "gpt-5-mini".into(),
        AccountKind::AnthropicApiKey | AccountKind::ClaudeCode => "claude-haiku-4-5".into(),
        AccountKind::Antigravity => "gemini-3.8-flash".into(),
    }
}

/// Tokens one request used.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Usage {
    /// All input, cached included.
    pub input_tokens: i64,
    pub output_tokens: i64,
    pub cached_tokens: i64,
}

impl Usage {
    pub fn total(&self) -> i64 {
        self.input_tokens + self.output_tokens
    }
}

/// Reads a response as it passes through: its usage, and whether it
/// completed. A stream counts as complete only on its dialect's last event
/// (`response.completed`, `[DONE]`, `message_stop`).
#[derive(Debug)]
pub struct Meter {
    dialect: Dialect,
    parser: sse::Parser,
    pub usage: Usage,
    pub completed: bool,
    pub error: Option<String>,
    /// The provider's code for the error (`usage_limit_reached`, …).
    pub error_code: Option<String>,
    /// When the error says a limit resets, in seconds.
    pub resets_in: Option<u64>,
    /// What Claude Code's rate-limit events said, for the account's `limits`.
    pub rate_limits: Map<String, Value>,
    collect: bool,
    items: Vec<Value>,
    response: Option<Value>,
}

impl Meter {
    /// `collect` keeps a Responses stream's output, for [`Meter::collected`].
    pub fn new(dialect: Dialect, collect: bool) -> Self {
        Self {
            dialect,
            parser: sse::Parser::default(),
            usage: Usage::default(),
            completed: false,
            error: None,
            error_code: None,
            resets_in: None,
            rate_limits: Map::new(),
            collect,
            items: Vec::new(),
            response: None,
        }
    }

    /// A chunk of an event stream.
    pub fn feed(&mut self, chunk: &[u8]) {
        for event in self.parser.feed(chunk) {
            self.event(&event);
        }
        for comment in std::mem::take(&mut self.parser.comments) {
            let Some(info) = comment
                .strip_prefix("anastro-rate-limit ")
                .and_then(|j| serde_json::from_str::<Value>(j).ok())
            else {
                continue;
            };
            if let Some(Value::Object(claude)) =
                crate::usage::claude_event_limits(&info).and_then(|mut m| m.remove("claude"))
            {
                let into = self
                    .rate_limits
                    .entry("claude")
                    .or_insert_with(|| Value::Object(Map::new()));
                if let Value::Object(into) = into {
                    into.extend(claude);
                }
            }
        }
    }

    fn event(&mut self, event: &sse::Event) {
        if self.dialect == Dialect::ChatCompletions && event.data.trim() == "[DONE]" {
            self.completed = true;
            return;
        }
        let Ok(data) = serde_json::from_str::<Value>(&event.data) else {
            return;
        };
        let kind = data["type"].as_str().unwrap_or(&event.event).to_owned();
        match (self.dialect, kind.as_str()) {
            (Dialect::Responses, "response.completed") => {
                self.responses_usage(&data["response"]["usage"]);
                self.completed = true;
                if self.collect {
                    self.response = Some(data["response"].clone());
                }
            }
            (Dialect::Responses, "response.output_item.done") if self.collect => {
                self.items.push(data["item"].clone());
            }
            (Dialect::Responses, "response.failed" | "response.incomplete") => {
                self.responses_usage(&data["response"]["usage"]);
                let r = &data["response"];
                self.error = Some(
                    r["error"]["message"]
                        .as_str()
                        .or(r["incomplete_details"]["reason"].as_str())
                        .unwrap_or(&kind)
                        .to_owned(),
                );
                self.error_code = r["error"]["code"].as_str().map(str::to_owned);
                self.resets_in = r["error"]["resets_in_seconds"].as_u64();
            }
            (Dialect::Messages, "message_start") => self.messages_usage(&data["message"]["usage"]),
            (Dialect::Messages, "message_delta") => self.messages_usage(&data["usage"]),
            (Dialect::Messages, "message_stop") => self.completed = true,
            (Dialect::ChatCompletions, _) if data["usage"].is_object() => {
                self.chat_usage(&data["usage"]);
            }
            _ => {}
        }
        // Responses and Anthropic `error` events; an error chunk in a chat stream.
        if kind == "error" || data["error"].is_object() {
            let e = if data["error"].is_object() {
                &data["error"]
            } else {
                &data
            };
            self.error = Some(e["message"].as_str().unwrap_or("provider error").to_owned());
            self.error_code = e["code"].as_str().or(e["type"].as_str()).map(str::to_owned);
            self.resets_in = e["resets_in_seconds"].as_u64();
        }
    }

    /// A whole JSON response (the caller didn't stream).
    pub fn body(&mut self, body: &Value) {
        match self.dialect {
            Dialect::Responses => {
                self.responses_usage(&body["usage"]);
                self.completed = body["status"] == "completed";
            }
            Dialect::ChatCompletions => {
                self.chat_usage(&body["usage"]);
                self.completed = true;
            }
            Dialect::Messages => {
                self.messages_usage(&body["usage"]);
                self.completed = true;
            }
        }
    }

    /// The collected Responses result, with the output items streamed before
    /// `response.completed` when it carries none.
    pub fn collected(&self) -> Option<Value> {
        let mut response = self.response.clone()?;
        let empty = response["output"].as_array().is_none_or(Vec::is_empty);
        if empty {
            response["output"] = Value::Array(self.items.clone());
        }
        Some(response)
    }

    fn responses_usage(&mut self, u: &Value) {
        if u.is_object() {
            self.usage = Usage {
                input_tokens: n(&u["input_tokens"]),
                output_tokens: n(&u["output_tokens"]),
                cached_tokens: n(&u["input_tokens_details"]["cached_tokens"]),
            };
        }
    }

    fn chat_usage(&mut self, u: &Value) {
        if u.is_object() {
            self.usage = Usage {
                input_tokens: n(&u["prompt_tokens"]),
                output_tokens: n(&u["completion_tokens"]),
                cached_tokens: n(&u["prompt_tokens_details"]["cached_tokens"]),
            };
        }
    }

    /// Anthropic reports input without the cached part; `message_delta`
    /// repeats the counts so far.
    fn messages_usage(&mut self, u: &Value) {
        if !u.is_object() {
            return;
        }
        let cached = n(&u["cache_read_input_tokens"]);
        let input = n(&u["input_tokens"]) + n(&u["cache_creation_input_tokens"]) + cached;
        if input > 0 {
            self.usage.input_tokens = input;
            self.usage.cached_tokens = cached;
        }
        if !u["output_tokens"].is_null() {
            self.usage.output_tokens = n(&u["output_tokens"]);
        }
    }
}

fn n(v: &Value) -> i64 {
    v.as_i64().unwrap_or(0)
}

/// Whether a provider error code means a usage limit rather than a failure.
pub fn limit_code(code: &str) -> bool {
    matches!(
        code,
        "usage_limit_reached" | "rate_limit_exceeded" | "rate_limit_error"
    )
}

/// What a caller sees when a stream ends before its last event (§17.3): an
/// error in its own dialect, never a truncated answer passed off as whole.
pub fn cut_off_event(dialect: Dialect, message: &str) -> String {
    match dialect {
        Dialect::Responses => sse::encode(
            "error",
            &json!({ "type": "error", "code": "stream_cut_off", "message": message }).to_string(),
        ),
        Dialect::Messages => sse::encode(
            "error",
            &json!({ "type": "error", "error": { "type": "api_error", "message": message } })
                .to_string(),
        ),
        Dialect::ChatCompletions => sse::encode(
            "",
            &json!({ "error": { "type": "stream_cut_off", "message": message } }).to_string(),
        ),
    }
}

/// Usage-window headers a provider reported, for the account's `limits`.
pub fn limit_headers<'a>(
    headers: impl IntoIterator<Item = (&'a str, &'a str)>,
) -> Map<String, Value> {
    headers
        .into_iter()
        .filter(|(k, _)| {
            ["x-codex-", "x-ratelimit-", "anthropic-ratelimit-"]
                .iter()
                .any(|p| k.starts_with(p))
        })
        .map(|(k, v)| (k.to_owned(), Value::String(v.to_owned())))
        .collect()
}

/// How long until a limit a provider reported resets, in seconds: from
/// `retry-after`, the error body's `resets_in_seconds`, or the Codex windows.
pub fn reset_after<'a>(
    headers: impl IntoIterator<Item = (&'a str, &'a str)>,
    body: &Value,
) -> Option<u64> {
    let headers: Vec<(&str, &str)> = headers.into_iter().collect();
    let header = |name: &str| {
        headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .and_then(|(_, v)| v.trim().parse::<f64>().ok())
            .map(|s| s.ceil() as u64)
    };
    header("retry-after")
        .or_else(|| body["error"]["resets_in_seconds"].as_u64())
        .or_else(|| {
            ["x-codex-primary", "x-codex-secondary"]
                .iter()
                .filter(|w| header(&format!("{w}-used-percent")).is_none_or(|p| p >= 100))
                .filter_map(|w| header(&format!("{w}-reset-after-seconds")))
                .min()
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn codex_tokens() -> Credential {
        Credential::Codex(CodexTokens {
            access_token: "at".into(),
            refresh_token: "rt".into(),
            id_token: String::new(),
            account_id: Some("acct".into()),
            expires_at: None,
        })
    }

    #[test]
    fn adapts_codex_requests() {
        let cfg = CodexConfig::pinned();
        let p = prepare(
            AccountKind::CodexOauth,
            Dialect::Responses,
            None,
            &cfg,
            &codex_tokens(),
            json!({
                "model": "gpt-5", "temperature": 0.2, "max_output_tokens": 10,
                "instructions": "Be brief.",
                "input": [
                    { "role": "system", "content": "You are Pi." },
                    { "role": "user", "content": "hi" },
                ],
            }),
            &[],
            "s1",
        )
        .unwrap();
        let body: Value = serde_json::from_slice(&p.body).unwrap();
        assert_eq!(body["stream"], true);
        assert_eq!(body["store"], false);
        assert!(body.get("temperature").is_none() && body.get("max_output_tokens").is_none());
        assert_eq!(body["instructions"], "Be brief.\n\nYou are Pi.");
        assert_eq!(body["input"].as_array().unwrap().len(), 1);
        assert_eq!(body["include"], json!(["reasoning.encrypted_content"]));
        assert!(!p.client_stream);
        assert!(p.url.ends_with("/backend-api/codex/responses"));
        let h = |n: &str| {
            p.headers
                .iter()
                .find(|(k, _)| k == n)
                .map(|(_, v)| v.as_str())
        };
        assert_eq!(h("authorization"), Some("Bearer at"));
        assert_eq!(h("chatgpt-account-id"), Some("acct"));
        assert_eq!(h("openai-beta"), Some("responses=experimental"));

        // A thread's request as Pi's Responses provider sends it: its system
        // prompt as a developer message, the last turn's reasoning replayed.
        let replay = json!([
            { "role": "developer", "content": "You are Pi." },
            { "role": "user", "content": [{ "type": "input_text", "text": "hi" }] },
            { "type": "reasoning", "id": "rs_1", "summary": [], "encrypted_content": "enc" },
            { "type": "function_call", "id": "fc_1", "call_id": "call_1", "name": "bash", "arguments": "{}" },
            { "type": "function_call_output", "call_id": "call_1", "output": "ok" },
            { "role": "developer", "content": "Plan mode is off." },
        ]);
        let p = prepare(
            AccountKind::CodexOauth,
            Dialect::Responses,
            None,
            &cfg,
            &codex_tokens(),
            json!({
                "model": "gpt-5.5", "stream": true, "store": false, "input": replay,
                "prompt_cache_key": "t1", "max_output_tokens": 32000,
                "reasoning": { "effort": "high", "summary": "auto" },
                "include": ["reasoning.encrypted_content"],
                "tools": [{ "type": "function", "name": "bash", "parameters": {}, "strict": false }],
            }),
            &[],
            "s1",
        )
        .unwrap();
        let body: Value = serde_json::from_slice(&p.body).unwrap();
        assert_eq!(body["instructions"], "You are Pi.");
        assert_eq!(body["input"], json!(replay.as_array().unwrap()[1..]));
        assert_eq!(
            body["reasoning"],
            json!({ "effort": "high", "summary": "auto" })
        );
        assert_eq!(body["include"], json!(["reasoning.encrypted_content"]));
        assert_eq!(body["prompt_cache_key"], "t1");
        assert!(body.get("max_output_tokens").is_none());
        assert!(p.client_stream);

        assert!(matches!(
            prepare(
                AccountKind::OpenaiApiKey,
                Dialect::Responses,
                None,
                &cfg,
                &codex_tokens(),
                json!({ "model": "m" }),
                &[],
                "s"
            ),
            Err(PrepareError::Credential(_))
        ));
    }

    #[test]
    fn chat_streams_ask_for_usage() {
        let p = prepare(
            AccountKind::OpenaiApiKey,
            Dialect::ChatCompletions,
            Some("http://127.0.0.1:9/v1/"),
            &CodexConfig::pinned(),
            &Credential::ApiKey { key: "sk".into() },
            json!({ "model": "m", "stream": true, "messages": [] }),
            &[],
            "s",
        )
        .unwrap();
        assert_eq!(p.url, "http://127.0.0.1:9/v1/chat/completions");
        let body: Value = serde_json::from_slice(&p.body).unwrap();
        assert_eq!(body["stream_options"]["include_usage"], true);
    }

    #[test]
    fn meters_each_dialect() {
        let mut m = Meter::new(Dialect::Responses, true);
        m.feed(
            sse::encode(
                "response.output_item.done",
                r#"{"type":"response.output_item.done","item":{"type":"message","id":"m1"}}"#,
            )
            .as_bytes(),
        );
        assert!(!m.completed);
        m.feed(sse::encode("response.completed", r#"{"type":"response.completed","response":{"output":[],"usage":{"input_tokens":12,"output_tokens":3,"input_tokens_details":{"cached_tokens":4}}}}"#).as_bytes());
        assert!(m.completed);
        assert_eq!(
            m.usage,
            Usage {
                input_tokens: 12,
                output_tokens: 3,
                cached_tokens: 4
            }
        );
        assert_eq!(m.collected().unwrap()["output"][0]["id"], "m1");

        let mut m = Meter::new(Dialect::Responses, false);
        m.feed(sse::encode("response.failed", r#"{"type":"response.failed","response":{"error":{"message":"usage limit reached"}}}"#).as_bytes());
        assert!(!m.completed);
        assert_eq!(m.error.as_deref(), Some("usage limit reached"));

        let mut m = Meter::new(Dialect::Messages, false);
        m.feed(sse::encode("message_start", r#"{"type":"message_start","message":{"usage":{"input_tokens":5,"cache_read_input_tokens":10,"output_tokens":1}}}"#).as_bytes());
        m.feed(
            sse::encode(
                "message_delta",
                r#"{"type":"message_delta","usage":{"output_tokens":7}}"#,
            )
            .as_bytes(),
        );
        assert!(!m.completed);
        m.feed(sse::encode("message_stop", r#"{"type":"message_stop"}"#).as_bytes());
        assert!(m.completed);
        assert_eq!(
            m.usage,
            Usage {
                input_tokens: 15,
                output_tokens: 7,
                cached_tokens: 10
            }
        );

        let mut m = Meter::new(Dialect::ChatCompletions, false);
        m.feed(b"data: {\"choices\":[{\"delta\":{\"content\":\"hi\"}}]}\n\n");
        m.feed(b"data: {\"choices\":[],\"usage\":{\"prompt_tokens\":9,\"completion_tokens\":2}}\n\ndata: [DONE]\n\n");
        assert!(m.completed && m.error.is_none());
        assert_eq!(m.usage.total(), 11);

        let mut m = Meter::new(Dialect::Messages, false);
        m.feed(
            sse::encode(
                "error",
                r#"{"type":"error","error":{"type":"overloaded_error","message":"Overloaded"}}"#,
            )
            .as_bytes(),
        );
        assert_eq!(m.error.as_deref(), Some("Overloaded"));
    }

    #[test]
    fn reads_limits() {
        let headers = [
            ("x-codex-primary-used-percent", "100"),
            ("x-codex-primary-reset-after-seconds", "1200"),
            ("x-codex-secondary-used-percent", "40"),
            ("x-codex-secondary-reset-after-seconds", "90000"),
            ("content-type", "text/event-stream"),
        ];
        assert_eq!(limit_headers(headers).len(), 4);
        assert_eq!(reset_after(headers, &Value::Null), Some(1200));
        assert_eq!(reset_after([("retry-after", "30")], &Value::Null), Some(30));
        assert_eq!(
            reset_after([], &json!({ "error": { "resets_in_seconds": 77 } })),
            Some(77)
        );
    }
}
