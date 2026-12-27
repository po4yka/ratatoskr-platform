//! What Platform saw in a feed.

use ratatoskr_operation_contracts::OperationStatus;
use sqlx::{PgPool, Row as _, postgres::PgRow};
use uuid::Uuid;

use crate::{FeedError, from_offset};

/// What happened to an entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EntryState {
    /// It was there before the subscription.
    Known,
    /// It waits for its turn within the bounds of the day.
    Waiting,
    /// It waited too long. The user can still capture it.
    Skipped,
    /// It has an operation.
    Captured,
}

impl EntryState {
    /// The stored word.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Known => "known",
            Self::Waiting => "waiting",
            Self::Skipped => "skipped",
            Self::Captured => "captured",
        }
    }

    fn parse(word: &str) -> Result<Self, FeedError> {
        [Self::Known, Self::Waiting, Self::Skipped, Self::Captured]
            .into_iter()
            .find(|state| state.as_str() == word)
            .ok_or_else(|| crate::unknown(word))
    }
}

/// One entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    /// Its identity, and its place in the list.
    pub entry_id: Uuid,
    /// The page of the entry.
    pub url: String,
    /// Its title in the feed.
    pub title: Option<String>,
    /// When the site published it, by its own words.
    pub published_at: Option<jiff::Timestamp>,
    /// When Platform saw it first.
    pub first_seen_at: jiff::Timestamp,
    /// What happened to it.
    pub state: EntryState,
    /// The operation of its capture.
    pub operation_id: Option<Uuid>,
    /// The status of that operation, absent when the operation does not exist any more.
    pub operation_status: Option<OperationStatus>,
    /// Whether the item of the capture was deleted from the library.
    pub item_removed: bool,
    /// The analysis that the capture led to. Absent when the item was deleted.
    pub analysis_id: Option<Uuid>,
}

/// Read up to `limit` entries of a feed of `owner`, the newest first, that come after `after`. `None`
/// when the user has no such subscription.
///
/// # Errors
///
/// [`FeedError::Persistence`] if the database does not answer.
pub async fn list_entries(
    pool: &PgPool,
    owner: Uuid,
    feed_id: Uuid,
    state: Option<EntryState>,
    after: Option<Uuid>,
    limit: i64,
) -> Result<Option<Vec<Entry>>, FeedError> {
    let has_feed: bool = sqlx::query_scalar(
        "select exists (select from platform_ingest.feeds
                         where owner_user_id = $1 and feed_id = $2)",
    )
    .bind(owner)
    .bind(feed_id)
    .fetch_one(pool)
    .await?;
    if !has_feed {
        return Ok(None);
    }
    let rows = sqlx::query(
        "select e.*, o.status, o.item_removed_at is not null as item_removed,
                (select r.target from operations.operation_results r
                  where r.operation_id = o.operation_id and o.item_removed_at is null
                    and r.result_kind = 'knowledge.analysis'
                  order by r.recorded_at desc, r.result_id desc limit 1) as analysis
           from platform_ingest.feed_entries e
           left join operations.operations o on o.operation_id = e.operation_id
          where e.feed_id = $1
            and ($2::text is null or e.state = $2)
            and ($3::uuid is null or e.entry_id < $3)
          order by e.entry_id desc limit $4",
    )
    .bind(feed_id)
    .bind(state.map(EntryState::as_str))
    .bind(after)
    .bind(limit)
    .fetch_all(pool)
    .await?;
    rows.iter()
        .map(from_row)
        .collect::<Result<_, _>>()
        .map(Some)
}

fn from_row(row: &PgRow) -> Result<Entry, FeedError> {
    let published_at: Option<time::OffsetDateTime> = row.try_get("published_at")?;
    let status: Option<String> = row.try_get("status")?;
    let analysis: Option<String> = row.try_get("analysis")?;
    Ok(Entry {
        entry_id: row.try_get("entry_id")?,
        url: row.try_get("url")?,
        title: row.try_get("title")?,
        published_at: published_at.map(from_offset),
        first_seen_at: from_offset(row.try_get("first_seen_at")?),
        state: EntryState::parse(row.try_get("state")?)?,
        operation_id: row.try_get("operation_id")?,
        operation_status: status
            .map(|status| {
                platform_operations::status_from_str(&status).ok_or_else(|| crate::unknown(&status))
            })
            .transpose()?,
        item_removed: row.try_get("item_removed")?,
        analysis_id: analysis.and_then(|target| target.strip_prefix("analysis:")?.parse().ok()),
    })
}
