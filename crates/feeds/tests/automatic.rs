//! The captures that Platform makes without a further step, and their bounds (`docs/specs/feeds.md`).

#![allow(
    clippy::expect_used,
    clippy::panic,
    clippy::unwrap_used,
    clippy::indexing_slicing,
    reason = "assertions in a test binary"
)]

mod support;

use jiff::Timestamp;
use platform_feeds::{Change, EntryState, ReadOutcome, capture_waiting, read_due};
use platform_persistence::test_support::TestDatabase;
use sqlx::PgPool;
use support::{Fake, document, entry, hours, minutes, now, states, subscribe, user};
use uuid::Uuid;

/// A feed of `owner` with `count` entries that wait. Its addresses begin with `name`.
async fn waiting(pool: &PgPool, owner: Uuid, name: &str, count: usize) -> Uuid {
    let id = subscribe(pool, owner, &format!("https://{name}.test/feed"), 0).await;
    let named = |entries: Vec<_>| platform_feeds::FeedDocument {
        moved_to: None,
        ..document(entries)
    };
    let entries = (0..count)
        .rev()
        .map(|index| entry(&format!("{name}-{index:02}"), None))
        .collect();
    let reader = Fake::new([
        ReadOutcome::Read(named(Vec::new())),
        ReadOutcome::Read(named(entries)),
    ]);
    read_due(pool, &reader, now()).await.unwrap();
    sqlx::query("update platform_ingest.feeds set next_read_at = $2 where feed_id = $1")
        .bind(id)
        .bind(time::OffsetDateTime::UNIX_EPOCH)
        .execute(pool)
        .await
        .expect("a due feed");
    read_due(pool, &reader, now()).await.unwrap();
    id
}

/// End every operation that runs. A deferred one kept the document and has no analysis yet.
async fn end_all(pool: &PgPool, at: Timestamp, deferred: bool) {
    let ended: Vec<Uuid> = sqlx::query_scalar(
        "update operations.operations
            set status = $2, terminated_at = $1::text::timestamptz,
                status_changed_at = $1::text::timestamptz
          where terminated_at is null returning operation_id",
    )
    .bind(at.to_string())
    .bind(if deferred {
        "partially_succeeded"
    } else {
        "succeeded"
    })
    .fetch_all(pool)
    .await
    .expect("the end of the operations");
    if deferred {
        for operation in ended {
            sqlx::query(
                "insert into operations.operation_errors
                     (error_id, operation_id, severity, code, message, retryable, payload, recorded_at)
                 values ($1, $2, 'warning', 'knowledge.analysis.deferred', 'Later.', false,
                         '{}', now())",
            )
            .bind(Uuid::now_v7())
            .bind(operation)
            .execute(pool)
            .await
            .expect("a warning");
        }
    }
}

/// Capture until nothing more happens, as if each capture ended at once.
async fn drain(pool: &PgPool, daily: i32, at: Timestamp) -> usize {
    let mut captured = 0;
    loop {
        let step = capture_waiting(pool, &Fake::new([]), daily, at)
            .await
            .unwrap();
        if step == 0 {
            return captured;
        }
        captured += step;
        end_all(pool, at, false).await;
    }
}

async fn captured(pool: &PgPool, owner: Uuid, feed: Uuid) -> Vec<String> {
    states(pool, owner, feed)
        .await
        .into_iter()
        .filter(|(_, state)| *state == EntryState::Captured)
        .map(|(url, _)| url)
        .collect()
}

#[tokio::test]
async fn at_most_three_captures_run_at_a_time_and_the_newest_go_first() {
    let harness = TestDatabase::create().await.expect("a test database");
    let pool = harness.pool();
    let owner = user(pool).await;
    let feed = waiting(pool, owner, "a", 5).await;

    assert_eq!(
        capture_waiting(pool, &Fake::new([]), 20, now())
            .await
            .unwrap(),
        3
    );
    assert_eq!(
        capture_waiting(pool, &Fake::new([]), 20, now())
            .await
            .unwrap(),
        0
    );
    assert_eq!(
        captured(pool, owner, feed).await,
        ["a-04", "a-03", "a-02"].map(|name| format!("https://example.test/{name}"))
    );
    end_all(pool, now(), false).await;
    assert_eq!(
        capture_waiting(pool, &Fake::new([]), 20, now())
            .await
            .unwrap(),
        2
    );

    let quiet: bool = sqlx::query_scalar("select bool_and(from_feed) from operations.operations")
        .fetch_one(pool)
        .await
        .expect("the marks");
    assert!(quiet);
    let commands: i64 = sqlx::query_scalar(
        "select count(*) from operations.outbox where subject = 'cmd.content.capture.requested.v1'",
    )
    .fetch_one(pool)
    .await
    .expect("the commands");
    assert_eq!(commands, 5);

    harness.cleanup().await.expect("cleanup");
}

#[tokio::test]
async fn a_day_has_a_bound_for_each_feed_and_one_for_all_feeds() {
    let harness = TestDatabase::create().await.expect("a test database");
    let pool = harness.pool();
    let owner = user(pool).await;
    let first = waiting(pool, owner, "a", 15).await;
    let second = waiting(pool, owner, "b", 15).await;
    let change = Change {
        daily_captures: Some(4),
        ..Change::default()
    };
    platform_feeds::change(pool, owner, second, &change, now())
        .await
        .unwrap();

    // Ten of the one, four of the other.
    assert_eq!(drain(pool, 20, now()).await, 14);
    assert_eq!(captured(pool, owner, first).await.len(), 10);
    assert_eq!(captured(pool, owner, second).await.len(), 4);
    let page = platform_feeds::list(pool, owner, 10, 0, now())
        .await
        .unwrap();
    assert_eq!(page.captures_today, 14);

    // The end of a subscription gives nothing back, and another user has their own bound.
    platform_feeds::remove(pool, owner, first).await.unwrap();
    let third = waiting(pool, owner, "c", 15).await;
    assert_eq!(drain(pool, 20, now()).await, 6);
    assert_eq!(captured(pool, owner, third).await.len(), 6);
    let other = user(pool).await;
    let theirs = waiting(pool, other, "d", 1).await;
    assert_eq!(drain(pool, 20, now()).await, 1);
    assert_eq!(captured(pool, other, theirs).await.len(), 1);

    // What waited is captured on the next day.
    assert_eq!(drain(pool, 20, now() + hours(12)).await, 13);

    harness.cleanup().await.expect("cleanup");
}

#[tokio::test]
async fn a_bound_of_zero_leaves_every_entry_to_a_click() {
    let harness = TestDatabase::create().await.expect("a test database");
    let pool = harness.pool();
    let owner = user(pool).await;
    let feed = waiting(pool, owner, "a", 1).await;
    assert_eq!(
        capture_waiting(pool, &Fake::new([]), 0, now())
            .await
            .unwrap(),
        0
    );
    assert_eq!(states(pool, owner, feed).await[0].1, EntryState::Waiting);

    harness.cleanup().await.expect("cleanup");
}

#[tokio::test]
async fn an_entry_that_waited_a_week_is_left_to_the_user() {
    let harness = TestDatabase::create().await.expect("a test database");
    let pool = harness.pool();
    let owner = user(pool).await;
    let feed = waiting(pool, owner, "a", 1).await;
    platform_feeds::sweep(pool, now() + hours(7 * 24 - 1))
        .await
        .unwrap();
    assert_eq!(states(pool, owner, feed).await[0].1, EntryState::Waiting);
    let later = now() + hours(7 * 24 + 1);
    platform_feeds::sweep(pool, later).await.unwrap();
    assert_eq!(states(pool, owner, feed).await[0].1, EntryState::Skipped);
    assert_eq!(
        capture_waiting(pool, &Fake::new([]), 20, later)
            .await
            .unwrap(),
        0
    );

    harness.cleanup().await.expect("cleanup");
}

#[tokio::test]
async fn a_used_model_budget_stops_the_captures_until_the_next_day() {
    let harness = TestDatabase::create().await.expect("a test database");
    let pool = harness.pool();
    let owner = user(pool).await;
    waiting(pool, owner, "a", 9).await;

    assert_eq!(
        capture_waiting(pool, &Fake::new([]), 20, now())
            .await
            .unwrap(),
        3
    );
    end_all(pool, now(), true).await;
    let later = now() + minutes(5);
    assert_eq!(
        capture_waiting(pool, &Fake::new([]), 20, later)
            .await
            .unwrap(),
        0
    );

    // A capture that got its analysis shows that there is room again. This one is of the user.
    platform_operations::accept(
        pool,
        owner,
        "content.capture.submit",
        "correlation:01a0153f-63e5-7010-a4c9-1fe6c43bcc39",
        None,
        Some("ratatoskr-extractor"),
        now(),
    )
    .await
    .expect("a capture");
    end_all(pool, later, false).await;
    assert_eq!(
        capture_waiting(pool, &Fake::new([]), 20, later)
            .await
            .unwrap(),
        3
    );
    end_all(pool, later + minutes(1), true).await;
    assert_eq!(
        capture_waiting(pool, &Fake::new([]), 20, later + minutes(2))
            .await
            .unwrap(),
        0
    );
    assert_eq!(
        capture_waiting(pool, &Fake::new([]), 20, now() + hours(12))
            .await
            .unwrap(),
        3
    );

    harness.cleanup().await.expect("cleanup");
}

#[tokio::test]
async fn a_page_of_two_feeds_is_captured_once_and_a_paused_feed_waits() {
    let harness = TestDatabase::create().await.expect("a test database");
    let pool = harness.pool();
    let owner = user(pool).await;
    let first = waiting(pool, owner, "a", 1).await;
    let second = waiting(pool, owner, "b", 1).await;
    sqlx::query("update platform_ingest.feed_entries set url = 'https://example.test/same'")
        .execute(pool)
        .await
        .expect("one page");
    let pause = |paused| Change {
        paused: Some(paused),
        ..Change::default()
    };
    platform_feeds::change(pool, owner, second, &pause(true), now())
        .await
        .unwrap();
    assert_eq!(drain(pool, 20, now()).await, 1);
    assert_eq!(captured(pool, owner, second).await.len(), 0);

    platform_feeds::change(pool, owner, second, &pause(false), now())
        .await
        .unwrap();
    // The entry takes the operation that exists, and that is no capture.
    assert_eq!(drain(pool, 20, now()).await, 0);
    assert_eq!(
        captured(pool, owner, first).await,
        captured(pool, owner, second).await
    );
    let page = platform_feeds::list(pool, owner, 10, 0, now())
        .await
        .unwrap();
    assert_eq!(page.captures_today, 1);

    harness.cleanup().await.expect("cleanup");
}
