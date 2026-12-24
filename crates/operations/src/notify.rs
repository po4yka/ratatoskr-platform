//! Telling the owner that background work ended badly.
//!
//! The notification goes through the outbox in the transaction that ends the operation, so a failure
//! raises exactly one: a repeated report finds the operation finished and raises nothing. Only the
//! two ends that nobody waits for raise one, a failure that a service reported and a silence that
//! the reaper ended. A failure that Edge answers to the caller itself
//! ([`fail_ai_archive_delivery`](crate::fail_ai_archive_delivery),
//! [`fail_notes_forward`](crate::fail_notes_forward)) is known already.

use jiff::Timestamp;
use platform_eventing::{EventingError, MessageClass, Outbox, PLATFORM_PRODUCER, Subject};
use platform_persistence::PersistenceError;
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

/// How the work of an operation kind is called in a sentence.
fn work(kind: &str) -> &'static str {
    match kind {
        "content.capture.submit" => "The capture of a link",
        "ai_archive.import" => "The import of an archive",
        "channel_digest.subscription.set" => "The change of a channel digest",
        "channel_digest.run" | "channel_digest.schedule.occurrence" => "A channel digest",
        "notes.connection.connect" => "The connection of a vault",
        "notes.connection.write_mode" => "The change of the vault access",
        "notes.file.write" => "The change of a note",
        "sites.release.build" => "A site build",
        "github.sync" => "A GitHub synchronization",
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

/// Enqueue the notification that `operation` failed, or that it ended with an incomplete result.
/// It enqueues nothing for an operation that the bot follows.
///
/// `operation` is the operation after its last transition, and `message` is the text that its error
/// or warning shows to the user.
///
/// # Errors
///
/// [`OperationError::ContractViolation`] if the notification cannot be built,
/// [`OperationError::Persistence`] if the operation cannot be read or the outbox row not written.
pub(crate) async fn operation_ended_badly(
    transaction: &mut sqlx::PgTransaction<'_>,
    operation: &Operation,
    message: Option<SafeMessage>,
    now: Timestamp,
) -> Result<(), OperationError> {
    fn violation<E: std::fmt::Display>(error: E) -> OperationError {
        OperationError::ContractViolation(error.to_string())
    }
    let followed: bool = sqlx::query_scalar(
        "select followed_by_bot from operations.operations where operation_id = $1",
    )
    .bind(operation.operation_id)
    .fetch_one(&mut **transaction)
    .await
    .map_err(PersistenceError::Query)?;
    if followed {
        return Ok(());
    }
    let end = if operation.status == ratatoskr_operation_contracts::OperationStatus::Failed {
        "failed"
    } else {
        "did not finish"
    };
    let operation_ref = OperationId(operation.operation_id).as_entity_ref();
    let notification = Uuid::now_v7();
    let recipient = TenantRef::of_user(UserId(operation.owner_user_id));
    let raised = NotificationRaised {
        notification_id: NotificationId(notification),
        class_registry_version: NOTIFICATION_CLASS_REGISTRY_VERSION,
        class: NotificationClass::OperationFailed,
        recipient,
        title: SafeMessage::parse(&format!("{} {end}", work(&operation.kind)))
            .map_err(violation)?,
        message,
        operation_ref: Some(operation_ref.clone()),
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
        aggregate_id: EntityRef::parse(&format!("notification:{notification}"))
            .map_err(violation)?,
        // A text that is no reference must not keep the operation from ending.
        correlation_id: EntityRef::parse(&operation.correlation_id).unwrap_or(operation_ref),
        causation_id: None,
        tenant_id: Some(recipient),
        schema_version: EnvelopeSchemaVersion::CURRENT,
        payload,
        extensions: Extensions::new(),
    };
    Outbox::enqueue(
        &mut **transaction,
        event_id,
        &Subject::new(MessageClass::Event, NotificationRaised::EVENT_TYPE).map_err(violation)?,
        &serde_json::to_value(envelope).map_err(violation)?,
        Some(operation.operation_id),
        now,
    )
    .await
    .map_err(|error| match error {
        EventingError::Persistence(error) => OperationError::Persistence(error),
        other => violation(other),
    })?;
    Ok(())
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
