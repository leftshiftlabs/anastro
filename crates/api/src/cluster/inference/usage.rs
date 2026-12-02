//! Plan usage and reset credits (§17.3). Every node probes accounts whose
//! provider has a usage endpoint (Codex logins, Claude logins), more often
//! while one is limited, so a limit that ends early (a reset redeemed here, in
//! the provider's app or in another client) is noticed and the threads it
//! paused are resumed. People can probe now and redeem a reset credit.

use std::sync::Arc;

use anastro_api_types::Problem;
use anastro_api_types::inference::{InferenceAccount, RedeemReset, ResetOutcome, ResetResult};
use anastro_db::Db;
use anastro_db::inference::{self as store, Account};
use anastro_inference::usage::{
    self as provider_usage, ProbeError, Reading, RedeemError, Redeemed, ResetCredits, Window,
};
use anastro_inference::{AccountKind, Credential};
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::{Extension, Json};
use serde::{Deserialize, Serialize};
use time::OffsetDateTime;
use utoipa_axum::{router::OpenApiRouter, routes};
use uuid::Uuid;

use super::accounts::{account_for, managed, user_of};
use super::gateway::shared;
use super::{Inference, account_view, kind_of};
use crate::auth::Principal;
use crate::{ApiError, AppState};

pub fn router() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(refresh_usage))
        .routes(routes!(redeem_reset))
}

/// How often an account's usage is probed, and while it's limited.
const EVERY: time::Duration = time::Duration::minutes(10);
const LIMITED_EVERY: time::Duration = time::Duration::minutes(2);

/// What `inference.accounts.usage` holds.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub(super) struct Probed {
    #[serde(default)]
    pub windows: Vec<Window>,
    #[serde(default)]
    pub reset_credits: Option<ResetCredits>,
    #[serde(default, with = "time::serde::rfc3339::option")]
    pub checked_at: Option<OffsetDateTime>,
    #[serde(default)]
    pub error: Option<ProbeFailure>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct ProbeFailure {
    /// `unsupported`, `unauthorized` or `failed`.
    pub kind: String,
    pub detail: String,
}

/// Whether accounts of this kind can have a usage endpoint to probe.
pub(super) fn probes(kind: AccountKind) -> bool {
    matches!(kind, AccountKind::CodexOauth | AccountKind::ClaudeCode)
}

fn stored(account: &Account) -> Probed {
    account
        .usage
        .clone()
        .and_then(|v| serde_json::from_value(v).ok())
        .unwrap_or_default()
}

/// Nothing (other than one model's allowance or an API rate limit) is used up.
fn clear(windows: &[Window], now: OffsetDateTime) -> bool {
    !windows
        .iter()
        .any(|w| w.exhausted(now) && w.kind != "model" && w.kind != "rate")
}

async fn read(
    inf: &Inference,
    db: &Db,
    account: &Account,
    now: OffsetDateTime,
) -> Result<Reading, ProbeError> {
    if !probes(kind_of(account)) {
        return Err(ProbeError::Unsupported(
            "this kind of account has no usage endpoint; its windows come from its responses"
                .into(),
        ));
    }
    let (version, cred) = inf
        .credential(db, account)
        .await
        .map_err(|r| ProbeError::Failed(r.detail))?;
    let ask = |cred: std::sync::Arc<Credential>| async move {
        match &*cred {
            Credential::Codex(t) => provider_usage::codex(&inf.http, &inf.codex, t, now).await,
            Credential::ClaudeOauth(t) => {
                provider_usage::claude(&inf.http, &inf.claude, t, now).await
            }
            _ => Err(ProbeError::Unsupported(
                "a claude setup-token token can't read the plan's usage or redeem resets; \
                 sign in to Claude on this account for both"
                    .into(),
            )),
        }
    };
    match ask(cred.clone()).await {
        // As for requests: one refresh after a 401.
        Err(ProbeError::Unauthorized(_)) if cred.refreshes() => {
            let (_, cred) = inf
                .refresh(db, account, version)
                .await
                .map_err(|r| ProbeError::Failed(r.detail))?;
            ask(cred).await
        }
        read => read,
    }
}

/// Read the account's usage from the provider now and store it. A read that
/// finds nothing used up ends the account's limit early.
pub(super) async fn probe(
    inf: &Inference,
    db: &Db,
    account: &Account,
) -> Result<Account, ApiError> {
    let now = OffsetDateTime::now_utc();
    let previous = stored(account);
    let (probed, plan, ended) = match read(inf, db, account, now).await {
        Ok(r) => {
            let ended = account.status == "limited" && clear(&r.windows, now);
            (
                Probed {
                    windows: r.windows,
                    reset_credits: r.reset_credits,
                    checked_at: Some(now),
                    error: None,
                },
                r.plan,
                ended,
            )
        }
        Err(e) => {
            let kind = match e {
                ProbeError::Unsupported(_) => "unsupported",
                ProbeError::Unauthorized(_) => "unauthorized",
                ProbeError::Failed(_) => "failed",
            };
            if kind != "unsupported" {
                tracing::warn!(account = %account.id, error = %e, "probing an account's usage");
            }
            (
                Probed {
                    error: Some(ProbeFailure {
                        kind: kind.into(),
                        detail: e.to_string(),
                    }),
                    reset_credits: if kind == "unsupported" {
                        None
                    } else {
                        previous.reset_credits
                    },
                    ..previous
                },
                None,
                false,
            )
        }
    };
    let value = serde_json::to_value(&probed).expect("usage serializes");
    let mut updated = store::record_probe(db, account.id, value, plan.as_deref())
        .await?
        .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "no such inference account"))?;
    if ended {
        let threads = store::clear_limit(db, account.id, None).await?;
        tracing::info!(account = %account.id, threads = threads.len(), "an account's limit ended early");
        updated = store::get_account(db, account.id).await?.unwrap_or(updated);
    }
    Ok(updated)
}

async fn sweep(inf: &Arc<Inference>, db: &Db) -> Result<(), ApiError> {
    let kinds = [
        AccountKind::CodexOauth.as_str(),
        AccountKind::ClaudeCode.as_str(),
    ];
    let due = store::claim_probes(db, &kinds, EVERY, LIMITED_EVERY, 8).await?;
    for account in due {
        let probed =
            tokio::time::timeout(std::time::Duration::from_secs(45), probe(inf, db, &account));
        match probed.await {
            Ok(Ok(_)) => {}
            Ok(Err(e)) => tracing::warn!(account = %account.id, error = %e, "probing usage"),
            Err(_) => tracing::warn!(account = %account.id, "probing usage timed out"),
        }
    }
    Ok(())
}

pub fn spawn(state: AppState) {
    let (Some(inf), Some(db)) = (state.inference.clone(), state.db.clone()) else {
        return;
    };
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(std::time::Duration::from_secs(30));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tick.tick().await;
            if let Err(e) = sweep(&inf, &db).await {
                tracing::warn!(error = %e, "probing inference usage");
            }
        }
    });
}

/// Read the account's usage from its provider now. Accounts that can't be
/// probed (a `claude setup-token` token, API keys, Antigravity) keep showing
/// what their responses reported.
#[utoipa::path(
    post,
    path = "/v1/inference/accounts/{id}/usage",
    tag = "inference",
    operation_id = "refresh_inference_usage",
    extensions(("x-roles" = json!(["authenticated"]))),
    params(("id" = Uuid, Path)),
    responses(
        (status = 200, body = InferenceAccount),
        (status = 404, body = Problem),
    )
)]
async fn refresh_usage(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Path(id): Path<Uuid>,
) -> Result<Json<InferenceAccount>, ApiError> {
    let (inf, db) = shared(&state)?;
    let (account, _) = account_for(&db, user_of(&principal)?, id).await?;
    Ok(Json(account_view(probe(&inf, &db, &account).await?)))
}

/// Redeem one of the account's reset credits (§17.3): the provider refills
/// the limits it covers, and threads the account's limit paused resume. Org
/// owners and admins only: a credit is spent. A retry after no answer reuses
/// the same request, so a credit is never spent twice.
#[utoipa::path(
    post,
    path = "/v1/inference/accounts/{id}/reset",
    tag = "inference",
    operation_id = "redeem_inference_reset",
    extensions(("x-roles" = json!(["authenticated"]))),
    params(("id" = Uuid, Path)),
    request_body = RedeemReset,
    responses(
        (status = 200, body = ResetResult),
        (status = 403, body = Problem),
        (status = 404, body = Problem),
        (status = 409, description = "The provider refused the reset", body = Problem),
        (status = 502, description = "The provider didn't answer; retry", body = Problem),
    )
)]
async fn redeem_reset(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Path(id): Path<Uuid>,
    Json(req): Json<RedeemReset>,
) -> Result<Json<ResetResult>, ApiError> {
    let (inf, db) = shared(&state)?;
    let mut account = managed(&db, user_of(&principal)?, id).await?;
    let known = |a: &Account, credit: Option<&str>| {
        let credits = stored(a).reset_credits?;
        match credit {
            None => credits.next.clone(),
            Some(c) => (credits.next.as_deref() == Some(c)
                || credits.options.iter().any(|o| o.id == c))
            .then(|| c.to_owned()),
        }
    };
    let mut credit = known(&account, req.credit.as_deref());
    if credit.is_none() {
        account = probe(&inf, &db, &account).await?;
        credit = known(&account, req.credit.as_deref());
    }
    let Some(credit) = credit else {
        return Ok(Json(ResetResult {
            outcome: ResetOutcome::NoCredit,
            account: account_view(account),
        }));
    };
    let (_, cred) = inf
        .credential(&db, &account)
        .await
        .map_err(|r| ApiError::new(r.status, r.detail))?;
    let mut conn = db.write().await?;
    let mut tx = conn.begin().await?;
    store::lock_resets(&mut tx, id).await?;
    let request = store::reset_request(&db, id, &credit).await?;
    let redeemed = match &*cred {
        Credential::Codex(t) => {
            provider_usage::codex_redeem(&inf.http, &inf.codex, t, &credit, &request).await
        }
        Credential::ClaudeOauth(t) => {
            provider_usage::claude_redeem(&inf.http, &inf.claude, t, &credit, &request).await
        }
        _ => Err(RedeemError::Settled(
            "this account can't redeem resets".into(),
        )),
    };
    if !matches!(redeemed, Err(RedeemError::Unsettled(_))) {
        store::settle_reset(&db, id).await?;
    }
    tx.commit().await?;
    let outcome = match redeemed {
        Ok(o) => o,
        Err(RedeemError::Settled(d)) => return Err(ApiError::new(StatusCode::CONFLICT, d)),
        Err(RedeemError::Unsettled(d)) => return Err(ApiError::new(StatusCode::BAD_GATEWAY, d)),
    };
    tracing::info!(account = %id, ?outcome, "redeemed a reset credit");
    // The provider's usage can lag the reset by a moment. A probe that finds
    // nothing used up ends the limit itself.
    let mut confirmed = None;
    for wait in [0, 1, 2, 4] {
        tokio::time::sleep(std::time::Duration::from_secs(wait)).await;
        let a = probe(&inf, &db, &account).await?;
        let p = stored(&a);
        if p.error.is_some() {
            continue;
        }
        let refilled = clear(&p.windows, OffsetDateTime::now_utc());
        confirmed = Some(a);
        if outcome != Redeemed::Reset || refilled {
            break;
        }
    }
    let account = match confirmed {
        Some(a) => a,
        // Refilled, as far as the provider said, though its usage can't be read.
        None if matches!(outcome, Redeemed::Reset | Redeemed::AlreadyRedeemed) => {
            store::clear_limit(&db, id, None).await?;
            store::get_account(&db, id).await?.unwrap_or(account)
        }
        None => account,
    };
    Ok(Json(ResetResult {
        outcome: match outcome {
            Redeemed::Reset => ResetOutcome::Reset,
            Redeemed::NothingToReset => ResetOutcome::NothingToReset,
            Redeemed::AlreadyRedeemed => ResetOutcome::AlreadyRedeemed,
            Redeemed::NoCredit => ResetOutcome::NoCredit,
        },
        account: account_view(account),
    }))
}
