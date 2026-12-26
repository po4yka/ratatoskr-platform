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
    platform_operations::fail_archive_delivery(
        pool,
        import,
        "platform.ai_archive.delivery_failed",
        now(),
    )
    .await
    .expect("the failure is recorded");

    assert_eq!(raised(pool).await, []);

    harness.cleanup().await.expect("cleanup");
}

#[tokio::test]
async fn a_failed_entry_of_a_feed_raises_nothing() {
    let harness = TestDatabase::create().await.expect("a test database");
    let pool = harness.pool();
    let operation = accept(pool, "content.capture.submit", Some(EXTRACTOR)).await;
    platform_operations::mark_from_feed(pool, operation)
        .await
        .expect("the mark");
    report(pool, EXTRACTOR, operation, failed()).await;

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

const GITHUB: &str = "ratatoskr-github";

/// A schedule of the owner with this name.
async fn schedule(pool: &sqlx::PgPool, name: &str) -> Uuid {
    let schedule_id = Uuid::now_v7();
    sqlx::query(
        "insert into operations.schedules
             (schedule_id, service_name, name, owner_user_id, command_type, operation_kind, payload,
              cron_expression, next_due_at, enabled, created_at, updated_at)
         values ($1, $2, $3, $4, 'github.sync.requested.v1', 'github.sync',
                 '{\"mode\": \"incremental\"}'::jsonb, '0 * * * *', now(), true, now(), now())",
    )
    .bind(schedule_id)
    .bind(GITHUB)
    .bind(name)
    .bind(OWNER)
    .execute(pool)
    .await
    .expect("the schedule");
    schedule_id
}

/// A synchronization that the schedule started, as the scheduler records it.
async fn occurrence(pool: &sqlx::PgPool, schedule_id: Uuid) -> Uuid {
    let operation = accept(pool, "github.sync", Some(GITHUB)).await;
    sqlx::query(
        "insert into operations.schedule_occurrences
             (occurrence_id, schedule_id, due_at, published_at, drift_seconds, operation_id)
         values ($1, $2, clock_timestamp(), clock_timestamp(), 0, $3)",
    )
    .bind(Uuid::now_v7())
    .bind(schedule_id)
    .bind(operation)
    .execute(pool)
    .await
    .expect("the occurrence");
    operation
}

fn failed_with(code: &str) -> Value {
    let mut body = failed();
    body["error"]["code"] = json!(code);
    body
}

/// The operations that the notifications name, oldest first.
async fn named(pool: &sqlx::PgPool) -> Vec<String> {
    raised(pool)
        .await
        .into_iter()
        .map(|(_, notification)| {
            notification
                .operation_ref
                .expect("the operation")
                .to_string()
        })
        .collect()
}

#[tokio::test]
async fn a_schedule_that_keeps_failing_raises_one_until_it_succeeds() {
    let harness = TestDatabase::create().await.expect("a test database");
    let pool = harness.pool();
    let hourly = schedule(pool, "stars-incremental").await;
    let daily = schedule(pool, "stars-full").await;
    let mut expected = Vec::new();

    for good_end in [
        json!({"status": "succeeded"}),
        // GitHub reports a synchronization of the stars alone this way, without a result.
        json!({
            "status": "partially_succeeded",
            "warnings": [{"code": "github.sync.star_lists_failed", "message": "No star lists."}],
        }),
    ] {
        let first = occurrence(pool, hourly).await;
        report(pool, GITHUB, first, failed()).await;
        expected.push(format!("operation:{first}"));
        for _ in 0..3 {
            let next = occurrence(pool, hourly).await;
            report(pool, GITHUB, next, failed()).await;
        }
        // A cancelled synchronization says nothing about the provider.
        let cancelled = occurrence(pool, hourly).await;
        report(pool, GITHUB, cancelled, json!({"status": "cancelled"})).await;
        let next = occurrence(pool, hourly).await;
        report(pool, GITHUB, next, failed()).await;
        assert_eq!(named(pool).await, expected, "one for each series");

        let good = occurrence(pool, hourly).await;
        report(pool, GITHUB, good, good_end).await;
    }

    // Another schedule of the same service and owner has its own series.
    let other = occurrence(pool, daily).await;
    report(pool, GITHUB, other, failed()).await;
    expected.push(format!("operation:{other}"));
    assert_eq!(named(pool).await, expected);

    harness.cleanup().await.expect("cleanup");
}

#[tokio::test]
async fn work_that_the_user_asked_for_raises_one_for_each_failure() {
    let harness = TestDatabase::create().await.expect("a test database");
    let pool = harness.pool();
    let hourly = schedule(pool, "stars-incremental").await;
    let scheduled = occurrence(pool, hourly).await;
    report(pool, GITHUB, scheduled, failed()).await;
    let mut expected = vec![format!("operation:{scheduled}")];

    for _ in 0..2 {
        let asked = accept(pool, "github.sync", Some(GITHUB)).await;
        report(pool, GITHUB, asked, failed()).await;
        expected.push(format!("operation:{asked}"));
    }
    // Its success is no success of the schedule.
    let asked = accept(pool, "github.sync", Some(GITHUB)).await;
    report(pool, GITHUB, asked, json!({"status": "succeeded"})).await;
    let next = occurrence(pool, hourly).await;
    report(pool, GITHUB, next, failed()).await;

    assert_eq!(named(pool).await, expected);

    harness.cleanup().await.expect("cleanup");
}

#[tokio::test]
async fn a_failure_that_its_service_explains_raises_nothing() {
    let harness = TestDatabase::create().await.expect("a test database");
    let pool = harness.pool();
    let explained = failed_with("github.sync.reauthorization_required");
    let asked = accept(pool, "github.sync", Some(GITHUB)).await;
    report(pool, GITHUB, asked, explained.clone()).await;
    let hourly = schedule(pool, "stars-incremental").await;
    let scheduled = occurrence(pool, hourly).await;
    report(pool, GITHUB, scheduled, explained).await;
    assert_eq!(raised(pool).await, []);

    // Platform has said nothing about this schedule, so it still names another failure.
    let other = occurrence(pool, hourly).await;
    report(pool, GITHUB, other, failed()).await;
    assert_eq!(named(pool).await, [format!("operation:{other}")]);

    harness.cleanup().await.expect("cleanup");
}

#[tokio::test]
async fn silent_scheduled_work_belongs_to_the_same_series() {
    let harness = TestDatabase::create().await.expect("a test database");
    let pool = harness.pool();
    let hourly = schedule(pool, "stars-incremental").await;
    for _ in 0..3 {
        occurrence(pool, hourly).await;
    }
    // This one keeps a result, and it did not finish either.
    let started = occurrence(pool, hourly).await;
    report(
        pool,
        GITHUB,
        started,
        json!({
            "status": "running",
            "results": [{
                "result_kind": "content.document",
                "target": "document:018f0000-0000-7000-8000-000000000d10",
            }],
        }),
    )
    .await;

    platform_operations::reconcile::run_once(
        pool,
        jiff::SignedDuration::from_hours(24),
        10,
        now() + jiff::SignedDuration::from_hours(48),
    )
    .await
    .expect("a pass");
    let next = occurrence(pool, hourly).await;
    report(pool, GITHUB, next, failed()).await;

    assert_eq!(raised(pool).await.len(), 1);

    harness.cleanup().await.expect("cleanup");
}

/// Two instances of Edge can apply two failures of one schedule at the same moment.
#[tokio::test]
async fn simultaneous_failures_of_one_schedule_raise_one() {
    let harness = TestDatabase::create().await.expect("a test database");
    let pool = harness.pool();
    let hourly = schedule(pool, "stars-incremental").await;
    let mut operations = Vec::new();
    for _ in 0..6 {
        operations.push(occurrence(pool, hourly).await);
    }

    let mut reports = tokio::task::JoinSet::new();
    for operation in operations {
        let pool = pool.clone();
        reports.spawn(async move { report(&pool, GITHUB, operation, failed()).await });
    }
    reports.join_all().await;

    assert_eq!(raised(pool).await.len(), 1);

    harness.cleanup().await.expect("cleanup");
}
