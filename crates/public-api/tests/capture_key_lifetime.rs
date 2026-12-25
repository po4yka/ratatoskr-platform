//! How long the key of a capture is known (`docs/specs/content-capture.md`, "The key of a capture").
//!
//! A phone keeps a capture for up to 30 days while it cannot reach the server, and repeats it with
//! the same key.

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

mod common_session;

use common_session::{AUDIENCE, CREDENTIAL, app, now, seed_session, send, state};

const CAPTURE: &str = r#"{"url":"https://example.test/article"}"#;

async fn post(app: &Router, path: &str, body: &str) -> String {
    let request = Request::builder()
        .method("POST")
        .uri(path)
        .header("content-type", "application/json")
        .header("authorization", format!("Bearer {CREDENTIAL}"))
        .header("idempotency-key", "one")
        .body(Body::from(body.to_owned()))
        .expect("a request");
    let (status, answer) = send(app, request).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{answer}");
    answer["operation_id"]
        .as_str()
        .expect("an operation")
        .to_owned()
}

/// Let `days` pass for every key, and collect the ones that ended, as Edge does each hour.
async fn pass(pool: &sqlx::PgPool, days: i32) {
    sqlx::query(
        "update operations.idempotency_records
            set reserved_at = reserved_at - make_interval(days => $1),
                completed_at = completed_at - make_interval(days => $1),
                expires_at = expires_at - make_interval(days => $1)",
    )
    .bind(days)
    .execute(pool)
    .await
    .expect("older keys");
    platform_idempotency::collect_expired(pool, now())
        .await
        .expect("a collection");
}

/// The first answer and the one after 30 days, to the same request.
async fn answers(kind: SessionKind, path: &str, body: &str) -> [String; 2] {
    let harness = TestDatabase::create().await.expect("a test database");
    seed_session(harness.pool(), CREDENTIAL, AUDIENCE, kind).await;
    let app = app(state(&harness));
    let first = post(&app, path, body).await;
    pass(harness.pool(), 30).await;
    let repeated = post(&app, path, body).await;
    let commands: i64 = sqlx::query_scalar("select count(*) from operations.outbox")
        .fetch_one(harness.pool())
        .await
        .expect("a count");
    assert_eq!(commands, 1);
    harness.cleanup().await.expect("cleanup");
    [first, repeated]
}

#[tokio::test]
async fn a_capture_repeated_after_30_days_finds_its_operation() {
    let [first, repeated] = answers(SessionKind::Device, "/v1/captures", CAPTURE).await;
    assert_eq!(repeated, first);
}

#[tokio::test]
async fn a_blob_capture_repeated_after_30_days_finds_its_operation() {
    let blob = serde_json::json!({ "blob": {
        "owner_service": "ratatoskr-telegram",
        "digest": { "algorithm": "sha256", "hex": "ab".repeat(32) },
        "media_type": "application/pdf",
        "length_bytes": 1024,
    }})
    .to_string();
    let [first, repeated] =
        answers(SessionKind::TelegramMiniApp, "/v1/captures/blobs", &blob).await;
    assert_eq!(repeated, first);
}

/// The key goes with its operation, so a repeat is a new capture and not a refusal, which a phone
/// would take as the end.
#[tokio::test]
async fn a_repeat_after_the_operation_was_removed_is_a_new_capture() {
    let harness = TestDatabase::create().await.expect("a test database");
    seed_session(harness.pool(), CREDENTIAL, AUDIENCE, SessionKind::Device).await;
    let app = app(state(&harness));
    let first = post(&app, "/v1/captures", CAPTURE).await;
    sqlx::query("delete from operations.operations")
        .execute(harness.pool())
        .await
        .expect("a removed operation");
    assert_ne!(post(&app, "/v1/captures", CAPTURE).await, first);
    harness.cleanup().await.expect("cleanup");
}

/// Every other command keeps the window of a day.
#[tokio::test]
async fn the_key_of_another_command_is_known_for_a_day() {
    let harness = TestDatabase::create().await.expect("a test database");
    seed_session(harness.pool(), CREDENTIAL, AUDIENCE, SessionKind::Browser).await;
    let app = app(state(&harness));
    post(
        &app,
        "/v1/channel-digests/runs",
        r#"{"output_language":"en"}"#,
    )
    .await;
    pass(harness.pool(), 1).await;
    let known: i64 = sqlx::query_scalar("select count(*) from operations.idempotency_records")
        .fetch_one(harness.pool())
        .await
        .expect("a count");
    assert_eq!(known, 0);
    harness.cleanup().await.expect("cleanup");
}
