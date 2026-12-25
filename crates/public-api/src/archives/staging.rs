//! The staging root as a dependency of Edge: its readiness and the loop that sweeps it
//! (XR-021 CONTRACTS.md R5-04).

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use platform_http::RuntimeState;
use sqlx::PgPool;

use super::deliveries::Deliveries;
use super::reaper::{SweepLimits, sweep_once};
use crate::capture_files::{store::FileStore, sweep::sweep_files};

/// The free space that archives never use: 1 GiB. The database, the bus and the other services write
/// to the same volume, so an upload stops before the volume is full.
pub const STAGING_RESERVE_BYTES: u64 = 1_073_741_824;

/// The advisory-lock key that one opening transfer holds while it checks the room and takes it.
const ROOM_LOCK_KEY: i64 = 0x5241_5441_524F_4F4D;

/// How Edge measures the free space of a volume. A test puts its own numbers here.
pub type FreeBytes = dyn Fn(&Path) -> std::io::Result<u64> + Send + Sync;

/// What the staging loop needs to know.
#[derive(Debug, Clone)]
pub struct StagingSettings {
    /// The staging root.
    pub root: PathBuf,
    /// The time between two sweeps.
    pub interval: Duration,
    /// The bounds of one sweep.
    pub limits: SweepLimits,
    /// The captured files, which the same loop removes.
    pub files: Option<Arc<FileStore>>,
}

/// The free space of the volume holding `path`, in bytes available to this process.
///
/// # Errors
///
/// The error of the underlying `statvfs` call.
pub fn volume_free_bytes(path: &Path) -> std::io::Result<u64> {
    fs4::available_space(path)
}

/// Whether Edge can create, sync and remove a file under `root`, creating `root` if needed.
pub async fn root_is_writable(root: &Path) -> bool {
    if tokio::fs::create_dir_all(root).await.is_err() {
        return false;
    }
    let probe = root.join(format!(".readiness-{}", uuid::Uuid::now_v7()));
    match tokio::fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(&probe)
        .await
    {
        Ok(file) => {
            let synced = file.sync_all().await.is_ok();
            drop(file);
            let removed = tokio::fs::remove_file(probe).await.is_ok();
            synced && removed
        }
        Err(_) => false,
    }
}

/// Whether Edge may accept archive bytes into `root`: it is writable and the volume has more than its
/// reserve. [`has_room`] decides about one archive. A volume that cannot be measured is not ready.
pub async fn staging_is_ready<F>(root: &Path, free_bytes: &F) -> bool
where
    F: Fn(&Path) -> std::io::Result<u64> + Send + Sync,
{
    if !root_is_writable(root).await {
        return false;
    }
    match free_bytes(root) {
        Ok(free) => free >= STAGING_RESERVE_BYTES,
        Err(error) => {
            tracing::warn!(%error, "the free space of the archive staging volume could not be read");
            false
        }
    }
}

/// Let one transfer at a time check the room and take it. The lock ends with the transaction.
///
/// # Errors
///
/// The error of the database.
pub(crate) async fn lock_room(connection: &mut sqlx::PgConnection) -> Result<(), sqlx::Error> {
    sqlx::query("select pg_advisory_xact_lock($1)")
        .bind(ROOM_LOCK_KEY)
        .execute(connection)
        .await
        .map(|_| ())
}

/// Whether the staging volume holds an upload of `declared_bytes`.
///
/// An upload needs twice its size: the chunks, and the copy that the importer or Edge stores on the
/// same volume while the chunks are still there. The other live transfers keep what they still
/// need: twice their size without the chunks that are on the volume already. A volume that
/// cannot be measured has no room.
///
/// # Errors
///
/// The error of the database.
pub(crate) async fn has_room(
    connection: &mut sqlx::PgConnection,
    root: &Path,
    free_bytes: &FreeBytes,
    declared_bytes: u64,
) -> Result<bool, sqlx::Error> {
    let promised: i64 = sqlx::query_scalar(
        "select coalesce(sum(2 * t.declared_size_bytes - coalesce(c.stored, 0)), 0)::bigint
           from operations.upload_transfers t
           left join lateral (
                select sum(byte_size) as stored from operations.upload_transfer_chunks
                 where resumption_token = t.resumption_token) c on true
          where t.session_state = 'open' and t.expires_at > now()",
    )
    .fetch_one(connection)
    .await?;
    let needed = declared_bytes
        .saturating_mul(2)
        .saturating_add(u64::try_from(promised).unwrap_or(0))
        .saturating_add(STAGING_RESERVE_BYTES);
    if let Err(error) = tokio::fs::create_dir_all(root).await {
        tracing::warn!(%error, "the archive staging root could not be created");
        return Ok(false);
    }
    match free_bytes(root) {
        Ok(free) if free >= needed => Ok(true),
        Ok(free) => {
            tracing::warn!(
                free,
                needed,
                "the archive staging volume has no room for an upload"
            );
            Ok(false)
        }
        Err(error) => {
            tracing::warn!(%error, "the free space of the archive staging volume could not be read");
            Ok(false)
        }
    }
}

/// Sweep the staging root every `settings.interval`, forever, and keep the staging readiness of
/// `health` true to what the volume can do.
///
/// A failed sweep is logged and the loop continues: a gap in the series is better than a reaper
/// that stopped because the database blinked.
pub async fn run<F>(
    pool: PgPool,
    health: Arc<RuntimeState>,
    settings: StagingSettings,
    free_bytes: F,
    deliveries: Arc<Deliveries>,
) where
    F: Fn(&Path) -> std::io::Result<u64> + Send + Sync + 'static,
{
    let mut ticker = tokio::time::interval(settings.interval);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        ticker.tick().await;
        health.set_archive_staging_ready(staging_is_ready(&settings.root, &free_bytes).await);
        match sweep_once(
            &pool,
            &settings.root,
            jiff::Timestamp::now(),
            &settings.limits,
            &deliveries,
        )
        .await
        {
            Ok(report) => {
                report.record();
                let removed = report.expired
                    + report.failed
                    + report.finalized
                    + report.terminal
                    + report.orphan;
                if removed > 0 {
                    tracing::info!(
                        expired = report.expired,
                        failed = report.failed,
                        finalized = report.finalized,
                        terminal = report.terminal,
                        orphan = report.orphan,
                        bytes_freed = report.bytes_freed,
                        "archive staging sweep",
                    );
                }
            }
            Err(error) => tracing::warn!(%error, "an archive staging sweep failed"),
        }
        if let Some(files) = &settings.files {
            match sweep_files(&pool, files, jiff::Timestamp::now(), &settings.limits).await {
                Ok(0) => {}
                Ok(removed) => tracing::info!(removed, "captured files were removed"),
                Err(error) => tracing::warn!(%error, "a sweep of the captured files failed"),
            }
        }
    }
}
