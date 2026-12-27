//! The deletion of an item from the library (`docs/specs/library-deletion.md`).

#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used,
    reason = "assertions in a test binary"
)]

use std::collections::VecDeque;
use std::sync::Mutex;

use jiff::{SignedDuration, Timestamp};
use platform_operations::Operation;
use platform_operations::library_deletions::{
    Eraser, Family, Item, KIND, Removed, holds_captures, record, removals, run_next,
};
use platform_persistence::test_support::TestDatabase;
use ratatoskr_operation_contracts::{OperationResultRef, OperationStatus};
use sqlx::PgPool;
use uuid::Uuid;

const CORRELATION: &str = "correlation:01a0153f-63e5-7010-a4c9-1fe6c43bcc39";
const OWNER: Uuid = Uuid::from_u128(0x018f_0000_0000_7000_8000_0000_0000_0a01);
const OTHER: Uuid = Uuid::from_u128(0x018f_0000_0000_7000_8000_0000_0000_0a02);
const SOURCE: Uuid = Uuid::from_u128(0x018f_0000_0000_7000_8000_0000_0000_0b01);
const CAPTURE: &str = "content.capture.submit";

/// `seconds` after a fixed time.
fn at(seconds: i64) -> Timestamp {
    Timestamp::from_second(1_700_000_000 + seconds).expect("a fixed timestamp")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Call {
    Analyses(Item),
    Files(Item),
}

/// Answers `true` unless an answer is prepared, and remembers the calls.
#[derive(Default)]
struct Services {
    answers: Mutex<VecDeque<bool>>,
    calls: Mutex<Vec<Call>>,
}

impl Services {
    fn answering(answers: impl IntoIterator<Item = bool>) -> Self {
        Self {
            answers: Mutex::new(answers.into_iter().collect()),
            calls: Mutex::default(),
        }
    }

    fn take(&self, call: Call) -> bool {
        self.calls.lock().unwrap().push(call);
        self.answers.lock().unwrap().pop_front().unwrap_or(true)
    }

    fn calls(&self) -> Vec<Call> {
        std::mem::take(&mut self.calls.lock().unwrap())
    }
}

impl Eraser for Services {
    fn remove_analyses(&self, item: &Item) -> impl Future<Output = bool> + Send {
        std::future::ready(self.take(Call::Analyses(*item)))
    }

    fn erase_files(&self, item: &Item) -> impl Future<Output = bool> + Send {
        std::future::ready(self.take(Call::Files(*item)))
    }
}

fn item(owner: Uuid, family: Family, asked: i64) -> Item {
    Item {
        owner,
        family,
        source_id: SOURCE,
        requested_at: at(asked),
    }
}

async fn delete(pool: &PgPool, item: &Item) -> Uuid {
    let mut transaction = pool.begin().await.expect("a transaction");
    let operation = platform_operations::accept(
        &mut *transaction,
        item.owner,
        KIND,
        CORRELATION,
        None,
        None,
        item.requested_at,
    )
    .await
    .expect("accepting");
    record(&mut transaction, operation.operation_id, item)
        .await
        .expect("recording");
    transaction.commit().await.expect("a commit");
    operation.operation_id
}

/// A capture that ended with `target`, and whose key is in the ledger.
async fn captured(pool: &PgPool, owner: Uuid, key: &str, target: &str, accepted: i64) -> Uuid {
    let operation = platform_operations::accept(
        pool,
        owner,
        CAPTURE,
        CORRELATION,
        Some(key),
        Some("ratatoskr-extractor"),
        at(accepted),
    )
    .await
    .expect("a capture")
    .operation_id;
    let result: OperationResultRef = serde_json::from_value(serde_json::json!({
        "result_kind": "content.document",
        "target": target,
    }))
    .expect("a result");
    platform_operations::record_result(pool, operation, &result, at(accepted))
        .await
        .expect("a stored result");
    let mut transaction = pool.begin().await.expect("a transaction");
    let reservation = platform_idempotency::reserve(
        &mut transaction,
        owner,
        "/v1/captures",
        CAPTURE,
        platform_idempotency::Digest::of_key(key),
        platform_idempotency::Digest::of_body(key.as_bytes()),
        at(accepted),
        SignedDuration::from_hours(1),
    )
    .await
    .expect("a reservation");
    let platform_idempotency::Outcome::Proceed(row) = reservation.outcome() else {
        panic!("a new key");
    };
    platform_idempotency::complete(&mut *transaction, row, Some(operation), 202, at(accepted))
        .await
        .expect("a complete reservation");
    transaction.commit().await.expect("a commit");
    operation
}

async fn read(pool: &PgPool, operation: Uuid) -> Operation {
    platform_operations::find(pool, operation)
        .await
        .expect("reading")
        .expect("the operation")
}

async fn keys(pool: &PgPool) -> Vec<Uuid> {
    let ledger: Vec<Uuid> = sqlx::query_scalar(
        "select operation_id from operations.idempotency_records order by operation_id",
    )
    .fetch_all(pool)
    .await
    .expect("the ledger");
    let held: Vec<Uuid> = sqlx::query_scalar(
        "select operation_id from operations.operations
          where idempotency_key is not null order by operation_id",
    )
    .fetch_all(pool)
    .await
    .expect("the keys");
    assert_eq!(ledger, held);
    held
}

/// What an operator does after a restore.
async fn reopen(pool: &PgPool, now: i64) {
    sqlx::query(
        "update operations.library_deletions
            set step = 'analyses', attempts = 0, attempted_at = null,
                reopened_at = $1::text::timestamptz, next_attempt_at = $1::text::timestamptz",
    )
    .bind(at(now).to_string())
    .execute(pool)
    .await
    .expect("reopened rows");
}

#[tokio::test]
async fn an_article_leaves_knowledge_and_then_the_extractor() {
    let harness = TestDatabase::create().await.expect("a test database");
    let pool = harness.pool();
    let article = item(OWNER, Family::Article, 10);
    let operation = delete(pool, &article).await;
    let services = Services::default();

    assert!(run_next(pool, &services, at(11)).await.unwrap());
    assert_eq!(services.calls(), [Call::Analyses(article)]);
    let now = read(pool, operation).await;
    assert_eq!(now.status, OperationStatus::Running);
    assert_eq!(now.stage.as_deref(), Some("erasing_files"));
    assert!(!now.is_cancellable());

    assert!(run_next(pool, &services, at(11)).await.unwrap());
    assert_eq!(services.calls(), [Call::Files(article)]);
    assert_eq!(
        read(pool, operation).await.status,
        OperationStatus::Succeeded
    );
    assert!(!run_next(pool, &services, at(9999)).await.unwrap());

    // Nothing else has files.
    let post = item(OWNER, Family::Social, 20);
    let operation = delete(pool, &post).await;
    assert!(run_next(pool, &services, at(21)).await.unwrap());
    assert_eq!(services.calls(), [Call::Analyses(post)]);
    assert_eq!(
        read(pool, operation).await.status,
        OperationStatus::Succeeded
    );
    harness.cleanup().await.expect("cleanup");
}

#[tokio::test]
async fn a_deletion_is_repeated_until_nothing_is_left() {
    let harness = TestDatabase::create().await.expect("a test database");
    let pool = harness.pool();
    let operation = delete(pool, &item(OWNER, Family::Article, 0)).await;
    let services = Services::answering([false, false, true, false, false, false]);

    assert!(run_next(pool, &services, at(0)).await.unwrap());
    assert!(!run_next(pool, &services, at(4)).await.unwrap());
    assert!(run_next(pool, &services, at(5)).await.unwrap());
    assert!(!run_next(pool, &services, at(14)).await.unwrap());
    // The next step is due at once, and its wait begins small again.
    assert!(run_next(pool, &services, at(15)).await.unwrap());
    assert!(run_next(pool, &services, at(15)).await.unwrap());
    assert!(!run_next(pool, &services, at(19)).await.unwrap());
    assert!(run_next(pool, &services, at(20)).await.unwrap());
    assert_eq!(services.calls().len(), 5);

    // A day without an answer. The wait has a bound, and the reaper does not end the operation.
    let services = Services {
        answers: Mutex::new(std::iter::repeat_n(false, 200).collect()),
        ..Services::default()
    };
    let mut tries = 0;
    for minute in 1..=1440 {
        tries += usize::from(
            run_next(pool, &services, at(20 + minute * 60))
                .await
                .unwrap(),
        );
    }
    assert!((140..=150).contains(&tries), "{tries}");
    let day = SignedDuration::from_hours(24);
    let reaped = platform_operations::reconcile::run_once(pool, day, 100, at(200_000))
        .await
        .unwrap();
    assert_eq!(reaped.reconciled, 0);

    assert!(
        run_next(pool, &Services::default(), at(200_000))
            .await
            .unwrap()
    );
    assert_eq!(
        read(pool, operation).await.status,
        OperationStatus::Succeeded
    );
    harness.cleanup().await.expect("cleanup");
}

#[tokio::test]
async fn the_captures_of_the_item_are_marked_and_give_their_keys_back() {
    let harness = TestDatabase::create().await.expect("a test database");
    let pool = harness.pool();
    let target = format!("document:{SOURCE}");
    let first = captured(pool, OWNER, "first", &target, 0).await;
    let again = captured(pool, OWNER, "again", &target, 1).await;
    let elsewhere = captured(pool, OWNER, "elsewhere", &format!("document:{OTHER}"), 1).await;
    let theirs = captured(pool, OTHER, "first", &target, 1).await;
    let later = captured(pool, OWNER, "later", &target, 11).await;

    delete(pool, &item(OWNER, Family::Article, 10)).await;
    let services = Services::answering([false]);
    assert!(run_next(pool, &services, at(12)).await.unwrap());
    assert_eq!(removals(pool, OWNER, None, 10).await.unwrap(), []);
    assert_eq!(keys(pool).await.len(), 5);

    assert!(run_next(pool, &services, at(20)).await.unwrap());
    let removed = removals(pool, OWNER, None, 10).await.unwrap();
    assert_eq!(
        removed
            .iter()
            .map(|one| one.operation_id)
            .collect::<Vec<_>>(),
        [first, again]
    );
    assert!(removed.iter().all(|one| one.removed_at >= at(20)));
    let mut kept = vec![elsewhere, theirs, later];
    kept.sort();
    assert_eq!(keys(pool).await, kept);
    assert_eq!(removals(pool, OTHER, None, 10).await.unwrap(), []);
    harness.cleanup().await.expect("cleanup");
}

#[tokio::test]
async fn the_cursor_of_the_removals_misses_none() {
    let harness = TestDatabase::create().await.expect("a test database");
    let pool = harness.pool();
    let target = format!("document:{SOURCE}");
    for key in ["a", "b", "c"] {
        captured(pool, OWNER, key, &target, 0).await;
    }
    delete(pool, &item(OWNER, Family::Article, 10)).await;
    let services = Services::default();
    while run_next(pool, &services, at(100)).await.unwrap() {}
    let cursor = |last: &Removed| Some((last.removed_at, last.operation_id));
    let page = removals(pool, OWNER, None, 2).await.unwrap();
    assert_eq!(page.len(), 2);
    let rest = removals(pool, OWNER, cursor(&page[1]), 2).await.unwrap();
    assert_eq!(rest.len(), 1);
    let end = cursor(&rest[0]);

    // The clock went back in between. The new removal still comes after the cursor.
    let post = captured(pool, OWNER, "d", &format!("social_source:{SOURCE}"), 0).await;
    delete(pool, &item(OWNER, Family::Social, 20)).await;
    assert!(run_next(pool, &services, at(50)).await.unwrap());
    let next = removals(pool, OWNER, end, 2).await.unwrap();
    assert_eq!(next.len(), 1);
    assert_eq!(next[0].operation_id, post);
    harness.cleanup().await.expect("cleanup");
}

#[tokio::test]
async fn a_reopened_deletion_goes_last_and_changes_nothing_that_a_user_sees() {
    let harness = TestDatabase::create().await.expect("a test database");
    let pool = harness.pool();
    let target = format!("document:{SOURCE}");
    captured(pool, OWNER, "first", &target, 0).await;
    let old = item(OWNER, Family::Article, 10);
    let operation = delete(pool, &old).await;
    let services = Services::default();
    while run_next(pool, &services, at(11)).await.unwrap() {}
    services.calls();
    let before = read(pool, operation).await;
    let removed = removals(pool, OWNER, None, 10).await.unwrap();

    // The restored database has the capture without its mark, and lacks one of the operations.
    sqlx::query("update operations.operations set item_removed_at = null")
        .execute(pool)
        .await
        .expect("no marks");
    let mut transaction = pool.begin().await.expect("a transaction");
    let unknown = item(OTHER, Family::Note, 12);
    record(&mut transaction, Uuid::now_v7(), &unknown)
        .await
        .unwrap();
    transaction.commit().await.expect("a commit");
    reopen(pool, 1000).await;
    let later = captured(pool, OWNER, "later", &target, 1001).await;
    let new = item(OTHER, Family::Repository, 1002);
    delete(pool, &new).await;

    while run_next(pool, &services, at(1002)).await.unwrap() {}
    let calls = services.calls();
    assert_eq!(calls[0], Call::Analyses(new));
    for call in [
        Call::Analyses(old),
        Call::Files(old),
        Call::Analyses(unknown),
    ] {
        assert!(calls.contains(&call), "{call:?}");
    }
    assert_eq!(calls.len(), 4);
    let after = read(pool, operation).await;
    assert_eq!(after.status_changed_at, before.status_changed_at);
    assert_eq!(after.status, OperationStatus::Succeeded);
    // The mark is as old as the deletion, so a reader with a cursor does not see it again.
    let end = removed
        .last()
        .map(|last| (last.removed_at, last.operation_id));
    assert_eq!(removals(pool, OWNER, end, 10).await.unwrap(), []);
    assert_eq!(removals(pool, OWNER, None, 10).await.unwrap().len(), 1);
    assert_eq!(keys(pool).await, [later]);
    let raised: i64 = sqlx::query_scalar("select count(*) from operations.outbox")
        .fetch_one(pool)
        .await
        .expect("the outbox");
    assert_eq!(raised, 0);
    harness.cleanup().await.expect("cleanup");
}

#[tokio::test]
async fn an_open_deletion_holds_the_automatic_captures_for_a_bounded_time() {
    let harness = TestDatabase::create().await.expect("a test database");
    let pool = harness.pool();
    let mut connection = pool.acquire().await.expect("a connection");
    let mut holds = async |owner, asked, now| {
        holds_captures(&mut connection, owner, at(asked), at(now))
            .await
            .unwrap()
    };
    assert!(!holds(OWNER, 0, 0).await);
    delete(pool, &item(OWNER, Family::Note, 5)).await;
    assert!(!holds(OWNER, 4, 6).await, "only an article has an address");

    delete(pool, &item(OWNER, Family::Article, 10)).await;
    assert!(holds(OWNER, 20, 20).await);
    assert!(!holds(OTHER, 20, 20).await);
    assert!(holds(OWNER, 20, 10 + 3599).await);
    assert!(!holds(OWNER, 20, 10 + 3601).await);

    let services = Services::default();
    while run_next(pool, &services, at(30)).await.unwrap() {}
    assert!(!holds(OWNER, 31, 31).await);
    assert!(
        holds(OWNER, 9, 31).await,
        "the answer is from before the deletion"
    );

    // A reopened one holds them until its first try, however that ends.
    reopen(pool, 100_000).await;
    assert!(holds(OWNER, 200_000, 200_000).await);
    let away = Services::answering([false, false]);
    while run_next(pool, &away, at(200_000)).await.unwrap() {}
    assert!(!holds(OWNER, 200_000, 200_000).await);
    drop(connection);
    harness.cleanup().await.expect("cleanup");
}
