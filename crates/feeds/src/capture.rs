//! An entry becomes a capture.

use platform_eventing::{CaptureSource, ContentCaptureCommand, MessageClass, Subject};
use platform_identity::audit::{self, AuditEvent, AuditOutcome};
use ratatoskr_operation_contracts::OperationStatus;
use sqlx::{PgConnection, PgPool, Row as _};
use uuid::Uuid;

use crate::{FeedError, from_offset, lock_owner, to_offset};

const KIND: &str = "content.capture.submit";
const COMMAND: &str = "content.capture.requested.v1";
const REPORTER: &str = "ratatoskr-extractor";
/// What the audit trail calls the capture of an entry.
const ACTION: &str = "feed.entry.capture";

/// The operation of an entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Captured {
    /// The operation.
    pub operation_id: Uuid,
    /// Where it is now.
    pub status: OperationStatus,
    /// Whether this call made it.
    pub new: bool,
}

/// Capture one entry because the user asked for it, whatever its state is. `None` when the user has no
/// such entry.
///
/// A capture that runs or ended with a result is the answer again. One that failed, was cancelled, got no
/// analysis for good or was deleted from the library gets a new operation. The bounds of the day do not
/// hold here: the user asked for one page.
///
/// # Errors
///
/// [`FeedError::Persistence`] and the other variants if a row cannot be read or written; nothing is
/// stored then.
pub async fn capture_by_hand(
    pool: &PgPool,
    owner: Uuid,
    session: Uuid,
    feed_id: Uuid,
    entry_id: Uuid,
    correlation: &str,
    now: jiff::Timestamp,
) -> Result<Option<Captured>, FeedError> {
    let mut transaction = pool.begin().await?;
    lock_owner(&mut transaction, owner).await?;
    let entry = sqlx::query(
        "select e.url, e.operation_id
           from platform_ingest.feed_entries e join platform_ingest.feeds f using (feed_id)
          where f.owner_user_id = $1 and f.feed_id = $2 and e.entry_id = $3",
    )
    .bind(owner)
    .bind(feed_id)
    .bind(entry_id)
    .fetch_optional(&mut *transaction)
    .await?;
    let Some(entry) = entry else {
        return Ok(None);
    };
    let url: String = entry.try_get("url")?;
    let previous: Option<Uuid> = entry.try_get("operation_id")?;
    let captured = capture(
        &mut transaction,
        &Request {
            owner,
            session: Some(session),
            entry_id,
            url: &url,
            previous,
            correlation,
        },
        now,
    )
    .await?;
    transaction.commit().await?;
    Ok(Some(captured))
}

/// One entry to capture.
pub(crate) struct Request<'a> {
    pub(crate) owner: Uuid,
    /// The session of the user, absent for an automatic capture.
    pub(crate) session: Option<Uuid>,
    pub(crate) entry_id: Uuid,
    pub(crate) url: &'a str,
    /// The operation that the entry has already.
    pub(crate) previous: Option<Uuid>,
    pub(crate) correlation: &'a str,
}

/// Give the entry an operation: the one that captured the same page for this user already, or a new one
/// with its command. The caller holds [`lock_owner`], so two entries of one page make one capture.
pub(crate) async fn capture(
    connection: &mut PgConnection,
    request: &Request<'_>,
    now: jiff::Timestamp,
) -> Result<Captured, FeedError> {
    if let Some((captured, captured_at)) = usable(connection, request).await? {
        if request.previous != Some(captured.operation_id) {
            store(connection, request, captured.operation_id, captured_at).await?;
        }
        return Ok(captured);
    }
    // The entry has one key, and each repeat after a failure a key that names the failed attempt.
    let key = match request.previous {
        None => format!("feed:{}", request.entry_id),
        Some(previous) => format!("feed:{}:{previous}", request.entry_id),
    };
    let operation = platform_operations::accept(
        &mut *connection,
        request.owner,
        KIND,
        request.correlation,
        Some(&key),
        Some(REPORTER),
        now,
    )
    .await?;
    platform_operations::mark_from_feed(&mut *connection, operation.operation_id).await?;
    let command_id = Uuid::now_v7();
    let payload = ContentCaptureCommand {
        command_id,
        operation_id: operation.operation_id,
        principal: request.owner,
        correlation_id: request.correlation,
        idempotency_key: &key,
        issued_at: now,
        source: CaptureSource::Url(request.url),
    }
    .envelope()?;
    platform_eventing::enqueue(
        &mut *connection,
        command_id,
        &Subject::new(MessageClass::Command, COMMAND)?,
        &payload,
        Some(operation.operation_id),
    )
    .await?;
    store(connection, request, operation.operation_id, now).await?;
    audit::record(
        &mut *connection,
        &AuditEvent {
            audit_event_id: Uuid::now_v7(),
            actor_user_id: Some(request.owner),
            actor_session_id: request.session,
            action: ACTION,
            target_kind: "operation",
            target_id: Some(operation.operation_id),
            outcome: AuditOutcome::Allowed,
            correlation_id: request.correlation.to_owned(),
        },
        now,
    )
    .await?;
    Ok(Captured {
        operation_id: operation.operation_id,
        status: operation.status,
        new: true,
    })
}

/// The newest operation that captured the page of the entry from any feed of the user, unless it failed,
/// was cancelled, or its item was deleted from the library.
///
/// A click also starts anew when the analysis failed for good. The loop does not: nobody asked for the
/// second paid call.
async fn usable(
    connection: &mut PgConnection,
    request: &Request<'_>,
) -> Result<Option<(Captured, jiff::Timestamp)>, FeedError> {
    let row = sqlx::query(
        "select o.operation_id, o.status, e.captured_at
           from platform_ingest.feed_entries e
           join platform_ingest.feeds f using (feed_id)
           join operations.operations o on o.operation_id = e.operation_id
          where e.url = $1 and f.owner_user_id = $2 and o.status not in ('failed', 'cancelled')
            and o.item_removed_at is null
            and not ($3 and exists (select from operations.operation_errors w
                                     where w.operation_id = o.operation_id
                                       and w.severity = 'warning' and w.code <> $4
                                       and w.code like 'knowledge.analysis.%'))
          order by o.accepted_at desc limit 1",
    )
    .bind(request.url)
    .bind(request.owner)
    .bind(request.session.is_some())
    .bind(crate::automatic::DEFERRED)
    .fetch_optional(connection)
    .await?;
    let Some(row) = row else {
        return Ok(None);
    };
    let status: String = row.try_get("status")?;
    Ok(Some((
        Captured {
            operation_id: row.try_get("operation_id")?,
            status: platform_operations::status_from_str(&status)
                .ok_or_else(|| crate::unknown(&status))?,
            new: false,
        },
        from_offset(row.try_get("captured_at")?),
    )))
}

async fn store(
    connection: &mut PgConnection,
    request: &Request<'_>,
    operation_id: Uuid,
    captured_at: jiff::Timestamp,
) -> Result<(), FeedError> {
    sqlx::query(
        "update platform_ingest.feed_entries
            set state = 'captured', operation_id = $2, captured_at = $3
          where entry_id = $1",
    )
    .bind(request.entry_id)
    .bind(operation_id)
    .bind(to_offset(captured_at))
    .execute(connection)
    .await?;
    Ok(())
}
