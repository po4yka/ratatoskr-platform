//! The loop that reads feeds and captures their entries (ADR-0020).

use std::sync::Arc;
use std::time::Duration;

use platform_feeds::ReadStep;
use platform_public_api::ApiState;
use platform_public_api::feed_reader::FeedReaderClient;
use sqlx::PgPool;

/// The pause between two reads while more than one feed is due.
const NEXT: Duration = Duration::from_secs(1);
/// How often the loop looks for a feed that is due, and for room for a capture.
const IDLE: Duration = Duration::from_secs(5);
/// The pause while the extractor or the database does not answer.
const AWAY: Duration = Duration::from_mins(1);

/// Read the feeds that are due, one after another, and capture what waits, forever.
///
/// A stop of Edge cuts a read off. Its feed is due again after [`platform_feeds::LEASE`].
/// Without a reader there is no loop.
pub(crate) fn spawn(pool: &PgPool, state: &ApiState) -> Option<tokio::task::JoinHandle<()>> {
    let pool = pool.clone();
    let reader = Arc::clone(state.feed_reader.as_ref()?);
    let daily_captures = state.feeds_daily_captures;
    Some(tokio::spawn(async move {
        let mut away = false;
        loop {
            let pause = match step(&pool, &reader, daily_captures).await {
                Ok(ReadStep::Done) => NEXT,
                Ok(ReadStep::Idle) => IDLE,
                Ok(ReadStep::ReaderUnavailable) => {
                    if !away {
                        tracing::warn!("the extractor reads no feeds now");
                    }
                    AWAY
                }
                Err(error) => {
                    tracing::warn!(%error, "the feeds could not be read");
                    AWAY
                }
            };
            away = pause == AWAY;
            tokio::time::sleep(pause).await;
        }
    }))
}

async fn step(
    pool: &PgPool,
    reader: &FeedReaderClient,
    daily_captures: i32,
) -> Result<ReadStep, platform_feeds::FeedError> {
    platform_feeds::capture_waiting(pool, daily_captures, jiff::Timestamp::now()).await?;
    platform_feeds::read_due(pool, reader, jiff::Timestamp::now()).await
}
