//! The subscriptions themselves: add, list, change and remove.

use std::collections::HashSet;

use platform_core::address;
use sqlx::types::Json;
use sqlx::{PgConnection, PgPool, Row as _, postgres::PgRow};
use uuid::Uuid;

use crate::{DEFAULT_FEED_CAPTURES, FeedError, MAX_FEEDS, from_offset, lock_owner, to_offset};

/// Why a feed is not read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PausedReason {
    /// The user paused it.
    User,
    /// The first read found no feed that Platform can read.
    NoFeed,
    /// The site says that the feed is gone for good.
    Gone,
    /// Every read failed for weeks.
    Failing,
    /// The user has the same feed through another address.
    Duplicate,
}

impl PausedReason {
    fn parse(word: &str) -> Result<Self, FeedError> {
        match word {
            "user" => Ok(Self::User),
            "no_feed" => Ok(Self::NoFeed),
            "gone" => Ok(Self::Gone),
            "failing" => Ok(Self::Failing),
            "duplicate" => Ok(Self::Duplicate),
            other => Err(crate::unknown(other)),
        }
    }
}

/// How a subscription is doing. It follows from the stored facts and is not stored itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FeedState {
    /// The first read has not ended yet.
    Pending,
    /// The address names several feeds, and the user has not chosen one.
    Choosing,
    /// The last read ended well.
    Active,
    /// The last read failed, and Platform tries again.
    Failing,
    /// Platform does not read the feed.
    Paused(PausedReason),
}

/// One of the feeds that a site names.
#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
pub struct Candidate {
    /// The address of the feed.
    pub url: String,
    /// The title that the site gives it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// The format that the site names: `rss`, `atom`, `rdf` or `json`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub format: Option<String>,
}

/// One subscription.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Feed {
    /// Its identity.
    pub feed_id: Uuid,
    /// The address that the user added.
    pub address: String,
    /// The feed that was found there, or that the user chose.
    pub feed_url: Option<String>,
    /// The site of the feed.
    pub site_url: Option<String>,
    /// The title that the user chose, or else the one of the feed.
    pub title: Option<String>,
    /// The feeds to choose from, empty unless the state is [`FeedState::Choosing`].
    pub candidates: Vec<Candidate>,
    /// The most automatic captures on a UTC day.
    pub daily_captures: i16,
    /// The automatic captures of this feed on the current UTC day.
    pub captures_today: i32,
    /// How it is doing.
    pub state: FeedState,
    /// The class of the last failure, until a read ends well.
    pub last_error: Option<String>,
    /// When the user added it.
    pub added_at: jiff::Timestamp,
    /// The last read that ended well.
    pub last_read_at: Option<jiff::Timestamp>,
    /// The next read, absent while Platform does not read the feed.
    pub next_read_at: Option<jiff::Timestamp>,
    /// The entries that wait for their turn.
    pub waiting_entries: i64,
}

/// What a user adds. The address went through [`normalize_address`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewFeed {
    /// The address of a feed or a site.
    pub address: String,
    /// How many of the entries that are there already the first read may capture.
    pub capture_newest: i16,
}

/// The answer to [`add`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Added {
    /// A new subscription.
    New(Feed),
    /// The user has this address already, and nothing changed.
    Existing(Feed),
}

/// What a user changes. An absent member stays as it is.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Change {
    /// A title of the user, or an empty text for the title of the feed.
    pub title: Option<String>,
    /// The choice between the candidates.
    pub feed_url: Option<String>,
    /// The most automatic captures on a UTC day.
    pub daily_captures: Option<i16>,
    /// Pause or resume.
    pub paused: Option<bool>,
}

/// One page of [`list`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FeedPage {
    /// The subscriptions, the newest first.
    pub feeds: Vec<Feed>,
    /// Whether at least one more exists.
    pub has_more: bool,
    /// The automatic captures of all feeds on the current UTC day.
    pub captures_today: i32,
}

/// The address as Platform stores it, or `None` when it is no web address.
///
/// People type `example.org`, so an address without a scheme gets `https`. A fragment says nothing to a
/// server. An address with a user name or a password is refused, because every list would show it, and one
/// with a port other than 80 and 443, because the reader opens no other.
#[must_use]
pub fn normalize_address(raw: &str) -> Option<String> {
    let raw = raw.trim();
    let mut url = match url::Url::parse(raw) {
        Ok(url) if url.has_host() => url,
        // `example.org:8080/feed` parses as a scheme without a host.
        _ if !raw.is_empty() && !raw.contains("://") => {
            url::Url::parse(&format!("https://{raw}")).ok()?
        }
        _ => return None,
    };
    if !url.username().is_empty()
        || url.password().is_some()
        || !matches!(url.port_or_known_default(), Some(80 | 443))
    {
        return None;
    }
    url.set_fragment(None);
    let address = String::from(url);
    address::is_capturable(&address).then_some(address)
}

/// Subscribe `owner` to a feed. The first read is due at once.
///
/// # Errors
///
/// [`FeedError::TooMany`] when the user has [`MAX_FEEDS`] already, [`FeedError::Persistence`] if the
/// database does not answer.
pub async fn add(
    pool: &PgPool,
    owner: Uuid,
    new: &NewFeed,
    now: jiff::Timestamp,
) -> Result<Added, FeedError> {
    let mut transaction = pool.begin().await?;
    lock_owner(&mut transaction, owner).await?;
    let existing: Option<Uuid> = sqlx::query_scalar(
        "select feed_id from platform_ingest.feeds
          where owner_user_id = $1 and (address = $2 or feed_url = $2)
          order by address = $2 desc limit 1",
    )
    .bind(owner)
    .bind(&new.address)
    .fetch_optional(&mut *transaction)
    .await?;
    if let Some(feed_id) = existing {
        let feed = find(&mut *transaction, owner, feed_id, now).await?;
        return feed
            .map(Added::Existing)
            .ok_or_else(|| sqlx::Error::RowNotFound.into());
    }
    let count: i64 =
        sqlx::query_scalar("select count(*) from platform_ingest.feeds where owner_user_id = $1")
            .bind(owner)
            .fetch_one(&mut *transaction)
            .await?;
    if count >= MAX_FEEDS {
        return Err(FeedError::TooMany);
    }
    let feed_id = insert(
        &mut transaction,
        owner,
        &new.address,
        new.capture_newest,
        now,
    )
    .await?;
    let feed = find(&mut *transaction, owner, feed_id, now)
        .await?
        .ok_or(sqlx::Error::RowNotFound)?;
    transaction.commit().await?;
    Ok(Added::New(feed))
}

/// Store a new subscription. The caller has the lock of `owner`, and checked the address and the limit.
pub(crate) async fn insert(
    connection: &mut PgConnection,
    owner: Uuid,
    address: &str,
    capture_newest: i16,
    now: jiff::Timestamp,
) -> Result<Uuid, FeedError> {
    let feed_id = Uuid::now_v7();
    sqlx::query(
        "insert into platform_ingest.feeds
             (feed_id, owner_user_id, address, daily_captures, capture_newest, next_read_at, created_at)
         values ($1, $2, $3, $4, $5, $6, $6)",
    )
    .bind(feed_id)
    .bind(owner)
    .bind(address)
    .bind(DEFAULT_FEED_CAPTURES)
    .bind(capture_newest)
    .bind(to_offset(now))
    .execute(connection)
    .await?;
    Ok(feed_id)
}

/// How many subscriptions `owner` has, and every address that leads to one of them.
pub(crate) async fn known_addresses(
    connection: &mut PgConnection,
    owner: Uuid,
) -> Result<(i64, HashSet<String>), FeedError> {
    let rows: Vec<(String, Option<String>)> = sqlx::query_as(
        "select address, feed_url from platform_ingest.feeds where owner_user_id = $1",
    )
    .bind(owner)
    .fetch_all(connection)
    .await?;
    let count = i64::try_from(rows.len()).unwrap_or(i64::MAX);
    let known = rows
        .into_iter()
        .flat_map(|(address, feed_url)| [Some(address), feed_url])
        .flatten()
        .collect();
    Ok((count, known))
}

/// Read one subscription of `owner`.
///
/// # Errors
///
/// [`FeedError::Persistence`] if the database does not answer.
pub async fn find(
    executor: impl sqlx::PgExecutor<'_>,
    owner: Uuid,
    feed_id: Uuid,
    now: jiff::Timestamp,
) -> Result<Option<Feed>, FeedError> {
    sqlx::query(
        "select f.*, (select count(*) from platform_ingest.feed_entries e
                       where e.feed_id = f.feed_id and e.state = 'waiting') as waiting
           from platform_ingest.feeds f
          where f.owner_user_id = $1 and f.feed_id = $2",
    )
    .bind(owner)
    .bind(feed_id)
    .fetch_optional(executor)
    .await?
    .as_ref()
    .map(|row| from_row(row, now))
    .transpose()
}

/// Read a page of the subscriptions of `owner`.
///
/// # Errors
///
/// [`FeedError::Persistence`] if the database does not answer.
pub async fn list(
    pool: &PgPool,
    owner: Uuid,
    limit: u32,
    offset: i64,
    now: jiff::Timestamp,
) -> Result<FeedPage, FeedError> {
    let rows = sqlx::query(
        "select f.*, (select count(*) from platform_ingest.feed_entries e
                       where e.feed_id = f.feed_id and e.state = 'waiting') as waiting
           from platform_ingest.feeds f
          where f.owner_user_id = $1
          order by f.created_at desc, f.feed_id desc limit $2 offset $3",
    )
    .bind(owner)
    .bind(i64::from(limit) + 1)
    .bind(offset)
    .fetch_all(pool)
    .await?;
    let captures_today: Option<i32> = sqlx::query_scalar(
        "select captures from platform_ingest.feed_usage where owner_user_id = $1 and day = $2",
    )
    .bind(owner)
    .bind(to_offset(now).date())
    .fetch_optional(pool)
    .await?;
    let limit = usize::try_from(limit).unwrap_or(usize::MAX);
    Ok(FeedPage {
        has_more: rows.len() > limit,
        feeds: rows
            .iter()
            .take(limit)
            .map(|row| from_row(row, now))
            .collect::<Result<_, _>>()?,
        captures_today: captures_today.unwrap_or(0),
    })
}

/// Change a subscription of `owner`. `None` when the user has no such subscription.
///
/// The end of a pause of the user keeps the time of the next read, so a pause and a resume ask the site
/// no sooner. After a pause that Platform set, the feed is due at once and its failures are forgotten.
///
/// # Errors
///
/// [`FeedError::NoCandidate`] when the chosen feed is not one of the candidates, and
/// [`FeedError::Persistence`] if the database does not answer.
pub async fn change(
    pool: &PgPool,
    owner: Uuid,
    feed_id: Uuid,
    change: &Change,
    now: jiff::Timestamp,
) -> Result<Option<Feed>, FeedError> {
    let mut transaction = pool.begin().await?;
    lock_owner(&mut transaction, owner).await?;
    if let Some(feed_url) = &change.feed_url
        && !choose(&mut transaction, owner, feed_id, feed_url, now).await?
    {
        return Ok(None);
    }
    let changed = sqlx::query(
        "update platform_ingest.feeds
            set own_title = case when $3::text is null then own_title else nullif($3, '') end,
                daily_captures = coalesce($4, daily_captures),
                paused_reason = case when $5 then 'user' when $5 = false then null
                                     else paused_reason end,
                next_read_at = case when $5 = false and paused_reason <> 'user' then $6
                                    else next_read_at end,
                failure_count = case when $5 = false and paused_reason <> 'user' then 0
                                     else failure_count end,
                failing_since = case when $5 = false and paused_reason <> 'user' then null
                                     else failing_since end,
                last_error = case when $5 = false and paused_reason <> 'user' then null
                                  else last_error end
          where owner_user_id = $1 and feed_id = $2",
    )
    .bind(owner)
    .bind(feed_id)
    .bind(change.title.as_deref())
    .bind(change.daily_captures)
    .bind(change.paused)
    .bind(to_offset(now))
    .execute(&mut *transaction)
    .await?;
    if changed.rows_affected() == 0 {
        return Ok(None);
    }
    let feed = find(&mut *transaction, owner, feed_id, now).await?;
    transaction.commit().await?;
    Ok(feed)
}

/// Take one of the candidates of the feed. It is due at once, or paused when the user has it already.
/// `false` when the user has no such subscription.
async fn choose(
    connection: &mut PgConnection,
    owner: Uuid,
    feed_id: Uuid,
    feed_url: &str,
    now: jiff::Timestamp,
) -> Result<bool, FeedError> {
    let Some(feed) = find(&mut *connection, owner, feed_id, now).await? else {
        return Ok(false);
    };
    // A repeat of the choice.
    if feed.feed_url.as_deref() == Some(feed_url) {
        return Ok(true);
    }
    if !feed.candidates.iter().any(|one| one.url == feed_url) {
        return Err(FeedError::NoCandidate);
    }
    sqlx::query(
        "with other as (select exists (select from platform_ingest.feeds
                                        where owner_user_id = $1 and feed_id <> $2
                                          and (feed_url = $3 or address = $3)) as has_it)
         update platform_ingest.feeds
            set feed_url = case when has_it then null else $3 end,
                paused_reason = case when has_it then 'duplicate' end,
                candidates = null, next_read_at = $4
           from other where feed_id = $2",
    )
    .bind(owner)
    .bind(feed_id)
    .bind(feed_url)
    .bind(to_offset(now))
    .execute(connection)
    .await?;
    Ok(true)
}

/// End a subscription of `owner` and forget its entries. Its captures stay. `false` when the user has no
/// such subscription.
///
/// # Errors
///
/// [`FeedError::Persistence`] if the database does not answer.
pub async fn remove(pool: &PgPool, owner: Uuid, feed_id: Uuid) -> Result<bool, FeedError> {
    let removed =
        sqlx::query("delete from platform_ingest.feeds where owner_user_id = $1 and feed_id = $2")
            .bind(owner)
            .bind(feed_id)
            .execute(pool)
            .await?;
    Ok(removed.rows_affected() > 0)
}

fn from_row(row: &PgRow, now: jiff::Timestamp) -> Result<Feed, FeedError> {
    let captures_day: Option<time::Date> = row.try_get("captures_day")?;
    let paused: Option<String> = row.try_get("paused_reason")?;
    let failures: i32 = row.try_get("failure_count")?;
    let last_read_at: Option<time::OffsetDateTime> = row.try_get("last_read_at")?;
    let state = match paused {
        Some(reason) if reason == "choosing" => FeedState::Choosing,
        Some(reason) => FeedState::Paused(PausedReason::parse(&reason)?),
        None if failures > 0 => FeedState::Failing,
        None if last_read_at.is_none() => FeedState::Pending,
        None => FeedState::Active,
    };
    let own_title: Option<String> = row.try_get("own_title")?;
    Ok(Feed {
        feed_id: row.try_get("feed_id")?,
        address: row.try_get("address")?,
        feed_url: row.try_get("feed_url")?,
        site_url: row.try_get("site_url")?,
        title: match own_title {
            Some(title) => Some(title),
            None => row.try_get("title")?,
        },
        candidates: match state {
            FeedState::Choosing => row.try_get::<Json<_>, _>("candidates")?.0,
            _ => Vec::new(),
        },
        daily_captures: row.try_get("daily_captures")?,
        captures_today: if captures_day == Some(to_offset(now).date()) {
            row.try_get("captures_count")?
        } else {
            0
        },
        state,
        last_error: row.try_get("last_error")?,
        added_at: from_offset(row.try_get("created_at")?),
        last_read_at: last_read_at.map(from_offset),
        next_read_at: match state {
            FeedState::Paused(_) | FeedState::Choosing => None,
            _ => Some(from_offset(row.try_get("next_read_at")?)),
        },
        waiting_entries: row.try_get("waiting")?,
    })
}

#[cfg(test)]
mod tests {
    use super::normalize_address;

    #[test]
    fn an_address_is_stored_in_one_spelling() {
        for (raw, stored) in [
            ("example.org", Some("https://example.org/")),
            ("example.org:443/feed", Some("https://example.org/feed")),
            ("http://example.org:443/", Some("http://example.org:443/")),
            ("example.org:8080/feed", None),
            (
                "HTTP://Example.org/a?b=c#d",
                Some("http://example.org/a?b=c"),
            ),
            ("feed://example.org/rss", None),
            ("mailto:someone@example.org", None),
            ("https://someone@example.org/", None),
            ("   ", None),
        ] {
            assert_eq!(normalize_address(raw).as_deref(), stored, "{raw}");
        }
    }
}
