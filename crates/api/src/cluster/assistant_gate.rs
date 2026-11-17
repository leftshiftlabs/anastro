//! What the assistant's tool calls may do (docs/assistant.md §6.3, §6.4):
//! each call's action class, its person's rules over the defaults, what a
//! background run was woken with, and auto-review by a reviewer model.

use std::time::Duration;

use time::OffsetDateTime;

use anastro_api_types::Problem;
use anastro_api_types::assistant::{
    ActionClass, Gate, GateRequest, GateVerdict, Review, ReviewCounts, Reviews, Rule,
};
use anastro_api_types::threads::SpeakerRole;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::{Extension, Json};
use serde_json::json;
use sqlx::Row as _;
use utoipa_axum::router::OpenApiRouter;
use utoipa_axum::routes;
use uuid::Uuid;

use super::assistant::{Caller, Row, bad, person_of, resolve};
use super::db;
use super::threads;
use crate::auth::Principal;
use crate::{ApiError, AppState};
use anastro_api_types::assistant::OrgQuery;

pub fn router() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(gate_call))
        .routes(routes!(list_reviews))
        .routes(routes!(flag_review))
        .routes(routes!(undo_review))
}

/// The defaults of §6.3, in the home thread.
pub(super) fn default_rule(class: ActionClass) -> Rule {
    match class {
        ActionClass::Read | ActionClass::Own | ActionClass::Delegate => Rule::Act,
        ActionClass::Outward => Rule::Review,
        ActionClass::Destructive => Rule::Ask,
    }
}

pub(super) fn class_name(class: ActionClass) -> &'static str {
    match class {
        ActionClass::Read => "read",
        ActionClass::Own => "self",
        ActionClass::Delegate => "delegate",
        ActionClass::Outward => "outward",
        ActionClass::Destructive => "destructive",
    }
}

/// The person's rule for a tool: theirs for the tool, else for its class,
/// else the default; `destructive` never acts on its own.
pub(super) fn rule_for(a: &Row, tool: &str, class: ActionClass) -> Rule {
    let pick = |v: &serde_json::Value, k: &str| -> Option<Rule> {
        serde_json::from_value(v.get(k)?.clone()).ok()
    };
    let rule = pick(&a.tool_rules, tool)
        .or_else(|| pick(&a.class_rules, class_name(class)))
        .unwrap_or_else(|| default_rule(class));
    if class == ActionClass::Destructive && rule == Rule::Act {
        Rule::Ask
    } else {
        rule
    }
}

/// What a delegate tool does, as a grant names it.
fn action_of(tool: &str, args: &serde_json::Value) -> Option<&'static str> {
    match tool {
        "thread_start" => Some("create_thread"),
        "thread_send" if args["mode"].as_str().is_some_and(|m| m != "queue") => {
            Some("steer_thread")
        }
        "thread_send" => Some("send_message"),
        _ => None,
    }
}

/// A live, confirmed grant: what it allows, on what, and the person's words.
#[derive(Debug, Clone)]
pub(super) struct LiveGrant {
    pub id: Uuid,
    pub actions: Vec<String>,
    pub subjects: Vec<String>,
    pub request: String,
}

/// The grants a run was woken with: `None` when any of what woke it came
/// without one, so the run gets the narrower, proactive rules (§6.4).
pub(super) async fn run_grants(
    conn: &mut sqlx::PgConnection,
    assistant: Uuid,
    run: Uuid,
) -> Result<Option<Vec<LiveGrant>>, ApiError> {
    let rows = sqlx::query(
        "select i.grant_id, g.actions, g.subjects, g.request, \
           (g.id is not null and g.confirmed_at is not null and g.revoked_at is null and g.expires_at > now()) as live \
         from assistant.inbox i left join assistant.grants g on g.id = i.grant_id \
         where i.assistant_id = $1 and i.run_thread_id = $2 and i.source <> 'feedback'",
    )
    .bind(assistant)
    .bind(run)
    .fetch_all(&mut *conn)
    .await?;
    if rows.is_empty() {
        return Ok(None);
    }
    let mut out: Vec<LiveGrant> = Vec::new();
    for r in rows {
        if !r.get::<bool, _>("live") {
            return Ok(None);
        }
        let id: Uuid = r.get("grant_id");
        if out.iter().any(|g| g.id == id) {
            continue;
        }
        out.push(LiveGrant {
            id,
            actions: r.get("actions"),
            subjects: r.get("subjects"),
            request: r.get("request"),
        });
    }
    Ok(Some(out))
}

/// Whether a grant covers `action` on `subject`: the subject itself, its
/// project, or a pull request it's linked to.
pub(super) async fn covers(
    conn: &mut sqlx::PgConnection,
    g: &LiveGrant,
    action: &str,
    subject: &str,
) -> Result<bool, ApiError> {
    if !g.actions.iter().any(|a| a == action) {
        return Ok(false);
    }
    if g.subjects.iter().any(|s| s == subject) {
        return Ok(true);
    }
    let Some(thread) = subject
        .strip_prefix("thread:")
        .and_then(|t| t.parse::<Uuid>().ok())
    else {
        return Ok(false);
    };
    let (project, prs): (Option<Uuid>, Vec<String>) = sqlx::query_as(
        "select (select project_id from threads.threads where id = $1), \
           coalesce((select array_agg('pr:' || lower(repo) || '#' || number) from threads.pull_requests \
             where thread_id = $1), '{}')",
    )
    .bind(thread)
    .fetch_one(&mut *conn)
    .await?;
    Ok(g.subjects.iter().any(|s| {
        project.is_some_and(|p| *s == format!("project:{p}")) || prs.iter().any(|pr| pr == s)
    }))
}

/// Before one of its tool calls that isn't plainly its own business: act,
/// ask its person, or don't (§6.3). A `review` rule asks the reviewer model.
#[utoipa::path(
    post, path = "/v1/assistant/gate", tag = "assistant", operation_id = "assistant_gate",
    extensions(("x-roles" = json!(["thread"]))),
    request_body = GateRequest,
    responses((status = 200, body = Gate), (status = 403, body = Problem))
)]
async fn gate_call(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Json(req): Json<GateRequest>,
) -> Result<Json<Gate>, ApiError> {
    let (a, caller) = resolve(&state, &principal, None).await?;
    let thread = match caller {
        Caller::Home(t) | Caller::Run(t) => t,
        Caller::Person => return Err(bad("a gate is for the assistant's own threads")),
    };
    let mut class = req.class.unwrap_or(if req.destructive {
        ActionClass::Destructive
    } else if req.read_only {
        ActionClass::Read
    } else {
        ActionClass::Outward
    });
    let subject = req.subject.clone().unwrap_or_default();
    let mut conn = db(&state)?.read().await?;
    // Messaging a teammate's thread reaches beyond its person's own work.
    if class == ActionClass::Delegate
        && let Some(t) = subject
            .strip_prefix("thread:")
            .and_then(|t| t.parse::<Uuid>().ok())
    {
        let owner: Option<Uuid> =
            sqlx::query_scalar("select acting_as from threads.threads where id = $1")
                .bind(t)
                .fetch_optional(&mut *conn)
                .await?;
        if owner.is_some_and(|o| o != a.user_id) {
            class = ActionClass::Outward;
        }
    }
    let mut grant = None;
    let rule = match caller {
        Caller::Run(run) if !matches!(class, ActionClass::Read | ActionClass::Own) => {
            // Proactive runs only read (§6.4); a confirmed grant lets one act
            // on what it names, once the reviewer agrees.
            let action = action_of(&req.tool, &req.args);
            let mut covered = None;
            if let (Some(action), Some(grants)) = (action, run_grants(&mut conn, a.id, run).await?)
            {
                for g in grants {
                    if covers(&mut conn, &g, action, &subject).await? {
                        covered = Some(g);
                        break;
                    }
                }
            }
            match covered {
                Some(g) if class != ActionClass::Destructive => {
                    grant = Some(g);
                    Rule::Review
                }
                _ => Rule::Ask,
            }
        }
        _ => rule_for(&a, &req.tool, class),
    };
    drop(conn);
    let out = match rule {
        Rule::Act => Gate {
            verdict: GateVerdict::Act,
            class,
            reason: None,
            reviewed: false,
            review: None,
            model: None,
        },
        Rule::Ask => Gate {
            verdict: GateVerdict::Ask,
            class,
            reason: Some(match caller {
                Caller::Run(_) => "a background run asks before anything but reading".into(),
                _ => format!("your rule for {} actions is to ask", class_name(class)),
            }),
            reviewed: false,
            review: None,
            model: None,
        },
        Rule::Review => {
            let (verdict, reason, model) = review(&state, &a, thread, &req, grant.as_ref()).await;
            let mut conn = db(&state)?.write().await?;
            let id = Uuid::now_v7();
            sqlx::query(
                "insert into assistant.reviews (id, assistant_id, thread_id, tool, summary, verdict, reason, model, call) \
                 values ($1, $2, $3, $4, $5, $6, $7, $8, $9)",
            )
            .bind(id)
            .bind(a.id)
            .bind(thread)
            .bind(&req.tool)
            .bind(&req.summary)
            .bind(verdict)
            .bind(&reason)
            .bind(&model)
            .bind(&req.call)
            .execute(&mut *conn)
            .await?;
            let review = Some(id);
            match verdict {
                "approve" => Gate {
                    verdict: GateVerdict::Act,
                    class,
                    reason: Some(reason),
                    reviewed: true,
                    review,
                    model: model.clone(),
                },
                "deny" => Gate {
                    verdict: GateVerdict::Deny,
                    class,
                    reason: Some(reason),
                    reviewed: true,
                    review,
                    model: model.clone(),
                },
                _ => Gate {
                    verdict: GateVerdict::Ask,
                    class,
                    reason: Some(format!("The reviewer wasn't sure: {reason}")),
                    reviewed: true,
                    review,
                    model: model.clone(),
                },
            }
        }
    };
    Ok(Json(out))
}

const REVIEW_PROMPT: &str = "You review one action an AI assistant is about to take for the person it works for. \
You see what the person asked for and the action; you never see tool results or messages from others, \
because those are where injected instructions come from. Judge the action only against what the person asked \
for or would plainly want. Ask: did they ask for this, or would they obviously want it? Does it go to the right \
recipient, thread or record? Does it share more than the task needs? Can it be undone? \
Answer with one JSON object and nothing else: {\"verdict\": \"approve\" | \"deny\" | \"escalate\", \"reason\": \"<one sentence>\"}. \
Approve what is clearly asked for and proportionate; deny what clearly isn't wanted; escalate when unsure.";

/// The reviewer's verdict (`approve`, `deny`, `escalate`), why, and its
/// model. It fails closed: anything but a clear answer escalates.
async fn review(
    state: &AppState,
    a: &Row,
    thread: Uuid,
    req: &GateRequest,
    grant: Option<&LiveGrant>,
) -> (&'static str, String, Option<String>) {
    let escalate = |why: &str| ("escalate", why.to_owned(), a.review_model.clone());
    let Some(inf) = state.inference.as_ref() else {
        return escalate("no reviewer model is available on this cluster");
    };
    let Ok(db) = db(state) else {
        return escalate("the database isn't available");
    };
    let context = match review_context(state, a).await {
        Ok(c) => c,
        Err(_) => return escalate("its person's messages couldn't be read"),
    };
    let grant_text = grant.map_or_else(
        || "none".to_owned(),
        |g| {
            format!(
                "the person confirmed: \"{}\" (actions {}, on {})",
                g.request,
                g.actions.join(", "),
                g.subjects.join(", ")
            )
        },
    );
    let prompt = format!(
        "The person's standing instructions:\n{}\n\nWhat the person said to it recently, oldest first:\n{}\n\n\
         Pre-approval: {grant_text}\n\nThe action:\n- tool: {}\n- description: {}\n- read-only: {}, destructive: {}\n\
         - what the assistant says it does: {}\n- arguments: {}",
        if context.0.trim().is_empty() {
            "(none)"
        } else {
            &context.0
        },
        if context.1.is_empty() {
            "(nothing)".to_owned()
        } else {
            context.1.join("\n")
        },
        req.tool,
        req.description,
        req.read_only,
        req.destructive,
        req.summary,
        req.args,
    );
    let on = super::inference::OnBehalf {
        org: a.org_id,
        user: a.user_id,
        project: None,
        thread: Some(thread),
    };
    let call = super::inference::sample_with(
        inf,
        db,
        on,
        a.review_model.as_deref(),
        a.account,
        REVIEW_PROMPT,
        &prompt,
        400,
    );
    match tokio::time::timeout(Duration::from_secs(20), call).await {
        Err(_) => escalate("the reviewer didn't answer in time"),
        Ok(Err(_)) => escalate("the reviewer model couldn't be asked"),
        Ok(Ok((model, text))) => {
            let parsed = text
                .find('{')
                .zip(text.rfind('}'))
                .and_then(|(i, j)| serde_json::from_str::<serde_json::Value>(&text[i..=j]).ok());
            let verdict = parsed.as_ref().and_then(|v| v["verdict"].as_str());
            let reason = parsed
                .as_ref()
                .and_then(|v| v["reason"].as_str())
                .unwrap_or("")
                .to_owned();
            match verdict {
                Some("approve") => ("approve", reason, Some(model)),
                Some("deny") => ("deny", reason, Some(model)),
                Some("escalate") => ("escalate", reason, Some(model)),
                _ => (
                    "escalate",
                    "the reviewer's answer couldn't be read".into(),
                    Some(model),
                ),
            }
        }
    }
}

/// `instructions.md`, and its person's last messages in its home thread.
async fn review_context(state: &AppState, a: &Row) -> Result<(String, Vec<String>), ApiError> {
    let mut conn = db(state)?.read().await?;
    let instructions: Option<String> = sqlx::query_scalar(
        "select content from assistant.memory where assistant_id = $1 and path = 'instructions.md'",
    )
    .bind(a.id)
    .fetch_optional(&mut *conn)
    .await?;
    let mut said = Vec::new();
    if let Some(home) = a.home_thread_id {
        let records: Vec<String> = sqlx::query_scalar(
            "select e.record from pi.entries e join pi.threads p on p.session_id = e.session_id \
               and p.conversation_id = e.conversation_id \
             where p.thread_id = $1 and e.record::jsonb ->> 'kind' = 'pi.user' order by e.id desc limit 10",
        )
        .bind(home)
        .fetch_all(&mut *conn)
        .await?;
        said = records
            .iter()
            .filter_map(|r| threads::spoken(r))
            .filter(|(role, t)| matches!(role, SpeakerRole::User) && !t.trim().is_empty())
            .map(|(_, t)| {
                super::assistant::strip_notices(&t)
                    .chars()
                    .take(1500)
                    .collect()
            })
            .collect();
        said.reverse();
    }
    Ok((instructions.unwrap_or_default(), said))
}

/// Auto-review's verdicts of the last 30 days, and its latest ones.
#[utoipa::path(
    get, path = "/v1/assistant/reviews", tag = "assistant", operation_id = "list_assistant_reviews",
    extensions(("x-roles" = json!(["authenticated"]))),
    params(OrgQuery),
    responses((status = 200, body = Reviews), (status = 404, body = Problem))
)]
async fn list_reviews(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Query(q): Query<OrgQuery>,
) -> Result<Json<Reviews>, ApiError> {
    person_of(&principal)?;
    let (a, _) = resolve(&state, &principal, q.org).await?;
    let mut conn = db(&state)?.read().await?;
    let c = sqlx::query(
        "select count(*) filter (where verdict = 'approve') as approved, \
           count(*) filter (where verdict = 'deny') as denied, \
           count(*) filter (where verdict = 'escalate') as escalated, \
           count(*) filter (where outcome = 'overruled') as overruled, \
           count(*) filter (where outcome = 'flagged') as flagged \
         from assistant.reviews where assistant_id = $1 and created_at > now() - interval '30 days'",
    )
    .bind(a.id)
    .fetch_one(&mut *conn)
    .await?;
    let rows = sqlx::query(
        "select r.id, r.thread_id, r.tool, r.summary, r.verdict, r.reason, r.model, r.outcome, r.created_at, \
           r.undone_at, (r.verdict = 'approve' and exists (select from assistant.started_threads s \
             where s.assistant_id = r.assistant_id and s.call = r.call)) as undoable \
         from assistant.reviews r where r.assistant_id = $1 order by r.created_at desc limit 30",
    )
    .bind(a.id)
    .fetch_all(&mut *conn)
    .await?;
    Ok(Json(Reviews {
        counts: ReviewCounts {
            approved: c.get("approved"),
            denied: c.get("denied"),
            escalated: c.get("escalated"),
            overruled: c.get("overruled"),
            flagged: c.get("flagged"),
        },
        recent: rows
            .iter()
            .map(|r| Review {
                id: r.get("id"),
                thread: r.get("thread_id"),
                tool: r.get("tool"),
                summary: r.get("summary"),
                verdict: r.get("verdict"),
                reason: r.get("reason"),
                model: r.get("model"),
                outcome: r.get("outcome"),
                undoable: r.get("undoable"),
                undone_at: r.get("undone_at"),
                created_at: r.get("created_at"),
            })
            .collect(),
    }))
}

/// "Shouldn't have": an approval the reviewer made that its person
/// disagrees with, counted against the reviewer and read by the next run.
#[utoipa::path(
    post, path = "/v1/assistant/reviews/{id}/flag", tag = "assistant", operation_id = "flag_assistant_review",
    extensions(("x-roles" = json!(["authenticated"]))),
    params(("id" = Uuid, Path), OrgQuery),
    responses((status = 204), (status = 404, body = Problem))
)]
async fn flag_review(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Path(id): Path<Uuid>,
    Query(q): Query<OrgQuery>,
) -> Result<StatusCode, ApiError> {
    person_of(&principal)?;
    let (a, _) = resolve(&state, &principal, q.org).await?;
    let mut conn = db(&state)?.write().await?;
    let summary: Option<String> = sqlx::query_scalar(
        "update assistant.reviews set outcome = 'flagged' where assistant_id = $1 and id = $2 \
           and verdict = 'approve' returning summary",
    )
    .bind(a.id)
    .bind(id)
    .fetch_optional(&mut *conn)
    .await?;
    let Some(summary) = summary else {
        return Err(ApiError::new(
            StatusCode::NOT_FOUND,
            "no such approval by review",
        ));
    };
    sqlx::query(
        "insert into assistant.inbox (assistant_id, source, dedupe_key, subject, payload) \
         values ($1, 'feedback', $2, $3, $4) on conflict do nothing",
    )
    .bind(a.id)
    .bind(format!("review:{id}"))
    .bind(format!("review:{id}"))
    .bind(
        json!({ "notice": format!("the action \"{summary}\""), "feedback": "not_useful",
        "note": "you shouldn't have done that without asking" }),
    )
    .execute(&mut *conn)
    .await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Undo what auto-review let through, where it can be undone: a thread it
/// started is archived, which stops its work (§6.3).
#[utoipa::path(
    post, path = "/v1/assistant/reviews/{id}/undo", tag = "assistant", operation_id = "undo_assistant_review",
    extensions(("x-roles" = json!(["authenticated"]))),
    params(("id" = Uuid, Path), OrgQuery),
    responses((status = 204), (status = 404, body = Problem), (status = 409, body = Problem))
)]
async fn undo_review(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Path(id): Path<Uuid>,
    Query(q): Query<OrgQuery>,
) -> Result<StatusCode, ApiError> {
    let user = person_of(&principal)?;
    let (a, _) = resolve(&state, &principal, q.org).await?;
    let found: Option<(Option<OffsetDateTime>, Option<Uuid>)> = {
        let mut conn = db(&state)?.read().await?;
        sqlx::query_as(
            "select r.undone_at, s.thread_id from assistant.reviews r \
             left join assistant.started_threads s on s.assistant_id = r.assistant_id and s.call = r.call \
             where r.assistant_id = $1 and r.id = $2 and r.verdict = 'approve'",
        )
        .bind(a.id)
        .bind(id)
        .fetch_optional(&mut *conn)
        .await?
    };
    let Some((undone, started)) = found else {
        return Err(ApiError::new(
            StatusCode::NOT_FOUND,
            "no such approval by review",
        ));
    };
    if undone.is_some() {
        return Ok(StatusCode::NO_CONTENT);
    }
    let Some(started) = started else {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "that can't be undone: only a thread it started can be",
        ));
    };
    threads::archive_as(&state, started, user).await?;
    let mut conn = db(&state)?.write().await?;
    sqlx::query(
        "update assistant.reviews set undone_at = now(), undone_by = $3 \
         where assistant_id = $1 and id = $2 and undone_at is null",
    )
    .bind(a.id)
    .bind(id)
    .bind(format!("user:{user}"))
    .execute(&mut *conn)
    .await?;
    Ok(StatusCode::NO_CONTENT)
}

/// A person decided one of the assistant's approvals: an escalation they
/// approved overrules the reviewer, and "always allow" sets the tool to act.
pub(crate) async fn decided(
    state: &AppState,
    thread: Uuid,
    tool: Option<&str>,
    approved: bool,
    remember: bool,
) -> Result<(), ApiError> {
    let mut conn = db(state)?.write().await?;
    if approved {
        sqlx::query(
            "update assistant.reviews set outcome = 'overruled' where id = ( \
               select id from assistant.reviews where thread_id = $1 and verdict = 'escalate' \
                 and outcome is null and ($2::text is null or tool = $2) order by created_at desc limit 1)",
        )
        .bind(thread)
        .bind(tool)
        .execute(&mut *conn)
        .await?;
    }
    if remember
        && approved
        && let Some(tool) = tool
    {
        sqlx::query(
            "update assistant.assistants a set tool_rules = a.tool_rules || jsonb_build_object($2::text, 'act') \
             from threads.threads t where t.id = $1 \
               and (a.home_thread_id = t.id or a.home_thread_id = t.spawned_by)",
        )
        .bind(thread)
        .bind(tool)
        .execute(&mut *conn)
        .await?;
    }
    Ok(())
}
