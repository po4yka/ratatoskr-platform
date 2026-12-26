//! One read of one feed: which is due, what its answer changes, and when it is due again.

use std::collections::HashSet;

use jiff::{SignedDuration, Timestamp};
use platform_core::address;
use sha2::{Digest as _, Sha256};
use sqlx::{PgConnection, PgPool, Row as _};
use uuid::Uuid;

use crate::reader::{DocumentEntry, FeedDocument, FeedReader, ReadError, ReadOutcome, ReadRequest};
use crate::subscriptions::CaptureMode;
use crate::{FeedError, MAX_TITLE_CHARS, from_offset, lock_owner, to_offset};

/// How long a read may take. A feed whose reader never came back is due again after it.
pub const LEASE: SignedDuration = SignedDuration::from_mins(10);
/// The time between two reads of a feed that says nothing about it.
const INTERVAL: SignedDuration = SignedDuration::from_hours(1);
const SHORTEST_INTERVAL: SignedDuration = SignedDuration::from_mins(30);
/// The longest time between two reads, also after failures.
const LONGEST_INTERVAL: SignedDuration = SignedDuration::from_hours(24);
/// The longest `Retry-After` that Platform follows.
const LONGEST_RETRY_AFTER: SignedDuration = SignedDuration::from_hours(7 * 24);
/// When Platform asks a reader that was away again.
const READER_PAUSE: SignedDuration = SignedDuration::from_mins(5);
/// A feed that failed for this long, at least [`FAILURES_TO_PAUSE`] times, is paused.
const FAILING_TO_PAUSE: SignedDuration = SignedDuration::from_hours(21 * 24);
const FAILURES_TO_PAUSE: i32 = 10;
/// After this many failures Platform looks for the feed at the address of the user again.
const FAILURES_TO_SEARCH: i32 = 3;
/// The entries of one read that Platform looks at.
const MAX_READ_ENTRIES: usize = 200;
/// An entry that a site dates further back than this is an old one, whenever it appears.
const OLD_ENTRY: SignedDuration = SignedDuration::from_hours(30 * 24);
/// How long Platform remembers an entry that left the feed, and how many of them.
const FORGET_AFTER: SignedDuration = SignedDuration::from_hours(90 * 24);
const MAX_KEPT_ENTRIES: i64 = 1000;
/// The longest title of an entry, in characters.
const MAX_ENTRY_TITLE_CHARS: usize = 500;

/// What [`read_due`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReadStep {
    /// No feed is due.
    Idle,
    /// One feed was read, well or not.
    Done,
    /// The reader did not answer. The feed keeps its state and is due again in some minutes.
    ReaderUnavailable,
}

/// The facts of a feed that a read needs.
struct Due {
    feed_id: Uuid,
    owner: Uuid,
    address: String,
    feed_url: Option<String>,
    etag: Option<String>,
    last_modified: Option<String>,
    failures: i32,
}

/// Read the feed that is due the longest, if there is one.
///
/// The claim moves the next read by [`LEASE`], so a feed whose read a restart cut off is due again by
/// itself. No transaction is open while the reader works.
///
/// # Errors
///
/// [`FeedError::Persistence`] if the database does not answer.
pub async fn read_due(
    pool: &PgPool,
    reader: &impl FeedReader,
    now: Timestamp,
) -> Result<ReadStep, FeedError> {
    let Some(due) = claim(pool, now).await? else {
        return Ok(ReadStep::Idle);
    };
    let request = match &due.feed_url {
        Some(feed_url) if due.failures < FAILURES_TO_SEARCH => ReadRequest {
            address: feed_url,
            etag: due.etag.as_deref(),
            last_modified: due.last_modified.as_deref(),
        },
        _ => ReadRequest {
            address: &due.address,
            etag: None,
            last_modified: None,
        },
    };
    let outcome = reader.read(request).await;
    let mut transaction = pool.begin().await?;
    lock_owner(&mut transaction, due.owner).await?;
    // The user may have removed or paused the feed during the read.
    let current = sqlx::query(
        "select capture, capture_newest, last_read_at is null as first, created_at, failure_count,
                failing_since
           from platform_ingest.feeds where feed_id = $1 and paused_reason is null",
    )
    .bind(due.feed_id)
    .fetch_optional(&mut *transaction)
    .await?;
    let Some(current) = current else {
        return Ok(ReadStep::Done);
    };
    let step = match outcome {
        ReadOutcome::ReaderUnavailable => {
            sqlx::query("update platform_ingest.feeds set next_read_at = $2 where feed_id = $1")
                .bind(due.feed_id)
                .bind(to_offset(now.saturating_add(READER_PAUSE)?))
                .execute(&mut *transaction)
                .await?;
            ReadStep::ReaderUnavailable
        }
        ReadOutcome::Failed { error, retry_after } => {
            let since: Option<time::OffsetDateTime> = current.try_get("failing_since")?;
            let failure = Failure {
                error,
                count: current
                    .try_get::<i32, _>("failure_count")?
                    .saturating_add(1),
                since: since.map_or(now, from_offset),
                retry_after,
            };
            store_failure(&mut transaction, due.feed_id, &failure, now).await?;
            ReadStep::Done
        }
        ReadOutcome::Unchanged { wait } => {
            store_success(&mut transaction, due.feed_id, wait, now).await?;
            ReadStep::Done
        }
        ReadOutcome::Read(document) => {
            if store_document(&mut transaction, &due, &document).await? {
                let arrival = Arrival {
                    first: current.try_get("first")?,
                    capture_newest: current.try_get("capture_newest")?,
                    mode: CaptureMode::parse(current.try_get("capture")?)?,
                    subscribed_at: from_offset(current.try_get("created_at")?),
                };
                store_entries(
                    &mut transaction,
                    due.feed_id,
                    document.entries,
                    &arrival,
                    now,
                )
                .await?;
                store_success(&mut transaction, due.feed_id, document.wait, now).await?;
            }
            ReadStep::Done
        }
    };
    transaction.commit().await?;
    Ok(step)
}

async fn claim(pool: &PgPool, now: Timestamp) -> Result<Option<Due>, FeedError> {
    let row = sqlx::query(
        "update platform_ingest.feeds set next_read_at = $2
          where feed_id = (select f.feed_id
                             from platform_ingest.feeds f
                             join identity.users u on u.user_id = f.owner_user_id
                            where f.paused_reason is null and f.next_read_at <= $1
                              and u.status = 'active'
                            order by f.next_read_at limit 1 for update of f skip locked)
         returning feed_id, owner_user_id, address, feed_url, etag, last_modified, failure_count",
    )
    .bind(to_offset(now))
    .bind(to_offset(now.saturating_add(LEASE)?))
    .fetch_optional(pool)
    .await?;
    let Some(row) = row else {
        return Ok(None);
    };
    Ok(Some(Due {
        feed_id: row.try_get("feed_id")?,
        owner: row.try_get("owner_user_id")?,
        address: row.try_get("address")?,
        feed_url: row.try_get("feed_url")?,
        etag: row.try_get("etag")?,
        last_modified: row.try_get("last_modified")?,
        failures: row.try_get("failure_count")?,
    }))
}

struct Failure {
    error: ReadError,
    /// With this one.
    count: i32,
    since: Timestamp,
    retry_after: Option<SignedDuration>,
}

async fn store_failure(
    connection: &mut PgConnection,
    feed_id: Uuid,
    failure: &Failure,
    now: Timestamp,
) -> Result<(), FeedError> {
    let paused = if failure.error == ReadError::Gone {
        Some("gone")
    } else if failure.count >= FAILURES_TO_PAUSE
        && now.duration_since(failure.since) >= FAILING_TO_PAUSE
    {
        Some("failing")
    } else {
        None
    };
    let doublings = u32::try_from(failure.count - 1).unwrap_or(0).min(5);
    let backoff = (INTERVAL * 2_i32.pow(doublings)).min(LONGEST_INTERVAL);
    let retry_after = failure
        .retry_after
        .unwrap_or(SignedDuration::ZERO)
        .min(LONGEST_RETRY_AFTER);
    sqlx::query(
        "update platform_ingest.feeds
            set last_error = $2, failure_count = $3, failing_since = $4, paused_reason = $5,
                next_read_at = $6
          where feed_id = $1",
    )
    .bind(feed_id)
    .bind(failure.error.as_str())
    .bind(failure.count)
    .bind(to_offset(failure.since))
    .bind(paused)
    .bind(to_offset(next_read(backoff.max(retry_after), now)?))
    .execute(connection)
    .await?;
    Ok(())
}

async fn store_success(
    connection: &mut PgConnection,
    feed_id: Uuid,
    wait: Option<SignedDuration>,
    now: Timestamp,
) -> Result<(), FeedError> {
    let wait = wait
        .unwrap_or(INTERVAL)
        .clamp(SHORTEST_INTERVAL, LONGEST_INTERVAL);
    sqlx::query(
        "update platform_ingest.feeds
            set last_error = null, failure_count = 0, failing_since = null, last_read_at = $2,
                next_read_at = $3
          where feed_id = $1",
    )
    .bind(feed_id)
    .bind(to_offset(now))
    .bind(to_offset(next_read(wait, now)?))
    .execute(connection)
    .await?;
    Ok(())
}

/// `wait` from now and up to a tenth more, so that feeds that were added together drift apart.
fn next_read(wait: SignedDuration, now: Timestamp) -> Result<Timestamp, FeedError> {
    // The last two bytes of a UUIDv7 are random.
    let [.., high, low] = *Uuid::now_v7().as_bytes();
    let share = i32::from(u16::from_be_bytes([high, low]));
    let more = wait / 10 * share / i32::from(u16::MAX);
    Ok(now.saturating_add(wait.saturating_add(more))?)
}

/// Store what the document says about the feed itself. `false` when the user has this feed already
/// through another address: the subscription is paused then, and its entries are not stored.
async fn store_document(
    connection: &mut PgConnection,
    due: &Due,
    document: &FeedDocument,
) -> Result<bool, FeedError> {
    let duplicate: bool = sqlx::query_scalar(
        "select exists (select from platform_ingest.feeds
                         where owner_user_id = $1 and feed_id <> $2
                           and (feed_url = $3 or address = $3))",
    )
    .bind(due.owner)
    .bind(due.feed_id)
    .bind(&document.feed_url)
    .fetch_one(&mut *connection)
    .await?;
    if duplicate {
        sqlx::query(
            "update platform_ingest.feeds
                set paused_reason = 'duplicate', feed_url = null, etag = null, last_modified = null,
                    last_error = null, failure_count = 0, failing_since = null
              where feed_id = $1",
        )
        .bind(due.feed_id)
        .execute(connection)
        .await?;
        return Ok(false);
    }
    let fits = |value: &Option<String>, longest: usize| {
        value
            .clone()
            .filter(|value| !value.is_empty() && value.len() <= longest)
    };
    sqlx::query(
        "update platform_ingest.feeds
            set feed_url = $2, site_url = $3, title = $4, etag = $5, last_modified = $6
          where feed_id = $1",
    )
    .bind(due.feed_id)
    .bind(Some(&document.feed_url).filter(|url| address::is_capturable(url)))
    .bind(
        document
            .site_url
            .as_ref()
            .filter(|url| address::is_capturable(url)),
    )
    .bind(one_line(document.title.as_deref(), MAX_TITLE_CHARS))
    .bind(fits(&document.etag, 1024))
    .bind(fits(&document.last_modified, 128))
    .execute(connection)
    .await?;
    Ok(true)
}

/// What decides the state of an entry that Platform did not see before.
struct Arrival {
    first: bool,
    capture_newest: i16,
    mode: CaptureMode,
    subscribed_at: Timestamp,
}

impl Arrival {
    /// The state of the entry at `place`, where 0 is the newest one.
    fn state(&self, place: usize, published_at: Option<Timestamp>, now: Timestamp) -> &'static str {
        if self.first {
            let asked_for = usize::try_from(self.capture_newest).unwrap_or(0);
            return if place < asked_for {
                "waiting"
            } else {
                "known"
            };
        }
        // A site that is built again shows its old entries under new identifiers.
        let old = published_at.is_some_and(|published_at| {
            published_at < self.subscribed_at || now.duration_since(published_at) > OLD_ENTRY
        });
        match self.mode {
            _ if old => "known",
            CaptureMode::Automatic => "waiting",
            CaptureMode::Manual => "new",
        }
    }
}

async fn store_entries(
    connection: &mut PgConnection,
    feed_id: Uuid,
    mut entries: Vec<DocumentEntry>,
    arrival: &Arrival,
    now: Timestamp,
) -> Result<(), FeedError> {
    // Some feeds begin with the oldest entry, so the dates decide when every entry has one.
    if entries.iter().all(|entry| entry.published_at.is_some()) {
        entries.sort_by_key(|entry| core::cmp::Reverse(entry.published_at));
    }
    // A client shows the address as a link, so one that is no web address is not stored at all.
    entries.retain_mut(|entry| match web_address(&entry.url) {
        Some(url) => {
            entry.url = url;
            true
        }
        None => false,
    });
    entries.truncate(MAX_READ_ENTRIES);
    let keys: Vec<Vec<u8>> = entries.iter().map(|entry| key(&entry.id)).collect();
    let urls: Vec<&str> = entries.iter().map(|entry| entry.url.as_str()).collect();
    let seen: Vec<(Vec<u8>, String)> = sqlx::query_as(
        "update platform_ingest.feed_entries set last_seen_at = $4
          where feed_id = $1 and (entry_key = any($2) or url = any($3))
         returning entry_key, url",
    )
    .bind(feed_id)
    .bind(&keys)
    .bind(&urls)
    .bind(to_offset(now))
    .fetch_all(&mut *connection)
    .await?;
    let (seen_keys, seen_urls): (HashSet<Vec<u8>>, HashSet<String>) = seen.into_iter().unzip();
    // The oldest first, because the identifiers grow and give the list its order.
    for (place, (entry, key)) in entries.iter().zip(&keys).enumerate().rev() {
        if seen_keys.contains(key) || seen_urls.contains(&entry.url) {
            continue;
        }
        sqlx::query(
            "insert into platform_ingest.feed_entries
                 (entry_id, feed_id, entry_key, url, title, published_at, state, first_seen_at,
                  last_seen_at)
             values ($1, $2, $3, $4, $5, $6, $7, $8, $8)
             on conflict do nothing",
        )
        .bind(Uuid::now_v7())
        .bind(feed_id)
        .bind(key)
        .bind(&entry.url)
        .bind(one_line(entry.title.as_deref(), MAX_ENTRY_TITLE_CHARS))
        .bind(entry.published_at.map(to_offset))
        .bind(arrival.state(place, entry.published_at, now))
        .bind(to_offset(now))
        .execute(&mut *connection)
        .await?;
    }
    sqlx::query(
        "delete from platform_ingest.feed_entries
          where feed_id = $1 and last_seen_at < $2
            and (last_seen_at < $3
                 or entry_id not in (select entry_id from platform_ingest.feed_entries
                                      where feed_id = $1 order by entry_id desc limit $4))",
    )
    .bind(feed_id)
    .bind(to_offset(now))
    .bind(to_offset(now.saturating_sub(FORGET_AFTER)?))
    .bind(MAX_KEPT_ENTRIES)
    .execute(connection)
    .await?;
    Ok(())
}

fn key(id: &str) -> Vec<u8> {
    Sha256::digest(id.as_bytes()).to_vec()
}

fn web_address(raw: &str) -> Option<String> {
    let url = url::Url::parse(raw.trim()).ok()?;
    if !url.username().is_empty() || url.password().is_some() {
        return None;
    }
    let address = String::from(url);
    address::is_capturable(&address).then_some(address)
}

/// A title as one line of at most `longest` characters, or `None` when nothing is left.
fn one_line(text: Option<&str>, longest: usize) -> Option<String> {
    let line = text?
        .split(|c: char| c.is_whitespace() || c.is_control())
        .filter(|word| !word.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    let line: String = line.chars().take(longest).collect();
    (!line.is_empty()).then_some(line)
}
