//! Board notices (docs/board-automation.md §7): reviews waiting, changes
//! requested, steps failed or blocked, triggers and sources failing. Each is
//! kept in `boards.notices` once per person and what it's about, unless they
//! turned its kind off; the UI hears of it on the live stream (and shows a
//! toast or a desktop notification), and the board worker pushes it to
//! their phones.

use anastro_api_types::Problem;
use anastro_api_types::boards::{BoardNotice, BoardNoticeSettings};
use anastro_db::notices::{self as store, NewNotice};
use anastro_db::sources::Source;
use anastro_db::triggers::Trigger;
use axum::extract::{Query, State};
use axum::{Extension, Json};
use serde::Deserialize;
use time::OffsetDateTime;
use utoipa::IntoParams;
use utoipa_axum::{router::OpenApiRouter, routes};
use uuid::Uuid;

use super::{db, threads};
use crate::auth::Principal;
use crate::push::{Alert, Notification, Sent};
use crate::{ApiError, AppState};

pub fn router() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(list_board_notices))
        .routes(routes!(
            get_board_notice_settings,
            set_board_notice_settings
        ))
}

#[derive(Debug, Deserialize, IntoParams)]
struct NoticesQuery {
    /// Only this org's.
    org: Option<Uuid>,
}

fn body(n: store::Notice) -> BoardNotice {
    BoardNotice {
        id: n.id,
        kind: n.kind,
        title: n.title,
        body: n.body,
        link: n.link,
        project: n.project_id,
        card: n.card_id,
        created_at: n.created_at,
    }
}

/// Your board notices of the last 30 days, newest first.
#[utoipa::path(
    get,
    path = "/v1/board-notices",
    tag = "boards",
    operation_id = "list_board_notices",
    extensions(("x-roles" = json!(["authenticated"]))),
    params(NoticesQuery),
    responses((status = 200, body = Vec<BoardNotice>), (status = 403, body = Problem))
)]
async fn list_board_notices(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Query(q): Query<NoticesQuery>,
) -> Result<Json<Vec<BoardNotice>>, ApiError> {
    let user = threads::person(&principal)?;
    Ok(Json(
        store::list(db(&state)?, user, q.org, 50)
            .await?
            .into_iter()
            .map(body)
            .collect(),
    ))
}

async fn settings_body(state: &AppState, user: Uuid) -> Result<BoardNoticeSettings, ApiError> {
    let s = store::settings(db(state)?, user).await?;
    let get = |k: &str| s.get(k).copied();
    Ok(BoardNoticeSettings {
        review: get("review"),
        review_any: get("review_any"),
        changes: get("changes"),
        step: get("step"),
        trigger: get("trigger"),
        source: get("source"),
    })
}

/// Which board notices you hear.
#[utoipa::path(
    get,
    path = "/v1/board-notices/settings",
    tag = "boards",
    operation_id = "get_board_notice_settings",
    extensions(("x-roles" = json!(["authenticated"]))),
    responses((status = 200, body = BoardNoticeSettings), (status = 403, body = Problem))
)]
async fn get_board_notice_settings(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
) -> Result<Json<BoardNoticeSettings>, ApiError> {
    let user = threads::person(&principal)?;
    Ok(Json(settings_body(&state, user).await?))
}

#[utoipa::path(
    patch,
    path = "/v1/board-notices/settings",
    tag = "boards",
    operation_id = "set_board_notice_settings",
    extensions(("x-roles" = json!(["authenticated"]))),
    request_body = BoardNoticeSettings,
    responses((status = 200, body = BoardNoticeSettings), (status = 403, body = Problem))
)]
async fn set_board_notice_settings(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Json(req): Json<BoardNoticeSettings>,
) -> Result<Json<BoardNoticeSettings>, ApiError> {
    let user = threads::person(&principal)?;
    let db = db(&state)?;
    for (kind, on) in [
        ("review", req.review),
        ("review_any", req.review_any),
        ("changes", req.changes),
        ("step", req.step),
        ("trigger", req.trigger),
        ("source", req.source),
    ] {
        if let Some(on) = on {
            store::set_setting(db, user, kind, on).await?;
        }
    }
    Ok(Json(settings_body(&state, user).await?))
}

/// When, as part of what it's about, so a notice of a new incident is new.
fn now_key() -> i64 {
    OffsetDateTime::now_utc().unix_timestamp()
}

async fn tell(state: &AppState, n: NewNotice<'_>) {
    let Ok(db) = db(state) else {
        return;
    };
    if let Err(e) = store::add(db, n).await {
        tracing::warn!(error = %e, "keeping a board notice");
    }
}

fn settings_link(project: Uuid) -> String {
    format!("/projects/{project}/settings")
}

/// A source stopped syncing: its creator hears, once per time it does.
pub async fn source_failed(state: &AppState, s: &Source, error: &str) {
    let (Some(by), Ok(db)) = (s.created_by, db(state)) else {
        return;
    };
    let Ok(Some(project)) = anastro_db::boards::project_of(db, s.board_id).await else {
        return;
    };
    let link = format!("/projects/{project}/boards/{}", s.board_id);
    let dedupe = format!("source_failed:{}:{}", s.id, now_key());
    tell(
        state,
        NewNotice {
            user: by,
            project,
            kind: "source_failed",
            title: "A board source stopped syncing",
            body: error,
            link: &link,
            card: None,
            dedupe: &dedupe,
        },
    )
    .await;
}

/// A trigger's run failed, `streak` in a row: its creator hears of the first.
pub async fn trigger_failed(state: &AppState, t: &Trigger, error: &str, streak: i32) {
    let Some(by) = t.created_by.filter(|_| streak == 1) else {
        return;
    };
    let title = format!("Trigger {} failed", t.name);
    let dedupe = format!("trigger_failed:{}:{}", t.id, now_key());
    tell(
        state,
        NewNotice {
            user: by,
            project: t.project_id,
            kind: "trigger_failed",
            title: &title,
            body: error,
            link: &settings_link(t.project_id),
            card: None,
            dedupe: &dedupe,
        },
    )
    .await;
}

/// A trigger was skipped five times in a row: its creator hears.
pub async fn trigger_skipped(state: &AppState, t: &Trigger) {
    let Some(by) = t.created_by else {
        return;
    };
    let title = format!("Trigger {} keeps being skipped", t.name);
    let body = format!(
        "Five firings in a row found {} of its runs still at work.",
        t.max_running
    );
    let dedupe = format!("trigger_skipped:{}:{}", t.id, now_key());
    tell(
        state,
        NewNotice {
            user: by,
            project: t.project_id,
            kind: "trigger_skipped",
            title: &title,
            body: &body,
            link: &settings_link(t.project_id),
            card: None,
            dedupe: &dedupe,
        },
    )
    .await;
}

/// A trigger turned itself off, its creator unable to run it: the project's
/// owners hear, and its creator.
pub async fn trigger_disabled(state: &AppState, t: &Trigger) {
    let Ok(db) = db(state) else {
        return;
    };
    let mut who = store::project_owners(db, t.project_id)
        .await
        .unwrap_or_default();
    if let Some(by) = t.created_by
        && !who.contains(&by)
    {
        who.push(by);
    }
    let title = format!("Trigger {} turned off", t.name);
    let body = "Its creator can't edit the project any more. Someone who can takes it over and turns it back on.";
    let dedupe = format!("trigger_disabled:{}:{}", t.id, now_key());
    for user in who {
        tell(
            state,
            NewNotice {
                user,
                project: t.project_id,
                kind: "trigger_disabled",
                title: &title,
                body,
                link: &settings_link(t.project_id),
                card: None,
                dedupe: &dedupe,
            },
        )
        .await;
    }
}

/// A card's agent said it can't finish its step: whoever moved it in hears.
pub async fn card_blocked(state: &AppState, card: &anastro_db::boards::Card, reason: &str) {
    let (Some(by), Ok(db)) = (card.entered_by.or(card.created_by), db(state)) else {
        return;
    };
    let Ok(Some(project)) = anastro_db::boards::project_of(db, card.board_id).await else {
        return;
    };
    let link = format!("/projects/{project}/boards/{}", card.board_id);
    let title = format!("Blocked: {}", card.title);
    let dedupe = format!("blocked:{}:{}", card.id, now_key());
    tell(
        state,
        NewNotice {
            user: by,
            project,
            kind: "blocked",
            title: &title,
            body: reason,
            link: &link,
            card: Some(card.id),
            dedupe: &dedupe,
        },
    )
    .await;
}

/// The board worker's notices: those boards' state calls for, and phones told.
pub async fn run(state: &AppState) -> Result<(), ApiError> {
    let db = db(state)?;
    store::scan(db).await?;
    let Some(apns) = state.push.as_ref() else {
        return Ok(());
    };
    for _ in 0..20 {
        let Some(n) = store::take_unpushed(db).await? else {
            break;
        };
        let note = Notification {
            alert: Some(Alert {
                title: n.title.clone(),
                body: if n.body.is_empty() {
                    n.title.clone()
                } else {
                    n.body.chars().take(200).collect()
                },
                thread: None,
                link: Some(format!("anastro:/{}", n.link)),
            }),
            badge: anastro_db::push::waiting(db, n.user_id).await.unwrap_or(0),
        };
        for r in anastro_db::push::devices(db, n.user_id).await? {
            if let Sent::Failed(why) = apns.send_to(db, &r, &note).await {
                tracing::info!(notice = %n.id, why, "pushing a board notice");
            }
        }
    }
    Ok(())
}
