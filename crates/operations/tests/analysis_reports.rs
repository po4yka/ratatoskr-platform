//! The extractor hands a finished document to the analysis, and a social service a preserved post.
//! Knowledge ends the operation.

#![allow(
    clippy::expect_used,
    clippy::panic,
    clippy::unwrap_used,
    reason = "assertions in a test binary"
)]

use platform_eventing::Outcome;
use platform_eventing::consumer::test_support::deliver;
use platform_eventing::{Incoming, Subject};
use platform_operations::ProgressProjection;
use platform_persistence::test_support::TestDatabase;
use ratatoskr_identifiers::OperationId;
use ratatoskr_identifiers::SocialSourceId;
use ratatoskr_operation_contracts::{OperationReported, OperationSnapshot, OperationStatus};
use ratatoskr_social_contracts::handed_over_report;
use serde_json::json;
use uuid::Uuid;

const CORRELATION: &str = "correlation:01a0153f-63e5-7010-a4c9-1fe6c43bcc39";
const OWNER: Uuid = Uuid::from_u128(0x018f_0000_0000_7000_8000_0000_0000_0d01);
const OTHER: Uuid = Uuid::from_u128(0x018f_0000_0000_7000_8000_0000_0000_0d02);
const DOCUMENT: &str = "document:018f0000-0000-7000-8000-000000000d10";
const ANALYSIS: &str = "analysis:018f0000-0000-7000-8000-000000000d11";

const EXTRACTOR: &str = "ratatoskr-extractor";
const KNOWLEDGE: &str = "ratatoskr-knowledge";
const SOCIAL: [&str; 3] = ["ratatoskr-x", "ratatoskr-instagram", "ratatoskr-threads"];
const CAPTURE: &str = "content.capture.submit";

fn now() -> jiff::Timestamp {
    jiff::Timestamp::from_second(1_700_000_000).expect("a fixed timestamp")
}

/// What the extractor reports when the document is saved and the analysis begins.
fn document_saved(operation_id: Uuid) -> OperationReported {
    report(
        operation_id,
        json!({
            "status": "running",
            "stage": "analysis",
            "results": [{"result_kind": "content.document", "target": DOCUMENT}],
        }),
    )
}

/// What Knowledge reports at the end.
fn analysis_ended(operation_id: Uuid, status: &str) -> OperationReported {
    let mut body = json!({
        "status": status,
        "results": [{"result_kind": "knowledge.analysis", "target": ANALYSIS}],
    });
    if status == "partially_succeeded" {
        set(
            &mut body,
            "warnings",
            json!([{"code": "knowledge.analysis.partial", "message": "A part is missing."}]),
        );
    }
    if status == "cancelled" {
        set(&mut body, "results", json!([]));
    }
    report(operation_id, body)
}

fn set(object: &mut serde_json::Value, name: &str, value: serde_json::Value) {
    object
        .as_object_mut()
        .expect("an object")
        .insert(name.to_owned(), value);
}

fn report(operation_id: Uuid, mut body: serde_json::Value) -> OperationReported {
    set(&mut body, "operation_id", json!(OperationId(operation_id)));
    serde_json::from_value(body).expect("a valid report")
}

fn message(producer: &str, tenant: Option<Uuid>, report: &OperationReported) -> Incoming {
    let mut envelope = json!({
        "event_id": Uuid::now_v7(),
        "producer": producer,
        "payload": report,
    });
    if let Some(tenant) = tenant {
        set(&mut envelope, "tenant_id", json!(format!("user:{tenant}")));
    }
    Incoming {
        message_id: Uuid::now_v7(),
        subject: Subject::parse("evt.platform.operation.reported.v1").expect("the subject"),
        producer: producer.to_owned(),
        payload: envelope,
    }
}

async fn accept(pool: &sqlx::PgPool, kind: &str, lane: &str) -> Uuid {
    platform_operations::accept(pool, OWNER, kind, CORRELATION, None, Some(lane), now())
        .await
        .expect("accepting")
        .operation_id
}

async fn delivered(pool: &sqlx::PgPool, incoming: &Incoming) -> Option<Outcome> {
    deliver(pool, &ProgressProjection, incoming, now())
        .await
        .expect("delivering")
}

async fn snapshot(pool: &sqlx::PgPool, operation_id: Uuid) -> OperationSnapshot {
    platform_operations::snapshot(pool, operation_id)
        .await
        .expect("a valid snapshot")
}

fn targets(snapshot: &OperationSnapshot) -> Vec<String> {
    let mut targets: Vec<String> = snapshot
        .results
        .iter()
        .map(|result| result.target.to_string())
        .collect();
    targets.sort();
    targets
}

#[tokio::test]
async fn knowledge_ends_a_capture_and_the_document_result_stays() {
    let harness = TestDatabase::create().await.expect("a test database");
    let pool = harness.pool();

    for (token, status, results) in [
        (
            "succeeded",
            OperationStatus::Succeeded,
            vec![ANALYSIS, DOCUMENT],
        ),
        (
            "partially_succeeded",
            OperationStatus::PartiallySucceeded,
            vec![ANALYSIS, DOCUMENT],
        ),
        ("cancelled", OperationStatus::Cancelled, vec![DOCUMENT]),
    ] {
        let operation = accept(pool, CAPTURE, EXTRACTOR).await;
        let saved = message(EXTRACTOR, Some(OWNER), &document_saved(operation));
        assert_eq!(delivered(pool, &saved).await, Some(Outcome::Applied));
        let running = snapshot(pool, operation).await;
        assert_eq!(running.status, OperationStatus::Running);
        assert_eq!(running.stage.map(String::from).as_deref(), Some("analysis"));
        assert_eq!(targets(&snapshot(pool, operation).await), [DOCUMENT]);

        let ended = message(KNOWLEDGE, Some(OWNER), &analysis_ended(operation, token));
        assert_eq!(
            delivered(pool, &ended).await,
            Some(Outcome::Applied),
            "{token}"
        );
        let last = snapshot(pool, operation).await;
        assert_eq!(last.status, status);
        assert_eq!(targets(&last), results, "{token}");
    }

    harness.cleanup().await.expect("cleanup");
}

/// The two services publish on their own, so the last report can arrive first.
#[tokio::test]
async fn an_end_that_overtakes_the_document_loses_nothing() {
    let harness = TestDatabase::create().await.expect("a test database");
    let pool = harness.pool();
    let operation = accept(pool, CAPTURE, EXTRACTOR).await;

    let ended = message(
        KNOWLEDGE,
        Some(OWNER),
        &analysis_ended(operation, "succeeded"),
    );
    assert_eq!(delivered(pool, &ended).await, Some(Outcome::Applied));
    let saved = message(EXTRACTOR, Some(OWNER), &document_saved(operation));
    assert_eq!(delivered(pool, &saved).await, Some(Outcome::Skipped));

    let last = snapshot(pool, operation).await;
    assert_eq!(last.status, OperationStatus::Succeeded);
    assert_eq!(targets(&last), [ANALYSIS, DOCUMENT]);

    harness.cleanup().await.expect("cleanup");
}

#[tokio::test]
async fn knowledge_may_report_only_for_a_capture_and_its_owner() {
    let harness = TestDatabase::create().await.expect("a test database");
    let pool = harness.pool();

    for (kind, lane, tenant) in [
        ("github.sync", "ratatoskr-github", Some(OWNER)),
        ("notes.file.write", "ratatoskr-notes", Some(OWNER)),
        (
            "channel_digest.run",
            "ratatoskr-channel-digests",
            Some(OWNER),
        ),
        ("sites.release.build", "ratatoskr-sites", Some(OWNER)),
        (CAPTURE, EXTRACTOR, Some(OTHER)),
        (CAPTURE, EXTRACTOR, None),
        (CAPTURE, "ratatoskr-x", Some(OTHER)),
        (CAPTURE, "ratatoskr-x", None),
    ] {
        let operation = accept(pool, kind, lane).await;
        let ended = message(KNOWLEDGE, tenant, &analysis_ended(operation, "succeeded"));
        assert_eq!(
            delivered(pool, &ended).await,
            Some(Outcome::Rejected),
            "{kind} of {lane} for {tenant:?}"
        );
        let untouched = snapshot(pool, operation).await;
        assert_eq!(untouched.status, OperationStatus::Accepted);
        assert_eq!(untouched.results, []);
    }

    // Knowledge ends the work of another service. No capture is dispatched to it.
    platform_operations::accept(
        pool,
        OWNER,
        CAPTURE,
        CORRELATION,
        None,
        Some(KNOWLEDGE),
        now(),
    )
    .await
    .expect_err("Knowledge is not a lane");

    harness.cleanup().await.expect("cleanup");
}

/// Both orders for each social service. An analysis that gave nothing ends with a warning and
/// without a result of its own, and the preserved post stays.
#[tokio::test]
async fn knowledge_ends_a_social_capture_and_the_post_stays() {
    let harness = TestDatabase::create().await.expect("a test database");
    let pool = harness.pool();
    let post = Uuid::from_u128(0x018f_0000_0000_7000_8000_0000_0000_0d12);
    let post_target = format!("social_source:{post}");

    let services = SOCIAL
        .iter()
        .flat_map(|service| [(service, true), (service, false)]);
    for (service, post_first) in services {
        for (token, status, results) in [
            (
                "succeeded",
                OperationStatus::Succeeded,
                vec![ANALYSIS, &post_target],
            ),
            (
                "partially_succeeded",
                OperationStatus::PartiallySucceeded,
                vec![&post_target],
            ),
            ("cancelled", OperationStatus::Cancelled, vec![&post_target]),
        ] {
            let case = format!("{service} {token}, post first: {post_first}");
            let operation = accept(pool, CAPTURE, service).await;
            let handed_over = handed_over_report(OperationId(operation), SocialSourceId(post))
                .expect("the report of a hand-over");
            let mut end = analysis_ended(operation, token);
            end.results.retain(|_| token == "succeeded");

            let mut deliveries = [
                (
                    message(service, Some(OWNER), &handed_over),
                    Outcome::Skipped,
                ),
                (message(KNOWLEDGE, Some(OWNER), &end), Outcome::Applied),
            ];
            if post_first {
                deliveries[0].1 = Outcome::Applied;
            } else {
                deliveries.reverse();
            }
            for (report, outcome) in &deliveries {
                assert_eq!(
                    delivered(pool, report).await.as_ref(),
                    Some(outcome),
                    "{case}"
                );
            }

            let last = snapshot(pool, operation).await;
            assert_eq!(last.status, status, "{case}");
            assert_eq!(targets(&last), results, "{case}");
        }
    }

    harness.cleanup().await.expect("cleanup");
}

/// The hand-over takes nothing from a social service: it still ends a capture on its own.
#[tokio::test]
async fn a_social_service_still_ends_a_capture_that_it_hands_to_nobody() {
    let harness = TestDatabase::create().await.expect("a test database");
    let pool = harness.pool();
    for service in SOCIAL {
        let operation = accept(pool, CAPTURE, service).await;
        let post = SocialSourceId(Uuid::now_v7());
        let preserved = ratatoskr_social_contracts::preserved_report(OperationId(operation), post)
            .expect("the report of a preserved post");
        let preserved = message(service, Some(OWNER), &preserved);
        assert_eq!(delivered(pool, &preserved).await, Some(Outcome::Applied));
        assert_eq!(
            snapshot(pool, operation).await.status,
            OperationStatus::Succeeded
        );
    }
    harness.cleanup().await.expect("cleanup");
}
