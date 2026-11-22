//! Board tools for agents (docs/board-automation.md §3, §4):
//! `/v1/threads/{id}/board/…`, called by the sidecar with the thread's
//! token. They act as the thread's acting-as user, with that person's role
//! on the project, on the thread's project's boards only. Supervised
//! threads ask a person before moving, starting, messaging or stopping
//! (the sidecar's gate); here every write counts against an hourly limit.

use anastro_api_types::Problem;
use anastro_api_types::boards::{
    AgentAddCard, AgentBoards, AgentDepend, AgentEditCard, AgentMessage, AgentMoveCard,
    BoardDetail, Card, CardChanged, CardMessage, CardRead, ReviewCard, ReviewChoice, StepDone,
    StepDoneResult, StepVerdict, ThreadCard,
};
use anastro_api_types::threads::SteerMode;
use anastro_db::boards::{self as db_boards, Added};
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::{Extension, Json};
use serde::Deserialize;
use serde_json::Value;
use utoipa::IntoParams;
use utoipa_axum::{router::OpenApiRouter, routes};
use uuid::Uuid;

use super::boards::{
    Pass, TITLE_MAX, bad, board_body, boards_on, card_bodies, card_body, conflict, depend,
    description, detail, entered, line, move_to, not_blocked, not_found, start_draft, step_error,
    step_state,
};
use super::db;
use super::gates::{self, Decider};
use super::threads::{self, Message};
use crate::auth::Principal;
use crate::{ApiError, AppState};

pub fn router() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(agent_boards))
        .routes(routes!(agent_board))
        .routes(routes!(agent_add_card))
        .routes(routes!(agent_edit_card))
        .routes(routes!(agent_move_card))
        .routes(routes!(agent_start_card))
        .routes(routes!(agent_message_card))
        .routes(routes!(agent_stop_card))
        .routes(routes!(agent_read_card))
        .routes(routes!(agent_step_done))
        .routes(routes!(agent_depend))
}

/// How many board writes a thread's agent may make in an hour.
pub const WRITES_PER_HOUR: i64 = 100;

const SUMMARY_MAX: usize = 4 << 10;

/// The thread calling its own tools: its project and acting-as user.
fn agent(principal: &Principal, id: Uuid) -> Result<(Uuid, Uuid), ApiError> {
    match principal {
        Principal::Thread {
            id: t,
            project,
            acting_as,
            ..
        } if *t == id => Ok((*project, *acting_as)),
        _ => Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "board tools are for the thread's own agent",
        )),
    }
}

/// Count a write against the thread's hourly limit.
async fn write(state: &AppState, thread: Uuid) -> Result<(), ApiError> {
    if db_boards::agent_write(db(state)?, thread, WRITES_PER_HOUR).await? {
        return Ok(());
    }
    Err(ApiError::new(
        StatusCode::TOO_MANY_REQUESTS,
        format!(
            "this thread has made {WRITES_PER_HOUR} board changes in the last hour; wait, or ask a person to make the rest"
        ),
    ))
}

/// The card a tool names, on one of the project's boards.
async fn card_of(state: &AppState, project: Uuid, key: &str) -> Result<db_boards::Card, ApiError> {
    boards_on(state, project).await?;
    db_boards::find_card(db(state)?, project, key)
        .await?
        .ok_or_else(|| not_found("card (name it by the ID board_get gives)"))
}

/// A column of a board, by its ID or its name (any case).
async fn column_of(
    state: &AppState,
    board: Uuid,
    key: &str,
) -> Result<db_boards::Column, ApiError> {
    let columns = db_boards::columns(db(state)?, &[board]).await?;
    let key = key.trim();
    columns
        .iter()
        .find(|c| c.id.to_string() == key)
        .or_else(|| columns.iter().find(|c| c.name.eq_ignore_ascii_case(key)))
        .cloned()
        .ok_or_else(|| {
            let names: Vec<&str> = columns.iter().map(|c| c.name.as_str()).collect();
            not_found(&format!(
                "column {key:?} (the board's are {})",
                names.join(", ")
            ))
        })
}

/// The card's thread, unless it's this one or of its family: an agent
/// doesn't steer itself, its parents or its sub-agents through a board.
async fn other_thread(
    state: &AppState,
    me: Uuid,
    card: &db_boards::Card,
) -> Result<Uuid, ApiError> {
    let thread = card
        .thread_id
        .ok_or_else(|| conflict("the card is a draft: start it first"))?;
    if thread == me {
        return Err(conflict("that card is this thread"));
    }
    if db_boards::thread_family(db(state)?, me)
        .await?
        .contains(&thread)
    {
        return Err(conflict(
            "that card's thread is this thread's parent or sub-agent: use the sub-agent tools",
        ));
    }
    Ok(thread)
}

/// The project's boards and their columns, with steps, and the cards this
/// thread is.
#[utoipa::path(
    get,
    path = "/v1/threads/{id}/board",
    tag = "boards",
    operation_id = "agent_boards",
    extensions(
        ("x-roles" = json!(["project:viewer", "thread"])),
        ("x-resource" = json!({ "kind": "thread", "path": "id" })),
    ),
    params(("id" = Uuid, Path)),
    responses(
        (status = 200, body = AgentBoards),
        (status = 403, body = Problem),
        (status = 409, description = "Boards are off for the project", body = Problem),
    )
)]
async fn agent_boards(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Path(id): Path<Uuid>,
) -> Result<Json<AgentBoards>, ApiError> {
    let (project, _) = agent(&principal, id)?;
    boards_on(&state, project).await?;
    let db = db(&state)?;
    let list = db_boards::list(db, project).await?;
    let ids: Vec<Uuid> = list.iter().map(|b| b.id).collect();
    let columns = db_boards::columns(db, &ids).await?;
    let boards = list
        .iter()
        .map(|b| {
            let mine: Vec<_> = columns
                .iter()
                .filter(|c| c.board_id == b.id)
                .cloned()
                .collect();
            board_body(b, &mine)
        })
        .collect();
    let cards = db_boards::thread_cards(db, id)
        .await?
        .into_iter()
        .map(|(c, board_name, column_name)| ThreadCard {
            board: c.board_id,
            board_name,
            card: c.id,
            title: c.title,
            column: c.column_id,
            column_name,
            step: step_state(c.step.as_deref()),
        })
        .collect();
    Ok(Json(AgentBoards { boards, cards }))
}

#[derive(Debug, Deserialize, IntoParams)]
struct BoardQuery {
    /// Only this column's cards (its ID or name).
    column: Option<String>,
}

/// A board's cards, each with its thread's status and step.
#[utoipa::path(
    get,
    path = "/v1/threads/{id}/board/boards/{board}",
    tag = "boards",
    operation_id = "agent_board",
    extensions(
        ("x-roles" = json!(["project:viewer", "thread"])),
        ("x-resource" = json!({ "kind": "thread", "path": "id" })),
    ),
    params(("id" = Uuid, Path), ("board" = String, Path, description = "Its ID or name"), BoardQuery),
    responses(
        (status = 200, body = BoardDetail),
        (status = 404, body = Problem),
        (status = 409, body = Problem),
    )
)]
async fn agent_board(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Path((id, board)): Path<(Uuid, String)>,
    Query(q): Query<BoardQuery>,
) -> Result<Json<BoardDetail>, ApiError> {
    let (project, user) = agent(&principal, id)?;
    boards_on(&state, project).await?;
    let b = db_boards::find(db(&state)?, project, &board)
        .await?
        .ok_or_else(|| not_found("board"))?;
    let mut d = detail(&state, user, &b).await?;
    if let Some(key) = q.column {
        let column = column_of(&state, b.id, &key).await?;
        d.cards.retain(|c| c.column == column.id);
    }
    Ok(Json(d))
}

/// File a card: a draft, or with `start` a thread. A column with a step
/// starts what enters it, so a card goes there only with `start`.
#[utoipa::path(
    post,
    path = "/v1/threads/{id}/board/cards",
    tag = "boards",
    operation_id = "agent_add_card",
    extensions(
        ("x-roles" = json!(["project:editor", "thread"])),
        ("x-resource" = json!({ "kind": "thread", "path": "id" })),
    ),
    params(("id" = Uuid, Path)),
    request_body = AgentAddCard,
    responses(
        (status = 201, body = CardChanged),
        (status = 400, body = Problem),
        (status = 404, body = Problem),
        (status = 409, body = Problem),
        (status = 429, body = Problem),
    )
)]
async fn agent_add_card(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Path(id): Path<Uuid>,
    Json(req): Json<AgentAddCard>,
) -> Result<(StatusCode, Json<CardChanged>), ApiError> {
    let (project, user) = agent(&principal, id)?;
    boards_on(&state, project).await?;
    let db = db(&state)?;
    let b = db_boards::find(db, project, &req.board)
        .await?
        .ok_or_else(|| not_found("board"))?;
    let title = line("a card's title", &req.title, TITLE_MAX)?;
    let description = description(req.description)?.unwrap_or_default();
    let column = match &req.column {
        Some(key) => column_of(&state, b.id, key).await?,
        None => db_boards::columns(db, &[b.id])
            .await?
            .into_iter()
            .next()
            .ok_or_else(|| not_found("column"))?,
    };
    if super::boards::auto_starts(&column) && !req.start {
        return Err(conflict(format!(
            "{} has a step, which starts every card entering it: pass start to file and start it, or file it in another column",
            column.name
        )));
    }
    write(&state, id).await?;
    let card = match db_boards::add_card(
        db,
        b.id,
        db_boards::NewCard {
            column: column.id,
            position: None,
            title: &title,
            description: &description,
            thread: None,
            by: user,
        },
    )
    .await?
    {
        Added::Added(c) => *c,
        Added::OnBoard(_) | Added::NotFound => return Err(not_found("board")),
    };
    for key in &req.depends_on {
        let on = card_of(&state, project, key).await?;
        depend(&state, project, card.id, on.id, user).await?;
    }
    let step_error = if !super::boards::auto_starts(&column) && req.start {
        start_draft(&state, project, &card, &column, user)
            .await
            .err()
            .map(step_error)
    } else {
        entered(&state, project, &card, &column, user).await
    };
    Ok((
        StatusCode::CREATED,
        Json(CardChanged {
            card: card_body(&state, user, b.id, card.id).await?,
            step_error,
        }),
    ))
}

/// Edit a card's title or description.
#[utoipa::path(
    patch,
    path = "/v1/threads/{id}/board/cards/{card}",
    tag = "boards",
    operation_id = "agent_edit_card",
    extensions(
        ("x-roles" = json!(["project:editor", "thread"])),
        ("x-resource" = json!({ "kind": "thread", "path": "id" })),
    ),
    params(("id" = Uuid, Path), ("card" = String, Path, description = "Its ID, or the end of it")),
    request_body = AgentEditCard,
    responses(
        (status = 200, body = Card),
        (status = 400, body = Problem),
        (status = 404, body = Problem),
        (status = 429, body = Problem),
    )
)]
async fn agent_edit_card(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Path((id, key)): Path<(Uuid, String)>,
    Json(req): Json<AgentEditCard>,
) -> Result<Json<Card>, ApiError> {
    let (project, user) = agent(&principal, id)?;
    let c = card_of(&state, project, &key).await?;
    let title = req
        .title
        .map(|t| line("a card's title", &t, TITLE_MAX))
        .transpose()?;
    let description = description(req.description)?;
    if title.is_none() && description.is_none() {
        return Err(bad("give a title or a description"));
    }
    write(&state, id).await?;
    db_boards::edit_card(
        db(&state)?,
        c.board_id,
        c.id,
        title.as_deref(),
        description.as_deref(),
    )
    .await?;
    Ok(Json(card_body(&state, user, c.board_id, c.id).await?))
}

/// Move any of the project's cards to a column of its board, running that
/// column's step.
#[utoipa::path(
    post,
    path = "/v1/threads/{id}/board/cards/{card}/move",
    tag = "boards",
    operation_id = "agent_move_card",
    extensions(
        ("x-roles" = json!(["project:editor", "thread"])),
        ("x-resource" = json!({ "kind": "thread", "path": "id" })),
    ),
    params(("id" = Uuid, Path), ("card" = String, Path, description = "Its ID, or the end of it")),
    request_body = AgentMoveCard,
    responses(
        (status = 200, body = CardChanged),
        (status = 404, body = Problem),
        (status = 409, body = Problem),
        (status = 429, body = Problem),
    )
)]
async fn agent_move_card(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Path((id, key)): Path<(Uuid, String)>,
    Json(req): Json<AgentMoveCard>,
) -> Result<Json<CardChanged>, ApiError> {
    let (project, user) = agent(&principal, id)?;
    let c = card_of(&state, project, &key).await?;
    let column = column_of(&state, c.board_id, &req.column).await?;
    write(&state, id).await?;
    let (_, step_error) = move_to(
        &state,
        project,
        &c,
        column.id,
        req.position,
        user,
        Pass::Nothing,
    )
    .await?;
    Ok(Json(CardChanged {
        card: card_body(&state, user, c.board_id, c.id).await?,
        step_error,
    }))
}

/// Start a draft: its thread, with its column's step if it has one.
#[utoipa::path(
    post,
    path = "/v1/threads/{id}/board/cards/{card}/start",
    tag = "boards",
    operation_id = "agent_start_card",
    extensions(
        ("x-roles" = json!(["project:editor", "thread"])),
        ("x-resource" = json!({ "kind": "thread", "path": "id" })),
    ),
    params(("id" = Uuid, Path), ("card" = String, Path, description = "Its ID, or the end of it")),
    responses(
        (status = 200, body = CardChanged),
        (status = 404, body = Problem),
        (status = 409, body = Problem),
        (status = 429, body = Problem),
    )
)]
async fn agent_start_card(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Path((id, key)): Path<(Uuid, String)>,
) -> Result<Json<CardChanged>, ApiError> {
    let (project, user) = agent(&principal, id)?;
    let c = card_of(&state, project, &key).await?;
    if c.thread_id.is_some() {
        return Err(conflict("the card has a thread already"));
    }
    not_blocked(&state, &c).await?;
    let column = db_boards::column(db(&state)?, c.board_id, c.column_id)
        .await?
        .ok_or_else(|| not_found("column"))?;
    write(&state, id).await?;
    start_draft(&state, project, &c, &column, user).await?;
    Ok(Json(CardChanged {
        card: card_body(&state, user, c.board_id, c.id).await?,
        step_error: None,
    }))
}

/// Send a message to a card's thread: queued after its run, or
/// interrupting it.
#[utoipa::path(
    post,
    path = "/v1/threads/{id}/board/cards/{card}/message",
    tag = "boards",
    operation_id = "agent_message_card",
    extensions(
        ("x-roles" = json!(["project:editor", "thread"])),
        ("x-resource" = json!({ "kind": "thread", "path": "id" })),
    ),
    params(("id" = Uuid, Path), ("card" = String, Path, description = "Its ID, or the end of it")),
    request_body = AgentMessage,
    responses(
        (status = 200, body = Card),
        (status = 400, body = Problem),
        (status = 404, body = Problem),
        (status = 409, body = Problem),
        (status = 429, body = Problem),
    )
)]
async fn agent_message_card(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Path((id, key)): Path<(Uuid, String)>,
    Json(req): Json<AgentMessage>,
) -> Result<Json<Card>, ApiError> {
    let (project, user) = agent(&principal, id)?;
    let c = card_of(&state, project, &key).await?;
    let thread = other_thread(&state, id, &c).await?;
    if req.message.trim().is_empty() {
        return Err(bad("the message is empty"));
    }
    write(&state, id).await?;
    let _queued = threads::submit(
        &state,
        thread,
        Message {
            text: req.message,
            attachments: None,
            model: None,
            effort: None,
            fast: None,
            compact: false,
            request_id: None,
            sent_by: format!("thread:{id}"),
        },
        if req.interrupt {
            SteerMode::Interrupt
        } else {
            SteerMode::Queue
        },
    )
    .await?;
    Ok(Json(card_body(&state, user, c.board_id, c.id).await?))
}

/// Stop a card's thread, as its Stop button does. Its card doesn't move on.
#[utoipa::path(
    post,
    path = "/v1/threads/{id}/board/cards/{card}/stop",
    tag = "boards",
    operation_id = "agent_stop_card",
    extensions(
        ("x-roles" = json!(["project:editor", "thread"])),
        ("x-resource" = json!({ "kind": "thread", "path": "id" })),
    ),
    params(("id" = Uuid, Path), ("card" = String, Path, description = "Its ID, or the end of it")),
    responses(
        (status = 200, body = Card),
        (status = 404, body = Problem),
        (status = 409, body = Problem),
        (status = 429, body = Problem),
    )
)]
async fn agent_stop_card(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Path((id, key)): Path<(Uuid, String)>,
) -> Result<Json<Card>, ApiError> {
    let (project, user) = agent(&principal, id)?;
    let c = card_of(&state, project, &key).await?;
    let thread = other_thread(&state, id, &c).await?;
    write(&state, id).await?;
    let db = db(&state)?;
    anastro_db::limit_recovery::cancel(db, thread).await?;
    db_boards::clear_thread_steps(db, thread).await?;
    threads::sidecar(&state)?
        .client
        .abort(&thread)
        .await
        .map_err(threads::from_agents)?;
    Ok(Json(card_body(&state, user, c.board_id, c.id).await?))
}

#[derive(Debug, Deserialize, IntoParams)]
struct ReadQuery {
    /// How many of the last messages (default 5, at most 50).
    last: Option<usize>,
}

/// The text of a log entry's message.
fn text_of(content: &Value) -> String {
    match content {
        Value::String(s) => s.clone(),
        Value::Array(parts) => parts
            .iter()
            .filter(|p| p["type"] == "text")
            .filter_map(|p| p["text"].as_str())
            .collect::<Vec<_>>()
            .join(""),
        _ => String::new(),
    }
}

/// What people and the agent said in a thread's log, oldest first.
pub(super) fn said(entries: &[Value]) -> Vec<CardMessage> {
    let mut out = Vec::new();
    for e in entries {
        for m in e["model"].as_array().into_iter().flatten() {
            let role = m["role"].as_str().unwrap_or("");
            if role != "user" && role != "assistant" {
                continue;
            }
            let text = text_of(&m["content"]);
            if text.trim().is_empty() || text.starts_with("<activity>") {
                continue;
            }
            out.push(CardMessage {
                role: role.to_owned(),
                text,
            });
        }
    }
    out
}

/// A card and what its thread said last: its latest answer and the last
/// messages.
#[utoipa::path(
    get,
    path = "/v1/threads/{id}/board/cards/{card}/read",
    tag = "boards",
    operation_id = "agent_read_card",
    extensions(
        ("x-roles" = json!(["project:viewer", "thread"])),
        ("x-resource" = json!({ "kind": "thread", "path": "id" })),
    ),
    params(("id" = Uuid, Path), ("card" = String, Path, description = "Its ID, or the end of it"), ReadQuery),
    responses((status = 200, body = CardRead), (status = 404, body = Problem), (status = 409, body = Problem))
)]
async fn agent_read_card(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Path((id, key)): Path<(Uuid, String)>,
    Query(q): Query<ReadQuery>,
) -> Result<Json<CardRead>, ApiError> {
    let (project, user) = agent(&principal, id)?;
    let c = card_of(&state, project, &key).await?;
    let card = card_bodies(&state, user, std::slice::from_ref(&c))
        .await?
        .remove(0);
    let Some(thread) = c.thread_id else {
        return Ok(Json(CardRead {
            card,
            answer: None,
            messages: vec![],
        }));
    };
    let page = threads::sidecar(&state)?
        .client
        .entries(&thread, None, None, Some(200), None)
        .await
        .map_err(threads::from_agents)?;
    let entries: Vec<Value> = page
        .entries
        .into_iter()
        .map(|e| Value::Object(e.entry))
        .collect();
    let messages = said(&entries);
    let answer = messages
        .iter()
        .rev()
        .find(|m| m.role == "assistant")
        .map(|m| m.text.clone());
    let last = q.last.unwrap_or(5).clamp(1, 50);
    let skip = messages.len().saturating_sub(last);
    Ok(Json(CardRead {
        card,
        answer,
        messages: messages.into_iter().skip(skip).collect(),
    }))
}

/// Say this thread's step is done (or blocked): it acts on the cards whose
/// step this thread is working on. A turn ending without it counts as done.
#[utoipa::path(
    post,
    path = "/v1/threads/{id}/board/step-done",
    tag = "boards",
    operation_id = "agent_step_done",
    extensions(
        ("x-roles" = json!(["project:editor", "thread"])),
        ("x-resource" = json!({ "kind": "thread", "path": "id" })),
    ),
    params(("id" = Uuid, Path)),
    request_body = StepDone,
    responses(
        (status = 200, body = StepDoneResult),
        (status = 400, body = Problem),
        (status = 409, description = "No step of this thread's is under way", body = Problem),
    )
)]
async fn agent_step_done(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Path(id): Path<Uuid>,
    Json(req): Json<StepDone>,
) -> Result<Json<StepDoneResult>, ApiError> {
    let (project, user) = agent(&principal, id)?;
    boards_on(&state, project).await?;
    let summary = req.summary.trim();
    if summary.len() > SUMMARY_MAX {
        return Err(bad("the summary is longer than 4 KiB"));
    }
    let db = db(&state)?;
    let cards = match req.verdict {
        StepVerdict::Done => db_boards::step_done(db, id, summary).await?,
        StepVerdict::Blocked => {
            if summary.is_empty() {
                return Err(bad("say why it's blocked in the summary"));
            }
            let blocked = db_boards::step_blocked(db, id, summary).await?;
            for c in &blocked {
                super::board_notices::card_blocked(&state, c, summary).await;
            }
            blocked
        }
        StepVerdict::Approve | StepVerdict::RequestChanges => {
            let reviewing = db_boards::reviewing(db, id).await?;
            if reviewing.is_empty() {
                return Err(conflict(
                    "approve and request_changes are a gate reviewer's verdicts, and this thread isn't reviewing a card",
                ));
            }
            let decision = if req.verdict == StepVerdict::Approve {
                ReviewChoice::Approve
            } else {
                ReviewChoice::RequestChanges
            };
            let mut out = Vec::new();
            for c in reviewing {
                let project = db_boards::project_of(db, c.board_id)
                    .await?
                    .ok_or_else(|| not_found("board"))?;
                out.push(
                    gates::decide(
                        &state,
                        project,
                        &c,
                        Decider::Agent(id),
                        ReviewCard {
                            decision,
                            comment: summary.to_owned(),
                        },
                    )
                    .await?,
                );
            }
            out
        }
    };
    if cards.is_empty() {
        return Err(conflict(
            "no board step of this thread's is under way: there's nothing to mark done; move its card with board_move",
        ));
    }
    Ok(Json(StepDoneResult {
        cards: card_bodies(&state, user, &cards).await?,
    }))
}

/// Make a card wait for another of the project's, or stop it waiting.
#[utoipa::path(
    post,
    path = "/v1/threads/{id}/board/cards/{card}/depend",
    tag = "boards",
    operation_id = "agent_depend",
    extensions(
        ("x-roles" = json!(["project:editor", "thread"])),
        ("x-resource" = json!({ "kind": "thread", "path": "id" })),
    ),
    params(("id" = Uuid, Path), ("card" = String, Path, description = "Its ID, or the end of it")),
    request_body = AgentDepend,
    responses(
        (status = 200, body = Card),
        (status = 404, body = Problem),
        (status = 409, description = "It would wait for itself", body = Problem),
        (status = 429, body = Problem),
    )
)]
async fn agent_depend(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Path((id, key)): Path<(Uuid, String)>,
    Json(req): Json<AgentDepend>,
) -> Result<Json<Card>, ApiError> {
    let (project, user) = agent(&principal, id)?;
    let c = card_of(&state, project, &key).await?;
    let on = card_of(&state, project, &req.on).await?;
    write(&state, id).await?;
    if req.remove {
        if !db_boards::remove_dependency(db(&state)?, c.id, on.id).await? {
            return Err(not_found("dependency"));
        }
    } else {
        depend(&state, project, c.id, on.id, user).await?;
    }
    Ok(Json(card_body(&state, user, c.board_id, c.id).await?))
}
