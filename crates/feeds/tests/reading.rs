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
    Candidate, EntryState, FeedState, PausedReason, ReadError, ReadOutcome, ReadStep, read_due,
};
use platform_persistence::test_support::TestDatabase;
use support::{
    FEED, Fake, document, entry, feed, hours, minutes, now, states, subscribe, user, validators,
};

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

    read_due(pool, &reader, later + hours(2)).await.unwrap();
    let listed = states(pool, owner, id).await;
    assert_eq!(listed.len(), 5);
    assert_eq!(
        listed[0],
        ("https://example.test/e".to_owned(), EntryState::Waiting)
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
            validators: validators("v2"),
            wait: Some(hours(1000)),
        },
        // The host was off for a week. That is one read, not one for each hour.
        ReadOutcome::Read(document([])),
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

    let after_a_week = later + hours(7 * 24);
    read_due(pool, &reader, after_a_week).await.unwrap();
    let step = read_due(pool, &reader, after_a_week).await.unwrap();
    assert_eq!(step, ReadStep::Idle);

    let asked = reader.asked();
    assert_eq!(asked[2].1.as_deref(), Some("\"v2\""));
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
    assert_eq!(asked[5].0, "https://example.test/atom.xml");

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
        let left = platform_feeds::find(pool, owner, id, now()).await.unwrap();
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

fn candidate(url: &str) -> Candidate {
    Candidate {
        url: url.to_owned(),
        title: Some("Posts\n".to_owned()),
        format: Some("atom".to_owned()),
    }
}

#[tokio::test]
async fn the_only_feed_of_a_site_is_taken_and_read_at_once() {
    let harness = TestDatabase::create().await.expect("a test database");
    let pool = harness.pool();
    let owner = user(pool).await;
    let id = subscribe(pool, owner, "https://example.test/", 0).await;
    let reader = Fake::new([
        ReadOutcome::Found(vec![
            candidate("https://example.test/posts"),
            candidate("javascript:alert(1)"),
        ]),
        ReadOutcome::Read(platform_feeds::FeedDocument {
            moved_to: None,
            ..document([entry("a", None)])
        }),
    ]);
    read_due(pool, &reader, now()).await.unwrap();
    read_due(pool, &reader, now()).await.unwrap();
    let stored = feed(pool, owner, id).await;
    assert_eq!(stored.state, FeedState::Active);
    // A redirect that is not for good changes nothing.
    assert_eq!(
        stored.feed_url.as_deref(),
        Some("https://example.test/posts")
    );
    assert_eq!(reader.asked()[1].0, "https://example.test/posts");

    // The same site again leads to the same feed.
    let second = subscribe(pool, owner, "https://example.test/about", 0).await;
    let reader = Fake::new([ReadOutcome::Found(vec![candidate(
        "https://example.test/posts",
    )])]);
    read_due(pool, &reader, now()).await.unwrap();
    let stored = feed(pool, owner, second).await;
    assert_eq!(stored.state, FeedState::Paused(PausedReason::Duplicate));

    harness.cleanup().await.expect("cleanup");
}

#[tokio::test]
async fn a_site_with_several_feeds_waits_for_the_user() {
    let harness = TestDatabase::create().await.expect("a test database");
    let pool = harness.pool();
    let owner = user(pool).await;
    let id = subscribe(pool, owner, "https://example.test/", 0).await;
    let reader = Fake::new([ReadOutcome::Found(vec![
        candidate("https://example.test/posts"),
        candidate("https://example.test/comments"),
        candidate("https://example.test/posts"),
    ])]);
    read_due(pool, &reader, now()).await.unwrap();
    let stored = feed(pool, owner, id).await;
    assert_eq!(stored.state, FeedState::Choosing);
    let offered: Vec<_> = stored
        .candidates
        .iter()
        .map(|one| (one.url.as_str(), one.title.as_deref()))
        .collect();
    assert_eq!(
        offered,
        [
            ("https://example.test/posts", Some("Posts")),
            ("https://example.test/comments", Some("Posts")),
        ]
    );
    let step = read_due(pool, &reader, now() + hours(100)).await.unwrap();
    assert_eq!(step, ReadStep::Idle);

    harness.cleanup().await.expect("cleanup");
}

#[tokio::test]
async fn an_address_without_a_feed_ends_at_once_but_a_feed_that_worked_does_not() {
    let harness = TestDatabase::create().await.expect("a test database");
    let pool = harness.pool();
    let owner = user(pool).await;
    let failed = |error| ReadOutcome::Failed {
        error,
        retry_after: None,
    };
    let id = subscribe(pool, owner, "https://page.test/", 0).await;
    let reader = Fake::new([failed(ReadError::NoFeed)]);
    read_due(pool, &reader, now()).await.unwrap();
    let stored = feed(pool, owner, id).await;
    assert_eq!(stored.state, FeedState::Paused(PausedReason::NoFeed));
    assert_eq!(stored.last_error.as_deref(), Some("no_feed"));

    // The page of a maintenance is no feed either, and it goes away.
    let id = subscribe(pool, owner, FEED, 0).await;
    let reader = Fake::new([
        ReadOutcome::Read(document([])),
        failed(ReadError::NoFeed),
        ReadOutcome::Found(vec![candidate("https://example.test/other")]),
    ]);
    read_due(pool, &reader, now()).await.unwrap();
    for wait in [2, 10] {
        read_due(pool, &reader, now() + hours(wait)).await.unwrap();
        let stored = feed(pool, owner, id).await;
        assert_eq!(stored.state, FeedState::Failing);
        assert_eq!(stored.last_error.as_deref(), Some("no_feed"));
        assert_eq!(
            stored.feed_url.as_deref(),
            Some("https://example.test/atom.xml")
        );
    }

    harness.cleanup().await.expect("cleanup");
}

#[tokio::test]
async fn a_feed_that_left_its_address_is_found_again() {
    let harness = TestDatabase::create().await.expect("a test database");
    let pool = harness.pool();
    let owner = user(pool).await;
    let id = subscribe(pool, owner, "https://example.test/", 0).await;
    let old = "https://example.test/old";
    let failed = || ReadOutcome::Failed {
        error: ReadError::NotFound,
        retry_after: None,
    };
    let reader = Fake::new([
        ReadOutcome::Found(vec![candidate(old)]),
        failed(),
        failed(),
        failed(),
        // The site still names it, so it only fails once more.
        ReadOutcome::Found(vec![candidate(old)]),
        failed(),
        failed(),
        failed(),
        ReadOutcome::Found(vec![candidate("https://example.test/new")]),
        ReadOutcome::Read(platform_feeds::FeedDocument {
            moved_to: None,
            ..document([])
        }),
    ]);
    let mut at = now();
    for step in 0..10 {
        read_due(pool, &reader, at).await.unwrap();
        if step == 4 {
            let stored = feed(pool, owner, id).await;
            assert_eq!(stored.last_error.as_deref(), Some("not_found"));
        }
        at += hours(30);
    }
    let asked: Vec<String> = reader.asked().into_iter().map(|(url, ..)| url).collect();
    let site = "https://example.test/";
    let new = "https://example.test/new";
    assert_eq!(asked, [site, old, old, old, site, old, old, old, site, new]);
    let stored = feed(pool, owner, id).await;
    assert_eq!(stored.state, FeedState::Active);
    assert_eq!(stored.feed_url.as_deref(), Some(new));

    harness.cleanup().await.expect("cleanup");
}

#[tokio::test]
async fn an_entry_that_a_cut_answer_leaves_out_did_not_leave_the_feed() {
    let harness = TestDatabase::create().await.expect("a test database");
    let pool = harness.pool();
    let owner = user(pool).await;
    let id = subscribe(pool, owner, FEED, 0).await;
    let day = 24;
    let reader = Fake::new([
        ReadOutcome::Read(document([entry("b", None), entry("a", None)])),
        ReadOutcome::Read(platform_feeds::FeedDocument {
            truncated: true,
            ..document([entry("b", None)])
        }),
        ReadOutcome::Read(document([entry("b", None)])),
    ]);
    read_due(pool, &reader, now()).await.unwrap();
    for days in [60, 120] {
        read_due(pool, &reader, now() + hours(days * day))
            .await
            .unwrap();
        assert_eq!(states(pool, owner, id).await.len(), 2, "after {days} days");
    }

    harness.cleanup().await.expect("cleanup");
}

/// Some sites date an entry with a day only, so its time is the midnight before.
#[tokio::test]
async fn an_entry_dated_with_the_day_of_the_subscription_is_new() {
    let harness = TestDatabase::create().await.expect("a test database");
    let pool = harness.pool();
    let owner = user(pool).await;
    let id = subscribe(pool, owner, FEED, 0).await;
    let reader = Fake::new([
        ReadOutcome::Read(document([])),
        ReadOutcome::Read(document([
            entry("today", Some(now() - hours(12))),
            entry("before", Some(now() - hours(48))),
        ])),
    ]);
    read_due(pool, &reader, now()).await.unwrap();
    read_due(pool, &reader, now() + hours(3)).await.unwrap();
    assert_eq!(
        states(pool, owner, id).await,
        [
            ("today", EntryState::Waiting),
            ("before", EntryState::Known),
        ]
        .map(|(name, state)| (format!("https://example.test/{name}"), state))
    );

    harness.cleanup().await.expect("cleanup");
}
