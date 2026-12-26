//! What Platform asks of the service that reads feeds, and what it gets back.

use jiff::{SignedDuration, Timestamp};

/// The service that fetches and parses a feed. Platform has no way to the internet of its own.
pub trait FeedReader: Send + Sync {
    /// Read one feed. A failure is an answer too, so this has no error. The call ends within
    /// [`LEASE`](crate::LEASE).
    fn read(&self, request: ReadRequest<'_>) -> impl Future<Output = ReadOutcome> + Send;
}

/// One read.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct ReadRequest<'a> {
    /// The address of a feed, or of a site that names its feed.
    pub address: &'a str,
    /// The `ETag` of the last answer.
    pub etag: Option<&'a str>,
    /// The `Last-Modified` of the last answer.
    pub last_modified: Option<&'a str>,
}

impl core::fmt::Debug for ReadRequest<'_> {
    /// Without the address, which can hold a private token.
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        formatter
            .debug_struct("ReadRequest")
            .finish_non_exhaustive()
    }
}

/// How a read ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReadOutcome {
    /// The site says that nothing changed since the validators.
    Unchanged {
        /// How long the site asks a reader to wait.
        wait: Option<SignedDuration>,
    },
    /// The feed.
    Read(FeedDocument),
    /// The site did not give a feed.
    Failed {
        /// Why.
        error: ReadError,
        /// How long the site asks Platform to stay away.
        retry_after: Option<SignedDuration>,
    },
    /// The reader itself did not answer, so nothing is known about the feed.
    ReaderUnavailable,
}

/// A parsed feed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FeedDocument {
    /// The feed itself, after the search on a site and after redirects.
    pub feed_url: String,
    /// The site of the feed.
    pub site_url: Option<String>,
    /// The title of the feed.
    pub title: Option<String>,
    /// The `ETag` of the answer.
    pub etag: Option<String>,
    /// The `Last-Modified` of the answer.
    pub last_modified: Option<String>,
    /// How long the feed asks a reader to wait.
    pub wait: Option<SignedDuration>,
    /// The entries, in the order of the feed.
    pub entries: Vec<DocumentEntry>,
}

/// One entry of a parsed feed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DocumentEntry {
    /// The identifier that the feed gives the entry.
    pub id: String,
    /// The absolute address of its page.
    pub url: String,
    /// Its title, as plain text.
    pub title: Option<String>,
    /// When the site published it.
    pub published_at: Option<Timestamp>,
}

/// Why a site did not give a feed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReadError {
    /// The site did not answer.
    Unreachable,
    /// The site refused the read.
    Refused,
    /// There is nothing at the address.
    NotFound,
    /// The feed is gone for good.
    Gone,
    /// The site wants fewer reads.
    RateLimited,
    /// The address leads to a page that names no feed.
    NoFeed,
    /// The answer is no readable feed.
    Unreadable,
    /// The feed is larger than the reader takes.
    TooLarge,
}

impl ReadError {
    /// The stored word.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Unreachable => "unreachable",
            Self::Refused => "refused",
            Self::NotFound => "not_found",
            Self::Gone => "gone",
            Self::RateLimited => "rate_limited",
            Self::NoFeed => "no_feed",
            Self::Unreadable => "unreadable",
            Self::TooLarge => "too_large",
        }
    }
}
