//! The captures without a further step, and what a day has room for.

use jiff::{SignedDuration, Timestamp};
use platform_operations::library_deletions;
use sqlx::{PgConnection, PgPool, Row as _};
use uuid::Uuid;

use crate::capture::{Request, capture};
use crate::{FeedError, FeedReader, lock_owner, to_offset};

/// The captures of one user from feeds that may run at a time.
///
/// When the model budget is used up, each capture that runs gets its analysis on a later day, and
/// Knowledge tells the user about each such analysis. So this is also the most messages of that kind.
const MAX_RUNNING: i64 = 3;
/// How long an entry waits for its turn.
const LONGEST_WAIT: SignedDuration = SignedDuration::from_hours(7 * 24);
/// The warning of a capture whose analysis comes later.
pub(crate) const DEFERRED: &str = "knowledge.analysis.deferred";

/// Capture entries that wait, the newest first, as far as the bounds allow. It returns how many captures
/// it began. A page that the user deleted from the library is skipped, and `reader` knows those pages.
///
/// # Errors
///
/// [`FeedError`] if a row cannot be read or written. What was captured before the error stays.
pub async fn capture_waiting(
    pool: &PgPool,
    reader: &impl FeedReader,
    daily_captures: i32,
    now: Timestamp,
) -> Result<usize, FeedError> {
    let owners: Vec<Uuid> = sqlx::query_scalar(
        "select distinct f.owner_user_id
           from platform_ingest.feed_entries e
           join platform_ingest.feeds f using (feed_id)
           join identity.users u on u.user_id = f.owner_user_id
          where e.state = 'waiting' and f.paused_reason is distinct from 'user'
            and u.status = 'active'",
    )
    .fetch_all(pool)
    .await?;
    let mut captured = 0;
    for owner in owners {
        while let Some(new) = capture_next(pool, reader, owner, daily_captures, now).await? {
            captured += usize::from(new);
        }
    }
    Ok(captured)
}

/// Capture the next entry of `owner`. `None` when nothing waits, a bound is reached or nobody can say
/// whether the user deleted the page. `Some(false)` when the entry took the operation that captured its
/// page already, or when the user deleted the page and the entry is skipped.
async fn capture_next(
    pool: &PgPool,
    reader: &impl FeedReader,
    owner: Uuid,
    daily_captures: i32,
    now: Timestamp,
) -> Result<Option<bool>, FeedError> {
    let mut connection = pool.acquire().await?;
    let Some(next) = next_entry(&mut connection, owner, daily_captures, now).await? else {
        return Ok(None);
    };
    drop(connection);
    // Outside a transaction, because another service answers.
    let Some(removed) = reader.is_removed(owner, &next.url).await else {
        return Ok(None);
    };
    let mut transaction = pool.begin().await?;
    lock_owner(&mut transaction, owner).await?;
    if removed {
        sqlx::query(
            "update platform_ingest.feed_entries set state = 'skipped'
              where entry_id = $1 and state = 'waiting'",
        )
        .bind(next.entry_id)
        .execute(&mut *transaction)
        .await?;
        transaction.commit().await?;
        return Ok(Some(false));
    }
    // What changed since the question: a deletion, a click or a pause.
    let Some(entry) = next_entry(&mut transaction, owner, daily_captures, now)
        .await?
        .filter(|entry| entry.entry_id == next.entry_id)
    else {
        return Ok(None);
    };
    let today = to_offset(now).date();
    let captured = capture(
        &mut transaction,
        &Request {
            owner,
            session: None,
            entry_id: entry.entry_id,
            url: &entry.url,
            previous: None,
            correlation: &platform_telemetry::correlation::mint_correlation().to_string(),
        },
        now,
    )
    .await?;
    if captured.new {
        sqlx::query(
            "update platform_ingest.feeds
                set captures_count = case when captures_day = $2 then captures_count + 1 else 1 end,
                    captures_day = $2
              where feed_id = $1",
        )
        .bind(entry.feed_id)
        .bind(today)
        .execute(&mut *transaction)
        .await?;
        sqlx::query(
            "insert into platform_ingest.feed_usage as u (owner_user_id, day, captures)
             values ($1, $2, 1)
             on conflict (owner_user_id) do update
                set captures = case when u.day = excluded.day then u.captures + 1 else 1 end,
                    day = excluded.day",
        )
        .bind(owner)
        .bind(today)
        .execute(&mut *transaction)
        .await?;
    }
    transaction.commit().await?;
    Ok(Some(captured.new))
}

/// An entry whose turn it is.
struct Next {
    entry_id: Uuid,
    feed_id: Uuid,
    url: String,
}

/// The entry of `owner` that may be captured now. `None` also while a deletion of the user is open: the
/// answer about a page can change with it.
async fn next_entry(
    connection: &mut PgConnection,
    owner: Uuid,
    daily_captures: i32,
    now: Timestamp,
) -> Result<Option<Next>, FeedError> {
    if !has_room(connection, owner, daily_captures, now).await?
        || library_deletions::holds_captures(connection, owner, now, now).await?
    {
        return Ok(None);
    }
    let entry = sqlx::query(
        "select e.entry_id, e.url, f.feed_id
           from platform_ingest.feed_entries e join platform_ingest.feeds f using (feed_id)
          where f.owner_user_id = $1 and e.state = 'waiting'
            and f.paused_reason is distinct from 'user'
            and (f.captures_day is distinct from $2 or f.captures_count < f.daily_captures)
          order by e.entry_id desc limit 1",
    )
    .bind(owner)
    .bind(to_offset(now).date())
    .fetch_optional(connection)
    .await?;
    entry
        .map(|entry| {
            Ok(Next {
                entry_id: entry.try_get("entry_id")?,
                feed_id: entry.try_get("feed_id")?,
                url: entry.try_get("url")?,
            })
        })
        .transpose()
}

/// Whether one more capture may begin: the day has room, not too many run, and the last capture of the
/// user that ended today got its analysis. A deferred one shows that the model budget is used up.
async fn has_room(
    connection: &mut PgConnection,
    owner: Uuid,
    daily_captures: i32,
    now: Timestamp,
) -> Result<bool, FeedError> {
    let day = to_offset(now).date();
    let row = sqlx::query(
        "select coalesce((select captures from platform_ingest.feed_usage
                           where owner_user_id = $1 and day = $2), 0) < $3 as day_has_room,
                (select count(*) from operations.operations
                  where owner_user_id = $1 and from_feed and terminated_at is null) < $4
                    as few_run,
                coalesce((select exists (select from operations.operation_errors w
                                          where w.operation_id = o.operation_id
                                            and w.severity = 'warning' and w.code = $5)
                            from operations.operations o
                           where o.owner_user_id = $1 and o.kind = 'content.capture.submit'
                             and o.terminated_at >= $6
                             -- A capture ends within a day, so the index on the owner is enough.
                             and o.accepted_at >= $6 - interval '2 days'
                           order by o.terminated_at desc limit 1), false) as deferred",
    )
    .bind(owner)
    .bind(day)
    .bind(daily_captures)
    .bind(MAX_RUNNING)
    .bind(DEFERRED)
    .bind(day.midnight().assume_utc())
    .fetch_one(connection)
    .await?;
    Ok(row.try_get("day_has_room")? && row.try_get("few_run")? && !row.try_get("deferred")?)
}

/// What [`sweep`] changed.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Swept {
    /// Entries that waited too long.
    pub skipped: u64,
    /// Subscriptions of deleted users.
    pub removed: u64,
}

/// Give up the entries that waited too long, and forget the feeds of deleted users.
///
/// # Errors
///
/// [`FeedError::Persistence`] if the database does not answer.
pub async fn sweep(pool: &PgPool, now: Timestamp) -> Result<Swept, FeedError> {
    let skipped = sqlx::query(
        "update platform_ingest.feed_entries set state = 'skipped'
          where state = 'waiting' and first_seen_at < $1",
    )
    .bind(to_offset(now.saturating_sub(LONGEST_WAIT)?))
    .execute(pool)
    .await?
    .rows_affected();
    let removed = sqlx::query(
        "delete from platform_ingest.feeds
          where owner_user_id in (select user_id from identity.users where status = 'deleted')",
    )
    .execute(pool)
    .await?
    .rows_affected();
    for forgotten in [
        "delete from platform_ingest.feed_usage
          where owner_user_id in (select user_id from identity.users where status = 'deleted')",
        "delete from platform_ingest.feed_news
          where owner_user_id in (select user_id from identity.users where status = 'deleted')",
    ] {
        sqlx::query(forgotten).execute(pool).await?;
    }
    Ok(Swept { skipped, removed })
}
