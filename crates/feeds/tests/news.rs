//! The one message of a day about the feeds of a user.

#![allow(
    clippy::expect_used,
    clippy::panic,
    clippy::unwrap_used,
    clippy::indexing_slicing,
    reason = "assertions in a test binary"
)]

mod support;

use jiff::Timestamp;
use platform_feeds::{
    FeedDocument, FeedReader, ReadError, ReadOutcome, ReadRequest, read_due, tell_news,
};
use platform_persistence::test_support::TestDatabase;
use ratatoskr_event_envelope::EventEnvelope;
use ratatoskr_notification_contracts::{NotificationClass, NotificationRaised};
use serde_json::Value;
use sqlx::PgPool;
use uuid::Uuid;

use support::{Fake, document, entry, hours, now, set_status, subscribe, user};

/// The hour of the message in these tests. `now()` is noon.
const HOUR: i8 = 6;

fn morning(days: i64) -> Timestamp {
    now() + hours(24 * days - 6)
}

async fn tell(pool: &PgPool, at: Timestamp) -> usize {
    tell_news(pool, HOUR, Some("https://ratatoskr.example"), at)
        .await
        .expect("the news")
}

/// The recipient, the title and the text of each notification, the oldest first.
async fn raised(pool: &PgPool) -> Vec<(String, String, String)> {
    let rows: Vec<Value> = sqlx::query_scalar(
        "select payload from operations.outbox
          where subject = 'evt.platform.notification.raised.v1' order by message_id",
    )
    .fetch_all(pool)
    .await
    .expect("the outbox");
    rows.into_iter()
        .map(|payload| {
            let envelope = EventEnvelope::from_json(payload.to_string().as_bytes())
                .expect("a contract envelope");
            let raised: NotificationRaised = envelope.payload_as().expect("the typed payload");
            assert_eq!(raised.class, NotificationClass::WatchTriggered);
            assert_eq!(raised.operation_ref, None);
            assert_eq!(raised.analysis_ref, None);
            (
                raised.recipient.to_string(),
                raised.title.as_str().to_owned(),
                raised.message.expect("a text").as_str().to_owned(),
            )
        })
        .collect()
}

fn titled(title: &str, names: &[&str]) -> ReadOutcome {
    ReadOutcome::Read(FeedDocument {
        moved_to: None,
        title: Some(title.to_owned()),
        ..document(names.iter().map(|name| entry(name, None)))
    })
}

async fn read(pool: &PgPool, reader: &impl FeedReader, at: Timestamp, times: usize) {
    for _ in 0..times {
        read_due(pool, reader, at).await.expect("a read");
    }
}

/// The entries of the feeds One and Two. Both are due at the same time, so their order is open and the
/// address decides.
struct Two<'a>(&'a [&'a str], &'a [&'a str]);

impl FeedReader for Two<'_> {
    fn is_removed(&self, _: Uuid, _: &str) -> impl Future<Output = Option<bool>> + Send {
        std::future::ready(Some(false))
    }

    fn read(&self, request: ReadRequest<'_>) -> impl Future<Output = ReadOutcome> + Send {
        std::future::ready(if request.address == "https://one.test/feed" {
            titled("One", self.0)
        } else {
            titled("Two", self.1)
        })
    }
}

/// Two feeds. The entries that were there before are no news.
async fn two_feeds(pool: &PgPool, owner: Uuid) {
    subscribe(pool, owner, "https://one.test/feed", 0).await;
    subscribe(pool, owner, "https://two.test/feed", 0).await;
    read(pool, &Two(&["a"], &["b"]), now(), 2).await;
}

#[tokio::test]
async fn a_day_with_news_brings_one_message() {
    let harness = TestDatabase::create().await.expect("a test database");
    let pool = harness.pool();
    let owner = user(pool).await;
    two_feeds(pool, owner).await;
    let reader = Two(&["c", "a"], &["f", "e", "d", "b"]);
    read(pool, &reader, now() + hours(3), 2).await;

    assert_eq!(tell(pool, morning(1) - hours(1)).await, 0, "too early");
    assert_eq!(tell(pool, morning(1)).await, 1);
    // A restart, and a second process that comes at the same time.
    assert_eq!(tell(pool, morning(1)).await, 0);
    let (first, second) = tokio::join!(tell(pool, morning(2)), tell(pool, morning(2)));
    assert_eq!(first + second, 0, "a day without news");

    let raised = raised(pool).await;
    let [(recipient, title, text)] = raised.as_slice() else {
        panic!("one message, got {raised:?}");
    };
    assert_eq!(*recipient, format!("user:{owner}"));
    assert_eq!(title, "New entries in your feeds");
    assert_eq!(
        text,
        "4 new entries came from 2 feeds: Two (3), One (1). Read them in Ratatoskr: \
         https://ratatoskr.example/feeds"
    );

    harness.cleanup().await.expect("cleanup");
}

#[tokio::test]
async fn two_processes_at_one_time_send_one_message() {
    let harness = TestDatabase::create().await.expect("a test database");
    let pool = harness.pool();
    let owner = user(pool).await;
    two_feeds(pool, owner).await;
    let reader = Two(&["c", "a"], &["b"]);
    read(pool, &reader, now() + hours(3), 2).await;
    let (first, second) = tokio::join!(tell(pool, morning(1)), tell(pool, morning(1)));
    assert_eq!(first + second, 1);

    // The host was off for some days: one message for all of them, when it is on again.
    let reader = Two(&["d", "c", "a"], &["b"]);
    read(pool, &reader, morning(1) + hours(6), 2).await;
    assert_eq!(tell(pool, morning(5) + hours(9)).await, 1);
    assert_eq!(tell(pool, morning(5) + hours(10)).await, 0);
    let raised = raised(pool).await;
    assert!(
        raised[1]
            .2
            .starts_with("1 new entry came from 1 feed: One (1)."),
        "{raised:?}"
    );

    harness.cleanup().await.expect("cleanup");
}

#[tokio::test]
async fn a_feed_that_stopped_is_told_once_until_it_works_again() {
    let harness = TestDatabase::create().await.expect("a test database");
    let pool = harness.pool();
    let owner = user(pool).await;
    let id = subscribe(pool, owner, "https://one.test/feed", 0).await;
    let gone = || ReadOutcome::Failed {
        error: ReadError::Gone,
        retry_after: None,
    };
    let reader = Fake::new([
        titled("One\u{202e}", &[]),
        gone(),
        gone(),
        titled("One", &[]),
        gone(),
    ]);
    let resume = platform_feeds::Change {
        paused: Some(false),
        ..platform_feeds::Change::default()
    };
    read(pool, &reader, now(), 1).await;
    read(pool, &reader, now() + hours(3), 1).await;
    assert_eq!(tell(pool, morning(1)).await, 1);
    assert_eq!(tell(pool, morning(2)).await, 0, "the user knows");
    assert_eq!(
        raised(pool).await[0].1,
        "A feed needs your attention",
        "no entry came"
    );
    assert_eq!(
        raised(pool).await[0].2,
        "Ratatoskr no longer reads 1 feed: One (gone for good). See your feeds in Ratatoskr: \
         https://ratatoskr.example/feeds"
    );

    // Another try that fails in the same way is no news.
    platform_feeds::change(pool, owner, id, &resume, morning(2))
        .await
        .expect("a change");
    read(pool, &reader, morning(2), 1).await;
    assert_eq!(tell(pool, morning(3)).await, 0);
    // It worked in between.
    platform_feeds::change(pool, owner, id, &resume, morning(3))
        .await
        .expect("a change");
    read(pool, &reader, morning(3), 1).await;
    read(pool, &reader, morning(3) + hours(3), 1).await;
    assert_eq!(tell(pool, morning(4)).await, 1);

    harness.cleanup().await.expect("cleanup");
}

#[tokio::test]
async fn a_long_list_is_cut_and_a_private_address_stays_private() {
    let harness = TestDatabase::create().await.expect("a test database");
    let pool = harness.pool();
    let owner = user(pool).await;
    let silent = user(pool).await;
    set_status(pool, silent, "suspended").await;
    let mut answers = Vec::new();
    for number in 0..12 {
        let address = format!("https://host{number}.test/feed?token=private");
        subscribe(pool, owner, &address, 1).await;
        answers.push(ReadOutcome::Read(FeedDocument {
            moved_to: None,
            title: (number > 0).then(|| format!("{number} {}", "long ".repeat(60))),
            ..document([entry(&format!("e{number}"), None)])
        }));
    }
    read(pool, &Fake::new(answers), now(), 12).await;
    assert_eq!(
        tell_news(pool, HOUR, None, morning(1)).await.expect("news"),
        1
    );
    let raised = raised(pool).await;
    let text = &raised[0].2;
    assert!(
        text.starts_with("12 new entries came from 12 feeds: "),
        "{text}"
    );
    assert!(text.contains(" and 4 more."), "{text}");
    assert!(
        text.ends_with("Read them in Ratatoskr under Feeds."),
        "{text}"
    );
    assert!(!text.contains("private"), "{text}");

    harness.cleanup().await.expect("cleanup");
}

/// Feeds whose title is as long as a title can be. Those named `stop` are gone at the second read.
struct Hostile {
    title: String,
    again: bool,
}

impl FeedReader for Hostile {
    fn is_removed(&self, _: Uuid, _: &str) -> impl Future<Output = Option<bool>> + Send {
        std::future::ready(Some(false))
    }

    fn read(&self, request: ReadRequest<'_>) -> impl Future<Output = ReadOutcome> + Send {
        std::future::ready(if self.again && request.address.contains("stop") {
            ReadOutcome::Failed {
                error: ReadError::Gone,
                retry_after: None,
            }
        } else {
            titled(&self.title, &["a"])
        })
    }
}

/// The bot refuses a text above 1024 bytes or with a control character, and then the news is lost.
#[tokio::test]
async fn the_longest_message_with_hostile_titles_is_one_line_with_the_whole_link() {
    for letter in ["я", "😀"] {
        let harness = TestDatabase::create().await.expect("a test database");
        let pool = harness.pool();
        let owner = user(pool).await;
        for number in 0..8 {
            subscribe(pool, owner, &format!("https://new{number}.test/feed"), 1).await;
        }
        for number in 0..4 {
            subscribe(pool, owner, &format!("https://stop{number}.test/feed"), 0).await;
        }
        let start = format!("{letter}\n{letter}\t{letter}\u{202e}{letter}\u{85}{letter}\u{2028}");
        let title = format!("{start}{}", letter.repeat(300 - start.chars().count()));
        for (again, at) in [(false, now()), (true, now() + hours(3))] {
            let title = title.clone();
            read(pool, &Hostile { title, again }, at, 12).await;
        }
        assert_eq!(tell(pool, morning(1)).await, 1);
        let raised = raised(pool).await;
        let text = &raised[0].2;
        assert!(text.contains(" from 8 feeds: "), "{text}");
        assert!(text.contains(" no longer reads 4 feeds: "), "{text}");
        assert_eq!(text.matches("(gone for good)").count(), 4, "{text}");
        assert!(
            text.contains(&format!("{letter} {letter} {letter}{letter} {letter} ")),
            "{text}"
        );
        assert!(
            text.ends_with("Read them in Ratatoskr: https://ratatoskr.example/feeds"),
            "{text}"
        );
        assert!(
            !text.contains(|c: char| c.is_control() || matches!(c, '\u{2028}'..='\u{202e}')),
            "{text:?}"
        );
        assert!(ratatoskr_identifiers::SafeMessage::parse(text).is_ok());
        harness.cleanup().await.expect("cleanup");
    }
}
