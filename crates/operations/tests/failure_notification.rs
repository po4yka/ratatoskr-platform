//! Platform tells the owner when work ends badly while nobody waits for the answer.

#![allow(
    clippy::expect_used,
    clippy::panic,
    clippy::unwrap_used,
    clippy::indexing_slicing,
    reason = "assertions in a test binary"
)]

use platform_eventing::consumer::test_support::deliver;
use platform_eventing::{Incoming, Subject};
use platform_operations::ProgressProjection;
use platform_persistence::test_support::TestDatabase;
use ratatoskr_event_envelope::EventEnvelope;
use ratatoskr_notification_contracts::{NotificationClass, NotificationRaised};
use serde_json::{Value, json};
use uuid::Uuid;

const CORRELATION: &str = "correlation:01a0153f-63e5-7010-a4c9-1fe6c43bcc39";
const OWNER: Uuid = Uuid::from_u128(0x018f_0000_0000_7000_8000_0000_0000_0d01);
const EXTRACTOR: &str = "ratatoskr-extractor";

fn now() -> jiff::Timestamp {
    jiff::Timestamp::from_second(1_700_000_000).expect("a fixed timestamp")
}

async fn accept(pool: &sqlx::PgPool, kind: &str, reporter: Option<&str>) -> Uuid {
    platform_operations::accept(pool, OWNER, kind, CORRELATION, None, reporter, now())
        .await
        .expect("accepting")
        .operation_id
}

/// Deliver a report of `producer` for the operation, with `body` as its other members.
async fn report(pool: &sqlx::PgPool, producer: &str, operation_id: Uuid, mut body: Value) {
    body["operation_id"] = json!(operation_id);
    let incoming = Incoming {
        message_id: Uuid::now_v7(),
        subject: Subject::parse("evt.platform.operation.reported.v1").expect("the subject"),
        producer: producer.to_owned(),
        payload: json!({
            "event_id": Uuid::now_v7(),
            "producer": producer,
            "tenant_id": format!("user:{OWNER}"),
            "payload": body,
        }),
    };
    deliver(pool, &ProgressProjection, &incoming, now())
        .await
        .expect("delivering");
}

fn failed() -> Value {
    json!({
        "status": "failed",
        "error": {
            "code": "content.source.unreachable",
            "message": "The page did not answer.",
            "retryable": true,
        },
    })
}

/// Every notification in the outbox, oldest first, read as the consumer reads it.
async fn raised(pool: &sqlx::PgPool) -> Vec<(EventEnvelope, NotificationRaised)> {
    let rows: Vec<(Uuid, String, Value)> = sqlx::query_as(
        "select message_id, subject, payload from operations.outbox order by message_id",
    )
    .fetch_all(pool)
    .await
    .expect("the outbox");
    rows.into_iter()
        .map(|(message_id, subject, payload)| {
            assert_eq!(subject, "evt.platform.notification.raised.v1");
            let envelope = EventEnvelope::from_json(payload.to_string().as_bytes())
                .expect("a contract envelope");
            assert_eq!(envelope.event_id.0, message_id);
            let notification = envelope.payload_as().expect("the typed payload");
            (envelope, notification)
        })
        .collect()
}

#[tokio::test]
async fn a_reported_failure_raises_one_notification() {
    let harness = TestDatabase::create().await.expect("a test database");
    let pool = harness.pool();
    let operation = accept(pool, "content.capture.submit", Some(EXTRACTOR)).await;

    // The report arrives twice, as delivery at least once allows.
    report(pool, EXTRACTOR, operation, failed()).await;
    report(pool, EXTRACTOR, operation, failed()).await;

    let raised = raised(pool).await;
    assert_eq!(raised.len(), 1, "{raised:?}");
    let (envelope, notification) = &raised[0];
    let owner = format!("user:{OWNER}");
    assert_eq!(envelope.producer.as_str(), "ratatoskr-platform");
    assert_eq!(envelope.correlation_id.to_string(), CORRELATION);
    assert_eq!(
        envelope.aggregate_id.to_string(),
        format!("notification:{}", notification.notification_id)
    );
    assert_eq!(
        envelope.tenant_id.as_ref().map(ToString::to_string),
        Some(owner.clone())
    );
    assert_eq!(notification.recipient.to_string(), owner);
    assert_eq!(notification.class, NotificationClass::OperationFailed);
    assert_eq!(notification.title.as_str(), "The capture of a link failed");
    assert_eq!(
        notification
            .message
            .as_ref()
            .map(ratatoskr_identifiers::SafeMessage::as_str),
        Some("The page did not answer.")
    );
    assert_eq!(
        notification.operation_ref.as_ref().map(ToString::to_string),
        Some(format!("operation:{operation}"))
    );

    harness.cleanup().await.expect("cleanup");
}

#[tokio::test]
async fn an_end_that_is_no_failure_raises_nothing() {
    let harness = TestDatabase::create().await.expect("a test database");
    let pool = harness.pool();
    for body in [
        json!({"status": "succeeded"}),
        json!({"status": "cancelled"}),
        json!({
            "status": "partially_succeeded",
            "warnings": [{"code": "content.document.partial", "message": "A part is missing."}],
        }),
    ] {
        let operation = accept(pool, "content.capture.submit", Some(EXTRACTOR)).await;
        report(pool, EXTRACTOR, operation, body).await;
    }
    // Edge answered the request itself, so its caller knows already.
    let import = accept(pool, "ai_archive.import", None).await;
    platform_operations::fail_ai_archive_delivery(pool, import, now())
        .await
        .expect("the failure is recorded");

    assert_eq!(raised(pool).await, []);

    harness.cleanup().await.expect("cleanup");
}

#[tokio::test]
async fn a_stale_operation_raises_one_notification() {
    let harness = TestDatabase::create().await.expect("a test database");
    let pool = harness.pool();
    let silent = accept(pool, "sites.release.build", Some("ratatoskr-sites")).await;
    let saved = accept(pool, "content.capture.submit", Some(EXTRACTOR)).await;
    report(
        pool,
        EXTRACTOR,
        saved,
        json!({
            "status": "running",
            "stage": "analysis",
            "results": [{
                "result_kind": "content.document",
                "target": "document:018f0000-0000-7000-8000-000000000d10",
            }],
        }),
    )
    .await;

    let later = now() + jiff::SignedDuration::from_hours(48);
    for _ in 0..2 {
        platform_operations::reconcile::run_once(
            pool,
            jiff::SignedDuration::from_hours(24),
            10,
            later,
        )
        .await
        .expect("a pass");
    }

    let mut titles: Vec<(String, String)> = raised(pool)
        .await
        .into_iter()
        .map(|(_, notification)| {
            assert_eq!(notification.class, NotificationClass::OperationFailed);
            (
                notification
                    .operation_ref
                    .expect("the operation")
                    .to_string(),
                notification.title.as_str().to_owned(),
            )
        })
        .collect();
    titles.sort();
    let mut expected = vec![
        (
            format!("operation:{silent}"),
            "A site build failed".to_owned(),
        ),
        (
            format!("operation:{saved}"),
            "The capture of a link did not finish".to_owned(),
        ),
    ];
    expected.sort();
    assert_eq!(titles, expected);

    harness.cleanup().await.expect("cleanup");
}
