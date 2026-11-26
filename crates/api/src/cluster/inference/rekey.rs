//! Rotating `inference/kek` (§8.7): `anastroctl cluster bundle rekey
//! --inference` sends every control-plane node the new KEK with the old one
//! beside it, then asks each `apid` for a pass here until no credential is
//! left under the old one. `apid` runs the same pass every minute while it
//! holds both ([`spawn`]). Only data keys are wrapped again: a credential's
//! version and ciphertext stay as they were, so the cache stays good.

use std::sync::Arc;
use std::time::Duration;

use anastro_api_types::Problem;
use anastro_api_types::secrets::RekeyStatus;
use anastro_db::Db;
use axum::Json;
use axum::extract::State;
use utoipa_axum::{router::OpenApiRouter, routes};
use uuid::Uuid;

use super::{Inference, inference};
use crate::{ApiError, AppState};

pub fn router() -> OpenApiRouter<AppState> {
    OpenApiRouter::new().routes(routes!(rekey_inference))
}

type Row = (Uuid, Uuid, i64, Vec<u8>);

async fn credentials(db: &Db) -> Result<Vec<Row>, ApiError> {
    let mut conn = db.read().await?;
    Ok(sqlx::query_as(
        "select c.account_id, a.org_id, c.version, c.wrapped_dek \
         from inference.credentials c join inference.accounts a on a.id = c.account_id",
    )
    .fetch_all(&mut *conn)
    .await?)
}

/// What one pass did: credentials moved under the current KEK, and those
/// still under the previous one after it.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Rekeyed {
    pub rewrapped: usize,
    pub remaining: usize,
    /// Credentials neither KEK opens: logged, and left as they are.
    pub unopenable: usize,
}

/// One pass: every credential the previous KEK wrapped, under the current.
/// Each row is swapped only if it's still the one read, so any number of
/// `apid`s can run this at once. Rows neither KEK opens are left and not
/// counted.
pub async fn run(inf: &Inference, db: &Db) -> Result<Rekeyed, ApiError> {
    let mut out = Rekeyed::default();
    if inf.kek.previous_id().is_none() {
        return Ok(out);
    }
    for (account, org, version, old) in credentials(db).await? {
        let new = match inf.kek.rewrap(org, account, version, &old) {
            Ok(Some(new)) => new,
            Ok(None) => continue,
            Err(_) => {
                tracing::warn!(%account, "an inference credential opens with neither KEK; leaving it as it is");
                out.unopenable += 1;
                continue;
            }
        };
        let mut conn = db.write().await?;
        out.rewrapped += sqlx::query(
            "update inference.credentials set wrapped_dek = $1 \
             where account_id = $2 and version = $3 and wrapped_dek = $4",
        )
        .bind(&new)
        .bind(account)
        .bind(version)
        .bind(&old)
        .execute(&mut *conn)
        .await?
        .rows_affected() as usize;
    }
    for (account, org, version, wrapped) in credentials(db).await? {
        out.remaining += usize::from(matches!(
            inf.kek.rewrap(org, account, version, &wrapped),
            Ok(Some(_))
        ));
    }
    Ok(out)
}

/// Every minute while `apid` holds the previous KEK: what a node still on
/// it wrote meanwhile.
pub fn spawn(inf: Arc<Inference>, db: Db) {
    if inf.kek.previous_id().is_none() {
        return;
    }
    tokio::spawn(async move {
        loop {
            match run(&inf, &db).await {
                Ok(r) if r.rewrapped > 0 => tracing::info!(
                    rows = r.rewrapped,
                    "sealed inference credentials again with the current KEK"
                ),
                Ok(_) => {}
                Err(e) => tracing::warn!(error = %e, "sealing inference credentials again"),
            }
            tokio::time::sleep(Duration::from_secs(60)).await;
        }
    });
}

/// Re-wrap every inference credential this node's `apid` finds under
/// `inference/kek_previous` with `inference/kek`. Safe on every node at
/// once; done when `remaining` is 0.
#[utoipa::path(
    post,
    path = "/v1/cluster/inference/rekey",
    tag = "cluster-secrets",
    operation_id = "rekey_inference",
    extensions(("x-roles" = json!(["cluster:admin"]))),
    responses(
        (status = 200, body = RekeyStatus),
        (status = 503, description = "Inference isn't on", body = Problem),
    )
)]
async fn rekey_inference(State(state): State<AppState>) -> Result<Json<RekeyStatus>, ApiError> {
    let inf = inference(&state)?;
    let db = crate::cluster::db(&state)?;
    let r = run(inf, db).await?;
    Ok(Json(RekeyStatus {
        kek: inf.kek.id(),
        previous: inf.kek.previous_id(),
        rewrapped: r.rewrapped as u64,
        remaining: r.remaining as u64,
    }))
}
