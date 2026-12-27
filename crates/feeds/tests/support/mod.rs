//! A fake reader and the rows that the tests of the feeds start from.

#![allow(
    dead_code,
    clippy::expect_used,
    clippy::unwrap_used,
    reason = "assertions in a test binary, and each binary uses a part of these helpers"
)]

use std::collections::{HashMap, VecDeque};
use std::sync::Mutex;

use jiff::{SignedDuration, Timestamp};
use platform_feeds::{
    Added, DocumentEntry, EntryState, Feed, FeedDocument, FeedReader, NewFeed, ReadOutcome,
    ReadRequest, Validators,
};
use sqlx::PgPool;
use uuid::Uuid;

pub(crate) const FEED: &str = "https://example.test/feed";

type Asked = (String, Option<String>, Option<String>);

/// Gives the prepared answers in their order and remembers what it was asked.
pub(crate) struct Fake {
    answers: Mutex<VecDeque<ReadOutcome>>,
    asked: Mutex<Vec<Asked>>,
    /// What it says about each page that a user can have deleted, `Some(false)` for every other one.
    removed: Mutex<HashMap<(Uuid, String), Option<bool>>>,
}

impl Fake {
    pub(crate) fn new(answers: impl IntoIterator<Item = ReadOutcome>) -> Self {
        Self {
            answers: Mutex::new(answers.into_iter().collect()),
            asked: Mutex::default(),
            removed: Mutex::default(),
        }
    }

    pub(crate) fn say_removed(&self, owner: Uuid, url: &str, removed: Option<bool>) {
        let mut answers = self.removed.lock().unwrap();
        answers.insert((owner, url.to_owned()), removed);
    }

    pub(crate) fn asked(&self) -> Vec<Asked> {
        self.asked.lock().unwrap().clone()
    }
}

impl FeedReader for Fake {
    fn read(&self, request: ReadRequest<'_>) -> impl Future<Output = ReadOutcome> + Send {
        self.asked.lock().unwrap().push((
            request.address.to_owned(),
            request.validators.etag.clone(),
            request.validators.last_modified.clone(),
        ));
        let answer = self.answers.lock().unwrap().pop_front();
        std::future::ready(answer.expect("an answer is prepared for each read"))
    }

    fn is_removed(&self, owner: Uuid, url: &str) -> impl Future<Output = Option<bool>> + Send {
        let answers = self.removed.lock().unwrap();
        let answer = answers.get(&(owner, url.to_owned())).copied();
        std::future::ready(answer.unwrap_or(Some(false)))
    }
}

/// Noon in UTC, so that an hour more is the same day.
pub(crate) fn now() -> Timestamp {
    "2026-12-26T12:00:00Z".parse().expect("a fixed timestamp")
}

pub(crate) fn hours(count: i64) -> SignedDuration {
    SignedDuration::from_hours(count)
}

pub(crate) fn minutes(count: i64) -> SignedDuration {
    SignedDuration::from_mins(count)
}

pub(crate) fn entry(name: &str, published_at: Option<Timestamp>) -> DocumentEntry {
    DocumentEntry {
        id: name.to_owned(),
        url: format!("https://example.test/{name}"),
        title: Some(name.to_owned()),
        published_at,
    }
}

pub(crate) fn document(entries: impl IntoIterator<Item = DocumentEntry>) -> FeedDocument {
    FeedDocument {
        moved_to: Some("https://example.test/atom.xml".to_owned()),
        site_url: Some("https://example.test/".to_owned()),
        title: Some("A feed".to_owned()),
        validators: validators("v1"),
        wait: None,
        entries: entries.into_iter().collect(),
        truncated: false,
    }
}

pub(crate) fn validators(etag: &str) -> Validators {
    Validators {
        etag: Some(format!("\"{etag}\"")),
        last_modified: Some("Sat, 26 Dec 2026 10:00:00 GMT".to_owned()),
    }
}

pub(crate) async fn user(pool: &PgPool) -> Uuid {
    platform_identity::user::create_user(pool, now())
        .await
        .expect("a user")
        .user_id
}

pub(crate) async fn set_status(pool: &PgPool, user: Uuid, status: &str) {
    sqlx::query("update identity.users set status = $2 where user_id = $1")
        .bind(user)
        .bind(status)
        .execute(pool)
        .await
        .expect("a status");
}

/// A subscription that is due now.
pub(crate) async fn subscribe(pool: &PgPool, owner: Uuid, address: &str, newest: i16) -> Uuid {
    let new = NewFeed {
        address: address.to_owned(),
        capture_newest: newest,
    };
    match platform_feeds::add(pool, owner, &new, now())
        .await
        .expect("a feed")
    {
        Added::New(feed) => feed.feed_id,
        Added::Existing(_) => unreachable!("a new address"),
    }
}

pub(crate) async fn feed(pool: &PgPool, owner: Uuid, feed_id: Uuid) -> Feed {
    platform_feeds::find(pool, owner, feed_id, now())
        .await
        .expect("reading")
        .expect("the feed")
}

/// The address and the state of each entry, the newest first.
pub(crate) async fn states(pool: &PgPool, owner: Uuid, feed: Uuid) -> Vec<(String, EntryState)> {
    platform_feeds::list_entries(pool, owner, feed, None, None, 1000)
        .await
        .expect("reading")
        .expect("the feed")
        .into_iter()
        .map(|entry| (entry.url, entry.state))
        .collect()
}
