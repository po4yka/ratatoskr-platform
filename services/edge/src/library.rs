//! The loop that carries out the deletions from the library (`docs/specs/library-deletion.md`).

use std::sync::Arc;
use std::time::Duration;

use platform_public_api::{ApiState, library_removal};

/// How often the loop looks for a deletion whose next try is due. A new one wakes it at once.
const IDLE: Duration = Duration::from_secs(5);
/// The pause after the database failed.
const AWAY: Duration = Duration::from_mins(1);

/// Carry out what is due, one step after another, forever.
///
/// A stop of Edge cuts a step off. It is made again, and each service answers the same request again.
pub(crate) fn spawn(state: &Arc<ApiState>) -> tokio::task::JoinHandle<()> {
    let state = Arc::clone(state);
    tokio::spawn(async move {
        loop {
            match library_removal::run_next(&state).await {
                Ok(true) => {}
                // The end of the wait and a new deletion mean the same: look again.
                Ok(false) => {
                    let _ = tokio::time::timeout(IDLE, state.library_work.notified()).await;
                }
                Err(error) => {
                    tracing::warn!(%error, "a deletion from the library could not be carried out");
                    tokio::time::sleep(AWAY).await;
                }
            }
        }
    })
}
