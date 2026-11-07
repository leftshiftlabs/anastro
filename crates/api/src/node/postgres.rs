use anastro_api_types::{
    PostgresMember, PostgresMode, PostgresStatus, Problem, Switchover, SwitchoverResult,
};
use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use serde_json::{Value, json};
use utoipa_axum::{router::OpenApiRouter, routes};

use super::NodeState;
use crate::ApiError;

/// How this node runs Postgres (§6.1).
#[derive(Debug, Clone)]
pub enum Postgres {
    /// Plain Postgres in this unit; nothing to switch over to.
    Single { unit: String },
    /// Patroni's REST API on this node, e.g. `http://10.10.0.11:8008`.
    Patroni { url: String, http: reqwest::Client },
}

pub fn router() -> OpenApiRouter<NodeState> {
    OpenApiRouter::new()
        .routes(routes!(postgres_status))
        .routes(routes!(postgres_switchover))
        .merge(super::pg_upgrade::router())
}

/// Every member as this node's Patroni sees it.
#[utoipa::path(
    get,
    path = "/v1/postgres",
    tag = "postgres",
    operation_id = "postgres_status",
    extensions(("x-roles" = json!(["cluster:viewer"]))),
    responses(
        (status = 200, body = PostgresStatus),
        (status = 503, description = "Patroni isn't answering", body = Problem),
    )
)]
async fn postgres_status(State(state): State<NodeState>) -> Result<Json<PostgresStatus>, ApiError> {
    Ok(Json(match &state.postgres {
        Postgres::Single { unit } => {
            let s = super::system::show("postgres", unit).await?;
            PostgresStatus {
                mode: PostgresMode::Single,
                members: vec![PostgresMember {
                    name: state.node.clone(),
                    role: "primary".into(),
                    state: if s.active_state == "active" {
                        "running".into()
                    } else {
                        s.active_state
                    },
                    timeline: None,
                    lag_bytes: None,
                }],
            }
        }
        Postgres::Patroni { url, http } => PostgresStatus {
            mode: PostgresMode::Ha,
            members: members(&cluster(url, http).await?),
        },
    }))
}

/// Planned switchover: hand the primary role to another member with no lost
/// writes. Patroni refuses unless the target is a healthy, caught-up standby.
#[utoipa::path(
    post,
    path = "/v1/postgres/switchover",
    tag = "postgres",
    operation_id = "postgres_switchover",
    extensions(("x-roles" = json!(["cluster:operator"]))),
    request_body = Switchover,
    responses(
        (status = 200, body = SwitchoverResult),
        (status = 409, description = "Single mode, or Patroni refused", body = Problem),
        (status = 503, description = "Patroni isn't answering", body = Problem),
    )
)]
async fn postgres_switchover(
    State(state): State<NodeState>,
    Json(req): Json<Switchover>,
) -> Result<Json<SwitchoverResult>, ApiError> {
    let Postgres::Patroni { url, http } = &state.postgres else {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "this cluster runs a single Postgres; there's nothing to switch over to",
        ));
    };
    let before = members(&cluster(url, http).await?);
    let leader = before
        .iter()
        .find(|m| m.role == "leader")
        .map(|m| m.name.clone())
        .ok_or_else(|| ApiError::new(StatusCode::CONFLICT, "the cluster has no leader"))?;
    if let Some(target) = &req.target {
        if *target == leader {
            return Err(ApiError::new(
                StatusCode::CONFLICT,
                format!("{target} is already the leader"),
            ));
        }
        if !before.iter().any(|m| &m.name == target) {
            return Err(ApiError::new(
                StatusCode::NOT_FOUND,
                format!("no member {target:?}"),
            ));
        }
    }
    let to = switchover(url, http, &leader, req.target.as_deref()).await?;
    Ok(Json(SwitchoverResult { from: leader, to }))
}

/// Ask Patroni to move the primary off `leader`, and wait for the new one.
pub(super) async fn switchover(
    url: &str,
    http: &reqwest::Client,
    leader: &str,
    target: Option<&str>,
) -> Result<Option<String>, ApiError> {
    let mut body = json!({ "leader": leader });
    if let Some(target) = target {
        body["candidate"] = json!(target);
    }
    tracing::info!(from = leader, to = ?target, "switchover");
    let resp = http
        .post(format!("{url}/switchover"))
        .json(&body)
        .send()
        .await
        .map_err(unavailable)?;
    let status = resp.status();
    let text = resp.text().await.unwrap_or_default();
    if !status.is_success() {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            format!("Patroni: {}", text.trim()),
        ));
    }
    // The new primary takes the leader key a moment after Patroni answers.
    for _ in 0..30 {
        let to = cluster(url, http)
            .await
            .ok()
            .and_then(|c| members(&c).into_iter().find(|m| m.role == "leader"))
            .map(|m| m.name)
            .filter(|name| name != leader);
        if to.is_some() {
            return Ok(to);
        }
        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
    }
    Ok(None)
}

pub(super) async fn cluster(url: &str, http: &reqwest::Client) -> Result<Value, ApiError> {
    http.get(format!("{url}/cluster"))
        .send()
        .await
        .and_then(|r| r.error_for_status())
        .map_err(unavailable)?
        .json()
        .await
        .map_err(unavailable)
}

pub(super) fn members(cluster: &Value) -> Vec<PostgresMember> {
    cluster["members"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|m| PostgresMember {
            name: m["name"].as_str().unwrap_or_default().to_owned(),
            role: m["role"].as_str().unwrap_or_default().to_owned(),
            state: m["state"].as_str().unwrap_or_default().to_owned(),
            timeline: m["timeline"].as_u64(),
            // "unknown" when Patroni can't tell.
            lag_bytes: m["lag"].as_u64(),
        })
        .collect()
}

pub(super) fn unavailable(e: reqwest::Error) -> ApiError {
    tracing::warn!(error = %e, "patroni");
    ApiError::new(
        StatusCode::SERVICE_UNAVAILABLE,
        format!("Patroni isn't answering: {e}"),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_patroni_members() {
        let c = json!({"members": [
            {"name": "cp1", "role": "leader", "state": "running", "timeline": 3},
            {"name": "cp2", "role": "sync_standby", "state": "streaming", "timeline": 3, "lag": 0},
            {"name": "cp3", "role": "replica", "state": "starting", "lag": "unknown"},
        ]});
        let m = members(&c);
        assert_eq!(m.len(), 3);
        assert_eq!((m[0].role.as_str(), m[0].timeline), ("leader", Some(3)));
        assert_eq!(m[1].lag_bytes, Some(0));
        assert_eq!((m[2].lag_bytes, m[2].timeline), (None, None));
    }
}
