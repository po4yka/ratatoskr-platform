//! One resumable upload in chunks: the session, its chunks and their files.
//!
//! An archive and a file to capture arrive the same way. What differs is who may use a session and
//! what happens at its end, and that stays with the route: [`crate::archives`] and
//! [`crate::capture_files`].

use std::path::{Path as FilePath, PathBuf};
use std::sync::Arc;

use axum::Json;
use axum::body::Bytes;
use axum::response::{IntoResponse as _, Response};
use platform_core::FailureKind;
use ratatoskr_blob_transfer_contracts::{
    DigestHex, UploadChunkReceipt, UploadCompletionOutcome, UploadPlan, UploadResumptionToken,
    UploadSessionOpened, UploadSessionRequest, UploadSessionState, UploadStatusResponse,
};
use sqlx::Row as _;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use uuid::Uuid;

use crate::ApiState;
use crate::archives::family::Family;
use crate::archives::staging;

/// The size of one frame of the forwarded body.
const FRAME_BYTES: usize = 64 * 1024;

/// What a session is for.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Slot<'a> {
    /// The archive of an operation that exists already.
    Archive(Family, Uuid),
    /// A file that a user captures. Its operation begins when the file is complete.
    Capture {
        /// The user that sends the file.
        user_id: Uuid,
        /// The idempotency key of the capture.
        key: &'a str,
    },
}

impl<'a> Slot<'a> {
    const fn operation_id(self) -> Option<Uuid> {
        match self {
            Self::Archive(_, operation_id) => Some(operation_id),
            Self::Capture { .. } => None,
        }
    }

    const fn user_id(self) -> Option<Uuid> {
        match self {
            Self::Archive(..) => None,
            Self::Capture { user_id, .. } => Some(user_id),
        }
    }

    const fn key(self) -> Option<&'a str> {
        match self {
            Self::Archive(..) => None,
            Self::Capture { key, .. } => Some(key),
        }
    }

    const fn storage_full(self) -> FailureKind {
        match self {
            Self::Archive(family, _) => family.storage_full(),
            Self::Capture { .. } => FailureKind::CaptureStorageFull,
        }
    }
}

/// One session, as its route found it for the caller.
#[derive(Debug)]
pub(crate) struct Transfer {
    pub(crate) token: UploadResumptionToken,
    pub(crate) declared_size_bytes: u64,
    pub(crate) chunk_size_bytes: u32,
    pub(crate) expected_chunks: u32,
    pub(crate) digest_sha256: String,
    pub(crate) media_type: String,
    pub(crate) finalized: bool,
    /// The operation of an archive, or of a file that is captured already.
    pub(crate) operation_id: Option<Uuid>,
    /// The idempotency key of a file capture.
    pub(crate) capture_key: Option<String>,
}

impl Transfer {
    /// Read the columns `declared_size_bytes`, `chunk_size_bytes`, `expected_chunks`,
    /// `digest_sha256`, `media_type`, `session_state`, `operation_id` and `capture_key` of a session.
    pub(crate) fn from_row(
        token: UploadResumptionToken,
        row: &sqlx::postgres::PgRow,
    ) -> Option<Self> {
        Some(Self {
            token,
            declared_size_bytes: u64::try_from(row.try_get::<i64, _>("declared_size_bytes").ok()?)
                .ok()?,
            chunk_size_bytes: u32::try_from(row.try_get::<i32, _>("chunk_size_bytes").ok()?)
                .ok()?,
            expected_chunks: u32::try_from(row.try_get::<i32, _>("expected_chunks").ok()?).ok()?,
            digest_sha256: row.try_get("digest_sha256").ok()?,
            media_type: row.try_get("media_type").ok()?,
            finalized: row.try_get::<String, _>("session_state").ok()? == "finalized",
            operation_id: row.try_get("operation_id").ok()?,
            capture_key: row.try_get("capture_key").ok()?,
        })
    }

    /// Where the chunks of this session lie.
    pub(crate) fn directory(&self, state: &ApiState) -> PathBuf {
        state.archive_staging_root.join(self.token.as_str())
    }
}

/// Whether the staging volume holds an upload of `declared` bytes, or the failure to answer.
pub(crate) async fn room(
    state: &ApiState,
    connection: &mut sqlx::PgConnection,
    storage_full: FailureKind,
    declared: u64,
) -> Result<(), FailureKind> {
    let root = &state.archive_staging_root;
    match staging::has_room(
        connection,
        root,
        state.archive_free_bytes.as_ref(),
        declared,
    )
    .await
    {
        Ok(true) => Ok(()),
        Ok(false) => Err(storage_full),
        Err(error) => {
            tracing::error!(%error, "the room for an upload could not be read");
            Err(FailureKind::RequestTimeout)
        }
    }
}

/// Whether the owner cancelled the operation.
pub(crate) async fn is_cancelled(state: &ApiState, operation_id: Uuid) -> bool {
    sqlx::query_scalar(
        "select exists (select 1 from operations.operations
                         where operation_id = $1 and status = 'cancelled')",
    )
    .bind(operation_id)
    .fetch_one(state.database.pool())
    .await
    .unwrap_or_else(|error| {
        tracing::error!(%error, "the operation of an upload could not be read");
        false
    })
}

/// `response`, or the answer that the operation was cancelled when that is why the step failed.
pub(crate) async fn unless_cancelled(
    state: &ApiState,
    family: Family,
    operation_id: Uuid,
    response: Response,
) -> Response {
    if !response.status().is_success() && is_cancelled(state, operation_id).await {
        return platform_http::reject(family.cancelled());
    }
    response
}

/// Take the sessions of a cancelled operation out of the database, and return their tokens. The
/// caller removes the chunks with [`remove_directories`] after its transaction is committed.
pub(crate) async fn withdraw(
    transaction: &mut sqlx::PgTransaction<'_>,
    operation_id: Uuid,
) -> Result<Vec<String>, sqlx::Error> {
    sqlx::query_scalar(
        "delete from operations.upload_transfers where operation_id = $1 returning resumption_token",
    )
    .bind(operation_id)
    .fetch_all(&mut **transaction)
    .await
}

/// Best effort: the reaper removes a directory without a session.
pub(crate) async fn remove_directories(state: &ApiState, tokens: Vec<String>) {
    for token in tokens {
        match tokio::fs::remove_dir_all(state.archive_staging_root.join(token)).await {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
                tracing::warn!(%error, "the chunks of a cancelled upload could not be removed");
            }
            _ => {}
        }
    }
}

/// Open the session of `slot`, or return the one that lives.
#[expect(
    clippy::too_many_lines,
    reason = "the session-open transaction validates one immutable transfer declaration"
)]
pub(crate) async fn open(
    state: &ApiState,
    slot: Slot<'_>,
    request: &UploadSessionRequest,
) -> Response {
    let Ok(plan) = UploadPlan::new(request.declared_size_bytes, request.chunk_size_bytes) else {
        return platform_http::reject(FailureKind::InvalidRequest);
    };
    let now = jiff::Timestamp::now();
    let existing = sqlx::query(
        "select resumption_token, declared_size_bytes, media_type, digest_sha256,
                chunk_size_bytes, expires_at, session_state
           from operations.upload_transfers
          where (operation_id = $1 and capture_user_id is null)
             or (capture_user_id = $2 and capture_key = $3)",
    )
    .bind(slot.operation_id())
    .bind(slot.user_id())
    .bind(slot.key())
    .fetch_optional(state.database.pool())
    .await;
    let existing = match existing {
        Ok(existing) => existing,
        Err(error) => {
            tracing::error!(%error, "archive transfer replay could not be checked");
            return platform_http::reject(FailureKind::RequestTimeout);
        }
    };
    if let Some(row) = existing {
        // XR-021 R5-04 rule 5: only a live session is replayed. An `open` session that has not
        // expired is resumed and a `finalized` one hands back its token (finalize then returns the
        // stored completion). A `failed` or expired session is dead, and replaying its token would
        // answer 404 on every call that follows, so it is replaced by a new one.
        let session_state = row
            .try_get::<String, _>("session_state")
            .unwrap_or_default();
        let expires_at = row
            .try_get::<time::OffsetDateTime, _>("expires_at")
            .ok()
            .map(from_offset);
        let live = match session_state.as_str() {
            "finalized" => true,
            // The chunks of a delivery that runs must stay, whatever the clock says.
            "open" => {
                expires_at.is_some_and(|expires_at| expires_at > now)
                    || row
                        .try_get::<String, _>("resumption_token")
                        .is_ok_and(|token| state.archive_deliveries.is_running(&token))
            }
            _ => false,
        };
        if live {
            let matches = row.try_get::<i64, _>("declared_size_bytes").ok()
                == i64::try_from(request.declared_size_bytes).ok()
                && row.try_get::<String, _>("media_type").ok().as_deref()
                    == Some(request.media_type.as_str())
                && row.try_get::<String, _>("digest_sha256").ok().as_deref()
                    == Some(request.digest.hex.as_str())
                && row.try_get::<i32, _>("chunk_size_bytes").ok()
                    == i32::try_from(request.chunk_size_bytes).ok();
            if !matches {
                return platform_http::reject(FailureKind::IdempotencyConflict);
            }
            let token = row
                .try_get::<String, _>("resumption_token")
                .ok()
                .and_then(|value| UploadResumptionToken::parse(&value).ok());
            if let (Some(token), Some(expires_at)) = (token, expires_at) {
                return opened(token, request.chunk_size_bytes, expires_at);
            }
        }
        let Ok(old_token) = row.try_get::<String, _>("resumption_token") else {
            return platform_http::reject(FailureKind::RequestTimeout);
        };
        if sqlx::query("delete from operations.upload_transfers where resumption_token = $1")
            .bind(&old_token)
            .execute(state.database.pool())
            .await
            .is_err()
        {
            return platform_http::reject(FailureKind::RequestTimeout);
        }
        let _ = tokio::fs::remove_dir_all(state.archive_staging_root.join(old_token)).await;
    }
    let token_value = format!("rst_{}", Uuid::now_v7().simple());
    let Ok(token) = UploadResumptionToken::parse(&token_value) else {
        return platform_http::reject(FailureKind::RequestTimeout);
    };
    let expires_at = now + jiff::SignedDuration::from_hours(24);
    // The lock keeps two transfers from taking the same last room.
    let Ok(mut transaction) = state.database.pool().begin().await else {
        tracing::error!("archive transfer transaction could not be started");
        return platform_http::reject(FailureKind::RequestTimeout);
    };
    // A cancel and the reaper of stale operations take the lock of this row, so no session opens
    // behind them.
    match ended(&mut transaction, slot).await {
        Ok(None) => {}
        Ok(Some(kind)) => return platform_http::reject(kind),
        Err(error) => {
            tracing::error!(%error, "the operation of an upload could not be read");
            return platform_http::reject(FailureKind::RequestTimeout);
        }
    }
    if let Err(error) = staging::lock_room(&mut transaction).await {
        tracing::error!(%error, "the room for an archive could not be locked");
        return platform_http::reject(FailureKind::RequestTimeout);
    }
    let declared = request.declared_size_bytes;
    if let Err(kind) = room(state, &mut transaction, slot.storage_full(), declared).await {
        return platform_http::reject(kind);
    }
    let result = sqlx::query(
        "insert into operations.upload_transfers
             (resumption_token, operation_id, declared_size_bytes, media_type, digest_sha256,
              chunk_size_bytes, expected_chunks, expires_at, opened_at, capture_user_id, capture_key)
         values ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11)",
    )
    .bind(token.as_str())
    .bind(slot.operation_id())
    .bind(i64::try_from(request.declared_size_bytes).unwrap_or(i64::MAX))
    .bind(request.media_type.as_str())
    .bind(request.digest.hex.as_str())
    .bind(i32::try_from(request.chunk_size_bytes).unwrap_or(i32::MAX))
    .bind(i32::try_from(plan.expected_chunk_count()).unwrap_or(i32::MAX))
    .bind(to_offset(expires_at))
    .bind(to_offset(now))
    .bind(slot.user_id())
    .bind(slot.key())
    .execute(&mut *transaction)
    .await;
    let committed = match result {
        Ok(_) => transaction.commit().await,
        Err(error) => Err(error),
    };
    if let Err(error) = committed {
        tracing::error!(%error, "archive transfer could not be opened");
        return platform_http::reject(FailureKind::RequestTimeout);
    }
    let directory = state.archive_staging_root.join(token.as_str());
    if let Err(error) = tokio::fs::create_dir_all(directory).await {
        tracing::error!(%error, "archive staging directory could not be created");
        return platform_http::reject(FailureKind::RequestTimeout);
    }
    opened(token, request.chunk_size_bytes, expires_at)
}

/// Why the operation of `slot` takes no upload any more. A file has no operation before it is complete.
async fn ended(
    transaction: &mut sqlx::PgTransaction<'_>,
    slot: Slot<'_>,
) -> Result<Option<FailureKind>, sqlx::Error> {
    let Slot::Archive(family, operation_id) = slot else {
        return Ok(None);
    };
    let status: Option<String> = sqlx::query_scalar(
        "select status from operations.operations where operation_id = $1 for share",
    )
    .bind(operation_id)
    .fetch_optional(&mut **transaction)
    .await?;
    Ok(match status.as_deref() {
        Some("cancelled") => Some(family.cancelled()),
        Some("succeeded" | "partially_succeeded" | "failed") => Some(family.ended()),
        _ => None,
    })
}

fn opened(
    token: UploadResumptionToken,
    chunk_size_bytes: u32,
    expires_at: jiff::Timestamp,
) -> Response {
    (
        http::StatusCode::CREATED,
        Json(UploadSessionOpened {
            resumption_token: token,
            chunk_size_bytes,
            expires_at: ratatoskr_identifiers::WireTimestamp::from_jiff(expires_at),
            extensions: ratatoskr_identifiers::Extensions::new(),
        }),
    )
        .into_response()
}

/// Store one chunk of a session.
pub(crate) async fn store_chunk(
    state: &ApiState,
    binding: Transfer,
    index: u32,
    body: &Bytes,
) -> Response {
    if binding.finalized {
        return platform_http::reject(FailureKind::NotFound);
    }
    let Ok(plan) = UploadPlan::new(binding.declared_size_bytes, binding.chunk_size_bytes) else {
        return platform_http::reject(FailureKind::RequestTimeout);
    };
    let Some(expected) = plan.chunk_len(index) else {
        return platform_http::reject(FailureKind::InvalidRequest);
    };
    if usize::try_from(expected).ok() != Some(body.len()) {
        return platform_http::reject(FailureKind::InvalidRequest);
    }
    let digest = ratatoskr_blob_transfer_contracts::chunk_digest_hex(body);
    let existing = sqlx::query(
        "select sha256, byte_size from operations.upload_transfer_chunks
          where resumption_token = $1 and chunk_index = $2",
    )
    .bind(binding.token.as_str())
    .bind(i32::try_from(index).unwrap_or(i32::MAX))
    .fetch_optional(state.database.pool())
    .await;
    match existing {
        Ok(Some(row)) => {
            let identical = row.try_get::<String, _>("sha256").ok().as_deref()
                == Some(digest.as_str())
                && row.try_get::<i32, _>("byte_size").ok() == i32::try_from(body.len()).ok();
            if !identical {
                return platform_http::reject(FailureKind::IdempotencyConflict);
            }
            let count = transfer_chunk_count(state, &binding.token).await;
            return Json(UploadChunkReceipt {
                resumption_token: binding.token,
                chunk_index: index,
                received_chunks_count: count,
                idempotent_replay: true,
                extensions: ratatoskr_identifiers::Extensions::new(),
            })
            .into_response();
        }
        Ok(None) => {}
        Err(_) => return platform_http::reject(FailureKind::RequestTimeout),
    }
    let directory = binding.directory(state);
    if tokio::fs::create_dir_all(&directory).await.is_err() {
        return platform_http::reject(FailureKind::RequestTimeout);
    }
    let temporary = directory.join(format!("{index}.{}.tmp", Uuid::now_v7().simple()));
    let published = directory.join(format!("{index}.chunk"));
    let Ok(mut file) = tokio::fs::File::create(&temporary).await else {
        return platform_http::reject(FailureKind::RequestTimeout);
    };
    if file.write_all(body).await.is_err() || file.sync_all().await.is_err() {
        let _ = tokio::fs::remove_file(&temporary).await;
        return platform_http::reject(FailureKind::RequestTimeout);
    }
    drop(file);
    if tokio::fs::rename(&temporary, &published).await.is_err() {
        let _ = tokio::fs::remove_file(&temporary).await;
        return platform_http::reject(FailureKind::RequestTimeout);
    }
    let result = sqlx::query(
        "insert into operations.upload_transfer_chunks
             (resumption_token, chunk_index, sha256, byte_size, received_at)
         values ($1, $2, $3, $4, $5)",
    )
    .bind(binding.token.as_str())
    .bind(i32::try_from(index).unwrap_or(i32::MAX))
    .bind(digest.as_str())
    .bind(i32::try_from(body.len()).unwrap_or(i32::MAX))
    .bind(to_offset(jiff::Timestamp::now()))
    .execute(state.database.pool())
    .await;
    if let Err(error) = result {
        // A cancel took the session away while this chunk was on its way.
        if error
            .as_database_error()
            .is_some_and(sqlx::error::DatabaseError::is_foreign_key_violation)
        {
            remove_directories(state, vec![binding.token.as_str().to_owned()]).await;
        }
        return platform_http::reject(FailureKind::RequestTimeout);
    }
    extend_session(state, &binding.token).await;
    let count = transfer_chunk_count(state, &binding.token).await;
    Json(UploadChunkReceipt {
        resumption_token: binding.token,
        chunk_index: index,
        received_chunks_count: count,
        idempotent_replay: false,
        extensions: ratatoskr_identifiers::Extensions::new(),
    })
    .into_response()
}

/// Give a session that received a chunk another day, so a slow upload does not lose its chunks. A
/// session ends 7 days after it opened: 10 GiB then need 142 kbit/s without a pause, and an upload
/// that is slower holds the disk of the host for too long.
///
/// Best effort: the chunk is stored, and the next one extends the session too.
async fn extend_session(state: &ApiState, token: &UploadResumptionToken) {
    if let Err(error) = sqlx::query(
        "update operations.upload_transfers
            set expires_at = greatest(expires_at,
                    least(now() + interval '1 day', opened_at + interval '7 days'))
          where resumption_token = $1 and session_state = 'open'",
    )
    .bind(token.as_str())
    .execute(state.database.pool())
    .await
    {
        tracing::warn!(%error, "the life of an archive transfer could not be extended");
    }
}

async fn transfer_chunk_count(state: &ApiState, token: &UploadResumptionToken) -> u32 {
    let count: i64 = sqlx::query_scalar(
        "select count(*) from operations.upload_transfer_chunks where resumption_token = $1",
    )
    .bind(token.as_str())
    .fetch_one(state.database.pool())
    .await
    .unwrap_or_default();
    u32::try_from(count).unwrap_or(u32::MAX)
}

/// Which chunks of a session are stored.
pub(crate) async fn status(state: &ApiState, binding: Transfer) -> Response {
    let Ok(rows) = sqlx::query(
        "select chunk_index from operations.upload_transfer_chunks
         where resumption_token = $1 order by chunk_index",
    )
    .bind(binding.token.as_str())
    .fetch_all(state.database.pool())
    .await
    else {
        return platform_http::reject(FailureKind::RequestTimeout);
    };
    let received_chunks: Vec<u32> = rows
        .iter()
        .filter_map(|row| row.try_get::<i32, _>("chunk_index").ok())
        .filter_map(|index| u32::try_from(index).ok())
        .collect();
    let received_chunks_count = u32::try_from(received_chunks.len()).unwrap_or(u32::MAX);
    Json(UploadStatusResponse {
        resumption_token: binding.token,
        session_state: if binding.finalized {
            UploadSessionState::Finalized
        } else {
            UploadSessionState::Open
        },
        received_chunks,
        received_chunks_count,
        missing_chunks_count: binding
            .expected_chunks
            .saturating_sub(received_chunks_count),
        extensions: ratatoskr_identifiers::Extensions::new(),
    })
    .into_response()
}

/// End a session whose bytes are not what the client declared. Its token is dead from then on.
pub(crate) async fn fail(state: &ApiState, token: &UploadResumptionToken) {
    if let Err(error) = sqlx::query(
        "update operations.upload_transfers set session_state = 'failed'
          where resumption_token = $1 and session_state = 'open'",
    )
    .bind(token.as_str())
    .execute(state.database.pool())
    .await
    {
        tracing::error!(%error, "a transfer could not be marked failed");
    }
}

/// The answer for bytes with another digest than the declared one.
pub(crate) fn digest_mismatch(binding: &Transfer, computed: &str) -> Response {
    let (Ok(declared), Ok(computed)) = (
        DigestHex::parse(&binding.digest_sha256),
        DigestHex::parse(computed),
    ) else {
        return platform_http::reject(FailureKind::RequestTimeout);
    };
    Json(UploadCompletionOutcome::DigestMismatch {
        declared_sha256_hex: declared,
        computed_sha256_hex: computed,
        extensions: ratatoskr_identifiers::Extensions::new(),
    })
    .into_response()
}

/// The stored chunks in their order, or `None` when one is missing.
pub(crate) async fn stored_chunks(
    state: &ApiState,
    binding: &Transfer,
    directory: &FilePath,
) -> Result<Option<Vec<Chunk>>, sqlx::Error> {
    let rows = sqlx::query(
        "select chunk_index, sha256, byte_size
           from operations.upload_transfer_chunks
          where resumption_token = $1 order by chunk_index",
    )
    .bind(binding.token.as_str())
    .fetch_all(state.database.pool())
    .await?;
    let mut chunks = Vec::with_capacity(rows.len());
    for (expected, row) in rows.iter().enumerate() {
        let index: i32 = row.try_get("chunk_index")?;
        if usize::try_from(index).ok() != Some(expected) {
            return Ok(None);
        }
        chunks.push(Chunk {
            path: directory.join(format!("{index}.chunk")),
            sha256: row.try_get("sha256")?,
            byte_size: u64::try_from(row.try_get::<i32, _>("byte_size")?).unwrap_or(0),
        });
    }
    let complete = u32::try_from(chunks.len()).ok() == Some(binding.expected_chunks);
    Ok(complete.then_some(chunks))
}

/// One stored chunk, as the ledger records it.
pub(crate) struct Chunk {
    pub(crate) path: PathBuf,
    pub(crate) sha256: String,
    pub(crate) byte_size: u64,
}

pub(crate) fn changed() -> std::io::Error {
    std::io::Error::other("a stored chunk is not the one that was acknowledged")
}

/// The chunks as one stream of frames, read as the receiver consumes them. A chunk that no longer
/// has its recorded size is an error, and that breaks the request off: its body never reads as
/// complete at the receiver.
pub(crate) fn frames(
    chunks: Arc<Vec<Chunk>>,
) -> impl futures_util::Stream<Item = Result<Bytes, std::io::Error>> {
    async_stream::try_stream! {
        let mut buffer = vec![0_u8; FRAME_BYTES];
        for chunk in chunks.iter() {
            let mut file = tokio::fs::File::open(&chunk.path).await?;
            // Before its first byte goes out: a body with too many bytes ends at its declared length,
            // so an error after the last chunk would come too late.
            if file.metadata().await?.len() != chunk.byte_size {
                Err(changed())?;
            }
            let mut left = chunk.byte_size;
            loop {
                let read = file.read(&mut buffer).await?;
                let Some(frame) = buffer.get(..read).filter(|frame| !frame.is_empty()) else {
                    break;
                };
                left = u64::try_from(read)
                    .ok()
                    .and_then(|read| left.checked_sub(read))
                    .ok_or_else(changed)?;
                yield Bytes::copy_from_slice(frame);
            }
            if left != 0 {
                Err(changed())?;
            }
        }
    }
}

pub(crate) fn to_offset(value: jiff::Timestamp) -> time::OffsetDateTime {
    time::OffsetDateTime::from_unix_timestamp_nanos(value.as_nanosecond())
        .unwrap_or(time::OffsetDateTime::UNIX_EPOCH)
}

fn from_offset(value: time::OffsetDateTime) -> jiff::Timestamp {
    jiff::Timestamp::from_nanosecond(value.unix_timestamp_nanos())
        .unwrap_or(jiff::Timestamp::UNIX_EPOCH)
}

pub(crate) fn hex_encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        use core::fmt::Write as _;
        let _ = write!(out, "{byte:02x}");
    }
    out
}
