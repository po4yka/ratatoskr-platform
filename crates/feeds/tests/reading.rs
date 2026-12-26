//! What Platform does with the answers of a feed: which entries wait, when it asks again, and when it
//! stops (`docs/specs/feeds.md`). The reader is a fake that gives one prepared answer after another.

#![allow(
    clippy::expect_used,
    clippy::panic,
    clippy::unwrap_used,
    clippy::indexing_slicing,
    reason = "assertions in a test binary"
)]

mod support;

use jiff::SignedDuration;
use platform_feeds::{
    Change, EntryState, FeedState, PausedReason, ReadError, ReadOutcome, ReadStep, read_due,
};
use platform_persistence::test_support::TestDatabase;
use support::{FEED, Fake, document, entry, feed, hours, minutes, now, states, subscribe, user};

#[tokio::test]
async fn the_entries_of_the_first_read_are_known() {
    let harness = TestDatabase::create().await.expect("a test database");
    let pool = harness.pool();
    let owner = user(pool).await;
    let id = subscribe(pool, owner, FEED, 2).await;
    let reader = Fake::new([ReadOutcome::Read(document([
        entry("d", None),
        entry("c", None),
        entry("b", None),
        entry("a", None),
    ]))]);

    assert_eq!(
        read_due(pool, &reader, now()).await.unwrap(),
        ReadStep::Done
    );

    // The two newest are the ones that the user asked for.
    assert_eq!(
        states(pool, owner, id).await,
        [
            ("d", EntryState::Waiting),
            ("c", EntryState::Waiting),
            ("b", EntryState::Known),
            ("a", EntryState::Known),
        ]
        .map(|(name, state)| (format!("https://example.test/{name}"), state))
    );
    let stored = feed(pool, owner, id).await;
    assert_eq!(stored.state, FeedState::Active);
    assert_eq!(stored.title.as_deref(), Some("A feed"));
    assert_eq!(
        stored.feed_url.as_deref(),
        Some("https://example.test/atom.xml")
    );
    assert_eq!(stored.last_read_at, Some(now()));
    let wait = stored.next_read_at.unwrap().duration_since(now());
    assert!(wait >= hours(1) && wait <= minutes(66), "{wait}");
    // Nothing else is due.
    assert_eq!(
        read_due(pool, &reader, now()).await.unwrap(),
        ReadStep::Idle
    );

    harness.cleanup().await.expect("cleanup");
}

#[tokio::test]
async fn only_what_the_site_published_later_is_new() {
    let harness = TestDatabase::create().await.expect("a test database");
    let pool = harness.pool();
    let owner = user(pool).await;
    let id = subscribe(pool, owner, FEED, 0).await;
    let later = now() + hours(2);
    let reader = Fake::new([
        ReadOutcome::Read(document([entry("a", None)])),
        ReadOutcome::Read(document([
            // The oldest first, as some feeds do it. The dates decide the order.
            entry("old", Some(now() - hours(100))),
            entry("b", Some(now() + minutes(30))),
            entry("c", Some(now() + minutes(60))),
        ])),
        ReadOutcome::Read(document([
            entry("e", None),
            // The same page under a new identifier, and the same identifier again.
            platform_feeds::DocumentEntry {
                id: "changed".to_owned(),
                ..entry("c", None)
            },
            entry("b", None),
        ])),
    ]);
    read_due(pool, &reader, now()).await.unwrap();
    read_due(pool, &reader, later).await.unwrap();
    let expected = [
        ("c", EntryState::Waiting),
        ("b", EntryState::Waiting),
        ("old", EntryState::Known),
        ("a", EntryState::Known),
    ]
    .map(|(name, state)| (format!("https://example.test/{name}"), state));
    assert_eq!(states(pool, owner, id).await, expected);

    let change = Change {
        capture: Some(platform_feeds::CaptureMode::Manual),
        ..Change::default()
    };
    platform_feeds::change(pool, owner, id, &change, later)
        .await
        .unwrap();
    read_due(pool, &reader, later + hours(2)).await.unwrap();
    let listed = states(pool, owner, id).await;
    assert_eq!(listed.len(), 5);
    assert_eq!(
        listed[0],
        ("https://example.test/e".to_owned(), EntryState::New)
    );

    harness.cleanup().await.expect("cleanup");
}

#[tokio::test]
async fn an_entry_without_a_web_address_is_not_stored() {
    let harness = TestDatabase::create().await.expect("a test database");
    let pool = harness.pool();
    let owner = user(pool).await;
    let id = subscribe(pool, owner, FEED, 0).await;
    let with = |url: &str| platform_feeds::DocumentEntry {
        url: url.to_owned(),
        ..entry(url, None)
    };
    let reader = Fake::new([ReadOutcome::Read(document([
        with("javascript:alert(1)"),
        with("https://user:secret@example.test/"),
        with(&format!("https://example.test/{}", "a".repeat(2048))),
        with("https://example.test/fine"),
    ]))]);
    read_due(pool, &reader, now()).await.unwrap();
    let listed = states(pool, owner, id).await;
    assert_eq!(
        listed,
        [("https://example.test/fine".to_owned(), EntryState::Known)]
    );

    harness.cleanup().await.expect("cleanup");
}

#[tokio::test]
async fn the_validators_come_back_and_an_unchanged_feed_stays_active() {
    let harness = TestDatabase::create().await.expect("a test database");
    let pool = harness.pool();
    let owner = user(pool).await;
    let id = subscribe(pool, owner, FEED, 0).await;
    let reader = Fake::new([
        ReadOutcome::Read(platform_feeds::FeedDocument {
            wait: Some(minutes(1)),
            ..document([])
        }),
        ReadOutcome::Unchanged {
            wait: Some(hours(1000)),
        },
    ]);
    read_due(pool, &reader, now()).await.unwrap();
    // A feed may ask for more reads or fewer, within 30 minutes to 24 hours.
    let wait = feed(pool, owner, id)
        .await
        .next_read_at
        .unwrap()
        .duration_since(now());
    assert!(wait >= minutes(30) && wait <= minutes(33), "{wait}");
    let later = now() + hours(1);
    read_due(pool, &reader, later).await.unwrap();
    let stored = feed(pool, owner, id).await;
    let wait = stored.next_read_at.unwrap().duration_since(later);
    assert!(wait >= hours(24) && wait <= hours(27), "{wait}");
    assert_eq!(stored.state, FeedState::Active);
    assert_eq!(stored.last_read_at, Some(later));

    let asked = reader.asked();
    assert_eq!(asked[0], (FEED.to_owned(), None, None));
    assert_eq!(
        asked[1],
        (
            "https://example.test/atom.xml".to_owned(),
            Some("\"v1\"".to_owned()),
            Some("Sat, 26 Dec 2026 10:00:00 GMT".to_owned())
        )
    );

    harness.cleanup().await.expect("cleanup");
}

#[tokio::test]
async fn a_feed_that_fails_is_asked_less_often_and_at_last_not_at_all() {
    let harness = TestDatabase::create().await.expect("a test database");
    let pool = harness.pool();
    let owner = user(pool).await;
    let id = subscribe(pool, owner, FEED, 0).await;
    let failed = || ReadOutcome::Failed {
        error: ReadError::NotFound,
        retry_after: None,
    };
    let reader = Fake::new(
        std::iter::once(ReadOutcome::Read(document([]))).chain((0..60).map(|_| failed())),
    );
    read_due(pool, &reader, now()).await.unwrap();

    let mut at = now();
    let mut waits = Vec::new();
    let paused = loop {
        let Some(next) = feed(pool, owner, id).await.next_read_at else {
            break at;
        };
        waits.push(next.duration_since(at));
        at = next;
        read_due(pool, &reader, at).await.unwrap();
    };
    // One hour after the good read, then 1, 2, 4, 8, 16 and 24 hours, each with at most a tenth more.
    for (wait, expected) in waits.iter().zip([1, 1, 2, 4, 8, 16, 24, 24]) {
        assert!(
            *wait >= hours(expected) && *wait <= minutes(expected * 66),
            "{waits:?}"
        );
    }
    let failing = paused.duration_since(now());
    assert!(
        failing >= hours(21 * 24) && failing <= hours(24 * 24),
        "{failing}"
    );
    let stored = feed(pool, owner, id).await;
    assert_eq!(stored.state, FeedState::Paused(PausedReason::Failing));
    assert_eq!(stored.last_error.as_deref(), Some("not_found"));

    // After three failures Platform looks for the feed at the address of the user again.
    let asked = reader.asked();
    assert_eq!(asked[3].0, "https://example.test/atom.xml");
    assert_eq!(asked[4], (FEED.to_owned(), None, None));

    harness.cleanup().await.expect("cleanup");
}

#[tokio::test]
async fn a_feed_that_is_gone_is_paused_and_one_that_asks_for_time_gets_it() {
    let harness = TestDatabase::create().await.expect("a test database");
    let pool = harness.pool();
    let owner = user(pool).await;
    let id = subscribe(pool, owner, FEED, 0).await;
    let reader = Fake::new([
        ReadOutcome::Failed {
            error: ReadError::RateLimited,
            retry_after: Some(hours(30)),
        },
        ReadOutcome::Read(document([])),
        ReadOutcome::Failed {
            error: ReadError::Gone,
            retry_after: None,
        },
    ]);
    read_due(pool, &reader, now()).await.unwrap();
    let stored = feed(pool, owner, id).await;
    assert_eq!(stored.state, FeedState::Failing);
    assert_eq!(stored.last_error.as_deref(), Some("rate_limited"));
    assert!(stored.next_read_at.unwrap() >= now() + hours(30));

    let later = now() + hours(40);
    read_due(pool, &reader, later).await.unwrap();
    let stored = feed(pool, owner, id).await;
    assert_eq!((stored.state, stored.last_error), (FeedState::Active, None));

    read_due(pool, &reader, later + hours(2)).await.unwrap();
    let stored = feed(pool, owner, id).await;
    assert_eq!(stored.state, FeedState::Paused(PausedReason::Gone));

    harness.cleanup().await.expect("cleanup");
}

#[tokio::test]
async fn a_reader_that_is_away_says_nothing_about_the_feed() {
    let harness = TestDatabase::create().await.expect("a test database");
    let pool = harness.pool();
    let owner = user(pool).await;
    let id = subscribe(pool, owner, FEED, 0).await;
    let reader = Fake::new([ReadOutcome::ReaderUnavailable]);
    let step = read_due(pool, &reader, now()).await.unwrap();
    assert_eq!(step, ReadStep::ReaderUnavailable);
    let stored = feed(pool, owner, id).await;
    assert_eq!(
        (stored.state, stored.last_error),
        (FeedState::Pending, None)
    );
    assert_eq!(stored.next_read_at, Some(now() + minutes(5)));

    harness.cleanup().await.expect("cleanup");
}

#[tokio::test]
async fn the_same_feed_at_two_addresses_is_read_once() {
    let harness = TestDatabase::create().await.expect("a test database");
    let pool = harness.pool();
    let owner = user(pool).await;
    let first = subscribe(pool, owner, FEED, 0).await;
    let second = subscribe(pool, owner, "https://example.test/", 0).await;
    let reader = Fake::new([
        ReadOutcome::Read(document([entry("a", None)])),
        ReadOutcome::Read(document([entry("a", None)])),
    ]);
    read_due(pool, &reader, now()).await.unwrap();
    read_due(pool, &reader, now()).await.unwrap();

    let found = [
        feed(pool, owner, first).await,
        feed(pool, owner, second).await,
    ];
    let paused: Vec<_> = found
        .iter()
        .filter(|feed| feed.state == FeedState::Paused(PausedReason::Duplicate))
        .collect();
    assert_eq!(paused.len(), 1);
    assert_eq!(states(pool, owner, paused[0].feed_id).await, []);

    // Another user reads the same feed for themselves.
    let other = user(pool).await;
    let theirs = subscribe(pool, other, FEED, 0).await;
    let reader = Fake::new([ReadOutcome::Read(document([]))]);
    read_due(pool, &reader, now()).await.unwrap();
    assert_eq!(feed(pool, other, theirs).await.state, FeedState::Active);

    harness.cleanup().await.expect("cleanup");
}

#[tokio::test]
async fn only_the_feeds_of_an_active_user_are_read() {
    let harness = TestDatabase::create().await.expect("a test database");
    let pool = harness.pool();
    let owner = user(pool).await;
    let id = subscribe(pool, owner, FEED, 0).await;
    let reader = Fake::new([]);
    for status in ["suspended", "deleted"] {
        support::set_status(pool, owner, status).await;
        assert_eq!(
            read_due(pool, &reader, now()).await.unwrap(),
            ReadStep::Idle
        );
        platform_feeds::sweep(pool, now()).await.unwrap();
        let left = platform_feeds::find(pool, owner, id).await.unwrap();
        assert_eq!(left.is_some(), status == "suspended");
    }

    harness.cleanup().await.expect("cleanup");
}

#[tokio::test]
async fn entries_that_left_the_feed_long_ago_are_forgotten() {
    let harness = TestDatabase::create().await.expect("a test database");
    let pool = harness.pool();
    let owner = user(pool).await;
    let id = subscribe(pool, owner, FEED, 0).await;
    let much_later = now() + SignedDuration::from_hours(24 * 91);
    let reader = Fake::new([
        ReadOutcome::Read(document([entry("gone", None), entry("stays", None)])),
        ReadOutcome::Read(document([entry("stays", None)])),
    ]);
    read_due(pool, &reader, now()).await.unwrap();
    read_due(pool, &reader, much_later).await.unwrap();
    let listed = states(pool, owner, id).await;
    assert_eq!(
        listed,
        [("https://example.test/stays".to_owned(), EntryState::Known)]
    );

    harness.cleanup().await.expect("cleanup");
}
