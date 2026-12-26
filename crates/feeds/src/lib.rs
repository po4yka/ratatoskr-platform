//! The RSS and Atom subscriptions of a user (`docs/specs/feeds.md`).
//!
//! Platform decides when a feed is read, which entries are new and which of them become captures. It
//! opens no connection to the internet: `ratatoskr-extractor` fetches and parses a feed. A capture of an
//! entry is an ordinary URL capture with an operation of its own.

use platform_persistence::PersistenceError;
use sqlx::PgConnection;
use uuid::Uuid;

mod automatic;
mod capture;
mod entries;
mod news;
mod opml;
mod reader;
mod reading;
mod subscriptions;

pub use automatic::{Swept, capture_waiting, sweep};
pub use capture::{Captured, capture_by_hand};
pub use entries::{Entry, EntryState, list_entries};
pub use news::tell_news;
pub use opml::{Imported, NoOpml, addresses, import};
pub use reader::{
    DocumentEntry, FeedDocument, FeedReader, ReadError, ReadOutcome, ReadRequest, Validators,
};
pub use reading::{LEASE, ReadStep, read_due};
pub use subscriptions::{
    Added, Candidate, Change, Feed, FeedPage, FeedState, NewFeed, PausedReason, add, change, find,
    list, normalize_address, remove,
};

/// The most subscriptions of one user.
pub const MAX_FEEDS: i64 = 200;
/// The automatic captures of one feed on a UTC day, unless the user chooses another number.
pub const DEFAULT_FEED_CAPTURES: i16 = 10;
/// The largest number that the user can choose for one feed.
pub const MAX_FEED_CAPTURES: i16 = 50;
/// The most entries that the first read of a subscription may capture.
pub const MAX_CAPTURE_NEWEST: i16 = 5;
/// The most feeds of one site that the user can choose from.
pub const MAX_CANDIDATES: usize = 10;
/// The longest title of a feed, in characters.
pub const MAX_TITLE_CHARS: usize = 300;

/// Why a change of the subscriptions did not happen.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum FeedError {
    /// The user has [`MAX_FEEDS`] subscriptions.
    #[error("the user has the largest number of feeds")]
    TooMany,
    /// The chosen feed is not one of the candidates.
    #[error("the address names no such feed")]
    NoCandidate,
    /// The database did not answer, or a stored row is not readable.
    #[error(transparent)]
    Persistence(#[from] PersistenceError),
    /// The operation of a capture could not be stored.
    #[error(transparent)]
    Operation(#[from] platform_operations::OperationError),
    /// The command of a capture could not be stored.
    #[error(transparent)]
    Eventing(#[from] platform_eventing::EventingError),
    /// A time is out of the range that Platform can count.
    #[error(transparent)]
    Time(#[from] jiff::Error),
    /// The command of a capture could not be built.
    #[error(transparent)]
    Command(#[from] platform_eventing::ContentCaptureError),
}

impl From<sqlx::Error> for FeedError {
    fn from(error: sqlx::Error) -> Self {
        Self::Persistence(PersistenceError::Query(error))
    }
}

/// Make the changes to the feeds of one user follow each other, until the transaction ends.
///
/// The number of subscriptions, the captures of a day and "this page is captured already" are facts
/// about all feeds of the user, so the lock of one row does not protect them.
async fn lock_owner(connection: &mut PgConnection, owner: Uuid) -> Result<(), FeedError> {
    sqlx::query("select pg_advisory_xact_lock(hashtextextended('platform.feeds:' || $1::text, 0))")
        .bind(owner)
        .execute(connection)
        .await?;
    Ok(())
}

/// A stored word that this version does not know. The check constraints of the table exclude it.
fn unknown(word: &str) -> FeedError {
    sqlx::Error::Decode(format!("`{word}` is no known value of a feed").into()).into()
}

fn to_offset(value: jiff::Timestamp) -> time::OffsetDateTime {
    time::OffsetDateTime::from_unix_timestamp_nanos(value.as_nanosecond())
        .unwrap_or(time::OffsetDateTime::UNIX_EPOCH)
}

fn from_offset(value: time::OffsetDateTime) -> jiff::Timestamp {
    jiff::Timestamp::from_nanosecond(value.unix_timestamp_nanos())
        .unwrap_or(jiff::Timestamp::UNIX_EPOCH)
}
