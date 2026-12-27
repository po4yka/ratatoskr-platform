//! A page that the user deleted from the library stays away from the automatic captures
//! (`docs/specs/feeds.md`).

#![allow(
    clippy::expect_used,
    clippy::panic,
    clippy::unwrap_used,
    clippy::indexing_slicing,
    reason = "assertions in a test binary"
)]

mod support;

use jiff::Timestamp;
use platform_feeds::{Captured, Entry, EntryState, ReadOutcome, capture_waiting, read_due};
use platform_operations::library_deletions::{Family, Item, KIND, record};
use platform_persistence::test_support::TestDatabase;
use sqlx::PgPool;
use support::{Fake, document, entry, minutes, now, states, subscribe, user};
use uuid::Uuid;

const CORRELATION: &str = "correlation:01a0153f-63e5-7010-a4c9-1fe6c43bcc39";
const PAGE: &str = "https://example.test/page";
const OTHER: &str = "https://example.test/other";

async fn read_feed(pool: &PgPool, owner: Uuid, address: &str, names: &[&str]) -> Uuid {
    let feed = subscribe(pool, owner, address, 2).await;
    let entries: Vec<_> = names.iter().map(|name| entry(name, None)).collect();
    let read = platform_feeds::FeedDocument {
        moved_to: None,
        ..document(entries)
    };
    let reader = Fake::new([ReadOutcome::Read(read)]);
    read_due(pool, &reader, now()).await.unwrap();
    feed
}

/// A feed of `owner` whose entries wait, the newest first in the captures: `page`, then `other`.
async fn waiting(pool: &PgPool, owner: Uuid) -> Uuid {
    let feed = read_feed(pool, owner, "https://example.test/feed", &["page", "other"]).await;
    let found = states(pool, owner, feed).await;
    assert_eq!(found[0], (PAGE.to_owned(), EntryState::Waiting));
    feed
}

async fn entries(pool: &PgPool, owner: Uuid, feed: Uuid) -> Vec<Entry> {
    platform_feeds::list_entries(pool, owner, feed, None, None, 10)
        .await
        .unwrap()
        .unwrap()
}

async fn by_hand(pool: &PgPool, owner: Uuid, feed: Uuid, entry: Uuid) -> Captured {
    let session = platform_identity::session::create_session(
        pool,
        &platform_identity::NewSession {
            user_id: owner,
            kind: platform_identity::SessionKind::Browser,
            device_id: None,
            audience: "edge",
            token: None,
            issued_at: now(),
            expires_at: now() + minutes(60),
        },
    )
    .await
    .unwrap()
    .session_id;
    platform_feeds::capture_by_hand(pool, owner, session, feed, entry, CORRELATION, now())
        .await
        .unwrap()
        .unwrap()
}

async fn delete_article(pool: &PgPool, owner: Uuid, requested_at: Timestamp) {
    let mut transaction = pool.begin().await.unwrap();
    let operation = platform_operations::accept(
        &mut *transaction,
        owner,
        KIND,
        CORRELATION,
        None,
        None,
        requested_at,
    )
    .await
    .unwrap();
    let item = Item {
        owner,
        family: Family::Article,
        source_id: Uuid::now_v7(),
        requested_at,
    };
    record(&mut transaction, operation.operation_id, &item)
        .await
        .unwrap();
    transaction.commit().await.unwrap();
}

async fn end(pool: &PgPool, operation: Uuid, status: &str, warning: Option<&str>) {
    sqlx::query(
        "update operations.operations
            set status = $2, terminated_at = $3::text::timestamptz,
                status_changed_at = $3::text::timestamptz where operation_id = $1",
    )
    .bind(operation)
    .bind(status)
    .bind(now().to_string())
    .execute(pool)
    .await
    .unwrap();
    let Some(code) = warning else { return };
    sqlx::query(
        "insert into operations.operation_errors
             (error_id, operation_id, severity, code, message, retryable, payload, recorded_at)
         values ($1, $2, 'warning', $3, 'A warning.', false, '{}', now())",
    )
    .bind(Uuid::now_v7())
    .bind(operation)
    .bind(code)
    .execute(pool)
    .await
    .unwrap();
}

#[tokio::test]
async fn a_deleted_page_is_skipped_and_a_click_captures_it() {
    let harness = TestDatabase::create().await.expect("a test database");
    let pool = harness.pool();
    let owner = user(pool).await;
    let feed = waiting(pool, owner).await;
    let reader = Fake::new([]);
    reader.say_removed(owner, PAGE, Some(true));

    assert_eq!(capture_waiting(pool, &reader, 20, now()).await.unwrap(), 1);
    assert_eq!(
        states(pool, owner, feed).await,
        [
            (PAGE.to_owned(), EntryState::Skipped),
            (OTHER.to_owned(), EntryState::Captured),
        ]
    );
    let page = entries(pool, owner, feed).await[0].entry_id;
    assert!(by_hand(pool, owner, feed, page).await.new);
    harness.cleanup().await.expect("cleanup");
}

#[tokio::test]
async fn without_an_answer_nothing_is_captured() {
    let harness = TestDatabase::create().await.expect("a test database");
    let pool = harness.pool();
    let owner = user(pool).await;
    let feed = waiting(pool, owner).await;
    let theirs = user(pool).await;
    waiting(pool, theirs).await;
    let reader = Fake::new([]);
    reader.say_removed(owner, PAGE, None);

    // The two entries of the other user.
    assert_eq!(capture_waiting(pool, &reader, 20, now()).await.unwrap(), 2);
    assert_eq!(states(pool, owner, feed).await[1].1, EntryState::Waiting);
    reader.say_removed(owner, PAGE, Some(false));
    assert_eq!(capture_waiting(pool, &reader, 20, now()).await.unwrap(), 2);
    harness.cleanup().await.expect("cleanup");
}

#[tokio::test]
async fn an_open_deletion_holds_the_captures_for_an_hour_at_most() {
    let harness = TestDatabase::create().await.expect("a test database");
    let pool = harness.pool();
    let owner = user(pool).await;
    let feed = waiting(pool, owner).await;
    let reader = Fake::new([]);
    delete_article(pool, owner, now()).await;

    let soon = now() + minutes(59);
    assert_eq!(capture_waiting(pool, &reader, 20, soon).await.unwrap(), 0);
    let later = now() + minutes(61);
    assert_eq!(capture_waiting(pool, &reader, 20, later).await.unwrap(), 2);
    assert_eq!(states(pool, owner, feed).await[0].1, EntryState::Captured);
    harness.cleanup().await.expect("cleanup");
}

#[tokio::test]
async fn an_entry_whose_item_is_gone_leads_nowhere_and_is_captured_anew() {
    let harness = TestDatabase::create().await.expect("a test database");
    let pool = harness.pool();
    let owner = user(pool).await;
    let feed = waiting(pool, owner).await;
    let page = entries(pool, owner, feed).await[0].entry_id;
    let first = by_hand(pool, owner, feed, page).await.operation_id;
    let analysis = Uuid::now_v7();
    let result = serde_json::from_value(serde_json::json!({
        "result_kind": "knowledge.analysis", "target": format!("analysis:{analysis}"),
    }))
    .unwrap();
    platform_operations::record_result(pool, first, &result, now())
        .await
        .unwrap();
    end(pool, first, "succeeded", None).await;
    let read = entries(pool, owner, feed).await.remove(0);
    assert_eq!(
        (read.analysis_id, read.item_removed),
        (Some(analysis), false)
    );
    assert!(!by_hand(pool, owner, feed, page).await.new);

    sqlx::query("update operations.operations set item_removed_at = now() where operation_id = $1")
        .bind(first)
        .execute(pool)
        .await
        .unwrap();
    let read = entries(pool, owner, feed).await.remove(0);
    assert_eq!((read.analysis_id, read.item_removed), (None, true));
    let second = by_hand(pool, owner, feed, page).await;
    assert!(second.new);
    let read = entries(pool, owner, feed).await.remove(0);
    assert_eq!(read.operation_id, Some(second.operation_id));
    assert!(!read.item_removed);
    harness.cleanup().await.expect("cleanup");
}

#[tokio::test]
async fn a_click_tries_a_failed_analysis_again_and_the_loop_does_not() {
    let harness = TestDatabase::create().await.expect("a test database");
    let pool = harness.pool();
    let owner = user(pool).await;
    let feed = waiting(pool, owner).await;
    let list = entries(pool, owner, feed).await;
    let (page, other) = (list[0].entry_id, list[1].entry_id);
    let status = "partially_succeeded";

    let late = by_hand(pool, owner, feed, other).await.operation_id;
    end(pool, late, status, Some("knowledge.analysis.deferred")).await;
    assert!(!by_hand(pool, owner, feed, other).await.new);

    let failed = by_hand(pool, owner, feed, page).await.operation_id;
    let code = "knowledge.analysis.provider_refused";
    end(pool, failed, status, Some(code)).await;
    // Another feed has the same page. Its entry takes the operation that exists, which is no new cost.
    read_feed(pool, owner, "https://other.test/feed", &["page"]).await;
    let tomorrow = now() + minutes(24 * 60);
    let reader = Fake::new([]);
    assert_eq!(
        capture_waiting(pool, &reader, 20, tomorrow).await.unwrap(),
        0
    );
    assert!(by_hand(pool, owner, feed, page).await.new);
    harness.cleanup().await.expect("cleanup");
}
