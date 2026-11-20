//! Pull request rules (docs/board-automation.md §6.2): a column may send its
//! cards on when their thread's pull requests merge, or close unmerged. The
//! board worker reads card threads' pull requests from GitHub, as the app,
//! when a webhook marks them and every few minutes while they're open, keeps
//! their state for the cards, and moves cards whose pull requests are all
//! done, through their column's gate: a merge on GitHub is a decision made
//! there.

use anastro_db::boards::{self as db_boards};
use anastro_db::threads::{self as db_threads, ProjectRole};

use super::boards::{Pass, move_to};
use super::db;
use crate::{ApiError, AppState};

/// How long an open pull request's state stands before it's read again.
const STALE: time::Duration = time::Duration::minutes(5);
/// Pull requests read in one pass of the worker.
const READS: i64 = 20;

pub async fn run(state: &AppState) -> Result<(), ApiError> {
    read(state).await?;
    apply(state).await
}

/// Read what GitHub says of card threads' pull requests that need it.
async fn read(state: &AppState) -> Result<(), ApiError> {
    if state.integrations.is_none() {
        return Ok(());
    }
    let db = db(state)?;
    for pull in db_boards::pulls_to_read(db, STALE, READS).await? {
        match super::integrations::pulls::card_pull_state(
            state,
            pull.project_id,
            &pull.repo,
            pull.number as u64,
        )
        .await
        {
            Ok((s, checks)) => db_boards::set_pull_state(db, &pull, s, checks).await?,
            Err(e) => {
                tracing::debug!(repo = pull.repo, number = pull.number, error = ?e.detail, "reading a card's pull request");
                db_boards::pull_read_failed(db, &pull).await?;
            }
        }
    }
    Ok(())
}

/// Move cards whose pull requests are all merged or closed, as whoever
/// moved them into their column, while they still may.
async fn apply(state: &AppState) -> Result<(), ApiError> {
    let db = db(state)?;
    for (card, to, why) in db_boards::rule_cards(db).await? {
        let Some(project) = db_boards::project_of(db, card.board_id).await? else {
            continue;
        };
        let Some(by) = card.entered_by.or(card.created_by) else {
            continue;
        };
        db_boards::set_rule_moved(db, card.id).await?;
        if db_threads::project_role(db, by, project)
            .await?
            .is_none_or(|r| r < ProjectRole::Editor)
        {
            continue;
        }
        let pass = Pass::Rule(format!("Its pull request {why} on GitHub."));
        match move_to(state, project, &card, to, None, by, pass).await {
            Ok((moved, _)) => db_boards::set_rule_moved(db, moved.id).await?,
            Err(e) => {
                tracing::warn!(card = %card.id, error = ?e.detail, "a pull request rule's move")
            }
        }
    }
    Ok(())
}
