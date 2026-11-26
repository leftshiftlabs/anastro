//! Rotating `integrations/kek` and `onepassword/kek` (§8.7): `anastroctl
//! cluster bundle rekey --integrations | --onepassword` sends every
//! control-plane node the new key with the old one beside it, then asks each
//! `apid` for a pass here until none is left under the old one. `apid` runs
//! the same pass every minute while it holds both ([`super::spawn`]).

use anastro_api_types::Problem;
use anastro_api_types::secrets::RekeyStatus;
use axum::Json;
use axum::extract::State;
use utoipa_axum::{router::OpenApiRouter, routes};

use super::{integrations, op_error, rewrap};
use crate::{ApiError, AppState};

pub fn router() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(rekey_integrations))
        .routes(routes!(rekey_onepassword))
}

/// Re-wrap every integration value this node's `apid` finds under
/// `integrations/kek_previous` with `integrations/kek`. Safe on every node
/// at once; done when `remaining` is 0.
#[utoipa::path(
    post,
    path = "/v1/cluster/integrations/rekey",
    tag = "cluster-secrets",
    operation_id = "rekey_integrations",
    extensions(("x-roles" = json!(["cluster:admin"]))),
    responses(
        (status = 200, body = RekeyStatus),
        (status = 503, description = "Integrations aren't on", body = Problem),
    )
)]
async fn rekey_integrations(State(state): State<AppState>) -> Result<Json<RekeyStatus>, ApiError> {
    let (i, db) = integrations(&state)?;
    let sealing = i.check_org_sealing(db).await?;
    let r = rewrap::run_rows(i, db, sealing).await?;
    Ok(Json(RekeyStatus {
        kek: i.kek.id().to_owned(),
        previous: i.kek.previous_id().map(str::to_owned),
        rewrapped: r.from_previous as u64,
        remaining: rewrap::rows_remaining(i, db).await? as u64,
    }))
}

/// Re-wrap every 1Password service account token under
/// `onepassword/kek_previous` with `onepassword/kek`, by this node's `opd`.
/// Safe on every node at once; done when `remaining` is 0.
#[utoipa::path(
    post,
    path = "/v1/cluster/integrations/onepassword/rekey",
    tag = "cluster-secrets",
    operation_id = "rekey_onepassword",
    extensions(("x-roles" = json!(["cluster:admin"]))),
    responses(
        (status = 200, body = RekeyStatus),
        (status = 503, description = "1Password isn't on", body = Problem),
    )
)]
async fn rekey_onepassword(State(state): State<AppState>) -> Result<Json<RekeyStatus>, ApiError> {
    let (i, db) = integrations(&state)?;
    let keys = i.opd()?.keys().await.map_err(op_error)?;
    let sealing = i.check_org_sealing(db).await?;
    let r = rewrap::run_tokens(i, db, sealing).await?;
    Ok(Json(RekeyStatus {
        kek: keys.kek,
        previous: keys.previous,
        rewrapped: r.from_previous as u64,
        remaining: rewrap::tokens_remaining(i, db).await? as u64,
    }))
}
