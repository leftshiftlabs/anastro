//! Review gates (docs/board-automation.md §5): a column that holds its
//! cards until the right people approve, after an optional agent review.
//!
//! A gate asks when a card's step in its column is done, or when a card
//! enters it if it has no step: it starts its agent reviewer (a sub-agent
//! of the card's thread) if it has one, else waits on people. Until the
//! card is approved no move takes it out of the column, whoever makes it;
//! a project owner may force it past, which is recorded. Asking for
//! changes sends the comment to the card's thread and runs the column's
//! step again, so the gate asks again when it's done.

use std::collections::HashMap;

use anastro_api_types::boards::{
    AgentReview, CardReview, ColumnGate, ReviewCard, ReviewChoice, ReviewDecision, ReviewState,
};
use anastro_api_types::threads::{SpawnSubagent, SteerMode, SubagentMachines};
use anastro_db::boards::{self as db_boards};
use anastro_db::threads::{self as db_threads, ProjectRole};
use axum::http::StatusCode;
use uuid::Uuid;

use super::boards::{Pass, bad, conflict, move_to, not_found};
use super::threads::{self, Message};
use super::{db, subagents};
use crate::{ApiError, AppState};

/// The problem type of a move a gate holds.
pub const GATE_PENDING: &str = "urn:anastro:problem:gate-pending";

pub const PROMPT_MAX: usize = 16 << 10;
const COMMENT_MAX: usize = 16 << 10;

/// A column's gate, as stored.
pub fn gate_of(column: &db_boards::Column) -> Option<ColumnGate> {
    column
        .gate
        .as_ref()
        .and_then(|g| serde_json::from_value(g.clone()).ok())
}

/// Check a gate before it's stored: named approvers who are editors, a
/// sensible count, a prompt of bounded size.
pub async fn validate(state: &AppState, project: Uuid, g: &ColumnGate) -> Result<(), ApiError> {
    if g.required == 0 {
        return Err(bad("a gate needs at least one approval"));
    }
    if let Some(people) = &g.approvers {
        if people.is_empty() {
            return Err(bad(
                "name at least one approver, or leave approvers out for any editor",
            ));
        }
        let mut unique = people.clone();
        unique.sort();
        unique.dedup();
        if g.required as usize > unique.len() {
            return Err(bad(format!(
                "{} approvals can't come from {} approvers",
                g.required,
                unique.len()
            )));
        }
        let db = db(state)?;
        for p in &unique {
            if db_threads::project_role(db, *p, project)
                .await?
                .is_none_or(|r| r < ProjectRole::Editor)
            {
                return Err(bad(format!("approver {p} isn't an editor of the project")));
            }
        }
    }
    if let Some(a) = &g.agent
        && (a.prompt.trim().is_empty() || a.prompt.len() > PROMPT_MAX)
    {
        return Err(bad("an agent review needs a prompt of at most 16 KiB"));
    }
    Ok(())
}

/// Why `user` may not decide on `card` at its gate, if they may not.
async fn barred(
    state: &AppState,
    project: Uuid,
    gate: &ColumnGate,
    card: &db_boards::Card,
    decided: &[db_boards::Review],
    user: Uuid,
) -> Result<Option<&'static str>, ApiError> {
    let db = db(state)?;
    if db_threads::project_role(db, user, project)
        .await?
        .is_none_or(|r| r < ProjectRole::Editor)
    {
        return Ok(Some("only the project's editors review"));
    }
    if gate.approvers.as_ref().is_some_and(|a| !a.contains(&user)) {
        return Ok(Some("you aren't one of this gate's approvers"));
    }
    if card.created_by == Some(user) || card.entered_by == Some(user) {
        return Ok(Some(
            "you made this card or moved it here: someone else reviews it",
        ));
    }
    if let Some(t) = card.thread_id
        && db_threads::get(db, t)
            .await?
            .is_some_and(|t| t.acting_as == user)
    {
        return Ok(Some("its thread acts as you: someone else reviews it"));
    }
    if decided
        .iter()
        .any(|r| r.user_id == Some(user) && r.decision == "approve")
    {
        return Ok(Some("you've approved it already"));
    }
    Ok(None)
}

fn approvals(decided: &[db_boards::Review]) -> u32 {
    decided.iter().filter(|r| r.decision == "approve").count() as u32
}

fn review_state(s: &str) -> Option<ReviewState> {
    Some(match s {
        "agent" => ReviewState::Agent,
        "pending" => ReviewState::Pending,
        "approved" => ReviewState::Approved,
        "changes_requested" => ReviewState::ChangesRequested,
        _ => return None,
    })
}

/// Each card's review, as `user` sees it: what it waits on and whether they
/// may decide or force it.
pub async fn review_bodies(
    state: &AppState,
    user: Uuid,
    cards: &[db_boards::Card],
) -> Result<HashMap<Uuid, CardReview>, ApiError> {
    let db = db(state)?;
    let gated: Vec<&db_boards::Card> = cards.iter().filter(|c| c.review.is_some()).collect();
    let mut out = HashMap::new();
    if gated.is_empty() {
        return Ok(out);
    }
    let ids: Vec<Uuid> = gated.iter().map(|c| c.id).collect();
    let mut decided: HashMap<Uuid, Vec<db_boards::Review>> = HashMap::new();
    for r in db_boards::reviews(db, &ids).await? {
        decided.entry(r.card_id).or_default().push(r);
    }
    let boards: Vec<Uuid> = {
        let mut b: Vec<Uuid> = gated.iter().map(|c| c.board_id).collect();
        b.sort();
        b.dedup();
        b
    };
    let columns: HashMap<Uuid, db_boards::Column> = db_boards::columns(db, &boards)
        .await?
        .into_iter()
        .map(|c| (c.id, c))
        .collect();
    let mut projects: HashMap<Uuid, Uuid> = HashMap::new();
    for b in &boards {
        if let Some(p) = db_boards::project_of(db, *b).await? {
            projects.insert(*b, p);
        }
    }
    let names: HashMap<Uuid, String> = {
        let mut m = HashMap::new();
        for p in projects.values() {
            for member in anastro_db::orgs::project_members(db, *p).await? {
                m.insert(member.user_id, member.name);
            }
        }
        m
    };
    for c in gated {
        let (Some(column), Some(project)) = (columns.get(&c.column_id), projects.get(&c.board_id))
        else {
            continue;
        };
        let Some(gate) = gate_of(column) else {
            continue;
        };
        let Some(state_) = c.review.as_deref().and_then(review_state) else {
            continue;
        };
        let mine = decided.remove(&c.id).unwrap_or_default();
        let open = state_ == ReviewState::Pending
            || (state_ == ReviewState::ChangesRequested && column.prompt.is_none());
        let can_decide = open
            && barred(state, *project, &gate, c, &mine, user)
                .await?
                .is_none();
        let can_force = state_ != ReviewState::Approved
            && db_threads::project_role(db, user, *project)
                .await?
                .is_some_and(|r| r == ProjectRole::Owner);
        let waiting_on = match (state_, &gate.approvers) {
            (ReviewState::Agent, _) => vec!["agent reviewer".to_owned()],
            (ReviewState::Approved, _) => vec![],
            (_, None) => vec!["any editor".to_owned()],
            (_, Some(people)) => people
                .iter()
                .filter(|p| {
                    !mine
                        .iter()
                        .any(|r| r.user_id == Some(**p) && r.decision == "approve")
                })
                .filter(|p| c.created_by != Some(**p) && c.entered_by != Some(**p))
                .map(|p| names.get(p).cloned().unwrap_or_else(|| p.to_string()))
                .collect(),
        };
        let decisions = mine
            .iter()
            .map(|r| ReviewDecision {
                by: r.name.clone().unwrap_or_else(|| {
                    if r.user_id.is_none() {
                        "agent reviewer".into()
                    } else {
                        "someone".into()
                    }
                }),
                user: r.user_id,
                decision: r.decision.clone(),
                comment: r.comment.clone(),
                at: r.at,
            })
            .collect();
        out.insert(
            c.id,
            CardReview {
                state: state_,
                approvals: approvals(&mine),
                required: gate.required,
                waiting_on,
                can_decide,
                can_force,
                reviewer_thread: c.reviewer_thread,
                decisions,
                forced_by: c.forced_by.and_then(|u| names.get(&u).cloned()),
            },
        );
    }
    Ok(out)
}

/// The task an agent reviewer starts with.
fn reviewer_task(a: &AgentReview, card: &db_boards::Card, column: &str) -> String {
    let mut t = format!(
        "You review the card \"{}\" at the {column} column's gate, before people do. {}\n\n",
        card.title, a.prompt
    );
    if let Some(s) = card
        .step_summary
        .as_deref()
        .filter(|s| !s.trim().is_empty())
    {
        t.push_str("What the card's agent said it did:\n\n");
        t.push_str(s.trim());
        t.push_str("\n\n");
    }
    t.push_str(
        "Read the work (the machines here are copies of the card's thread's, as they are now). Then call \
         board_step_done with verdict approve, or request_changes, with your comments as the summary: what \
         must change, and why. Ending without a verdict counts as asking for changes.",
    );
    t
}

/// The gate asks for review of a card that finished its column's step, or
/// entered a column without one: its agent reviewer first, if it has one
/// and the card has a thread, else people.
pub async fn ask(
    state: &AppState,
    card: &db_boards::Card,
    column: &db_boards::Column,
    gate: &ColumnGate,
) -> Result<db_boards::Card, ApiError> {
    let db = db(state)?;
    if let (Some(a), Some(thread)) = (&gate.agent, card.thread_id)
        && let Some(t) = db_threads::get(db, thread).await?
    {
        let req = SpawnSubagent {
            task: reviewer_task(a, card, &column.name),
            title: Some(format!("Review: {}", card.title)),
            model: a.model.clone(),
            effort: a.effort,
            machines: SubagentMachines::Copy,
            lend: vec![],
        };
        let call = format!("gate:{}:{}", card.id, card.review_round + 1);
        match subagents::spawn(state, &t, req, Some(call)).await {
            Ok((_, sub)) => {
                return db_boards::gate_ask(db, card.id, "agent", Some(sub.thread.id))
                    .await?
                    .ok_or_else(|| not_found("card"));
            }
            Err(e) => {
                tracing::warn!(card = %card.id, error = ?e.detail, "starting a gate's agent reviewer; asking people");
            }
        }
    }
    db_boards::gate_ask(db, card.id, "pending", None)
        .await?
        .ok_or_else(|| not_found("card"))
}

/// Who decides at a gate.
pub enum Decider {
    Person(Uuid),
    /// The agent reviewer, by its thread.
    Agent(Uuid),
}

/// Approve, or ask for changes on, a card at its column's gate.
pub async fn decide(
    state: &AppState,
    project: Uuid,
    card: &db_boards::Card,
    who: Decider,
    req: ReviewCard,
) -> Result<db_boards::Card, ApiError> {
    let db = db(state)?;
    let column = db_boards::column(db, card.board_id, card.column_id)
        .await?
        .ok_or_else(|| not_found("column"))?;
    let gate = gate_of(&column).ok_or_else(|| conflict("the card's column has no gate"))?;
    let comment = req.comment.trim();
    if comment.len() > COMMENT_MAX {
        return Err(bad("the comment is longer than 16 KiB"));
    }
    let decided = db_boards::reviews(db, &[card.id]).await?;
    let (user, reviewer) = match who {
        Decider::Person(u) => {
            match card.review.as_deref() {
                Some("changes_requested") if column.prompt.is_some() => {
                    return Err(conflict(
                        "changes were requested and its step runs again: it's reviewed once that's done",
                    ));
                }
                Some("pending" | "changes_requested") => {}
                Some("agent") => {
                    return Err(conflict(
                        "its agent reviewer is still at work: people review after it",
                    ));
                }
                Some("approved") => return Err(conflict("it's approved already")),
                _ => return Err(conflict("it isn't waiting for review")),
            }
            if let Some(why) = barred(state, project, &gate, card, &decided, u).await? {
                return Err(ApiError::new(StatusCode::FORBIDDEN, why));
            }
            (Some(u), None)
        }
        Decider::Agent(t) => {
            if card.review.as_deref() != Some("agent") || card.reviewer_thread != Some(t) {
                return Err(conflict("this thread isn't reviewing that card"));
            }
            (None, Some(t))
        }
    };
    match req.decision {
        ReviewChoice::Approve => {
            let n = approvals(&decided) + 1;
            let next = if n >= gate.required {
                "approved"
            } else {
                "pending"
            };
            let c = db_boards::decide(db, card, user, reviewer, "approve", comment, next)
                .await?
                .ok_or_else(|| {
                    conflict("the card changed during review; reload it and try again")
                })?;
            if next == "approved" {
                advance(state, project, &c, &column, user).await;
            }
            Ok(c)
        }
        ReviewChoice::RequestChanges => {
            if comment.is_empty() {
                return Err(bad("say what should change"));
            }
            let c = db_boards::decide(
                db,
                card,
                user,
                reviewer,
                "request_changes",
                comment,
                "changes_requested",
            )
            .await?
            .ok_or_else(|| conflict("the card changed during review; reload it and try again"))?;
            let by = match user {
                Some(u) => db_boards::user_name(db, u)
                    .await?
                    .unwrap_or_else(|| "a reviewer".into()),
                None => "the agent reviewer".into(),
            };
            send_changes(state, &c, &column, &by, comment).await?;
            Ok(c)
        }
    }
}

/// The comment to the card's thread, with the column's step again if it
/// has one, so the gate asks again once it's done.
async fn send_changes(
    state: &AppState,
    card: &db_boards::Card,
    column: &db_boards::Column,
    by: &str,
    comment: &str,
) -> Result<(), ApiError> {
    let Some(thread) = card.thread_id else {
        return Ok(());
    };
    let db = db(state)?;
    let mut text = format!("Changes requested at {} by {by}:\n\n{comment}", column.name);
    if let Some(p) = &column.prompt {
        text.push_str("\n\n---\n\n");
        text.push_str(p);
        db_boards::step_again(db, card.id).await?;
    }
    let sent_by = card
        .entered_by
        .map_or_else(|| "board".to_owned(), |u| format!("user:{u}"));
    let sent = threads::submit_board(
        state,
        thread,
        Message {
            text,
            attachments: None,
            model: column.model.clone(),
            effort: column.effort.as_deref().and_then(threads::effort),
            fast: None,
            compact: false,
            request_id: Some(format!("gate:{}:{}:changes", card.id, card.review_round)),
            sent_by,
        },
        SteerMode::Queue,
    )
    .await;
    if let Err(e) = sent {
        if column.prompt.is_some() {
            db_boards::clear_step(db, card.id).await?;
        }
        return Err(e);
    }
    Ok(())
}

/// Once approved, a `when_done` step's card moves on at once, as whoever
/// approved it last (or moved it in, for an agent's approval).
async fn advance(
    state: &AppState,
    project: Uuid,
    card: &db_boards::Card,
    column: &db_boards::Column,
    by: Option<Uuid>,
) {
    let Some(by) = by.or(card.entered_by) else {
        return;
    };
    let Ok(db) = db(state) else {
        return;
    };
    let Ok(columns) = db_boards::columns(db, &[card.board_id]).await else {
        return;
    };
    let Some(at) = columns.iter().position(|c| c.id == column.id) else {
        return;
    };
    let actions = super::boards::completion_actions(column);
    if let Ok(actions_json) = serde_json::to_value(&actions)
        && let Err(e) = db_boards::completion_controls(db, card.id, &actions_json).await
    {
        tracing::warn!(card = %card.id, error = %e, "applying completion controls");
        return;
    }
    let Some(next) = super::boards::action_target(&actions, &columns, at) else {
        return;
    };
    if let Err(e) = move_to(state, project, card, next, None, by, Pass::Nothing).await {
        tracing::warn!(card = %card.id, error = ?e.detail, "moving an approved card on");
    }
}

/// Hold a move out of a gated column the card isn't approved in, unless a
/// project owner forces it, which is recorded.
pub async fn hold(
    state: &AppState,
    project: Uuid,
    card: &db_boards::Card,
    pass: &Pass,
) -> Result<(), ApiError> {
    let db = db(state)?;
    let Some(column) = db_boards::column(db, card.board_id, card.column_id).await? else {
        return Ok(());
    };
    let Some(gate) = gate_of(&column) else {
        return Ok(());
    };
    if card.review.as_deref() == Some("approved") {
        return Ok(());
    }
    if let Pass::Rule(why) = pass {
        db_boards::decide(db, card, None, None, "pull_request", why, "approved")
            .await?
            .ok_or_else(|| conflict("the card changed during review; reload it and try again"))?;
        return Ok(());
    }
    if let Pass::Force(by) = *pass {
        if db_threads::project_role(db, by, project)
            .await?
            .is_none_or(|r| r < ProjectRole::Owner)
        {
            return Err(ApiError::new(
                StatusCode::FORBIDDEN,
                "only the project's owners force a card past a gate",
            ));
        }
        db_boards::decide(db, card, Some(by), None, "force", "", "approved")
            .await?
            .ok_or_else(|| conflict("the card changed during review; reload it and try again"))?;
        return Ok(());
    }
    let waiting = review_bodies(state, Uuid::nil(), std::slice::from_ref(card))
        .await?
        .remove(&card.id)
        .map(|r| r.waiting_on.join(", "))
        .filter(|w| !w.is_empty())
        .unwrap_or_else(|| {
            if gate.approvers.is_none() {
                "any editor".into()
            } else {
                "its approvers".into()
            }
        });
    let what = match card.review.as_deref() {
        Some("changes_requested") => "changes were requested".to_owned(),
        Some("agent") => "its agent reviewer is at work".to_owned(),
        Some("pending") => format!("it waits on {waiting}"),
        _ => "its review hasn't started".to_owned(),
    };
    Err(ApiError {
        type_: Some(GATE_PENDING),
        ..ApiError::new(
            StatusCode::CONFLICT,
            format!(
                "{} holds its cards until they're approved, and {what}",
                column.name
            ),
        )
    })
}

/// Agent reviewers that stopped without a verdict count as asking for
/// changes, so a broken reviewer never lets work through.
pub async fn silent_reviewers(state: &AppState) -> Result<(), ApiError> {
    let db = db(state)?;
    for card in db_boards::silent_reviewers(db).await? {
        let Some(project) = db_boards::project_of(db, card.board_id).await? else {
            continue;
        };
        let Some(reviewer) = card.reviewer_thread else {
            db_boards::gate_ask(db, card.id, "pending", None).await?;
            continue;
        };
        if let Err(e) = decide(
            state,
            project,
            &card,
            Decider::Agent(reviewer),
            ReviewCard {
                decision: ReviewChoice::RequestChanges,
                comment: "The reviewer gave no verdict.".into(),
            },
        )
        .await
        {
            tracing::warn!(card = %card.id, error = ?e.detail, "a silent agent reviewer");
        }
    }
    Ok(())
}
