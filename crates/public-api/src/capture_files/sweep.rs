//! Removing the files that no capture needs any more.

use std::path::{Path, PathBuf};

use sqlx::PgPool;

use super::store::FileStore;
use crate::archives::reaper::{SweepLimits, modified};
use crate::uploads::to_offset;

/// The advisory-lock key that a capture holds while it publishes its file and records its need, and a
/// sweep while it removes one. Two users can send the same bytes, and they share the file.
const FILES_LOCK_KEY: i64 = 0x5241_5441_4649_4C45;

/// Hold the files until the transaction ends.
pub(super) async fn lock(connection: &mut sqlx::PgConnection) -> Result<(), sqlx::Error> {
    sqlx::query("select pg_advisory_xact_lock($1)")
        .bind(FILES_LOCK_KEY)
        .execute(connection)
        .await
        .map(drop)
}

/// Remove the files whose operations have all ended, the files that no operation names, and the
/// copies that a stopped process left. Returns how many went.
///
/// # Errors
///
/// [`sqlx::Error`] if a statement fails. A file that cannot be removed is logged and stays for the
/// next sweep.
pub async fn sweep_files(
    pool: &PgPool,
    store: &FileStore,
    now: jiff::Timestamp,
    limits: &SweepLimits,
) -> Result<u64, sqlx::Error> {
    let ended_before = now
        .checked_sub(limits.terminal_grace)
        .unwrap_or(jiff::Timestamp::MIN);
    let mut digests: Vec<String> = sqlx::query_scalar(
        "select sha256 from operations.capture_files
           join operations.operations using (operation_id)
          group by sha256
         having bool_and(coalesce(terminated_at <= $1, false))
          order by max(terminated_at) limit $2",
    )
    .bind(to_offset(ended_before))
    .bind(i64::try_from(limits.max_sessions).unwrap_or(i64::MAX))
    .fetch_all(pool)
    .await?;

    let cutoff = now
        .checked_sub(limits.orphan_age)
        .unwrap_or(jiff::Timestamp::MIN);
    let (published, temporary) = (store.published_files(), store.temporary_files());
    let (old, parts) = tokio::task::spawn_blocking(move || {
        (
            old_digests(&published, cutoff),
            old_files(&temporary, cutoff),
        )
    })
    .await
    .unwrap_or_default();
    let named: Vec<String> = sqlx::query_scalar(
        "select distinct sha256 from operations.capture_files where sha256 = any($1)",
    )
    .bind(&old)
    .fetch_all(pool)
    .await?;
    digests.extend(
        old.into_iter()
            .filter(|digest| !named.contains(digest))
            .take(limits.max_orphans),
    );

    let mut removed = 0;
    for part in parts.into_iter().take(limits.max_orphans) {
        removed += u64::from(remove(&part).await);
    }
    for digest in digests {
        removed += u64::from(release(pool, store, &digest, ended_before).await?);
    }
    Ok(removed)
}

/// Remove the file of `digest` if every operation that names it ended before `ended_before`.
async fn release(
    pool: &PgPool,
    store: &FileStore,
    digest: &str,
    ended_before: jiff::Timestamp,
) -> Result<bool, sqlx::Error> {
    let Some(path) = store.path(digest) else {
        return Ok(false);
    };
    let mut transaction = pool.begin().await?;
    lock(&mut transaction).await?;
    let is_needed: bool = sqlx::query_scalar(
        "select exists (select from operations.capture_files
                          join operations.operations using (operation_id)
                         where sha256 = $1 and coalesce(terminated_at > $2, true))",
    )
    .bind(digest)
    .bind(to_offset(ended_before))
    .fetch_one(&mut *transaction)
    .await?;
    if is_needed || !remove(&path).await {
        return Ok(false);
    }
    sqlx::query("delete from operations.capture_files where sha256 = $1")
        .bind(digest)
        .execute(&mut *transaction)
        .await?;
    transaction.commit().await?;
    Ok(true)
}

/// Whether `path` is gone now.
async fn remove(path: &Path) -> bool {
    match tokio::fs::remove_file(path).await {
        Ok(()) => true,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => true,
        Err(error) => {
            tracing::warn!(%error, "a captured file could not be removed");
            false
        }
    }
}

/// The regular files in `directory` that were last written before `cutoff`.
fn old_files(directory: &Path, cutoff: jiff::Timestamp) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(directory) else {
        return Vec::new();
    };
    entries
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| {
            std::fs::symlink_metadata(path)
                .is_ok_and(|metadata| metadata.is_file() && modified(&metadata) < cutoff)
        })
        .collect()
}

/// The digests of the published files that were last written before `cutoff`.
fn old_digests(published: &Path, cutoff: jiff::Timestamp) -> Vec<String> {
    let Ok(prefixes) = std::fs::read_dir(published) else {
        return Vec::new();
    };
    prefixes
        .filter_map(Result::ok)
        .flat_map(|prefix| old_files(&prefix.path(), cutoff))
        .filter_map(|path| {
            let rest = path.file_name()?.to_str()?;
            let prefix = path.parent()?.file_name()?.to_str()?;
            Some(format!("{prefix}{rest}"))
        })
        .collect()
}
