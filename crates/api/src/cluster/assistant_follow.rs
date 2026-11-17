//! Follow-ups its person asked for (docs/assistant.md §4.4, §6.4): grants
//! they confirm, watches on threads and pull requests, and the changes to
//! their instructions the assistant may only propose (D4).

use anastro_api_types::Problem;
use anastro_api_types::assistant::{
    Grant, OrgQuery, Proposal, Propose, RequestGrant, SetWatch, Watch,
};
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::{Extension, Json};
use serde_json::json;
use sqlx::Row as _;
use time::OffsetDateTime;
use utoipa_axum::router::OpenApiRouter;
use utoipa_axum::routes;
use uuid::Uuid;

use super::assistant::{Caller, Row, bad, forbidden, insert_timer, person_of, put, resolve};
use super::db;
use crate::auth::Principal;
use crate::{ApiError, AppState};

pub fn router() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(list_grants, request_grant))
        .routes(routes!(confirm_grant))
        .routes(routes!(revoke_grant))
        .routes(routes!(list_watches, set_watch))
        .routes(routes!(cancel_watch))
        .routes(routes!(list_proposals, propose))
        .routes(routes!(decide_proposal))
}

const ACTIONS: [&str; 3] = ["create_thread", "send_message", "steer_thread"];
const EVENTS: [&str; 8] = [
    "finished", "failed", "waiting", "review", "comment", "checks", "merged", "closed",
];
const MAX_WATCHES: i64 = 50;
const MAX_DAYS: i64 = 14;

fn days(d: Option<i64>) -> Result<time::Duration, ApiError> {
    let d = d.unwrap_or(7);
    if !(1..=MAX_DAYS).contains(&d) {
        return Err(bad(format!("days: 1 to {MAX_DAYS}")));
    }
    Ok(time::Duration::days(d))
}

/// `thread:<id>`, `pr:<owner>/<repo>#<n>`, or `project:<id>` of its projects.
fn valid_subject(a: &Row, s: &str, projects_too: bool) -> bool {
    if let Some(t) = s.strip_prefix("thread:") {
        return t.parse::<Uuid>().is_ok();
    }
    if let Some(p) = s.strip_prefix("project:") {
        return projects_too && p.parse::<Uuid>().is_ok_and(|p| a.projects.contains(&p));
    }
    s.strip_prefix("pr:")
        .and_then(|r| r.split_once('#'))
        .is_some_and(|(repo, n)| repo.contains('/') && n.parse::<u64>().is_ok())
}

/// A thread subject is one in its projects (§6.2).
async fn reachable(state: &AppState, a: &Row, s: &str) -> Result<bool, ApiError> {
    let Some(t) = s
        .strip_prefix("thread:")
        .and_then(|t| t.parse::<Uuid>().ok())
    else {
        return Ok(true);
    };
    let mut conn = db(state)?.read().await?;
    let project: Option<Uuid> = sqlx::query_scalar(
        "select project_id from threads.threads where id = $1 and kind = 'thread'",
    )
    .bind(t)
    .fetch_optional(&mut *conn)
    .await?;
    Ok(project.is_some_and(|p| a.projects.contains(&p)))
}

fn grant_of(r: &sqlx::postgres::PgRow) -> Grant {
    Grant {
        id: r.get("id"),
        actions: r.get("actions"),
        subjects: r.get("subjects"),
        request: r.get("request"),
        created_at: r.get("created_at"),
        confirmed_at: r.get("confirmed_at"),
        expires_at: r.get("expires_at"),
        revoked_at: r.get("revoked_at"),
    }
}

/// Its grants: waiting for its person, live, and recently ended.
#[utoipa::path(
    get, path = "/v1/assistant/grants", tag = "assistant", operation_id = "list_assistant_grants",
    extensions(("x-roles" = json!(["authenticated", "thread"]))),
    params(OrgQuery),
    responses((status = 200, body = Vec<Grant>), (status = 404, body = Problem))
)]
async fn list_grants(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Query(q): Query<OrgQuery>,
) -> Result<Json<Vec<Grant>>, ApiError> {
    let (a, _) = resolve(&state, &principal, q.org).await?;
    let mut conn = db(&state)?.read().await?;
    let rows = sqlx::query(
        "select * from assistant.grants where assistant_id = $1 \
           and (revoked_at is null or revoked_at > now() - interval '7 days') \
           and expires_at > now() - interval '7 days' order by created_at desc limit 100",
    )
    .bind(a.id)
    .fetch_all(&mut *conn)
    .await?;
    Ok(Json(rows.iter().map(grant_of).collect()))
}

/// Ask its person to pre-approve a follow-up (§6.4): what it may do, on
/// what, in their words. It's a notice they confirm or decline.
#[utoipa::path(
    post, path = "/v1/assistant/grants", tag = "assistant", operation_id = "request_assistant_grant",
    extensions(("x-roles" = json!(["thread"]))),
    request_body = RequestGrant,
    responses((status = 201, body = Grant), (status = 422, body = Problem))
)]
async fn request_grant(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Json(req): Json<RequestGrant>,
) -> Result<(StatusCode, Json<Grant>), ApiError> {
    let (a, caller) = resolve(&state, &principal, None).await?;
    let Caller::Home(home) = caller else {
        return Err(forbidden(
            "grants come from what your person asks in your chat, not from a background run",
        ));
    };
    if req.actions.is_empty() || req.actions.iter().any(|x| !ACTIONS.contains(&x.as_str())) {
        return Err(bad(format!("actions: some of {}", ACTIONS.join(", "))));
    }
    if req.subjects.is_empty() || req.subjects.iter().any(|s| !valid_subject(&a, s, true)) {
        return Err(bad(
            "subjects: thread:<id>, pr:<owner>/<repo>#<n>, or project:<id> of your projects",
        ));
    }
    for subject in &req.subjects {
        if !reachable(&state, &a, subject).await? {
            return Err(bad(format!("{subject}: not a thread in your projects")));
        }
    }
    let request = req.request.trim();
    if request.is_empty() || request.len() > 1000 {
        return Err(bad(
            "request: your person's words, quoted, up to 1000 bytes",
        ));
    }
    let expires = OffsetDateTime::now_utc() + days(req.days)?;
    let id = Uuid::now_v7();
    let mut conn = db(&state)?.write().await?;
    let mut tx = conn.begin().await?;
    let row = sqlx::query(
        "insert into assistant.grants (id, assistant_id, actions, subjects, request, created_by, expires_at) \
         values ($1, $2, $3, $4, $5, $6, $7) returning *",
    )
    .bind(id)
    .bind(a.id)
    .bind(&req.actions)
    .bind(&req.subjects)
    .bind(request)
    .bind(format!("thread:{home}"))
    .bind(expires)
    .fetch_one(&mut *tx)
    .await?;
    let what = req
        .actions
        .iter()
        .map(|x| match x.as_str() {
            "create_thread" => "start threads",
            "send_message" => "message threads",
            _ => "steer threads",
        })
        .collect::<Vec<_>>()
        .join(" and ");
    sqlx::query(
        "insert into assistant.outbox (id, assistant_id, kind, urgency, title, body, links, dedupe_key) \
         values ($1, $2, 'approval', 'normal', $3, $4, $5, $6)",
    )
    .bind(Uuid::now_v7())
    .bind(a.id)
    .bind(format!("Allow your assistant to {what} for this follow-up?"))
    .bind(format!(
        "You asked: \"{request}\"\n\nIt may {what} on {} until {}.",
        req.subjects.join(", "),
        expires
            .format(&time::format_description::well_known::Rfc3339)
            .unwrap_or_default()
    ))
    .bind(json!([{ "kind": "grant", "id": id.to_string() }]))
    .bind(format!("grant:{id}"))
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok((StatusCode::CREATED, Json(grant_of(&row))))
}

/// The notices about a grant or proposal are read once it's decided.
async fn settle_notice(
    conn: &mut sqlx::PgConnection,
    assistant: Uuid,
    kind: &str,
    id: Uuid,
) -> Result<(), ApiError> {
    sqlx::query(
        "update assistant.outbox set read_at = coalesce(read_at, now()) \
         where assistant_id = $1 and links @> $2",
    )
    .bind(assistant)
    .bind(json!([{ "kind": kind, "id": id.to_string() }]))
    .execute(&mut *conn)
    .await?;
    Ok(())
}

/// Confirm a grant your assistant asked for.
#[utoipa::path(
    post, path = "/v1/assistant/grants/{id}/confirm", tag = "assistant", operation_id = "confirm_assistant_grant",
    extensions(("x-roles" = json!(["authenticated"]))),
    params(("id" = Uuid, Path), OrgQuery),
    responses((status = 200, body = Grant), (status = 404, body = Problem))
)]
async fn confirm_grant(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Path(id): Path<Uuid>,
    Query(q): Query<OrgQuery>,
) -> Result<Json<Grant>, ApiError> {
    person_of(&principal)?;
    let (a, _) = resolve(&state, &principal, q.org).await?;
    let mut conn = db(&state)?.write().await?;
    let row = sqlx::query(
        "update assistant.grants set confirmed_at = coalesce(confirmed_at, now()) \
         where assistant_id = $1 and id = $2 and revoked_at is null and expires_at > now() returning *",
    )
    .bind(a.id)
    .bind(id)
    .fetch_optional(&mut *conn)
    .await?
    .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "no such grant, or it ended"))?;
    settle_notice(&mut conn, a.id, "grant", id).await?;
    Ok(Json(grant_of(&row)))
}

/// Decline a grant, or revoke one you confirmed: what it allowed asks again.
#[utoipa::path(
    delete, path = "/v1/assistant/grants/{id}", tag = "assistant", operation_id = "revoke_assistant_grant",
    extensions(("x-roles" = json!(["authenticated"]))),
    params(("id" = Uuid, Path), OrgQuery),
    responses((status = 204), (status = 404, body = Problem))
)]
async fn revoke_grant(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Path(id): Path<Uuid>,
    Query(q): Query<OrgQuery>,
) -> Result<StatusCode, ApiError> {
    person_of(&principal)?;
    let (a, _) = resolve(&state, &principal, q.org).await?;
    let mut conn = db(&state)?.write().await?;
    let n = sqlx::query(
        "update assistant.grants set revoked_at = coalesce(revoked_at, now()) where assistant_id = $1 and id = $2",
    )
    .bind(a.id)
    .bind(id)
    .execute(&mut *conn)
    .await?
    .rows_affected();
    if n == 0 {
        return Err(ApiError::new(StatusCode::NOT_FOUND, "no such grant"));
    }
    settle_notice(&mut conn, a.id, "grant", id).await?;
    Ok(StatusCode::NO_CONTENT)
}

fn watch_of(r: &sqlx::postgres::PgRow) -> Watch {
    Watch {
        id: r.get("id"),
        subject: r.get("subject"),
        events: r.get("events"),
        note: r.get("note"),
        grant: r.get("grant_id"),
        deadline: r.get("deadline"),
        created_by: r.get("created_by"),
        until: r.get("until_at"),
    }
}

#[utoipa::path(
    get, path = "/v1/assistant/watches", tag = "assistant", operation_id = "list_assistant_watches",
    extensions(("x-roles" = json!(["authenticated", "thread"]))),
    params(OrgQuery),
    responses((status = 200, body = Vec<Watch>), (status = 404, body = Problem))
)]
async fn list_watches(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Query(q): Query<OrgQuery>,
) -> Result<Json<Vec<Watch>>, ApiError> {
    let (a, _) = resolve(&state, &principal, q.org).await?;
    let mut conn = db(&state)?.read().await?;
    let rows = sqlx::query(
        "select * from assistant.watches where assistant_id = $1 and until_at > now() order by created_at",
    )
    .bind(a.id)
    .fetch_all(&mut *conn)
    .await?;
    Ok(Json(rows.iter().map(watch_of).collect()))
}

/// Wake on an event about a thread or pull request rather than at a time
/// (§4.4), with what to do, and a grant if its person confirmed one.
#[utoipa::path(
    post, path = "/v1/assistant/watches", tag = "assistant", operation_id = "set_assistant_watch",
    extensions(("x-roles" = json!(["authenticated", "thread"]))),
    params(OrgQuery), request_body = SetWatch,
    responses((status = 201, body = Watch), (status = 409, body = Problem), (status = 422, body = Problem))
)]
async fn set_watch(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Query(q): Query<OrgQuery>,
    Json(req): Json<SetWatch>,
) -> Result<(StatusCode, Json<Watch>), ApiError> {
    let (a, caller) = resolve(&state, &principal, q.org).await?;
    let subject = req.subject.trim().to_ascii_lowercase();
    if !valid_subject(&a, &subject, false) {
        return Err(bad("subject: thread:<id> or pr:<owner>/<repo>#<n>"));
    }
    if !reachable(&state, &a, &subject).await? {
        return Err(bad(format!("{subject}: not a thread in your projects")));
    }
    if req.events.iter().any(|e| !EVENTS.contains(&e.as_str())) {
        return Err(bad(format!("events: some of {}", EVENTS.join(", "))));
    }
    let note = req.note.trim();
    if note.is_empty() || note.len() > 2000 {
        return Err(bad("note: what to do when it fires, 1 to 2000 bytes"));
    }
    let until = OffsetDateTime::now_utc() + days(req.days)?;
    let mut conn = db(&state)?.write().await?;
    let mut tx = conn.begin().await?;
    sqlx::query("select from assistant.assistants where id = $1 for update")
        .bind(a.id)
        .execute(&mut *tx)
        .await?;
    let n: i64 = sqlx::query_scalar(
        "select count(*) from assistant.watches where assistant_id = $1 and until_at > now()",
    )
    .bind(a.id)
    .fetch_one(&mut *tx)
    .await?;
    if n >= MAX_WATCHES {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            format!("{MAX_WATCHES} watches already: cancel some first"),
        ));
    }
    if let Some(g) = req.grant {
        let mine: bool = sqlx::query_scalar(
            "select exists (select from assistant.grants where id = $1 and assistant_id = $2 and revoked_at is null)",
        )
        .bind(g)
        .bind(a.id)
        .fetch_one(&mut *tx)
        .await?;
        if !mine {
            return Err(bad("grant: not one of yours, or revoked"));
        }
    }
    let deadline = match req.deadline {
        None => None,
        Some(at) => {
            if at > until || at < OffsetDateTime::now_utc() + time::Duration::minutes(1) {
                return Err(bad(
                    "deadline: between a minute from now and when the watch ends",
                ));
            }
            let note = req
                .deadline_note
                .as_deref()
                .map(str::trim)
                .filter(|n| !n.is_empty())
                .map_or_else(
                    || format!("Nothing happened on {subject} in time. {note}"),
                    str::to_owned,
                );
            let t = insert_timer(
                &mut tx,
                a.id,
                "follow_up",
                None,
                None,
                &note,
                Some(at),
                &caller.actor(),
                &a.timezone,
            )
            .await?;
            if let Some(g) = req.grant {
                sqlx::query("update assistant.timers set grant_id = $2 where id = $1")
                    .bind(t.id)
                    .bind(g)
                    .execute(&mut *tx)
                    .await?;
            }
            Some(t.id)
        }
    };
    let row = sqlx::query(
        "insert into assistant.watches (id, assistant_id, subject, events, note, grant_id, deadline, created_by, until_at) \
         values ($1, $2, $3, $4, $5, $6, $7, $8, $9) returning *",
    )
    .bind(Uuid::now_v7())
    .bind(a.id)
    .bind(&subject)
    .bind(&req.events)
    .bind(note)
    .bind(req.grant)
    .bind(deadline)
    .bind(caller.actor())
    .bind(until)
    .fetch_one(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok((StatusCode::CREATED, Json(watch_of(&row))))
}

#[utoipa::path(
    delete, path = "/v1/assistant/watches/{id}", tag = "assistant", operation_id = "cancel_assistant_watch",
    extensions(("x-roles" = json!(["authenticated", "thread"]))),
    params(("id" = Uuid, Path), OrgQuery),
    responses((status = 204), (status = 404, body = Problem))
)]
async fn cancel_watch(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Path(id): Path<Uuid>,
    Query(q): Query<OrgQuery>,
) -> Result<StatusCode, ApiError> {
    let (a, _) = resolve(&state, &principal, q.org).await?;
    let mut conn = db(&state)?.write().await?;
    let deadline: Option<Option<Uuid>> = sqlx::query_scalar(
        "delete from assistant.watches where assistant_id = $1 and id = $2 returning deadline",
    )
    .bind(a.id)
    .bind(id)
    .fetch_optional(&mut *conn)
    .await?;
    let Some(deadline) = deadline else {
        return Err(ApiError::new(StatusCode::NOT_FOUND, "no such watch"));
    };
    if let Some(t) = deadline {
        sqlx::query("delete from assistant.timers where id = $1")
            .bind(t)
            .execute(&mut *conn)
            .await?;
    }
    Ok(StatusCode::NO_CONTENT)
}

async fn proposal_of(
    conn: &mut sqlx::PgConnection,
    r: &sqlx::postgres::PgRow,
) -> Result<Proposal, ApiError> {
    let assistant: Uuid = r.get("assistant_id");
    let path: String = r.get("path");
    let current: Option<String> = sqlx::query_scalar(
        "select content from assistant.memory where assistant_id = $1 and path = $2",
    )
    .bind(assistant)
    .bind(&path)
    .fetch_optional(&mut *conn)
    .await?;
    Ok(Proposal {
        id: r.get("id"),
        path,
        content: r.get("content"),
        current: current.unwrap_or_default(),
        reason: r.get("reason"),
        created_at: r.get("created_at"),
        decision: r.get("decision"),
    })
}

#[utoipa::path(
    get, path = "/v1/assistant/proposals", tag = "assistant", operation_id = "list_assistant_proposals",
    extensions(("x-roles" = json!(["authenticated", "thread"]))),
    params(OrgQuery),
    responses((status = 200, body = Vec<Proposal>), (status = 404, body = Problem))
)]
async fn list_proposals(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Query(q): Query<OrgQuery>,
) -> Result<Json<Vec<Proposal>>, ApiError> {
    let (a, _) = resolve(&state, &principal, q.org).await?;
    let mut conn = db(&state)?.read().await?;
    let rows = sqlx::query(
        "select * from assistant.proposals where assistant_id = $1 \
           and (decided_at is null or decided_at > now() - interval '7 days') order by created_at desc limit 20",
    )
    .bind(a.id)
    .fetch_all(&mut *conn)
    .await?;
    let mut out = Vec::new();
    for r in &rows {
        out.push(proposal_of(&mut conn, r).await?);
    }
    Ok(Json(out))
}

/// Propose a new `instructions.md`: its person writes that file, so the
/// assistant only proposes, and they accept or reject the change (D4).
#[utoipa::path(
    post, path = "/v1/assistant/proposals", tag = "assistant", operation_id = "propose_assistant_instructions",
    extensions(("x-roles" = json!(["thread"]))),
    request_body = Propose,
    responses((status = 201, body = Proposal), (status = 422, body = Problem))
)]
async fn propose(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Json(req): Json<Propose>,
) -> Result<(StatusCode, Json<Proposal>), ApiError> {
    let (a, caller) = resolve(&state, &principal, None).await?;
    if !caller.is_assistant() {
        return Err(bad("you write your instructions yourself"));
    }
    if req.content.len() > 4096 {
        return Err(bad("instructions.md may hold 4096 bytes"));
    }
    let reason = req.reason.trim();
    if reason.is_empty() || reason.len() > 1000 {
        return Err(bad("reason: why, in a sentence or two"));
    }
    let mut conn = db(&state)?.write().await?;
    let mut tx = conn.begin().await?;
    let base: i32 = sqlx::query_scalar(
        "select coalesce((select version from assistant.memory where assistant_id = $1 and path = 'instructions.md'), 0)",
    )
    .bind(a.id)
    .fetch_one(&mut *tx)
    .await?;
    // A newer proposal replaces one still waiting.
    sqlx::query(
        "update assistant.proposals set decided_at = now(), decision = 'rejected' \
         where assistant_id = $1 and decided_at is null",
    )
    .bind(a.id)
    .execute(&mut *tx)
    .await?;
    let id = Uuid::now_v7();
    let row = sqlx::query(
        "insert into assistant.proposals (id, assistant_id, path, content, base_version, reason, created_by) \
         values ($1, $2, 'instructions.md', $3, $4, $5, $6) returning *",
    )
    .bind(id)
    .bind(a.id)
    .bind(&req.content)
    .bind(base)
    .bind(reason)
    .bind(caller.actor())
    .fetch_one(&mut *tx)
    .await?;
    sqlx::query(
        "insert into assistant.outbox (id, assistant_id, run_thread_id, kind, urgency, title, body, links, dedupe_key) \
         values ($1, $2, $3, 'approval', 'normal', 'Your assistant suggests a change to your instructions', $4, $5, $6)",
    )
    .bind(Uuid::now_v7())
    .bind(a.id)
    .bind(match caller {
        Caller::Run(r) => Some(r),
        _ => None,
    })
    .bind(reason)
    .bind(json!([{ "kind": "proposal", "id": id.to_string() }]))
    .bind(format!("proposal:{id}"))
    .execute(&mut *tx)
    .await?;
    let p = proposal_of(&mut tx, &row).await?;
    tx.commit().await?;
    Ok((StatusCode::CREATED, Json(p)))
}

#[derive(serde::Deserialize, utoipa::ToSchema)]
pub struct DecideProposal {
    /// `accept` or `reject`.
    pub decision: String,
}

/// Accept or reject a proposed change to your instructions.
#[utoipa::path(
    post, path = "/v1/assistant/proposals/{id}", tag = "assistant", operation_id = "decide_assistant_proposal",
    extensions(("x-roles" = json!(["authenticated"]))),
    params(("id" = Uuid, Path), OrgQuery), request_body = DecideProposal,
    responses((status = 200, body = Proposal), (status = 404, body = Problem), (status = 409, body = Problem))
)]
async fn decide_proposal(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Path(id): Path<Uuid>,
    Query(q): Query<OrgQuery>,
    Json(req): Json<DecideProposal>,
) -> Result<Json<Proposal>, ApiError> {
    person_of(&principal)?;
    let (a, caller) = resolve(&state, &principal, q.org).await?;
    let accept = match req.decision.as_str() {
        "accept" => true,
        "reject" => false,
        _ => return Err(bad("decision: accept or reject")),
    };
    let row = {
        let mut conn = db(&state)?.read().await?;
        sqlx::query("select * from assistant.proposals where assistant_id = $1 and id = $2")
            .bind(a.id)
            .bind(id)
            .fetch_optional(&mut *conn)
            .await?
            .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "no such proposal"))?
    };
    if row.get::<Option<String>, _>("decision").is_some() {
        return Err(ApiError::new(StatusCode::CONFLICT, "already decided"));
    }
    if accept {
        let base: i32 = row.get("base_version");
        let content: String = row.get("content");
        let _ = put(&state, a.id, "instructions.md", &content, Some(base), caller)
            .await
            .map_err(|e| {
                if e.status == StatusCode::CONFLICT {
                    ApiError::new(
                        StatusCode::CONFLICT,
                        "your instructions changed since it proposed this: reject it, or edit them yourself",
                    )
                } else {
                    e
                }
            })?;
    }
    let mut conn = db(&state)?.write().await?;
    let row = sqlx::query(
        "update assistant.proposals set decided_at = now(), decision = $3 where assistant_id = $1 and id = $2 returning *",
    )
    .bind(a.id)
    .bind(id)
    .bind(if accept { "accepted" } else { "rejected" })
    .fetch_one(&mut *conn)
    .await?;
    settle_notice(&mut conn, a.id, "proposal", id).await?;
    Ok(Json(proposal_of(&mut conn, &row).await?))
}
