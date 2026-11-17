//! Board notices (docs/board-automation.md §7).

use anastro_db::sources::Source;

use crate::AppState;

/// A source stopped syncing: its creator hears once.
pub async fn source_failed(_state: &AppState, s: &Source, error: &str) {
    tracing::info!(source = %s.id, error, "a board source stopped syncing");
}
