//! Telling a user something through the bot, above all that background work ended badly.
//!
//! The notification goes through the outbox in the transaction that ends the operation, so a failure
//! raises exactly one: a repeated report finds the operation finished and raises nothing. Only the
//! two ends that nobody waits for raise one, a failure that a service reported and a silence that
//! the reaper ended. A failure that Edge answers to the caller itself
//! ([`fail_archive_delivery`](crate::fail_archive_delivery),
//! [`fail_notes_forward`](crate::fail_notes_forward)) is known already.

use jiff::Timestamp;
use platform_eventing::{EventingError, MessageClass, PLATFORM_PRODUCER, Subject};
use platform_persistence::PersistenceError;
use ratatoskr_error_contracts::ErrorCode;
use ratatoskr_event_envelope::{
    EnvelopeSchemaVersion, EventEnvelope, EventPayload as _, ProducerName,
};
use ratatoskr_identifiers::{
    EntityRef, EventId, Extensions, NotificationId, OperationId, SafeMessage, TenantRef, UserId,
    WireTimestamp,
};
use ratatoskr_notification_contracts::{
    NOTIFICATION_CLASS_REGISTRY_VERSION, NotificationClass, NotificationRaised,
};
use uuid::Uuid;

use crate::{Operation, OperationError};

/// The failures that raise no notification here, whoever started the work. The service that reports
/// one of them raises its own notification, which says what the owner has to do, and a second one
/// would only repeat that something failed.
const EXPLAINED_BY_THE_SERVICE: [&str; 1] = ["github.sync.reauthorization_required"];

/// How the work of an operation kind is called in a sentence.
fn work(kind: &str) -> &'static str {
    match kind {
        "content.capture.submit" => "The capture of a link",
        "ai_archive.import" => "The import of an archive",
        "social_export.import" => "The import of a Data Export",
        "channel_digest.subscription.set" => "The change of a channel digest",
        "channel_digest.run" | "channel_digest.schedule.occurrence" => "A channel digest",
        "notes.connection.connect" => "The connection of a vault",
        "notes.connection.write_mode" => "The change of the vault access",
        "notes.file.write" => "The change of a note",
        "sites.release.build" => "A site build",
        "github.sync" => "A GitHub synchronization",
        "library.item.reanalyze" => "The new analysis of an item",
        _ => "An operation",
    }
}

/// Record that the Telegram bot shows how the operation ends, so that Platform does not say it again.
///
/// Call it in the transaction that accepts the operation.
///
/// # Errors
///
/// [`OperationError::Persistence`] if the row cannot be written.
pub async fn follow_by_bot(
    executor: impl sqlx::PgExecutor<'_>,
    operation_id: Uuid,
) -> Result<(), OperationError> {
    sqlx::query("update operations.operations set followed_by_bot = true where operation_id = $1")
        .bind(operation_id)
        .execute(executor)
        .await
        .map_err(PersistenceError::Query)?;
    Ok(())
}

/// Record that the operation captures an entry of a feed. The list of the entries shows how it ends, and
/// nobody asked for the entry, so its failure raises no notification.
///
/// Call it in the transaction that accepts the operation.
///
/// # Errors
///
/// [`OperationError::Persistence`] if the row cannot be written.
pub async fn mark_from_feed(
    executor: impl sqlx::PgExecutor<'_>,
    operation_id: Uuid,
) -> Result<(), OperationError> {
    sqlx::query("update operations.operations set from_feed = true where operation_id = $1")
        .bind(operation_id)
        .execute(executor)
        .await
        .map_err(PersistenceError::Query)?;
    Ok(())
}

/// Record that work of a schedule ended well, so that its next failure raises a notification again.
/// It changes nothing for an operation that no schedule started.
///
/// # Errors
///
/// [`OperationError::Persistence`] if the row cannot be written.
pub(crate) async fn operation_ended_well(
    transaction: &mut sqlx::PgTransaction<'_>,
    operation_id: Uuid,
) -> Result<(), OperationError> {
    sqlx::query(
        "update operations.schedules set failure_raised_at = null
          where failure_raised_at is not null
            and schedule_id in (select schedule_id from operations.schedule_occurrences
                                 where operation_id = $1)",
    )
    .bind(operation_id)
    .execute(&mut **transaction)
    .await
    .map_err(PersistenceError::Query)?;
    Ok(())
}

/// Whether the owner knows already that the schedule of this operation fails. The first failure
/// takes the mark of the schedule, and the row lock makes a simultaneous one wait and find it taken.
async fn schedule_is_known_to_fail(
    transaction: &mut sqlx::PgTransaction<'_>,
    operation_id: Uuid,
    now: Timestamp,
) -> Result<bool, OperationError> {
    let schedule: Option<Uuid> = sqlx::query_scalar(
        "select schedule_id from operations.schedule_occurrences where operation_id = $1",
    )
    .bind(operation_id)
    .fetch_optional(&mut **transaction)
    .await
    .map_err(PersistenceError::Query)?;
    let Some(schedule) = schedule else {
        return Ok(false);
    };
    let marked = sqlx::query(
        "update operations.schedules set failure_raised_at = $2
          where schedule_id = $1 and failure_raised_at is null",
    )
    .bind(schedule)
    .bind(crate::to_offset(now))
    .execute(&mut **transaction)
    .await
    .map_err(PersistenceError::Query)?;
    Ok(marked.rows_affected() == 0)
}

/// Enqueue the notification that `operation` failed, or that it ended with an incomplete result.
/// It enqueues nothing for an operation that the bot follows, for the capture of an entry of a feed, for
/// a failure that its service explains itself, and for a schedule whose failure the owner knows already.
///
/// `operation` is the operation after its last transition, `code` is the code of its error or
/// warning, and `message` is the text that the user sees.
///
/// # Errors
///
/// [`OperationError::ContractViolation`] if the notification cannot be built,
/// [`OperationError::Persistence`] if the operation cannot be read or the outbox row not written.
pub(crate) async fn operation_ended_badly(
    transaction: &mut sqlx::PgTransaction<'_>,
    operation: &Operation,
    code: Option<&ErrorCode>,
    message: Option<SafeMessage>,
    now: Timestamp,
) -> Result<(), OperationError> {
    let shown_elsewhere: bool = sqlx::query_scalar(
        "select followed_by_bot or from_feed from operations.operations where operation_id = $1",
    )
    .bind(operation.operation_id)
    .fetch_one(&mut **transaction)
    .await
    .map_err(PersistenceError::Query)?;
    let explained = code.is_some_and(|code| EXPLAINED_BY_THE_SERVICE.contains(&code.as_str()));
    if shown_elsewhere
        || explained
        || schedule_is_known_to_fail(transaction, operation.operation_id, now).await?
    {
        return Ok(());
    }
    let end = if operation.status == ratatoskr_operation_contracts::OperationStatus::Failed {
        "failed"
    } else {
        "did not finish"
    };
    let title = format!("{} {end}", work(&operation.kind));
    let notice = Notice {
        recipient: operation.owner_user_id,
        class: NotificationClass::OperationFailed,
        title: &title,
        message,
        operation: Some(operation),
    };
    raise(transaction, notice, now).await
}

/// What a user is told.
#[derive(Debug)]
pub struct Notice<'a> {
    /// The user.
    pub recipient: Uuid,
    /// The class, which the user can switch off in the bot.
    pub class: NotificationClass,
    /// One line that stands alone.
    pub title: &'a str,
    /// The detail.
    pub message: Option<SafeMessage>,
    /// The operation that it is about.
    pub operation: Option<&'a Operation>,
}

/// Enqueue one notification in the transaction that stores the fact it tells.
///
/// # Errors
///
/// [`OperationError::ContractViolation`] if the notification cannot be built,
/// [`OperationError::Persistence`] if the outbox row cannot be written.
pub async fn raise(
    transaction: &mut sqlx::PgTransaction<'_>,
    notice: Notice<'_>,
    now: Timestamp,
) -> Result<(), OperationError> {
    let notification = Uuid::now_v7();
    let recipient = TenantRef::of_user(UserId(notice.recipient));
    let aggregate_id =
        EntityRef::parse(&format!("notification:{notification}")).map_err(violation)?;
    let operation_ref = notice
        .operation
        .map(|operation| OperationId(operation.operation_id).as_entity_ref());
    let raised = NotificationRaised {
        notification_id: NotificationId(notification),
        class_registry_version: NOTIFICATION_CLASS_REGISTRY_VERSION,
        class: notice.class,
        recipient,
        title: SafeMessage::parse(notice.title).map_err(violation)?,
        message: notice.message,
        operation_ref: operation_ref.clone(),
        analysis_ref: None,
        priority_hint: None,
        quiet_hours: None,
        extensions: Extensions::new(),
    };
    let serde_json::Value::Object(payload) = serde_json::to_value(raised).map_err(violation)?
    else {
        return Err(violation("the payload is not an object"));
    };
    let event_id = Uuid::now_v7();
    let envelope = EventEnvelope {
        event_id: EventId(event_id),
        event_type: NotificationRaised::event_type(),
        occurred_at: WireTimestamp::from_jiff(now),
        producer: ProducerName::parse(PLATFORM_PRODUCER).map_err(violation)?,
        // A text that is no reference must not keep the operation from ending.
        correlation_id: notice
            .operation
            .and_then(|operation| EntityRef::parse(&operation.correlation_id).ok())
            .or(operation_ref)
            .unwrap_or_else(|| aggregate_id.clone()),
        aggregate_id,
        causation_id: None,
        tenant_id: Some(recipient),
        schema_version: EnvelopeSchemaVersion::CURRENT,
        payload,
        extensions: Extensions::new(),
    };
    platform_eventing::enqueue(
        &mut **transaction,
        event_id,
        &Subject::new(MessageClass::Event, NotificationRaised::EVENT_TYPE).map_err(violation)?,
        &serde_json::to_value(envelope).map_err(violation)?,
        notice.operation.map(|operation| operation.operation_id),
    )
    .await
    .map_err(|error| match error {
        EventingError::Persistence(error) => OperationError::Persistence(error),
        other => violation(other),
    })?;
    Ok(())
}

fn violation<E: std::fmt::Display>(error: E) -> OperationError {
    OperationError::ContractViolation(error.to_string())
}

#[cfg(test)]
mod tests {
    use super::work;

    #[test]
    fn every_operation_kind_has_its_own_words() {
        for (kind, _) in crate::authority::AUTHORITY {
            assert_ne!(work(kind), work("unknown.kind"), "{kind}");
        }
    }
}
