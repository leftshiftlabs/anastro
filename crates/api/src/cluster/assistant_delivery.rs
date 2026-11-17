//! Notices beyond the assistant view (docs/assistant.md §7.3): pushed to
//! its person's phones, and streamed to the desktop and web apps, which show
//! OS notifications. When each may go out (quiet hours, the hourly cap) is
//! set as it's written (`assistant.schedule_delivery`, migration 0103).

use std::convert::Infallible;
use std::time::Duration;

use anastro_api_types::Problem;
use anastro_api_types::assistant::{AssistantEvent, OrgQuery};
use axum::Extension;
use axum::extract::{Query, State};
use axum::response::sse::{Event, KeepAlive, Sse};
use futures::Stream;
use sqlx::Row as _;
use time::OffsetDateTime;
use utoipa_axum::router::OpenApiRouter;
use utoipa_axum::routes;
use uuid::Uuid;

use super::assistant::{by_id, notices, person_of, resolve, view};
use super::db;
use crate::auth::Principal;
use crate::push::{Alert, Notification, Sent};
use crate::{ApiError, AppState};

pub fn router() -> OpenApiRouter<AppState> {
    OpenApiRouter::new().routes(routes!(assistant_events))
}

/// A delivery is retried this many times, then given up on.
const ATTEMPTS: i32 = 5;

/// Push what's due to its person's phones. A send that was `attempting` when
/// an `apid` stopped goes again, marked as sent again, never silently twice.
pub(super) async fn deliver_pushes(state: &AppState) -> Result<(), ApiError> {
    let Some(apns) = state.push.as_ref() else {
        return Ok(());
    };
    let db = db(state)?;
    for _ in 0..20 {
        let mut conn = db.write().await?;
        let due = sqlx::query(
            "update assistant.deliveries d set status = 'attempting', attempts = attempts + 1, \
               next_at = now() + interval '2 minutes' \
             where d.id = (select id from assistant.deliveries where status in ('pending', 'attempting') \
               and next_at <= now() order by next_at limit 1 for update skip locked) \
             returning d.id, d.outbox_id, d.attempts",
        )
        .fetch_optional(&mut *conn)
        .await?;
        drop(conn);
        let Some(due) = due else { break };
        let id: i64 = due.get("id");
        let attempts: i32 = due.get("attempts");
        let notice = {
            let mut conn = db.read().await?;
            sqlx::query(
                "select o.title, o.body, o.kind, a.user_id from assistant.outbox o \
                 join assistant.assistants a on a.id = o.assistant_id where o.id = $1",
            )
            .bind(due.get::<Uuid, _>("outbox_id"))
            .fetch_optional(&mut *conn)
            .await?
        };
        let Some(n) = notice else {
            continue;
        };
        let user: Uuid = n.get("user_id");
        let mut title: String = n.get("title");
        if attempts > 1 {
            title.push_str(" (sent again)");
        }
        let body: String = n.get("body");
        let note = Notification {
            alert: Some(Alert {
                title: format!("Assistant: {title}"),
                body: body.chars().take(200).collect(),
                thread: None,
                link: Some("anastro://assistant".into()),
            }),
            badge: anastro_db::push::waiting(db, user).await.unwrap_or(0),
        };
        let mut delivered = false;
        for r in anastro_db::push::devices(db, user).await? {
            delivered |= apns.send_to(db, &r, &note).await == Sent::Delivered;
        }
        let mut conn = db.write().await?;
        sqlx::query(
            "update assistant.deliveries set \
               status = case when $2 then 'delivered' when attempts >= $3 then 'failed' else 'pending' end, \
               next_at = now() + make_interval(secs => 30 * attempts) where id = $1",
        )
        .bind(id)
        .bind(delivered)
        .bind(ATTEMPTS)
        .execute(&mut *conn)
        .await?;
    }
    Ok(())
}

/// Its notices as they may go out, and its status as it changes: what the
/// desktop app shows as OS notifications, and the web app follows.
#[utoipa::path(
    get, path = "/v1/assistant/events", tag = "assistant", operation_id = "assistant_events",
    extensions(("x-roles" = json!(["authenticated"]))),
    params(OrgQuery),
    responses((status = 200, description = "`notice` and `status` events as SSE"), (status = 404, body = Problem))
)]
async fn assistant_events(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Query(q): Query<OrgQuery>,
) -> Result<Sse<impl Stream<Item = Result<Event, Infallible>>>, ApiError> {
    person_of(&principal)?;
    let (a, _) = resolve(&state, &principal, q.org).await?;
    let since = OffsetDateTime::now_utc();
    let stream = futures::stream::unfold(
        (
            state,
            a.id,
            since,
            None::<serde_json::Value>,
            Vec::<Event>::new(),
        ),
        |(state, id, mut since, mut last, mut queue)| async move {
            loop {
                if let Some(e) = queue.pop() {
                    return Some((Ok(e), (state, id, since, last, queue)));
                }
                // Gone (turned off) ends the stream.
                let Ok(Some(a)) = by_id(&state, id).await else {
                    return None;
                };
                let status = serde_json::to_value(view(&a)).unwrap_or_default();
                let mut fresh = Vec::new();
                if let Ok(db) = db(&state)
                    && let Ok(mut conn) = db.read().await
                {
                    let due: Vec<(Uuid, OffsetDateTime)> = sqlx::query_as(
                        "select id, deliver_after from assistant.outbox where assistant_id = $1 \
                           and deliver_after > $2 and deliver_after <= now() order by deliver_after",
                    )
                    .bind(id)
                    .bind(since)
                    .fetch_all(&mut *conn)
                    .await
                    .unwrap_or_default();
                    drop(conn);
                    if let Some(newest) = due.last().map(|d| d.1) {
                        since = newest;
                        let all = notices(&state, id, 100).await.unwrap_or_default();
                        for (nid, _) in &due {
                            if let Some(n) = all.iter().find(|n| n.id == *nid) {
                                fresh.push(n.clone());
                            }
                        }
                    }
                }
                // Newest last out of `queue`, which pops from the end.
                for n in fresh.into_iter().rev() {
                    let data = serde_json::to_string(&AssistantEvent::Notice { notice: n })
                        .unwrap_or_default();
                    queue.push(Event::default().event("notice").data(data));
                }
                let changed = last.as_ref().is_none_or(|l| {
                    ["status", "unread", "urgent", "active_run"]
                        .iter()
                        .any(|k| l[k] != status[k])
                });
                if changed {
                    last = Some(status.clone());
                    let assistant = Box::new(view(&a));
                    let data = serde_json::to_string(&AssistantEvent::Status { assistant })
                        .unwrap_or_default();
                    queue.insert(0, Event::default().event("status").data(data));
                }
                if queue.is_empty() {
                    tokio::time::sleep(Duration::from_secs(2)).await;
                }
            }
        },
    );
    Ok(Sse::new(stream).keep_alive(KeepAlive::default()))
}
