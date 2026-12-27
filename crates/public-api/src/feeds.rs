//! The feeds that a user subscribes to (`docs/specs/feeds.md`).
//!
//! Platform owns them, so these handlers read and write its own database. No handler reads a feed: a new
//! subscription is due at once, and the reader comes to it.

use std::sync::Arc;

use axum::Json;
use axum::extract::rejection::{JsonRejection, PathRejection, QueryRejection};
use axum::extract::{Path, Query, State};
use axum::response::{IntoResponse as _, Response};
use axum::routing::{get, post};
use http::StatusCode;
use platform_core::FailureKind;
use platform_feeds::{Added, Change, EntryState, FeedError, NewFeed};
use ratatoskr_identifiers::WireTimestamp;
use ratatoskr_operation_contracts::OperationStatus;
use uuid::Uuid;

use crate::library::{DEFAULT_LIMIT, MAX_LIMIT, no_store};
use crate::{ApiState, Endpoint, Principal, correlation_of, feeds_docs};

type Id = Result<Path<Uuid>, PathRejection>;
type Pair = Result<Path<(Uuid, Uuid)>, PathRejection>;

/// How a subscription is doing.
#[derive(Debug, Clone, Copy, serde::Serialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum FeedState {
    /// The first read has not ended yet.
    Pending,
    /// The address names several feeds. The user chooses one of the `candidates`.
    Choosing,
    /// The last read ended well.
    Active,
    /// The last read failed. Platform tries again at `next_read_at`.
    Failing,
    /// Platform does not read the feed. `paused_reason` says why.
    Paused,
}

/// Why a feed is paused.
#[derive(Debug, Clone, Copy, serde::Serialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum FeedPausedReason {
    /// The user paused it.
    User,
    /// The first read found no feed that Platform can read. `last_error` says why.
    NoFeed,
    /// The site says that the feed is gone for good.
    Gone,
    /// Every read failed for weeks.
    Failing,
    /// The user has the same feed through another address.
    Duplicate,
}

/// Why the last read failed.
#[derive(Debug, Clone, Copy, serde::Deserialize, serde::Serialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum FeedReadError {
    /// The site did not answer, or it had a fault of its own.
    Unreachable,
    /// The site refused the read, for example because it wants a sign-in.
    Refused,
    /// There is nothing at the address.
    NotFound,
    /// The feed is gone for good.
    Gone,
    /// The site asked Platform to come later.
    RateLimited,
    /// The address leads to a page that names no feed.
    NoFeed,
    /// The answer is no readable feed.
    Unreadable,
    /// The feed is larger than Platform reads.
    TooLarge,
    /// The address leads to a place that Platform does not read, for example an internal one.
    AddressDenied,
}

/// What happened to an entry.
#[derive(Debug, Clone, Copy, serde::Deserialize, serde::Serialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum FeedEntryState {
    /// It was there before the subscription.
    Known,
    /// It waits for its turn within the bounds of the day.
    Waiting,
    /// It waited too long for its turn. Only the user can capture it now.
    Skipped,
    /// It was captured. `operation_status` says how that goes.
    Captured,
}

/// One of the feeds that a site names.
#[derive(Debug, serde::Serialize, schemars::JsonSchema)]
pub struct FeedCandidate {
    /// The address of the feed.
    pub url: String,
    /// The title that the site gives it, plain text that a client escapes.
    pub title: Option<String>,
    /// The format that the site names: `rss`, `atom`, `rdf` or `json`.
    pub format: Option<String>,
}

/// One subscription.
#[derive(Debug, serde::Serialize, schemars::JsonSchema)]
pub struct Feed {
    /// The identity of the subscription.
    pub feed_id: Uuid,
    /// The address that the user added.
    pub address: String,
    /// The feed that Platform found there or that the user chose, null as long as there is none.
    pub feed_url: Option<String>,
    /// The site of the feed, when the feed names it.
    pub site_url: Option<String>,
    /// The title that the user chose, or else the one of the feed.
    pub title: Option<String>,
    /// The 2 to 10 feeds to choose from in the state `choosing`, and otherwise empty.
    pub candidates: Vec<FeedCandidate>,
    /// The most automatic captures of this feed on a day in UTC.
    pub daily_captures: i16,
    /// The automatic captures of this feed on the current day in UTC. A capture by a click does not count.
    pub captures_today: i32,
    /// How the subscription is doing.
    pub state: FeedState,
    /// Why the feed is paused, null in every other state.
    pub paused_reason: Option<FeedPausedReason>,
    /// Why the last read failed, null after a read that ended well.
    pub last_error: Option<FeedReadError>,
    /// When the user added the subscription.
    pub added_at: WireTimestamp,
    /// The last read that ended well, also when the feed had nothing new.
    pub last_read_at: Option<WireTimestamp>,
    /// The next read, null in the states `paused` and `choosing`.
    pub next_read_at: Option<WireTimestamp>,
    /// The number of entries in the state `waiting`.
    pub waiting_entries: i64,
}

/// A bounded page of subscriptions, the newest first.
#[derive(Debug, serde::Serialize, schemars::JsonSchema)]
pub struct FeedPage {
    /// The subscriptions of this page.
    pub items: Vec<Feed>,
    /// Applied page size.
    pub limit: u32,
    /// Applied zero-based offset.
    pub offset: u64,
    /// Whether at least one later subscription exists.
    pub has_more: bool,
    /// The automatic captures of all feeds of the user on the current day in UTC.
    pub captures_today: i32,
    /// The most automatic captures of all feeds of the user on a day in UTC.
    pub daily_captures: i32,
}

/// A new subscription.
#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AddFeed {
    /// The web address of a feed, or of a site that names its feed. Without a scheme it is `https`. At
    /// most 2048 characters, and no user name or password. A port
    /// other than 80 and 443 is refused.
    pub address: String,
    /// How many of the newest entries that are there already are captured too: 0 to 5, 0 by default.
    pub capture_newest: Option<i16>,
}

/// A change of a subscription. An absent member stays as it is.
#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ChangeFeed {
    /// A title of at most 300 characters without a control character. It is trimmed, and an empty one
    /// brings the title of the feed back.
    pub title: Option<String>,
    /// The choice in the state `choosing`: the `url` of one of the `candidates`. Platform reads it at
    /// once.
    pub feed_url: Option<String>,
    /// The most automatic captures of this feed on a day in UTC: 1 to 50.
    pub daily_captures: Option<i16>,
    /// Pause the feed, or read it again. In the state `choosing`, `false` looks at the address again.
    pub paused: Option<bool>,
}

/// What the import did with each feed of the document.
#[derive(Debug, serde::Serialize, schemars::JsonSchema)]
pub struct FeedImport {
    /// New subscriptions.
    pub added: usize,
    /// Feeds that the caller has already, and those that the document repeats.
    pub existing: usize,
    /// Feeds whose address `POST /v1/feeds` would refuse.
    pub refused: usize,
    /// Feeds without a place, because the caller has 200 subscriptions.
    pub over_limit: usize,
}

/// One entry of a feed.
#[derive(Debug, serde::Serialize, schemars::JsonSchema)]
pub struct FeedEntry {
    /// The identity of the entry.
    pub entry_id: Uuid,
    /// Its title in the feed.
    pub title: Option<String>,
    /// Its page, an `http` or `https` address.
    pub url: String,
    /// When the site published it, by its own words.
    pub published_at: Option<WireTimestamp>,
    /// When Platform saw it first.
    pub first_seen_at: WireTimestamp,
    /// What happened to it.
    pub state: FeedEntryState,
    /// The operation of its capture, for `GET /v1/operations/{operation_id}`.
    pub operation_id: Option<Uuid>,
    /// The status of that operation. A failed or cancelled capture can be requested again.
    pub operation_status: Option<OperationStatus>,
    /// Whether the item that the capture led to was deleted from the library.
    pub item_removed: bool,
    /// The item of the library that the capture led to.
    pub analysis_id: Option<Uuid>,
}

/// A bounded page of entries, the newest first.
#[derive(Debug, serde::Serialize, schemars::JsonSchema)]
pub struct FeedEntryPage {
    /// The entries of this page.
    pub items: Vec<FeedEntry>,
    /// The cursor of the next page, or null at the end.
    pub next_cursor: Option<String>,
}

/// The capture of an entry.
#[derive(Debug, serde::Serialize, schemars::JsonSchema)]
pub struct FeedEntryCapture {
    /// The operation, for `GET /v1/operations/{operation_id}`.
    pub operation_id: Uuid,
    /// Its status now: `accepted` for a new one.
    pub status: OperationStatus,
}

/// The bounds of a page of subscriptions.
#[derive(Debug, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PageParams {
    limit: Option<u32>,
    offset: Option<u64>,
}

/// The filter and the bounds of a page of entries.
#[derive(Debug, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EntryParams {
    state: Option<FeedEntryState>,
    limit: Option<u32>,
    cursor: Option<Uuid>,
}

/// The routes of this module, for the table of the crate.
pub(crate) fn endpoints() -> Vec<Endpoint> {
    vec![
        Endpoint {
            doc: feeds_docs::LIST_DOC,
            handler: get(list),
        },
        Endpoint {
            doc: feeds_docs::ADD_DOC,
            handler: post(add),
        },
        Endpoint {
            doc: feeds_docs::IMPORT_DOC,
            handler: post(import),
        },
        Endpoint {
            doc: feeds_docs::READ_DOC,
            handler: get(read),
        },
        Endpoint {
            doc: feeds_docs::CHANGE_DOC,
            handler: axum::routing::patch(change),
        },
        Endpoint {
            doc: feeds_docs::REMOVE_DOC,
            handler: axum::routing::delete(remove),
        },
        Endpoint {
            doc: feeds_docs::ENTRIES_DOC,
            handler: get(entries),
        },
        Endpoint {
            doc: feeds_docs::CAPTURE_DOC,
            handler: post(capture),
        },
    ]
}

/// The payload types of these routes.
pub(crate) fn register(generator: &mut schemars::SchemaGenerator) {
    generator.subschema_for::<FeedPage>();
    generator.subschema_for::<AddFeed>();
    generator.subschema_for::<FeedImport>();
    generator.subschema_for::<ChangeFeed>();
    generator.subschema_for::<FeedEntryPage>();
    generator.subschema_for::<FeedEntryCapture>();
}

async fn list(
    State(state): State<Arc<ApiState>>,
    principal: Principal,
    params: Result<Query<PageParams>, QueryRejection>,
) -> Response {
    let page = async {
        let Query(params) = params.map_err(|_| FailureKind::InvalidRequest)?;
        let limit = bounded(params.limit)?;
        let offset = params.offset.unwrap_or(0);
        let start = i64::try_from(offset).map_err(|_| FailureKind::InvalidRequest)?;
        let now = jiff::Timestamp::now();
        let pool = state.database.pool();
        let page = platform_feeds::list(pool, principal.user_id, limit, start, now)
            .await
            .map_err(|error| failure(&error))?;
        Ok(FeedPage {
            items: page.feeds.into_iter().map(Feed::from).collect(),
            limit,
            offset,
            has_more: page.has_more,
            captures_today: page.captures_today,
            daily_captures: state.feeds_daily_captures,
        })
    };
    answer(StatusCode::OK, page.await)
}

async fn add(
    State(state): State<Arc<ApiState>>,
    principal: Principal,
    body: Result<Json<AddFeed>, JsonRejection>,
) -> Response {
    let added = async {
        let Json(body) = body.map_err(|_| FailureKind::InvalidRequest)?;
        let capture_newest = body.capture_newest.unwrap_or(0);
        let new = NewFeed {
            address: platform_feeds::normalize_address(&body.address)
                .ok_or(FailureKind::InvalidRequest)?,
            capture_newest: (0..=platform_feeds::MAX_CAPTURE_NEWEST)
                .contains(&capture_newest)
                .then_some(capture_newest)
                .ok_or(FailureKind::InvalidRequest)?,
        };
        if state.feed_reader.is_none() {
            return Err(FailureKind::UpstreamUnavailable);
        }
        let now = jiff::Timestamp::now();
        platform_feeds::add(state.database.pool(), principal.user_id, &new, now)
            .await
            .map_err(|error| failure(&error))
    };
    match added.await {
        Ok(Added::New(feed)) => answer(StatusCode::CREATED, Ok(Feed::from(feed))),
        Ok(Added::Existing(feed)) => answer(StatusCode::OK, Ok(Feed::from(feed))),
        Err(kind) => platform_http::reject(kind),
    }
}

async fn import(
    State(state): State<Arc<ApiState>>,
    principal: Principal,
    document: axum::body::Bytes,
) -> Response {
    let imported = async {
        let addresses =
            platform_feeds::addresses(&document).map_err(|_| FailureKind::InvalidRequest)?;
        if state.feed_reader.is_none() {
            return Err(FailureKind::UpstreamUnavailable);
        }
        let (pool, now) = (state.database.pool(), jiff::Timestamp::now());
        platform_feeds::import(pool, principal.user_id, &addresses, now)
            .await
            .map(|imported| FeedImport {
                added: imported.added,
                existing: imported.existing,
                refused: imported.refused,
                over_limit: imported.over_limit,
            })
            .map_err(|error| failure(&error))
    };
    answer(StatusCode::OK, imported.await)
}

async fn read(State(state): State<Arc<ApiState>>, principal: Principal, path: Id) -> Response {
    let feed = async {
        let Path(feed_id) = path.map_err(|_| FailureKind::InvalidRequest)?;
        platform_feeds::find(
            state.database.pool(),
            principal.user_id,
            feed_id,
            jiff::Timestamp::now(),
        )
        .await
        .map_err(|error| failure(&error))?
        .map(Feed::from)
        .ok_or(FailureKind::NotFound)
    };
    answer(StatusCode::OK, feed.await)
}

async fn change(
    State(state): State<Arc<ApiState>>,
    principal: Principal,
    path: Id,
    body: Result<Json<ChangeFeed>, JsonRejection>,
) -> Response {
    let feed = async {
        let Path(feed_id) = path.map_err(|_| FailureKind::InvalidRequest)?;
        let Json(body) = body.map_err(|_| FailureKind::InvalidRequest)?;
        let change = Change {
            title: body.title.as_deref().map(own_title).transpose()?,
            feed_url: body.feed_url,
            daily_captures: match body.daily_captures {
                Some(count) if !(1..=platform_feeds::MAX_FEED_CAPTURES).contains(&count) => {
                    return Err(FailureKind::InvalidRequest);
                }
                other => other,
            },
            paused: body.paused,
        };
        let (pool, now) = (state.database.pool(), jiff::Timestamp::now());
        platform_feeds::change(pool, principal.user_id, feed_id, &change, now)
            .await
            .map_err(|error| failure(&error))?
            .map(Feed::from)
            .ok_or(FailureKind::NotFound)
    };
    answer(StatusCode::OK, feed.await)
}

async fn remove(State(state): State<Arc<ApiState>>, principal: Principal, path: Id) -> Response {
    let Ok(Path(feed_id)) = path else {
        return platform_http::reject(FailureKind::InvalidRequest);
    };
    match platform_feeds::remove(state.database.pool(), principal.user_id, feed_id).await {
        Ok(true) => no_store(StatusCode::NO_CONTENT.into_response()),
        Ok(false) => platform_http::reject(FailureKind::NotFound),
        Err(error) => platform_http::reject(failure(&error)),
    }
}

async fn entries(
    State(state): State<Arc<ApiState>>,
    principal: Principal,
    path: Id,
    params: Result<Query<EntryParams>, QueryRejection>,
) -> Response {
    let page = async {
        let Path(feed_id) = path.map_err(|_| FailureKind::InvalidRequest)?;
        let Query(params) = params.map_err(|_| FailureKind::InvalidRequest)?;
        let limit = bounded(params.limit)?;
        let mut entries = platform_feeds::list_entries(
            state.database.pool(),
            principal.user_id,
            feed_id,
            params.state.map(Into::into),
            params.cursor,
            // One more than the page, to see whether there is another.
            i64::from(limit) + 1,
        )
        .await
        .map_err(|error| failure(&error))?
        .ok_or(FailureKind::NotFound)?;
        let limit = usize::try_from(limit).unwrap_or(usize::MAX);
        let has_more = entries.len() > limit;
        entries.truncate(limit);
        Ok(FeedEntryPage {
            next_cursor: entries
                .last()
                .filter(|_| has_more)
                .map(|last| last.entry_id.to_string()),
            items: entries.into_iter().map(FeedEntry::from).collect(),
        })
    };
    answer(StatusCode::OK, page.await)
}

async fn capture(
    State(state): State<Arc<ApiState>>,
    principal: Principal,
    context: Option<axum::Extension<platform_http::RequestContext>>,
    path: Pair,
) -> Response {
    let captured = async {
        let Path((feed_id, entry_id)) = path.map_err(|_| FailureKind::InvalidRequest)?;
        platform_feeds::capture_by_hand(
            state.database.pool(),
            principal.user_id,
            principal.session_id,
            feed_id,
            entry_id,
            &correlation_of(context),
            jiff::Timestamp::now(),
        )
        .await
        .map_err(|error| failure(&error))?
        .map(|captured| FeedEntryCapture {
            operation_id: captured.operation_id,
            status: captured.status,
        })
        .ok_or(FailureKind::NotFound)
    };
    answer(StatusCode::ACCEPTED, captured.await)
}

fn bounded(limit: Option<u32>) -> Result<u32, FailureKind> {
    let limit = limit.unwrap_or(DEFAULT_LIMIT);
    (1..=MAX_LIMIT)
        .contains(&limit)
        .then_some(limit)
        .ok_or(FailureKind::InvalidRequest)
}

fn own_title(raw: &str) -> Result<String, FailureKind> {
    let title = raw.trim();
    if title.chars().any(char::is_control)
        || title.chars().count() > platform_feeds::MAX_TITLE_CHARS
    {
        return Err(FailureKind::InvalidRequest);
    }
    Ok(title.to_owned())
}

fn failure(error: &FeedError) -> FailureKind {
    match error {
        FeedError::TooMany => return FailureKind::FeedLimitReached,
        FeedError::NoCandidate => return FailureKind::InvalidRequest,
        _ => {}
    }
    tracing::error!(%error, "the feeds of a user could not be read or changed");
    FailureKind::RequestTimeout
}

fn answer<T: serde::Serialize>(status: StatusCode, result: Result<T, FailureKind>) -> Response {
    match result {
        Ok(body) => no_store((status, Json(body)).into_response()),
        Err(kind) => platform_http::reject(kind),
    }
}

impl From<FeedEntryState> for EntryState {
    fn from(state: FeedEntryState) -> Self {
        match state {
            FeedEntryState::Known => Self::Known,
            FeedEntryState::Waiting => Self::Waiting,
            FeedEntryState::Skipped => Self::Skipped,
            FeedEntryState::Captured => Self::Captured,
        }
    }
}

impl From<platform_feeds::Feed> for Feed {
    fn from(feed: platform_feeds::Feed) -> Self {
        use platform_feeds::PausedReason;
        let (state, paused_reason) = match feed.state {
            platform_feeds::FeedState::Pending => (FeedState::Pending, None),
            platform_feeds::FeedState::Choosing => (FeedState::Choosing, None),
            platform_feeds::FeedState::Active => (FeedState::Active, None),
            platform_feeds::FeedState::Failing => (FeedState::Failing, None),
            platform_feeds::FeedState::Paused(reason) => (
                FeedState::Paused,
                Some(match reason {
                    PausedReason::User => FeedPausedReason::User,
                    PausedReason::NoFeed => FeedPausedReason::NoFeed,
                    PausedReason::Gone => FeedPausedReason::Gone,
                    PausedReason::Failing => FeedPausedReason::Failing,
                    PausedReason::Duplicate => FeedPausedReason::Duplicate,
                }),
            ),
        };
        Self {
            feed_id: feed.feed_id,
            address: feed.address,
            feed_url: feed.feed_url,
            site_url: feed.site_url,
            title: feed.title,
            candidates: feed
                .candidates
                .into_iter()
                .map(|one| FeedCandidate {
                    url: one.url,
                    title: one.title,
                    format: one.format,
                })
                .collect(),
            daily_captures: feed.daily_captures,
            captures_today: feed.captures_today,
            state,
            paused_reason,
            // The table admits only words of this enum.
            last_error: feed
                .last_error
                .and_then(|word| serde_json::from_value(serde_json::Value::String(word)).ok()),
            added_at: WireTimestamp::from_jiff(feed.added_at),
            last_read_at: feed.last_read_at.map(WireTimestamp::from_jiff),
            next_read_at: feed.next_read_at.map(WireTimestamp::from_jiff),
            waiting_entries: feed.waiting_entries,
        }
    }
}

impl From<platform_feeds::Entry> for FeedEntry {
    fn from(entry: platform_feeds::Entry) -> Self {
        Self {
            entry_id: entry.entry_id,
            title: entry.title,
            url: entry.url,
            published_at: entry.published_at.map(WireTimestamp::from_jiff),
            first_seen_at: WireTimestamp::from_jiff(entry.first_seen_at),
            state: match entry.state {
                EntryState::Known => FeedEntryState::Known,
                EntryState::Waiting => FeedEntryState::Waiting,
                EntryState::Skipped => FeedEntryState::Skipped,
                EntryState::Captured => FeedEntryState::Captured,
            },
            operation_id: entry.operation_id,
            operation_status: entry.operation_status,
            item_removed: entry.item_removed,
            analysis_id: entry.analysis_id,
        }
    }
}
