//! The sources that users brought back to the library and whose service did not answer yet.
//!
//! The block of the source has ended by then, so the user has no button for it any more. The loop of the
//! deletions asks the service again, for a day at most (`docs/specs/library-deletion.md`).

use jiff::{SignedDuration, Timestamp};
use platform_persistence::PersistenceError;
use sqlx::{PgPool, Row as _};

use crate::library_deletions::{Family, Item};
use crate::{OperationError, from_offset, to_offset};

/// How long a service is asked.
const LONGEST: SignedDuration = SignedDuration::from_hours(24);
/// The wait after the first try, which the request of the user makes. It doubles with each further one.
const FIRST_WAIT_SECONDS: i64 = 10;
const LONGEST_WAIT_SECONDS: i64 = 600;

/// Store that the service of `item` has to be asked. A repeat of the user starts the day again.
///
/// # Errors
///
/// [`OperationError::Persistence`] if the row cannot be written.
pub async fn record(pool: &PgPool, item: &Item) -> Result<(), OperationError> {
    sqlx::query(
        "insert into operations.library_returns as r
             (owner_user_id, family, source_id, requested_at, next_attempt_at)
         values ($1, $2, $3, $4, $4 + make_interval(secs => $5))
         on conflict (owner_user_id, family, source_id) do update
            set requested_at = excluded.requested_at, attempts = 0,
                next_attempt_at = excluded.next_attempt_at",
    )
    .bind(item.owner)
    .bind(item.family.as_str())
    .bind(item.source_id)
    .bind(to_offset(item.requested_at))
    .bind(FIRST_WAIT_SECONDS)
    .execute(pool)
    .await
    .map_err(PersistenceError::Query)?;
    Ok(())
}

/// The service answered, so nothing is left to do. A newer request of the same source stays.
///
/// # Errors
///
/// [`OperationError::Persistence`] if the statement fails.
pub async fn forget(pool: &PgPool, item: &Item) -> Result<(), OperationError> {
    sqlx::query(
        "delete from operations.library_returns
          where owner_user_id = $1 and family = $2 and source_id = $3 and requested_at <= $4",
    )
    .bind(item.owner)
    .bind(item.family.as_str())
    .bind(item.source_id)
    .bind(to_offset(item.requested_at))
    .execute(pool)
    .await
    .map_err(PersistenceError::Query)?;
    Ok(())
}

/// Take the return that is due the longest and set its next try. One that is older than a day ends here.
///
/// # Errors
///
/// [`OperationError::Persistence`] if a statement fails.
pub async fn claim(pool: &PgPool, now: Timestamp) -> Result<Option<Item>, OperationError> {
    let ended = sqlx::query("delete from operations.library_returns where requested_at <= $1")
        .bind(to_offset(
            now.saturating_sub(LONGEST).unwrap_or(Timestamp::MIN),
        ))
        .execute(pool)
        .await
        .map_err(PersistenceError::Query)?
        .rows_affected();
    if ended > 0 {
        tracing::warn!(ended, "a source came back and its service never answered");
    }
    let row = sqlx::query(
        "update operations.library_returns
            set attempts = attempts + 1,
                next_attempt_at = $1 + make_interval(
                    secs => least($2::bigint * (2::bigint << least(attempts, 16)), $3::bigint))
          where (owner_user_id, family, source_id) = (
                select owner_user_id, family, source_id from operations.library_returns
                 where next_attempt_at <= $1
                 order by next_attempt_at, source_id
                 limit 1 for update skip locked)
         returning owner_user_id, family, source_id, requested_at",
    )
    .bind(to_offset(now))
    .bind(FIRST_WAIT_SECONDS)
    .bind(LONGEST_WAIT_SECONDS)
    .fetch_optional(pool)
    .await
    .map_err(PersistenceError::Query)?;
    row.map(|row| {
        let family: String = row.try_get("family")?;
        Ok(Item {
            owner: row.try_get("owner_user_id")?,
            family: Family::parse(&family).ok_or_else(|| {
                sqlx::Error::Decode(format!("`{family}` is no known family").into())
            })?,
            source_id: row.try_get("source_id")?,
            requested_at: from_offset(row.try_get("requested_at")?),
        })
    })
    .transpose()
    .map_err(|error: sqlx::Error| PersistenceError::Query(error).into())
}
