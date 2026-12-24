//! The three projection consumers of Edge, each supervised on its own.
//!
//! A consumer that stops is logged at once with its error, keeps the process unready while it is
//! down, and is started again with a bounded backoff. The other two keep running.

use std::panic::AssertUnwindSafe;
use std::sync::Arc;
use std::time::Duration;

use futures_util::FutureExt as _;
use platform_eventing::consumer::{self, ConsumerReport, Handler};
use platform_eventing::{EDGE_PROJECTION_CONSUMER, EventingError, NatsPublisher, StreamSpec};
use platform_http::{Projection, RuntimeState};
use platform_public_api::site_events::{
    SITE_EVENTS_CONSUMER, SITE_EVENTS_SUBJECTS, SiteEditConflicts, SiteEditReports,
    SiteEventProjection,
};
use sqlx::PgPool;
use tokio::task::JoinHandle;
use tokio::time::Instant;

/// The wait before the first restart. Each failure in a row doubles it.
const RESTART_FIRST: Duration = Duration::from_secs(1);

/// The longest wait before a restart. A consumer that ran at least this long starts again at
/// [`RESTART_FIRST`].
const RESTART_MAX: Duration = Duration::from_secs(60);

/// Apply inbound progress events, and the conflict events of notes (OBS-024), to the operation
/// projection, and the site events (SITE-027) to the site event stream, forever. The conflict and
/// site event durables are created by their consumers, like `platform_schedule_registration`.
pub(crate) fn spawn(
    pool: &PgPool,
    publisher: &NatsPublisher,
    state: &platform_public_api::ApiState,
) -> Vec<JoinHandle<()>> {
    let source = Source {
        pool: pool.clone(),
        publisher: publisher.clone(),
        health: Arc::clone(&state.health),
    };
    // The two projections of operations also send the edit events of a site (SITE-027).
    let hub = &state.site_events;
    vec![
        source.clone().spawn(
            Projection::OperationReports,
            EDGE_PROJECTION_CONSUMER,
            &["evt.platform.operation.reported.v1"],
            SiteEditReports {
                hub: Arc::clone(hub),
            },
        ),
        source.clone().spawn(
            Projection::NotesConflicts,
            platform_eventing::NOTES_CONFLICT_CONSUMER,
            &[platform_eventing::NOTES_CONFLICT_SUBJECTS],
            SiteEditConflicts {
                hub: Arc::clone(hub),
            },
        ),
        source.spawn(
            Projection::SiteEvents,
            SITE_EVENTS_CONSUMER,
            &SITE_EVENTS_SUBJECTS,
            SiteEventProjection {
                hub: Arc::clone(hub),
            },
        ),
    ]
}

/// What every projection consumer needs.
#[derive(Clone)]
struct Source {
    pool: PgPool,
    publisher: NatsPublisher,
    health: Arc<RuntimeState>,
}

impl Source {
    fn spawn<H: Handler + 'static>(
        self,
        projection: Projection,
        durable: &'static str,
        filters: &'static [&'static str],
        handler: H,
    ) -> JoinHandle<()> {
        // Down until the first subscription is open, so a process that never got one is not ready.
        self.health.set_projection_running(projection, false);
        tokio::spawn(async move {
            supervise(projection, &self.health, || async {
                let messages = consumer::subscribe(
                    self.publisher.context(),
                    &StreamSpec::event_stream(),
                    durable,
                    filters,
                )
                .await?;
                self.health.set_projection_running(projection, true);
                consumer::consume(messages, &self.pool, &handler, std::future::pending()).await
            })
            .await;
        })
    }
}

/// Run `consumer` again each time it ends, forever. `consumer` itself reports that it is running,
/// once its subscription is open.
async fn supervise<F, R>(projection: Projection, health: &RuntimeState, consumer: F)
where
    F: Fn() -> R,
    R: Future<Output = Result<ConsumerReport, EventingError>>,
{
    let mut wait = RESTART_FIRST;
    loop {
        let started = Instant::now();
        // Nothing awaits this task, so a panic of a handler would otherwise end it in silence.
        let outcome = AssertUnwindSafe(consumer()).catch_unwind().await;
        health.set_projection_running(projection, false);
        if started.elapsed() >= RESTART_MAX {
            wait = RESTART_FIRST;
        }
        let error = match outcome {
            Ok(Ok(_)) => "it ended without an error".to_owned(),
            Ok(Err(error)) => error.to_string(),
            Err(_) => "it panicked".to_owned(),
        };
        tracing::error!(
            projection = projection.as_str(),
            %error,
            restart_in_seconds = wait.as_secs(),
            "a projection consumer stopped",
        );
        tokio::time::sleep(wait).await;
        wait = (wait * 2).min(RESTART_MAX);
    }
}

#[cfg(test)]
#[allow(clippy::panic, reason = "assertions in a test module")]
mod tests {
    use std::sync::Mutex;

    use platform_core::RuntimeRole;

    use super::*;

    /// The starts of a consumer whose run number `n` lasts `lasts(n)`, in seconds from the first,
    /// observed for `window` of paused time.
    async fn starts(window: Duration, lasts: impl Fn(usize) -> Duration) -> Vec<u64> {
        let health = RuntimeState::new(RuntimeRole::Edge);
        let begin = Instant::now();
        let starts = Mutex::new(Vec::new());
        let supervised = supervise(Projection::SiteEvents, &health, || {
            let run = starts.lock().map_or(0, |mut starts| {
                starts.push(begin.elapsed().as_secs());
                starts.len()
            });
            let lasts = lasts(run);
            async move {
                tokio::time::sleep(lasts).await;
                assert!(run != 2, "the second run panics");
                Err(EventingError::Bus("down".to_owned()))
            }
        });
        let _ = tokio::time::timeout(window, supervised).await;
        starts.into_inner().unwrap_or_default()
    }

    /// The wait doubles up to its bound, and a run that panics is one more failure.
    #[tokio::test(start_paused = true)]
    async fn the_wait_doubles_up_to_the_bound() {
        assert_eq!(
            starts(Duration::from_secs(190), |_| Duration::ZERO).await,
            [0, 1, 3, 7, 15, 31, 63, 123, 183]
        );
    }

    /// A consumer that ran for the longest wait is healthy, so its next failure starts at the
    /// shortest wait again.
    #[tokio::test(start_paused = true)]
    async fn a_long_run_resets_the_wait() {
        let lasts = |run| {
            if run == 4 {
                RESTART_MAX
            } else {
                Duration::ZERO
            }
        };
        assert_eq!(
            starts(Duration::from_secs(70), lasts).await,
            [0, 1, 3, 7, 68, 70]
        );
    }
}
