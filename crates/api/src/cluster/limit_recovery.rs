//! Durable reset timers. Every apid may sweep; row locks and a stable Pi
//! request ID make delivery safe across control-plane restarts and failover.
use anastro_api_types::threads::{Thread, UpdateLimitRecovery};
use anastro_db::threads as store;
use axum::{
    Extension, Json,
    extract::{Path, State},
    http::StatusCode,
};
use time::OffsetDateTime;
use utoipa_axum::{router::OpenApiRouter, routes};
use uuid::Uuid;

use super::{db, threads};
use crate::{ApiError, AppState, auth::Principal};

pub fn router() -> OpenApiRouter<AppState> {
    OpenApiRouter::new().routes(routes!(update_limit_recovery))
}

#[utoipa::path(
    patch, path = "/v1/threads/{id}/limit-recovery", tag = "threads",
    operation_id = "update_limit_recovery",
    extensions(
        ("x-roles" = json!(["project:editor"])),
        ("x-resource" = json!({ "kind": "thread", "path": "id" })),
    ),
    params(("id" = Uuid, Path)), request_body = UpdateLimitRecovery,
    responses((status = 200, body = Thread), (status = 404, body = anastro_api_types::Problem),
        (status = 409, description = "This usage limit is no longer current", body = anastro_api_types::Problem))
)]
async fn update_limit_recovery(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Path(id): Path<Uuid>,
    Json(req): Json<UpdateLimitRecovery>,
) -> Result<Json<Thread>, ApiError> {
    let (_, user) = threads::thread_for(&state, &principal, id).await?;
    let db = db(&state)?;
    let mut conn = db.write().await?;
    let mut tx = conn.begin().await?;
    let row: Option<(OffsetDateTime,)> = sqlx::query_as(
        "select r.reset_at from threads.limit_recovery r \
         join threads.threads t on t.id = r.thread_id join pi.threads p on p.thread_id = t.id \
         where r.thread_id = $1 and r.id = $2 and t.archived_at is null and p.status = 'failed' \
           and p.conversation_id = r.conversation_id and p.model = r.model and not p.clear_pending \
           and r.reset_at > r.detected_at \
           and (not $3 or r.reset_at > now()) for update of r",
    )
    .bind(id)
    .bind(req.id)
    .bind(req.snooze == Some(true) || req.auto_resume == Some(true))
    .fetch_optional(&mut *tx)
    .await?;
    let Some((reset_at,)) = row else {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "this usage limit is no longer current; refresh the thread",
        ));
    };
    if let Some(resume) = req.auto_resume {
        sqlx::query(
            "update threads.limit_recovery r set auto_resume = $2, armed_by = $3, \
             armed_entry = (select max(id) from pi.entries e join pi.threads p on p.session_id = e.session_id \
                and p.conversation_id = e.conversation_id where p.thread_id = r.thread_id), retry_after = now() \
             where r.thread_id = $1",
        ).bind(id).bind(resume).bind(user).execute(&mut *tx).await?;
    }
    if let Some(snooze) = req.snooze {
        sqlx::query(
            "insert into threads.thread_user_state (user_id, thread_id, snoozed_until) values ($1, $2, $3) \
             on conflict (user_id, thread_id) do update set snoozed_until = excluded.snoozed_until, \
             settled_at = case when $4 then null else threads.thread_user_state.settled_at end",
        ).bind(user).bind(id).bind(snooze.then_some(reset_at)).bind(snooze).execute(&mut *tx).await?;
    }
    anastro_db::emit_event(&mut *tx, "thread.limit_recovery", &format!("thread:{id}"),
        serde_json::json!({"by": user, "id": req.id, "auto_resume": req.auto_resume, "snooze": req.snooze})).await?;
    tx.commit().await?;
    let t = store::get(db, id).await?.expect("still there");
    let mine = store::user_states(db, user, &[id])
        .await?
        .pop()
        .unwrap_or_else(|| store::UserState::none(id));
    Ok(Json(threads::with_state(threads::thread(&t, None), &mine)))
}

pub async fn deliver_due(state: &AppState) -> Result<(), ApiError> {
    let db = db(state)?;
    // Release stale timers, including ones settled by the person who armed them.
    let mut conn = db.write().await?;
    sqlx::query(
        "delete from threads.limit_recovery r using threads.threads t, pi.threads p \
         where r.thread_id = t.id and p.thread_id = t.id and \
           (t.archived_at is not null or p.conversation_id <> r.conversation_id or p.model <> r.model \
            or p.clear_pending or (r.auto_resume and r.armed_entry is distinct from \
              (select max(e.id) from pi.entries e where e.session_id = p.session_id and e.conversation_id = p.conversation_id)) \
            or (r.auto_resume and \
              (p.status not in ('failed', 'running') or exists (select 1 from threads.thread_user_state s \
               where s.thread_id = t.id and s.user_id = r.armed_by and s.settled_at is not null \
                 and s.settled_at >= p.updated_at))))",
    ).execute(&mut *conn).await?;
    drop(conn);
    for _ in 0..32 {
        let mut conn = db.write().await?;
        let mut tx = conn.begin().await?;
        let candidate: Option<(Uuid, Uuid, i64, i64, Uuid)> = sqlx::query_as(
            "select r.thread_id, r.id, r.conversation_id, r.armed_entry, r.armed_by \
             from threads.limit_recovery r join pi.threads p on p.thread_id = r.thread_id \
             where r.auto_resume and r.reset_at <= now() and r.retry_after <= now() \
               and p.status = 'failed' and not p.clear_pending \
               and r.conversation_id = p.conversation_id and r.model = p.model \
               and r.armed_entry = (select max(e.id) from pi.entries e where e.session_id = p.session_id \
                  and e.conversation_id = p.conversation_id) \
               and not exists (select 1 from threads.thread_user_state s where s.thread_id = r.thread_id \
                  and s.user_id = r.armed_by and s.snoozed_until > now()) \
             order by r.reset_at limit 1 for update of r skip locked",
        ).fetch_optional(&mut *tx).await?;
        let Some((thread, recovery, conversation, entry, user)) = candidate else {
            break;
        };
        // Membership and acting-as credentials are checked again at delivery.
        let may_edit = store::project_role(
            db,
            user,
            store::get(db, thread)
                .await?
                .expect("locked thread")
                .project_id,
        )
        .await?
        .is_some_and(|r| r >= store::ProjectRole::Editor);
        let result = if may_edit {
            tokio::time::timeout(
                std::time::Duration::from_secs(20),
                threads::resume_limit(state, thread, recovery, conversation, entry),
            )
            .await
            .unwrap_or_else(|_| {
                Err(ApiError::new(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "the agents sidecar did not answer",
                ))
            })
        } else {
            Err(ApiError::new(
                StatusCode::CONFLICT,
                "the person who armed recovery can no longer edit this thread",
            ))
        };
        match result {
            Ok(()) => {
                sqlx::query("delete from threads.limit_recovery where thread_id = $1 and id = $2")
                    .bind(thread)
                    .bind(recovery)
                    .execute(&mut *tx)
                    .await?;
            }
            Err(e) if e.status == StatusCode::CONFLICT || e.status == StatusCode::NOT_FOUND => {
                sqlx::query("update threads.limit_recovery set auto_resume = false where thread_id = $1 and id = $2")
                    .bind(thread).bind(recovery).execute(&mut *tx).await?;
            }
            Err(e) => {
                tracing::warn!(%thread, error = %e, "resuming a usage-limited thread");
                sqlx::query("update threads.limit_recovery set retry_after = now() + interval '30 seconds' where thread_id = $1")
                    .bind(thread).execute(&mut *tx).await?;
            }
        }
        tx.commit().await?;
    }
    Ok(())
}

pub fn spawn(state: AppState) {
    if state.db.is_none() || state.agents.is_none() {
        return;
    }
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(std::time::Duration::from_secs(2));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tick.tick().await;
            if let Err(e) = deliver_due(&state).await {
                tracing::warn!(error = %e, "checking usage-limit recovery");
            }
        }
    });
}
