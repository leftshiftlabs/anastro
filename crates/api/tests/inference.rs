//! Inference accounts and the gateway end to end (§17), on real Postgres,
//! against a fake provider: Anthropic and OpenAI APIs, the Codex backend and
//! its OAuth issuer, on one local server.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use anastro_api::{AppState, Inference, ServeOptions, ThreadGrant, app};
use anastro_db::{Db, PgPool};
use anastro_inference::claude::ClaudeConfig;
use anastro_inference::codex::{CodexConfig, unsigned_jwt};
use anastro_inference::{Kek, Signer, sse};
use anastro_iroh_transport::{EndpointId, Peer, SecretKey};
use axum::Router;
use axum::body::{Body, Bytes};
use axum::extract::{Path as UrlPath, RawQuery, State};
use axum::http::{HeaderMap, Method, Request, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tower::ServiceExt;
use uuid::Uuid;

const ANTHROPIC_KEY: &str = "sk-ant-test-0123456789";
const OPENAI_KEY: &str = "sk-openai-test-0123456789";
const CLAUDE_TOKEN: &str = "sk-ant-oat01-test-subscription-0123456789";
/// A Claude login's access token (Claude's are `sk-ant-oat01-` too).
const CLAUDE_ACCESS: &str = "sk-ant-oat01-test-login-access-0123456789";
const AGY_REFRESH: &str = "agy-refresh-token-0123456789";
const SIDECAR_TOKEN: &str = "0123456789abcdef0123456789abcdef";

/// What the fake provider saw and how it behaves.
#[derive(Default)]
struct Fake {
    requests: Vec<(String, HeaderMap, Value)>,
    /// The Codex access token the backend takes; the refresh token the issuer takes.
    access: String,
    refresh: String,
    refreshes: u32,
    reject_refresh: bool,
    /// Device-code polls answered "pending" before the approval.
    pending_polls: u32,
    /// `expires_in` of issued Codex tokens.
    expires_in: i64,
    /// What the Codex backend's `/models` answers; a 500 without.
    codex_models: Option<Value>,
    /// The OpenAI model `limited` answers normally: its limit ended early.
    limit_lifted: bool,
    /// The Codex login's primary window, and its reset credits.
    codex_used: f64,
    codex_credits: Vec<Value>,
    /// Consume calls answered 502 before one goes through.
    codex_consume_fail: u32,
    /// The Claude login's 5-hour window, and its grant's resets left.
    claude_used: f64,
    claude_resets_left: i64,
}

type Shared = Arc<Mutex<Fake>>;

fn id_token() -> String {
    unsigned_jwt(&json!({
        "email": "frank@example.com",
        "https://api.openai.com/auth": { "chatgpt_account_id": "acct_1", "chatgpt_plan_type": "pro" },
    }))
}

fn events(list: &[(&str, Value)]) -> Response {
    let body: String = list
        .iter()
        .map(|(e, d)| sse::encode(e, &d.to_string()))
        .collect();
    ([("content-type", "text/event-stream")], body).into_response()
}

fn responses_stream(model: &str) -> Response {
    let completed = json!({ "type": "response.completed", "response": {
        "id": "resp_1", "status": "completed", "model": model, "output": [],
        "usage": { "input_tokens": 20, "output_tokens": 4, "input_tokens_details": { "cached_tokens": 8 } } } });
    let item = json!({ "type": "response.output_item.done", "item": {
        "type": "message", "role": "assistant", "content": [{ "type": "output_text", "text": "pong" }] } });
    let mut list = vec![
        (
            "response.created",
            json!({ "type": "response.created", "response": { "id": "resp_1" } }),
        ),
        (
            "response.output_text.delta",
            json!({ "type": "response.output_text.delta", "delta": "pong" }),
        ),
        ("response.output_item.done", item),
    ];
    if model != "cutoff" {
        list.push(("response.completed", completed));
    }
    events(&list)
}

async fn record(fake: &Shared, path: &str, headers: &HeaderMap, body: &Bytes) -> Value {
    let v: Value = serde_json::from_slice(body).unwrap_or_default();
    fake.lock()
        .unwrap()
        .requests
        .push((path.into(), headers.clone(), v.clone()));
    v
}

fn header<'a>(h: &'a HeaderMap, name: &str) -> &'a str {
    h.get(name).and_then(|v| v.to_str().ok()).unwrap_or("")
}

async fn anthropic(State(fake): State<Shared>, headers: HeaderMap, body: Bytes) -> Response {
    let v = record(&fake, "/v1/messages", &headers, &body).await;
    if header(&headers, "x-api-key") != ANTHROPIC_KEY {
        return (StatusCode::UNAUTHORIZED, Json(json!({ "type": "error", "error": { "type": "authentication_error", "message": "invalid x-api-key" } }))).into_response();
    }
    if v["stream"] == true {
        return events(&[
            (
                "message_start",
                json!({ "type": "message_start", "message": { "id": "msg_1", "usage": { "input_tokens": 10, "cache_read_input_tokens": 2, "output_tokens": 1 } } }),
            ),
            (
                "content_block_delta",
                json!({ "type": "content_block_delta", "index": 0, "delta": { "type": "text_delta", "text": "pong" } }),
            ),
            (
                "message_delta",
                json!({ "type": "message_delta", "delta": { "stop_reason": "end_turn" }, "usage": { "output_tokens": 5 } }),
            ),
            ("message_stop", json!({ "type": "message_stop" })),
        ]);
    }
    Json(
        json!({ "id": "msg_1", "type": "message", "content": [{ "type": "text", "text": "pong" }],
                 "usage": { "input_tokens": 10, "output_tokens": 5 } }),
    )
    .into_response()
}

async fn claude(State(fake): State<Shared>, headers: HeaderMap, body: Bytes) -> Response {
    assert_eq!(
        header(&headers, "authorization"),
        format!("Bearer {SIDECAR_TOKEN}")
    );
    assert!(header(&headers, "anastro-claude-token").starts_with("sk-ant-oat01-"));
    let v = record(&fake, "/claude/messages", &headers, &body).await;
    if v["stream"] == true {
        // Like the sidecar, a rate-limit event as a comment callers ignore.
        let mut body = String::from(
            ": anastro-rate-limit {\"status\":\"allowed\",\"rateLimitType\":\"five_hour\",\"utilization\":0.25,\"resetsAt\":4102444800}\n\n",
        );
        for (e, d) in [
            (
                "message_start",
                json!({"type":"message_start","message":{"usage":{"input_tokens":12,"output_tokens":0}}}),
            ),
            (
                "message_delta",
                json!({"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":3}}),
            ),
            ("message_stop", json!({"type":"message_stop"})),
        ] {
            body += &sse::encode(e, &d.to_string());
        }
        ([("content-type", "text/event-stream")], body).into_response()
    } else {
        Json(json!({"type":"message","model":v["model"],"content":[{"type":"text","text":"pong"}],"usage":{"input_tokens":12,"output_tokens":3}})).into_response()
    }
}

fn bearer_is(headers: &HeaderMap, token: &str) -> bool {
    header(headers, "authorization") == format!("Bearer {token}")
}

async fn wham_usage(State(fake): State<Shared>, headers: HeaderMap) -> Response {
    record(&fake, "/backend-api/wham/usage", &headers, &Bytes::new()).await;
    let f = fake.lock().unwrap();
    if !bearer_is(&headers, &f.access) || header(&headers, "chatgpt-account-id") != "acct_1" {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let now = time::OffsetDateTime::now_utc().unix_timestamp();
    Json(json!({ "plan_type": "pro", "rate_limit": {
        "primary_window": { "used_percent": f.codex_used, "reset_at": now + 3600, "limit_window_seconds": 18000 },
        "secondary_window": { "used_percent": 10, "reset_at": now + 3 * 86400, "limit_window_seconds": 604800 },
    } }))
    .into_response()
}

async fn wham_credits(State(fake): State<Shared>, headers: HeaderMap) -> Response {
    record(
        &fake,
        "/backend-api/wham/rate-limit-reset-credits",
        &headers,
        &Bytes::new(),
    )
    .await;
    let f = fake.lock().unwrap();
    if !bearer_is(&headers, &f.access) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    Json(json!({ "credits": f.codex_credits })).into_response()
}

async fn wham_consume(State(fake): State<Shared>, headers: HeaderMap, body: Bytes) -> Response {
    let v = record(
        &fake,
        "/backend-api/wham/rate-limit-reset-credits/consume",
        &headers,
        &body,
    )
    .await;
    let mut f = fake.lock().unwrap();
    if !bearer_is(&headers, &f.access) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    if f.codex_consume_fail > 0 {
        f.codex_consume_fail -= 1;
        return StatusCode::BAD_GATEWAY.into_response();
    }
    let credit = v["credit_id"].as_str().unwrap_or_default().to_owned();
    match f
        .codex_credits
        .iter_mut()
        .find(|c| c["id"] == credit.as_str())
    {
        Some(c) if c["status"] == "available" => {
            c["status"] = json!("redeemed");
            c["request"] = v["redeem_request_id"].clone();
            f.codex_used = 0.0;
            Json(json!({ "code": "reset" })).into_response()
        }
        Some(c) if c["request"] == v["redeem_request_id"] => {
            Json(json!({ "code": "already_redeemed" })).into_response()
        }
        _ => Json(json!({ "code": "no_credit" })).into_response(),
    }
}

async fn claude_token(State(fake): State<Shared>, headers: HeaderMap, body: Bytes) -> Response {
    let v = record(&fake, "/v1/oauth/token", &headers, &body).await;
    assert_eq!(v["client_id"], ClaudeConfig::pinned().client_id);
    match v["grant_type"].as_str() {
        Some("authorization_code") => {
            assert!(v["code_verifier"].as_str().is_some_and(|c| c.len() >= 43));
            if v["code"] != "claude_code_1" {
                return (
                    StatusCode::UNAUTHORIZED,
                    Json(json!({ "error": "invalid_grant" })),
                )
                    .into_response();
            }
        }
        Some("refresh_token") => assert_eq!(v["refresh_token"], "claude-refresh-1"),
        other => panic!("grant {other:?}"),
    }
    Json(json!({ "access_token": CLAUDE_ACCESS, "refresh_token": "claude-refresh-1", "expires_in": 3600,
                 "scope": "user:profile user:inference user:sessions:claude_code",
                 "account": { "uuid": "claude-acct", "email_address": "c@example.com" },
                 "organization": { "uuid": "claude-org-1" } }))
    .into_response()
}

async fn claude_profile(State(fake): State<Shared>, headers: HeaderMap) -> Response {
    record(&fake, "/api/oauth/profile", &headers, &Bytes::new()).await;
    if !bearer_is(&headers, CLAUDE_ACCESS) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    Json(json!({ "organization": { "organization_type": "claude_max" } })).into_response()
}

async fn claude_usage(
    State(fake): State<Shared>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
) -> Response {
    record(&fake, "/api/oauth/usage", &headers, &Bytes::new()).await;
    assert_eq!(query.as_deref(), Some("cedar_ember=1&skip_spend=1"));
    assert_eq!(header(&headers, "anthropic-beta"), "oauth-2025-04-20");
    if bearer_is(&headers, CLAUDE_TOKEN) {
        // A setup token lacks the profile scope.
        return (
            StatusCode::FORBIDDEN,
            Json(json!({ "error": { "message": "scope" } })),
        )
            .into_response();
    }
    if !bearer_is(&headers, CLAUDE_ACCESS) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let f = fake.lock().unwrap();
    Json(json!({
        "five_hour": { "utilization": f.claude_used, "resets_at": "2099-01-01T05:00:00Z" },
        "seven_day": { "utilization": 40.0, "resets_at": "2099-01-07T00:00:00Z" },
        "cedar_ember": { "eligible": true, "next_grant_id": "g_session", "grants": [
            { "id": "g_session", "resets_left": f.claude_resets_left, "usable_now": f.claude_resets_left > 0, "type": "session" },
        ] },
    }))
    .into_response()
}

async fn claude_reset(
    State(fake): State<Shared>,
    UrlPath(org): UrlPath<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let v = record(
        &fake,
        "/api/organizations/reset_rate_limits",
        &headers,
        &body,
    )
    .await;
    assert_eq!(org, "claude-org-1");
    assert_eq!(v["program"], "cedar_ember");
    if !bearer_is(&headers, CLAUDE_ACCESS) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let mut f = fake.lock().unwrap();
    if v["grant_id"] != "g_session" || f.claude_resets_left == 0 {
        return Json(json!({ "result": "ineligible" })).into_response();
    }
    f.claude_resets_left -= 1;
    f.claude_used = 0.0;
    Json(json!({ "result": "reset" })).into_response()
}

fn agy_credential() -> String {
    json!({ "token": { "access_token": "at", "refresh_token": AGY_REFRESH }, "id_token_email": "g@example.com" })
        .to_string()
}

async fn antigravity_messages(
    State(fake): State<Shared>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    assert_eq!(
        header(&headers, "authorization"),
        format!("Bearer {SIDECAR_TOKEN}")
    );
    assert!(header(&headers, "anastro-antigravity-credential").contains(AGY_REFRESH));
    let v = record(&fake, "/antigravity/messages", &headers, &body).await;
    if v["stream"] == true {
        events(&[
            (
                "message_start",
                json!({"type":"message_start","message":{"usage":{"input_tokens":0,"output_tokens":0}}}),
            ),
            (
                "message_delta",
                json!({"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"input_tokens":20,"cache_read_input_tokens":5,"output_tokens":4}}),
            ),
            ("message_stop", json!({"type":"message_stop"})),
        ])
    } else {
        Json(json!({"type":"message","model":v["model"],"content":[{"type":"text","text":"pong"}],"usage":{"input_tokens":20,"output_tokens":4}})).into_response()
    }
}

async fn antigravity_models(
    State(fake): State<Shared>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    assert!(header(&headers, "anastro-antigravity-credential").contains(AGY_REFRESH));
    record(&fake, "/antigravity/models", &headers, &body).await;
    Json(json!({ "plan": "Google AI Pro", "models": [
        { "id": "gemini-3.8-flash", "name": "Gemini 3.8 Flash", "efforts": ["low", "high"] },
        { "id": "gpt-oss-120b-medium", "name": "GPT-OSS 120B (Medium)", "efforts": [] },
    ] }))
    .into_response()
}

async fn antigravity_login(
    State(fake): State<Shared>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    record(&fake, "/antigravity/logins", &headers, &body).await;
    Json(json!({ "id": "h1", "url": "https://accounts.google.com/o/oauth2/auth?client_id=c&state=s" })).into_response()
}

async fn antigravity_login_code(
    State(fake): State<Shared>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let v = record(&fake, "/antigravity/logins/h1", &headers, &body).await;
    if v["code"] != "good-code" {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "title": "Unauthorized", "status": 401, "detail": "couldn't log in: Malformed auth code." })),
        )
            .into_response();
    }
    Json(json!({ "credential": agy_credential(), "plan": "Google AI Pro", "email": "g@example.com" })).into_response()
}

use axum::Json;

async fn openai_responses(State(fake): State<Shared>, headers: HeaderMap, body: Bytes) -> Response {
    let v = record(&fake, "/v1/responses", &headers, &body).await;
    if header(&headers, "authorization") != format!("Bearer {OPENAI_KEY}") {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "error": { "message": "bad key" } })),
        )
            .into_response();
    }
    let model = v["model"].as_str().unwrap_or_default();
    if model == "stream-limited" {
        return events(&[(
            "response.failed",
            json!({"type": "response.failed", "response": {"error": {
                "code": "usage_limit_reached", "message": "Usage limit reached", "resets_in_seconds": 120
            }}}),
        )]);
    }
    if model == "limited" && !fake.lock().unwrap().limit_lifted {
        return (
            StatusCode::TOO_MANY_REQUESTS,
            [
                ("retry-after", "120"),
                ("x-ratelimit-remaining-requests", "0"),
            ],
            Json(json!({ "error": { "message": "Rate limit reached", "type": "requests" } })),
        )
            .into_response();
    }
    if v["stream"] == true {
        return responses_stream(model);
    }
    Json(json!({ "id": "resp_1", "status": "completed", "output": [],
                 "usage": { "input_tokens": 7, "output_tokens": 3 } }))
    .into_response()
}

async fn openai_chat(State(fake): State<Shared>, headers: HeaderMap, body: Bytes) -> Response {
    let v = record(&fake, "/v1/chat/completions", &headers, &body).await;
    let mut out = String::from("data: {\"choices\":[{\"delta\":{\"content\":\"pong\"}}]}\n\n");
    if v["stream_options"]["include_usage"] == true {
        out += "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":9,\"completion_tokens\":2}}\n\n";
    }
    out += "data: [DONE]\n\n";
    ([("content-type", "text/event-stream")], out).into_response()
}

async fn openai_models() -> Json<Value> {
    Json(json!({ "object": "list", "data": [{ "id": "gpt-test", "object": "model" }] }))
}

async fn codex_backend(State(fake): State<Shared>, headers: HeaderMap, body: Bytes) -> Response {
    let v = record(&fake, "/backend-api/codex/responses", &headers, &body).await;
    let access = fake.lock().unwrap().access.clone();
    if header(&headers, "authorization") != format!("Bearer {access}") {
        return (StatusCode::UNAUTHORIZED, "expired").into_response();
    }
    if header(&headers, "chatgpt-account-id") != "acct_1"
        || v["stream"] != true
        || v["store"] != false
        || v.get("temperature").is_some()
    {
        return (StatusCode::BAD_REQUEST, "codex terms").into_response();
    }
    let mut res = responses_stream(v["model"].as_str().unwrap_or_default());
    res.headers_mut()
        .insert("x-codex-primary-used-percent", "12".parse().unwrap());
    res
}

async fn codex_models(
    State(fake): State<Shared>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
) -> Response {
    let path = format!("/backend-api/codex/models?{}", query.unwrap_or_default());
    record(&fake, &path, &headers, &Bytes::new()).await;
    let f = fake.lock().unwrap();
    if header(&headers, "authorization") != format!("Bearer {}", f.access) {
        return (StatusCode::UNAUTHORIZED, "expired").into_response();
    }
    match &f.codex_models {
        Some(models) => Json(models.clone()).into_response(),
        None => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

async fn usercode(State(fake): State<Shared>, headers: HeaderMap, body: Bytes) -> Json<Value> {
    record(&fake, "/usercode", &headers, &body).await;
    Json(json!({ "device_auth_id": "dev_1", "user_code": "ABCD-1234", "interval": "1" }))
}

async fn device_token(State(fake): State<Shared>, body: Bytes) -> Response {
    let v: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(v["device_auth_id"], "dev_1");
    let mut f = fake.lock().unwrap();
    if f.pending_polls > 0 {
        f.pending_polls -= 1;
        return StatusCode::FORBIDDEN.into_response();
    }
    Json(json!({ "authorization_code": "code_1", "code_verifier": "verifier", "code_challenge": "c" }))
        .into_response()
}

async fn oauth_token(State(fake): State<Shared>, headers: HeaderMap, body: Bytes) -> Response {
    // Slow enough that concurrent refreshes overlap.
    tokio::time::sleep(Duration::from_millis(100)).await;
    let mut f = fake.lock().unwrap();
    let issue = |f: &mut Fake| {
        f.refreshes += 1;
        f.access = format!("access-{}", f.refreshes);
        f.refresh = format!("refresh-{}", f.refreshes);
        Json(
            json!({ "access_token": f.access, "refresh_token": f.refresh,
                     "id_token": id_token(), "expires_in": f.expires_in }),
        )
        .into_response()
    };
    if header(&headers, "content-type") == "application/x-www-form-urlencoded" {
        let form = String::from_utf8_lossy(&body);
        assert!(form.contains("grant_type=authorization_code") && form.contains("code=code_1"));
        assert!(form.contains("code_verifier=verifier"));
        return issue(&mut f);
    }
    let v: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(v["grant_type"], "refresh_token");
    if f.reject_refresh || v["refresh_token"] != f.refresh.as_str() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "invalid_grant" })),
        )
            .into_response();
    }
    issue(&mut f)
}

/// Anthropic's model catalog for Claude Code. Like the real one, it badges a
/// model only for the account's own token and Claude Code's client platform.
async fn claude_catalog(State(fake): State<Shared>, headers: HeaderMap) -> Json<Value> {
    record(&fake, "/api/model_selector/cc", &headers, &Bytes::new()).await;
    let badged = header(&headers, "authorization") == format!("Bearer {CLAUDE_TOKEN}")
        && header(&headers, "anthropic-client-platform") == "claude_code_cli";
    let cvp = |m: Value| {
        let mut m = m;
        if badged {
            m["badge"] = json!({ "message": "CVP: Defense Access", "variant": "neutral" });
            m["selector_badge"] = json!({ "message": "CVP", "variant": "neutral" });
        }
        m
    };
    Json(json!({
        "model_selector_config": [
            { "id": "cc", "models": [
                cvp(json!({ "id": "claude-opus-5-5", "name": "Opus 5.5" })),
                { "id": "claude-fable-5-2", "name": "Fable 5.2" },
                { "id": "claude-haiku-4-5-20251001", "name": "Haiku 4.5" },
            ] },
            { "id": "chat", "models": [
                { "id": "claude-haiku-4-5", "badge": { "message": "Not this surface", "variant": "neutral" } },
            ] },
        ],
        "resolution": "token_org",
    }))
}

async fn fake_provider() -> (String, Shared) {
    let fake: Shared = Arc::new(Mutex::new(Fake {
        expires_in: 3600,
        ..Default::default()
    }));
    let router = Router::new()
        .route("/v1/messages", post(anthropic))
        .route("/claude/messages", post(claude))
        .route("/api/model_selector/cc", get(claude_catalog))
        .route("/antigravity/messages", post(antigravity_messages))
        .route("/antigravity/models", post(antigravity_models))
        .route("/antigravity/logins", post(antigravity_login))
        .route("/antigravity/logins/{id}", post(antigravity_login_code))
        .route("/v1/responses", post(openai_responses))
        .route("/v1/chat/completions", post(openai_chat))
        .route("/v1/models", get(openai_models))
        .route("/backend-api/codex/responses", post(codex_backend))
        .route("/backend-api/codex/models", get(codex_models))
        .route("/api/accounts/deviceauth/usercode", post(usercode))
        .route("/api/accounts/deviceauth/token", post(device_token))
        .route("/oauth/token", post(oauth_token))
        .route("/backend-api/wham/usage", get(wham_usage))
        .route(
            "/backend-api/wham/rate-limit-reset-credits",
            get(wham_credits),
        )
        .route(
            "/backend-api/wham/rate-limit-reset-credits/consume",
            post(wham_consume),
        )
        .route("/v1/oauth/token", post(claude_token))
        .route("/api/oauth/profile", get(claude_profile))
        .route("/api/oauth/usage", get(claude_usage))
        .route(
            "/api/organizations/{org}/reset_rate_limits",
            post(claude_reset),
        )
        .layer(axum::extract::DefaultBodyLimit::disable())
        .with_state(fake.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    (base, fake)
}

struct Cluster {
    pool: PgPool,
    nodes: Vec<Router>,
    inference: Vec<Arc<Inference>>,
    fake: Shared,
    base: String,
}

impl Cluster {
    /// `n` apid nodes on one database, with the same keys.
    async fn new(pool: PgPool, n: usize) -> Self {
        let kek = Kek::generate();
        Self::with_keks(pool, vec![kek; n]).await
    }

    /// An apid node per KEK on one database, with the same token key.
    async fn with_keks(pool: PgPool, keks: Vec<Kek>) -> Self {
        let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
        let (base, fake) = fake_provider().await;
        let mut codex = CodexConfig::pinned();
        codex.issuer = base.clone();
        codex.backend = format!("{base}/backend-api/codex");
        let mut claude = ClaudeConfig::pinned();
        claude.token_url = format!("{base}/v1/oauth/token");
        let signer = Signer::generate();
        let inference: Vec<Arc<Inference>> = keks
            .into_iter()
            .map(|kek| {
                Arc::new(
                    Inference::new(kek.clone(), signer.clone())
                        .with_agents(anastro_agents_client::Client::new(&base, SIDECAR_TOKEN))
                        .with_codex(codex.clone())
                        .with_claude(claude.clone())
                        .with_claude_api(&base)
                        .with_http_base_urls(true),
                )
            })
            .collect();
        let nodes = inference
            .iter()
            .map(|inf| {
                app(
                    AppState {
                        db: Some(pool.clone().into()),
                        inference: Some(inf.clone()),
                        ..Default::default()
                    },
                    ServeOptions { ui_dir: None },
                )
            })
            .collect();
        Self {
            pool,
            nodes,
            inference,
            fake,
            base,
        }
    }

    async fn call_on(
        &self,
        node: usize,
        method: Method,
        path: &str,
        peer: Option<EndpointId>,
        headers: &[(&str, &str)],
        body: Option<Value>,
    ) -> (StatusCode, HeaderMap, Bytes) {
        let mut req = Request::builder().method(method).uri(path);
        if body.is_some() {
            req = req.header("content-type", "application/json");
        }
        for (k, v) in headers {
            req = req.header(*k, *v);
        }
        let mut req = req
            .body(body.map_or(Body::empty(), |b| Body::from(b.to_string())))
            .unwrap();
        if let Some(id) = peer {
            req.extensions_mut().insert(Peer(id));
        }
        let res = self.nodes[node].clone().oneshot(req).await.unwrap();
        let (parts, body) = res.into_parts();
        (
            parts.status,
            parts.headers,
            body.collect().await.unwrap().to_bytes(),
        )
    }

    async fn call(
        &self,
        method: Method,
        path: &str,
        peer: Option<EndpointId>,
        body: Option<Value>,
    ) -> (StatusCode, Value) {
        let (status, _, bytes) = self.call_on(0, method, path, peer, &[], body).await;
        (status, serde_json::from_slice(&bytes).unwrap_or_default())
    }

    /// A gateway call with a token, as Pi's provider makes it.
    async fn gateway(
        &self,
        path: &str,
        token: &str,
        extra: &[(&str, &str)],
        body: Value,
    ) -> (StatusCode, HeaderMap, Bytes) {
        let auth = format!("Bearer {token}");
        let mut headers = vec![("authorization", auth.as_str())];
        headers.extend_from_slice(extra);
        self.call_on(0, Method::POST, path, None, &headers, Some(body))
            .await
    }

    fn upstream(&self, path: &str) -> Vec<(HeaderMap, Value)> {
        self.fake
            .lock()
            .unwrap()
            .requests
            .iter()
            .filter(|(p, ..)| p == path)
            .map(|(_, h, b)| (h.clone(), b.clone()))
            .collect()
    }

    /// Usage rows are written once a response ends; wait for `n`.
    async fn usage(&self, n: i64) -> Vec<(String, i64, i64, String, Option<Uuid>)> {
        for _ in 0..100 {
            let (count,): (i64,) = sqlx::query_as("select count(*) from inference.usage")
                .fetch_one(&self.pool)
                .await
                .unwrap();
            if count >= n {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        sqlx::query_as(
            "select model, input_tokens, output_tokens, outcome, thread_id from inference.usage order by id",
        )
        .fetch_all(&self.pool)
        .await
        .unwrap()
    }
}

struct User {
    id: Uuid,
    key: EndpointId,
}

async fn user(pool: &PgPool, name: &str) -> User {
    let id = Uuid::now_v7();
    let key = SecretKey::generate().public();
    sqlx::query("insert into auth.users (id, name) values ($1, $2)")
        .bind(id)
        .bind(name)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("insert into auth.devices (endpoint_id, user_id, name) values ($1, $2, 'laptop')")
        .bind(key.to_string())
        .bind(id)
        .execute(pool)
        .await
        .unwrap();
    User { id, key }
}

async fn org(pool: &PgPool, name: &str, members: &[(&User, &str)]) -> Uuid {
    let id = Uuid::now_v7();
    sqlx::query("insert into auth.orgs (id, name) values ($1, $2)")
        .bind(id)
        .bind(name)
        .execute(pool)
        .await
        .unwrap();
    for (u, role) in members {
        sqlx::query("insert into auth.org_members (org_id, user_id, role) values ($1, $2, $3)")
            .bind(id)
            .bind(u.id)
            .bind(role)
            .execute(pool)
            .await
            .unwrap();
    }
    id
}

fn sse_events(bytes: &Bytes) -> Vec<sse::Event> {
    sse::Parser::default().feed(bytes)
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn api_keys_link_serve_and_never_leak(pool: PgPool) {
    let c = Cluster::new(pool.clone(), 1).await;
    let owner = user(&pool, "owner").await;
    let member = user(&pool, "member").await;
    let stranger = user(&pool, "stranger").await;
    let acme = org(&pool, "acme", &[(&owner, "owner"), (&member, "member")]).await;
    org(&pool, "elsewhere", &[(&stranger, "owner")]).await;

    let link = json!({ "org": "acme", "kind": "anthropic-api-key", "label": "Team Claude",
                       "api_key": ANTHROPIC_KEY, "base_url": c.base });
    let (status, _) = c
        .call(
            Method::POST,
            "/v1/inference/accounts",
            Some(member.key),
            Some(link.clone()),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "members don't link accounts");
    let (status, _) = c
        .call(
            Method::POST,
            "/v1/inference/accounts",
            None,
            Some(link.clone()),
        )
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, body) = c
        .call(
            Method::POST,
            "/v1/inference/accounts",
            Some(owner.key),
            Some(link),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert_eq!(body["state"], "linked");
    let account = body["account"]["id"].as_str().unwrap().to_owned();
    assert_eq!(body["account"]["org"], acme.to_string());
    assert_eq!(
        body["account"]["default"], true,
        "an org's first account is its default"
    );
    assert!(!body.to_string().contains(ANTHROPIC_KEY));

    // Sealed at rest: neither the database nor its events hold the key.
    let (ct,): (Vec<u8>,) = sqlx::query_as("select ciphertext from inference.credentials")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert!(
        !ct.windows(ANTHROPIC_KEY.len())
            .any(|w| w == ANTHROPIC_KEY.as_bytes())
    );
    let (events,): (String,) =
        sqlx::query_as("select string_agg(payload::text, ' ') from core.events")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert!(!events.contains(ANTHROPIC_KEY));

    let (_, list) = c
        .call(
            Method::GET,
            "/v1/inference/accounts",
            Some(member.key),
            None,
        )
        .await;
    assert_eq!(
        list.as_array().unwrap().len(),
        1,
        "members see the org's accounts"
    );
    let (_, list) = c
        .call(
            Method::GET,
            "/v1/inference/accounts",
            Some(stranger.key),
            None,
        )
        .await;
    assert_eq!(list, json!([]));
    let (status, _) = c
        .call(
            Method::GET,
            &format!("/v1/inference/accounts/{account}"),
            Some(stranger.key),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // A personal token, used the way the Anthropic SDK sends it.
    let (status, issued) = c
        .call(
            Method::POST,
            "/v1/inference/tokens",
            Some(member.key),
            Some(json!({ "org": "acme", "ttl_seconds": 3600 })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{issued}");
    let token = issued["token"].as_str().unwrap().to_owned();
    let (status, _) = c
        .call(
            Method::POST,
            "/v1/inference/tokens",
            Some(member.key),
            Some(json!({ "org": "acme", "ttl_seconds": 90000 })),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "longer than personal_max");

    let request = json!({ "model": "claude-test", "max_tokens": 16, "stream": true,
                          "messages": [{ "role": "user", "content": "ping" }] });
    let (status, headers, body) = c
        .call_on(
            0,
            Method::POST,
            "/v1/inference/anthropic/v1/messages",
            None,
            &[
                ("x-api-key", token.as_str()),
                ("anthropic-version", "2023-06-01"),
            ],
            Some(request.clone()),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(header(&headers, "content-type"), "text/event-stream");
    assert_eq!(header(&headers, "anastro-account"), account);
    let names: Vec<String> = sse_events(&body).into_iter().map(|e| e.event).collect();
    assert_eq!(
        names,
        [
            "message_start",
            "content_block_delta",
            "message_delta",
            "message_stop"
        ]
    );
    let seen = c.upstream("/v1/messages");
    assert_eq!(header(&seen[0].0, "x-api-key"), ANTHROPIC_KEY);
    assert!(
        seen[0]
            .0
            .iter()
            .all(|(_, v)| !v.to_str().unwrap_or("").contains(&token)),
        "the gateway token never reaches the provider"
    );
    // A gateway token is for the gateway only: nowhere else is it its user.
    let auth = format!("Bearer {token}");
    for (method, path) in [
        (Method::GET, "/v1/orgs"),
        (Method::GET, "/v1/projects"),
        (Method::GET, "/v1/inference/accounts"),
        (Method::POST, "/v1/inference/tokens"),
    ] {
        let (status, _, _) = c
            .call_on(
                0,
                method.clone(),
                path,
                None,
                &[("authorization", auth.as_str()), ("anastro-org", "acme")],
                (method == Method::POST).then(|| json!({ "org": "acme", "ttl_seconds": 60 })),
            )
            .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{method} {path}");
    }

    // The stream's usage is recorded once it ends, in the background: wait
    // for it, so the next request's row comes after it.
    c.usage(1).await;
    let mut plain = request.clone();
    plain["stream"] = json!(false);
    let (status, _, body) = c
        .gateway("/v1/inference/messages", &token, &[], plain.clone())
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        serde_json::from_slice::<Value>(&body).unwrap()["content"][0]["text"],
        "pong"
    );

    let usage = c.usage(2).await;
    assert_eq!(usage[0], ("claude-test".into(), 12, 5, "ok".into(), None));
    assert_eq!(usage[1].1 + usage[1].2, 15);
    let (status, rows) = c
        .call(Method::GET, "/v1/inference/usage", Some(member.key), None)
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(rows[0]["requests"], 2);
    let (status, _) = c
        .call(
            Method::GET,
            "/v1/inference/usage?all=true",
            Some(member.key),
            None,
        )
        .await;
    assert_eq!(
        status,
        StatusCode::FORBIDDEN,
        "everyone's usage is for admins"
    );

    // Provider keys are refused, never forwarded; so are revoked tokens.
    let (status, _, body) = c
        .gateway(
            "/v1/inference/messages",
            ANTHROPIC_KEY,
            &[],
            request.clone(),
        )
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert!(!String::from_utf8_lossy(&body).contains(ANTHROPIC_KEY));
    let id = issued["id"].as_str().unwrap();
    let (status, _) = c
        .call(
            Method::DELETE,
            &format!("/v1/inference/tokens/{id}"),
            Some(member.key),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, _, _) = c
        .gateway("/v1/inference/messages", &token, &[], request.clone())
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    // Leaving the org revokes a personal token made in it: joining again
    // doesn't revive it. Revoking your own tokens refuses the rest.
    let personal = || async {
        let (status, issued) = c
            .call(
                Method::POST,
                "/v1/inference/tokens",
                Some(member.key),
                Some(json!({ "org": "acme", "ttl_seconds": 3600 })),
            )
            .await;
        assert_eq!(status, StatusCode::CREATED, "{issued}");
        issued["token"].as_str().unwrap().to_owned()
    };
    let token = personal().await;
    for sql in [
        "delete from auth.org_members where org_id = $1 and user_id = $2",
        "insert into auth.org_members (org_id, user_id, role) values ($1, $2, 'member')",
    ] {
        sqlx::query(sql)
            .bind(acme)
            .bind(member.id)
            .execute(&pool)
            .await
            .unwrap();
    }
    let (status, _, _) = c
        .gateway("/v1/inference/messages", &token, &[], request.clone())
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "left and rejoined");
    let token = personal().await;
    let (status, _, _) = c
        .gateway("/v1/inference/messages", &token, &[], plain.clone())
        .await;
    assert_eq!(status, StatusCode::OK);
    let (status, _) = c
        .call(
            Method::POST,
            "/v1/auth/revoke-tokens",
            Some(member.key),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, _, _) = c
        .gateway("/v1/inference/messages", &token, &[], plain.clone())
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "revoked by its user");
    // One made right after, in the same second, works: it waits for the next.
    let token = personal().await;
    let (status, _, _) = c
        .gateway("/v1/inference/messages", &token, &[], plain.clone())
        .await;
    assert_eq!(status, StatusCode::OK, "made after the revocation");

    // Removal deletes the credentials.
    let (status, _) = c
        .call(
            Method::DELETE,
            &format!("/v1/inference/accounts/{account}"),
            Some(owner.key),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (n,): (i64,) = sqlx::query_as("select count(*) from inference.credentials")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(n, 0);
}

async fn login_settles(c: &Cluster, key: EndpointId, id: &str) -> Value {
    for _ in 0..50 {
        let (status, login) = c
            .call(
                Method::GET,
                &format!("/v1/inference/logins/{id}"),
                Some(key),
                None,
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{login}");
        if login["status"] != "pending" {
            return login;
        }
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    }
    panic!("the login stayed pending");
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn antigravity_signs_in_through_the_sidecar_and_runs_there(pool: PgPool) {
    let c = Cluster::new(pool.clone(), 2).await;
    let owner = user(&pool, "agy-owner").await;
    let other = user(&pool, "agy-admin").await;
    org(&pool, "agy-org", &[(&owner, "owner"), (&other, "admin")]).await;
    let (status, _) = c
        .call(
            Method::POST,
            "/v1/inference/accounts",
            Some(owner.key),
            Some(json!({"org":"agy-org","kind":"antigravity","api_key":"k"})),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    // A wrong code fails the sign-in with what Antigravity said.
    let (status, started) = c
        .call(
            Method::POST,
            "/v1/inference/accounts",
            Some(owner.key),
            Some(json!({"org":"agy-org","kind":"antigravity","label":"My Antigravity"})),
        )
        .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{started}");
    let login = &started["login"];
    assert_eq!(
        login["verification_uri"],
        "https://accounts.google.com/o/oauth2/auth?client_id=c&state=s"
    );
    assert_eq!(login["user_code"], "");
    let id = login["id"].as_str().unwrap();
    let (status, _) = c
        .call(
            Method::POST,
            &format!("/v1/inference/logins/{id}/code"),
            Some(other.key),
            Some(json!({"code":"good-code"})),
        )
        .await;
    assert_eq!(
        status,
        StatusCode::NOT_FOUND,
        "only who started it enters the code"
    );
    let (status, _, _) = c
        .call_on(
            1,
            Method::POST,
            &format!("/v1/inference/logins/{id}/code"),
            Some(owner.key),
            &[],
            Some(json!({"code":"wrong"})),
        )
        .await;
    assert_eq!(status, StatusCode::ACCEPTED);
    let failed = login_settles(&c, owner.key, id).await;
    assert_eq!(failed["status"], "failed");
    assert_eq!(failed["detail"], "couldn't log in: Malformed auth code.");

    // The code can arrive at any node; the one holding the sign-in takes it.
    let (_, started) = c
        .call(
            Method::POST,
            "/v1/inference/accounts",
            Some(owner.key),
            Some(json!({"org":"agy-org","kind":"antigravity","label":"My Antigravity"})),
        )
        .await;
    let id = started["login"]["id"].as_str().unwrap().to_owned();
    let (status, _, _) = c
        .call_on(
            1,
            Method::POST,
            &format!("/v1/inference/logins/{id}/code"),
            Some(owner.key),
            &[],
            Some(json!({"code":" good-code "})),
        )
        .await;
    assert_eq!(status, StatusCode::ACCEPTED);
    let linked = login_settles(&c, owner.key, &id).await;
    assert_eq!(linked["status"], "linked", "{linked}");
    let account = linked["account"].as_str().unwrap().to_owned();
    let (code,): (Option<String>,) =
        sqlx::query_as("select code from inference.logins where id = $1")
            .bind(id.parse::<Uuid>().unwrap())
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(code, None, "the code is cleared once taken");
    let (status, shown) = c
        .call(
            Method::GET,
            &format!("/v1/inference/accounts/{account}"),
            Some(owner.key),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(shown["kind"], "antigravity");
    assert_eq!(shown["plan"], "Google AI Pro");
    assert_eq!(shown["email"], "g@example.com");
    let (ciphertext,): (Vec<u8>,) =
        sqlx::query_as("select ciphertext from inference.credentials where account_id = $1")
            .bind(account.parse::<Uuid>().unwrap())
            .fetch_one(&pool)
            .await
            .unwrap();
    assert!(
        !ciphertext
            .windows(AGY_REFRESH.len())
            .any(|w| w == AGY_REFRESH.as_bytes())
    );

    let (status, models) = c
        .call(
            Method::GET,
            "/v1/inference/models?org=agy-org",
            Some(owner.key),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{models}");
    let flash = models["data"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["account_kind"] == "antigravity" && m["id"] == "gemini-3.8-flash")
        .expect("listed");
    assert_eq!(flash["capabilities"]["efforts"], json!(["low", "high"]));
    assert_eq!(flash["capabilities"]["default_effort"], "high");

    let (status, headers, response) = c.call_on(0, Method::POST, "/v1/inference/messages", Some(owner.key), &[("anastro-org", "agy-org"), ("anastro-account", &account)],
        Some(json!({"model":"gemini-3.8-flash","stream":true,"max_tokens":32,"messages":[{"role":"user","content":"ping"}]}))).await;
    assert_eq!(status, StatusCode::OK, "{response:?}");
    assert_eq!(header(&headers, "content-type"), "text/event-stream");
    assert!(
        sse_events(&response)
            .iter()
            .any(|e| e.event == "message_stop")
    );
    let calls = c.upstream("/antigravity/messages");
    assert_eq!(calls.len(), 1);
    assert_eq!(header(&calls[0].0, "anastro-antigravity-account"), account);
    assert_eq!(
        header(&calls[0].0, "anastro-antigravity-session"),
        "",
        "a personal call has no thread session"
    );
    let usage = c.usage(1).await;
    assert_eq!((usage[0].1, usage[0].2, usage[0].3.as_str()), (25, 4, "ok"));

    let (status, again) = c
        .call(
            Method::POST,
            &format!("/v1/inference/accounts/{account}/reauth"),
            Some(owner.key),
            Some(json!({})),
        )
        .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{again}");
    assert_eq!(again["login"]["account"], account);
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn claude_subscriptions_use_the_native_sidecar_and_keep_tokens_sealed(pool: PgPool) {
    let c = Cluster::new(pool.clone(), 1).await;
    let owner = user(&pool, "claude-owner").await;
    let member = user(&pool, "claude-member").await;
    org(
        &pool,
        "claude-org",
        &[(&owner, "owner"), (&member, "member")],
    )
    .await;
    let link = json!({"org":"claude-org","kind":"claude-code","claude_token":CLAUDE_TOKEN});
    let (status, _) = c
        .call(
            Method::POST,
            "/v1/inference/accounts",
            Some(member.key),
            Some(link.clone()),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    for extra in [
        json!({"claude_token":"sk-ant-api-key"}),
        json!({"base_url":"https://example.com"}),
        json!({"api_key":"secret"}),
    ] {
        let mut invalid = link.clone();
        invalid
            .as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        let (status, _) = c
            .call(
                Method::POST,
                "/v1/inference/accounts",
                Some(owner.key),
                Some(invalid),
            )
            .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }
    let (status, linked) = c
        .call(
            Method::POST,
            "/v1/inference/accounts",
            Some(owner.key),
            Some(link),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{linked}");
    assert!(!linked.to_string().contains(CLAUDE_TOKEN));
    let id = linked["account"]["id"].as_str().unwrap();
    let (ciphertext,): (Vec<u8>,) =
        sqlx::query_as("select ciphertext from inference.credentials where account_id = $1")
            .bind(id.parse::<Uuid>().unwrap())
            .fetch_one(&pool)
            .await
            .unwrap();
    assert!(
        !ciphertext
            .windows(CLAUDE_TOKEN.len())
            .any(|w| w == CLAUDE_TOKEN.as_bytes())
    );
    let (status, models) = c
        .call(
            Method::GET,
            "/v1/inference/models?org=claude-org",
            Some(owner.key),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{models}");
    let listed = |models: &Value, id: &str| {
        models["data"]
            .as_array()
            .unwrap()
            .iter()
            .find(|m| m["account_kind"] == "claude-code" && m["id"] == id)
            .cloned()
            .unwrap_or_else(|| panic!("{id} not listed: {models}"))
    };
    // Badges come from the account's Claude Code catalog; a dated catalog ID
    // matches the gateway's undated one, and other surfaces don't count.
    assert_eq!(
        listed(&models, "claude-opus-5-5")["badge"],
        json!({ "label": "CVP: Defense Access", "short": "CVP" })
    );
    assert!(listed(&models, "claude-haiku-4-5").get("badge").is_none());
    // The models are the catalog's, in its order, not a pinned list.
    let ids: Vec<&str> = models["data"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|m| m["account_kind"] == "claude-code")
        .filter_map(|m| m["id"].as_str())
        .collect();
    assert_eq!(
        ids,
        ["claude-opus-5-5", "claude-fable-5-2", "claude-haiku-4-5"]
    );
    let (status, again) = c
        .call(
            Method::GET,
            "/v1/inference/models?org=claude-org",
            Some(owner.key),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{again}");
    assert_eq!(listed(&again, "claude-opus-5-5")["badge"]["short"], "CVP");
    let reads: Vec<HeaderMap> = c
        .fake
        .lock()
        .unwrap()
        .requests
        .iter()
        .filter(|(path, ..)| path == "/api/model_selector/cc")
        .map(|(_, h, _)| h.clone())
        .collect();
    assert_eq!(reads.len(), 1, "the catalog is read once, then kept");
    assert_eq!(header(&reads[0], "anthropic-beta"), "oauth-2025-04-20");
    let (status, headers, response) = c.call_on(0, Method::POST, "/v1/inference/messages", Some(owner.key), &[("anastro-org", "claude-org"), ("anastro-account", id)],
        Some(json!({"model":"claude-haiku-4-5","stream":true,"max_tokens":32,"messages":[{"role":"user","content":"ping"}]}))).await;
    assert_eq!(status, StatusCode::OK, "{response:?}");
    assert_eq!(header(&headers, "content-type"), "text/event-stream");
    assert!(
        sse_events(&response)
            .iter()
            .any(|e| e.event == "message_stop")
    );
    let calls = c.upstream("/claude/messages");
    assert_eq!(calls.len(), 1);
    assert_eq!(header(&calls[0].0, "anastro-claude-token"), CLAUDE_TOKEN);
    assert!(
        c.upstream("/v1/messages").is_empty(),
        "subscription tokens never reach the direct API adapter"
    );
    let usage = c.usage(1).await;
    assert_eq!((usage[0].1, usage[0].2, usage[0].3.as_str()), (12, 3, "ok"));
    let (status, tested) = c
        .call(
            Method::POST,
            &format!("/v1/inference/accounts/{id}/test"),
            Some(owner.key),
            Some(json!({})),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(tested["ok"], true, "{tested}");
    let replacement = format!("{CLAUDE_TOKEN}-replacement");
    let (status, reauthed) = c
        .call(
            Method::POST,
            &format!("/v1/inference/accounts/{id}/reauth"),
            Some(owner.key),
            Some(json!({"claude_token":replacement})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reauthed}");
    assert_eq!(reauthed["account"]["id"], id);
    assert_eq!(reauthed["account"]["credential_version"], 2);
    assert!(!reauthed.to_string().contains(&replacement));
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn thread_tokens_limits_cutoffs_and_budgets(pool: PgPool) {
    let c = Cluster::new(pool.clone(), 1).await;
    let owner = user(&pool, "owner").await;
    let acme = org(&pool, "acme", &[(&owner, "owner")]).await;
    let (status, body) = c
        .call(Method::POST, "/v1/inference/accounts", Some(owner.key),
              Some(json!({ "kind": "openai-api-key", "api_key": OPENAI_KEY, "base_url": format!("{}/v1", c.base) })))
        .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let account = body["account"]["id"].as_str().unwrap().to_owned();

    let thread = Uuid::now_v7();
    let token = c.inference[0].mint_thread_token(ThreadGrant {
        org: acme,
        project: Uuid::now_v7(),
        thread,
        acting_as: owner.id,
        accounts: vec![account.parse().unwrap()],
        models: vec![],
        expires_at: time::OffsetDateTime::now_utc() + time::Duration::minutes(5),
    });

    let request = |model: &str| json!({ "model": model, "stream": true, "input": "ping" });
    let (status, headers, body) = c
        .gateway("/v1/inference/responses", &token, &[], request("gpt-test"))
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        header(&headers, "anastro-account"),
        account,
        "the token's account"
    );
    assert_eq!(
        sse_events(&body).last().unwrap().event,
        "response.completed"
    );

    // A stream that stops early is an error, never a short answer.
    let (status, _, body) = c
        .gateway("/v1/inference/responses", &token, &[], request("cutoff"))
        .await;
    assert_eq!(status, StatusCode::OK);
    let last = sse_events(&body).pop().unwrap();
    assert_eq!(last.event, "error");
    assert!(last.data.contains("stream_cut_off"));

    let (status, _, _) = c
        .gateway(
            "/v1/inference/chat/completions",
            &token,
            &[],
            // Past axum's default body limit: long threads are.
            json!({ "model": "gpt-test", "stream": true,
                    "messages": [{ "role": "user", "content": "x".repeat(3 << 20) }] }),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let chat = c.upstream("/v1/chat/completions");
    assert_eq!(chat[0].1["stream_options"]["include_usage"], true);

    // Streams record usage when they finish, so rows can land out of request order.
    let usage = c.usage(3).await;
    assert!(usage.contains(&("gpt-test".into(), 20, 4, "ok".into(), Some(thread))));
    assert!(usage.iter().any(|u| u.0 == "cutoff" && u.3 == "cut_off"));
    assert!(usage.iter().any(|u| (u.1, u.2) == (9, 2)));

    let auth = format!("Bearer {token}");
    let (status, _, models) = c
        .call_on(
            0,
            Method::GET,
            "/v1/inference/models",
            None,
            &[("authorization", auth.as_str())],
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let models: Value = serde_json::from_slice(&models).unwrap();
    assert_eq!(
        models["data"],
        json!([{ "id": "gpt-test", "object": "model", "owned_by": "OpenAI",
                 "account": account, "account_kind": "openai-api-key",
                 "capabilities": { "context_window": null, "efforts": [], "default_effort": null,
                                   "thinking_toggle": false, "fast": false } }]),
        "only the token's account"
    );

    // A limit marks the account limited; the gateway then answers for it.
    let (status, headers, _) = c
        .gateway("/v1/inference/responses", &token, &[], request("limited"))
        .await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(header(&headers, "anastro-inference-error"), "limited");
    assert!(header(&headers, "retry-after").parse::<u64>().unwrap() > 100);
    let before = c.upstream("/v1/responses").len();
    // A limited account is still asked, as the provider's own clients do:
    // the provider answers a limit that still holds.
    let (status, _, body) = c
        .gateway("/v1/inference/responses", &token, &[], request("limited"))
        .await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    assert!(String::from_utf8_lossy(&body).contains("resets at"));
    assert_eq!(
        c.upstream("/v1/responses").len(),
        before + 1,
        "sent upstream"
    );
    let mut acct = Value::Null;
    for _ in 0..50 {
        (_, acct) = c
            .call(
                Method::GET,
                &format!("/v1/inference/accounts/{account}"),
                Some(owner.key),
                None,
            )
            .await;
        if acct["limits"]
            .get("x-ratelimit-remaining-requests")
            .is_some()
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(acct["status"], "limited");
    assert_eq!(acct["limits"]["x-ratelimit-remaining-requests"], "0");

    // A test is asked of the provider too, and its success ends a limit that
    // ended early.
    let (status, tested) = c
        .call(
            Method::POST,
            &format!("/v1/inference/accounts/{account}/test"),
            Some(owner.key),
            Some(json!({ "model": "gpt-test" })),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(tested["ok"], true, "{tested}");
    assert_eq!(tested["account"]["status"], "active");
    assert_eq!(c.upstream("/v1/responses").len(), before + 2);

    // Budgets: once spent, the account pauses rather than failing.
    sqlx::query("update inference.accounts set status = 'active', limited_until = null")
        .execute(&pool)
        .await
        .unwrap();
    let (status, _) = c
        .call(
            Method::PATCH,
            &format!("/v1/inference/accounts/{account}"),
            Some(owner.key),
            Some(json!({ "daily_token_budget": 30 })),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let (status, headers, _) = c
        .gateway("/v1/inference/responses", &token, &[], request("gpt-test"))
        .await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(header(&headers, "anastro-inference-error"), "budget");

    // Revoking the thread's tokens stops them on the next request.
    sqlx::query("update inference.accounts set daily_token_budget = null")
        .execute(&pool)
        .await
        .unwrap();
    let issued = time::OffsetDateTime::now_utc() + time::Duration::seconds(1);
    anastro_db::inference::revoke_before(
        &Db::from(pool.clone()),
        &format!("thread:{thread}"),
        issued,
    )
    .await
    .unwrap();
    let (status, _, _) = c
        .gateway("/v1/inference/responses", &token, &[], request("gpt-test"))
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    // So does the acting-as user leaving the org.
    let token = c.inference[0].mint_thread_token(ThreadGrant {
        org: acme,
        project: Uuid::now_v7(),
        thread: Uuid::now_v7(),
        acting_as: owner.id,
        accounts: vec![],
        models: vec!["gpt-test".into()],
        expires_at: time::OffsetDateTime::now_utc() + time::Duration::minutes(5),
    });
    let (status, _, _) = c
        .gateway(
            "/v1/inference/responses",
            &token,
            &[],
            request("other-model"),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "outside the token's models");
    let member = user(&pool, "member").await;
    sqlx::query("insert into auth.org_members (org_id, user_id, role) values ($1, $2, 'member')")
        .bind(acme)
        .bind(member.id)
        .execute(&pool)
        .await
        .unwrap();
    let theirs = c.inference[0].mint_thread_token(ThreadGrant {
        org: acme,
        project: Uuid::now_v7(),
        thread: Uuid::now_v7(),
        acting_as: member.id,
        accounts: vec![],
        models: vec![],
        expires_at: time::OffsetDateTime::now_utc() + time::Duration::minutes(5),
    });
    let (status, _, _) = c
        .gateway("/v1/inference/responses", &theirs, &[], request("gpt-test"))
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "not in the thread's project");
    sqlx::query("delete from auth.org_members")
        .execute(&pool)
        .await
        .unwrap();
    let (status, headers, _) = c
        .gateway("/v1/inference/responses", &token, &[], request("gpt-test"))
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(header(&headers, "anastro-inference-error"), "not_member");
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn efforts_and_fast_mode_reach_each_provider_its_own_way(pool: PgPool) {
    let c = Cluster::new(pool.clone(), 1).await;
    let owner = user(&pool, "owner").await;
    let acme = org(&pool, "acme", &[(&owner, "owner")]).await;
    let mut accounts = Vec::new();
    for link in [
        json!({ "kind": "openai-api-key", "api_key": OPENAI_KEY, "base_url": format!("{}/v1", c.base) }),
        json!({ "kind": "anthropic-api-key", "api_key": ANTHROPIC_KEY, "base_url": c.base }),
    ] {
        let (status, body) = c
            .call(
                Method::POST,
                "/v1/inference/accounts",
                Some(owner.key),
                Some(link),
            )
            .await;
        assert_eq!(status, StatusCode::CREATED, "{body}");
        accounts.push(body["account"]["id"].as_str().unwrap().parse().unwrap());
    }
    let token = c.inference[0].mint_thread_token(ThreadGrant {
        org: acme,
        project: Uuid::now_v7(),
        thread: Uuid::now_v7(),
        acting_as: owner.id,
        accounts,
        models: vec![],
        expires_at: time::OffsetDateTime::now_utc() + time::Duration::minutes(5),
    });

    // As Pi sends them: Chat Completions with `reasoning_effort` and a service tier.
    let (status, ..) = c
        .gateway(
            "/v1/inference/chat/completions",
            &token,
            &[],
            json!({ "model": "gpt-5.1", "stream": true, "reasoning_effort": "none",
                         "service_tier": "priority", "messages": [] }),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let (status, ..) = c
        .gateway(
            "/v1/inference/chat/completions",
            &token,
            &[],
            json!({ "model": "gpt-5", "stream": true, "reasoning_effort": "max", "messages": [] }),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let chat = c.upstream("/v1/chat/completions");
    assert_eq!(chat[0].1["reasoning_effort"], "none");
    assert_eq!(chat[0].1["service_tier"], "priority");
    assert_eq!(
        chat[1].1["reasoning_effort"], "high",
        "gpt-5 goes up to high"
    );

    let (status, ..) = c
        .gateway(
            "/v1/inference/responses",
            &token,
            &[],
            json!({ "model": "gpt-5.1-codex", "stream": true, "input": "ping",
                         "reasoning_effort": "minimal" }),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let responses = c.upstream("/v1/responses");
    assert_eq!(responses[0].1["reasoning"], json!({ "effort": "low" }));
    assert!(responses[0].1.get("reasoning_effort").is_none());

    let (status, ..) = c
        .gateway(
            "/v1/inference/messages",
            &token,
            &[],
            json!({ "model": "claude-opus-5-5", "max_tokens": 64000, "stream": true,
                         "reasoning_effort": "high", "service_tier": "priority",
                         "messages": [{ "role": "user", "content": "ping" }] }),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let (status, ..) = c
        .gateway(
            "/v1/inference/messages",
            &token,
            &[],
            json!({ "model": "claude-haiku-4-5", "max_tokens": 1024, "stream": true,
                         "reasoning_effort": "low", "temperature": 0.5,
                         "messages": [{ "role": "user", "content": "ping" }] }),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let messages = c.upstream("/v1/messages");
    assert_eq!(messages[0].1["thinking"], json!({ "type": "adaptive" }));
    assert_eq!(messages[0].1["output_config"], json!({ "effort": "high" }));
    assert_eq!(messages[0].1["speed"], "fast");
    assert!(
        messages[0].1.get("service_tier").is_none()
            && messages[0].1.get("reasoning_effort").is_none()
    );
    assert_eq!(
        messages[1].1["thinking"],
        json!({ "type": "enabled", "budget_tokens": 8192 })
    );
    assert_eq!(messages[1].1["max_tokens"], 8192 + 4096);
    assert!(messages[1].1.get("temperature").is_none());
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn codex_device_login_refresh_and_reauth(pool: PgPool) {
    let c = Cluster::new(pool.clone(), 1).await;
    let owner = user(&pool, "owner").await;
    let acme = org(&pool, "acme", &[(&owner, "owner")]).await;
    c.fake.lock().unwrap().pending_polls = 1;

    let (status, body) = c
        .call(
            Method::POST,
            "/v1/inference/accounts",
            Some(owner.key),
            Some(json!({ "kind": "codex-oauth", "label": "Frank's Pro" })),
        )
        .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    assert_eq!(body["login"]["user_code"], "ABCD-1234");
    assert_eq!(
        body["login"]["verification_uri"],
        format!("{}/codex/device", c.base)
    );
    let login = body["login"]["id"].as_str().unwrap().to_owned();
    let mut state = Value::Null;
    for _ in 0..50 {
        (_, state) = c
            .call(
                Method::GET,
                &format!("/v1/inference/logins/{login}"),
                Some(owner.key),
                None,
            )
            .await;
        if state["status"] != "pending" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    assert_eq!(state["status"], "linked", "{state}");
    let account = state["account"].as_str().unwrap().to_owned();
    let (_, acct) = c
        .call(
            Method::GET,
            &format!("/v1/inference/accounts/{account}"),
            Some(owner.key),
            None,
        )
        .await;
    assert_eq!(
        (acct["plan"].as_str(), acct["account_id"].as_str()),
        (Some("pro"), Some("acct_1"))
    );
    assert_eq!(acct["email"], "frank@example.com");

    // The device's own identity works without a token (`inference proxy`).
    let request = json!({ "model": "gpt-5", "temperature": 0.3,
                          "input": [{ "role": "system", "content": "Be brief." }, { "role": "user", "content": "ping" }] });
    let (status, _, body) = c
        .call_on(
            0,
            Method::POST,
            "/v1/inference/responses",
            Some(owner.key),
            &[("anastro-org", "acme")],
            Some(request.clone()),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
    let body: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(body["status"], "completed");
    assert_eq!(
        body["output"][0]["content"][0]["text"], "pong",
        "collected from the stream"
    );
    let sent = c.upstream("/backend-api/codex/responses");
    assert_eq!(sent[0].1["instructions"], "Be brief.");
    assert_eq!(header(&sent[0].0, "originator"), "codex_cli_rs");

    // An API key isn't a device: the gate skips its scopes on this public
    // operation, so it needs a gateway token like anything else.
    let api_key = SecretKey::generate().public();
    let (status, made) = c
        .call(
            Method::POST,
            "/v1/auth/keys",
            Some(owner.key),
            Some(json!({ "endpoint_id": api_key.to_string(), "ttl_seconds": 3600, "scopes": ["read"] })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{made}");
    for (method, path, body) in [
        (
            Method::POST,
            "/v1/inference/responses",
            Some(request.clone()),
        ),
        (Method::GET, "/v1/inference/usage?all=true", None),
    ] {
        let (status, _, _) = c
            .call_on(
                0,
                method,
                path,
                Some(api_key),
                &[("anastro-org", "acme")],
                body,
            )
            .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{path}");
    }

    // An expired access token: the gateway refreshes once and retries.
    c.fake.lock().unwrap().access = "expired".into();
    let (status, _, _) = c
        .call_on(
            0,
            Method::POST,
            "/v1/inference/responses",
            Some(owner.key),
            &[],
            Some(request.clone()),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let (_, acct) = c
        .call(
            Method::GET,
            &format!("/v1/inference/accounts/{account}"),
            Some(owner.key),
            None,
        )
        .await;
    assert_eq!(acct["credential_version"], 2);

    // A refused refresh needs re-authentication, and says so.
    {
        let mut f = c.fake.lock().unwrap();
        f.reject_refresh = true;
        f.access = "gone".into();
    }
    let (status, headers, _) = c
        .call_on(
            0,
            Method::POST,
            "/v1/inference/responses",
            Some(owner.key),
            &[],
            Some(request.clone()),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(header(&headers, "anastro-inference-error"), "needs_reauth");
    let (_, acct) = c
        .call(
            Method::GET,
            &format!("/v1/inference/accounts/{account}"),
            Some(owner.key),
            None,
        )
        .await;
    assert_eq!(acct["status"], "needs_reauth");
    let (n,): (i64,) = sqlx::query_as(
        "select count(*) from core.events where type = 'inference.account.needs_reauth'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(n, 1);

    // Re-authenticating by importing a Codex CLI login keeps the account.
    let access =
        unsigned_jwt(&json!({ "exp": time::OffsetDateTime::now_utc().unix_timestamp() + 3600 }));
    {
        let mut f = c.fake.lock().unwrap();
        f.reject_refresh = false;
        f.access = access.clone();
    }
    let auth = json!({ "tokens": { "access_token": access, "refresh_token": "imported", "id_token": id_token() } });
    let (status, body) = c
        .call(
            Method::POST,
            &format!("/v1/inference/accounts/{account}/reauth"),
            Some(owner.key),
            Some(json!({ "codex_auth": auth })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["account"]["status"], "active");
    assert_eq!(body["account"]["id"], account);
    let (status, result) = c
        .call(
            Method::POST,
            &format!("/v1/inference/accounts/{account}/test"),
            Some(owner.key),
            Some(json!({})),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(result["ok"], true, "{result}");
    let _ = acme;
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn codex_accounts_list_the_backends_models(pool: PgPool) {
    let c = Cluster::new(pool.clone(), 1).await;
    let owner = user(&pool, "owner").await;
    org(&pool, "acme", &[(&owner, "owner")]).await;
    // About to expire, so listing refreshes it first.
    let stale =
        unsigned_jwt(&json!({ "exp": time::OffsetDateTime::now_utc().unix_timestamp() + 30 }));
    {
        let mut f = c.fake.lock().unwrap();
        f.access = stale.clone();
        f.refresh = "refresh-0".into();
    }
    let auth = json!({ "tokens": { "access_token": stale, "refresh_token": "refresh-0", "id_token": id_token() } });
    let (status, body) = c
        .call(
            Method::POST,
            "/v1/inference/accounts",
            Some(owner.key),
            Some(json!({ "kind": "codex-oauth", "codex_auth": auth })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let account = body["account"]["id"].as_str().unwrap().to_owned();
    let (cluster, key) = (&c, owner.key);
    let list = || async move {
        let (status, _, body) = cluster
            .call_on(
                0,
                Method::GET,
                "/v1/inference/models",
                Some(key),
                &[("anastro-org", "acme")],
                None,
            )
            .await;
        assert_eq!(status, StatusCode::OK);
        let v: Value = serde_json::from_slice(&body).unwrap();
        v["data"].as_array().unwrap().clone()
    };
    let ids = |data: &[Value]| -> Vec<String> {
        data.iter()
            .map(|m| m["id"].as_str().unwrap().to_owned())
            .collect()
    };
    let path = format!(
        "/backend-api/codex/models?client_version={}",
        CodexConfig::pinned().client_version
    );

    // The backend failing: the pinned list.
    let data = list().await;
    assert_eq!(ids(&data), CodexConfig::pinned().models);
    assert_eq!(data[0]["account"], account);
    let sent = c.upstream(&path);
    assert_eq!(sent.len(), 1);
    assert_eq!(header(&sent[0].0, "authorization"), "Bearer access-1");
    assert_eq!(header(&sent[0].0, "chatgpt-account-id"), "acct_1");
    assert_eq!(header(&sent[0].0, "originator"), "codex_cli_rs");
    assert_eq!(c.fake.lock().unwrap().refreshes, 1);

    // The picker's models in priority order; a model the table doesn't know
    // takes what the backend says of it.
    c.fake.lock().unwrap().codex_models = Some(json!({ "models": [
        { "slug": "zeta-1", "display_name": "Zeta", "visibility": "list", "priority": 5,
          "supported_reasoning_levels": [{ "effort": "low", "description": "" },
                                         { "effort": "high", "description": "" },
                                         { "effort": "ultra", "description": "" }],
          "default_reasoning_level": "high", "context_window": 123456, "supported_in_api": false },
        { "slug": "codex-auto-review", "display_name": "Review", "visibility": "hide", "priority": 0 },
        { "slug": "gpt-5.5", "display_name": "GPT-5.5", "visibility": "list", "priority": 1,
          "supported_reasoning_levels": [], "context_window": 1 },
    ] }));
    let data = list().await;
    assert_eq!(ids(&data), ["gpt-5.5", "zeta-1"]);
    assert_eq!(
        data[1]["capabilities"],
        json!({ "context_window": 123456, "efforts": ["low", "high"], "default_effort": "high",
                "thinking_toggle": false, "fast": false })
    );
    assert_eq!(data[0]["capabilities"]["context_window"], 272000);

    // Kept for a few minutes: the picker asks often.
    c.fake.lock().unwrap().codex_models = Some(json!({ "models": [] }));
    assert_eq!(ids(&list().await), ["gpt-5.5", "zeta-1"]);
    assert_eq!(c.upstream(&path).len(), 2);

    // Testing the account without a model uses the backend's first.
    let (status, result) = c
        .call(
            Method::POST,
            &format!("/v1/inference/accounts/{account}/test"),
            Some(owner.key),
            Some(json!({})),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(result["model"], "gpt-5.5", "{result}");
    assert_eq!(result["ok"], true, "{result}");
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn two_nodes_refresh_a_rotating_login_once(pool: PgPool) {
    let c = Cluster::new(pool.clone(), 2).await;
    let owner = user(&pool, "owner").await;
    org(&pool, "acme", &[(&owner, "owner")]).await;
    // An imported login whose access token is about to expire, so both nodes
    // want to refresh it at once.
    let stale =
        unsigned_jwt(&json!({ "exp": time::OffsetDateTime::now_utc().unix_timestamp() + 30 }));
    {
        let mut f = c.fake.lock().unwrap();
        f.access = stale.clone();
        f.refresh = "refresh-0".into();
    }
    let auth = json!({ "tokens": { "access_token": stale, "refresh_token": "refresh-0", "id_token": id_token() } });
    let (status, _) = c
        .call(
            Method::POST,
            "/v1/inference/accounts",
            Some(owner.key),
            Some(json!({ "kind": "codex-oauth", "codex_auth": auth })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED);

    let request = json!({ "model": "gpt-5", "stream": true, "input": "ping" });
    let calls = (0..2).map(|node| {
        c.call_on(
            node,
            Method::POST,
            "/v1/inference/responses",
            Some(owner.key),
            &[],
            Some(request.clone()),
        )
    });
    let results = futures::future::join_all(calls).await;
    for (status, _, body) in &results {
        assert_eq!(*status, StatusCode::OK, "{}", String::from_utf8_lossy(body));
    }
    assert_eq!(
        c.fake.lock().unwrap().refreshes,
        1,
        "one refresh across both nodes"
    );
    let tokens: Vec<String> = c
        .upstream("/backend-api/codex/responses")
        .iter()
        .map(|(h, _)| header(h, "authorization").to_owned())
        .collect();
    assert_eq!(tokens, ["Bearer access-1", "Bearer access-1"]);
}

/// The agents sidecar calls the gateway with its thread token (§14.9,
/// §17.4): the thread's org's accounts, usage on the thread, for as long as
/// the token holds.
#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn the_sidecars_thread_tokens_reach_the_gateway(pool: PgPool) {
    let c = Cluster::new(pool.clone(), 1).await;
    let owner = user(&pool, "owner").await;
    let acme = org(&pool, "acme", &[(&owner, "owner")]).await;
    let (status, body) = c
        .call(Method::POST, "/v1/inference/accounts", Some(owner.key),
              Some(json!({ "kind": "openai-api-key", "api_key": OPENAI_KEY, "base_url": format!("{}/v1", c.base) })))
        .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let project = Uuid::now_v7();
    sqlx::query("insert into auth.projects (id, org_id, name) values ($1, $2, 'api')")
        .bind(project)
        .bind(acme)
        .execute(&pool)
        .await
        .unwrap();
    let db = Db::from(pool.clone());
    let thread = anastro_db::threads::create(
        &db,
        anastro_db::threads::NewThread {
            project_id: project,
            title: "t",
            user: owner.id,
            access: "full",
            model: None,
            forked_from: None,
            side_of: None,
        },
    )
    .await
    .unwrap()
    .id;
    let (token, _) = anastro_db::threads::mint_token(&db, thread)
        .await
        .unwrap()
        .unwrap();

    let chat = json!({ "model": "gpt-test", "stream": true,
                       "messages": [{ "role": "user", "content": "ping" }] });
    let (status, _, body) = c
        .gateway("/v1/inference/chat/completions", &token, &[], chat.clone())
        .await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
    let usage = c.usage(1).await;
    assert_eq!(
        usage[0],
        ("gpt-test".into(), 9, 2, "ok".into(), Some(thread))
    );
    let (principal, project_id): (String, Option<Uuid>) =
        sqlx::query_as("select principal, project_id from inference.usage")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(
        (principal, project_id),
        (format!("thread:{thread}"), Some(project))
    );
    // The thread's page sums it.
    let (status, detail) = c
        .call(
            Method::GET,
            &format!("/v1/threads/{thread}"),
            Some(owner.key),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{detail}");
    assert_eq!(
        detail["usage"],
        json!({ "requests": 1, "input_tokens": 9, "output_tokens": 2, "cached_tokens": 0 })
    );

    // Revoked for the thread: refused, as a gateway token would be.
    sqlx::query("insert into inference.revocations (subject, revoked_before) values ($1, now())")
        .bind(format!("thread:{thread}"))
        .execute(&pool)
        .await
        .unwrap();
    let (status, _, _) = c
        .gateway("/v1/inference/chat/completions", &token, &[], chat.clone())
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    // Archived: its tokens stop working.
    sqlx::query("delete from inference.revocations")
        .execute(&pool)
        .await
        .unwrap();
    anastro_db::threads::archive(&db, thread, owner.id)
        .await
        .unwrap();
    let (status, _, _) = c
        .gateway("/v1/inference/chat/completions", &token, &[], chat)
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

type Calls = Arc<Mutex<Vec<(String, Value)>>>;

/// A sidecar that records what apid configures its threads with.
async fn recording_sidecar() -> (String, Calls) {
    let calls = Calls::default();
    let router = Router::new()
        .route(
            "/threads",
            post(|State(c): State<Calls>, Json(b): Json<Value>| async move {
                c.lock().unwrap().push(("create".into(), b.clone()));
                Json(json!({ "thread_id": b["thread_id"], "session_id": "00000000-0000-7000-8000-00000000000a",
                             "conversation_id": 1, "status": "idle", "interaction_mode": "build",
                             "pending_approvals": [], "pending_questions": [], "branches": [], "queued": [] }))
            }),
        )
        .route(
            "/threads/{id}/submit",
            post(|State(c): State<Calls>, Json(b): Json<Value>| async move {
                c.lock().unwrap().push(("submit".into(), b));
                Json(json!({ "submission_id": 1 }))
            }),
        )
        .route(
            "/threads/{id}/retry",
            post(|State(c): State<Calls>, Json(b): Json<Value>| async move {
                c.lock().unwrap().push(("retry".into(), b));
                Json(json!({ "submission_id": 2 }))
            }),
        )
        .with_state(calls.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    (url, calls)
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn threads_call_each_model_on_the_dialect_its_account_takes(pool: PgPool) {
    let c = Cluster::new(pool.clone(), 1).await;
    let (url, calls) = recording_sidecar().await;
    let node = app(
        AppState {
            db: Some(pool.clone().into()),
            inference: Some(c.inference[0].clone()),
            agents: Some(anastro_api::cluster::threads::Agents {
                client: anastro_agents_client::Client::new(url, "0123456789abcdef0123456789abcdef"),
                default_access: anastro_api_types::threads::ThreadAccess::Full,
            }),
            ..Default::default()
        },
        ServeOptions { ui_dir: None },
    );
    let call = |path: String, key: EndpointId, body: Value| {
        let node = node.clone();
        async move {
            let mut req = Request::builder()
                .method(Method::POST)
                .uri(path)
                .header("content-type", "application/json")
                .body(Body::from(body.to_string()))
                .unwrap();
            req.extensions_mut().insert(Peer(key));
            let res = node.oneshot(req).await.unwrap();
            let status = res.status();
            let bytes = res.into_body().collect().await.unwrap().to_bytes();
            (
                status,
                serde_json::from_slice::<Value>(&bytes).unwrap_or_default(),
            )
        }
    };
    let sent = |op: &str| -> Vec<Value> {
        calls
            .lock()
            .unwrap()
            .iter()
            .filter(|(o, _)| o == op)
            .map(|(_, b)| b.clone())
            .collect()
    };
    let owner = user(&pool, "owner").await;
    let acme = org(&pool, "acme", &[(&owner, "owner")]).await;
    let project = Uuid::now_v7();
    sqlx::query("insert into auth.projects (id, org_id, name) values ($1, $2, 'api')")
        .bind(project)
        .bind(acme)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query(
        "insert into auth.project_members (project_id, user_id, role) values ($1, $2, 'editor')",
    )
    .bind(project)
    .bind(owner.id)
    .execute(&pool)
    .await
    .unwrap();
    let db = Db::from(pool.clone());
    let detail = |bytes: &Bytes| serde_json::from_slice::<Value>(bytes).unwrap()["detail"].clone();

    // No account yet: nothing to say, and the gateway says there's none.
    let (status, body) = call(
        "/v1/threads".into(),
        owner.key,
        json!({ "project": project, "title": "early" }),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let early = body["thread"]["id"].as_str().unwrap().to_owned();
    let (status, body) = call(
        "/v1/threads".into(),
        owner.key,
        json!({ "project": project, "title": "failed early" }),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let failed = body["thread"]["id"].as_str().unwrap().to_owned();
    let created = &sent("create")[0];
    assert!(
        ["model", "dialect", "account"]
            .iter()
            .all(|k| created.get(k).is_none()),
        "{created}"
    );
    let (token, _) = anastro_db::threads::mint_token(&db, early.parse().unwrap())
        .await
        .unwrap()
        .unwrap();
    let chat = json!({ "model": "gpt-5.5", "stream": true,
                       "messages": [{ "role": "user", "content": "ping" }] });
    let (status, _, problem) = c
        .gateway("/v1/inference/chat/completions", &token, &[], chat.clone())
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(detail(&problem), "the org has no inference accounts linked");

    // A Codex account, the only one: threads without a model take its first.
    {
        let mut f = c.fake.lock().unwrap();
        f.access = "access-1".into();
        f.codex_models = Some(json!({ "models": [
            { "slug": "gpt-5.5", "display_name": "GPT-5.5", "visibility": "list", "priority": 1 },
        ] }));
    }
    let auth = json!({ "tokens": { "access_token": "access-1", "refresh_token": "refresh-0", "id_token": id_token() } });
    let (status, body) = c
        .call(
            Method::POST,
            "/v1/inference/accounts",
            Some(owner.key),
            Some(json!({ "kind": "codex-oauth", "codex_auth": auth })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let codex = body["account"]["id"].as_str().unwrap().to_owned();
    // There are accounts now, but none takes Chat Completions.
    let (status, _, problem) = c
        .gateway("/v1/inference/chat/completions", &token, &[], chat)
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(
        detail(&problem),
        "none of the org's inference accounts takes chat/completions requests"
    );

    let (status, body) = call(
        "/v1/threads".into(),
        owner.key,
        json!({ "project": project, "title": "t", "message": "hi" }),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert_eq!(body["thread"]["model"], "gpt-5.5");
    let thread = body["thread"]["id"].as_str().unwrap().to_owned();
    let created = &sent("create")[2];
    assert_eq!(
        [
            &created["model"],
            &created["dialect"],
            &created["account"],
            &created["context_window"]
        ],
        [
            &json!("gpt-5.5"),
            &json!("responses"),
            &json!(codex),
            &json!(272000)
        ]
    );
    // The thread from before there was an account takes the default with its next message.
    let (status, _) = call(
        format!("/v1/threads/{early}/messages"),
        owner.key,
        json!({ "message": "now?" }),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let s = &sent("submit")[0];
    assert_eq!(
        [&s["model"], &s["dialect"], &s["account"]],
        [&json!("gpt-5.5"), &json!("responses"), &json!(codex)]
    );
    // So does Retry, for one whose run failed before there was.
    let (status, body) = call(format!("/v1/threads/{failed}/retry"), owner.key, json!({})).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let r = &sent("retry")[0];
    assert_eq!(
        [
            &r["model"],
            &r["dialect"],
            &r["account"],
            &r["context_window"]
        ],
        [
            &json!("gpt-5.5"),
            &json!("responses"),
            &json!(codex),
            &json!(272000)
        ]
    );
    let t = anastro_db::threads::get(&db, failed.parse().unwrap())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(t.model.as_deref(), Some("gpt-5.5"));

    // With a Claude key too, the model picks its account.
    let (status, body) = c
        .call(
            Method::POST,
            "/v1/inference/accounts",
            Some(owner.key),
            Some(json!({ "kind": "anthropic-api-key", "api_key": ANTHROPIC_KEY, "base_url": c.base })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let claude = body["account"]["id"].as_str().unwrap().to_owned();
    for (message, model) in [("same model", None), ("on claude", Some("gpt-test"))] {
        let (status, _) = call(
            format!("/v1/threads/{thread}/messages"),
            owner.key,
            json!({ "message": message, "model": model }),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
    }
    let submits = sent("submit");
    assert!(submits[1].get("model").is_none(), "{}", submits[1]);
    assert_eq!(
        [&submits[1]["dialect"], &submits[1]["account"]],
        [&json!("responses"), &json!(codex)]
    );
    assert_eq!(
        [
            &submits[2]["model"],
            &submits[2]["dialect"],
            &submits[2]["account"]
        ],
        [&json!("gpt-test"), &json!("messages"), &json!(claude)]
    );
    // Retry keeps the thread's model and calls it on its account's dialect.
    let (status, body) = call(format!("/v1/threads/{thread}/retry"), owner.key, json!({})).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let r = &sent("retry")[1];
    assert!(r.get("model").is_none(), "{r}");
    assert_eq!(
        [&r["dialect"], &r["account"]],
        [&json!("messages"), &json!(claude)]
    );

    // The Messages endpoint takes a thread's token as `x-api-key`, as Anthropic SDKs send it.
    let (token, _) = anastro_db::threads::mint_token(&db, thread.parse().unwrap())
        .await
        .unwrap()
        .unwrap();
    let (status, _, body) = c
        .call_on(
            0,
            Method::POST,
            "/v1/inference/anthropic/v1/messages",
            None,
            &[
                ("x-api-key", token.as_str()),
                ("anastro-account", claude.as_str()),
            ],
            Some(
                json!({ "model": "gpt-test", "max_tokens": 16, "stream": true,
                         "messages": [{ "role": "user", "content": "ping" }] }),
            ),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
    let upstream = c.upstream("/v1/messages");
    assert_eq!(
        header(&upstream.last().unwrap().0, "x-api-key"),
        ANTHROPIC_KEY
    );
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn a_thread_is_named_from_its_first_messages(pool: PgPool) {
    let c = Cluster::new(pool.clone(), 1).await;
    let (url, _) = recording_sidecar().await;
    let node = app(
        AppState {
            db: Some(pool.clone().into()),
            inference: Some(c.inference[0].clone()),
            agents: Some(anastro_api::cluster::threads::Agents {
                client: anastro_agents_client::Client::new(url, "0123456789abcdef0123456789abcdef"),
                default_access: anastro_api_types::threads::ThreadAccess::Full,
            }),
            ..Default::default()
        },
        ServeOptions { ui_dir: None },
    );
    let call = |path: String, key: EndpointId, body: Option<Value>| {
        let node = node.clone();
        async move {
            let mut req = Request::builder()
                .method(Method::POST)
                .uri(path)
                .header("content-type", "application/json")
                .body(body.map_or(Body::empty(), |b| Body::from(b.to_string())))
                .unwrap();
            req.extensions_mut().insert(Peer(key));
            let res = node.oneshot(req).await.unwrap();
            let status = res.status();
            let bytes = res.into_body().collect().await.unwrap().to_bytes();
            (
                status,
                serde_json::from_slice::<Value>(&bytes).unwrap_or_default(),
            )
        }
    };
    let owner = user(&pool, "owner").await;
    let acme = org(&pool, "acme", &[(&owner, "owner")]).await;
    let project = Uuid::now_v7();
    sqlx::query("insert into auth.projects (id, org_id, name) values ($1, $2, 'api')")
        .bind(project)
        .bind(acme)
        .execute(&pool)
        .await
        .unwrap();
    let (status, body) = call(
        "/v1/threads".into(),
        owner.key,
        Some(json!({ "project": project, "title": "fix the thing" })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let thread: Uuid = body["thread"]["id"].as_str().unwrap().parse().unwrap();
    let regenerate = format!("/v1/threads/{thread}/regenerate-title");

    // Nothing said yet: nothing to name it from.
    let session = Uuid::now_v7();
    sqlx::query("insert into pi.sessions (id) values ($1)")
        .bind(session)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query(
        "insert into pi.threads (thread_id, session_id, conversation_id, project_id, access) \
         values ($1, $2, 1, $3, 'supervised')",
    )
    .bind(thread)
    .bind(session)
    .bind(project)
    .execute(&pool)
    .await
    .unwrap();
    let (status, body) = call(regenerate.clone(), owner.key, None).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");

    for (id, kind, role, text) in [
        (1i64, "pi.user", "user", "The login page loops after OAuth"),
        (
            2,
            "pi.assistant",
            "assistant",
            "It redirects back to itself.",
        ),
    ] {
        let record = json!({ "id": id, "kind": kind,
                             "model": [{ "role": role, "content": [{ "type": "text", "text": text }] }] });
        sqlx::query(
            "insert into pi.entries (session_id, id, conversation_id, commit_seq, record) \
             values ($1, $2, 1, $2, $3)",
        )
        .bind(session)
        .bind(id)
        .bind(record.to_string())
        .execute(&pool)
        .await
        .unwrap();
    }
    // No account to ask.
    let (status, body) = call(regenerate.clone(), owner.key, None).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");

    let (status, body) = c
        .call(
            Method::POST,
            "/v1/inference/accounts",
            Some(owner.key),
            Some(json!({ "kind": "anthropic-api-key", "api_key": ANTHROPIC_KEY, "base_url": c.base })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let (status, body) = call(regenerate, owner.key, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["thread"]["title"], "pong");
    let asked = c.upstream("/v1/messages");
    let sent = &asked.last().unwrap().1;
    assert_eq!(sent["model"], "gpt-test");
    assert!(sent.get("stream").is_none(), "{sent}");
    let prompt = sent["messages"][0]["content"].as_str().unwrap();
    assert!(
        prompt.contains("User: The login page loops after OAuth")
            && prompt.contains("Assistant: It redirects back to itself."),
        "{prompt}"
    );
    let used = c.usage(1).await;
    assert_eq!(
        (used[0].0.as_str(), used[0].3.as_str(), used[0].4),
        ("gpt-test", "ok", Some(thread))
    );
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn the_gateway_records_thread_pauses_for_http_and_stream_limits(pool: PgPool) {
    let c = Cluster::new(pool.clone(), 1).await;
    let owner = user(&pool, "owner").await;
    let org = org(&pool, "acme", &[(&owner, "owner")]).await;
    let (_, body) = c.call(Method::POST, "/v1/inference/accounts", Some(owner.key),
        Some(json!({"kind": "openai-api-key", "api_key": OPENAI_KEY, "base_url": format!("{}/v1", c.base)}))).await;
    let account: Uuid = body["account"]["id"].as_str().unwrap().parse().unwrap();
    let project = Uuid::now_v7();
    sqlx::query("insert into auth.projects (id, org_id, name) values ($1, $2, 'api')")
        .bind(project)
        .bind(org)
        .execute(&pool)
        .await
        .unwrap();
    let db = Db::from(pool.clone());
    let thread = anastro_db::threads::create(
        &db,
        anastro_db::threads::NewThread {
            project_id: project,
            title: "t",
            user: owner.id,
            access: "full",
            model: Some("limited"),
            forked_from: None,
            side_of: None,
        },
    )
    .await
    .unwrap()
    .id;
    let session = Uuid::now_v7();
    sqlx::query("insert into pi.sessions (id) values ($1)")
        .bind(session)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("insert into pi.threads (thread_id, session_id, conversation_id, project_id, access, model, status) values ($1, $2, 1, $3, 'full', 'limited', 'running')")
        .bind(thread).bind(session).bind(project).execute(&pool).await.unwrap();
    let (token, _) = anastro_db::threads::mint_token(&db, thread)
        .await
        .unwrap()
        .unwrap();
    let (status, _, _) = c
        .gateway(
            "/v1/inference/responses",
            &token,
            &[],
            json!({"model": "limited", "stream": true, "input": "hi"}),
        )
        .await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    let (stored_account, reset, armed): (Uuid, time::OffsetDateTime, bool) = sqlx::query_as(
        "select account, reset_at, auto_resume from threads.limit_recovery where thread_id = $1",
    )
    .bind(thread)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(stored_account, account);
    assert!(reset > time::OffsetDateTime::now_utc() + time::Duration::seconds(100));
    assert!(!armed);
    // Its limit ends early (a reset redeemed elsewhere): the account is still
    // asked, and the first completed response ends the limit and makes the
    // thread's pause due now.
    c.fake.lock().unwrap().limit_lifted = true;
    let (status, _, _) = c
        .gateway(
            "/v1/inference/responses",
            &token,
            &[],
            json!({"model": "limited", "stream": true, "input": "hi"}),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let mut ended = false;
    for _ in 0..100 {
        let (status, due): (String, bool) = sqlx::query_as(
            "select a.status, r.reset_at <= now() from inference.accounts a \
             join threads.limit_recovery r on r.account = a.id where r.thread_id = $1",
        )
        .bind(thread)
        .fetch_one(&pool)
        .await
        .unwrap();
        if status == "active" && due {
            ended = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(
        ended,
        "an early end of the limit resumes the thread's pause"
    );
    c.fake.lock().unwrap().limit_lifted = false;
    // Reset and trigger the same failure inside an otherwise successful SSE response.
    sqlx::query("update inference.accounts set status = 'active', limited_until = null")
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("update pi.threads set model = 'stream-limited' where thread_id = $1")
        .bind(thread)
        .execute(&pool)
        .await
        .unwrap();
    anastro_db::limit_recovery::cancel(&db, thread)
        .await
        .unwrap();
    let (status, _, _) = c
        .gateway(
            "/v1/inference/responses",
            &token,
            &[],
            json!({"model": "stream-limited", "stream": true, "input": "hi"}),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let mut found = false;
    for _ in 0..50 {
        let model: Option<String> =
            sqlx::query_scalar("select model from threads.limit_recovery where thread_id = $1")
                .bind(thread)
                .fetch_optional(&pool)
                .await
                .unwrap();
        if model.as_deref() == Some("stream-limited") {
            found = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(
        found,
        "a mid-stream limit must create a persistent thread pause"
    );
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn rotating_the_inference_kek(pool: PgPool) {
    let (old, new) = (Kek::generate(), Kek::generate());
    // Node 0 still on the old KEK, node 1 rotating, node 2 on the new alone.
    let c = Cluster::with_keks(
        pool.clone(),
        vec![
            old.clone(),
            new.clone().with_previous(old.clone()),
            new.clone(),
        ],
    )
    .await;
    // The first user, so the cluster's admin.
    let admin = SecretKey::generate().public();
    anastro_db::auth::bootstrap_admin(&pool.clone().into(), "admin", &admin.to_string())
        .await
        .unwrap();
    let owner = user(&pool, "owner").await;
    org(&pool, "acme", &[(&owner, "owner")]).await;
    let call = |node: usize, method: Method, path: String, who: EndpointId, body: Option<Value>| {
        let c = &c;
        async move {
            let (status, _, bytes) = c.call_on(node, method, &path, Some(who), &[], body).await;
            (
                status,
                serde_json::from_slice::<Value>(&bytes).unwrap_or_default(),
            )
        }
    };
    let (status, body) = call(
        0,
        Method::POST,
        "/v1/inference/accounts".into(),
        owner.key,
        Some(
            json!({ "org": "acme", "kind": "anthropic-api-key", "label": "Team Claude",
                     "api_key": ANTHROPIC_KEY, "base_url": c.base }),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let test = format!(
        "/v1/inference/accounts/{}/test",
        body["account"]["id"].as_str().unwrap()
    );
    let works = |node: usize| {
        let test = test.clone();
        let call = &call;
        async move {
            let (status, r) = call(node, Method::POST, test, owner.key, Some(json!({}))).await;
            status == StatusCode::OK && r["ok"] == true
        }
    };
    let sealed = || async {
        sqlx::query_as::<_, (Vec<u8>, Vec<u8>, i64)>(
            "select wrapped_dek, ciphertext, version from inference.credentials",
        )
        .fetch_one(&pool)
        .await
        .unwrap()
    };
    let before = sealed().await;
    assert!(works(0).await && works(1).await);
    assert!(!works(2).await, "not yet under the new KEK");

    let rekey = |node: usize| {
        call(
            node,
            Method::POST,
            "/v1/cluster/inference/rekey".into(),
            admin,
            None,
        )
    };
    let (status, _) = call(
        1,
        Method::POST,
        "/v1/cluster/inference/rekey".into(),
        owner.key,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "cluster admins only");
    let (status, st) = rekey(0).await;
    assert_eq!(status, StatusCode::OK, "{st}");
    assert_eq!(st["kek"], old.id());
    assert!(st["previous"].is_null());
    assert_eq!(
        (st["rewrapped"].as_u64(), st["remaining"].as_u64()),
        (Some(0), Some(0))
    );
    let (_, st) = rekey(1).await;
    assert_eq!(st["kek"], new.id());
    assert_eq!(st["previous"], old.id());
    assert_eq!(
        (st["rewrapped"].as_u64(), st["remaining"].as_u64()),
        (Some(1), Some(0))
    );
    let after = sealed().await;
    assert_ne!(after.0, before.0);
    assert_eq!(
        (&after.1, after.2),
        (&before.1, before.2),
        "only the data key is wrapped again"
    );
    assert!(works(1).await && works(2).await);
    let (_, st) = rekey(1).await;
    assert_eq!(
        (st["rewrapped"].as_u64(), st["remaining"].as_u64()),
        (Some(0), Some(0))
    );
}

/// Wait for an account's usage to show what a background write recorded.
async fn account(c: &Cluster, who: EndpointId, id: &str) -> Value {
    c.call(
        Method::GET,
        &format!("/v1/inference/accounts/{id}"),
        Some(who),
        None,
    )
    .await
    .1
}

fn window<'a>(account: &'a Value, id: &str) -> &'a Value {
    account["usage"]["windows"]
        .as_array()
        .and_then(|w| w.iter().find(|w| w["id"] == id))
        .unwrap_or_else(|| panic!("no {id} window: {account}"))
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn codex_usage_is_probed_and_resets_are_redeemed_once(pool: PgPool) {
    let c = Cluster::new(pool.clone(), 1).await;
    let owner = user(&pool, "owner").await;
    let member = user(&pool, "member").await;
    org(&pool, "acme", &[(&owner, "owner"), (&member, "member")]).await;
    let expires = (time::OffsetDateTime::now_utc() + time::Duration::days(5))
        .format(&time::format_description::well_known::Rfc3339)
        .unwrap();
    {
        let mut f = c.fake.lock().unwrap();
        f.access = "codex-access".into();
        f.codex_used = 100.0;
        f.codex_credits = vec![
            json!({ "id": "credit_1", "status": "available", "reset_type": "codex_rate_limits", "expires_at": expires }),
        ];
        f.codex_consume_fail = 1;
    }
    let auth = json!({ "tokens": { "access_token": "codex-access", "refresh_token": "r", "id_token": id_token() } });
    let (status, body) = c
        .call(
            Method::POST,
            "/v1/inference/accounts",
            Some(owner.key),
            Some(json!({ "kind": "codex-oauth", "codex_auth": auth })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let id = body["account"]["id"].as_str().unwrap().to_owned();
    // Members may read usage now; only managers spend a credit.
    let (status, probed) = c
        .call(
            Method::POST,
            &format!("/v1/inference/accounts/{id}/usage"),
            Some(member.key),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{probed}");
    assert_eq!(probed["usage"]["probe"], "ok");
    assert_eq!(window(&probed, "primary")["used_percent"], 100.0);
    assert_eq!(window(&probed, "primary")["label"], "Session");
    assert_eq!(window(&probed, "secondary")["kind"], "weekly");
    assert_eq!(probed["usage"]["reset_credits"]["available"], 1);
    assert_eq!(probed["usage"]["reset_credits"]["next"], "credit_1");
    let (status, _) = c
        .call(
            Method::POST,
            &format!("/v1/inference/accounts/{id}/reset"),
            Some(member.key),
            Some(json!({})),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    // The account is limited and a thread-less pause would wait days.
    sqlx::query("update inference.accounts set status = 'limited', limited_until = now() + interval '3 days'")
        .execute(&pool)
        .await
        .unwrap();
    // No answer the first time: the retry is the same redemption.
    let reset = format!("/v1/inference/accounts/{id}/reset");
    let (status, _) = c
        .call(Method::POST, &reset, Some(owner.key), Some(json!({})))
        .await;
    assert_eq!(status, StatusCode::BAD_GATEWAY);
    let (status, done) = c
        .call(Method::POST, &reset, Some(owner.key), Some(json!({})))
        .await;
    assert_eq!(status, StatusCode::OK, "{done}");
    assert_eq!(done["outcome"], "reset");
    assert_eq!(done["account"]["status"], "active");
    assert_eq!(window(&done["account"], "primary")["used_percent"], 0.0);
    let consumed = c.upstream("/backend-api/wham/rate-limit-reset-credits/consume");
    assert_eq!(consumed.len(), 2);
    assert_eq!(consumed[0].1["credit_id"], "credit_1");
    assert_eq!(
        consumed[0].1["redeem_request_id"], consumed[1].1["redeem_request_id"],
        "a retry after no answer reuses the request"
    );
    // The credit is spent.
    let (status, again) = c
        .call(Method::POST, &reset, Some(owner.key), Some(json!({})))
        .await;
    assert_eq!(status, StatusCode::OK, "{again}");
    assert_eq!(again["outcome"], "no_credit");
    assert_eq!(
        c.upstream("/backend-api/wham/rate-limit-reset-credits/consume")
            .len(),
        2
    );
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn a_probe_that_finds_the_limit_gone_ends_it(pool: PgPool) {
    let c = Cluster::new(pool.clone(), 1).await;
    let owner = user(&pool, "owner").await;
    org(&pool, "acme", &[(&owner, "owner")]).await;
    {
        let mut f = c.fake.lock().unwrap();
        f.access = "codex-access".into();
        f.codex_used = 100.0;
    }
    let auth = json!({ "tokens": { "access_token": "codex-access", "refresh_token": "r", "id_token": id_token() } });
    let (_, body) = c
        .call(
            Method::POST,
            "/v1/inference/accounts",
            Some(owner.key),
            Some(json!({ "kind": "codex-oauth", "codex_auth": auth })),
        )
        .await;
    let id = body["account"]["id"].as_str().unwrap().to_owned();
    // The sweep claims an account due a probe once, then waits its interval:
    // 10 minutes, or 2 while it's limited.
    let db = Db::from(pool.clone());
    let claim = || {
        anastro_db::inference::claim_probes(
            &db,
            &["codex-oauth", "claude-code"],
            time::Duration::minutes(10),
            time::Duration::minutes(2),
            8,
        )
    };
    assert_eq!(claim().await.unwrap().len(), 1);
    assert!(claim().await.unwrap().is_empty(), "claimed once");
    sqlx::query("update inference.accounts set status = 'limited', limited_until = now() + interval '3 days', \
                 usage_probed_at = now() - interval '3 minutes'")
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(
        claim().await.unwrap().len(),
        1,
        "limited: due again after 2 minutes"
    );
    let usage = format!("/v1/inference/accounts/{id}/usage");
    let (_, still) = c.call(Method::POST, &usage, Some(owner.key), None).await;
    assert_eq!(still["status"], "limited", "used up: still limited");
    // Reset in ChatGPT, say.
    c.fake.lock().unwrap().codex_used = 3.0;
    let (_, ended) = c.call(Method::POST, &usage, Some(owner.key), None).await;
    assert_eq!(ended["status"], "active", "{ended}");
    assert_eq!(window(&ended, "primary")["used_percent"], 3.0);
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn claude_logins_sign_in_read_usage_and_redeem_resets(pool: PgPool) {
    let c = Cluster::new(pool.clone(), 2).await;
    let owner = user(&pool, "owner").await;
    org(&pool, "acme", &[(&owner, "owner")]).await;
    c.fake.lock().unwrap().claude_used = 100.0;
    c.fake.lock().unwrap().claude_resets_left = 1;
    let start = || async {
        let (status, body) = c
            .call(
                Method::POST,
                "/v1/inference/accounts",
                Some(owner.key),
                Some(json!({ "kind": "claude-code", "label": "Claude Max" })),
            )
            .await;
        assert_eq!(status, StatusCode::ACCEPTED, "{body}");
        let login = body["login"].clone();
        assert_eq!(login["user_code"], "");
        let url = login["verification_uri"].as_str().unwrap().to_owned();
        assert!(
            url.starts_with(&ClaudeConfig::pinned().authorize_url),
            "{url}"
        );
        assert!(url.contains("code_challenge_method=S256") && url.contains("scope=user%3Aprofile"));
        let state = url
            .split("state=")
            .nth(1)
            .unwrap()
            .split('&')
            .next()
            .unwrap()
            .to_owned();
        (login["id"].as_str().unwrap().to_owned(), state)
    };
    let c = &c;
    let wait = |id: String| async move {
        for _ in 0..100 {
            let (_, l) = c
                .call(
                    Method::GET,
                    &format!("/v1/inference/logins/{id}"),
                    Some(owner.key),
                    None,
                )
                .await;
            if l["status"] != "pending" {
                return l;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("the sign-in never finished");
    };
    // A code from another sign-in is refused.
    let (login, _) = start().await;
    let (status, _, _) = c
        .call_on(
            1,
            Method::POST,
            &format!("/v1/inference/logins/{login}/code"),
            Some(owner.key),
            &[],
            Some(json!({ "code": "claude_code_1#not-this-state" })),
        )
        .await;
    assert_eq!(status, StatusCode::ACCEPTED);
    let failed = wait(login).await;
    assert_eq!(failed["status"], "failed", "{failed}");
    // The page's code#state, pasted on another node, links the account there.
    let (login, state) = start().await;
    let (status, _, _) = c
        .call_on(
            1,
            Method::POST,
            &format!("/v1/inference/logins/{login}/code"),
            Some(owner.key),
            &[],
            Some(json!({ "code": format!(" claude_code_1#{state} ") })),
        )
        .await;
    assert_eq!(status, StatusCode::ACCEPTED);
    let linked = wait(login).await;
    assert_eq!(linked["status"], "linked", "{linked}");
    let id = linked["account"].as_str().unwrap().to_owned();
    let a = account(c, owner.key, &id).await;
    assert_eq!(
        (a["email"].as_str(), a["plan"].as_str()),
        (Some("c@example.com"), Some("max"))
    );
    assert_eq!(a["kind"], "claude-code");

    // Requests run on the login's access token.
    let (status, _, _) = c.call_on(0, Method::POST, "/v1/inference/messages", Some(owner.key),
        &[("anastro-account", &id)],
        Some(json!({"model":"claude-haiku-4-5","stream":true,"max_tokens":8,"messages":[{"role":"user","content":"ping"}]}))).await;
    assert_eq!(status, StatusCode::OK);
    let sent = c.upstream("/claude/messages");
    assert_eq!(
        header(&sent.last().unwrap().0, "anastro-claude-token"),
        CLAUDE_ACCESS
    );

    let (status, probed) = c
        .call(
            Method::POST,
            &format!("/v1/inference/accounts/{id}/usage"),
            Some(owner.key),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{probed}");
    assert_eq!(probed["usage"]["probe"], "ok");
    assert_eq!(window(&probed, "five_hour")["used_percent"], 100.0);
    assert_eq!(window(&probed, "seven_day")["used_percent"], 40.0);
    let credits = &probed["usage"]["reset_credits"];
    assert_eq!(
        (credits["available"].as_i64(), credits["next"].as_str()),
        (Some(1), Some("g_session"))
    );
    assert_eq!(credits["options"][0]["label"], "5-hour reset");

    let reset = format!("/v1/inference/accounts/{id}/reset");
    let (status, done) = c
        .call(
            Method::POST,
            &reset,
            Some(owner.key),
            Some(json!({ "credit": "g_session" })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{done}");
    assert_eq!(done["outcome"], "reset");
    assert_eq!(window(&done["account"], "five_hour")["used_percent"], 0.0);
    let claims = c.upstream("/api/organizations/reset_rate_limits");
    assert_eq!(claims.len(), 1);
    assert_eq!(claims[0].1["grant_id"], "g_session");
    assert!(
        claims[0].1["request_id"]
            .as_str()
            .is_some_and(|r| r.len() == 32)
    );
    // An unknown credit isn't sent to Claude.
    let (status, none) = c
        .call(
            Method::POST,
            &reset,
            Some(owner.key),
            Some(json!({ "credit": "g_other" })),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(none["outcome"], "no_credit");
    assert_eq!(c.upstream("/api/organizations/reset_rate_limits").len(), 1);
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn setup_token_accounts_show_usage_from_responses(pool: PgPool) {
    let c = Cluster::new(pool.clone(), 1).await;
    let owner = user(&pool, "owner").await;
    org(&pool, "acme", &[(&owner, "owner")]).await;
    let (status, body) = c
        .call(
            Method::POST,
            "/v1/inference/accounts",
            Some(owner.key),
            Some(json!({ "kind": "claude-code", "claude_token": CLAUDE_TOKEN })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let id = body["account"]["id"].as_str().unwrap().to_owned();
    let (status, probed) = c
        .call(
            Method::POST,
            &format!("/v1/inference/accounts/{id}/usage"),
            Some(owner.key),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(probed["usage"]["probe"], "unsupported", "{probed}");
    assert!(
        probed["usage"]["detail"]
            .as_str()
            .unwrap()
            .contains("sign in to Claude")
    );
    assert!(
        c.upstream("/api/oauth/usage").is_empty(),
        "a setup token isn't sent to the usage endpoint"
    );
    let (status, _) = c
        .call(
            Method::POST,
            &format!("/v1/inference/accounts/{id}/reset"),
            Some(owner.key),
            Some(json!({})),
        )
        .await;
    assert_eq!(status, StatusCode::OK);

    let (status, _, response) = c.call_on(0, Method::POST, "/v1/inference/messages", Some(owner.key),
        &[("anastro-account", &id)],
        Some(json!({"model":"claude-haiku-4-5","stream":true,"max_tokens":8,"messages":[{"role":"user","content":"ping"}]}))).await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        String::from_utf8_lossy(&response).contains("anastro-rate-limit"),
        "passed through untouched"
    );
    let mut a = Value::Null;
    for _ in 0..100 {
        a = account(&c, owner.key, &id).await;
        if a["usage"]["windows"]
            .as_array()
            .is_some_and(|w| !w.is_empty())
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(window(&a, "five_hour")["used_percent"], 25.0, "{a}");
    assert_eq!(window(&a, "five_hour")["resets_at"], "2100-01-01T00:00:00Z");
    assert_eq!(a["usage"]["probe"], "unsupported");
}
