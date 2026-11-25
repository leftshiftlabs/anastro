//! Machine tokens on `anastro/agent/1` (§17.4): the host agent of the host a
//! machine is placed on asks for the machine's token at each boot, and
//! forwards the gateway requests programs in the machine make, which reach
//! it through the guest agent's loopback listener and vsock. Only the
//! gateway's own endpoints are reachable that way, and only with a machine
//! token for that machine.

use std::time::Duration;

use anastro_agent_proto::secrets::{InferenceTokenRequest, MachineInference, gateway_path};
use anastro_db::inference as store;
use anastro_iroh_transport::Peer;
use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, Path, State};
use axum::http::{HeaderMap, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use axum::{Extension, Json};
use utoipa_axum::{router::OpenApiRouter, routes};
use uuid::Uuid;

use super::{MachineGrant, gateway};
use crate::cluster::integrations::placed;
use crate::{ApiError, AppState};

/// How long a machine token lives. Spin-down, detach and the rest revoke it
/// sooner (§18.4); the host agent gets a new one before this runs out.
pub const MACHINE_TOKEN_TTL: time::Duration = time::Duration::hours(1);

pub fn router() -> OpenApiRouter<AppState> {
    OpenApiRouter::new().routes(routes!(token)).merge(
        OpenApiRouter::new()
            .routes(routes!(inference_get, inference_post))
            .layer(DefaultBodyLimit::max(64 << 20)),
    )
}

crate::agent::agent_operation!(
    inference_get,
    get,
    "/v1/agent/machines/{id}/inference/{*rest}",
    "agent_inference_get",
    forward
);
crate::agent::agent_operation!(
    inference_post,
    post,
    "/v1/agent/machines/{id}/inference/{*rest}",
    "agent_inference_post",
    forward
);

fn none(reason: impl Into<String>, recheck_secs: u64) -> Json<MachineInference> {
    Json(MachineInference {
        token: None,
        expires_at: None,
        reason: Some(reason.into()),
        recheck_secs,
    })
}

/// A machine token for the machine, bound to it and its acting-as user
/// (the attached thread's, else its owner), when the cluster and its project
/// allow them; else why not.
#[utoipa::path(
    post,
    path = "/v1/agent/machines/{id}/inference-token",
    tag = "agent",
    operation_id = "agent_inference_token",
    request_body(content_type = "application/json", description = "agent-proto's `secrets::InferenceTokenRequest`"),
    extensions(("x-roles" = json!(["agent"]))),
    responses((status = 200, description = "The token, or why there is none"), (status = 404, body = anastro_api_types::Problem))
)]
async fn token(
    State(state): State<AppState>,
    Extension(principal): Extension<crate::auth::Principal>,
    peer: Option<Extension<Peer>>,
    Path(id): Path<Uuid>,
    Json(req): Json<InferenceTokenRequest>,
) -> Result<Json<MachineInference>, ApiError> {
    placed(&state, peer, id).await?;
    let Some(inf) = state.inference.as_ref() else {
        return Ok(none("inference isn't enabled on this cluster", 300));
    };
    if !inf.machine_tokens_allowed() {
        return Ok(none(
            "this cluster doesn't allow machine tokens (inference.policy.allow_machine_tokens)",
            300,
        ));
    }
    let db = crate::cluster::db(&state)?;
    for _ in 0..3 {
        let ctx = store::machine_token_context(db, id)
            .await?
            .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "no such machine"))?;
        if !ctx.opted_in {
            return Ok(none(
                "the machine's project doesn't let its machines use the gateway \
                 (`anastroctl project set --project <project> --machine-tokens true`)",
                30,
            ));
        }
        if ctx.desired_state != "running" {
            return Ok(none("the machine is stopping", 30));
        }
        if !ctx.acting_as_user {
            return Ok(none(
                "the machine acts as a service account: machine tokens are for machines a thread or a person uses",
                300,
            ));
        }
        if anastro_db::integrations::project_rank(db, ctx.acting_as, ctx.project).await? < 2 {
            return Ok(none(
                "the machine's user isn't an editor of its project",
                30,
            ));
        }
        // Tokens carry whole seconds, and one is revoked when its machine's
        // `revoked_before` is later than its issue: one minted in the same
        // second as a revocation waits for the next.
        let issued_at = ctx.now.replace_nanosecond(0).expect("zero is a nanosecond");
        if ctx.revoked_before.is_some_and(|r| r > issued_at) {
            let wait = issued_at + time::Duration::seconds(1) - ctx.now;
            tokio::time::sleep(
                Duration::try_from(wait).unwrap_or_default() + Duration::from_millis(5),
            )
            .await;
            continue;
        }
        let expires_at = issued_at + MACHINE_TOKEN_TTL;
        let token = inf.mint_machine_token(MachineGrant {
            org: ctx.org,
            project: ctx.project,
            machine: id,
            thread: ctx.thread,
            acting_as: ctx.acting_as,
            accounts: Vec::new(),
            issued_at,
            expires_at,
        });
        tracing::info!(machine = %id, acting_as = %ctx.acting_as, boot = %req.boot, "minted a machine token");
        if token.is_some() {
            let mut conn = db.write().await?;
            anastro_db::emit_event(
                &mut *conn,
                "machine.token_minted",
                &format!("machine:{id}"),
                serde_json::json!({
                    "org": ctx.org,
                    "project": ctx.project,
                    "machine": id,
                    "thread": ctx.thread,
                    "acting_as": ctx.acting_as,
                    "expires_at": expires_at,
                    "by": principal.subject(),
                }),
            )
            .await?;
        }
        return Ok(Json(MachineInference {
            token,
            expires_at: Some(expires_at),
            reason: None,
            recheck_secs: 300,
        }));
    }
    Err(ApiError::new(
        StatusCode::SERVICE_UNAVAILABLE,
        "the machine's tokens keep being revoked; ask again",
    ))
}

/// A gateway request from inside the machine: `rest` is its path under
/// `/v1/inference/`. Anything else is refused here, before the gateway.
async fn forward(
    State(state): State<AppState>,
    peer: Option<Extension<Peer>>,
    Path((id, rest)): Path<(Uuid, String)>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    if let Err(e) = placed(&state, peer, id).await {
        return e.into_response();
    }
    if !gateway_path(method.as_str(), &rest) {
        return ApiError::new(
            StatusCode::NOT_FOUND,
            "only the inference gateway's endpoints are reachable from a machine",
        )
        .into_response();
    }
    gateway::for_machine(&state, id, &method, &rest, &uri, &headers, body).await
}
