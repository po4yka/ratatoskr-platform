//! Edge as a process, with a stub in the place of the feed reader of `ratatoskr-extractor`: it offers the
//! feeds, reads a new subscription by itself, captures the entry that the user asked for and carries out a
//! deletion from the library.

#![cfg(unix)]
#![allow(
    clippy::expect_used,
    clippy::panic,
    clippy::unwrap_used,
    reason = "assertions in a test binary"
)]

use std::io::{Read as _, Write as _};
use std::net::{TcpListener, TcpStream};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use platform_feeds::{Added, FeedState, NewFeed};
use platform_persistence::test_support::TestDatabase;

mod boot_support;

use boot_support::{
    BOOT_CREDENTIAL, built_binary, bus_url, public_get, seed_browser_session, terminate,
    wait_until_ready,
};

const SECRET: &str = "feed-reader-secret-0123456789-0123456789";
const FEED: &str = r#"{"result":"feed","feed":{"url":"https://example.test/feed","format":"atom","title":"Example","moved_permanently":false},"validators":{},"entries":[{"id":"b","url":"https://example.test/b"},{"id":"a","url":"https://example.test/a"}],"truncated":false,"skipped":0}"#;

#[test]
fn an_edge_with_a_feed_reader_reads_feeds_and_captures_entries() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("a fixture runtime");
    let database = runtime
        .block_on(TestDatabase::create())
        .expect("a prepared database");
    seed_browser_session(&runtime, &database);
    // The only port that the configuration takes (rule V30).
    let reader = TcpListener::bind("127.0.0.1:8102").expect("the port of the feed reader");
    reader.set_nonblocking(true).expect("a listener to poll");
    let stop = AtomicBool::new(false);

    let (offered, feed, captured, told, deleted) = std::thread::scope(|scope| {
        scope.spawn(|| {
            while !stop.load(Ordering::Relaxed) {
                match reader.accept() {
                    Ok((stream, _)) => answer(stream),
                    Err(_) => std::thread::sleep(Duration::from_millis(20)),
                }
            }
        });
        let mut child = Command::new(built_binary("ratatoskr-edge"))
            .env("RATATOSKR__PUBLIC__BIND", "127.0.0.1:8106")
            .env("RATATOSKR__ADMIN__BIND", "127.0.0.1:9481")
            .env("RATATOSKR__DATABASE__URL", database.url())
            .env("RATATOSKR__BUS__URL", bus_url())
            .env("RATATOSKR__FEEDS__READER__LISTENER", "127.0.0.1:8102")
            .env("RATATOSKR__FEEDS__READER__SERVICE_SECRET", SECRET)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("edge spawns");
        let observed = wait_until_ready(9481).then(|| {
            let offered = (0..50).any(|_| {
                std::thread::sleep(Duration::from_millis(100));
                public_get(8106, "/v1/capabilities", BOOT_CREDENTIAL)
                    .is_some_and(|(_, body)| body.contains("\"feeds.manage\""))
            });
            let (feed, captured) = runtime.block_on(follow(&database));
            let told = runtime.block_on(told(&database));
            let deleted = runtime.block_on(deleted(&database));
            (offered, Some(feed), captured, told, deleted)
        });
        terminate(&child);
        child.wait().expect("waiting for edge");
        stop.store(true, Ordering::Relaxed);
        observed.unwrap_or_default()
    });
    runtime
        .block_on(database.cleanup())
        .expect("the fixture database must drop");
    assert!(offered, "feeds.manage is offered");
    assert_eq!(feed, Some(FeedState::Active));
    assert_eq!(captured, 1, "only the newest entry was asked for");
    assert!(told, "the user hears of the entry on the next day");
    assert!(deleted, "the deletion is carried out");
}

/// Subscribe, and wait until Edge read the feed and captured the entry.
async fn follow(database: &TestDatabase) -> (FeedState, i64) {
    let pool = database.pool();
    let owner = sqlx::query_scalar("select user_id from identity.users")
        .fetch_one(pool)
        .await
        .expect("the user of the session");
    let new = NewFeed {
        address: "https://example.test/feed".to_owned(),
        capture_newest: 1,
    };
    let now = jiff::Timestamp::now(); // wall-clock: the loop under test runs in a process with the real time
    let Added::New(mut feed) = platform_feeds::add(pool, owner, &new, now)
        .await
        .expect("a subscription")
    else {
        panic!("the user has no feed yet");
    };
    let mut captured = 0;
    for _ in 0..150 {
        tokio::time::sleep(Duration::from_millis(100)).await;
        feed = platform_feeds::find(pool, owner, feed.feed_id, now)
            .await
            .expect("the subscription")
            .expect("nobody removed it");
        captured = sqlx::query_scalar("select count(*) from operations.operations where from_feed")
            .fetch_one(pool)
            .await
            .expect("the captures");
        if captured > 0 {
            break;
        }
    }
    (feed.state, captured)
}

/// Let the entry be two days old, and wait for the message of the day.
async fn told(database: &TestDatabase) -> bool {
    let pool = database.pool();
    for change in [
        "update platform_ingest.feed_entries set first_seen_at = first_seen_at - interval '2 days'",
        "delete from platform_ingest.feed_news",
    ] {
        sqlx::query(change).execute(pool).await.expect("a change");
    }
    for _ in 0..100 {
        tokio::time::sleep(Duration::from_millis(100)).await;
        let told: bool = sqlx::query_scalar(
            "select exists (select 1 from operations.outbox
                             where subject = 'evt.platform.notification.raised.v1')",
        )
        .fetch_one(pool)
        .await
        .expect("the outbox");
        if told {
            return true;
        }
    }
    false
}

/// Store the deletion of an article that Knowledge deleted already, and wait for the extractor.
async fn deleted(database: &TestDatabase) -> bool {
    let pool = database.pool();
    sqlx::query(
        "insert into operations.library_deletions
             (operation_id, owner_user_id, family, source_id, requested_at, step, next_attempt_at)
         select gen_random_uuid(), user_id, 'article', gen_random_uuid(), now(), 'files', now()
           from identity.users",
    )
    .execute(pool)
    .await
    .expect("a deletion");
    for _ in 0..100 {
        tokio::time::sleep(Duration::from_millis(100)).await;
        let step: String = sqlx::query_scalar("select step from operations.library_deletions")
            .fetch_one(pool)
            .await
            .expect("the deletion");
        if step == "done" {
            return true;
        }
    }
    false
}

/// Answer one request as the internal routes of the extractor do.
fn answer(mut stream: TcpStream) {
    stream.set_nonblocking(false).expect("a blocking stream");
    stream
        .set_read_timeout(Some(Duration::from_secs(2)))
        .expect("a bounded read");
    let mut request = Vec::new();
    let mut chunk = [0_u8; 1024];
    let (head, body) = loop {
        match stream.read(&mut chunk) {
            Ok(read) if read > 0 => request.extend(chunk.iter().take(read)),
            _ => return,
        }
        let text = String::from_utf8_lossy(&request).into_owned();
        let Some((head, body)) = text.split_once("\r\n\r\n") else {
            continue;
        };
        let head = head.to_ascii_lowercase();
        assert!(head.contains(&format!("authorization: bearer {SECRET}")));
        let length = head
            .lines()
            .find_map(|line| line.strip_prefix("content-length: "))
            .and_then(|length| length.parse().ok())
            .unwrap_or(0);
        if body.len() >= length {
            break (head, body.to_owned());
        }
    };
    let (status, answer) = if body.is_empty() {
        ("400 Bad Request", r#"{"error":"invalid_request"}"#)
    } else if head.starts_with("post /internal/library/removals ") {
        ("200 OK", r#"{"state":"removed"}"#)
    } else if head.starts_with("post /internal/library/removed-addresses/check ") {
        ("200 OK", r#"{"removed":false}"#)
    } else {
        assert!(head.starts_with("post /internal/feeds/read "), "{head}");
        ("200 OK", FEED)
    };
    let answer = format!(
        "HTTP/1.1 {status}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{answer}",
        answer.len()
    );
    // A client that went away is no failure of this stub.
    let _ = stream.write_all(answer.as_bytes());
}
