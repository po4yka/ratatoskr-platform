//! What becomes of a key when its window has ended (`docs/specs/content-capture.md`, "The key of a
//! capture"): the operation gives it back, and a repeat is new work.

#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used,
    reason = "assertions in a test binary"
)]

use axum::Router;
use axum::body::Body;
use http::{Request, StatusCode};
use platform_identity::SessionKind;
use platform_persistence::test_support::TestDatabase;
use serde_json::Value;
use uuid::Uuid;

mod common_session;

use common_session::{AUDIENCE, CREDENTIAL, app, now, seed_session, send, state};

const CAPTURE: &str = r#"{"url":"https://example.test/article"}"#;

async fn post(app: &Router, path: &str, key: &str, body: &str) -> (StatusCode, Value) {
    let request = Request::builder()
        .method("POST")
        .uri(path)
        .header("content-type", "application/json")
        .header("authorization", format!("Bearer {CREDENTIAL}"))
        .header("idempotency-key", key)
        .body(Body::from(body.to_owned()))
        .expect("a request");
    send(app, request).await
}

async fn capture(app: &Router) -> Value {
    let (status, answer) = post(app, "/v1/captures", "one", CAPTURE).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{answer}");
    answer["operation_id"].clone()
}

async fn end_windows(pool: &sqlx::PgPool) {
    sqlx::query(
        "update operations.idempotency_records
            set reserved_at = reserved_at - interval '32 days',
                completed_at = completed_at - interval '32 days',
                expires_at = expires_at - interval '32 days'",
    )
    .execute(pool)
    .await
    .expect("older keys");
}

async fn count(pool: &sqlx::PgPool, table: &str) -> i64 {
    sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "select count(*) from operations.{table}"
    )))
    .fetch_one(pool)
    .await
    .expect("a count")
}

async fn edge(kind: SessionKind) -> (TestDatabase, Router) {
    let harness = TestDatabase::create().await.expect("a test database");
    seed_session(harness.pool(), CREDENTIAL, AUDIENCE, kind).await;
    let app = app(state(&harness));
    (harness, app)
}

/// The two places that end a window: the repeat itself, and the hourly collection.
#[tokio::test]
async fn a_capture_after_its_window_is_a_new_operation() {
    let (harness, app) = edge(SessionKind::Device).await;
    let first = capture(&app).await;

    end_windows(harness.pool()).await;
    let second = capture(&app).await;
    assert_ne!(second, first);
    assert_eq!(capture(&app).await, second);

    end_windows(harness.pool()).await;
    let collected = platform_idempotency::collect_expired(harness.pool(), now())
        .await
        .expect("a collection");
    assert_eq!(collected, 1);
    let third = capture(&app).await;
    assert!(third != second && third != first);
    assert_eq!(count(harness.pool(), "outbox").await, 3);
    harness.cleanup().await.expect("cleanup");
}

#[tokio::test]
async fn two_late_repeats_at_once_make_one_operation() {
    let (harness, app) = edge(SessionKind::Device).await;
    let first = capture(&app).await;
    end_windows(harness.pool()).await;
    let (left, right) = tokio::join!(capture(&app), capture(&app));
    assert_eq!(left, right);
    assert_ne!(left, first);
    assert_eq!(count(harness.pool(), "operations").await, 2);
    harness.cleanup().await.expect("cleanup");
}

/// The ledger counts the route and the operation does not, so the second route finds the key taken.
#[tokio::test]
async fn one_key_on_two_routes_of_one_kind_is_a_conflict() {
    let (harness, app) = edge(SessionKind::TelegramMiniApp).await;
    capture(&app).await;
    let blob = serde_json::json!({ "blob": {
        "owner_service": "ratatoskr-telegram",
        "digest": { "algorithm": "sha256", "hex": "ab".repeat(32) },
        "media_type": "application/pdf",
        "length_bytes": 1024,
    }})
    .to_string();
    let (status, answer) = post(&app, "/v1/captures/blobs", "one", &blob).await;
    assert_eq!(status, StatusCode::CONFLICT, "{answer}");
    assert_eq!(answer["code"], "platform.request.idempotency_conflict");
    assert_eq!(answer["retryable"], false);
    assert_eq!(count(harness.pool(), "operations").await, 1);
    assert_eq!(count(harness.pool(), "outbox").await, 1);
    harness.cleanup().await.expect("cleanup");
}

/// Only the index of the key makes a conflict. Another refusal of the database, here another unique
/// index, can end, and the client may try again.
#[tokio::test]
async fn another_database_error_stays_retryable() {
    let (harness, app) = edge(SessionKind::Device).await;
    sqlx::query("create unique index one_per_user on operations.operations (owner_user_id)")
        .execute(harness.pool())
        .await
        .expect("an index");
    capture(&app).await;
    let (status, answer) = post(&app, "/v1/captures", "two", CAPTURE).await;
    assert_eq!(status, StatusCode::GATEWAY_TIMEOUT, "{answer}");
    assert_eq!(answer["retryable"], true);
    harness.cleanup().await.expect("cleanup");
}

/// The key of a scheduled occurrence has no window, and the collection leaves it alone.
#[tokio::test]
async fn a_scheduled_occurrence_keeps_its_key() {
    let harness = TestDatabase::create().await.expect("a test database");
    let pool = harness.pool();
    let due = "2026-01-05T06:00:00Z"
        .parse::<jiff::Timestamp>()
        .expect("an instant");
    let schedule = Uuid::now_v7();
    let due_text = due.to_string();
    sqlx::query(
        "insert into operations.schedules
             (schedule_id, service_name, name, owner_user_id, command_type, operation_kind, payload,
              cron_expression, next_due_at, enabled, created_at, updated_at)
         values ($1, 'ratatoskr-github', 'sync', $2, 'github.sync.requested.v1', 'github.sync',
                 '{\"mode\": \"incremental\"}'::jsonb, '* * * * *', $3::text::timestamptz, true,
                 $3::text::timestamptz, $3::text::timestamptz)",
    )
    .bind(schedule)
    .bind(Uuid::now_v7())
    .bind(&due_text)
    .execute(pool)
    .await
    .expect("a schedule");
    let report = platform_scheduling::run_once(pool, 8, due)
        .await
        .expect("a pass");
    assert_eq!(report.published, 1);

    platform_idempotency::collect_expired(pool, now())
        .await
        .expect("a collection");
    let key: Option<String> =
        sqlx::query_scalar("select idempotency_key from operations.operations")
            .fetch_one(pool)
            .await
            .expect("an operation");
    let occurrence = platform_scheduling::occurrence_id(schedule, due);
    assert_eq!(key, Some(occurrence.to_string()));

    sqlx::query("update operations.schedules set next_due_at = $1::text::timestamptz")
        .bind(&due_text)
        .execute(pool)
        .await
        .expect("a schedule that is due again");
    let report = platform_scheduling::run_once(pool, 8, due)
        .await
        .expect("a pass");
    assert_eq!((report.published, report.suppressed), (0, 1));
    assert_eq!(count(pool, "operations").await, 1);
    harness.cleanup().await.expect("cleanup");
}
