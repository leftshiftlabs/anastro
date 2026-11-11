//! What the gateway knows of models (§17.3): their context windows, the
//! reasoning efforts they take and whether they have a fast mode, from
//! pinned data (`models.json`, matched by the longest prefix of the model
//! name), and how a request's effort and speed are put the way each
//! provider wants them. Models it doesn't know pass through untouched.

use std::sync::OnceLock;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::AccountKind;
use crate::provider::Dialect;

/// Pi's thinking levels (`ModelThinkingLevel`), lowest first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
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

impl Effort {
    /// A level by its name; OpenAI's `none` is `off`.
    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "off" | "none" => Self::Off,
            "minimal" => Self::Minimal,
            "low" => Self::Low,
            "medium" => Self::Medium,
            "high" => Self::High,
            "xhigh" => Self::Xhigh,
            "max" => Self::Max,
            _ => return None,
        })
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Minimal => "minimal",
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
            Self::Xhigh => "xhigh",
            Self::Max => "max",
        }
    }

    /// A thinking budget, for Claude models that take one.
    fn budget(self) -> u64 {
        match self {
            Self::Off | Self::Minimal => 1024,
            Self::Low => 2048,
            Self::Medium => 8192,
            Self::High => 16384,
            Self::Xhigh | Self::Max => 32000,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Thinking {
    /// `thinking: {type: "adaptive"}` with `output_config.effort`.
    Adaptive,
    /// `thinking: {type: "enabled", budget_tokens}`.
    Budget,
}

#[derive(Debug, Clone, Deserialize)]
struct Entry {
    prefix: String,
    context_window: Option<u64>,
    /// `off` among them when thinking can be turned off.
    #[serde(default)]
    efforts: Vec<Effort>,
    default_effort: Option<Effort>,
    /// How a Claude model is asked to think.
    thinking: Option<Thinking>,
    /// The `thinking.type` that turns a Claude model's thinking off.
    off: Option<String>,
    /// Thinking is on or off, not a level.
    #[serde(default)]
    toggle: bool,
    #[serde(default)]
    fast: bool,
}

#[derive(Deserialize)]
struct Table {
    models: Vec<Entry>,
}

fn table() -> &'static [Entry] {
    static TABLE: OnceLock<Vec<Entry>> = OnceLock::new();
    TABLE.get_or_init(|| {
        serde_json::from_str::<Table>(include_str!("models.json"))
            .expect("models.json parses")
            .models
    })
}

fn lookup(model: &str) -> Option<&'static Entry> {
    table()
        .iter()
        .filter(|e| model.starts_with(&e.prefix))
        .max_by_key(|e| e.prefix.len())
}

/// What the UI offers for a model on an account kind.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Capabilities {
    pub context_window: Option<u64>,
    /// The efforts it takes, lowest first; empty when it doesn't reason
    /// (or the gateway doesn't know).
    pub efforts: Vec<Effort>,
    /// What it uses when none is asked for.
    pub default_effort: Option<Effort>,
    /// Thinking is on (`medium`) or `off`, not a level.
    pub thinking_toggle: bool,
    /// A fast mode: OpenAI's priority processing, Claude's `speed: "fast"`.
    pub fast: bool,
}

pub fn capabilities(kind: AccountKind, model: &str) -> Capabilities {
    let Some(e) = lookup(model) else {
        return Capabilities::default();
    };
    Capabilities {
        context_window: e.context_window,
        efforts: e.efforts.clone(),
        default_effort: e.default_effort,
        thinking_toggle: e.toggle,
        // The Codex backend takes no service tier.
        fast: e.fast && kind != AccountKind::CodexOauth,
    }
}

/// A model's context window, if the gateway knows it.
pub fn context_window(model: &str) -> Option<u64> {
    lookup(model).and_then(|e| e.context_window)
}

/// The nearest effort the model takes: the one asked for, else the next one
/// up, else the highest. None when it takes none.
fn clamp(e: &Entry, want: Effort) -> Option<Effort> {
    if e.efforts.contains(&want) {
        return Some(want);
    }
    let on = e.efforts.iter().copied().filter(|x| *x != Effort::Off);
    if want == Effort::Off {
        return on.min();
    }
    on.clone().filter(|x| *x >= want).min().or_else(|| on.max())
}

fn take_str(body: &mut Map<String, Value>, key: &str) -> Option<String> {
    match body.remove(key) {
        Some(Value::String(s)) => Some(s),
        _ => None,
    }
}

/// Put the request's effort and speed the way the provider wants them.
/// Either is read in the dialect's own form (`reasoning_effort`,
/// `reasoning.effort`, `service_tier: "priority"`, `speed: "fast"`) or as a
/// Chat Completions caller writes it, so a caller can name them the same way
/// on every endpoint: `reasoning_effort` takes Pi's levels (`off` … `max`,
/// and `none`). An effort the model doesn't take becomes the nearest it does.
pub(crate) fn adapt(kind: AccountKind, dialect: Dialect, body: &mut Map<String, Value>) {
    let Some(entry) = body.get("model").and_then(Value::as_str).and_then(lookup) else {
        // Messages has no such field: a model the gateway doesn't know
        // thinks as the request's own `thinking` says.
        if dialect == Dialect::Messages {
            body.remove("reasoning_effort");
        }
        return;
    };
    let fast = (body.get("service_tier").and_then(Value::as_str) == Some("priority")
        && body.remove("service_tier").is_some())
        | (body.get("speed").and_then(Value::as_str) == Some("fast")
            && body.remove("speed").is_some());
    let fast = fast && entry.fast && kind != AccountKind::CodexOauth;
    let mut want = take_str(body, "reasoning_effort").and_then(|s| Effort::parse(&s));
    match dialect {
        Dialect::ChatCompletions => {
            if let Some(effort) = want.and_then(|w| clamp(entry, w)) {
                body.insert("reasoning_effort".into(), openai(effort));
            }
            if fast {
                body.insert("service_tier".into(), json!("priority"));
            }
        }
        Dialect::Responses => {
            if let Some(Value::Object(r)) = body.get_mut("reasoning") {
                let native = take_str(r, "effort").and_then(|s| Effort::parse(&s));
                want = want.or(native);
                if let Some(effort) = want.and_then(|w| clamp(entry, w)) {
                    r.insert("effort".into(), openai(effort));
                }
            } else if let Some(effort) = want.and_then(|w| clamp(entry, w)) {
                body.insert("reasoning".into(), json!({ "effort": openai(effort) }));
            }
            if fast {
                body.insert("service_tier".into(), json!("priority"));
            }
        }
        Dialect::Messages => {
            if let (Some(w), Some(thinking)) = (want, entry.thinking)
                && let Some(effort) = clamp(entry, w)
            {
                claude_thinking(entry, thinking, effort, body);
            }
            if fast {
                body.insert("speed".into(), json!("fast"));
            }
        }
    }
}

fn openai(effort: Effort) -> Value {
    Value::String(match effort {
        Effort::Off => "none".into(),
        e => e.as_str().into(),
    })
}

fn claude_thinking(e: &Entry, thinking: Thinking, effort: Effort, body: &mut Map<String, Value>) {
    // How the caller wants thinking shown (`summarized`, `omitted`) stays.
    let display = body.get("thinking").and_then(|t| t.get("display")).cloned();
    let with_display = |mut t: Value| {
        if let Some(d) = &display {
            t["display"] = d.clone();
        }
        t
    };
    let config = body
        .entry("output_config")
        .or_insert_with(|| Value::Object(Map::new()));
    let config = config.as_object_mut();
    match (thinking, effort) {
        (Thinking::Adaptive, Effort::Off) => {
            if let Some(c) = config {
                c.remove("effort");
            }
            let off = e.off.as_deref().unwrap_or("disabled");
            body.insert("thinking".into(), json!({ "type": off }));
        }
        (Thinking::Adaptive, effort) => {
            if let Some(c) = config {
                c.insert("effort".into(), json!(effort.as_str()));
            }
            body.insert(
                "thinking".into(),
                with_display(json!({ "type": "adaptive" })),
            );
        }
        (Thinking::Budget, Effort::Off) => {
            body.remove("thinking");
        }
        (Thinking::Budget, effort) => {
            let budget = effort.budget();
            body.insert(
                "thinking".into(),
                with_display(json!({ "type": "enabled", "budget_tokens": budget })),
            );
            let max = body.get("max_tokens").and_then(Value::as_u64).unwrap_or(0);
            if max <= budget {
                body.insert("max_tokens".into(), json!(budget + 4096));
            }
            // Thinking takes neither.
            body.remove("temperature");
            body.remove("top_k");
        }
    }
    if body
        .get("output_config")
        .and_then(Value::as_object)
        .is_some_and(Map::is_empty)
    {
        body.remove("output_config");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn adapted(kind: AccountKind, dialect: Dialect, body: Value) -> Value {
        let Value::Object(mut b) = body else {
            unreachable!()
        };
        adapt(kind, dialect, &mut b);
        Value::Object(b)
    }

    #[test]
    fn matches_the_longest_prefix() {
        assert_eq!(
            capabilities(AccountKind::AnthropicApiKey, "claude-opus-5-5").default_effort,
            Some(Effort::Medium)
        );
        assert_eq!(
            capabilities(AccountKind::AnthropicApiKey, "claude-opus-5").efforts[0],
            Effort::Off
        );
        let codex = capabilities(AccountKind::CodexOauth, "gpt-5.1-codex-max");
        assert_eq!(codex.context_window, Some(400_000));
        assert_eq!(codex.efforts.last(), Some(&Effort::Xhigh));
        assert!(!capabilities(AccountKind::CodexOauth, "gpt-5").fast);
        assert!(capabilities(AccountKind::OpenaiApiKey, "gpt-5").fast);
        assert!(capabilities(AccountKind::AnthropicApiKey, "claude-haiku-4-5").thinking_toggle);
        assert_eq!(
            capabilities(AccountKind::OpenaiApiKey, "my-model"),
            Capabilities::default()
        );
    }

    #[test]
    fn clamps_to_what_the_model_takes() {
        let e = lookup("gpt-5").unwrap();
        assert_eq!(clamp(e, Effort::Off), Some(Effort::Minimal));
        assert_eq!(clamp(e, Effort::Max), Some(Effort::High));
        let e = lookup("gpt-5.1-codex").unwrap();
        assert_eq!(clamp(e, Effort::Minimal), Some(Effort::Low));
        assert_eq!(clamp(lookup("gpt-4o").unwrap(), Effort::High), None);
    }

    #[test]
    fn openai_takes_reasoning_effort() {
        let b = adapted(
            AccountKind::OpenaiApiKey,
            Dialect::ChatCompletions,
            json!({ "model": "gpt-5.1", "reasoning_effort": "off", "service_tier": "priority" }),
        );
        assert_eq!(b["reasoning_effort"], "none");
        assert_eq!(b["service_tier"], "priority");
        let b = adapted(
            AccountKind::OpenaiApiKey,
            Dialect::ChatCompletions,
            json!({ "model": "gpt-4o", "reasoning_effort": "high" }),
        );
        assert!(b.get("reasoning_effort").is_none());
        let b = adapted(
            AccountKind::OpenaiApiKey,
            Dialect::ChatCompletions,
            json!({ "model": "custom", "reasoning_effort": "max", "speed": "fast" }),
        );
        assert_eq!(b["reasoning_effort"], "max");
        assert_eq!(b["speed"], "fast");
    }

    #[test]
    fn responses_take_reasoning_effort_in_reasoning() {
        let b = adapted(
            AccountKind::CodexOauth,
            Dialect::Responses,
            json!({ "model": "gpt-5.1-codex-max", "reasoning_effort": "max", "service_tier": "priority" }),
        );
        assert_eq!(b["reasoning"], json!({ "effort": "xhigh" }));
        assert!(b.get("reasoning_effort").is_none() && b.get("service_tier").is_none());
        let b = adapted(
            AccountKind::OpenaiApiKey,
            Dialect::Responses,
            json!({ "model": "gpt-5", "reasoning": { "effort": "none", "summary": "auto" } }),
        );
        assert_eq!(
            b["reasoning"],
            json!({ "effort": "minimal", "summary": "auto" })
        );
    }

    #[test]
    fn claude_takes_thinking() {
        let b = adapted(
            AccountKind::AnthropicApiKey,
            Dialect::Messages,
            json!({ "model": "claude-opus-5-5", "max_tokens": 64000, "reasoning_effort": "xhigh", "speed": "fast" }),
        );
        assert_eq!(b["thinking"], json!({ "type": "adaptive" }));
        assert_eq!(b["output_config"], json!({ "effort": "xhigh" }));
        assert_eq!(b["speed"], "fast");
        // Opus 5.5 can't turn thinking off: the lowest effort instead.
        let b = adapted(
            AccountKind::AnthropicApiKey,
            Dialect::Messages,
            json!({ "model": "claude-opus-5-5", "reasoning_effort": "off" }),
        );
        assert_eq!(b["output_config"], json!({ "effort": "low" }));
        let b = adapted(
            AccountKind::AnthropicApiKey,
            Dialect::Messages,
            json!({ "model": "claude-sonnet-5-5", "reasoning_effort": "off", "output_config": { "effort": "high" } }),
        );
        assert_eq!(b["thinking"], json!({ "type": "between_tools" }));
        assert!(b.get("output_config").is_none());
        let b = adapted(
            AccountKind::AnthropicApiKey,
            Dialect::Messages,
            json!({ "model": "claude-haiku-4-5", "max_tokens": 4096, "temperature": 0.3, "reasoning_effort": "high", "speed": "fast" }),
        );
        assert_eq!(
            b["thinking"],
            json!({ "type": "enabled", "budget_tokens": 8192 })
        );
        assert_eq!(b["max_tokens"], 8192 + 4096);
        assert!(b.get("temperature").is_none() && b.get("speed").is_none());
        // Pi's budget thinking for a model that thinks adaptively: replaced,
        // keeping how it's shown.
        let b = adapted(
            AccountKind::AnthropicApiKey,
            Dialect::Messages,
            json!({ "model": "claude-opus-5-5", "max_tokens": 32000, "reasoning_effort": "high",
                    "thinking": { "type": "enabled", "budget_tokens": 16384, "display": "summarized" } }),
        );
        assert_eq!(
            b["thinking"],
            json!({ "type": "adaptive", "display": "summarized" })
        );
        assert_eq!(b["output_config"], json!({ "effort": "high" }));
        // A model it doesn't know gets no field Anthropic would refuse.
        let b = adapted(
            AccountKind::AnthropicApiKey,
            Dialect::Messages,
            json!({ "model": "my-claude", "reasoning_effort": "high" }),
        );
        assert!(b.get("reasoning_effort").is_none());
        // A caller's own `thinking` is left alone.
        let b = adapted(
            AccountKind::AnthropicApiKey,
            Dialect::Messages,
            json!({ "model": "claude-opus-4-6", "thinking": { "type": "adaptive" }, "output_config": { "effort": "low" } }),
        );
        assert_eq!(b["output_config"], json!({ "effort": "low" }));
    }
}
