//! The stale-operation reaper: `ARCHITECTURE.md` S14's reconciliation, ADR-0014's reading of it.
//!
//! An operation whose worker died — a crashed extractor, a lost progress event, a command nobody
//! consumed — otherwise stays `accepted` or `running` forever. This pass terminates such
//! operations through the ONE transition applier, so a client polling the operation or streaming
//! its events sees a truthful end instead of an open one. The end is `failed`, or
//! `partially_succeeded` when a result is already recorded: the document of a capture whose
//! analysis never ended is saved and readable.
//!
//! Liveness is the newest observed fact about an operation — `greatest(status_changed_at,
//! max(operation_progress.observed_at))` — and not the status-change time alone, because
//! `status_changed_at` moves only on an applied ADVANCE. A worker that reports a new stage or a new
//! percentage under the same status adds a progress entry, so it is alive. A worker that repeats the
//! same report adds none, so silence and a repetition count the same.
//!
//! An upload is work too, and its chunks are no facts of the operation. An operation whose upload
//! session has not failed and has not expired is therefore alive. The session of a delivered archive
//! lives for one day more, in which the importer has to report.
//!
//! One transaction per candidate, re-verifying liveness under `FOR UPDATE` inside it — the same
//! shape the scheduler uses for its occurrences, for the same reason: selection without a lock
//! races a worker report, and the fresh fact must win.

use jiff::{SignedDuration, Timestamp};
use ratatoskr_error_contracts::{ErrorCode, ErrorEnvelope, WarningEnvelope};
use ratatoskr_identifiers::{Extensions, SafeMessage};
use ratatoskr_operation_contracts::OperationStatus;
use sqlx::PgPool;
use uuid::Uuid;

use crate::OperationError;
use platform_persistence::PersistenceError;
use sqlx::Row as _;

/// The stable code every reconciled operation carries. Service-owned: the contracts grammar is
/// the contract, and this is Platform's own bounded context naming its own decision.
pub const STALE_ERROR_CODE: &str = "platform.operation.stale";

/// What both the progress history and the error record say, in user-safe words.
const STALE_MESSAGE: &str = "No updates were received for this operation, so it was marked failed. You can submit the request again.";

/// The same for an operation that has a result.
const STALE_WITH_RESULT_MESSAGE: &str =
    "No more updates were received for this operation, so it ended with the result it already has.";

/// What one pass did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Report {
    /// Operations terminated by this pass.
    pub reconciled: i64,
    /// Candidates whose re-check under lock found fresh facts; a worker got there first.
    pub skipped: i64,
}

/// Terminate every unterminated operation with no observed fact newer than `stale_after` and no live
/// upload session.
///
/// At most `batch` operations are examined, oldest first; a backlog drains over successive passes,
/// which is what bounds the locks one pass can take on a database three services share.
///
/// # Errors
///
/// [`OperationError::Persistence`] if any statement fails.
pub async fn run_once(
    pool: &PgPool,
    stale_after: SignedDuration,
    batch: i64,
    now: Timestamp,
) -> Result<Report, OperationError> {
    let cutoff = to_offset(now - stale_after);
    let candidates = sqlx::query(
        "select o.operation_id
           from operations.operations o
          where o.terminated_at is null
            and o.status in ('accepted', 'queued', 'running')
            and greatest(o.status_changed_at,
                         coalesce((select max(p.observed_at)
                                     from operations.operation_progress p
                                    where p.operation_id = o.operation_id),
                                  o.status_changed_at)) < $1
            and not exists (select 1
                              from operations.upload_transfers t
                             where t.operation_id = o.operation_id
                               and t.session_state <> 'failed'
                               and t.expires_at > $3)
            and not exists (select 1
                              from operations.library_deletions d
                             where d.operation_id = o.operation_id and d.step <> 'done')
          order by o.status_changed_at, o.operation_id
          limit $2",
    )
    .bind(cutoff)
    .bind(batch)
    .bind(to_offset(now))
    .map(|row: sqlx::postgres::PgRow| row.get::<Uuid, _>("operation_id"))
    .fetch_all(pool)
    .await
    .map_err(PersistenceError::Query)?;

    let mut report = Report {
        reconciled: 0,
        skipped: 0,
    };
    for operation_id in candidates {
        if reconcile_one(pool, operation_id, cutoff, now).await? {
            metrics::counter!(platform_telemetry::metrics::PLATFORM_OPERATIONS_RECONCILED_TOTAL)
                .increment(1);
            report.reconciled += 1;
        } else {
            report.skipped += 1;
        }
    }
    Ok(report)
}

/// Terminate one operation, or report that it was still alive when locked.
async fn reconcile_one(
    pool: &PgPool,
    operation_id: Uuid,
    cutoff: time::OffsetDateTime,
    now: Timestamp,
) -> Result<bool, OperationError> {
    let mut transaction = pool.begin().await.map_err(PersistenceError::Query)?;

    // The lock is a statement of its own. A statement that waits for a lock still reads the other
    // tables as they were before the wait, so it would miss what the holder of the lock wrote.
    sqlx::query("select 1 from operations.operations where operation_id = $1 for update")
        .bind(operation_id)
        .execute(&mut *transaction)
        .await
        .map_err(PersistenceError::Query)?;

    // The predicate again, this time under the row lock, against the state that will be written
    // over: a progress entry or an upload session committed between selection and here makes this
    // return nothing, and the fresh fact beats the reaper's arithmetic.
    let still_stale = sqlx::query_scalar::<_, Uuid>(
        "select operation_id
           from operations.operations
          where operation_id = $1
            and terminated_at is null
            and status in ('accepted', 'queued', 'running')
            and greatest(status_changed_at,
                         coalesce((select max(p.observed_at)
                                     from operations.operation_progress p
                                    where p.operation_id = operations.operations.operation_id),
                                  status_changed_at)) < $2
            and not exists (select 1
                              from operations.upload_transfers t
                             where t.operation_id = operations.operations.operation_id
                               and t.session_state <> 'failed'
                               and t.expires_at > $3)",
    )
    .bind(operation_id)
    .bind(cutoff)
    .bind(to_offset(now))
    .fetch_optional(&mut *transaction)
    .await
    .map_err(PersistenceError::Query)?;

    if still_stale.is_none() {
        transaction
            .rollback()
            .await
            .map_err(PersistenceError::Query)?;
        return Ok(false);
    }

    // Every writer of a result locks the operation row first, so this cannot miss one.
    let has_result = sqlx::query_scalar::<_, bool>(
        "select exists (select 1 from operations.operation_results where operation_id = $1)",
    )
    .bind(operation_id)
    .fetch_one(&mut *transaction)
    .await
    .map_err(PersistenceError::Query)?;
    let (status, message) = if has_result {
        (
            OperationStatus::PartiallySucceeded,
            STALE_WITH_RESULT_MESSAGE,
        )
    } else {
        (OperationStatus::Failed, STALE_MESSAGE)
    };

    // The one transition applier (ADR-0002). It appends the SSE-visible progress entry, counts the
    // transition metric, and sets `terminated_at`; the trigger behind the UPDATE enforces the same
    // rule a third time for any writer that bypasses all of this.
    let (_, operation) = crate::record_status(
        &mut transaction,
        operation_id,
        status,
        None,
        None,
        Some(message),
        now,
    )
    .await?;

    // The snapshot contract refuses a `failed` operation without an error and a partial success
    // without a diagnostic, so the status and the record land in one transaction or not at all.
    let code = ErrorCode::parse(STALE_ERROR_CODE)
        .map_err(|error| OperationError::ContractViolation(error.to_string()))?;
    let message = SafeMessage::parse(message)
        .map_err(|error| OperationError::ContractViolation(error.to_string()))?;
    if has_result {
        let warning = WarningEnvelope {
            code: code.clone(),
            message: message.clone(),
            field_path: None,
            extensions: Extensions::default(),
        };
        crate::record_warning(&mut transaction, operation_id, &warning, now).await?;
    } else {
        // An operation that the PLATFORM terminated for silence may honestly be resubmitted.
        let error = ErrorEnvelope::new(code.clone(), message.clone(), true);
        crate::record_error(&mut transaction, operation_id, &error, now).await?;
    }
    crate::notify::operation_ended_badly(
        &mut transaction,
        &operation,
        Some(&code),
        Some(message),
        now,
    )
    .await?;

    transaction
        .commit()
        .await
        .map_err(PersistenceError::Query)?;
    Ok(true)
}

fn to_offset(value: Timestamp) -> time::OffsetDateTime {
    // The same convention as `lib.rs`: a timestamp outside the supported range saturates to the
    // epoch, which matches nothing and terminates nothing, rather than panicking inside a
    // background loop nobody is watching.
    time::OffsetDateTime::from_unix_timestamp_nanos(value.as_nanosecond())
        .unwrap_or(time::OffsetDateTime::UNIX_EPOCH)
}
