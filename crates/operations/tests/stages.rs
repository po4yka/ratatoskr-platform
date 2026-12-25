//! A new stage under the same status: what a client sees, and what an old report cannot undo.

#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used,
    reason = "assertions in a test binary"
)]

use jiff::{SignedDuration, Timestamp};
use platform_eventing::consumer::test_support::deliver;
use platform_eventing::{Incoming, MessageClass, Outcome, Subject};
use platform_operations::{Operation, ProgressProjection};
use platform_persistence::test_support::TestDatabase;
use sqlx::PgPool;
use uuid::Uuid;

const CORRELATION: &str = "correlation:01a0153f-63e5-7010-a4c9-1fe6c43bcc39";
const OWNER: Uuid = Uuid::from_u128(0x018f_0000_0000_7000_8000_0000_0000_0a01);

fn start() -> Timestamp {
    Timestamp::from_second(1_700_000_000).expect("a fixed timestamp")
}

/// `seconds` after the operation was accepted.
fn at(seconds: i64) -> Timestamp {
    start() + SignedDuration::from_secs(seconds)
}

async fn accept(pool: &PgPool) -> Uuid {
    platform_operations::accept(
        pool,
        OWNER,
        "github.sync",
        CORRELATION,
        None,
        Some("ratatoskr-github"),
        start(),
    )
    .await
    .expect("accepting")
    .operation_id
}

/// Deliver one report of the service, which was made `reported` seconds and arrives `received`
/// seconds after the start. Each has its own message id, as after a second publication.
async fn report(
    pool: &PgPool,
    operation_id: Uuid,
    body: serde_json::Value,
    reported: i64,
    received: i64,
) -> Outcome {
    let mut envelope = serde_json::json!({
        "producer": "ratatoskr-github",
        "tenant_id": format!("user:{OWNER}"),
        "occurred_at": at(reported).to_string(),
        "payload": body,
    });
    envelope["payload"]["operation_id"] = serde_json::json!(operation_id);
    send(pool, envelope, received).await
}

async fn send(pool: &PgPool, envelope: serde_json::Value, received: i64) -> Outcome {
    let message = Incoming {
        message_id: Uuid::now_v7(),
        subject: Subject::new(MessageClass::Event, "platform.operation.reported.v1")
            .expect("a subject"),
        producer: "ratatoskr-github".to_owned(),
        payload: envelope,
    };
    deliver(pool, &ProgressProjection, &message, at(received))
        .await
        .expect("delivering")
        .expect("a message id that is new")
}

fn running(stage: &str) -> serde_json::Value {
    serde_json::json!({ "status": "running", "stage": stage })
}

async fn read(pool: &PgPool, operation_id: Uuid) -> Operation {
    platform_operations::find(pool, operation_id)
        .await
        .expect("reading")
        .expect("the operation")
}

/// The entries that the event stream of the operation replays, as `status/stage/percent`.
async fn entries(pool: &PgPool, operation_id: Uuid) -> Vec<String> {
    platform_operations::progress_since(pool, operation_id, None, 100)
        .await
        .expect("the progress")
        .into_iter()
        .map(|entry| {
            let status = serde_json::to_value(entry.status).expect("a status");
            format!(
                "{}/{}/{}",
                status.as_str().expect("a word"),
                entry.stage.unwrap_or_default(),
                entry
                    .progress_percent
                    .map_or_else(String::new, |percent| percent.to_string()),
            )
        })
        .collect()
}

async fn notifications(pool: &PgPool) -> i64 {
    sqlx::query_scalar("select count(*) from operations.outbox")
        .fetch_one(pool)
        .await
        .expect("a count")
}

/// Every stage reaches the reader, the status keeps its time, and only the end notifies.
#[tokio::test]
async fn each_stage_of_a_running_operation_is_recorded() {
    let harness = TestDatabase::create().await.expect("a test database");
    let pool = harness.pool();
    let operation = accept(pool).await;

    let queued = serde_json::json!({ "status": "queued" });
    assert_eq!(
        report(pool, operation, queued, 1, 1).await,
        Outcome::Applied
    );
    for (second, stage) in [(2, "stars"), (3, "waiting_for_rate_limit"), (4, "stars")] {
        let outcome = report(pool, operation, running(stage), second, second).await;
        assert_eq!(outcome, Outcome::Applied, "{stage}");
        let current = read(pool, operation).await;
        assert_eq!(current.stage.as_deref(), Some(stage));
        assert_eq!(
            current.status_changed_at,
            at(2),
            "a stage does not change the time of the status"
        );
    }
    let mut half = running("stars");
    half["progress_percent"] = serde_json::json!(50);
    assert_eq!(report(pool, operation, half, 5, 5).await, Outcome::Applied);
    assert_eq!(read(pool, operation).await.progress_percent, Some(50));
    assert_eq!(notifications(pool).await, 0, "a stage notifies nobody");

    let failed = serde_json::json!({
        "status": "failed",
        "error": { "code": "github.sync.failed", "message": "It failed.", "retryable": true },
    });
    assert_eq!(
        report(pool, operation, failed, 6, 6).await,
        Outcome::Applied
    );
    assert_eq!(notifications(pool).await, 1);
    assert_eq!(
        entries(pool, operation).await,
        [
            "queued//",
            "running/stars/",
            "running/waiting_for_rate_limit/",
            "running/stars/",
            "running/stars/50",
            "failed//",
        ]
    );

    harness.cleanup().await.expect("cleanup");
}

/// The bus delivers late and twice. The time in the envelope decides, not the time of arrival.
#[tokio::test]
async fn an_older_report_does_not_move_the_stage_back() {
    let harness = TestDatabase::create().await.expect("a test database");
    let pool = harness.pool();
    let operation = accept(pool).await;

    report(pool, operation, running("stars"), 10, 10).await;
    report(pool, operation, running("star_lists"), 20, 20).await;
    let before = entries(pool, operation).await;

    let again = report(pool, operation, running("stars"), 10, 30).await;
    assert_eq!(again, Outcome::Skipped, "a report that came before");
    let late = report(pool, operation, running("waiting_for_rate_limit"), 15, 31).await;
    assert_eq!(
        late,
        Outcome::Skipped,
        "a report that comes for the first time"
    );
    // The same content is no news, but it says that the stage still stood at second 40.
    let same = report(pool, operation, running("star_lists"), 40, 40).await;
    assert_eq!(same, Outcome::Skipped);
    let between = report(pool, operation, running("waiting_for_rate_limit"), 30, 41).await;
    assert_eq!(between, Outcome::Skipped, "older than the repeated one");

    let current = read(pool, operation).await;
    assert_eq!(current.stage.as_deref(), Some("star_lists"));
    assert_eq!(entries(pool, operation).await, before);

    harness.cleanup().await.expect("cleanup");
}

/// A report whose envelope names no time cannot be put in order, so it moves no stage.
#[tokio::test]
async fn a_report_without_a_time_moves_only_the_status() {
    let harness = TestDatabase::create().await.expect("a test database");
    let pool = harness.pool();
    let operation = accept(pool).await;
    let envelope = |stage: &str| {
        let mut body = running(stage);
        body["operation_id"] = serde_json::json!(operation);
        serde_json::json!({
            "producer": "ratatoskr-github", "tenant_id": format!("user:{OWNER}"), "payload": body,
        })
    };

    assert_eq!(send(pool, envelope("stars"), 1).await, Outcome::Applied);
    assert_eq!(
        send(pool, envelope("star_lists"), 2).await,
        Outcome::Skipped
    );
    assert_eq!(entries(pool, operation).await, ["running/stars/"]);

    harness.cleanup().await.expect("cleanup");
}

#[tokio::test]
async fn no_stage_changes_after_the_end() {
    let harness = TestDatabase::create().await.expect("a test database");
    let pool = harness.pool();
    let operation = accept(pool).await;
    report(pool, operation, running("stars"), 1, 1).await;
    let end = serde_json::json!({ "status": "succeeded" });
    report(pool, operation, end, 2, 2).await;
    let before = entries(pool, operation).await;

    for body in [
        running("star_lists"),
        serde_json::json!({ "status": "succeeded", "stage": "star_lists" }),
    ] {
        assert_eq!(report(pool, operation, body, 3, 3).await, Outcome::Skipped);
    }
    assert_eq!(read(pool, operation).await.stage.as_deref(), Some("stars"));
    assert_eq!(entries(pool, operation).await, before);

    harness.cleanup().await.expect("cleanup");
}

/// A new stage is a sign of life for the reaper, and a repeated report is none.
#[tokio::test]
async fn a_new_stage_keeps_an_operation_alive_and_a_repeated_one_does_not() {
    let harness = TestDatabase::create().await.expect("a test database");
    let pool = harness.pool();
    let moves = accept(pool).await;
    let repeats = accept(pool).await;
    for operation in [moves, repeats] {
        report(pool, operation, running("stars"), 1, 1).await;
    }
    report(pool, moves, running("star_lists"), 3000, 3000).await;
    report(pool, repeats, running("stars"), 3000, 3000).await;

    let window = SignedDuration::from_secs(3600);
    let pass = platform_operations::reconcile::run_once(pool, window, 100, at(4000))
        .await
        .expect("a pass");
    assert_eq!(pass.reconciled, 1);
    assert!(read(pool, moves).await.terminated_at.is_none());
    assert!(read(pool, repeats).await.terminated_at.is_some());

    harness.cleanup().await.expect("cleanup");
}
