//! The transactional outbox: the hand-off between a committed state change and the bus.
//!
//! A message is written in the SAME transaction as the state change that justifies it, so either both
//! are committed or neither is. Publishing is a separate step that `ratatoskr-service-runtime` does:
//! its relay claims a batch for a lease, publishes it and marks each row.

use std::time::Duration;

use platform_persistence::PersistenceError;
use platform_telemetry::metrics::PLATFORM_OUTBOX_PUBLICATIONS_TOTAL;
use ratatoskr_service_runtime::{
    NatsPublisher, Outbox, PublishError, Publisher, Relay, RelaySettings, Supervisor,
};
use sqlx::{PgExecutor, PgPool};
use uuid::Uuid;

use crate::{BusConnection, EventingError, Subject, schema};

/// The outbox of Platform, for the relay, the gauges and the retention.
#[must_use]
pub fn outbox() -> Outbox {
    Outbox::new(schema())
}

/// Write one message, in whatever transaction the caller is already inside, and answer whether this
/// call queued it. A message id that is present changes nothing, so a retried request cannot produce
/// two messages.
///
/// This is the one statement of the outbox that does not come from the runtime crate: `operation_id`
/// is a column of Platform, and the crate does not write it.
///
/// # Errors
///
/// [`EventingError::Persistence`] if the statement fails, also when the payload is larger than the
/// table accepts.
pub async fn enqueue<'e, E>(
    executor: E,
    message_id: Uuid,
    subject: &Subject,
    payload: &serde_json::Value,
    operation_id: Option<Uuid>,
) -> Result<bool, EventingError>
where
    E: PgExecutor<'e>,
{
    let result = sqlx::query(
        "insert into operations.outbox (message_id, subject, payload, operation_id)
         values ($1, $2, $3, $4)
         on conflict (message_id) do nothing",
    )
    .bind(message_id)
    .bind(subject.as_str())
    .bind(payload)
    .bind(operation_id)
    .execute(executor)
    .await
    .map_err(PersistenceError::Query)?;
    Ok(result.rows_affected() == 1)
}

/// The prefix of the subjects that start work.
const COMMANDS: &str = "cmd.";

/// Delete the commands of `operation_id` that did not go out, and answer how many. Call it in the
/// transaction that ends the operation.
///
/// The relay never gives a message up. After an outage of the bus it would send a command hours after
/// its operation ended, and the owner may have started the same work again since. The request to
/// cancel stays, because it only stops work.
///
/// A command that the relay publishes at that moment still goes out: the relay took it at most one
/// half of its lease, 15 seconds, before.
///
/// # Errors
///
/// [`EventingError::Persistence`] if the statement fails.
pub async fn withdraw_commands<'e, E>(executor: E, operation_id: Uuid) -> Result<u64, EventingError>
where
    E: PgExecutor<'e>,
{
    let result = sqlx::query(
        "delete from operations.outbox
          where operation_id = $1
            and published_at is null and undeliverable_at is null
            and starts_with(subject, $2)
            and subject <> $3",
    )
    .bind(operation_id)
    .bind(COMMANDS)
    .bind(CANCEL_SUBJECT)
    .execute(executor)
    .await
    .map_err(PersistenceError::Query)?;
    Ok(result.rows_affected())
}

/// The subject of the request to stop the work of an operation.
const CANCEL_SUBJECT: &str = "cmd.platform.operation.cancel_requested.v1";

/// Start the relay, the only thing that moves the outbox to the bus. The component is `outbox`. It
/// deletes a published message after `keep_published`.
pub fn spawn_relay(
    tasks: &mut Supervisor,
    pool: PgPool,
    bus: &BusConnection,
    keep_published: Duration,
) {
    let publisher = Counted(NatsPublisher::new(bus.client().clone()));
    tasks.spawn_relay(Relay::new(
        pool,
        outbox(),
        publisher,
        RelaySettings {
            keep_published: Some(keep_published),
            ..RelaySettings::default()
        },
    ));
}

/// Counts what each publication came to. The runtime crate names no metric.
#[derive(Debug)]
struct Counted<P>(P);

impl<P: Publisher> Publisher for Counted<P> {
    async fn publish(
        &self,
        subject: &str,
        message_id: &str,
        payload: Vec<u8>,
    ) -> Result<u64, PublishError> {
        let published = self.0.publish(subject, message_id, payload).await;
        let outcome = match &published {
            Ok(_) => "published",
            // The relay gives such a message up at once, and no other.
            Err(PublishError::TooLarge) => "dead_lettered",
            Err(_) => "failed",
        };
        metrics::counter!(PLATFORM_OUTBOX_PUBLICATIONS_TOTAL, "outcome" => outcome).increment(1);
        published
    }
}
