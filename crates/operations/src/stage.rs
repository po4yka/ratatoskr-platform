//! What a report says next to its status: the stage and the percentage of running work.
//!
//! The rank of the status puts two statuses in order, but nothing in a stage name does. So the
//! instant that the producer gave the report decides, and `operations.operations.reported_at` keeps
//! the newest one. The bus delivers late and twice, and without that instant an old report would move
//! the stage back.

use platform_persistence::PersistenceError;
use ratatoskr_operation_contracts::OperationStatus;
use uuid::Uuid;

use crate::transition::Transition;
use crate::{Operation, OperationError};

/// One report about an operation, from a service or from Platform itself.
#[derive(Debug, Clone, Copy)]
pub struct StatusReport<'a> {
    /// The status that the work has reached.
    pub status: OperationStatus,
    /// The display phase. `None` leaves the recorded one.
    pub stage: Option<&'a str>,
    /// Bounded progress. `None` leaves the recorded one.
    pub progress_percent: Option<u8>,
    /// A user-safe message for the progress history.
    pub message: Option<&'a str>,
    /// When the producer made the report. Without it the report cannot be put in order, so it can
    /// advance the status and never changes the stage alone.
    pub reported_at: Option<jiff::Timestamp>,
}

impl StatusReport<'_> {
    /// Whether the report says something about the stage or the percentage that is not recorded.
    fn has_news(&self, current: &Operation) -> bool {
        self.stage
            .is_some_and(|stage| current.stage.as_deref() != Some(stage))
            || self
                .progress_percent
                .is_some_and(|percent| current.progress_percent != Some(i16::from(percent)))
    }
}

/// Apply a report that repeats the status of an operation that has not ended. `newest` is the
/// instant of the newest report so far. The caller holds the row lock.
///
/// The status and its time stay. A newer report that only repeats what is recorded moves the
/// instant and nothing else, so that a report from before it cannot change the stage afterwards.
pub(crate) async fn record_stage(
    transaction: &mut sqlx::PgTransaction<'_>,
    current: &Operation,
    report: &StatusReport<'_>,
    newest: Option<time::OffsetDateTime>,
    now: jiff::Timestamp,
) -> Result<Transition, OperationError> {
    let has_news = report.has_news(current);
    let Some(reported_at) = report.reported_at else {
        return Ok(Transition::Duplicate);
    };
    // PostgreSQL keeps microseconds, so finer digits must not make a repeated report newer.
    let is_newer = newest.is_none_or(|newest| {
        reported_at.as_microsecond() > crate::from_offset(newest).as_microsecond()
    });
    if !is_newer {
        return Ok(if has_news {
            Transition::Stale
        } else {
            Transition::Duplicate
        });
    }

    sqlx::query(
        "update operations.operations
            set stage = coalesce($2, stage), progress_percent = coalesce($3, progress_percent),
                reported_at = $4
          where operation_id = $1",
    )
    .bind(current.operation_id)
    .bind(report.stage)
    .bind(report.progress_percent.map(i16::from))
    .bind(crate::to_offset(reported_at))
    .execute(&mut **transaction)
    .await
    .map_err(PersistenceError::Query)?;
    if !has_news {
        return Ok(Transition::Duplicate);
    }
    append_entry(transaction, current.operation_id, report, now).await?;
    Ok(Transition::Progress)
}

/// Append one entry to the progress history, which the event stream of the operation replays.
pub(crate) async fn append_entry(
    transaction: &mut sqlx::PgTransaction<'_>,
    operation_id: Uuid,
    report: &StatusReport<'_>,
    now: jiff::Timestamp,
) -> Result<(), OperationError> {
    sqlx::query(
        "insert into operations.operation_progress
             (progress_id, operation_id, observed_at, status, stage, progress_percent, message)
         values ($1, $2, $3, $4, $5, $6, $7)",
    )
    .bind(Uuid::now_v7())
    .bind(operation_id)
    .bind(crate::to_offset(now))
    .bind(crate::status_str(report.status))
    .bind(report.stage)
    .bind(report.progress_percent.map(i16::from))
    .bind(report.message)
    .execute(&mut **transaction)
    .await
    .map_err(PersistenceError::Query)?;
    Ok(())
}
