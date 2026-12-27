//! The client for the route of `ratatoskr-extractor` that reads one feed (ADR-0020).
//!
//! Platform has no way to the internet. It sends the address of a feed to the loopback listener of the
//! extractor and gets the parsed feed back. Nothing here logs an address or an answer.

use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use axum::body::Body;
use http::header::{AUTHORIZATION, CONTENT_TYPE};
use http::{HeaderValue, StatusCode};
use jiff::{SignedDuration, Timestamp};
use platform_feeds::{
    Candidate, DocumentEntry, FeedDocument, FeedReader, ReadError, ReadOutcome, ReadRequest,
    Validators,
};
use secrecy::{ExposeSecret as _, SecretString};

use crate::gateway::Gateway;

const READ_PATH: &str = "/internal/feeds/read";
const REMOVAL_PATH: &str = "/internal/library/removals";
const REMOVED_PATH: &str = "/internal/library/removed-addresses/check";
const CHECK_TIMEOUT: Duration = Duration::from_secs(10);
/// The extractor ends a read after 30 seconds.
const READ_TIMEOUT: Duration = Duration::from_secs(40);
const PROBE_TIMEOUT: Duration = Duration::from_secs(5);
/// 200 entries with the longest titles and addresses stay below this.
const MAX_ANSWER_BYTES: usize = 2 * 1024 * 1024;

/// The feed reader of the extractor: one fixed path and the service bearer.
#[derive(Debug, Clone)]
pub struct FeedReaderClient {
    gateway: Gateway,
    listener: SocketAddr,
    secret: SecretString,
    /// What the last probe found, shared by every clone.
    available: Arc<AtomicBool>,
}

impl FeedReaderClient {
    /// A client for the extractor listening on `listener`, authenticating with `secret`.
    #[must_use]
    pub fn new(gateway: Gateway, listener: SocketAddr, secret: SecretString) -> Self {
        Self {
            gateway,
            listener,
            secret,
            available: Arc::default(),
        }
    }

    /// Whether the last probe found the route. False before the first one.
    #[must_use]
    pub fn available(&self) -> bool {
        self.available.load(Ordering::Acquire)
    }

    /// Ask whether the extractor has the route and takes the secret, and keep the answer.
    ///
    /// The probe has no body. The extractor checks the secret first, so `400` says that both are right,
    /// and it reads no feed.
    pub(crate) async fn refresh(&self) {
        let found = match self.call(READ_PATH, Vec::new(), PROBE_TIMEOUT).await {
            Some((status, _)) => status == StatusCode::BAD_REQUEST,
            None => false,
        };
        self.available.store(found, Ordering::Release);
    }

    /// Ask the extractor to delete a document with its files.
    pub(crate) async fn remove_document(
        &self,
        item: &platform_operations::library_deletions::Item,
        limit: Duration,
    ) -> Option<(StatusCode, Option<axum::body::Bytes>)> {
        let body = serde_json::json!({
            "tenant": format!("user:{}", item.owner),
            "document_id": item.source_id,
            "requested_at": item.requested_at.to_string(),
        });
        self.call(REMOVAL_PATH, body.to_string().into_bytes(), limit)
            .await
    }

    /// The status and the body of one call, or `None` when no answer came in time.
    async fn call(
        &self,
        path: &str,
        body: Vec<u8>,
        limit: Duration,
    ) -> Option<(StatusCode, Option<axum::body::Bytes>)> {
        let mut bearer =
            HeaderValue::from_str(&format!("Bearer {}", self.secret.expose_secret())).ok()?;
        bearer.set_sensitive(true);
        let request = hyper::Request::post(format!("http://{}{path}", self.listener))
            .header(AUTHORIZATION, bearer)
            .header(CONTENT_TYPE, "application/json")
            .body(Body::from(body))
            .ok()?;
        self.gateway
            .exchange(request, limit, MAX_ANSWER_BYTES)
            .await
    }
}

impl FeedReader for FeedReaderClient {
    async fn read(&self, request: ReadRequest<'_>) -> ReadOutcome {
        let question = Question {
            url: request.address,
            etag: request.validators.etag.as_deref(),
            last_modified: request.validators.last_modified.as_deref(),
        };
        let Ok(question) = serde_json::to_vec(&question) else {
            return REFUSED;
        };
        match self.call(READ_PATH, question, READ_TIMEOUT).await {
            Some((StatusCode::OK, body)) => body
                .and_then(|body| serde_json::from_slice::<Answer>(&body).ok())
                .map_or_else(
                    || {
                        tracing::warn!("the extractor gave no usable answer about a feed");
                        failed(ReadError::Unreadable)
                    },
                    ReadOutcome::from,
                ),
            // The extractor cannot take this one request. It must not stop the other feeds.
            Some((StatusCode::BAD_REQUEST | StatusCode::PAYLOAD_TOO_LARGE, _)) => REFUSED,
            Some((status, _)) => {
                tracing::debug!(status = status.as_u16(), "the extractor read no feed");
                ReadOutcome::ReaderUnavailable
            }
            None => ReadOutcome::ReaderUnavailable,
        }
    }

    async fn is_removed(&self, owner: uuid::Uuid, url: &str) -> Option<bool> {
        let question = serde_json::json!({"tenant": format!("user:{owner}"), "url": url});
        let question = question.to_string().into_bytes();
        let (status, body) = self.call(REMOVED_PATH, question, CHECK_TIMEOUT).await?;
        match status {
            StatusCode::OK => serde_json::from_slice::<Removed>(&body?)
                .ok()
                .map(|answer| answer.removed),
            // An extractor without the route deletes nothing, and an address that it does not take was
            // never captured.
            StatusCode::NOT_FOUND | StatusCode::BAD_REQUEST | StatusCode::PAYLOAD_TOO_LARGE => {
                Some(false)
            }
            _ => {
                tracing::debug!(status = status.as_u16(), "the extractor checked no address");
                None
            }
        }
    }
}

/// Whether the user deleted a page.
#[derive(serde::Deserialize)]
struct Removed {
    removed: bool,
}

const REFUSED: ReadOutcome = failed(ReadError::AddressDenied);

const fn failed(error: ReadError) -> ReadOutcome {
    ReadOutcome::Failed {
        error,
        retry_after: None,
    }
}

#[derive(serde::Serialize)]
struct Question<'a> {
    url: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    etag: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    last_modified: Option<&'a str>,
}

/// The answer, as `docs/specs/feed-reader.md` of `ratatoskr-extractor` describes it.
#[derive(serde::Deserialize)]
#[serde(tag = "result", rename_all = "snake_case")]
enum Answer {
    Feed {
        feed: WireFeed,
        #[serde(default)]
        validators: WireValidators,
        refresh_hint_seconds: Option<u32>,
        entries: Vec<WireEntry>,
        truncated: bool,
    },
    NotModified {
        #[serde(default)]
        validators: WireValidators,
        refresh_hint_seconds: Option<u32>,
    },
    FeedsFound {
        feeds: Vec<WireCandidate>,
    },
    Failed {
        class: Class,
        status: Option<u16>,
        retry_after_seconds: Option<u32>,
    },
}

#[derive(serde::Deserialize)]
struct WireFeed {
    url: String,
    title: Option<String>,
    site_url: Option<String>,
    moved_permanently: bool,
}

#[derive(Default, serde::Deserialize)]
struct WireValidators {
    etag: Option<String>,
    last_modified: Option<String>,
}

#[derive(serde::Deserialize)]
struct WireEntry {
    id: String,
    url: String,
    title: Option<String>,
    published_at: Option<Timestamp>,
    updated_at: Option<Timestamp>,
}

#[derive(serde::Deserialize)]
struct WireCandidate {
    url: String,
    title: Option<String>,
    format: Option<String>,
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "snake_case")]
enum Class {
    UrlInvalid,
    AddressDenied,
    NotAFeed,
    UnsafeDocument,
    TooLarge,
    Malformed,
    HttpStatus,
    /// `dns`, `transport`, `timeout`, `redirect`, and a word of a later extractor.
    #[serde(other)]
    Unreachable,
}

impl From<WireValidators> for Validators {
    fn from(wire: WireValidators) -> Self {
        Self {
            etag: wire.etag,
            last_modified: wire.last_modified,
        }
    }
}

impl From<Answer> for ReadOutcome {
    fn from(answer: Answer) -> Self {
        match answer {
            Answer::Feed {
                feed,
                validators,
                refresh_hint_seconds,
                entries,
                truncated,
            } => Self::Read(FeedDocument {
                moved_to: feed.moved_permanently.then_some(feed.url),
                site_url: feed.site_url,
                title: feed.title,
                validators: validators.into(),
                wait: refresh_hint_seconds.map(seconds),
                entries: entries
                    .into_iter()
                    .map(|entry| DocumentEntry {
                        id: entry.id,
                        url: entry.url,
                        title: entry.title,
                        published_at: entry.published_at.or(entry.updated_at),
                    })
                    .collect(),
                truncated,
            }),
            Answer::NotModified {
                validators,
                refresh_hint_seconds,
            } => Self::Unchanged {
                validators: validators.into(),
                wait: refresh_hint_seconds.map(seconds),
            },
            Answer::FeedsFound { feeds } => Self::Found(
                feeds
                    .into_iter()
                    .map(|found| Candidate {
                        url: found.url,
                        title: found.title,
                        format: found.format,
                    })
                    .collect(),
            ),
            Answer::Failed {
                class,
                status,
                retry_after_seconds,
            } => Self::Failed {
                error: class.error(status),
                retry_after: retry_after_seconds.map(seconds),
            },
        }
    }
}

impl Class {
    const fn error(&self, status: Option<u16>) -> ReadError {
        match (self, status) {
            (Self::UrlInvalid | Self::AddressDenied, _) => ReadError::AddressDenied,
            (Self::NotAFeed, _) => ReadError::NoFeed,
            (Self::UnsafeDocument | Self::Malformed, _) => ReadError::Unreadable,
            (Self::TooLarge, _) => ReadError::TooLarge,
            (Self::HttpStatus, Some(404)) => ReadError::NotFound,
            (Self::HttpStatus, Some(410)) => ReadError::Gone,
            (Self::HttpStatus, Some(429)) => ReadError::RateLimited,
            (Self::HttpStatus, Some(400..=499)) => ReadError::Refused,
            (Self::HttpStatus | Self::Unreachable, _) => ReadError::Unreachable,
        }
    }
}

fn seconds(value: u32) -> SignedDuration {
    SignedDuration::from_secs(value.into())
}
