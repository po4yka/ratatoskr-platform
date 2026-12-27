//! The items that users deleted from the library, and the loop that carries each deletion out.
//!
//! Platform holds no part of an item. Knowledge has the analyses, and the Extractor has the page or the
//! file of an article. Both answer the same request again, so this module repeats a request until the
//! answer says that nothing is left. A row stays for good: after a restore of a service it is opened
//! again (`docs/specs/library-deletion.md`).

use jiff::{SignedDuration, Timestamp};
use platform_persistence::PersistenceError;
use ratatoskr_operation_contracts::OperationStatus;
use sqlx::{PgConnection, PgPool, PgTransaction, Row as _};
use uuid::Uuid;

use crate::{OperationError, from_offset, record_status, to_offset};

/// The operation of a deletion.
pub const KIND: &str = "library.item.delete";
/// The stage while the analyses are gone and the files of the page are not.
const ERASING_FILES: &str = "erasing_files";
const LEFT_MESSAGE: &str = "The item left the library.";
const DONE_MESSAGE: &str = "The item is deleted.";
/// How long a new deletion that is open holds the automatic captures of its user.
const LONGEST_HOLD: SignedDuration = SignedDuration::from_hours(1);
/// The wait after the first try. It doubles with each further one.
const FIRST_WAIT_SECONDS: i64 = 5;
const LONGEST_WAIT_SECONDS: i64 = 600;

/// What a source is. `source_id` of an [`Item`] is the identity that its owner service gives it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Family {
    /// A page or a file. The id is the document of the Extractor.
    Article,
    /// A repository of the Catalog.
    Repository,
    /// A post of X, Instagram or Threads.
    Social,
    /// A conversation of an imported archive.
    AiArchiveConversation,
    /// A project of an imported archive.
    AiArchiveProject,
    /// A note of a vault.
    Note,
}

impl Family {
    const ALL: [Self; 6] = [
        Self::Article,
        Self::Repository,
        Self::Social,
        Self::AiArchiveConversation,
        Self::AiArchiveProject,
        Self::Note,
    ];

    /// The word of the family, as every service writes it.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Article => "article",
            Self::Repository => "repository",
            Self::Social => "social",
            Self::AiArchiveConversation => "ai_archive_conversation",
            Self::AiArchiveProject => "ai_archive_project",
            Self::Note => "note",
        }
    }

    /// The family that `word` names.
    #[must_use]
    pub fn parse(word: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|family| family.as_str() == word)
    }

    /// The kind of the entity that a capture names in its result, for a family that a capture leads to.
    const fn captured_as(self) -> Option<&'static str> {
        match self {
            Self::Article => Some("document"),
            Self::Social => Some("social_source"),
            _ => None,
        }
    }
}

/// One item to delete.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Item {
    /// The user whose item it is.
    pub owner: Uuid,
    /// What the source is.
    pub family: Family,
    /// The source.
    pub source_id: Uuid,
    /// When the user asked. What came later is not a part of the deletion.
    pub requested_at: Timestamp,
}

/// The services that hold the parts of an item. Each call says whether nothing of its part is left. A
/// call that got no answer says `false`, and is made again.
pub trait Eraser: Send + Sync {
    /// Ask Knowledge to delete the analyses and to keep the source out.
    fn remove_analyses(&self, item: &Item) -> impl Future<Output = bool> + Send;
    /// Ask the Extractor to delete the document of an article with its files.
    fn erase_files(&self, item: &Item) -> impl Future<Output = bool> + Send;
}

/// Make the captures and the deletions of one user follow each other, until the transaction ends.
///
/// The counts of a day and "this page is captured already" are facts about all feeds of the user, and a
/// deletion must know which capture came before it, so the lock of one row does not protect them.
///
/// # Errors
///
/// [`PersistenceError::Query`] if the statement fails.
pub async fn lock_captures(
    connection: &mut PgConnection,
    owner: Uuid,
) -> Result<(), PersistenceError> {
    sqlx::query("select pg_advisory_xact_lock(hashtextextended('platform.feeds:' || $1::text, 0))")
        .bind(owner)
        .execute(connection)
        .await
        .map_err(PersistenceError::Query)?;
    Ok(())
}

/// What a capture says about its item.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CapturedItem {
    /// The source that the capture led to.
    Source(Family, Uuid),
    /// The capture did not end yet.
    Running,
    /// The capture led to nothing that the library can hold, or its item was deleted.
    Nothing,
}

/// The item of the capture `operation_id` of `owner`, also when it has no analysis. A capture of another
/// user is [`CapturedItem::Nothing`].
///
/// # Errors
///
/// [`OperationError::Persistence`] if the statement fails.
pub async fn captured_item(
    pool: &PgPool,
    owner: Uuid,
    operation_id: Uuid,
) -> Result<CapturedItem, OperationError> {
    let found: Option<(bool, Option<String>)> = sqlx::query_as(
        "select o.terminated_at is not null,
                (select r.target from operations.operation_results r
                  where r.operation_id = o.operation_id
                    and split_part(r.target, ':', 1) in ('document', 'social_source')
                  order by r.recorded_at desc, r.result_id desc limit 1)
           from operations.operations o
          where o.operation_id = $1 and o.owner_user_id = $2
            and o.kind = 'content.capture.submit' and o.item_removed_at is null",
    )
    .bind(operation_id)
    .bind(owner)
    .fetch_optional(pool)
    .await
    .map_err(PersistenceError::Query)?;
    Ok(match found {
        None => CapturedItem::Nothing,
        Some((false, _)) => CapturedItem::Running,
        Some((true, target)) => target
            .as_deref()
            .and_then(source_of)
            .map_or(CapturedItem::Nothing, |(family, id)| {
                CapturedItem::Source(family, id)
            }),
    })
}

/// The source that the target of a result names.
fn source_of(target: &str) -> Option<(Family, Uuid)> {
    let (kind, id) = target.split_once(':')?;
    let family = Family::ALL
        .into_iter()
        .find(|family| family.captured_as() == Some(kind))?;
    Some((family, id.parse().ok()?))
}

/// Store the deletion that `operation_id` carries out. Call it in the transaction that accepts the
/// operation, after [`lock_captures`], with a `requested_at` from after the lock.
///
/// # Errors
///
/// [`OperationError::Persistence`] if the row cannot be written.
pub async fn record(
    transaction: &mut PgTransaction<'_>,
    operation_id: Uuid,
    item: &Item,
) -> Result<(), OperationError> {
    sqlx::query(
        "insert into operations.library_deletions
             (operation_id, owner_user_id, family, source_id, requested_at, next_attempt_at)
         values ($1, $2, $3, $4, $5, $5)",
    )
    .bind(operation_id)
    .bind(item.owner)
    .bind(item.family.as_str())
    .bind(item.source_id)
    .bind(to_offset(item.requested_at))
    .execute(&mut **transaction)
    .await
    .map_err(PersistenceError::Query)?;
    // The user does not want the source back any more.
    sqlx::query(
        "delete from operations.library_returns
          where owner_user_id = $1 and family = $2 and source_id = $3",
    )
    .bind(item.owner)
    .bind(item.family.as_str())
    .bind(item.source_id)
    .execute(&mut **transaction)
    .await
    .map_err(PersistenceError::Query)?;
    Ok(())
}

/// A deletion that is due, as [`claim`] took it.
struct Due {
    operation_id: Uuid,
    item: Item,
    files: bool,
    reopened: bool,
}

/// Carry out one step of the deletion that is due, a new one before a reopened one. `false` when none is.
///
/// # Errors
///
/// [`OperationError`] if a row cannot be read or written. The step is made again then.
pub async fn run_next(
    pool: &PgPool,
    eraser: &impl Eraser,
    now: Timestamp,
) -> Result<bool, OperationError> {
    let Some(due) = claim(pool, now).await? else {
        return Ok(false);
    };
    let gone = if due.files {
        eraser.erase_files(&due.item).await
    } else {
        eraser.remove_analyses(&due.item).await
    };
    if gone {
        advance(pool, &due, now).await?;
    }
    Ok(true)
}

/// Take the deletion that is due the longest and set its next try. The next try is stored before this
/// one is made, so a stop of the process repeats a step and loses none.
async fn claim(pool: &PgPool, now: Timestamp) -> Result<Option<Due>, OperationError> {
    let row = sqlx::query(
        "update operations.library_deletions
            set attempts = attempts + 1, attempted_at = $1,
                next_attempt_at = $1 + make_interval(
                    secs => least($2::bigint * (1::bigint << least(attempts, 16)), $3::bigint))
          where operation_id = (
                select operation_id from operations.library_deletions
                 where step <> 'done' and next_attempt_at <= $1
                 order by reopened_at is not null, next_attempt_at, operation_id
                 limit 1 for update skip locked)
         returning operation_id, owner_user_id, family, source_id, requested_at, step, reopened_at",
    )
    .bind(to_offset(now))
    .bind(FIRST_WAIT_SECONDS)
    .bind(LONGEST_WAIT_SECONDS)
    .fetch_optional(pool)
    .await
    .map_err(PersistenceError::Query)?;
    row.map(|row| {
        let family: String = row.try_get("family")?;
        let step: String = row.try_get("step")?;
        let reopened_at: Option<time::OffsetDateTime> = row.try_get("reopened_at")?;
        Ok(Due {
            operation_id: row.try_get("operation_id")?,
            item: Item {
                owner: row.try_get("owner_user_id")?,
                family: Family::parse(&family).ok_or_else(|| {
                    sqlx::Error::Decode(format!("`{family}` is no known family").into())
                })?,
                source_id: row.try_get("source_id")?,
                requested_at: from_offset(row.try_get("requested_at")?),
            },
            files: step == "files",
            reopened: reopened_at.is_some(),
        })
    })
    .transpose()
    .map_err(|error: sqlx::Error| PersistenceError::Query(error).into())
}

/// Store that the step of `due` is done, and what the user sees of it.
async fn advance(pool: &PgPool, due: &Due, now: Timestamp) -> Result<(), OperationError> {
    let mut transaction = pool.begin().await.map_err(PersistenceError::Query)?;
    let step = if !due.files && due.item.family == Family::Article {
        "files"
    } else {
        "done"
    };
    sqlx::query(
        "update operations.library_deletions
            set step = $2, attempts = 0, next_attempt_at = $3
          where operation_id = $1",
    )
    .bind(due.operation_id)
    .bind(step)
    .bind(to_offset(now))
    .execute(&mut *transaction)
    .await
    .map_err(PersistenceError::Query)?;
    if !due.files {
        release_captures(&mut transaction, due, now).await?;
    }
    let (status, stage, message) = if step == "files" {
        (OperationStatus::Running, Some(ERASING_FILES), LEFT_MESSAGE)
    } else {
        (OperationStatus::Succeeded, None, DONE_MESSAGE)
    };
    // The operation of a reopened row has ended, or a restored database does not have it.
    match record_status(
        &mut transaction,
        due.operation_id,
        status,
        stage,
        None,
        Some(message),
        now,
    )
    .await
    {
        Ok(_) | Err(OperationError::NotFound) => {}
        Err(error) => return Err(error),
    }
    transaction
        .commit()
        .await
        .map_err(PersistenceError::Query)?;
    Ok(())
}

/// Mark the captures from before the deletion that led to its item, and free their keys, so that the
/// same link is new work.
///
/// Within one user the time of a mark is later than every older mark, also when the clock went back, so a
/// reader with a cursor misses none. The mark of a reopened deletion has the time of the deletion: the
/// reader had it already.
async fn release_captures(
    transaction: &mut PgTransaction<'_>,
    due: &Due,
    now: Timestamp,
) -> Result<(), OperationError> {
    let Some(kind) = due.item.family.captured_as() else {
        return Ok(());
    };
    lock_captures(transaction, due.item.owner).await?;
    let marked: Vec<Uuid> = sqlx::query_scalar(
        "update operations.operations
            set idempotency_key = null,
                item_removed_at = case when $4 then $3 else greatest($5,
                    (select max(item_removed_at) + interval '1 microsecond'
                       from operations.operations where owner_user_id = $1)) end
          where owner_user_id = $1 and kind = 'content.capture.submit' and accepted_at <= $3
            and item_removed_at is null
            and operation_id in (select operation_id from operations.operation_results
                                  where target = $2)
         returning operation_id",
    )
    .bind(due.item.owner)
    .bind(format!("{kind}:{}", due.item.source_id))
    .bind(to_offset(due.item.requested_at))
    .bind(due.reopened)
    .bind(to_offset(now))
    .fetch_all(&mut **transaction)
    .await
    .map_err(PersistenceError::Query)?;
    sqlx::query("delete from operations.idempotency_records where operation_id = any($1)")
        .bind(marked)
        .execute(&mut **transaction)
        .await
        .map_err(PersistenceError::Query)?;
    Ok(())
}

/// Whether a deletion of `owner` holds the automatic captures. `asked_at` is when the caller asked the
/// Extractor whether the address was removed: a deletion from after that time can change the answer.
///
/// # Errors
///
/// [`PersistenceError::Query`] if the statement fails.
pub async fn holds_captures(
    connection: &mut PgConnection,
    owner: Uuid,
    asked_at: Timestamp,
    now: Timestamp,
) -> Result<bool, PersistenceError> {
    sqlx::query_scalar(
        "select exists (
             select from operations.library_deletions
              where owner_user_id = $1 and family = 'article'
                and (requested_at >= $2
                     or (step <> 'done'
                         and case when reopened_at is null then requested_at > $3
                                  else attempted_at is null end)))",
    )
    .bind(owner)
    .bind(to_offset(asked_at))
    .bind(to_offset(
        now.saturating_sub(LONGEST_HOLD).unwrap_or(Timestamp::MIN),
    ))
    .fetch_one(connection)
    .await
    .map_err(PersistenceError::Query)
}

/// A capture whose item left the library.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Removed {
    /// The operation of the capture.
    pub operation_id: Uuid,
    /// When the item left.
    pub removed_at: Timestamp,
}

/// The captures of `owner` whose item left the library, in the order in which they left, after `after`.
///
/// # Errors
///
/// [`OperationError::Persistence`] if the statement fails.
pub async fn removals(
    pool: &PgPool,
    owner: Uuid,
    after: Option<(Timestamp, Uuid)>,
    limit: i64,
) -> Result<Vec<Removed>, OperationError> {
    let rows: Vec<(Uuid, time::OffsetDateTime)> = sqlx::query_as(
        "select operation_id, item_removed_at from operations.operations
          where owner_user_id = $1 and item_removed_at is not null
            and ($2::timestamptz is null or (item_removed_at, operation_id) > ($2, $3))
          order by item_removed_at, operation_id
          limit $4",
    )
    .bind(owner)
    .bind(after.map(|(removed_at, _)| to_offset(removed_at)))
    .bind(after.map(|(_, operation_id)| operation_id))
    .bind(limit)
    .fetch_all(pool)
    .await
    .map_err(PersistenceError::Query)?;
    Ok(rows
        .into_iter()
        .map(|(operation_id, removed_at)| Removed {
            operation_id,
            removed_at: from_offset(removed_at),
        })
        .collect())
}
