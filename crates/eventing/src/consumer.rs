//! Consuming events and commands, once each.
//!
//! `JetStream` delivers at least once: a redelivery after a lost acknowledgement is a normal event,
//! not a fault. `ratatoskr-service-runtime` reads the durable, writes the row of `operations.inbox` in
//! the SAME transaction as the state change, and acknowledges only after the commit. This module
//! gives a handler of Platform the parsed message.

use ratatoskr_service_runtime::{BoxError, Inbox, InboxProcessor, Outcome, Supervisor};
use sqlx::PgPool;
use uuid::Uuid;

use crate::{BusConnection, EventingError, FixedConsumerSpec, Subject, schema};

/// A message, after its envelope identity has been read and before anything has been done with it.
#[derive(Debug, Clone)]
pub struct Incoming {
    /// `event_id` for an event, `command_id` for a command: the idempotency key of the contract.
    pub message_id: Uuid,
    /// The subject it arrived on.
    pub subject: Subject,
    /// The producer identity the envelope claims.
    pub producer: String,
    /// The whole envelope.
    pub payload: serde_json::Value,
}

impl Incoming {
    /// Read a delivered message, or `None` for one that can never be handled: it is not JSON, it has
    /// no identity, or its subject is not in the grammar.
    fn read(message: &ratatoskr_service_runtime::Incoming) -> Option<Self> {
        let payload: serde_json::Value = serde_json::from_slice(&message.payload).ok()?;
        let producer = payload
            .get("producer")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("unknown")
            .to_owned();
        Some(Self {
            message_id: identity(&payload)?,
            subject: Subject::parse(&message.subject).ok()?,
            producer,
            payload,
        })
    }
}

fn identity(payload: &serde_json::Value) -> Option<Uuid> {
    payload
        .get("event_id")
        .or_else(|| payload.get("command_id"))?
        .as_str()?
        .parse()
        .ok()
}

/// Something that applies a message inside the transaction that records its receipt.
pub trait Handler: Send + Sync + 'static {
    /// Apply `message`, or say why it was not applied.
    ///
    /// A message that can never be applied is [`Outcome::Rejected`], which commits and ends its
    /// delivery. One that changes nothing, because it is a repeat or came late, is
    /// [`Outcome::Skipped`].
    ///
    /// # Errors
    ///
    /// [`EventingError`] for a failure that another delivery can repair. The transaction rolls back.
    fn handle(
        &self,
        transaction: &mut sqlx::PgTransaction<'_>,
        message: &Incoming,
        now: jiff::Timestamp,
    ) -> impl Future<Output = Result<Outcome, EventingError>> + Send;

    /// The delivery of `message_id` ended: its transaction committed, or it rolled back and the bus
    /// delivers the message again. An effect outside the database belongs here. Not called for a
    /// repeat that the inbox stopped, and not after a panic.
    fn settled(&self, _message_id: Uuid, _committed: bool) {}
}

/// A handler of Platform as the runtime crate sees it.
#[derive(Debug)]
struct Parsed<H, C> {
    handler: H,
    clock: C,
}

impl<H: Handler, C> ratatoskr_service_runtime::Handler for Parsed<H, C>
where
    C: Fn() -> jiff::Timestamp + Send + Sync + 'static,
{
    async fn handle(
        &self,
        transaction: &mut sqlx::PgTransaction<'_>,
        message: &ratatoskr_service_runtime::Incoming,
    ) -> Result<Outcome, BoxError> {
        let Some(incoming) = Incoming::read(message) else {
            return Ok(Outcome::Rejected);
        };
        Ok(self
            .handler
            .handle(transaction, &incoming, (self.clock)())
            .await?)
    }

    fn settled(&self, message: &ratatoskr_service_runtime::Incoming, committed: bool) {
        let payload = serde_json::from_slice(&message.payload).ok();
        if let Some(message_id) = payload.as_ref().and_then(identity) {
            self.handler.settled(message_id, committed);
        }
    }
}

fn processor<H: Handler>(
    pool: PgPool,
    durable: &str,
    handler: H,
    clock: impl Fn() -> jiff::Timestamp + Send + Sync + 'static,
) -> InboxProcessor<impl ratatoskr_service_runtime::Handler> {
    InboxProcessor::new(pool, inbox(), durable, Parsed { handler, clock })
}

/// The inbox of Platform, for the consumers and the retention.
#[must_use]
pub fn inbox() -> Inbox {
    Inbox::new(schema())
}

/// Read the durable of `spec` with `handler` until the shutdown. The component has the name of the
/// durable. `ensure_fixed_topology` creates the durable; a consumer never does.
pub fn spawn_consumer<H: Handler>(
    tasks: &mut Supervisor,
    pool: PgPool,
    bus: &BusConnection,
    spec: &FixedConsumerSpec,
    handler: H,
) {
    tasks.spawn_consumer(
        bus.client().clone(),
        spec.runtime(),
        processor(pool, spec.durable_name, handler, jiff::Timestamp::now),
    );
}

/// Applying a message the way a consumer does, without a bus.
#[cfg(feature = "test-support")]
pub mod test_support {
    use platform_persistence::PersistenceError;
    use ratatoskr_service_runtime::{Disposition, Processor as _};

    use super::{Handler, Incoming, Outcome, PgPool, processor};
    use crate::EventingError;

    /// The consumer name that the inbox rows of [`deliver`] carry.
    const CONSUMER: &str = "test";

    /// Deliver `message` to `handler` at `now`. `None` means that the inbox had it already.
    ///
    /// The envelope gets the identity and the producer of `message`, so a test states each once.
    ///
    /// # Errors
    ///
    /// [`EventingError::Bus`] if the delivery rolled back, and [`EventingError::Persistence`] if the
    /// inbox cannot be read.
    pub async fn deliver<H: Handler + Clone>(
        pool: &PgPool,
        handler: &H,
        message: &Incoming,
        now: jiff::Timestamp,
    ) -> Result<Option<Outcome>, EventingError> {
        if recorded(pool, message).await?.is_some() {
            return Ok(None);
        }
        let mut envelope = message.payload.clone();
        if let Some(members) = envelope.as_object_mut() {
            members.remove("event_id");
            members.insert(
                "command_id".to_owned(),
                message.message_id.to_string().into(),
            );
            members.insert("producer".to_owned(), message.producer.clone().into());
        }
        let raw = ratatoskr_service_runtime::Incoming::new(
            message.subject.as_str(),
            envelope.to_string(),
        );
        let processor = processor(pool.clone(), CONSUMER, handler.clone(), move || now);
        if processor.process(&raw).await == Disposition::Retry {
            return Err(EventingError::Bus("the delivery rolled back".to_owned()));
        }
        Ok(match recorded(pool, message).await?.as_deref() {
            Some("applied") => Some(Outcome::Applied),
            Some("skipped") => Some(Outcome::Skipped),
            Some("rejected") => Some(Outcome::Rejected),
            _ => None,
        })
    }

    async fn recorded(pool: &PgPool, message: &Incoming) -> Result<Option<String>, EventingError> {
        Ok(sqlx::query_scalar(
            "select outcome from operations.inbox where consumer = $1 and message_id = $2",
        )
        .bind(CONSUMER)
        .bind(message.message_id)
        .fetch_optional(pool)
        .await
        .map_err(PersistenceError::Query)?)
    }
}
