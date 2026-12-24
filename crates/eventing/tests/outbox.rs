//! What Platform adds to the outbox and the inbox of `ratatoskr-service-runtime`, against a real
//! `PostgreSQL`. The runtime crate tests its relay and its inbox itself.

#![allow(
    clippy::expect_used,
    clippy::panic,
    clippy::unwrap_used,
    reason = "assertions in a test binary"
)]

use std::sync::Mutex;
use std::time::Duration;

use platform_eventing::{MessageClass, Subject, enqueue, inbox, outbox};
use platform_persistence::test_support::TestDatabase;
use ratatoskr_service_runtime::{PublishError, Publisher, Relay, RelaySettings};
use sqlx::PgPool;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

fn command() -> Subject {
    Subject::new(MessageClass::Command, "content.capture.requested.v1").expect("a valid subject")
}

fn payload() -> serde_json::Value {
    serde_json::json!({"command_id": "01a0153f-63e5-7010-a4c9-1fe6c43bcc39"})
}

/// The number of messages that wait, and of those that were given up.
async fn counts(pool: &PgPool) -> (i64, i64) {
    let mut connection = pool.acquire().await.expect("a connection");
    let stats = outbox().stats(&mut connection).await.expect("stats");
    (stats.pending, stats.undeliverable)
}

/// O-1. The outbox write joins the caller's transaction. If the transaction rolls back, no message
/// exists — which is the entire reason the outbox is a table and not a queue client.
#[tokio::test]
async fn a_rolled_back_transaction_leaves_no_message() {
    let harness = TestDatabase::create().await.expect("a test database");
    let pool = harness.pool();

    let mut transaction = pool.begin().await.expect("a transaction");
    enqueue(
        &mut *transaction,
        Uuid::now_v7(),
        &command(),
        &payload(),
        None,
    )
    .await
    .expect("enqueuing");
    transaction.rollback().await.expect("rollback");

    assert_eq!(counts(pool).await, (0, 0));
    harness.cleanup().await.expect("cleanup");
}

/// O-2. Enqueuing is idempotent on the message id, so a retried request cannot produce two messages.
#[tokio::test]
async fn enqueuing_the_same_message_twice_produces_one_row() {
    let harness = TestDatabase::create().await.expect("a test database");
    let pool = harness.pool();
    let message_id = Uuid::now_v7();

    for first in [true, false] {
        assert_eq!(
            enqueue(pool, message_id, &command(), &payload(), None)
                .await
                .expect("enqueuing"),
            first
        );
    }
    assert_eq!(counts(pool).await, (1, 0));
    harness.cleanup().await.expect("cleanup");
}

/// A bus that refuses the first publication, finds the message `too_large` too large, and takes
/// everything else.
struct Fussy {
    refuse_first: Mutex<bool>,
    too_large: Uuid,
    taken: Mutex<Vec<String>>,
}

impl Publisher for Fussy {
    fn publish(
        &self,
        _subject: &str,
        message_id: &str,
        _payload: Vec<u8>,
    ) -> impl Future<Output = Result<u64, PublishError>> {
        std::future::ready(
            if std::mem::take(&mut *self.refuse_first.lock().expect("the lock")) {
                Err(PublishError::Unacknowledged("the broker refused".into()))
            } else if message_id == self.too_large.to_string() {
                Err(PublishError::TooLarge)
            } else {
                self.taken
                    .lock()
                    .expect("the lock")
                    .push(message_id.to_owned());
                Ok(1)
            },
        )
    }
}

/// O-3. The relay works on the table of `schema.sql`: a refused message waits, one that the bus can
/// never take is given up with its class, and neither stops the others.
#[tokio::test]
async fn the_relay_publishes_from_the_table_and_keeps_what_failed() {
    let harness = TestDatabase::create().await.expect("a test database");
    let pool = harness.pool();
    let messages: Vec<Uuid> = (0..4).map(|_| Uuid::now_v7()).collect();
    for message_id in &messages {
        enqueue(pool, *message_id, &command(), &payload(), None)
            .await
            .expect("enqueuing");
    }
    let relay = Relay::new(
        pool.clone(),
        outbox(),
        Fussy {
            refuse_first: Mutex::new(true),
            too_large: messages[1],
            taken: Mutex::default(),
        },
        RelaySettings::default(),
    );

    let report = relay
        .pass(&CancellationToken::new())
        .await
        .expect("a relay pass");
    assert_eq!(
        (report.published, report.failed, report.undeliverable),
        (2, 1, 1)
    );
    assert_eq!(counts(pool).await, (1, 1));
    let kept: Vec<(Uuid, String)> = sqlx::query_as(
        "select message_id, last_error from operations.outbox
          where published_at is null order by position",
    )
    .fetch_all(pool)
    .await
    .expect("the rows that were not published");
    assert_eq!(
        kept,
        [
            (messages[0], "publish_failed".to_owned()),
            (messages[1], "payload_too_large".to_owned())
        ]
    );
    harness.cleanup().await.expect("cleanup");
}

/// O-13. A command larger than the bound of Platform is refused where the caller can be told, not
/// accepted durably and then given up in the background.
#[tokio::test]
async fn a_payload_larger_than_a_command_may_be_is_refused_at_the_write() {
    let harness = TestDatabase::create().await.expect("a test database");
    let pool = harness.pool();

    // Comfortably over the 768 KiB bound and comfortably under a megabyte, so this asserts the
    // constraint rather than any behaviour of the driver.
    let oversized = serde_json::json!({ "blob": "x".repeat(800 * 1024) });
    let refused = enqueue(pool, Uuid::now_v7(), &command(), &oversized, None).await;
    assert!(refused.is_err(), "the payload must not reach the outbox");

    harness.cleanup().await.expect("cleanup");
}

/// O-14. Retention removes delivered messages and keeps the two kinds that are still evidence: a
/// pending row is undelivered work, and one that was given up is work a client was told had been
/// accepted and that nobody delivered.
#[tokio::test]
async fn retention_removes_delivered_messages_and_keeps_the_evidence() {
    let harness = TestDatabase::create().await.expect("a test database");
    let pool = harness.pool();
    for end in [
        "published_at = now() - interval '90 days'",
        "published_at = now()",
        "enqueued_at = now() - interval '90 days'",
        "undeliverable_at = now() - interval '90 days'",
    ] {
        let message_id = Uuid::now_v7();
        enqueue(pool, message_id, &command(), &payload(), None)
            .await
            .expect("enqueuing");
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "update operations.outbox set {end} where message_id = $1"
        )))
        .bind(message_id)
        .execute(pool)
        .await
        .expect("aging the row");
    }

    let mut connection = pool.acquire().await.expect("a connection");
    let month = Duration::from_hours(24 * 30);
    let removed = outbox()
        .delete_published(&mut connection, month, 100)
        .await
        .expect("collecting");
    assert_eq!(removed, 1, "only the message published outside the window");
    assert_eq!(counts(pool).await, (1, 1));

    // The cleanup closes the pool, and that waits for each connection that is out.
    drop(connection);
    harness.cleanup().await.expect("cleanup");
}

/// O-15. The inbox keeps a message for each durable, and forgets it only after its window.
#[tokio::test]
async fn the_inbox_admits_a_message_once_for_each_durable() {
    let harness = TestDatabase::create().await.expect("a test database");
    let mut connection = harness.pool().acquire().await.expect("a connection");
    let message_id = Uuid::now_v7();
    let subject = "evt.platform.operation.reported.v1";

    for (durable, first) in [("one", true), ("one", false), ("two", true)] {
        assert_eq!(
            inbox()
                .record(&mut connection, durable, message_id, subject)
                .await
                .expect("recording"),
            first,
            "{durable}"
        );
    }
    sqlx::query("update operations.inbox set consumed_at = now() - interval '90 days' where consumer = 'one'")
        .execute(&mut *connection)
        .await
        .expect("aging the row");
    let removed = inbox()
        .delete_consumed(&mut connection, Duration::from_hours(24 * 30), 100)
        .await
        .expect("collecting");
    assert_eq!(removed, 1);

    drop(connection);
    harness.cleanup().await.expect("cleanup");
}
