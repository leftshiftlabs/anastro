//! An account's plan usage (§17.3): the windows a provider counts requests
//! against and the reset credits it offers, read from the provider's own usage
//! endpoint (a probe) or from what its responses report, and the redemption of
//! a reset credit. Codex logins and Claude logins with the profile scope can be
//! probed and reset; every kind reports what its responses carry.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;

use crate::claude::{ClaudeConfig, ClaudeTokens};
use crate::codex::{CodexConfig, CodexTokens};

/// One window a provider counts usage in.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Window {
    /// Stable per account: `five_hour`, `seven_day`, `primary`, `requests`, …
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

impl Window {
    /// Whether it's used up and hasn't reset yet.
    pub fn exhausted(&self, now: OffsetDateTime) -> bool {
        self.used_percent >= 100.0 && self.resets_at.is_none_or(|t| t > now)
    }
}

/// One kind of reset the account can redeem.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ResetOption {
    /// What to redeem: send as `credit`.
    pub id: String,
    pub label: String,
    pub description: String,
    pub available: i64,
    #[serde(default, with = "time::serde::rfc3339::option")]
    pub expires_at: Option<OffsetDateTime>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ResetCredits {
    pub available: i64,
    /// What a reset with no `credit` redeems.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next: Option<String>,
    #[serde(default, with = "time::serde::rfc3339::option")]
    pub next_expires_at: Option<OffsetDateTime>,
    #[serde(default)]
    pub options: Vec<ResetOption>,
}

/// What a probe read.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Reading {
    pub windows: Vec<Window>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reset_credits: Option<ResetCredits>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan: Option<String>,
}

#[derive(Debug, thiserror::Error)]
pub enum ProbeError {
    /// This credential can't read usage (a `claude setup-token` token, an API key).
    #[error("{0}")]
    Unsupported(String),
    /// The provider refused the credential.
    #[error("{0}")]
    Unauthorized(String),
    #[error("{0}")]
    Failed(String),
}

/// What redeeming a reset credit did.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Redeemed {
    Reset,
    /// Nothing was used up, so the credit was kept.
    NothingToReset,
    /// This request already redeemed it.
    AlreadyRedeemed,
    NoCredit,
}

#[derive(Debug, thiserror::Error)]
pub enum RedeemError {
    /// The provider answered: a new attempt is a new request.
    #[error("{0}")]
    Settled(String),
    /// No answer, or none that says what happened: retry with the same request ID.
    #[error("{0}")]
    Unsettled(String),
}

fn timestamp(v: &Value) -> Option<OffsetDateTime> {
    match v {
        Value::Number(n) => n
            .as_f64()
            .filter(|s| *s > 0.0)
            .and_then(|s| OffsetDateTime::from_unix_timestamp(s as i64).ok()),
        Value::String(s) => OffsetDateTime::parse(s.trim(), &Rfc3339).ok().or_else(|| {
            s.trim()
                .parse::<f64>()
                .ok()
                .and_then(|n| timestamp(&json!(n)))
        }),
        _ => None,
    }
}

fn clamp(p: f64) -> f64 {
    if p.is_finite() {
        p.clamp(0.0, 100.0)
    } else {
        0.0
    }
}

/// A window's label from its length: `Session` for five hours, `Weekly` for a week.
fn span(id: &str, minutes: Option<u32>) -> (&'static str, String) {
    match minutes {
        Some(300) => ("session", "Session".into()),
        Some(10080) => ("weekly", "Weekly".into()),
        Some(m) if m % 1440 == 0 => ("session", format!("{}-day", m / 1440)),
        Some(m) if m % 60 == 0 => ("session", format!("{}-hour", m / 60)),
        Some(m) => ("session", format!("{m}-minute")),
        None if id == "secondary" => ("weekly", "Weekly".into()),
        None => ("session", "Session".into()),
    }
}

/// A Go-style duration (`6m0s`, `1.5s`, `20ms`), as OpenAI's reset headers give it.
fn duration_secs(s: &str) -> Option<f64> {
    let mut total = 0.0;
    let mut num = String::new();
    let mut chars = s.trim().chars().peekable();
    let mut any = false;
    while let Some(c) = chars.next() {
        if c.is_ascii_digit() || c == '.' {
            num.push(c);
            continue;
        }
        let mut unit = c.to_string();
        if c == 'm' && chars.peek() == Some(&'s') {
            unit.push(chars.next()?);
        }
        let n: f64 = num.parse().ok()?;
        num.clear();
        total += n * match unit.as_str() {
            "h" => 3600.0,
            "m" => 60.0,
            "s" => 1.0,
            "ms" => 0.001,
            _ => return None,
        };
        any = true;
    }
    (any && num.is_empty()).then_some(total)
}

fn claude_window(
    kind: &str,
    utilization: f64,
    resets_at: Option<OffsetDateTime>,
) -> Option<Window> {
    let (window_kind, label, minutes) = match kind {
        "five_hour" => ("session", "Session".to_owned(), Some(300)),
        "seven_day" => ("weekly", "Weekly".to_owned(), Some(10080)),
        "seven_day_opus" => ("model", "Weekly · Opus".to_owned(), Some(10080)),
        "seven_day_sonnet" => ("model", "Weekly · Sonnet".to_owned(), Some(10080)),
        _ => return None,
    };
    Some(Window {
        id: kind.into(),
        kind: window_kind.into(),
        label,
        used_percent: clamp(utilization),
        resets_at,
        window_minutes: minutes,
    })
}

/// The windows the account's last responses reported: Codex's `x-codex-*`
/// headers, OpenAI's and Anthropic's rate-limit headers, and the rate-limit
/// events Claude Code sends (kept under `claude`).
pub fn from_limits(limits: &Value) -> Vec<Window> {
    let Some(m) = limits.as_object() else {
        return Vec::new();
    };
    let observed = m.get("observed_at").and_then(timestamp);
    let get = |k: &str| m.get(k).and_then(Value::as_str).map(str::trim);
    let num = |k: &str| get(k).and_then(|v| v.parse::<f64>().ok());
    let mut out = Vec::new();
    for id in ["primary", "secondary"] {
        let Some(used) = num(&format!("x-codex-{id}-used-percent")) else {
            continue;
        };
        let minutes = num(&format!("x-codex-{id}-window-minutes")).map(|m| m as u32);
        let resets_at = m
            .get(&format!("x-codex-{id}-reset-at"))
            .and_then(timestamp)
            .or_else(|| {
                let after = num(&format!("x-codex-{id}-reset-after-seconds"))?;
                Some(observed? + time::Duration::seconds_f64(after))
            });
        let (kind, label) = span(id, minutes);
        out.push(Window {
            id: id.into(),
            kind: kind.into(),
            label,
            used_percent: clamp(used),
            resets_at,
            window_minutes: minutes,
        });
    }
    for (what, label) in [
        ("requests", "Requests"),
        ("tokens", "Tokens"),
        ("input-tokens", "Input tokens"),
        ("output-tokens", "Output tokens"),
    ] {
        let openai = (
            num(&format!("x-ratelimit-limit-{what}")),
            num(&format!("x-ratelimit-remaining-{what}")),
            get(&format!("x-ratelimit-reset-{what}"))
                .and_then(duration_secs)
                .and_then(|s| Some(observed? + time::Duration::seconds_f64(s))),
        );
        let anthropic = (
            num(&format!("anthropic-ratelimit-{what}-limit")),
            num(&format!("anthropic-ratelimit-{what}-remaining")),
            m.get(&format!("anthropic-ratelimit-{what}-reset"))
                .and_then(timestamp),
        );
        for (limit, remaining, resets_at) in [openai, anthropic] {
            let (Some(limit), Some(remaining)) = (limit, remaining) else {
                continue;
            };
            if limit <= 0.0 {
                continue;
            }
            out.push(Window {
                id: what.into(),
                kind: "rate".into(),
                label: label.into(),
                used_percent: clamp((limit - remaining) / limit * 100.0),
                resets_at,
                window_minutes: None,
            });
        }
    }
    if let Some(claude) = m.get("claude").and_then(Value::as_object) {
        for (kind, info) in claude {
            let rejected = info["status"] == "rejected";
            let Some(utilization) = info["utilization"]
                .as_f64()
                .map(|u| u * 100.0)
                .or(rejected.then_some(100.0))
            else {
                continue;
            };
            out.extend(claude_window(
                kind,
                utilization,
                timestamp(&info["resetsAt"]),
            ));
        }
    }
    out
}

/// A Claude Code `rate_limit_event`'s info, merged into the account's `limits`
/// under `claude` by window type.
pub fn claude_event_limits(info: &Value) -> Option<Map<String, Value>> {
    let kind = info["rateLimitType"].as_str()?;
    let mut entry = Map::new();
    for k in ["status", "utilization", "resetsAt"] {
        if !info[k].is_null() {
            entry.insert(k.into(), info[k].clone());
        }
    }
    Some(Map::from_iter([(
        "claude".into(),
        json!({ kind: Value::Object(entry) }),
    )]))
}

async fn get_json(req: reqwest::RequestBuilder, what: &str) -> Result<Value, ProbeError> {
    let resp = req
        .timeout(std::time::Duration::from_secs(15))
        .send()
        .await
        .map_err(|e| ProbeError::Failed(format!("reaching {what}: {}", e.without_url())))?;
    let status = resp.status();
    match status.as_u16() {
        401 => {
            return Err(ProbeError::Unauthorized(format!(
                "{what} refused the account's credentials"
            )));
        }
        403 => {
            return Err(ProbeError::Unsupported(format!(
                "{what} refused this login ({status})"
            )));
        }
        _ if !status.is_success() => {
            return Err(ProbeError::Failed(format!("{what} answered {status}")));
        }
        _ => {}
    }
    resp.json()
        .await
        .map_err(|e| ProbeError::Failed(format!("reading {what}: {}", e.without_url())))
}

/// Where the Codex backend keeps usage and reset credits: beside `/codex`.
pub fn codex_wham(cfg: &CodexConfig) -> String {
    let backend = cfg.backend.trim_end_matches('/');
    format!("{}/wham", backend.strip_suffix("/codex").unwrap_or(backend))
}

fn codex_request(
    http: &reqwest::Client,
    cfg: &CodexConfig,
    tokens: &CodexTokens,
    url: String,
    post: Option<Value>,
) -> reqwest::RequestBuilder {
    let mut req = match post {
        Some(body) => http.post(url).json(&body),
        None => http.get(url),
    }
    .bearer_auth(&tokens.access_token)
    .header("originator", &cfg.originator);
    if let Some(a) = &tokens.account_id {
        req = req.header("chatgpt-account-id", a);
    }
    req
}

/// Read a Codex login's windows and reset credits.
pub async fn codex(
    http: &reqwest::Client,
    cfg: &CodexConfig,
    tokens: &CodexTokens,
    now: OffsetDateTime,
) -> Result<Reading, ProbeError> {
    let wham = codex_wham(cfg);
    let usage = get_json(
        codex_request(http, cfg, tokens, format!("{wham}/usage"), None),
        "the Codex usage endpoint",
    )
    .await?;
    let mut windows = Vec::new();
    for (id, key) in [
        ("primary", "primary_window"),
        ("secondary", "secondary_window"),
    ] {
        let w = &usage["rate_limit"][key];
        let Some(used) = w["used_percent"].as_f64() else {
            continue;
        };
        let minutes = w["limit_window_seconds"].as_u64().map(|s| (s / 60) as u32);
        let (kind, label) = span(id, minutes);
        windows.push(Window {
            id: id.into(),
            kind: kind.into(),
            label,
            used_percent: clamp(used),
            resets_at: timestamp(&w["reset_at"]).or_else(|| {
                w["reset_after_seconds"]
                    .as_f64()
                    .map(|s| now + time::Duration::seconds_f64(s))
            }),
            window_minutes: minutes,
        });
    }
    // Reset credits are a newer endpoint: usage stands without them.
    let credits = get_json(
        codex_request(
            http,
            cfg,
            tokens,
            format!("{wham}/rate-limit-reset-credits"),
            None,
        ),
        "the Codex reset credits endpoint",
    )
    .await
    .ok()
    .map(|v| codex_credits(&v, now));
    Ok(Reading {
        windows,
        reset_credits: credits,
        plan: usage["plan_type"].as_str().map(str::to_owned),
    })
}

fn codex_credits(v: &Value, now: OffsetDateTime) -> ResetCredits {
    let mut live: Vec<(String, OffsetDateTime)> = v["credits"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|c| c["reset_type"] == "codex_rate_limits" && c["status"] == "available")
        .filter_map(|c| Some((c["id"].as_str()?.to_owned(), timestamp(&c["expires_at"])?)))
        .filter(|(_, exp)| *exp > now)
        .collect();
    live.sort_by_key(|(_, exp)| *exp);
    let next = live.first().cloned();
    ResetCredits {
        available: live.len() as i64,
        next: next.as_ref().map(|(id, _)| id.clone()),
        next_expires_at: next.as_ref().map(|(_, exp)| *exp),
        options: next
            .into_iter()
            .map(|(id, exp)| ResetOption {
                id,
                label: "Usage reset".into(),
                description: "Refills your Codex usage limits.".into(),
                available: live.len() as i64,
                expires_at: Some(exp),
            })
            .collect(),
    }
}

/// Redeem a Codex reset credit. `request_id` is the redemption's idempotency
/// key: reuse it until the backend answers.
pub async fn codex_redeem(
    http: &reqwest::Client,
    cfg: &CodexConfig,
    tokens: &CodexTokens,
    credit: &str,
    request_id: &str,
) -> Result<Redeemed, RedeemError> {
    let url = format!("{}/rate-limit-reset-credits/consume", codex_wham(cfg));
    let resp = codex_request(
        http,
        cfg,
        tokens,
        url,
        Some(json!({ "redeem_request_id": request_id, "credit_id": credit })),
    )
    .timeout(std::time::Duration::from_secs(25))
    .send()
    .await
    .map_err(|e| {
        RedeemError::Unsettled(format!("reaching the Codex backend: {}", e.without_url()))
    })?;
    let status = resp.status();
    if matches!(status.as_u16(), 401 | 403) {
        return Err(RedeemError::Settled(
            "the Codex backend refused the account's credentials; re-authenticate it".into(),
        ));
    }
    if status.as_u16() == 429 {
        return Err(RedeemError::Settled(
            "the Codex backend is rate limiting resets; try again soon".into(),
        ));
    }
    if !status.is_success() {
        return Err(RedeemError::Unsettled(format!(
            "the Codex backend answered {status}"
        )));
    }
    let v: Value = resp
        .json()
        .await
        .map_err(|e| RedeemError::Unsettled(format!("reading the answer: {}", e.without_url())))?;
    match v["code"].as_str() {
        Some("reset") => Ok(Redeemed::Reset),
        Some("nothing_to_reset") => Ok(Redeemed::NothingToReset),
        Some("already_redeemed") => Ok(Redeemed::AlreadyRedeemed),
        Some("no_credit") => Ok(Redeemed::NoCredit),
        _ => Err(RedeemError::Unsettled(
            "the Codex backend gave an answer this cluster doesn't know".into(),
        )),
    }
}

/// Read a Claude login's windows and reset credits.
pub async fn claude(
    http: &reqwest::Client,
    cfg: &ClaudeConfig,
    tokens: &ClaudeTokens,
    now: OffsetDateTime,
) -> Result<Reading, ProbeError> {
    if !tokens.has_profile() {
        return Err(ProbeError::Unsupported(
            "this Claude login lacks the profile scope; sign in again".into(),
        ));
    }
    let mut req = http.get(format!(
        "{}/api/oauth/usage?cedar_ember=1&skip_spend=1",
        cfg.api
    ));
    for (k, v) in cfg.api_headers(&tokens.access_token) {
        req = req.header(k, v);
    }
    let v = get_json(req, "Claude's usage endpoint").await?;
    let mut windows: Vec<Window> = [
        "five_hour",
        "seven_day",
        "seven_day_opus",
        "seven_day_sonnet",
    ]
    .iter()
    .filter_map(|k| {
        let w = &v[*k];
        claude_window(k, w["utilization"].as_f64()?, timestamp(&w["resets_at"]))
    })
    .collect();
    for l in v["limits"].as_array().into_iter().flatten() {
        let (Some(name), Some(percent)) = (
            l["scope"]["model"]["display_name"].as_str(),
            l["percent"].as_f64(),
        ) else {
            continue;
        };
        if l["kind"] != "weekly_scoped" {
            continue;
        }
        let id = format!(
            "seven_day_{}",
            name.to_lowercase()
                .replace(|c: char| !c.is_ascii_alphanumeric(), "_")
        );
        if windows.iter().any(|w| w.id == id) {
            continue;
        }
        windows.push(Window {
            id,
            kind: "model".into(),
            label: format!("Weekly · {name}"),
            used_percent: clamp(percent),
            resets_at: timestamp(&l["resets_at"]),
            window_minutes: Some(10080),
        });
    }
    Ok(Reading {
        windows,
        reset_credits: claude_credits(&v["cedar_ember"], now),
        plan: None,
    })
}

/// Claude Code's grouping of a grant: one that gives back weekly usage is a
/// model's reset, else its declared type, else what it clears.
fn grant_kind(g: &Value) -> &'static str {
    if g["gives_back_weekly"] == true {
        return "model";
    }
    match g["type"].as_str() {
        Some("session") => return "session",
        Some("weekly") => return "weekly",
        Some("full") => return "full",
        _ => {}
    }
    let clears: Vec<&str> = g["clears"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    let session = clears.contains(&"five_hour");
    let other = clears.iter().any(|c| *c != "five_hour");
    match (session, other) {
        (true, false) => "session",
        (false, true) => "weekly",
        _ => "full",
    }
}

const GRANT_KINDS: [(&str, &str, &str); 4] = [
    ("session", "5-hour reset", "Refills your 5-hour limit."),
    ("weekly", "Weekly reset", "Refills your weekly limit."),
    (
        "model",
        "Model reset",
        "Refills one model's allowance and gives back what it used of your weekly limit.",
    ),
    (
        "full",
        "Full reset",
        "Refills your 5-hour and weekly limits.",
    ),
];

fn grant_id_ok(id: &str) -> bool {
    (1..=40).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
}

fn claude_credits(block: &Value, now: OffsetDateTime) -> Option<ResetCredits> {
    if block["eligible"] != true {
        return None;
    }
    let live: Vec<&Value> = block["grants"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|g| {
            g["id"].as_str().is_some_and(grant_id_ok) && g["resets_left"].as_i64().is_some()
        })
        .filter(|g| g["paused"] != true && g["usable_now"] == true)
        .filter(|g| g["ends_at"].is_null() || timestamp(&g["ends_at"]).is_some_and(|t| t > now))
        .collect();
    let next = live
        .iter()
        .find(|g| g["id"].as_str().is_some() && g["id"] == block["next_grant_id"]);
    let options = GRANT_KINDS
        .iter()
        .filter_map(|(kind, label, description)| {
            let grants: Vec<&&Value> = live
                .iter()
                .filter(|g| grant_kind(g) == *kind && g["resets_left"].as_i64() != Some(0))
                .collect();
            let first = grants.first()?;
            Some(ResetOption {
                id: first["id"].as_str()?.to_owned(),
                label: (*label).into(),
                description: (*description).into(),
                available: grants
                    .iter()
                    .filter_map(|g| g["resets_left"].as_i64())
                    .sum(),
                expires_at: timestamp(&first["ends_at"]),
            })
        })
        .collect::<Vec<_>>();
    Some(ResetCredits {
        available: if next.is_some() {
            live.iter().filter_map(|g| g["resets_left"].as_i64()).sum()
        } else {
            0
        },
        next: next.and_then(|g| g["id"].as_str()).map(str::to_owned),
        next_expires_at: next.and_then(|g| timestamp(&g["ends_at"])),
        options: if next.is_some() { options } else { Vec::new() },
    })
}

/// Redeem a Claude reset credit (a grant). `request_id` is the claim's
/// idempotency key: reuse it until Claude answers.
pub async fn claude_redeem(
    http: &reqwest::Client,
    cfg: &ClaudeConfig,
    tokens: &ClaudeTokens,
    grant: &str,
    request_id: &str,
) -> Result<Redeemed, RedeemError> {
    if !grant_id_ok(grant)
        || !(1..=64).contains(&request_id.len())
        || !request_id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        return Err(RedeemError::Settled(
            "that isn't a reset credit of this account".into(),
        ));
    }
    let Some(org) = tokens.organization_uuid.as_deref() else {
        return Err(RedeemError::Settled(
            "this Claude login names no organization; sign in again".into(),
        ));
    };
    let mut req = http
        .post(format!(
            "{}/api/organizations/{}/reset_rate_limits",
            cfg.api,
            crate::codex::urlencode(org)
        ))
        .json(&json!({ "program": "cedar_ember", "grant_id": grant, "request_id": request_id }))
        .timeout(std::time::Duration::from_secs(25));
    for (k, v) in cfg.api_headers(&tokens.access_token) {
        req = req.header(k, v);
    }
    let resp = req
        .send()
        .await
        .map_err(|e| RedeemError::Unsettled(format!("reaching Claude: {}", e.without_url())))?;
    let status = resp.status();
    match status.as_u16() {
        429 => {
            return Err(RedeemError::Settled(
                "Claude is rate limiting resets; try again soon".into(),
            ));
        }
        401 | 403 => {
            return Err(RedeemError::Settled(
                "Claude refused this login; sign in again to redeem resets".into(),
            ));
        }
        _ if !status.is_success() => {
            return Err(RedeemError::Unsettled(format!("Claude answered {status}")));
        }
        _ => {}
    }
    let v: Value = resp.json().await.map_err(|e| {
        RedeemError::Unsettled(format!("reading Claude's answer: {}", e.without_url()))
    })?;
    match v["result"].as_str() {
        Some("reset") => Ok(Redeemed::Reset),
        Some("not_limited") => Ok(Redeemed::NothingToReset),
        Some("already_used") => Ok(Redeemed::AlreadyRedeemed),
        Some("ineligible") => Ok(Redeemed::NoCredit),
        Some("cooldown") => Err(RedeemError::Settled(
            "Claude resets are cooling down; try again later".into(),
        )),
        _ => Err(RedeemError::Unsettled(
            "Claude couldn't confirm the reset; if you're still limited in a moment, try again"
                .into(),
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(s: &str) -> OffsetDateTime {
        OffsetDateTime::parse(s, &Rfc3339).unwrap()
    }

    #[test]
    fn windows_from_response_headers() {
        let limits = json!({
            "observed_at": "2026-12-01T00:00:00Z",
            "x-codex-primary-used-percent": "8",
            "x-codex-primary-window-minutes": "300",
            "x-codex-primary-reset-after-seconds": "600",
            "x-codex-secondary-used-percent": "100",
            "x-codex-secondary-window-minutes": "10080",
            "x-codex-secondary-reset-at": "1764633600",
            "x-ratelimit-limit-requests": "100",
            "x-ratelimit-remaining-requests": "25",
            "x-ratelimit-reset-requests": "6m0s",
            "anthropic-ratelimit-tokens-limit": "1000",
            "anthropic-ratelimit-tokens-remaining": "900",
            "anthropic-ratelimit-tokens-reset": "2026-12-01T00:01:00Z",
            "claude": {
                "five_hour": { "status": "allowed", "utilization": 0.25, "resetsAt": 1764561600 },
                "seven_day": { "status": "rejected", "resetsAt": 1764892800 },
                "overage": { "status": "allowed", "utilization": 0.1 },
            },
        });
        let w = from_limits(&limits);
        let by = |id: &str| w.iter().find(|w| w.id == id).unwrap();
        assert_eq!(by("primary").label, "Session");
        assert_eq!(by("primary").resets_at, Some(at("2026-12-01T00:10:00Z")));
        assert_eq!(by("secondary").kind, "weekly");
        assert!(by("secondary").exhausted(at("2025-01-01T00:00:00Z")));
        assert_eq!(by("requests").used_percent, 75.0);
        assert_eq!(by("requests").resets_at, Some(at("2026-12-01T00:06:00Z")));
        assert_eq!(by("tokens").used_percent, 10.0);
        assert_eq!(by("five_hour").used_percent, 25.0);
        assert_eq!(by("seven_day").used_percent, 100.0);
        assert!(!w.iter().any(|w| w.id == "overage"));
    }

    #[test]
    fn durations() {
        assert_eq!(duration_secs("6m0s"), Some(360.0));
        assert_eq!(duration_secs("1.5s"), Some(1.5));
        assert_eq!(duration_secs("20ms"), Some(0.02));
        assert_eq!(duration_secs("1h2m"), Some(3720.0));
        assert_eq!(duration_secs("12"), None);
    }

    #[test]
    fn claude_grants() {
        let now = at("2026-12-01T00:00:00Z");
        let block = json!({
            "eligible": true,
            "next_grant_id": "g_weekly",
            "grants": [
                { "id": "g_weekly", "resets_left": 2, "usable_now": true, "clears": ["seven_day"], "ends_at": "2026-12-20T00:00:00Z" },
                { "id": "g_session", "resets_left": 1, "usable_now": true, "type": "session" },
                { "id": "g_paused", "resets_left": 1, "usable_now": true, "paused": true },
                { "id": "g_gone", "resets_left": 1, "usable_now": true, "ends_at": "2026-11-01T00:00:00Z" },
                { "id": "BAD ID", "resets_left": 1, "usable_now": true },
            ],
        });
        let c = claude_credits(&block, now).unwrap();
        assert_eq!(c.available, 3);
        assert_eq!(c.next.as_deref(), Some("g_weekly"));
        assert_eq!(c.next_expires_at, Some(at("2026-12-20T00:00:00Z")));
        let labels: Vec<_> = c
            .options
            .iter()
            .map(|o| (o.id.as_str(), o.label.as_str(), o.available))
            .collect();
        assert_eq!(
            labels,
            [
                ("g_session", "5-hour reset", 1),
                ("g_weekly", "Weekly reset", 2)
            ]
        );
        assert!(claude_credits(&json!({ "eligible": false }), now).is_none());
    }

    #[test]
    fn codex_credit_list() {
        let now = at("2026-12-01T00:00:00Z");
        let c = codex_credits(
            &json!({ "credits": [
                { "id": "c2", "status": "available", "reset_type": "codex_rate_limits", "expires_at": "2026-12-09T00:00:00Z" },
                { "id": "c1", "status": "available", "reset_type": "codex_rate_limits", "expires_at": "2026-12-05T00:00:00Z" },
                { "id": "c0", "status": "redeemed", "reset_type": "codex_rate_limits", "expires_at": "2026-12-05T00:00:00Z" },
                { "id": "x", "status": "available", "reset_type": "other", "expires_at": "2026-12-05T00:00:00Z" },
            ] }),
            now,
        );
        assert_eq!((c.available, c.next.as_deref()), (2, Some("c1")));
    }

    #[test]
    fn wham_beside_codex() {
        let mut cfg = CodexConfig::pinned();
        assert_eq!(codex_wham(&cfg), "https://chatgpt.com/backend-api/wham");
        cfg.backend = "http://127.0.0.1:9/backend-api/codex/".into();
        assert_eq!(codex_wham(&cfg), "http://127.0.0.1:9/backend-api/wham");
    }
}
