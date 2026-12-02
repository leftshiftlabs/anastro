//! The gateway (§17.3): model API endpoints Pi sessions call with a gateway
//! token. Each request picks an account of the caller's org, goes to its
//! provider with the account's credential, streams back untouched, and is
//! recorded as usage. Callers never see a credential, and provider keys
//! sent to the gateway are refused.

use std::collections::HashMap;
use std::sync::Arc;

use anastro_api_types::Problem;
use anastro_api_types::inference::{
    Effort, Model, ModelBadge, ModelCapabilities, ModelList, UsageEntry,
};
use anastro_db::Db;
use anastro_db::inference::{self as store, Account, Refusal, UsageRecord};
use anastro_inference::codex::{self, CodexModel};
use anastro_inference::provider::{self, Prepared};
use anastro_inference::{
    AccountKind, Capabilities, Credential, Dialect, Meter, TokenKind, models, token,
};
use axum::body::{Body, Bytes};
use axum::extract::{Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::{Extension, Json};
use futures::StreamExt;
use serde::Deserialize;
use serde_json::Value;
use time::OffsetDateTime;
use utoipa::IntoParams;
use utoipa_axum::{router::OpenApiRouter, routes};
use uuid::Uuid;

use super::{Inference, Refused, inference, kind_of};
use crate::auth::Principal;
use crate::cluster::db;
use crate::{ApiError, AppState};

/// Choose one of the org's accounts by ID.
pub const ACCOUNT_HEADER: &str = "anastro-account";
/// The org, by ID or name, for callers authenticated by their device rather
/// than a token (`anastroctl inference proxy`).
pub const ORG_HEADER: &str = "anastro-org";

pub fn router() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(responses))
        .routes(routes!(chat_completions))
        .routes(routes!(messages))
        .routes(routes!(anthropic_messages))
        .routes(routes!(list_models))
        .routes(routes!(usage))
        .layer(axum::extract::DefaultBodyLimit::max(MAX_REQUEST))
}

/// Pi sends a thread's whole context every turn (§17.3), images and
/// encrypted reasoning included: far past axum's 2 MiB default.
const MAX_REQUEST: usize = 64 << 20;

/// OpenAI Responses, streaming or not: the native shape for `codex-oauth`
/// and `openai-api-key` accounts. Authenticate with a gateway token as
/// `Authorization: Bearer`; choose an account with `anastro-account`.
#[utoipa::path(
    post,
    path = "/v1/inference/responses",
    tag = "inference",
    operation_id = "inference_responses",
    extensions(("x-roles" = json!(["public"]))),
    request_body(content = Value, description = "An OpenAI Responses request"),
    responses(
        (status = 200, description = "The response, or its events (`text/event-stream`) when `stream` is true", body = Value),
        (status = 401, description = "No valid gateway token", body = Problem),
        (status = 403, description = "Not allowed, or the account needs re-authentication (`anastro-inference-error`)", body = Problem),
        (status = 429, description = "The account's limit or budget is reached (`retry-after`)", body = Problem),
    )
)]
async fn responses(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    headers: HeaderMap,
    body: axum::body::Body,
) -> Response {
    gateway(&state, &principal, &headers, body, Dialect::Responses, None).await
}

/// OpenAI Chat Completions, for `openai-api-key` accounts and the
/// OpenAI-compatible APIs they point at.
#[utoipa::path(
    post,
    path = "/v1/inference/chat/completions",
    tag = "inference",
    operation_id = "inference_chat_completions",
    extensions(("x-roles" = json!(["public"]))),
    request_body(content = Value, description = "An OpenAI Chat Completions request"),
    responses(
        (status = 200, description = "The completion, or its chunks (`text/event-stream`)", body = Value),
        (status = 401, body = Problem),
        (status = 403, body = Problem),
        (status = 429, body = Problem),
    )
)]
async fn chat_completions(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    headers: HeaderMap,
    body: axum::body::Body,
) -> Response {
    gateway(
        &state,
        &principal,
        &headers,
        body,
        Dialect::ChatCompletions,
        None,
    )
    .await
}

/// Anthropic Messages, for `anthropic-api-key` accounts. Takes the token as
/// `x-api-key` too.
#[utoipa::path(
    post,
    path = "/v1/inference/messages",
    tag = "inference",
    operation_id = "inference_messages",
    extensions(("x-roles" = json!(["public"]))),
    request_body(content = Value, description = "An Anthropic Messages request"),
    responses(
        (status = 200, description = "The message, or its events (`text/event-stream`)", body = Value),
        (status = 401, body = Problem),
        (status = 403, body = Problem),
        (status = 429, body = Problem),
    )
)]
async fn messages(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    headers: HeaderMap,
    body: axum::body::Body,
) -> Response {
    gateway(&state, &principal, &headers, body, Dialect::Messages, None).await
}

/// `inference_messages` where Anthropic SDKs look for it: their base URL is
/// `<node>/v1/inference/anthropic`, to which they add `/v1/messages`.
#[utoipa::path(
    post,
    path = "/v1/inference/anthropic/v1/messages",
    tag = "inference",
    operation_id = "inference_anthropic_messages",
    extensions(("x-roles" = json!(["public"]))),
    request_body(content = Value, description = "An Anthropic Messages request"),
    responses(
        (status = 200, description = "The message, or its events (`text/event-stream`)", body = Value),
        (status = 401, body = Problem),
        (status = 403, body = Problem),
        (status = 429, body = Problem),
    )
)]
async fn anthropic_messages(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    headers: HeaderMap,
    body: axum::body::Body,
) -> Response {
    gateway(&state, &principal, &headers, body, Dialect::Messages, None).await
}

/// Who is calling the gateway, and what for.
#[derive(Debug, Clone)]
pub(super) struct Caller {
    pub org: Uuid,
    pub user: Uuid,
    pub principal: String,
    pub project: Option<Uuid>,
    pub thread: Option<Uuid>,
    pub machine: Option<Uuid>,
    pub accounts: Vec<Uuid>,
    pub models: Vec<String>,
}

/// A gateway token from `Authorization: Bearer` or `x-api-key`.
fn presented(headers: &HeaderMap) -> Option<&str> {
    headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer ").or(v.strip_prefix("bearer ")))
        .or_else(|| headers.get("x-api-key").and_then(|v| v.to_str().ok()))
        .map(str::trim)
}

/// Authenticate the caller: a gateway token, checked against revocations and
/// org membership on every request (§18.4), or a signed-in device with the
/// org it names. `via` is the machine whose host agent forwarded the request
/// (`/v1/agent/machines/{id}/inference/...`), the only way machine tokens in.
pub(super) async fn caller(
    inf: &Inference,
    db: &Db,
    principal: &Principal,
    headers: &HeaderMap,
    org: Option<&str>,
    via: Option<Uuid>,
) -> Result<Caller, Refused> {
    let unauthorized =
        |detail: &str| Refused::new(StatusCode::UNAUTHORIZED, "invalid_token", detail);
    // A thread token (§17.4), which the gate already checked: the sidecar's
    // model calls for the thread, as its acting-as user, in its org.
    if let Principal::Thread {
        id,
        project,
        acting_as,
        ..
    } = principal
    {
        let token = presented(headers).unwrap_or_default();
        let (issued_at, org) = anastro_db::threads::token_grant(db, token)
            .await?
            .ok_or_else(|| unauthorized("invalid or expired token"))?;
        let subjects = [
            format!("user:{acting_as}"),
            format!("project:{project}"),
            format!("thread:{id}"),
        ];
        match store::check_token(
            db,
            org,
            Some(*project),
            *acting_as,
            &subjects,
            issued_at,
            None,
        )
        .await?
        {
            Ok(()) => {}
            Err(Refusal::NotMember) => {
                return Err(Refused::new(
                    StatusCode::FORBIDDEN,
                    "not_member",
                    "the thread's user is no longer in its org or project",
                ));
            }
            Err(Refusal::Revoked) => return Err(unauthorized("token revoked")),
        }
        return Ok(Caller {
            org,
            user: *acting_as,
            principal: principal.subject(),
            project: Some(*project),
            thread: Some(*id),
            machine: None,
            accounts: Vec::new(),
            models: Vec::new(),
        });
    }
    if let Some(token) = presented(headers) {
        if !token::looks_like_token(token) {
            return Err(unauthorized(
                "not an Anastro gateway token: the gateway never takes provider keys",
            ));
        }
        let claims = inf
            .verify(token)
            .map_err(|e| unauthorized(&e.to_string()))?;
        if claims.kind == TokenKind::Machine {
            machine_token_holds(inf, db, &claims, via).await?;
        }
        let personal = (claims.kind == TokenKind::Personal).then_some(claims.id);
        match store::check_token(
            db,
            claims.org,
            claims.project,
            claims.acting_as,
            &claims.subjects(),
            claims.issued_at(),
            personal,
        )
        .await?
        {
            Ok(()) => {}
            Err(Refusal::NotMember) => {
                return Err(Refused::new(
                    StatusCode::FORBIDDEN,
                    "not_member",
                    "the token's user is no longer in its org or project",
                ));
            }
            Err(Refusal::Revoked) => return Err(unauthorized("token revoked")),
        }
        return Ok(Caller {
            org: claims.org,
            user: claims.acting_as,
            principal: claims.principal(),
            project: claims.project,
            thread: claims.thread,
            machine: claims.machine,
            accounts: claims.accounts,
            models: claims.models,
        });
    }
    // Without a token, only a signed-in device (§17.4): an API key's scopes
    // and project limit are the gate's, which public operations skip.
    let Principal::User { id, key: None, .. } = principal else {
        return Err(unauthorized(
            "send a gateway token as `Authorization: Bearer <token>` or `x-api-key`",
        ));
    };
    let org = org.or_else(|| headers.get(ORG_HEADER).and_then(|v| v.to_str().ok()));
    let (org, _) = store::resolve_org(db, *id, org).await?.ok_or_else(|| {
        Refused::new(
            StatusCode::FORBIDDEN,
            "not_member",
            "no such org, or you're not in it; name one with the anastro-org header",
        )
    })?;
    Ok(Caller {
        org,
        user: *id,
        principal: format!("user:{id}"),
        project: None,
        thread: None,
        machine: None,
        accounts: Vec::new(),
        models: Vec::new(),
    })
}

/// What a machine token needs beyond what every token does (§17.4): to come
/// through the host agent of the machine it names, so one taken out of the
/// machine is no use anywhere else; the cluster's policy and its project's
/// opt-in, both still on; and its acting-as user still a project editor.
async fn machine_token_holds(
    inf: &Inference,
    db: &Db,
    claims: &anastro_inference::Claims,
    via: Option<Uuid>,
) -> Result<(), Refused> {
    let off = |detail: &str| Refused::new(StatusCode::FORBIDDEN, "machine_tokens_off", detail);
    if via.is_none() || via != claims.machine {
        return Err(Refused::new(
            StatusCode::UNAUTHORIZED,
            "invalid_token",
            "a machine token works only from inside its machine",
        ));
    }
    if !inf.machine_tokens_allowed() {
        return Err(off(
            "this cluster doesn't allow machine tokens (inference.policy.allow_machine_tokens)",
        ));
    }
    let project = claims
        .project
        .ok_or_else(|| Refused::new(StatusCode::UNAUTHORIZED, "invalid_token", "no project"))?;
    if store::project_machine_tokens(db, project).await? != Some(true) {
        return Err(off(
            "the machine's project doesn't let its machines use the gateway",
        ));
    }
    if anastro_db::integrations::project_rank(db, claims.acting_as, project).await? < 2 {
        return Err(Refused::new(
            StatusCode::FORBIDDEN,
            "not_member",
            "the machine's user is no longer an editor of its project",
        ));
    }
    Ok(())
}

/// A request a host agent forwards from inside machine `machine` (§17.4):
/// one of the gateway's own endpoints, `rest` being its path under
/// `/v1/inference/`, with the caller's token. The agent router has already
/// checked that the host runs the machine and that `rest` is a gateway path.
pub(crate) async fn for_machine(
    state: &AppState,
    machine: Uuid,
    method: &axum::http::Method,
    rest: &str,
    uri: &axum::http::Uri,
    headers: &HeaderMap,
    body: Bytes,
) -> Response {
    // A machine token and nothing else: no person's or thread's token comes
    // from inside a machine.
    let inf = match inference(state) {
        Ok(inf) => inf,
        Err(e) => return e.into_response(),
    };
    let unauthorized = |d: &str| Refused::new(StatusCode::UNAUTHORIZED, "invalid_token", d);
    let checked = match presented(headers) {
        None => Err(unauthorized(
            "send the machine's token: $OPENAI_API_KEY or $ANTHROPIC_API_KEY in the machine",
        )),
        Some(t) => match inf.verify(t) {
            Ok(c) if c.kind == TokenKind::Machine => Ok(()),
            Ok(_) => Err(unauthorized(
                "only machine tokens are taken from inside a machine",
            )),
            Err(e) => Err(unauthorized(&e.to_string())),
        },
    };
    if let Err(r) = checked {
        return r.into_response();
    }
    let principal = Principal::Anonymous;
    let via = Some(machine);
    let result = match (method.as_str(), rest) {
        ("POST", "responses") => {
            return gateway(
                state,
                &principal,
                headers,
                body.into(),
                Dialect::Responses,
                via,
            )
            .await;
        }
        ("POST", "chat/completions") => {
            return gateway(
                state,
                &principal,
                headers,
                body.into(),
                Dialect::ChatCompletions,
                via,
            )
            .await;
        }
        ("POST", "messages" | "anthropic/v1/messages") => {
            return gateway(
                state,
                &principal,
                headers,
                body.into(),
                Dialect::Messages,
                via,
            )
            .await;
        }
        ("GET", "models") => models(state, &principal, headers, via)
            .await
            .map(IntoResponse::into_response),
        ("GET", "usage") => match Query::<UsageQuery>::try_from_uri(uri) {
            Ok(Query(q)) => usage_of(state, &principal, headers, q, via)
                .await
                .map(IntoResponse::into_response),
            Err(e) => Err(Refused::new(
                StatusCode::BAD_REQUEST,
                "bad_request",
                e.to_string(),
            )),
        },
        _ => Err(Refused::new(
            StatusCode::NOT_FOUND,
            "not_found",
            "not a gateway endpoint",
        )),
    };
    result.unwrap_or_else(IntoResponse::into_response)
}

/// The account to use: the one asked for, else the token's first, else the
/// org's default, else its oldest; always one that takes `dialect` as is.
async fn choose(
    db: &Db,
    caller: &Caller,
    dialect: Dialect,
    requested: Option<Uuid>,
) -> Result<Account, Refused> {
    let usable: Vec<Account> = store::list_accounts(db, &[caller.org])
        .await?
        .into_iter()
        .filter(|a| caller.accounts.is_empty() || caller.accounts.contains(&a.id))
        .collect();
    let any = !usable.is_empty();
    let accounts: Vec<Account> = usable
        .into_iter()
        .filter(|a| kind_of(a).speaks(dialect))
        .collect();
    let found = match requested {
        Some(id) => accounts.iter().find(|a| a.id == id),
        None => caller
            .accounts
            .iter()
            .find_map(|id| accounts.iter().find(|a| a.id == *id))
            .or_else(|| accounts.iter().find(|a| a.is_default))
            .or_else(|| accounts.first()),
    };
    found.cloned().ok_or_else(|| {
        let detail = if requested.is_some() {
            format!(
                "that account isn't one this caller may use for {} requests",
                dialect.as_str()
            )
        } else if any {
            format!(
                "none of the org's inference accounts takes {} requests",
                dialect.as_str()
            )
        } else {
            "the org has no inference accounts linked".to_owned()
        };
        Refused::new(StatusCode::NOT_FOUND, "no_account", detail)
    })
}

/// Where a thread's model calls go (§17.3): the org account that serves its
/// model, and the endpoint it takes as it is.
#[derive(Debug, Clone)]
pub(crate) struct Serving {
    pub account: Uuid,
    pub dialect: Dialect,
    pub model: String,
}

/// The account serving `model` in the org: of its accounts, default first,
/// then oldest, the only one, else the first that lists the model. Without a
/// model, the first that lists any, with its first.
pub(crate) async fn serving(
    inf: &Inference,
    db: &Db,
    org: Uuid,
    model: Option<&str>,
) -> Result<Option<Serving>, sqlx::Error> {
    let mut accounts = store::list_accounts(db, &[org]).await?;
    accounts.sort_by_key(|a| !a.is_default);
    let serves = |a: &Account, model: &str| Serving {
        account: a.id,
        dialect: dialect_of(a),
        model: model.to_owned(),
    };
    if let (Some(model), [only]) = (model, accounts.as_slice()) {
        return Ok(Some(serves(only, model)));
    }
    for a in &accounts {
        let listed = match models_of(inf, db, a).await {
            Ok(m) => m,
            Err(e) => {
                tracing::warn!(account = %a.id, error = %e, "listing models");
                continue;
            }
        };
        let found = match model {
            Some(m) => listed.iter().find(|(id, _)| id == m),
            None => listed.first(),
        };
        if let Some((id, _)) = found {
            return Ok(Some(serves(a, id)));
        }
    }
    Ok(None)
}

/// `serving`, on the one account `pin` when given: `model` if it lists it
/// (its first without one), else none. It never falls back to another.
pub(crate) async fn serving_pinned(
    inf: &Inference,
    db: &Db,
    org: Uuid,
    model: Option<&str>,
    pin: Option<Uuid>,
) -> Result<Option<Serving>, sqlx::Error> {
    let Some(pin) = pin else {
        return serving(inf, db, org, model).await;
    };
    let accounts = store::list_accounts(db, &[org]).await?;
    let Some(a) = accounts.iter().find(|a| a.id == pin) else {
        return Ok(None);
    };
    let listed = match models_of(inf, db, a).await {
        Ok(m) => m,
        Err(e) => {
            tracing::warn!(account = %a.id, error = %e, "listing models");
            return Ok(None);
        }
    };
    let found = match model {
        Some(m) => listed.iter().find(|(id, _)| id == m),
        None => listed.first(),
    };
    Ok(found.map(|(id, _)| Serving {
        account: a.id,
        dialect: dialect_of(a),
        model: id.clone(),
    }))
}

/// The endpoint an account takes as it is: Responses for OpenAI's own API,
/// Chat Completions for the OpenAI-compatible ones a base URL names.
fn dialect_of(a: &Account) -> Dialect {
    match kind_of(a) {
        AccountKind::CodexOauth => Dialect::Responses,
        AccountKind::OpenaiApiKey if a.base_url.is_none() => Dialect::Responses,
        AccountKind::OpenaiApiKey => Dialect::ChatCompletions,
        AccountKind::AnthropicApiKey | AccountKind::ClaudeCode | AccountKind::Antigravity => {
            Dialect::Messages
        }
    }
}

/// The upstream response to a request on `account`, with its status checked
/// first: the account usable, within its budget, and the credential fresh. A
/// Codex 401 refreshes the login and retries once; a limit marks the account
/// `limited` (§17.3). A limited account is still asked, like the provider's
/// own clients do: its limit may have ended early (a reset redeemed
/// elsewhere), and the provider answers a limit at once.
#[allow(clippy::too_many_arguments)]
pub(super) async fn send(
    inf: &Inference,
    db: &Db,
    account: &Account,
    dialect: Dialect,
    body: Value,
    forwarded: &[(String, String)],
    session: &str,
    // The thread whose own agent loop this is: Antigravity keeps its native session going for it.
    thread: Option<&str>,
) -> Result<(reqwest::Response, Prepared), Refused> {
    let now = OffsetDateTime::now_utc();
    match account.status.as_str() {
        "needs_reauth" | "not_eligible" | "revoked" => {
            let detail = account.status_detail.as_deref().unwrap_or(&account.status);
            return Err(Refused::needs_reauth(account, detail));
        }
        _ => {}
    }
    if let Some(budget) = account.daily_token_budget {
        let used = store::tokens_today(db, account.id).await?;
        if used >= budget {
            let midnight = (now + time::Duration::days(1)).replace_time(time::Time::MIDNIGHT);
            let mut r = Refused::limited(account, midnight);
            r.code = "budget";
            r.detail = format!(
                "{:?} used its daily budget of {budget} tokens; it resets at midnight UTC",
                account.label
            );
            return Err(r);
        }
    }

    let kind = kind_of(account);
    let (mut version, mut cred) = inf.credential(db, account).await?;
    let mut retried = false;
    loop {
        let (resp, prepared) = if let Credential::Antigravity { token } = &*cred {
            let sidecar = inf.agents.as_ref().ok_or_else(|| {
                Refused::new(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "upstream",
                    "Antigravity needs the agents sidecar",
                )
            })?;
            let resp = sidecar
                .antigravity_messages(token, account.id, thread, &body)
                .await
                .map_err(|_| {
                    Refused::new(
                        StatusCode::SERVICE_UNAVAILABLE,
                        "upstream",
                        "the Antigravity runtime is unavailable",
                    )
                })?;
            (
                resp,
                Prepared {
                    url: "antigravity".into(),
                    headers: Vec::new(),
                    body: Vec::new(),
                    model: body["model"].as_str().unwrap_or_default().to_owned(),
                    client_stream: body["stream"] == true,
                },
            )
        } else if let Some(token) = cred.claude_token() {
            let sidecar = inf.agents.as_ref().ok_or_else(|| {
                Refused::new(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "upstream",
                    "Claude Code needs the agents sidecar",
                )
            })?;
            let resp = sidecar.claude_messages(token, &body).await.map_err(|_| {
                Refused::new(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "upstream",
                    "the Claude Code runtime is unavailable",
                )
            })?;
            (
                resp,
                Prepared {
                    url: "claude-code".into(),
                    headers: Vec::new(),
                    body: Vec::new(),
                    model: body["model"].as_str().unwrap_or_default().to_owned(),
                    client_stream: body["stream"] == true,
                },
            )
        } else {
            let prepared = provider::prepare(
                kind,
                dialect,
                account.base_url.as_deref(),
                &inf.codex,
                &cred,
                body.clone(),
                forwarded,
                session,
            )
            .map_err(|e| Refused::new(StatusCode::BAD_REQUEST, "bad_request", e.to_string()))?;
            super::reach::request_url(&prepared.url, inf.allow_http_base_urls).map_err(|e| {
                Refused::new(
                    StatusCode::BAD_GATEWAY,
                    "upstream",
                    format!("refusing the provider URL: {e}"),
                )
            })?;
            let mut req = inf.http.post(&prepared.url).body(prepared.body.clone());
            for (k, v) in &prepared.headers {
                req = req.header(k, v);
            }
            let resp = req.send().await.map_err(|e| {
                Refused::new(
                    StatusCode::BAD_GATEWAY,
                    "upstream",
                    format!("reaching the provider: {}", e.without_url()),
                )
            })?;
            (resp, prepared)
        };
        let status = resp.status();
        let limits = provider::limit_headers(
            resp.headers()
                .iter()
                .filter_map(|(k, v)| Some((k.as_str(), v.to_str().ok()?))),
        );
        if !limits.is_empty() {
            let db = db.clone();
            let id = account.id;
            let mut limits = limits;
            limits.insert("observed_at".into(), Value::String(stamp(now)));
            tokio::spawn(async move {
                if let Err(e) = store::record_limits(&db, id, Value::Object(limits)).await {
                    tracing::warn!(account = %id, error = %e, "recording limits");
                }
            });
        }

        if status == StatusCode::UNAUTHORIZED && cred.refreshes() && !retried {
            retried = true;
            (version, cred) = inf.refresh(db, account, version).await?;
            continue;
        }
        if status == StatusCode::UNAUTHORIZED {
            let detail = "the provider rejected the account's credentials";
            store::mark(db, account.id, "needs_reauth", Some(detail), None).await?;
            return Err(Refused::needs_reauth(account, detail));
        }
        if status == StatusCode::TOO_MANY_REQUESTS {
            let headers: Vec<(String, String)> = resp
                .headers()
                .iter()
                .filter_map(|(k, v)| Some((k.as_str().to_owned(), v.to_str().ok()?.to_owned())))
                .collect();
            let body: Value = resp.json().await.unwrap_or_default();
            let secs =
                provider::reset_after(headers.iter().map(|(k, v)| (k.as_str(), v.as_str())), &body)
                    .unwrap_or(60);
            let until = now + time::Duration::seconds(secs as i64);
            let detail = body["error"]["message"].as_str().unwrap_or("limit reached");
            store::mark(db, account.id, "limited", Some(detail), Some(until)).await?;
            return Err(Refused::limited(account, until));
        }
        return Ok((resp, prepared));
    }
}

fn stamp(t: OffsetDateTime) -> String {
    t.format(&time::format_description::well_known::Rfc3339)
        .unwrap_or_default()
}

/// Writes a request's usage when it's done, however it ends: completed, cut
/// off, failed, or dropped by the caller mid-stream.
struct Recorder {
    db: Db,
    pause_context: Option<anastro_db::limit_recovery::Context>,
    record: UsageRecord,
    meter: Meter,
    /// The upstream body ended.
    ended: bool,
    /// The account was marked limited when the request went out: a completed
    /// response means the limit ended early.
    was_limited: bool,
}

impl Drop for Recorder {
    fn drop(&mut self) {
        let m = &self.meter;
        let mut record = std::mem::take(&mut self.record);
        record.input_tokens = m.usage.input_tokens;
        record.output_tokens = m.usage.output_tokens;
        record.cached_tokens = m.usage.cached_tokens;
        record.outcome = if m.completed {
            "ok"
        } else if m.error.is_some() {
            "error"
        } else if self.ended {
            "cut_off"
        } else {
            "cancelled"
        }
        .into();
        // A limit reported mid-stream (a Codex window running out).
        let limited = m
            .error_code
            .as_deref()
            .is_some_and(provider::limit_code)
            .then(|| {
                let secs = m.resets_in.unwrap_or(60) as i64;
                (
                    OffsetDateTime::now_utc() + time::Duration::seconds(secs),
                    m.error.clone(),
                )
            });
        let db = self.db.clone();
        let needs_reauth = m.error_code.as_deref() == Some("authentication_error");
        let ended_limit = self.was_limited && m.completed;
        let rate_limits = m.rate_limits.get("claude").cloned();
        let source = self.pause_context;
        let Ok(rt) = tokio::runtime::Handle::try_current() else {
            return;
        };
        rt.spawn(async move {
            if let Some(claude) = rate_limits
                && let Err(e) = store::merge_claude_limits(&db, record.account, claude, &stamp(OffsetDateTime::now_utc())).await
            {
                tracing::warn!(error = %e, "recording Claude's rate limits");
            }
            if ended_limit {
                match store::clear_limit(&db, record.account, Some(&record.model)).await {
                    Ok(threads) => tracing::info!(account = %record.account, threads = threads.len(), "an account's limit ended early"),
                    Err(e) => tracing::warn!(error = %e, "ending an account's limit"),
                }
            }
            if needs_reauth && let Err(e) = store::mark(&db, record.account, "needs_reauth", Some("the provider rejected the account's credentials; re-authenticate the account"), None).await {
                tracing::warn!(error = %e, "marking an account for re-authentication");
            }
            if let (Some((until, _)), Some(thread), Some(source)) =
                (&limited, record.thread, source)
                && record.principal == format!("thread:{thread}")
                && let Err(e) = anastro_db::limit_recovery::record(
                    &db,
                    thread,
                    record.account,
                    &record.model,
                    *until,
                    source,
                )
                .await
            {
                tracing::warn!(error = %e, "recording a thread's usage-limit pause");
            }
            if let Some((until, detail)) = limited
                && let Err(e) = store::mark(
                    &db,
                    record.account,
                    "limited",
                    detail.as_deref(),
                    Some(until),
                )
                .await
            {
                tracing::warn!(error = %e, "marking an account limited");
            }
            if let Err(e) = store::record_usage(&db, &record).await {
                tracing::warn!(error = %e, "recording inference usage");
            }
        });
    }
}

async fn gateway(
    state: &AppState,
    principal: &Principal,
    headers: &HeaderMap,
    body: axum::body::Body,
    dialect: Dialect,
    via: Option<Uuid>,
) -> Response {
    match serve(state, principal, headers, body, dialect, via).await {
        Ok(r) => r,
        Err(r) => r.into_response(),
    }
}

async fn serve(
    state: &AppState,
    principal: &Principal,
    headers: &HeaderMap,
    body: axum::body::Body,
    dialect: Dialect,
    via: Option<Uuid>,
) -> Result<Response, Refused> {
    let inf = inference(state)?;
    let db = db(state)?;
    let caller = caller(inf, db, principal, headers, None, via).await?;
    // Read only once the caller is known: up to 64 MiB, which nobody without
    // a token should get to make apid hold.
    let body = axum::body::to_bytes(body, MAX_REQUEST).await.map_err(|_| {
        Refused::new(
            StatusCode::PAYLOAD_TOO_LARGE,
            "too_large",
            "the request body is over 64 MiB, or was cut off",
        )
    })?;
    let bad = |d: &str| Refused::new(StatusCode::BAD_REQUEST, "bad_request", d);
    let body: Value =
        serde_json::from_slice(&body).map_err(|_| bad("the request body must be JSON"))?;
    let model = body["model"]
        .as_str()
        .ok_or_else(|| bad("the request has no model"))?
        .to_owned();
    if !caller.models.is_empty() && !caller.models.contains(&model) {
        return Err(Refused::new(
            StatusCode::FORBIDDEN,
            "model_not_allowed",
            format!("this token may not call {model:?}"),
        ));
    }
    let requested = match headers.get(super::gateway::ACCOUNT_HEADER) {
        Some(v) => Some(
            v.to_str()
                .ok()
                .and_then(|v| v.parse().ok())
                .ok_or_else(|| bad("anastro-account must be an account ID"))?,
        ),
        None => None,
    };
    let account = choose(db, &caller, dialect, requested).await?;
    let forwarded: Vec<(String, String)> = provider::FORWARDED_HEADERS
        .iter()
        .filter_map(|h| Some((h.to_string(), headers.get(*h)?.to_str().ok()?.to_owned())))
        .collect();
    let session = caller.thread.unwrap_or_else(Uuid::now_v7).to_string();
    let pause_context = match caller.thread {
        Some(thread) if caller.principal == format!("thread:{thread}") => {
            anastro_db::limit_recovery::context(db, thread).await?
        }
        _ => None,
    };
    let own = caller
        .thread
        .filter(|t| caller.principal == format!("thread:{t}"))
        .map(|t| t.to_string());
    let (resp, prepared) = match send(
        inf,
        db,
        &account,
        dialect,
        body,
        &forwarded,
        &session,
        own.as_deref(),
    )
    .await
    {
        Ok(sent) => sent,
        Err(refused) => {
            if let (Some(thread), Some(reset_at), Some(source)) =
                (caller.thread, refused.reset_at, pause_context)
                && caller.principal == format!("thread:{thread}")
            {
                anastro_db::limit_recovery::record(
                    db, thread, account.id, &model, reset_at, source,
                )
                .await?;
            }
            return Err(refused);
        }
    };

    let status = resp.status();
    let codex = kind_of(&account) == AccountKind::CodexOauth;
    let mut recorder = Recorder {
        db: db.clone(),
        pause_context,
        record: UsageRecord {
            org: caller.org,
            account: account.id,
            user: Some(caller.user),
            principal: caller.principal.clone(),
            project: caller.project,
            thread: caller.thread,
            machine: caller.machine,
            model: prepared.model.clone(),
            ..Default::default()
        },
        meter: Meter::new(dialect, codex && !prepared.client_stream),
        ended: false,
        was_limited: account.status == "limited",
    };
    let account_header = HeaderValue::from_str(&account.id.to_string()).expect("uuid is ascii");

    if !status.is_success() {
        // Provider errors carry no credentials: pass them on.
        let content_type = resp.headers().get(header::CONTENT_TYPE).cloned();
        let bytes = resp.bytes().await.unwrap_or_default();
        recorder.meter.error = Some(format!("provider answered {status}"));
        recorder.ended = true;
        let mut res = (status, bytes).into_response();
        if let Some(ct) = content_type {
            res.headers_mut().insert(header::CONTENT_TYPE, ct);
        }
        res.headers_mut().insert(ACCOUNT_HEADER, account_header);
        return Ok(res);
    }

    if prepared.client_stream {
        let upstream = resp.bytes_stream();
        let stream = futures::stream::unfold(
            (upstream, recorder, false),
            move |(mut up, mut rec, done)| async move {
                if done {
                    return None;
                }
                match up.next().await {
                    Some(Ok(chunk)) => {
                        rec.meter.feed(&chunk);
                        Some((Ok::<Bytes, std::io::Error>(chunk), (up, rec, false)))
                    }
                    end => {
                        rec.ended = true;
                        if let Some(Err(e)) = end {
                            tracing::warn!(error = %e.without_url(), "provider stream broke");
                        }
                        if rec.meter.completed || rec.meter.error.is_some() {
                            return None;
                        }
                        let tail = provider::cut_off_event(
                            dialect,
                            "the provider's stream ended before the response completed",
                        );
                        Some((Ok(Bytes::from(tail)), (up, rec, true)))
                    }
                }
            },
        );
        let mut res = Response::new(Body::from_stream(stream));
        let h = res.headers_mut();
        h.insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("text/event-stream"),
        );
        h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
        h.insert(ACCOUNT_HEADER, account_header);
        return Ok(res);
    }

    match collect(resp, &mut recorder, codex).await {
        Ok(v) => {
            let mut res = Json(v).into_response();
            res.headers_mut().insert(ACCOUNT_HEADER, account_header);
            Ok(res)
        }
        Err(detail) => Err(Refused::new(StatusCode::BAD_GATEWAY, "upstream", detail)),
    }
}

/// A whole response to a request that didn't ask to stream, its usage fed
/// to the recorder.
async fn collect(
    resp: reqwest::Response,
    recorder: &mut Recorder,
    codex: bool,
) -> Result<Value, String> {
    if codex {
        // The backend always streams; collect it for a caller that didn't ask to.
        let mut up = resp.bytes_stream();
        while let Some(chunk) = up.next().await {
            match chunk {
                Ok(c) => recorder.meter.feed(&c),
                Err(e) => {
                    recorder.meter.error = Some(format!("stream broke: {}", e.without_url()));
                    break;
                }
            }
        }
        recorder.ended = true;
        return match recorder.meter.collected() {
            Some(r) if recorder.meter.completed => Ok(r),
            _ => Err(recorder.meter.error.clone().unwrap_or_else(|| {
                "the provider's stream ended before the response completed".into()
            })),
        };
    }
    let parsed = resp.json::<Value>().await;
    recorder.ended = true;
    match parsed {
        Ok(v) => {
            recorder.meter.body(&v);
            Ok(v)
        }
        Err(e) => Err(format!(
            "reading the provider's response: {}",
            e.without_url()
        )),
    }
}

/// Who `apid` asks a model for, for its own uses (naming a thread).
pub(crate) struct OnBehalf {
    pub org: Uuid,
    pub user: Uuid,
    pub project: Option<Uuid>,
    pub thread: Option<Uuid>,
}

/// The org's default model's answer to `prompt` after `system`, as text: on
/// the account that serves it, in the dialect it takes as it is, recorded as
/// the user's usage like any gateway call.
pub(crate) async fn complete(
    inf: &Inference,
    db: &Db,
    on: OnBehalf,
    system: &str,
    prompt: &str,
) -> Result<String, Refused> {
    sample(inf, db, on, system, prompt, 1024)
        .await
        .map(|(_, text)| text)
}

/// A bounded, isolated MCP sampling call with its actual selected model.
pub(crate) async fn sample(
    inf: &Inference,
    db: &Db,
    on: OnBehalf,
    system: &str,
    prompt: &str,
    max_tokens: u64,
) -> Result<(String, String), Refused> {
    sample_with(inf, db, on, None, None, system, prompt, max_tokens).await
}

/// `sample`, on `model` when given (and the org serves it), else the org's
/// default; on the account `pin` alone when given.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn sample_with(
    inf: &Inference,
    db: &Db,
    on: OnBehalf,
    model: Option<&str>,
    pin: Option<Uuid>,
    system: &str,
    prompt: &str,
    max_tokens: u64,
) -> Result<(String, String), Refused> {
    let s = serving_pinned(inf, db, on.org, model, pin)
        .await?
        .ok_or_else(|| {
            Refused::new(
                StatusCode::NOT_FOUND,
                "no_account",
                "the org has no inference account with a model to ask",
            )
        })?;
    let account = store::get_account(db, s.account)
        .await?
        .ok_or_else(|| Refused::new(StatusCode::NOT_FOUND, "no_account", "the account is gone"))?;
    let body = match s.dialect {
        Dialect::Responses => serde_json::json!({
            "model": s.model,
            "instructions": system,
            "input": [{ "role": "user", "content": prompt }],
            "store": false,
            "max_output_tokens": max_tokens,
        }),
        Dialect::ChatCompletions => serde_json::json!({
            "model": s.model,
            "max_tokens": max_tokens,
            "messages": [
                { "role": "system", "content": system },
                { "role": "user", "content": prompt },
            ],
        }),
        Dialect::Messages => serde_json::json!({
            "model": s.model,
            "max_tokens": max_tokens,
            "system": system,
            "messages": [{ "role": "user", "content": prompt }],
        }),
    };
    let session = on.thread.unwrap_or_else(Uuid::now_v7).to_string();
    let (resp, prepared) = send(inf, db, &account, s.dialect, body, &[], &session, None).await?;
    let status = resp.status();
    let codex = kind_of(&account) == AccountKind::CodexOauth;
    let mut recorder = Recorder {
        db: db.clone(),
        pause_context: None,
        record: UsageRecord {
            org: on.org,
            account: account.id,
            user: Some(on.user),
            principal: format!("user:{}", on.user),
            project: on.project,
            thread: on.thread,
            machine: None,
            model: prepared.model.clone(),
            ..Default::default()
        },
        meter: Meter::new(s.dialect, codex),
        ended: false,
        was_limited: account.status == "limited",
    };
    let upstream = |d: String| Refused::new(StatusCode::BAD_GATEWAY, "upstream", d);
    if !status.is_success() {
        recorder.meter.error = Some(format!("provider answered {status}"));
        recorder.ended = true;
        return Err(upstream(format!("the provider answered {status}")));
    }
    let v = collect(resp, &mut recorder, codex)
        .await
        .map_err(upstream)?;
    Ok((s.model, answer_text(s.dialect, &v)))
}

/// The text of a whole response, in any of the dialects.
fn answer_text(dialect: Dialect, v: &Value) -> String {
    let texts = |parts: &Value, kind: &str| -> String {
        parts
            .as_array()
            .into_iter()
            .flatten()
            .filter(|p| p["type"] == kind)
            .filter_map(|p| p["text"].as_str())
            .collect()
    };
    match dialect {
        Dialect::Responses => v["output"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|i| i["type"] == "message")
            .map(|i| texts(&i["content"], "output_text"))
            .collect(),
        Dialect::ChatCompletions => v["choices"][0]["message"]["content"]
            .as_str()
            .unwrap_or_default()
            .to_owned(),
        Dialect::Messages => texts(&v["content"], "text"),
    }
}

/// Models the caller may use, per account, in the OpenAI list shape. Each
/// entry names its account, to send as `anastro-account`.
#[utoipa::path(
    get,
    path = "/v1/inference/models",
    tag = "inference",
    operation_id = "inference_models",
    extensions(("x-roles" = json!(["public"]))),
    responses(
        (status = 200, body = ModelList),
        (status = 401, body = Problem),
    )
)]
async fn list_models(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    headers: HeaderMap,
) -> Result<Json<ModelList>, Refused> {
    models(&state, &principal, &headers, None).await
}

async fn models(
    state: &AppState,
    principal: &Principal,
    headers: &HeaderMap,
    via: Option<Uuid>,
) -> Result<Json<ModelList>, Refused> {
    let inf = inference(state)?;
    let db = db(state)?;
    let caller = caller(inf, db, principal, headers, None, via).await?;
    let accounts = store::list_accounts(db, &[caller.org]).await?;
    let mut data = Vec::new();
    for account in accounts {
        if !caller.accounts.is_empty() && !caller.accounts.contains(&account.id) {
            continue;
        }
        if matches!(
            account.status.as_str(),
            "needs_reauth" | "revoked" | "not_eligible"
        ) {
            continue;
        }
        let models = match models_of(inf, db, &account).await {
            Ok(models) => models,
            Err(e) => {
                tracing::warn!(account = %account.id, error = %e, "listing models");
                continue;
            }
        };
        let catalog = if kind_of(&account) == AccountKind::ClaudeCode {
            claude_catalog(inf, db, &account).await
        } else {
            Arc::default()
        };
        data.extend(
            models
                .into_iter()
                .filter(|(m, _)| caller.models.is_empty() || caller.models.contains(m))
                .map(|(id, c)| Model {
                    capabilities: capabilities(c),
                    badge: catalog.badges.get(catalog_id(&id)).cloned(),
                    id,
                    object: "model".into(),
                    owned_by: account.label.clone(),
                    account: account.id,
                    account_kind: account.kind.clone(),
                }),
        );
    }
    Ok(Json(ModelList {
        object: "list".into(),
        data,
    }))
}

fn capabilities(c: Capabilities) -> ModelCapabilities {
    ModelCapabilities {
        context_window: c.context_window,
        efforts: c.efforts.into_iter().map(effort).collect(),
        default_effort: c.default_effort.map(effort),
        thinking_toggle: c.thinking_toggle,
        fast: c.fast,
    }
}

fn effort(e: anastro_inference::Effort) -> Effort {
    use anastro_inference::Effort as E;
    match e {
        E::Off => Effort::Off,
        E::Minimal => Effort::Minimal,
        E::Low => Effort::Low,
        E::Medium => Effort::Medium,
        E::High => Effort::High,
        E::Xhigh => Effort::Xhigh,
        E::Max => Effort::Max,
    }
}

/// An account's models, each with what the gateway knows of it.
async fn models_of(
    inf: &Inference,
    db: &Db,
    account: &Account,
) -> Result<Vec<(String, Capabilities)>, String> {
    let kind = kind_of(account);
    if kind == AccountKind::CodexOauth {
        return Ok(codex_models(inf, db, account).await);
    }
    if kind == AccountKind::Antigravity {
        return antigravity_models(inf, db, account).await;
    }
    if kind == AccountKind::ClaudeCode {
        let catalog = claude_catalog(inf, db, account).await;
        let ids: Vec<&str> = if catalog.models.is_empty() {
            CLAUDE_PINNED.to_vec()
        } else {
            catalog.models.iter().map(String::as_str).collect()
        };
        return Ok(ids
            .into_iter()
            .map(|id| (id.to_owned(), models::capabilities(kind, id)))
            .collect());
    }
    let v = provider_models(inf, db, account).await?;
    Ok(v["data"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|m| m["id"].as_str())
        .map(|id| (id.to_owned(), models::capabilities(kind, id)))
        .collect())
}

/// An Antigravity account's models as its own agent lists them (the sidecar keeps
/// the list a while): each with the thinking levels it offers, highest the default.
async fn antigravity_models(
    inf: &Inference,
    db: &Db,
    account: &Account,
) -> Result<Vec<(String, Capabilities)>, String> {
    let sidecar = inf
        .agents
        .as_ref()
        .ok_or("Antigravity needs the agents sidecar")?;
    let (_, cred) = inf
        .credential(db, account)
        .await
        .map_err(|e| format!("{e:?}"))?;
    let Credential::Antigravity { token } = &*cred else {
        return Err("not an Antigravity credential".into());
    };
    let v = sidecar
        .antigravity_models(token, account.id)
        .await
        .map_err(|e| e.to_string())?;
    Ok(v["models"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|m| {
            let efforts: Vec<anastro_inference::Effort> = m["efforts"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|e| anastro_inference::Effort::parse(e.as_str()?))
                .collect();
            Some((
                m["id"].as_str()?.to_owned(),
                Capabilities {
                    context_window: m["context_window"].as_u64(),
                    default_effort: m["default_effort"]
                        .as_str()
                        .and_then(anastro_inference::Effort::parse)
                        .or_else(|| efforts.last().copied()),
                    efforts,
                    ..Default::default()
                },
            ))
        })
        .collect())
}

/// How long a Codex account's models are kept: the model picker asks often.
const CODEX_MODELS_TTL: std::time::Duration = std::time::Duration::from_secs(300);

/// A Codex account's models: the ones the backend lists for it, in its
/// order, else the pinned ones. A model the table doesn't know takes what
/// the backend says of it.
pub(super) async fn codex_models(
    inf: &Inference,
    db: &Db,
    account: &Account,
) -> Vec<(String, Capabilities)> {
    let kind = AccountKind::CodexOauth;
    let cached = inf
        .codex_models
        .lock()
        .expect("models lock")
        .get(&account.id)
        .filter(|(at, _)| at.elapsed() < CODEX_MODELS_TTL)
        .map(|(_, m)| m.clone());
    let listed = match cached {
        Some(m) => Some(m),
        None => match fetch_codex_models(inf, db, account).await {
            Ok(m) => {
                let m = Arc::new(m);
                inf.codex_models
                    .lock()
                    .expect("models lock")
                    .insert(account.id, (std::time::Instant::now(), m.clone()));
                Some(m)
            }
            Err(e) => {
                tracing::warn!(account = %account.id, error = %e, "listing Codex models");
                None
            }
        },
    };
    match listed {
        Some(listed) => listed
            .iter()
            .map(|m| {
                let known = models::capabilities(kind, &m.slug);
                let c = if known == Capabilities::default() {
                    m.capabilities()
                } else {
                    known
                };
                (m.slug.clone(), c)
            })
            .collect(),
        None => inf
            .codex
            .models
            .iter()
            .map(|id| (id.clone(), models::capabilities(kind, id)))
            .collect(),
    }
}

async fn fetch_codex_models(
    inf: &Inference,
    db: &Db,
    account: &Account,
) -> Result<Vec<CodexModel>, String> {
    let listed = codex::listed_models(provider_models(inf, db, account).await?)?;
    if listed.is_empty() {
        return Err("the backend listed no models".into());
    }
    Ok(listed)
}

/// A Claude subscription account's models when its catalog can't be read.
const CLAUDE_PINNED: [&str; 3] = ["claude-opus-5-5", "claude-sonnet-5-5", "claude-haiku-4-5"];

/// How long a Claude account's model catalog is kept, including the empty
/// one kept when the catalog refuses.
const CLAUDE_CATALOG_TTL: std::time::Duration = std::time::Duration::from_secs(600);

/// What a Claude subscription account's catalog says: its models, in the
/// catalog's order, and their badges, both by [`catalog_id`].
#[derive(Debug, Default)]
pub(super) struct ClaudeCatalog {
    models: Vec<String>,
    badges: HashMap<String, ModelBadge>,
}

/// A Claude subscription account's catalog, the one Anthropic serves Claude
/// Code for the account (`/api/model_selector/cc`). That is where Claude
/// Code's own picker learns which models the account has and of programs
/// such as Defense Access in the Cyber Verification Program. Empty when it
/// can't be read.
async fn claude_catalog(inf: &Inference, db: &Db, account: &Account) -> Arc<ClaudeCatalog> {
    let cached = inf
        .claude_catalog
        .lock()
        .expect("catalog lock")
        .get(&account.id)
        .filter(|(at, _)| at.elapsed() < CLAUDE_CATALOG_TTL)
        .map(|(_, c)| c.clone());
    if let Some(c) = cached {
        return c;
    }
    let catalog = Arc::new(
        fetch_claude_catalog(inf, db, account)
            .await
            .unwrap_or_else(|e| {
                tracing::warn!(account = %account.id, error = %e, "reading the Claude model catalog");
                ClaudeCatalog::default()
            }),
    );
    inf.claude_catalog
        .lock()
        .expect("catalog lock")
        .insert(account.id, (std::time::Instant::now(), catalog.clone()));
    catalog
}

async fn fetch_claude_catalog(
    inf: &Inference,
    db: &Db,
    account: &Account,
) -> Result<ClaudeCatalog, String> {
    let (_, cred) = inf
        .credential(db, account)
        .await
        .map_err(|e| format!("{e:?}"))?;
    let Some(token) = cred.claude_token() else {
        return Err("not a Claude subscription credential".into());
    };
    let url = format!("{}/api/model_selector/cc", inf.claude_api);
    super::reach::request_url(&url, inf.allow_http_base_urls)
        .map_err(|e| format!("refusing the catalog URL: {e}"))?;
    let resp = inf
        .http
        .get(url)
        .bearer_auth(token)
        .header("anthropic-beta", "oauth-2025-04-20")
        // Without it the catalog leaves out the account's badges.
        .header("anthropic-client-platform", "claude_code_cli")
        .timeout(std::time::Duration::from_secs(10))
        .send()
        .await
        .map_err(|e| e.without_url().to_string())?;
    if !resp.status().is_success() {
        return Err(format!("the catalog answered {}", resp.status()));
    }
    let v: Value = resp.json().await.map_err(|e| e.without_url().to_string())?;
    Ok(parse_catalog(&v))
}

/// A `model_selector` answer's `cc` catalog: its models by [`catalog_id`],
/// once each, and each model's `badge` (its row in the picker) with its
/// `selector_badge` (the picker's button) as the short form.
fn parse_catalog(v: &Value) -> ClaudeCatalog {
    let message = |b: &Value| {
        b["message"]
            .as_str()
            .map(str::trim)
            .filter(|m| !m.is_empty())
            .map(str::to_owned)
    };
    let mut catalog = ClaudeCatalog::default();
    let listed = v["model_selector_config"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|c| c["id"] == "cc")
        .flat_map(|c| c["models"].as_array().into_iter().flatten());
    for m in listed {
        let Some(id) = m["id"].as_str().map(catalog_id).filter(|id| !id.is_empty()) else {
            continue;
        };
        if !catalog.models.iter().any(|known| known == id) {
            catalog.models.push(id.to_owned());
        }
        let short = message(&m["selector_badge"]);
        if let Some(label) = message(&m["badge"]).or_else(|| short.clone()) {
            catalog
                .badges
                .insert(id.to_owned(), ModelBadge { label, short });
        }
    }
    catalog
}

/// A model ID without the catalog's dated or bracketed suffix, so
/// `claude-haiku-4-5-20251001` and `claude-opus-5-5[1m]` match the IDs the
/// gateway lists.
fn catalog_id(id: &str) -> &str {
    let id = match id.find('[') {
        Some(i) if id.ends_with(']') => &id[..i],
        _ => id,
    };
    match id.rsplit_once('-') {
        Some((head, date))
            if date.len() == 8
                && date.starts_with("20")
                && date.bytes().all(|b| b.is_ascii_digit()) =>
        {
            head
        }
        _ => id,
    }
}

/// The provider's model list for the account, with a fresh credential.
async fn provider_models(inf: &Inference, db: &Db, account: &Account) -> Result<Value, String> {
    let (_, cred) = inf
        .credential(db, account)
        .await
        .map_err(|e| format!("{e:?}"))?;
    let Some((url, headers)) = provider::models_request(
        kind_of(account),
        account.base_url.as_deref(),
        &inf.codex,
        &cred,
    ) else {
        return Ok(Value::Null);
    };
    super::reach::request_url(&url, inf.allow_http_base_urls)
        .map_err(|e| format!("refusing the provider URL: {e}"))?;
    let mut req = inf
        .http
        .get(url)
        .timeout(std::time::Duration::from_secs(10));
    for (k, v) in headers {
        req = req.header(k, v);
    }
    let resp = req.send().await.map_err(|e| e.without_url().to_string())?;
    if !resp.status().is_success() {
        return Err(format!("provider answered {}", resp.status()));
    }
    resp.json().await.map_err(|e| e.without_url().to_string())
}

#[derive(Debug, Deserialize, IntoParams)]
struct UsageQuery {
    /// For signed-in devices: the org, by ID or name (or the `anastro-org` header).
    org: Option<String>,
    /// RFC 3339; default 30 days ago.
    since: Option<String>,
    /// Everyone's usage in the org: org owners and admins only.
    #[serde(default)]
    all: bool,
}

/// The caller's usage in their org, per day, account, thread, machine and
/// model.
#[utoipa::path(
    get,
    path = "/v1/inference/usage",
    tag = "inference",
    operation_id = "inference_usage",
    extensions(("x-roles" = json!(["public"]))),
    params(UsageQuery),
    responses(
        (status = 200, body = Vec<UsageEntry>),
        (status = 401, body = Problem),
        (status = 403, body = Problem),
    )
)]
async fn usage(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    headers: HeaderMap,
    Query(q): Query<UsageQuery>,
) -> Result<Json<Vec<UsageEntry>>, Refused> {
    usage_of(&state, &principal, &headers, q, None).await
}

async fn usage_of(
    state: &AppState,
    principal: &Principal,
    headers: &HeaderMap,
    q: UsageQuery,
    via: Option<Uuid>,
) -> Result<Json<Vec<UsageEntry>>, Refused> {
    let inf = inference(state)?;
    let db = db(state)?;
    let caller = caller(inf, db, principal, headers, q.org.as_deref(), via).await?;
    let since = match q.since {
        Some(s) => OffsetDateTime::parse(&s, &time::format_description::well_known::Rfc3339)
            .map_err(|_| ApiError::new(StatusCode::BAD_REQUEST, "since must be RFC 3339"))?,
        None => OffsetDateTime::now_utc() - time::Duration::days(30),
    };
    let user = if q.all {
        let role = match principal {
            Principal::User { id, key: None, .. } if presented(headers).is_none() => {
                store::org_role(db, caller.org, *id).await?
            }
            _ => None,
        };
        if !matches!(role.as_deref(), Some("owner" | "admin")) {
            return Err(Refused::new(
                StatusCode::FORBIDDEN,
                "forbidden",
                "everyone's usage is for org owners and admins, signed in",
            ));
        }
        None
    } else {
        Some(caller.user)
    };
    let rows = store::usage(db, caller.org, user, since).await?;
    Ok(Json(
        rows.into_iter()
            .map(|r| UsageEntry {
                day: r.day.to_string(),
                account: r.account_id,
                user: r.user_id,
                thread: r.thread_id,
                machine: r.machine_id,
                model: r.model,
                requests: r.requests,
                input_tokens: r.input_tokens,
                output_tokens: r.output_tokens,
                cached_tokens: r.cached_tokens,
            })
            .collect(),
    ))
}

pub(super) fn shared(state: &AppState) -> Result<(Arc<Inference>, Db), ApiError> {
    Ok((inference(state)?.clone(), db(state)?.clone()))
}
