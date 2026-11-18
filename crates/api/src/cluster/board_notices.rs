//! Board notices (docs/board-automation.md §7).

use anastro_db::sources::Source;

use crate::AppState;

/// A source stopped syncing: its creator hears once.
pub async fn source_failed(_state: &AppState, s: &Source, error: &str) {
    tracing::info!(source = %s.id, error, "a board source stopped syncing");
}

/// A trigger's run failed; `streak` in a row.
pub async fn trigger_failed(
    _state: &AppState,
    t: &anastro_db::triggers::Trigger,
    error: &str,
    streak: i32,
) {
    tracing::info!(trigger = %t.id, error, streak, "a trigger's run failed");
}

/// A trigger was skipped five times in a row.
pub async fn trigger_skipped(_state: &AppState, t: &anastro_db::triggers::Trigger) {
    tracing::info!(trigger = %t.id, "a trigger was skipped five times in a row");
}

/// A trigger turned itself off: its creator can't run it any more.
pub async fn trigger_disabled(_state: &AppState, t: &anastro_db::triggers::Trigger) {
    tracing::info!(trigger = %t.id, "a trigger turned off: its creator lost access");
}
