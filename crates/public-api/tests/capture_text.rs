//! The text of an Instagram or Threads post that the browser extension sends with its capture.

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
use serde_json::{Value, json};

mod common_session;

use common_session::{AUDIENCE, CREDENTIAL, app, seed_session, send, state};

/// The limit of the contract type `PostText`, in bytes of UTF-8.
const LONGEST: usize = 65_536;

const INSTAGRAM: (&str, &str) = ("instagram", "https://www.instagram.com/p/Cx1AbcDefGh/");
const THREADS: (&str, &str) = (
    "threads",
    "https://www.threads.com/@ratatoskr/post/Cx1AbcDefGh",
);
const X: (&str, &str) = ("x", "https://x.com/ratatoskr/status/20");

async fn start() -> (TestDatabase, Router) {
    let harness = TestDatabase::create().await.expect("a test database");
    seed_session(harness.pool(), CREDENTIAL, AUDIENCE, SessionKind::Browser).await;
    let app = app(state(&harness));
    (harness, app)
}

/// A capture of the extension, with `text` as it stands in the JSON of the body.
fn capture((provider, url): (&str, &str), text: &str) -> String {
    format!(
        r#"{{"url":"{url}","social":{{"provider":"{provider}","captured_at":"2026-08-27T10:00:00Z","acquisition":"browser_extension","saved_authority":"explicit_user_capture","text":{text}}}}}"#
    )
}

async fn submit(app: &Router, key: &str, body: String) -> (StatusCode, Value) {
    let request = Request::builder()
        .method("POST")
        .uri("/v1/captures")
        .header("content-type", "application/json")
        .header("authorization", format!("Bearer {CREDENTIAL}"))
        .header("idempotency-key", key)
        .body(Body::from(body))
        .expect("a request");
    send(app, request).await
}

/// The payload of the one command of the operation in `answer`.
async fn command(pool: &sqlx::PgPool, answer: &Value) -> Value {
    let envelope: Value =
        sqlx::query_scalar("select payload from operations.outbox where operation_id = $1::uuid")
            .bind(answer["operation_id"].as_str())
            .fetch_one(pool)
            .await
            .expect("the one command");
    envelope["payload"].clone()
}

/// The tables of the database that hold `marker` anywhere in a row.
async fn tables_with(pool: &sqlx::PgPool, marker: &str) -> Vec<String> {
    let tables: Vec<String> = sqlx::query_scalar(
        "select format('%I.%I', schemaname, tablename) from pg_tables
          where schemaname not in ('pg_catalog', 'information_schema') order by 1",
    )
    .fetch_all(pool)
    .await
    .expect("the tables");
    let mut found = Vec::new();
    for table in tables {
        let query = format!("select exists (select 1 from {table} t where t::text like $1)");
        let holds: bool = sqlx::query_scalar(sqlx::AssertSqlSafe(query))
            .bind(format!("%{marker}%"))
            .fetch_one(pool)
            .await
            .expect("a search");
        if holds {
            found.push(table);
        }
    }
    found
}

#[tokio::test]
async fn the_text_goes_into_the_command_and_nowhere_else() {
    let (harness, app) = start().await;
    let pool = harness.pool();
    let text = "first line of Mimisbrunnr\r\n\tsecond line \u{1F9ED}";

    for source in [INSTAGRAM, THREADS] {
        let body = capture(source, &json!(text).to_string());
        let (status, answer) = submit(&app, source.0, body).await;
        assert_eq!(status, StatusCode::ACCEPTED, "{answer}");
        assert_eq!(command(pool, &answer).await["text"], text, "{}", source.0);
        assert!(!answer.to_string().contains("Mimisbrunnr"));
    }
    assert_eq!(
        tables_with(pool, "Mimisbrunnr").await,
        ["operations.outbox"]
    );
    harness.cleanup().await.expect("cleanup");
}

#[tokio::test]
async fn a_text_with_nothing_to_show_is_left_out() {
    let (harness, app) = start().await;
    for (index, text) in ["null", r#""""#, r#"" \r\n\t \u00a0\u2003 ""#]
        .into_iter()
        .enumerate()
    {
        for source in [INSTAGRAM, X] {
            let key = format!("{}-{index}", source.0);
            let (status, answer) = submit(&app, &key, capture(source, text)).await;
            assert_eq!(status, StatusCode::ACCEPTED, "{text}: {answer}");
            let payload = command(harness.pool(), &answer).await;
            assert!(payload.get("text").is_none(), "{text}: {payload}");
        }
    }
    harness.cleanup().await.expect("cleanup");
}

#[tokio::test]
async fn a_text_that_no_service_could_read_is_refused_before_an_operation_exists() {
    let (harness, app) = start().await;
    let too_long = json!("é".repeat(LONGEST / 2 + 1)).to_string();
    for (name, source, text) in [
        ("x", X, r#""a post of X""#),
        ("too-long", INSTAGRAM, too_long.as_str()),
        ("nul", INSTAGRAM, r#""a\u0000b""#),
        ("escape", THREADS, r#""a\u001b[31mb""#),
        ("delete", THREADS, r#""a\u007fb""#),
        ("vertical-tab", THREADS, r#"" \u000b ""#),
        ("surrogate", INSTAGRAM, r#""a\ud800b""#),
        ("number", INSTAGRAM, "1"),
    ] {
        let (status, answer) = submit(&app, name, capture(source, text)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{name}: {answer}");
        assert_eq!(answer["code"], "platform.request.invalid", "{name}");
        assert_eq!(answer["retryable"], false, "{name}");
    }
    let operations: i64 = sqlx::query_scalar("select count(*) from operations.operations")
        .fetch_one(harness.pool())
        .await
        .expect("a count");
    assert_eq!(operations, 0);
    harness.cleanup().await.expect("cleanup");
}

/// The longest text in its longest JSON form: every byte is an escape of 6 bytes. It fits into the
/// default body limit of 1 MiB, and its command fits into the 1 MiB that a broker takes by default.
#[tokio::test]
async fn the_longest_text_passes_every_size_limit() {
    let (harness, app) = start().await;
    let pool = harness.pool();
    let body = capture(THREADS, &format!("\"{}\"", r"\u0022".repeat(LONGEST)));
    assert!(body.len() > 6 * LONGEST);

    let (status, answer) = submit(&app, "longest", body.clone()).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{answer}");
    let text = command(pool, &answer).await["text"].clone();
    assert_eq!(text.as_str().map(str::len), Some(LONGEST));
    let message: i32 =
        sqlx::query_scalar("select octet_length(payload::text) from operations.outbox")
            .fetch_one(pool)
            .await
            .expect("a size");
    assert!(message < 1_048_576, "{message}");

    let (status, again) = submit(&app, "longest", body).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{again}");
    assert_eq!(again["operation_id"], answer["operation_id"]);
    harness.cleanup().await.expect("cleanup");
}
